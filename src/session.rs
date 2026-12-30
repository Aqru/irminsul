//! genshin-lab: a whole session of the game, from network packets to the file with the stash.
//!
//! The traffic is made here the way the server makes it: UDP, KCP with the four extra bytes of the
//! game, both keys. A recording of the real game would have the keys and the stash of a real account.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::{mpsc, watch};

use crate::AppState;
use crate::capture::BackendType;
use crate::follow::{EXPORT_FILE, STATUS_FILE};
use crate::live::tests::{AYAKA, AYAKA_GUID, DILUC, DILUC_GUID, Game, Msg, m};
use crate::monitor::{Monitor, load_keys};
use crate::parts::Parts;

/// Any of the keys in keys/gi.json.
const FIRST_KEY: u16 = 13980;
/// The time in the header of the packet with the key: the client makes its half of the key from it.
const SENT_MS: u64 = 1_700_000_000_000;
/// The server's half of the key, 0x0123456789abcdef, encrypted for private_key_4 of the library.
const SERVER_SEED: &str = "RyGjoXzae8TOPs/isIjo72hQ3SB2FbDS0+1aIYXbWrLk9mOULZ8uhHK37y0J8IuRNphSpyorsrv0RlpbtNXgnsJk/kNjIcaaiDMhC3D2dN1AbPE4mzk1ZKISSmQDRL5LRKM9/Qvn7NeCP9ZnH4qBpkqiSq9Vt/mLXv/nBi164utJNRE0J1Ucab4K0yoV1mTQmggDEshqmMK0qQyqT8qaBn3X3Yor6bpiJugsjYzErAG5I6FjDNRsiqFv+WEtLg4H9PaWxk4gX9QTBIY1UXgDeffFhXSXSkTl4P8QhzMi/yqqKEEH4e3+AFEnsHX3skqP11ettx53WkuEJoCcBbOJfA==";
/// Both halves together.
const SESSION_SEED: u64 = 0xf72e_480a_65b1_d5ef;

/// Mersenne Twister, 64 bits: the first `count` numbers.
fn twister(seed: u64, count: usize) -> Vec<u64> {
    const N: usize = 312;
    let mut state = vec![seed];
    for i in 1..N {
        let last = state[i - 1];
        let next = (last ^ (last >> 62)).wrapping_mul(6_364_136_223_846_793_005);
        state.push(next.wrapping_add(i as u64));
    }
    for i in N..N + count {
        let x = (state[i - N] & !0x7fff_ffff) | (state[i - N + 1] & 0x7fff_ffff);
        let odd = if x & 1 == 1 { 0xb502_6f5a_a966_19e9 } else { 0 };
        state.push(state[i - N + 156] ^ (x >> 1) ^ odd);
    }
    let numbers = state[N..].iter().map(|&(mut x)| {
        x ^= (x >> 29) & 0x5555_5555_5555_5555;
        x ^= (x << 17) & 0x71d6_7fff_eda6_0000;
        x ^= (x << 37) & 0xfff7_eee0_0000_0000;
        x ^ (x >> 43)
    });
    numbers.collect()
}

fn session_key() -> Vec<u8> {
    let numbers = twister(twister(SESSION_SEED, 1)[0], 513);
    numbers[1..].iter().flat_map(|n| n.to_be_bytes()).collect()
}

fn udp(payload: &[u8]) -> Vec<u8> {
    between(22101, 50000, payload)
}

fn between(from: u16, to: u16, payload: &[u8]) -> Vec<u8> {
    let size = 8 + payload.len() as u16;
    let mut packet = vec![0; 12];
    packet.extend([0x08, 0x00, 0x45, 0]);
    packet.extend((20 + size).to_be_bytes());
    packet.extend([0, 0, 0, 0, 64, 17, 0, 0, 10, 0, 0, 1, 10, 0, 0, 2]);
    packet.extend(from.to_be_bytes());
    packet.extend(to.to_be_bytes());
    packet.extend(size.to_be_bytes());
    packet.extend([0, 0]);
    packet.extend(payload);
    packet
}

/// The server's side of one connection.
struct Server {
    key: Vec<u8>,
    next: u32,
    /// The other side, the game itself, talks the same way.
    game: bool,
}

impl Server {
    fn new() -> Self {
        let key = load_keys().unwrap()[&FIRST_KEY].clone();
        Self {
            key,
            next: 0,
            game: false,
        }
    }

    /// The side of the game, after `token`.
    fn game(&self) -> Self {
        Self {
            key: self.key.clone(),
            next: 0,
            game: true,
        }
    }

    fn handshake() -> Vec<u8> {
        let mut payload = [0; 20];
        payload[3] = 0xff;
        udp(&payload)
    }

    /// From here on everything is encrypted with the key of the session.
    fn token(&mut self) -> Vec<Vec<u8>> {
        let packets = self.command(179, m().msg(9, Msg(SERVER_SEED.into())));
        self.key = session_key();
        packets
    }

    /// As many packets as it takes.
    fn command(&mut self, id: u16, body: Msg) -> Vec<Vec<u8>> {
        let header = m().int(3, 77).int(6, SENT_MS).0;
        let mut data = vec![0x45, 0x67];
        data.extend(id.to_be_bytes());
        data.extend((header.len() as u16).to_be_bytes());
        data.extend((body.0.len() as u32).to_be_bytes());
        data.extend(header);
        data.extend(body.0);
        data.extend([0x89, 0xab]);
        for (byte, key) in data.iter_mut().zip(self.key.iter().cycle()) {
            *byte ^= key;
        }
        let pieces: Vec<&[u8]> = data.chunks(300).collect();
        let mut packets = Vec::new();
        for (i, piece) in pieces.iter().enumerate() {
            let mut segment = Vec::new();
            segment.extend(7u32.to_le_bytes()); // conversation
            segment.extend([1, 2, 3, 4]); // the game's own
            segment.extend([81, (pieces.len() - 1 - i) as u8]); // data, pieces left
            segment.extend(1024u16.to_le_bytes()); // window
            segment.extend(0u32.to_le_bytes()); // time
            segment.extend(self.next.to_le_bytes());
            segment.extend(0u32.to_le_bytes()); // acknowledged
            segment.extend((piece.len() as u32).to_le_bytes());
            segment.extend([5, 6, 7, 8]); // the game's own
            segment.extend(*piece);
            packets.push(if self.game {
                between(50000, 22101, &segment)
            } else {
                udp(&segment)
            });
            self.next += 1;
        }
        packets
    }

    /// The game has got everything so far.
    fn acknowledged(&self) -> Vec<Vec<u8>> {
        let mut segment = Vec::new();
        segment.extend(7u32.to_le_bytes()); // conversation
        segment.extend([1, 2, 3, 4]); // the game's own
        segment.extend([82, 0]); // an answer
        segment.extend(1024u16.to_le_bytes()); // window
        segment.extend([0; 8]); // time, number
        segment.extend(self.next.to_le_bytes());
        segment.extend([0; 8]); // length, the game's own
        vec![between(50000, 22101, &segment)]
    }
}

struct Pc {
    monitor: Monitor,
    dir: tempfile::TempDir,
    now: Instant,
    // Without them the monitor sees closed channels.
    _ends: Box<dyn std::any::Any>,
}

impl Pc {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (ui_tx, ui_rx) = mpsc::unbounded_channel();
        let (state_tx, state_rx) = watch::channel(AppState::new());
        let (log_tx, log_rx) = watch::channel(false);
        let export = Some(dir.path().to_path_buf());
        let monitor = Monitor::new(state_tx, ui_rx, log_rx, BackendType::Pcap, export);
        Self {
            monitor: monitor.await.unwrap(),
            dir,
            now: Instant::now(),
            _ends: Box::new((ui_tx, state_rx, log_tx)),
        }
    }

    fn get(&mut self, packets: Vec<Vec<u8>>) {
        packets
            .into_iter()
            .for_each(|p| self.monitor.handle_packet(p, self.now));
    }

    /// Time goes on, second after second.
    fn wait(&mut self, seconds: u64) {
        for _ in 0..seconds {
            self.now += Duration::from_secs(1);
            self.monitor.follow_tick(self.now);
        }
    }

    fn read(&self, file: &str) -> Option<Value> {
        let bytes = fs::read(Path::new(self.dir.path()).join(file)).ok()?;
        Some(serde_json::from_slice(&bytes).unwrap())
    }

    fn status(&self, field: &str) -> Value {
        self.read(STATUS_FILE).unwrap()[field].take()
    }

    fn login(&mut self, server: &mut Server, game: &Game, flower_level: u64) {
        let mut items = m().msg(14, game.artifact(11, game.flowers[0], flower_level));
        for n in 12..20 {
            items = items.msg(14, game.artifact(n, game.flowers[1], 1));
        }
        items = items
            .msg(14, game.weapon(30, 90))
            .msg(14, game.weapon(31, 1));
        let avatars = m()
            .msg(3, game.avatar(AYAKA, AYAKA_GUID, &[11, 30], 80))
            .msg(3, game.avatar(DILUC, DILUC_GUID, &[31], 20));

        self.get(vec![Server::handshake()]);
        self.get(server.token());
        // The network mixes packets up and repeats them.
        let mut stash = server.command(28546, items);
        assert!(stash.len() > 1);
        stash.reverse();
        stash.push(stash[0].clone());
        self.get(stash);
        self.get(server.command(3249, avatars));
    }

    /// Level and owner of the first flower in the file.
    fn flower(&self) -> (Value, Value) {
        let mut good = self.read(EXPORT_FILE).unwrap();
        let artifacts = good["artifacts"].as_array_mut().unwrap();
        assert_eq!(artifacts.len(), 9);
        let mut worn = artifacts.iter_mut().filter(|a| a["location"] != "");
        let mut flower = worn.next().unwrap().take();
        assert!(worn.next().is_none());
        (flower["level"].take(), flower["location"].take())
    }
}

#[tokio::test]
async fn a_login_and_a_change_reach_the_file() {
    let game = Game::new();
    let (mut pc, mut server) = (Pc::new().await, Server::new());
    pc.wait(1);
    assert_eq!(pc.status("phase"), "waiting");

    pc.login(&mut server, &game, 1);
    assert!(pc.read(EXPORT_FILE).is_none(), "the end of the login first");
    pc.wait(4);
    assert_eq!(pc.status("phase"), "saved");
    let good = pc.read(EXPORT_FILE).unwrap();
    assert_eq!(good["format"], "GOOD");
    assert_eq!(good["characters"].as_array().unwrap().len(), 2);
    assert_eq!(good["weapons"].as_array().unwrap().len(), 2);
    assert_eq!(pc.flower(), (0.into(), "KamisatoAyaka".into()));
    assert_eq!(pc.status("uid"), 700_000_001);

    // A broken packet in the middle of the game costs nothing.
    pc.get(vec![udp(&[1, 2]), udp(&[0xff; 40])]);
    pc.get(server.command(500, m().msg(8, game.artifact(11, game.flowers[0], 5))));
    pc.wait(2);
    assert_eq!(pc.flower().0, 0, "the player may go on");
    assert_eq!(pc.status("pending"), true);
    pc.wait(3);
    assert_eq!(pc.flower(), (4.into(), "KamisatoAyaka".into()));
    assert_eq!(pc.status("pending"), false);
}

/// Upgrades without a pause: the file changes on the way, but not between two messages of one action.
#[tokio::test]
async fn a_long_series_reaches_the_file_on_the_way() {
    let game = Game::new();
    let (mut pc, mut server) = (Pc::new().await, Server::new());
    pc.login(&mut server, &game, 1);
    pc.wait(4);
    let flower = |level| m().msg(8, game.artifact(11, game.flowers[0], level));
    let weapon = |level| m().msg(8, game.weapon(30, level));
    for level in 2..17 {
        pc.get(server.command(500, flower(level)));
        pc.wait(1);
        assert_eq!(pc.flower().0, 0, "level {level}: the series goes on");
        pc.now += Duration::from_secs(1);
    }
    pc.get(server.command(500, flower(17)));
    pc.monitor.follow_tick(pc.now);
    assert_eq!(pc.flower().0, 0, "half of an action");
    pc.get(server.command(500, weapon(89)));
    pc.wait(1);
    assert_eq!(pc.flower().0, 16);
    let good = pc.read(EXPORT_FILE).unwrap();
    let mut weapons = good["weapons"].as_array().unwrap().iter();
    assert!(weapons.any(|w| w["level"] == 89), "both halves");
}

#[tokio::test]
async fn the_next_login_begins_from_nothing() {
    let game = Game::new();
    let mut pc = Pc::new().await;
    pc.login(&mut Server::new(), &game, 1);
    pc.wait(4);
    pc.login(&mut Server::new(), &game, 9);
    pc.wait(4);
    assert_eq!(pc.flower().0, 8);
}

#[tokio::test]
async fn started_in_the_middle_of_the_game_is_late() {
    let mut server = Server::new();
    server.token();
    let mut pc = Pc::new().await;
    for _ in 0..300 {
        pc.get(server.command(500, m().int(1, 1)));
    }
    pc.wait(1);
    assert_eq!(pc.status("phase"), "late");
}

/// The game has got a packet and nobody will send it again, but the capture has missed it.
#[tokio::test]
async fn a_missed_packet_does_not_end_the_reading() {
    let game = Game::new();
    let (mut pc, mut server) = (Pc::new().await, Server::new());
    pc.login(&mut server, &game, 1);
    pc.wait(4);
    assert_eq!(pc.status("missed"), 0);

    let flower = |level| m().msg(8, game.artifact(11, game.flowers[0], level));
    let mut upgrade = server.command(500, m().int(1, 1).msg(8, Msg(vec![0; 700])));
    upgrade.remove(1);
    pc.get(upgrade);
    pc.get(server.command(500, flower(5)));
    pc.wait(6);
    assert_eq!(pc.flower().0, 0, "the packet may still come");
    pc.get(server.acknowledged());
    pc.wait(6);
    assert_eq!(pc.flower().0, 4);
    assert_eq!(pc.status("phase"), "saved");
    assert_eq!(pc.status("missed"), 1);

    pc.login(&mut Server::new(), &game, 5);
    pc.wait(4);
    assert_eq!(pc.status("missed"), 0, "the whole stash is here again");
}

/// The player asks for the fights, wins one and stops the recording in the middle of another.
#[tokio::test]
async fn the_fights_are_recorded_only_when_asked() {
    use crate::fight::tests::{
        APPEAR, AYAKA_ENTITY, PROPERTIES, TEAM, UNION, enemy, health, hit, team,
    };
    let stash = Game::new();
    let (mut pc, mut server) = (Pc::new().await, Server::new());
    pc.login(&mut server, &stash, 1);
    pc.wait(4);
    let mut game = server.game();
    let mut fight = |pc: &mut Pc, server: &mut Server, serial| {
        pc.get(server.command(TEAM, team()));
        pc.get(server.command(APPEAR, enemy(1000.0)));
        pc.get(game.command(UNION, hit(AYAKA_ENTITY, 100.0, 100.0, serial)));
        pc.get(server.command(UNION, hit(AYAKA_ENTITY, 100.0, 110.0, serial)));
        pc.get(server.command(PROPERTIES, health(890.0)));
    };
    let folder = pc.dir.path().join("fights");
    let files = || fs::read_dir(&folder).map_or(0, Iterator::count);

    fight(&mut pc, &mut server, 1);
    pc.monitor.take_parts(Parts::STASH);
    assert_eq!(files(), 0);

    pc.monitor
        .take_parts(Parts::read("run stash fights").unwrap());
    fight(&mut pc, &mut server, 2);
    assert_eq!(files(), 0, "the fight goes on");
    pc.monitor.take_parts(Parts::STASH);
    assert_eq!(files(), 1);
    let file = fs::read_dir(&folder).unwrap().next().unwrap().unwrap();
    let file: Value = serde_json::from_slice(&fs::read(file.path()).unwrap()).unwrap();
    assert_eq!(file["cut"], true);
    assert_eq!(file["hits"][0]["damage"], 110.0);
    assert_eq!(file["enemies"][0]["hpAfter"], 890.0);

    fight(&mut pc, &mut server, 3);
    pc.wait(1);
    assert_eq!(files(), 1);
    assert_eq!(pc.status("phase"), "saved", "the stash is not disturbed");
}

/// Only the run is read, and only after the player has asked for it.
#[tokio::test]
async fn the_theater_is_read_only_when_asked() {
    use crate::theater::FILE;
    use crate::theater::tests::{GUID, THEATER, run, table};
    let game = Game::new();
    let (mut pc, mut server) = (Pc::new().await, Server::new());
    pc.login(&mut server, &game, 1);
    pc.wait(4);
    let state = |flowers| m().msg(12, run(flowers, table()));
    pc.get(server.command(THEATER, state(155)));
    pc.wait(1);
    assert!(pc.read(FILE).is_none());

    // In the middle of the game: the next change is enough.
    pc.monitor
        .take_parts(Parts::read("run stash theater").unwrap());
    let mine = run(95, table()).msg(12, m().int(14, AYAKA_GUID).int(10, 2));
    pc.get(server.command(THEATER, m().msg(12, mine)));
    pc.wait(1);
    let file = pc.read(FILE).unwrap();
    assert_eq!(file["flowers"], 95);
    assert_eq!(file["unverified"]["team"][2]["id"], AYAKA);
    assert_eq!(pc.status("theaterLost"), false);
    assert_eq!(pc.status("reads"), serde_json::json!(["stash", "theater"]));
    let text = file.to_string();
    for secret in [GUID, AYAKA_GUID, 700_000_001] {
        assert!(!text.contains(&secret.to_string()));
    }

    pc.get(server.command(THEATER, m().msg(12, m().int(2, 99))));
    pc.wait(1);
    assert_eq!(pc.status("theaterLost"), true);
    pc.monitor.take_parts(Parts::STASH);
    pc.get(server.command(THEATER, state(35)));
    pc.wait(1);
    assert_eq!(pc.status("theaterLost"), false);
    assert_eq!(pc.read(FILE).unwrap()["flowers"], 95);
    assert_eq!(pc.status("phase"), "saved", "the stash is not disturbed");
}

/// Off until it is asked for, and no part of the stash.
#[tokio::test]
async fn today_is_read_only_when_asked() {
    use crate::today::FILE;
    use crate::today::tests::{RESIN, resin};
    let game = Game::new();
    let (mut pc, mut server) = (Pc::new().await, Server::new());
    pc.login(&mut server, &game, 1);
    pc.get(server.command(RESIN, resin(160)));
    pc.wait(4);
    assert!(pc.read(FILE).is_none());
    pc.monitor.take_parts(Parts::read("run today").unwrap());
    pc.get(server.command(RESIN, resin(120)));
    pc.wait(1);
    assert_eq!(pc.read(FILE).unwrap()["resin"]["value"], 120);
    assert_eq!(pc.status("reads"), serde_json::json!(["today"]));
    pc.monitor.take_parts(Parts::STASH);
    pc.get(server.command(RESIN, resin(80)));
    pc.wait(1);
    assert_eq!(pc.read(FILE).unwrap()["resin"]["value"], 120);
}

/// Off means off: nothing of the login is kept, and what was kept before is forgotten.
#[tokio::test]
async fn a_part_that_is_off_is_not_read() {
    let game = Game::new();
    let mut pc = Pc::new().await;
    pc.monitor.take_parts(Parts::default());
    pc.login(&mut Server::new(), &game, 1);
    pc.wait(10);
    assert!(pc.read(EXPORT_FILE).is_none());
    assert_eq!(pc.status("reads"), serde_json::json!([]));
    assert_eq!(pc.status("uid"), Value::Null);

    // The game does not send the stash twice.
    pc.monitor.take_parts(Parts::STASH);
    pc.wait(10);
    assert_eq!(pc.status("phase"), "nextLogin");
    assert!(pc.read(EXPORT_FILE).is_none());

    let mut server = Server::new();
    pc.login(&mut server, &game, 1);
    pc.wait(4);
    assert_eq!(pc.status("phase"), "saved");
    assert_eq!(pc.status("reads"), serde_json::json!(["stash"]));

    // Switched off in the middle of the game: the file stays as it was.
    pc.monitor.take_parts(Parts::default());
    pc.get(server.command(500, m().msg(8, game.artifact(11, game.flowers[0], 9))));
    pc.wait(40);
    assert_eq!(pc.flower().0, 0);
}

#[tokio::test]
async fn nobody_listens_without_the_game() {
    let game = Game::new();
    let mut pc = Pc::new().await;
    pc.monitor.is_game_open = || Some(false);
    pc.monitor.watch_game();
    pc.wait(1);
    assert_eq!(pc.status("listening"), false);
    assert_eq!(pc.status("game"), false);
    assert_eq!(pc.status("phase"), "waiting");

    pc.monitor.is_game_open = || Some(true);
    pc.monitor.watch_game();
    pc.wait(1);
    assert_eq!(pc.status("listening"), true);
    pc.login(&mut Server::new(), &game, 1);
    pc.wait(4);

    // Windows does not always answer.
    pc.monitor.is_game_open = || None;
    pc.monitor.watch_game();
    pc.wait(1);
    assert_eq!(pc.status("listening"), true);

    pc.monitor.is_game_open = || Some(false);
    pc.monitor.watch_game();
    pc.wait(1);
    assert_eq!(pc.status("listening"), false);
    assert_eq!(pc.status("phase"), "saved", "the stash is still here");
}

/// Two on one computer: the second one waits, says why, and begins by itself when the first leaves.
#[tokio::test]
async fn only_one_listens_to_the_game() {
    use crate::turn;
    let mut pc = Pc::new().await;
    let window = turn::take(&pc.monitor.listens_name).unwrap();
    pc.monitor.is_game_open = || Some(true);
    pc.monitor.watch_game();
    pc.wait(1);
    assert_eq!(pc.status("listening"), false);
    assert_eq!(pc.status("taken"), true);
    assert_eq!(pc.status("takenRecords"), false);
    assert_eq!(pc.status("phase"), "waiting", "it is not a failure");

    let records = turn::take(&pc.monitor.records_name).unwrap();
    pc.monitor.watch_game();
    pc.wait(1);
    assert_eq!(pc.status("takenRecords"), true);

    drop((window, records));
    pc.monitor.watch_game();
    pc.wait(1);
    assert_eq!(pc.status("listening"), true);
    assert_eq!(pc.status("taken"), false);
    assert!(turn::is_taken(&pc.monitor.listens_name), "now it is ours");

    pc.monitor.is_game_open = || Some(false);
    pc.monitor.watch_game();
    assert!(!turn::is_taken(&pc.monitor.listens_name));
}

/// With a window there is no folder of the dashboard: the player ticks the fights there.
#[tokio::test]
async fn a_window_records_the_fights_when_ticked() {
    use crate::fight::tests::{
        APPEAR, AYAKA_ENTITY, PROPERTIES, TEAM, UNION, enemy, health, hit, team,
    };
    use crate::{Fights, Message, turn};
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("fights");
    let (_ui_tx, ui_rx) = mpsc::unbounded_channel();
    let (state_tx, state) = watch::channel(AppState::new());
    let (_log_tx, log_rx) = watch::channel(false);
    let monitor = Monitor::new(state_tx, ui_rx, log_rx, BackendType::Pcap, None);
    let mut window = monitor.await.unwrap().fights_to(folder.clone());
    let files = || fs::read_dir(&folder).map_or(0, Iterator::count);
    let at = chrono::Utc::now().timestamp_millis();
    let said = || (state.borrow().fights, state.borrow().fights_saved);

    // Genshin Lab listens.
    let other = turn::take(&window.listens_name).unwrap();
    window.handle_ui_msg(Message::StartCapture);
    assert!(state.borrow().taken && !state.borrow().capturing);
    drop(other);
    window.window_tick(at);
    assert!(!state.borrow().taken);

    window.handle_ui_msg(Message::StartCapture);
    assert!(state.borrow().capturing);
    window.window_tick(at);
    assert_eq!(said(), (Fights::Off, 0));
    assert!(!turn::is_taken(&window.records_name));

    window.handle_ui_msg(Message::RecordFights(true));
    window.window_tick(at);
    assert_eq!(said(), (Fights::Waits, 0));
    assert!(turn::is_taken(&window.records_name));

    let mut server = Server::new();
    let get = |window: &mut Monitor, packets: Vec<Vec<u8>>| {
        for packet in packets {
            window.handle_packet(packet, Instant::now());
        }
    };
    get(&mut window, vec![Server::handshake()]);
    get(&mut window, server.token());
    let mut game = server.game();
    let mut fight = |window: &mut Monitor, server: &mut Server| {
        get(window, server.command(TEAM, team()));
        get(window, server.command(APPEAR, enemy(1000.0)));
        get(
            window,
            game.command(UNION, hit(AYAKA_ENTITY, 100.0, 100.0, 1)),
        );
        get(
            window,
            server.command(UNION, hit(AYAKA_ENTITY, 100.0, 110.0, 1)),
        );
        get(window, server.command(PROPERTIES, health(890.0)));
    };
    fight(&mut window, &mut server);
    window.window_tick(at);
    assert_eq!(said(), (Fights::Records, 0));
    assert_eq!(files(), 0, "the fight goes on");

    // Stopped in the middle: what there is of the fight is kept.
    window.handle_ui_msg(Message::StopCapture);
    window.window_tick(at);
    assert_eq!((said().1, files()), (1, 1));
    assert!(!turn::is_taken(&window.records_name));
    assert!(!turn::is_taken(&window.listens_name));

    window.handle_ui_msg(Message::StartCapture);
    window.handle_ui_msg(Message::RecordFights(false));
    fight(&mut window, &mut server);
    window.window_tick(at);
    assert_eq!(said(), (Fights::Off, 1), "the number is not forgotten");
    assert_eq!(files(), 1);
}

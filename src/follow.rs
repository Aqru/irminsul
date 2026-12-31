//! genshin-lab: unattended export (`--export-dir`).
//!
//! The dashboard starts Irminsul with a folder and nobody touches its window: capture starts by
//! itself, and every login writes the whole stash to [`EXPORT_FILE`]. Next to it [`STATUS_FILE`]
//! says what is going on, so the dashboard can tell the player in words why there is no stash yet
//! (most often: Irminsul was started when the game was already past its login screen).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{fs, io};

use auto_artifactarium::{ConnectionPacket, GamePacket};
use chrono::Utc;
use serde::Serialize;

use crate::parts::Parts;
use crate::quiet::{Repeats, before};

/// The dashboard looks for this text in the exe: an older build would exit on an unknown flag.
const MARKER: &str = "genshin-lab unattended export v1";

pub const EXPORT_FILE: &str = "genshin_export_auto.json";
pub const STATUS_FILE: &str = "irminsul-status.json";

/// Without the login every single packet is an error of the decoder: gigabytes in a long game. The
/// status says it once.
pub const LOG_FILTER: &str = "warn,auto_artifactarium=off,irminsul=info";

/// Items and characters arrive as separate packets right after login.
const LOGIN_QUIET: Duration = Duration::from_secs(3);
/// Upgrades and swaps come in series: the export waits for the end of one.
const LIVE_QUIET: Duration = Duration::from_secs(5);
/// A series that does not end is exported on the way, at the first [`STEP_QUIET`] after this time.
const LIVE_LONGEST: Duration = Duration::from_secs(30);
/// One action may come as two packets (taken off, put on): never between them.
const STEP_QUIET: Duration = Duration::from_secs(1);
/// So many packets in a row without a single readable command: the session key is unknown.
const UNREADABLE_PACKETS: u32 = 300;
/// The game talks, but the stash packets were not recognised in this time after login.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(120);
const HEARTBEAT: Duration = Duration::from_secs(10);
const CAPTURE_RETRY: Duration = Duration::from_secs(10);
const TRAFFIC_STEP: Duration = Duration::from_secs(30);
/// A capture that has started may end at once, again and again. After this time it works.
const CAPTURE_WORKS: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    /// No login seen yet.
    Waiting,
    /// Traffic without a login: the game was already running.
    Late,
    /// Logged in, the stash has not arrived yet.
    Reading,
    /// Switched on when the login was over: the stash comes only with the next one.
    NextLogin,
    /// Logged in, but the traffic can't be read (lost key or a new game version).
    Unreadable,
    Saved,
    CaptureFailed,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Status<'a> {
    /// An elevated copy is not replaced by an update, so a newer dashboard may read this: fields
    /// are only added.
    format: u32,
    phase: Phase,
    /// Milliseconds since the epoch. Older than a few heartbeats: Irminsul is closed.
    updated_at: i64,
    saved_at: Option<i64>,
    /// The last login of the game seen here.
    login_at: Option<i64>,
    /// A change made during the game is seen and not in the stash yet.
    pending: bool,
    /// Whose stash it is: the UID of the account.
    uid: Option<u64>,
    /// When the game was last heard, up to [`TRAFFIC_STEP`] behind. No phase says that it was closed.
    game_at: Option<i64>,
    /// Packets of the server since the login that the capture missed: a change in them is not in the
    /// stash until the next login.
    missed: u64,
    /// The fights are asked for and can't be read: the numbers of this version of the game are not known.
    fights_lost: bool,
    /// The same about the run of the Theater.
    theater_lost: bool,
    /// The same about what is left to do today.
    today_lost: bool,
    /// The game is open. Null: nobody can tell on this PC.
    game: Option<bool>,
    /// The network is being read right now.
    listening: bool,
    /// Another program reads the game, so this one waits.
    taken: bool,
    /// It is a window that records the fights.
    taken_records: bool,
    /// The parts that are really read. A build without this field reads the stash whatever is asked.
    reads: Vec<&'static str>,
    unknown: &'a [String],
    /// Another build than the dashboard's own is replaced when nobody plays.
    exe: Option<PathBuf>,
    error: Option<&'a str>,
}

pub struct Follow {
    dir: PathBuf,
    phase: Phase,
    error: Option<String>,
    saved_at: Option<i64>,
    uid: Option<u64>,
    game_at: Option<(Instant, i64)>,
    missed: u64,
    fights_lost: bool,
    theater_lost: bool,
    today_lost: bool,
    last_export: Option<String>,
    game: Option<bool>,
    listening: bool,
    /// Another program reads the game. Does it record the fights?
    taken: Option<bool>,
    parts: Parts,

    login_at: Option<Instant>,
    unreadable_packets: u32,
    has_items: bool,
    has_characters: bool,
    changed_at: Option<Instant>,
    /// The change that waits is made during the game, not a login.
    live: bool,
    /// The first of the changes that wait.
    live_since: Option<Instant>,
    logged_in_at: Option<i64>,

    status_at: Option<Instant>,
    retry_capture_at: Option<Instant>,
    /// The capture has failed and is started again, but does not count as working yet.
    retried_capture_at: Option<Instant>,
    said: Repeats,
}

impl Follow {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn new(dir: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        tracing::info!("{MARKER}: {}", dir.display());
        Ok(Self {
            dir,
            phase: Phase::Waiting,
            error: None,
            saved_at: None,
            uid: None,
            game_at: None,
            missed: 0,
            fights_lost: false,
            theater_lost: false,
            today_lost: false,
            last_export: None,
            game: None,
            listening: false,
            taken: None,
            parts: Parts::STASH,
            login_at: None,
            unreadable_packets: 0,
            has_items: false,
            has_characters: false,
            changed_at: None,
            live: false,
            live_since: None,
            logged_in_at: None,
            status_at: None,
            retry_capture_at: None,
            retried_capture_at: None,
            said: Repeats::default(),
        })
    }

    fn enter(&mut self, phase: Phase) {
        if self.phase != phase {
            // A failed capture goes there and back at every try and has its own line.
            if self.phase != Phase::CaptureFailed && phase != Phase::CaptureFailed {
                tracing::info!("unattended export: {:?} -> {phase:?}", self.phase);
            }
            self.phase = phase;
            self.status_at = None;
        }
    }

    pub fn parts(&self) -> &Parts {
        &self.parts
    }

    /// What was read of a part that is off now is forgotten. The file with the stash stays: it is the
    /// player's own.
    pub fn on_parts(&mut self, parts: Parts) {
        if self.parts == parts {
            return;
        }
        if self.parts.stash != parts.stash {
            self.has_items = false;
            self.has_characters = false;
            self.changed_at = None;
            self.live = false;
            self.last_export = None;
            self.enter(match (parts.stash, self.login_at) {
                (true, Some(_)) => Phase::NextLogin,
                _ => Phase::Waiting,
            });
        }
        self.parts = parts;
        self.status_at = None;
    }

    /// As it was seen last.
    pub fn game(&self) -> Option<bool> {
        self.game
    }

    pub fn on_game(&mut self, game: Option<bool>, listening: bool) {
        if (self.game, self.listening) != (game, listening) {
            self.game = game;
            self.listening = listening;
            self.status_at = None;
        }
    }

    /// `taken`: another program listens, and does it record the fights?
    pub fn on_taken(&mut self, taken: Option<bool>) {
        if self.taken != taken {
            if self.taken.is_some() != taken.is_some() {
                let who = taken.map_or("nobody else", |_| "another program");
                tracing::info!("{who} listens to the game");
            }
            self.taken = taken;
            self.status_at = None;
        }
    }

    /// The game is closed: a new one begins with a login, and there is nothing to try again.
    pub fn on_game_closed(&mut self) {
        self.login_at = None;
        self.unreadable_packets = 0;
        self.retry_capture_at = None;
        self.retried_capture_at = None;
        if self.phase != Phase::Saved {
            self.error = None;
            self.enter(Phase::Waiting);
        }
    }

    /// Any packet on the ports of the game, readable or not. Only the time is kept.
    pub fn on_traffic(&mut self, now: Instant) {
        if self
            .game_at
            .is_none_or(|(at, _)| now.duration_since(at) >= TRAFFIC_STEP)
        {
            self.game_at = Some((now, Utc::now().timestamp_millis()));
        }
    }

    pub fn on_fights(&mut self, lost: bool) {
        if lost && !self.fights_lost {
            tracing::warn!("fights: they can't be read in this version of the game");
        }
        self.fights_lost = lost;
    }

    pub fn on_theater(&mut self, lost: bool) {
        if self.theater_lost != lost {
            self.theater_lost = lost;
            self.status_at = None;
        }
    }

    pub fn on_today(&mut self, lost: bool) {
        if self.today_lost != lost {
            self.today_lost = lost;
            self.status_at = None;
        }
    }

    /// How many since the login, after every packet.
    pub fn on_missed(&mut self, missed: u64) {
        if self.missed == missed {
            return;
        }
        // The first one is said at once, the number goes along with the heartbeat.
        if missed == 0 {
            tracing::info!("the last game: {} packets were missed", self.missed);
            self.status_at = None;
        } else if self.missed == 0 {
            tracing::warn!("the capture has missed a packet: the stash may be incomplete");
            self.status_at = None;
        }
        self.missed = missed;
    }

    /// Every captured packet that belongs to the game, after decoding.
    pub fn on_packet(&mut self, packet: &GamePacket, now: Instant) {
        match packet {
            GamePacket::Connection(ConnectionPacket::HandshakeRequested) => {
                self.login_at = Some(now);
                self.logged_in_at = Some(Utc::now().timestamp_millis());
                self.unreadable_packets = 0;
                self.has_items = false;
                self.has_characters = false;
                self.changed_at = None;
                if self.parts.stash {
                    self.enter(Phase::Reading);
                }
            }
            GamePacket::Commands(commands) if !commands.is_empty() => {
                self.unreadable_packets = 0;
            }
            GamePacket::Commands(_) => {
                self.unreadable_packets = self.unreadable_packets.saturating_add(1);
                if self.unreadable_packets == UNREADABLE_PACKETS {
                    self.enter(self.unreadable_phase());
                }
            }
            GamePacket::Connection(_) => (),
        }
    }

    fn unreadable_phase(&self) -> Phase {
        if self.login_at.is_some() {
            Phase::Unreadable
        } else {
            Phase::Late
        }
    }

    /// Both halves of this login's stash are here: changes can be put on top.
    pub fn has_snapshot(&self) -> bool {
        self.has_items && self.has_characters
    }

    /// Written down before the export, so whoever reads a new stash already sees whose it is.
    pub fn account(&self) -> Option<u64> {
        self.uid
    }

    pub fn on_account(&mut self, uid: Option<u64>) {
        self.uid = uid;
        self.write_status();
    }

    /// A change during the game. The export of a login does not wait for it, it takes it along.
    pub fn on_change(&mut self, now: Instant) {
        if self.changed_at.is_none() {
            self.live = true;
            self.live_since = Some(now);
            self.status_at = None;
        }
        if self.live {
            self.changed_at = Some(now);
        }
    }

    pub fn on_items(&mut self, now: Instant) {
        self.live = false;
        self.has_items = true;
        self.changed_at = Some(now);
    }

    pub fn on_characters(&mut self, now: Instant) {
        self.live = false;
        self.has_characters = true;
        self.changed_at = Some(now);
    }

    /// Time to export: the whole stash is here and nothing has come for a moment.
    pub fn export_due(&self, now: Instant) -> bool {
        let Some(quiet) = self.changed_at.map(|at| now.duration_since(at)) else {
            return false;
        };
        let long = self
            .live_since
            .is_some_and(|at| now.duration_since(at) >= LIVE_LONGEST);
        self.has_snapshot()
            && match self.live {
                true => quiet >= if long { STEP_QUIET } else { LIVE_QUIET },
                false => quiet >= LOGIN_QUIET,
            }
    }

    /// Replaces the export in one step, so a reader never sees half a file. A failure is tried
    /// again on the next tick. The same stash as last time leaves the file (and its date) alone.
    pub fn export(&mut self, good: String) {
        if self.last_export.as_ref() != Some(&good) {
            if let Err(e) = replace(&self.dir.join(EXPORT_FILE), good.as_bytes()) {
                self.on_export_failed(&format!("can't write the stash: {e}"));
                return;
            }
            self.last_export = Some(good);
        }
        if let Some(silent) = self.said.over("export") {
            tracing::info!("unattended export: works again{}", before(silent));
        }
        self.changed_at = None;
        self.saved_at = Some(Utc::now().timestamp_millis());
        self.error = None;
        self.status_at = None;
        self.enter(Phase::Saved);
    }

    /// It is tried again every second.
    pub fn on_export_failed(&mut self, error: &str) {
        if let Some(silent) = self.said.news("export", error) {
            tracing::error!("unattended export: {error}{}", before(silent));
        }
    }

    pub fn on_capture_failed(&mut self, error: String, now: Instant) {
        if let Some(silent) = self.said.news("capture", &error) {
            tracing::error!("Capture ended: {error}{}", before(silent));
        }
        self.retried_capture_at = None;
        self.error = Some(error);
        self.retry_capture_at = Some(now + CAPTURE_RETRY);
        self.status_at = None;
        self.enter(Phase::CaptureFailed);
    }

    /// True once when a failed capture should be started again.
    pub fn take_capture_retry(&mut self, now: Instant) -> bool {
        let due = self.retry_capture_at.is_some_and(|at| now >= at);
        if due {
            self.retry_capture_at = None;
            self.retried_capture_at = Some(now);
            self.login_at = None;
            self.unreadable_packets = 0;
            self.error = None;
            self.enter(Phase::Waiting);
        }
        due
    }

    pub fn waits_for_retry(&self) -> bool {
        self.retry_capture_at.is_some()
    }

    /// The capture that starts now is one more try after a failure.
    pub fn is_retrying(&self) -> bool {
        self.retried_capture_at.is_some()
    }

    /// Once a second.
    pub fn tick(&mut self, now: Instant) {
        if self.phase == Phase::Reading
            && self
                .login_at
                .is_some_and(|at| now.duration_since(at) >= LOGIN_TIMEOUT)
        {
            self.enter(Phase::Unreadable);
        }
        if self
            .retried_capture_at
            .is_some_and(|at| now.duration_since(at) >= CAPTURE_WORKS)
        {
            self.retried_capture_at = None;
            if let Some(silent) = self.said.over("capture") {
                tracing::info!("Capture works again{}", before(silent));
            }
        }
        if self
            .status_at
            .is_none_or(|at| now.duration_since(at) >= HEARTBEAT)
        {
            self.status_at = Some(now);
            self.write_status();
        }
    }

    fn write_status(&mut self) {
        let status = Status {
            format: 1,
            phase: self.phase,
            updated_at: Utc::now().timestamp_millis(),
            saved_at: self.saved_at,
            login_at: self.logged_in_at,
            pending: self.live && self.changed_at.is_some(),
            uid: self.uid,
            game_at: self.game_at.map(|(_, at)| at),
            missed: self.missed,
            fights_lost: self.fights_lost,
            theater_lost: self.theater_lost,
            today_lost: self.today_lost,
            game: self.game,
            listening: self.listening,
            taken: self.taken.is_some(),
            taken_records: self.taken == Some(true),
            reads: self.parts.names(),
            unknown: &self.parts.unknown,
            exe: std::env::current_exe().ok(),
            error: self.error.as_deref(),
        };
        let written = serde_json::to_vec(&status)
            .map_err(io::Error::from)
            .and_then(|json| replace(&self.dir.join(STATUS_FILE), &json));
        match written {
            Ok(()) => {
                if let Some(silent @ 1..) = self.said.over("status") {
                    let before = before(silent);
                    tracing::info!("unattended export: the status is written again{before}");
                }
            }
            Err(e) => {
                let e = e.to_string();
                if let Some(silent) = self.said.news("status", &e) {
                    let before = before(silent);
                    tracing::warn!("unattended export: can't write the status: {e}{before}");
                }
            }
        }
    }
}

fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use auto_artifactarium::GameCommand;

    use super::*;

    fn command() -> GamePacket {
        GamePacket::Commands(vec![GameCommand {
            command_id: 1,
            header_len: 0,
            data_len: 0,
            proto_data: vec![],
        }])
    }

    fn login() -> GamePacket {
        GamePacket::Connection(ConnectionPacket::HandshakeRequested)
    }

    fn unreadable(follow: &mut Follow, now: Instant) {
        for _ in 0..UNREADABLE_PACKETS {
            follow.on_packet(&GamePacket::Commands(vec![]), now);
        }
    }

    fn status(dir: &Path) -> serde_json::Value {
        serde_json::from_slice(&fs::read(dir.join(STATUS_FILE)).unwrap()).unwrap()
    }

    #[test]
    fn a_login_gives_one_export_when_both_halves_are_here() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = Follow::new(dir.path().join("a b")).unwrap();
        let t = Instant::now();
        f.tick(t);
        assert_eq!(status(&dir.path().join("a b"))["phase"], "waiting");

        f.on_packet(&login(), t);
        f.on_packet(&command(), t);
        f.on_items(t);
        assert!(!f.export_due(t + LOGIN_QUIET), "characters are missing");
        f.on_characters(t + Duration::from_secs(1));
        assert!(!f.export_due(t + LOGIN_QUIET), "still arriving");
        let quiet = t + Duration::from_secs(1) + LOGIN_QUIET;
        assert!(f.export_due(quiet));
        f.export("{}".into());
        assert!(!f.export_due(quiet + LOGIN_QUIET), "exported once");
        f.tick(quiet);
        let folder = dir.path().join("a b");
        assert_eq!(fs::read_to_string(folder.join(EXPORT_FILE)).unwrap(), "{}");
        assert_eq!(status(&folder)["phase"], "saved");
        assert!(status(&folder)["savedAt"].is_i64());
    }

    #[test]
    fn the_status_says_when_the_game_was_last_heard() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = Follow::new(dir.path().into()).unwrap();
        let said = |f: &mut Follow, t: Instant| {
            f.tick(t);
            status(dir.path())["gameAt"].as_i64()
        };
        let t = Instant::now();
        assert_eq!(said(&mut f, t), None);
        f.on_traffic(t);
        let first = said(&mut f, t + HEARTBEAT);
        assert!(first.is_some());

        std::thread::sleep(Duration::from_millis(5));
        f.on_traffic(t + TRAFFIC_STEP - Duration::from_secs(1));
        assert_eq!(said(&mut f, t + HEARTBEAT * 2), first, "too early");
        f.on_traffic(t + TRAFFIC_STEP);
        let second = said(&mut f, t + HEARTBEAT * 3);
        assert!(second > first);
        assert_eq!(said(&mut f, t + HEARTBEAT * 100), second, "silence");
    }

    /// A stash that is saved: the changes after it are made during the game.
    fn in_game(dir: &tempfile::TempDir, t: Instant) -> Follow {
        let mut f = Follow::new(dir.path().into()).unwrap();
        f.on_packet(&login(), t);
        f.on_items(t);
        f.on_characters(t);
        f.on_change(t + Duration::from_secs(1));
        assert!(f.export_due(t + LOGIN_QUIET), "a login does not wait");
        f.export("a".into());
        f
    }

    #[test]
    fn a_short_series_gives_one_export_after_it_ends() {
        let dir = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let mut f = in_game(&dir, t);
        let mut last = t;
        for _ in 0..5 {
            last += LIVE_QUIET / 2;
            f.on_change(last);
            assert!(!f.export_due(last + LIVE_QUIET / 2));
        }
        assert!(f.export_due(last + LIVE_QUIET));
    }

    #[test]
    fn a_long_series_is_exported_on_the_way_but_not_inside_an_action() {
        let dir = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let mut f = in_game(&dir, t);
        for round in 0..2 {
            let start = t + (LIVE_LONGEST + LIVE_QUIET) * round;
            let mut last = start;
            while last < start + LIVE_LONGEST {
                f.on_change(last);
                assert!(!f.export_due(last + STEP_QUIET));
                last += STEP_QUIET * 2;
            }
            f.on_change(last);
            assert!(
                !f.export_due(last + STEP_QUIET / 2),
                "the second half comes"
            );
            assert!(f.export_due(last + STEP_QUIET));
            f.export(format!("series {round}"));
        }
    }

    #[test]
    fn the_status_tells_about_a_change_that_waits() {
        let dir = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let mut f = in_game(&dir, t);
        let status = |f: &mut Follow, now| -> serde_json::Value {
            f.tick(now);
            serde_json::from_slice(&fs::read(dir.path().join(STATUS_FILE)).unwrap()).unwrap()
        };
        let saved = status(&mut f, t);
        assert_eq!(saved["pending"], false);
        assert!(saved["loginAt"].is_i64());
        f.on_change(t);
        assert_eq!(status(&mut f, t)["pending"], true, "at once, not in 10 s");
        f.export("b".into());
        assert_eq!(status(&mut f, t)["pending"], false);
    }

    #[test]
    fn a_new_login_waits_for_its_own_stash() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = Follow::new(dir.path().into()).unwrap();
        let t = Instant::now();
        f.on_packet(&login(), t);
        f.on_items(t);
        f.on_packet(&login(), t);
        f.on_characters(t);
        assert!(
            !f.export_due(t + LOGIN_QUIET),
            "items are from the old login"
        );
    }

    #[test]
    fn the_same_stash_is_not_written_twice() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = Follow::new(dir.path().into()).unwrap();
        f.export("a".into());
        fs::remove_file(dir.path().join(EXPORT_FILE)).unwrap();
        f.export("a".into());
        assert!(!dir.path().join(EXPORT_FILE).exists());
        f.export("b".into());
        assert!(dir.path().join(EXPORT_FILE).exists());
    }

    #[test]
    fn traffic_without_a_login_is_late_and_after_one_is_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = Follow::new(dir.path().into()).unwrap();
        let t = Instant::now();
        unreadable(&mut f, t);
        assert_eq!(f.phase, Phase::Late);
        f.on_packet(&login(), t);
        assert_eq!(f.phase, Phase::Reading);
        unreadable(&mut f, t);
        assert_eq!(f.phase, Phase::Unreadable);
    }

    #[test]
    fn a_readable_command_in_between_is_fine() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = Follow::new(dir.path().into()).unwrap();
        let t = Instant::now();
        f.on_packet(&login(), t);
        for _ in 0..UNREADABLE_PACKETS * 2 {
            f.on_packet(&GamePacket::Commands(vec![]), t);
            f.on_packet(&command(), t);
        }
        assert_eq!(f.phase, Phase::Reading);
        f.tick(t + LOGIN_TIMEOUT);
        assert_eq!(
            f.phase,
            Phase::Unreadable,
            "no stash packets were recognised"
        );
    }

    #[test]
    fn a_failed_capture_is_reported_and_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = Follow::new(dir.path().into()).unwrap();
        let t = Instant::now();
        f.on_capture_failed("no device".into(), t);
        f.tick(t);
        assert_eq!(status(dir.path())["phase"], "captureFailed");
        assert_eq!(status(dir.path())["error"], "no device");
        assert!(!f.take_capture_retry(t));
        assert!(f.take_capture_retry(t + CAPTURE_RETRY));
        assert!(!f.take_capture_retry(t + CAPTURE_RETRY), "once");
    }

    /// What `work` writes to the log.
    fn logged(work: impl FnOnce()) -> String {
        #[derive(Clone, Default)]
        struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl io::Write for Log {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().write(bytes)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        // Another test may write the same line first, with nobody to read it, and tracing would remember
        // it as unwanted for all of them.
        static READER: std::sync::Once = std::sync::Once::new();
        READER.call_once(|| {
            let nowhere = tracing_subscriber::fmt().with_writer(io::sink).finish();
            tracing::subscriber::set_global_default(nowhere).unwrap();
        });
        tracing::callsite::rebuild_interest_cache();
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, work);
        let bytes = log.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn a_day_without_a_capture_is_a_few_lines() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = Follow::new(dir.path().into()).unwrap();
        let start = Instant::now();
        let mut t = start;
        let log = logged(|| {
            // Half a day it can't start, then it starts and ends after 20 seconds.
            for lives in [Duration::ZERO, Duration::from_secs(20)] {
                for _ in 0..2000 {
                    f.on_capture_failed("no device".into(), t);
                    f.tick(t);
                    t += CAPTURE_RETRY;
                    assert!(f.take_capture_retry(t), "still tried every time");
                    assert!(f.is_retrying());
                    f.tick(t);
                    assert_eq!(status(dir.path())["phase"], "waiting");
                    t += lives;
                    f.tick(t);
                }
            }
            f.on_capture_failed("another error".into(), t);
            assert!(f.take_capture_retry(t + CAPTURE_RETRY));
            f.tick(t + CAPTURE_RETRY + CAPTURE_WORKS);
            assert!(!f.is_retrying());
            f.on_capture_failed("another error".into(), t);
        });
        let lines: Vec<_> = log.lines().collect();
        assert_eq!(lines.len(), 4, "{log}");
        assert!(lines[0].ends_with("Capture ended: no device"));
        assert!(lines[1].contains("another error (the previous one was repeated 3999 more times)"));
        assert!(lines[2].ends_with("Capture works again"));
        assert!(lines[3].ends_with("Capture ended: another error"));
    }

    #[test]
    fn a_stash_that_cannot_be_written_is_said_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = Follow::new(dir.path().into()).unwrap();
        // A folder in the place of the file.
        let blocked = dir.path().join(EXPORT_FILE);
        fs::create_dir(&blocked).unwrap();
        let log = logged(|| {
            for _ in 0..100 {
                f.export("a".into());
            }
            fs::remove_dir(&blocked).unwrap();
            f.export("a".into());
        });
        assert_eq!(log.matches("can't write the stash").count(), 1, "{log}");
        assert!(log.contains("works again (the previous one was repeated 99 more times)"));
        assert_eq!(fs::read_to_string(&blocked).unwrap(), "a");
    }
}

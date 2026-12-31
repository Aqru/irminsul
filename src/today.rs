//! genshin-lab: what is left to do today, as the server tells it: resin, commissions, and how far the
//! player is in the seasons of the Spiral Abyss, the Imaginarium Theater and Stygian Onslaught.
//!
//! Every part comes at each login, resin and commissions also when they change. Only counts and ids
//! of the seasons go to the file. What has not come or is not understood is not in it: no zeros
//! and no guesses. The UID says whose it is: two may play on one PC. No guid and no name is in it.
//!
//! Where the numbers are was found by comparing four logins of one evening with pictures of the
//! screen, version 7.3 of the game. They change with the versions, so they are data and not code.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::{fs, io};

use serde::{Deserialize, Serialize};

use crate::fight::wire::Message;

pub const FILE: &str = "today.json";
const SCHEMA: u32 = 1;
/// One point of resin takes eight minutes.
const POINT_MS: i64 = 480_000;
const FULL: u64 = 200;
/// The resin comes in the first seconds after a login.
const RESIN_MS: i64 = 180_000;
const COMMISSIONS: u64 = 4;
const STARS: u64 = 36;

#[derive(Deserialize)]
struct Fields {
    game: String,
    union: UnionAt,
    resin: ResinAt,
    clock: ClockAt,
    commissions: CommissionsAt,
    abyss: AbyssAt,
    theater: TheaterAt,
    stygian: StygianAt,
}

/// A bundle: other messages, each with its number.
#[derive(Deserialize)]
struct UnionAt {
    command: u16,
    item: u32,
    id: u32,
    body: u32,
}

/// One of the many properties of the player.
#[derive(Deserialize)]
struct ResinAt {
    command: u16,
    list: u32,
    key: u32,
    is: u64,
    value: u32,
    count: u32,
}

#[derive(Deserialize)]
struct ClockAt {
    command: u16,
    value: u32,
    next: u32,
}

#[derive(Deserialize)]
struct CommissionsAt {
    command: u16,
    done: u32,
}

#[derive(Deserialize)]
struct AbyssAt {
    command: u16,
    season: u32,
    stars: u32,
}

/// Two fields for one number: they were equal all the time, and which one is right is not known. So
/// it is taken only while they agree.
#[derive(Deserialize)]
struct TheaterAt {
    command: u16,
    record: u32,
    season: u32,
    difficulty: u32,
    acts: [u32; 2],
    stars: u32,
}

#[derive(Deserialize)]
struct StygianAt {
    command: u16,
    record: u32,
    season: u32,
    difficulty: [u32; 2],
    seconds: u32,
}

static FIELDS: LazyLock<Fields> =
    LazyLock::new(|| serde_json::from_str(include_str!("today-7.3.json")).expect("today-7.3.json"));

/// `at` everywhere: when the game has said it, milliseconds since the epoch, also when it is the same.
#[derive(Debug, Default, Deserialize, Serialize)]
struct State {
    /// None: the stash is not read, so nobody knows.
    #[serde(skip_serializing_if = "Option::is_none")]
    uid: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resin: Option<Resin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    commissions: Option<Commissions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    abyss: Option<Abyss>,
    #[serde(skip_serializing_if = "Option::is_none")]
    theater: Option<Theater>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stygian: Option<Stygian>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Resin {
    value: u64,
    at: i64,
    /// When the next point comes. None: the bar is full, or the game has not said.
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<i64>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Commissions {
    done: u64,
    of: u64,
    at: i64,
}

#[derive(Debug, Deserialize, Serialize)]
struct Abyss {
    season: u64,
    stars: u64,
    of: u64,
    at: i64,
}

#[derive(Debug, Deserialize, Serialize)]
struct Theater {
    season: u64,
    difficulty: u64,
    acts: u64,
    stars: u64,
    at: i64,
}

#[derive(Debug, Deserialize, Serialize)]
struct Stygian {
    season: u64,
    difficulty: u64,
    seconds: u64,
    at: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct File<'a> {
    schema_version: u32,
    recorder: &'static str,
    /// The version of the game the fields are known for.
    fields: &'a str,
    #[serde(flatten)]
    state: &'a State,
}

/// What of the file of an earlier run has to be the same to go on with it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Kept {
    schema_version: u32,
    fields: String,
    #[serde(flatten)]
    state: State,
}

fn same(message: Message, [one, other]: [u32; 2]) -> Option<u64> {
    let value = message.int(one)?;
    (message.int(other) == Some(value)).then_some(value)
}

fn resin(body: Message) -> Option<u64> {
    let f = &FIELDS.resin;
    body.messages(f.list)
        .find(|one| one.int(f.key) == Some(f.is))
        // An empty bar is a value without a count.
        .and_then(|one| one.message(f.value))
        .map(|value| value.int(f.count).unwrap_or(0))
        .filter(|&value| value < 10_000)
}

fn abyss(body: Message, at: i64) -> Option<Abyss> {
    let f = &FIELDS.abyss;
    let stars = body.int(f.stars).filter(|&n| n <= STARS)?;
    let season = body.int(f.season).filter(|&n| (1..10_000).contains(&n))?;
    Some(Abyss {
        season,
        stars,
        of: STARS,
        at,
    })
}

fn theater(body: Message, at: i64) -> Option<Theater> {
    let f = &FIELDS.theater;
    let record = body.message(f.record)?;
    Some(Theater {
        season: record.int(f.season).filter(|&n| (1..1000).contains(&n))?,
        difficulty: record.int(f.difficulty).filter(|&n| n < 10_000)?,
        acts: same(record, f.acts).filter(|&n| n <= 12)?,
        stars: record.int(f.stars).filter(|&n| n <= 12)?,
        at,
    })
}

fn stygian(body: Message, at: i64) -> Option<Stygian> {
    let f = &FIELDS.stygian;
    let record = body.message(f.record)?;
    Some(Stygian {
        season: record.int(f.season).filter(|&n| n < 100_000_000)?,
        difficulty: same(record, f.difficulty).filter(|&n| (1..=9).contains(&n))?,
        seconds: record.int(f.seconds).filter(|&n| n < 3600)?,
        at,
    })
}

pub struct Today {
    path: PathBuf,
    state: State,
    /// Of the login, while the resin has not come after it.
    waits_since: Option<i64>,
}

impl Today {
    pub fn new(dir: &Path) -> Self {
        let path = dir.join(FILE);
        // In the middle of the game only the resin comes again: the rest stays as it was said.
        let kept = fs::read(&path).ok();
        let kept = kept.and_then(|json| serde_json::from_slice::<Kept>(&json).ok());
        let state = kept
            .filter(|k| k.schema_version == SCHEMA && k.fields == FIELDS.game)
            .map(|k| k.state)
            .unwrap_or_default();
        Self {
            path,
            state,
            waits_since: None,
        }
    }

    /// It may be another account. Everything is said again in a moment, and until then the file stays.
    pub fn on_login(&mut self, at: i64) {
        self.state = State::default();
        self.waits_since = Some(at);
    }

    pub fn on_game_closed(&mut self) {
        self.waits_since = None;
    }

    /// It can't be read: the game has been updated and calls everything by other numbers.
    pub fn is_lost(&self, at: i64) -> bool {
        self.waits_since.is_some_and(|login| at - login > RESIN_MS)
    }

    pub fn on_account(&mut self, uid: Option<u64>) {
        if uid.is_some() && self.state.uid != uid {
            if self.state.uid.is_some() {
                self.state = State::default();
            }
            self.state.uid = uid;
            self.write();
        }
    }

    pub fn on_command(&mut self, at: i64, command: u16, body: &[u8]) {
        let union = &FIELDS.union;
        if command != union.command {
            self.read(at, command, || Message::new(body));
            return;
        }
        for item in Message::new(body)
            .into_iter()
            .flat_map(|m| m.messages(union.item))
        {
            if let Some(id) = item.int(union.id).and_then(|id| u16::try_from(id).ok()) {
                self.read(at, id, || item.message(union.body));
            }
        }
    }

    fn read<'a>(&mut self, at: i64, command: u16, body: impl FnOnce() -> Option<Message<'a>>) {
        let f = &*FIELDS;
        let known = [
            f.resin.command,
            f.clock.command,
            f.commissions.command,
            f.abyss.command,
            f.theater.command,
            f.stygian.command,
        ];
        if !known.contains(&command) {
            return;
        }
        let Some(body) = body() else {
            return;
        };
        let state = &mut self.state;
        if command == f.resin.command {
            // Most of the time it is about another property.
            let Some(value) = resin(body) else { return };
            let next = state.resin.as_ref().and_then(|r| r.next);
            let next = next.filter(|&next| next > at && value < FULL);
            state.resin = Some(Resin { value, at, next });
            self.waits_since = None;
        } else if command == f.clock.command {
            // A full bar has no clock.
            let (Some(next), value) = (body.int(f.clock.next), body.int(f.clock.value)) else {
                return;
            };
            let next = i64::try_from(next).unwrap_or(0).saturating_mul(1000);
            // The clocks of the PC and of the game may differ a little.
            let value = value.unwrap_or(0);
            if value >= FULL || !(at - 60_000..=at + POINT_MS + 60_000).contains(&next) {
                return;
            }
            state.resin = Some(Resin {
                value,
                at,
                next: Some(next),
            });
        } else if command == f.commissions.command {
            let done = body.int(f.commissions.done).unwrap_or(0);
            state.commissions = (done <= COMMISSIONS).then_some(Commissions {
                done,
                of: COMMISSIONS,
                at,
            });
        } else if command == f.abyss.command {
            state.abyss = abyss(body, at);
        } else if command == f.theater.command {
            state.theater = theater(body, at);
        } else {
            state.stygian = stygian(body, at);
        }
        self.write();
    }

    fn write(&self) {
        let file = File {
            schema_version: SCHEMA,
            recorder: concat!("irminsul ", env!("CARGO_PKG_VERSION")),
            fields: &FIELDS.game,
            state: &self.state,
        };
        let unfinished = self.path.with_extension("tmp");
        let written = serde_json::to_vec(&file)
            .map_err(io::Error::from)
            .and_then(|json| fs::write(&unfinished, json))
            .and_then(|()| fs::rename(&unfinished, &self.path));
        if let Err(e) = written {
            tracing::error!("today: can't be written: {e}");
        }
    }
}

#[cfg(test)]
pub mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::fight::tests::UNION;
    use crate::live::tests::{Msg, m};

    /// Made by hand, all the numbers are invented.
    pub const RESIN: u16 = 6427;
    const CLOCK: u16 = 6662;
    const NOON: i64 = 1_700_000_000_000;

    pub fn resin(value: u64) -> Msg {
        let one = |key, value| m().int(1, key).msg(2, m().int(2, value).int(4, value));
        m().msg(8, one(10_016, 777)).msg(8, one(10_020, value))
    }

    struct Pc {
        dir: tempfile::TempDir,
        today: Today,
    }

    impl Pc {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let today = Today::new(dir.path());
            Self { dir, today }
        }

        fn get(&mut self, at: i64, command: u16, body: Msg) {
            self.today.on_command(at, command, &body.0);
        }

        fn login(&mut self) {
            self.today.on_login(NOON);
            self.get(NOON, RESIN, resin(160));
            self.get(NOON, 26_810, m().int(2, 3));
            self.get(NOON, 2214, m().int(6, 33).int(7, 12).int(11, 91));
            let record = m()
                .int(1, 21)
                .int(12, 7)
                .int(203, 5)
                .int(626, 7)
                .int(1548, 6);
            self.get(NOON, 7896, m().msg(15, record));
            let record = m().int(31, 4).int(37, 4).int(38, 95).int(39, 12_345);
            self.get(NOON, 25_603, m().msg(6, record));
        }

        fn file(&self) -> Value {
            serde_json::from_slice(&fs::read(self.dir.path().join(FILE)).unwrap()).unwrap()
        }
    }

    #[test]
    fn a_message_in_a_bundle_is_heard() {
        let mut pc = Pc::new();
        pc.login();
        let item = m().msg(1, resin(120)).int(10, RESIN.into());
        pc.get(NOON + 1000, UNION, m().msg(10, item));
        assert_eq!(pc.file()["resin"], json!({"value": 120, "at": NOON + 1000}));
    }

    #[test]
    fn a_login_tells_everything() {
        let mut pc = Pc::new();
        pc.login();
        assert_eq!(
            pc.file(),
            json!({
                "schemaVersion": 1, "recorder": concat!("irminsul ", env!("CARGO_PKG_VERSION")), "fields": "7.3",
                "resin": {"value": 160, "at": NOON},
                "commissions": {"done": 3, "of": 4, "at": NOON},
                "abyss": {"season": 91, "stars": 33, "of": 36, "at": NOON},
                "theater": {"season": 21, "difficulty": 5, "acts": 7, "stars": 6, "at": NOON},
                "stygian": {"season": 12_345, "difficulty": 4, "seconds": 95, "at": NOON},
            })
        );
    }

    #[test]
    fn resin_has_a_clock_until_it_is_full() {
        let mut pc = Pc::new();
        let next = NOON + 300_000;
        let clock = |value, next: i64| m().int(5, value).int(6, next as u64 / 1000);
        pc.get(NOON, CLOCK, clock(160, next));
        assert_eq!(
            pc.file()["resin"],
            json!({"value": 160, "at": NOON, "next": next})
        );
        // Spent: the clock goes on. An empty bar has no count.
        pc.get(
            NOON + 1,
            RESIN,
            m().msg(8, m().int(1, 10_020).msg(2, m().int(1, 9))),
        );
        assert_eq!(
            pc.file()["resin"],
            json!({"value": 0, "at": NOON + 1, "next": next})
        );
        // The time of the point has gone by, and the new one is not said yet.
        pc.get(next + 1, RESIN, resin(1));
        assert_eq!(pc.file()["resin"], json!({"value": 1, "at": next + 1}));
        pc.get(NOON, CLOCK, clock(199, next));
        pc.get(NOON + 2, CLOCK, m());
        pc.get(NOON + 2, RESIN, resin(200));
        assert_eq!(pc.file()["resin"], json!({"value": 200, "at": NOON + 2}));
        // Not a time that can be, and a property that is not the resin.
        pc.get(NOON + 3, CLOCK, clock(5, NOON + 9_000_000));
        pc.get(
            NOON + 3,
            RESIN,
            m().msg(8, m().int(1, 10_016).msg(2, m().int(4, 5))),
        );
        assert_eq!(pc.file()["resin"]["at"], NOON + 2);
    }

    #[test]
    fn what_is_not_understood_is_not_in_the_file() {
        let mut pc = Pc::new();
        pc.login();
        pc.get(NOON, 26_810, m().int(2, 5));
        pc.get(NOON, 2214, m().int(11, 91));
        pc.get(
            NOON,
            7896,
            m().msg(
                15,
                m().int(1, 21)
                    .int(12, 7)
                    .int(203, 5)
                    .int(626, 6)
                    .int(1548, 6),
            ),
        );
        pc.get(NOON, 25_603, m());
        let file = pc.file();
        for part in ["commissions", "abyss", "theater", "stygian"] {
            assert_eq!(file.get(part), None, "{part}");
        }
        assert_eq!(file["resin"]["value"], 160);
        // A new day: the field is not there.
        pc.get(NOON + 5, 26_810, m());
        assert_eq!(
            pc.file()["commissions"],
            json!({"done": 0, "of": 4, "at": NOON + 5})
        );
    }

    #[test]
    fn two_accounts_on_one_pc_are_told_apart() {
        let mut pc = Pc::new();
        pc.login();
        assert_eq!(pc.file().get("uid"), None);
        pc.today.on_account(Some(700_000_001));
        assert_eq!(pc.file()["uid"], 700_000_001);
        assert_eq!(pc.file()["resin"]["value"], 160);
        pc.today = Today::new(pc.dir.path());
        pc.get(NOON + 7, RESIN, resin(120));
        assert_eq!(pc.file()["uid"], 700_000_001);
        // Turned on again after the other one has played.
        pc.today.on_account(Some(700_000_002));
        assert_eq!(pc.file()["uid"], 700_000_002);
        assert_eq!(pc.file().get("resin"), None);
        // Another login: until the stash has come nobody knows whose it is.
        pc.login();
        assert_eq!(pc.file().get("uid"), None);
    }

    #[test]
    fn no_resin_after_a_login_means_other_numbers() {
        let mut pc = Pc::new();
        assert!(!pc.today.is_lost(NOON + RESIN_MS * 9), "nobody plays");
        pc.today.on_login(NOON);
        assert!(!pc.today.is_lost(NOON + RESIN_MS));
        assert!(pc.today.is_lost(NOON + RESIN_MS + 1));
        pc.get(NOON + RESIN_MS + 2, RESIN, resin(1));
        assert!(!pc.today.is_lost(NOON + RESIN_MS * 9));
        pc.today.on_login(NOON);
        pc.today.on_game_closed();
        assert!(!pc.today.is_lost(NOON + RESIN_MS * 9));
    }

    #[test]
    fn a_restart_keeps_the_seasons_and_another_login_does_not() {
        let mut pc = Pc::new();
        pc.login();
        pc.today = Today::new(pc.dir.path());
        pc.get(NOON + 7, RESIN, resin(120));
        assert_eq!(pc.file()["abyss"]["stars"], 33);
        assert_eq!(pc.file()["resin"]["value"], 120);
        pc.today.on_login(NOON + 8);
        pc.get(NOON + 9, RESIN, resin(40));
        assert_eq!(pc.file().get("abyss"), None);
    }
}

//! genshin-lab: the run of the Imaginarium Theater, as the server tells it.
//!
//! One message has the whole state. It comes when the player opens the run and after every change,
//! never at the login. Only ids of the game and counts go to the file: the dashboard knows the names
//! and what to advise. No guid, UID or name is in it.
//!
//! Where the numbers are was found by comparing 133 messages of one evening with pictures of the
//! screen, version 7.3 of the game. They change with the versions, so they are data and not code.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::{fs, io};

use serde::{Deserialize, Serialize};

use crate::fight::profile::PROFILE;
use crate::fight::wire::Message;

pub const FILE: &str = "theater.json";
const SCHEMA: u32 = 1;
/// The game names the team on the scene as soon as the world has loaded.
const TEAM_MS: i64 = 180_000;

#[derive(Deserialize)]
struct Fields {
    game: String,
    command: u16,
    run: u32,
    act: u32,
    passed: u32,
    flowers: u32,
    waiting: Waiting,
    team: Team,
    blessings: Blessings,
    table: u32,
    refreshes: u32,
    cards: Cards,
}

#[derive(Deserialize)]
struct Waiting {
    list: u32,
    id: u32,
}

#[derive(Deserialize)]
struct Team {
    list: u32,
    guid: u32,
    spent: u32,
}

#[derive(Deserialize)]
struct Blessings {
    list: u32,
    branch: u32,
    step: u32,
}

#[derive(Deserialize)]
struct Cards {
    list: u32,
    what: u32,
    id: u32,
    tag: u32,
    price: u32,
}

static FIELDS: LazyLock<Fields> = LazyLock::new(|| {
    serde_json::from_str(include_str!("theater-7.3.json")).expect("theater-7.3.json")
});

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Run {
    /// From 1.
    act: u64,
    passed: u64,
    flowers: u64,
    refreshes: u64,
    cards: Vec<Card>,
    /// Branches of the blessings that are taken: the game also names those that are not, without a step.
    blessings: Vec<u64>,
    unverified: Unverified,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct Card {
    /// A fight or a character: the ranges of the ids do not meet.
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag: Option<u64>,
    /// 0: nothing to pay, a fight too.
    price: u64,
}

/// Not everything here was the same as on the pictures: for a comparison, not for advice.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct Unverified {
    /// Characters that have not come yet.
    waiting: Vec<u64>,
    team: Vec<Actor>,
    steps: Vec<Step>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct Actor {
    /// None: not of the stash (lent or on trial), or the stash is not read.
    id: Option<u32>,
    /// Vigor that is gone, not what is left.
    spent: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct Step {
    branch: u64,
    step: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct File<'a> {
    schema_version: u32,
    recorder: &'static str,
    /// The version of the game the fields are known for.
    fields: &'a str,
    /// When it became so, milliseconds since the epoch. An old one is not a silent one: nothing comes
    /// while nothing changes, and the status says whether anybody listens.
    changed_at: i64,
    #[serde(flatten)]
    run: &'a Run,
}

fn is_character(id: u64) -> bool {
    (10_000_002..10_010_000).contains(&id)
}

/// The table of a run that is over or not begun: it is laid, and nobody and nothing is at it. Without
/// the table it may as well be a new version of the game, where everything has other numbers.
fn is_empty(run: Message) -> bool {
    let f = &*FIELDS;
    [f.act, f.passed, f.flowers]
        .iter()
        .all(|&field| run.int(field).unwrap_or(0) == 0)
        && [f.team.list, f.waiting.list]
            .iter()
            .all(|&list| run.messages(list).next().is_none())
        && run
            .message(f.table)
            .is_some_and(|table| table.messages(f.cards.list).next().is_none())
}

/// Err: it looks like something else, so nothing of it is true.
fn read(run: Message, character: impl Fn(u64) -> Option<u32>) -> Result<Run, &'static str> {
    let f = &*FIELDS;
    let count = |message: Message, field| message.int(field).unwrap_or(0);
    let (act, passed) = (count(run, f.act), count(run, f.passed));
    if !(1..=10).contains(&act) {
        return Err("the act");
    }
    if passed > act || act - passed > 1 {
        return Err("passed acts");
    }
    let table = run.message(f.table).ok_or("no table")?;
    let (flowers, refreshes) = (count(run, f.flowers), count(table, f.refreshes));
    if flowers > 9999 || refreshes > 99 {
        return Err("flowers or refreshes");
    }

    let mut cards = Vec::new();
    for card in table.messages(f.cards.list) {
        let card = Card {
            id: card
                .message(f.cards.what)
                .and_then(|what| what.int(f.cards.id)),
            tag: card.ints(f.cards.tag).next(),
            price: count(card, f.cards.price),
        };
        if (card.id, card.tag) == (None, None) || card.price > 999 {
            return Err("a card");
        }
        cards.push(card);
    }
    if cards.len() > 12 {
        return Err("too many cards");
    }

    let waiting: Vec<u64> = run
        .messages(f.waiting.list)
        .map(|one| count(one, f.waiting.id))
        .collect();
    if !waiting.iter().all(|&id| is_character(id)) {
        return Err("who waits");
    }

    let mut steps: Vec<Step> = run
        .messages(f.blessings.list)
        .map(|one| Step {
            branch: count(one, f.blessings.branch),
            step: count(one, f.blessings.step),
        })
        .collect();
    if !steps
        .iter()
        .all(|s| (1..1000).contains(&s.branch) && s.step <= 20)
    {
        return Err("a blessing");
    }
    steps.sort_unstable_by_key(|s| s.branch);

    let mut team = Vec::new();
    for one in run.messages(f.team.list) {
        let (guid, spent) = (count(one, f.team.guid), count(one, f.team.spent));
        if guid == 0 || spent > 20 {
            return Err("the team");
        }
        team.push(Actor {
            id: character(guid),
            spent,
        });
    }

    Ok(Run {
        act,
        passed,
        flowers,
        refreshes,
        cards,
        blessings: steps
            .iter()
            .filter(|s| s.step > 0)
            .map(|s| s.branch)
            .collect(),
        unverified: Unverified {
            waiting,
            team,
            steps,
        },
    })
}

pub struct Theater {
    path: PathBuf,
    /// What the file says now.
    last: Option<Run>,
    login_at: Option<i64>,
    /// Since the login: the game has named the team by the number we know.
    is_known_game: bool,
    is_strange: bool,
}

impl Theater {
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join(FILE),
            last: None,
            login_at: None,
            is_known_game: false,
            is_strange: false,
        }
    }

    pub fn on_login(&mut self, at: i64) {
        self.login_at = Some(at);
        self.is_known_game = false;
        self.is_strange = false;
    }

    pub fn on_game_closed(&mut self) {
        self.login_at = None;
    }

    /// The run can't be read: the game has been updated and calls everything by other numbers.
    pub fn is_lost(&self, at: i64) -> bool {
        let silent = self.login_at.is_some_and(|login| at - login > TEAM_MS);
        self.is_strange || (silent && !self.is_known_game)
    }

    /// `character`: whose guid it is, as far as the stash knows.
    pub fn on_command(
        &mut self,
        at: i64,
        command: u16,
        body: &[u8],
        character: impl Fn(u64) -> Option<u32>,
    ) {
        self.is_known_game |= command == PROFILE.team.command;
        if command != FIELDS.command {
            return;
        }
        // Without a run there is nothing to tell. The last one stays in the file.
        let Some(run) = Message::new(body).and_then(|m| m.message(FIELDS.run)) else {
            return;
        };
        if is_empty(run) {
            return;
        }
        match read(run, character) {
            Ok(run) => {
                self.is_strange = false;
                if self.last.as_ref() != Some(&run) {
                    self.write(at, run);
                }
            }
            Err(what) => {
                // What is wrong and never the value.
                if !self.is_strange {
                    tracing::warn!("theater: not understood: {what}");
                }
                self.is_strange = true;
            }
        }
    }

    fn write(&mut self, at: i64, run: Run) {
        let file = File {
            schema_version: SCHEMA,
            recorder: concat!("irminsul ", env!("CARGO_PKG_VERSION")),
            fields: &FIELDS.game,
            changed_at: at,
            run: &run,
        };
        let unfinished = self.path.with_extension("tmp");
        let written = serde_json::to_vec(&file)
            .map_err(io::Error::from)
            .and_then(|json| fs::write(&unfinished, json))
            .and_then(|()| fs::rename(&unfinished, &self.path));
        match written {
            Ok(()) => self.last = Some(run),
            Err(e) => tracing::error!("theater: can't be written: {e}"),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::live::tests::{Msg, m};

    pub const THEATER: u16 = 4999;
    pub const GUID: u64 = 0x00c0_ffee_0000_0001;

    /// Made by hand, all the numbers are invented.
    pub fn table() -> Msg {
        let card = |what: Msg| m().msg(2, what);
        m().int(6, 3)
            .msg(13, card(m().int(2, 943)))
            .msg(13, card(m().int(2, 7)).int(3, 41).int(14, 60))
            .msg(13, card(m().int(2, 10_000_030)).int(14, 80))
            .msg(13, m().int(3, 86))
    }

    pub fn run(flowers: u64, table: Msg) -> Msg {
        m().int(2, 4)
            .int(10, 3)
            .int(9, flowers)
            .msg(15, table)
            .msg(1, m().int(14, 10_000_054).int(15, 2))
            .msg(7, m().int(1, 12).int(2, 1))
            .msg(7, m().int(1, 1))
            .msg(12, m().int(14, GUID).int(10, 1))
            .msg(12, m().int(14, 77))
    }

    struct Pc {
        dir: tempfile::TempDir,
        theater: Theater,
    }

    impl Pc {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let theater = Theater::new(dir.path());
            Self { dir, theater }
        }

        fn get(&mut self, at: i64, run: Msg) {
            let who = |guid| (guid == GUID).then_some(10_000_002);
            self.theater
                .on_command(at, THEATER, &m().msg(12, run).0, who);
        }

        fn text(&self) -> Option<String> {
            fs::read_to_string(self.dir.path().join(FILE)).ok()
        }

        fn file(&self) -> Value {
            serde_json::from_str(&self.text().unwrap()).unwrap()
        }
    }

    #[test]
    fn the_whole_run_is_in_the_file() {
        let mut pc = Pc::new();
        pc.get(1000, run(155, table()));
        assert_eq!(
            pc.file(),
            json!({
                "schemaVersion": 1, "recorder": concat!("irminsul ", env!("CARGO_PKG_VERSION")), "fields": "7.3", "changedAt": 1000,
                "act": 4, "passed": 3, "flowers": 155, "refreshes": 3,
                "cards": [
                    {"id": 943, "price": 0}, {"id": 7, "tag": 41, "price": 60},
                    {"id": 10_000_030, "price": 80}, {"tag": 86, "price": 0},
                ],
                "blessings": [12],
                "unverified": {
                    "waiting": [10_000_054],
                    "team": [{"id": 10_000_002, "spent": 1}, {"id": null, "spent": 0}],
                    "steps": [{"branch": 1, "step": 0}, {"branch": 12, "step": 1}],
                },
            })
        );
        assert!(!pc.text().unwrap().contains(&GUID.to_string()));
    }

    #[test]
    fn the_time_is_of_the_change() {
        let mut pc = Pc::new();
        pc.get(1000, run(155, table()));
        pc.get(2000, run(155, table()));
        assert_eq!(pc.file()["changedAt"], 1000);
        pc.get(3000, run(95, table()));
        assert_eq!(pc.file()["changedAt"], 3000);
        assert_eq!(pc.file()["flowers"], 95);
        // The menu of the Theater without a run.
        pc.theater
            .on_command(4000, THEATER, &m().int(3, 1).0, |_| None);
        // It is over.
        pc.get(5000, m().msg(15, m().int(6, 3)));
        assert_eq!(pc.file()["flowers"], 95);
        assert_eq!(pc.file()["changedAt"], 3000);
        assert!(!pc.theater.is_lost(5000));
    }

    #[test]
    fn half_understood_is_not_written() {
        let mut pc = Pc::new();
        pc.get(1000, run(155, table()));
        let before = pc.text();
        let strange = [
            m(),                                                // no table
            m().msg(15, table()),                               // cards of no act
            m().int(2, 4).int(10, 3),                           // no table
            m().int(2, 11).int(10, 10).msg(15, table()),        // act 11
            m().int(2, 7).int(10, 3).msg(15, table()),          // three acts at once
            run(70_000, table()),                               // flowers
            run(155, table().msg(13, m().int(14, 60))),         // a card of nothing
            run(155, table()).msg(1, m().int(14, 5)),           // not a character
            run(155, table()).msg(7, m().int(1, 5).int(2, 99)), // a step
            run(155, table()).msg(12, m().int(10, 1)),          // nobody
        ];
        for (i, one) in strange.into_iter().enumerate() {
            pc.get(2000, one);
            assert!(pc.theater.is_lost(2000), "{i}");
            assert_eq!(pc.text(), before, "{i}");
            pc.get(3000, run(155, table()));
            assert!(!pc.theater.is_lost(3000), "{i}");
        }
        // Not even a message.
        pc.theater
            .on_command(5000, THEATER, &[0x62, 0xff], |_| None);
        assert_eq!(pc.text(), before);
    }

    /// The numbers of the commands are new too: the run would never come, and nobody would know why.
    #[test]
    fn a_new_version_of_the_game_is_noticed_without_a_run() {
        let mut pc = Pc::new();
        assert!(!pc.theater.is_lost(TEAM_MS * 9), "nobody plays");
        pc.theater.on_login(0);
        assert!(!pc.theater.is_lost(TEAM_MS));
        assert!(pc.theater.is_lost(TEAM_MS + 1));
        pc.theater
            .on_command(5, PROFILE.team.command, &[], |_| None);
        assert!(!pc.theater.is_lost(TEAM_MS + 1));
        pc.theater.on_login(9);
        pc.theater.on_game_closed();
        assert!(!pc.theater.is_lost(TEAM_MS * 9));
    }
}

//! genshin-lab: unattended export (`--export-dir`).
//!
//! The dashboard starts Irminsul with a folder and nobody touches its window: capture starts by
//! itself, and every login writes the whole stash to [`EXPORT_FILE`]. Next to it [`STATUS_FILE`]
//! says what is going on, so the dashboard can tell the player in words why there is no stash yet
//! (most often: Irminsul was started when the game was already past its login screen).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use auto_artifactarium::{ConnectionPacket, GamePacket};
use chrono::Utc;
use serde::Serialize;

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

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    /// No login seen yet.
    Waiting,
    /// Traffic without a login: the game was already running.
    Late,
    /// Logged in, the stash has not arrived yet.
    Reading,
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
    last_export: Option<String>,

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
}

impl Follow {
    pub fn new(dir: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        tracing::info!("{MARKER}: {}", dir.display());
        Ok(Self {
            dir,
            phase: Phase::Waiting,
            error: None,
            saved_at: None,
            uid: None,
            last_export: None,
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
        })
    }

    fn enter(&mut self, phase: Phase) {
        if self.phase != phase {
            tracing::info!("unattended export: {:?} -> {phase:?}", self.phase);
            self.phase = phase;
            self.status_at = None;
        }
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
                self.enter(Phase::Reading);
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
                tracing::error!("unattended export: can't write the stash: {e}");
                return;
            }
            self.last_export = Some(good);
        }
        self.changed_at = None;
        self.saved_at = Some(Utc::now().timestamp_millis());
        self.error = None;
        self.status_at = None;
        self.enter(Phase::Saved);
    }

    pub fn on_capture_failed(&mut self, error: String, now: Instant) {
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
            self.login_at = None;
            self.unreadable_packets = 0;
            self.error = None;
            self.enter(Phase::Waiting);
        }
        due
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
            .status_at
            .is_none_or(|at| now.duration_since(at) >= HEARTBEAT)
        {
            self.status_at = Some(now);
            self.write_status();
        }
    }

    fn write_status(&self) {
        let status = Status {
            format: 1,
            phase: self.phase,
            updated_at: Utc::now().timestamp_millis(),
            saved_at: self.saved_at,
            login_at: self.logged_in_at,
            pending: self.live && self.changed_at.is_some(),
            uid: self.uid,
            exe: std::env::current_exe().ok(),
            error: self.error.as_deref(),
        };
        let written = serde_json::to_vec(&status)
            .map_err(io::Error::from)
            .and_then(|json| replace(&self.dir.join(STATUS_FILE), &json));
        if let Err(e) = written {
            tracing::warn!("unattended export: can't write the status: {e}");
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
}

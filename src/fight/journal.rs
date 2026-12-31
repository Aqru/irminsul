//! Writes the fights down as they end, one file each, and keeps the last ones.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::{fs, io};

use super::file::{Artifact, File};
use super::{Fight, Recorder};

/// About 25 MB.
pub const KEEP: usize = 500;
/// The game names the team as soon as the world has loaded.
const TEAM_MS: i64 = 180_000;

pub struct Journal {
    dir: PathBuf,
    recorder: Recorder,
    missed: u64,
    login_at: Option<i64>,
    saved: usize,
    /// A mistake in here costs the fights and never the stash.
    broken: bool,
}

impl Journal {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            recorder: Recorder::default(),
            missed: 0,
            login_at: None,
            saved: 0,
            broken: false,
        }
    }

    fn safely(&mut self, act: impl FnOnce(&mut Self)) {
        if !self.broken && catch_unwind(AssertUnwindSafe(|| act(self))).is_err() {
            self.broken = true;
            tracing::error!("fights: a mistake in the program, they are not recorded any more");
        }
    }

    pub fn on_login(&mut self, at: i64) {
        self.login_at = Some(at);
        self.safely(|j| j.recorder.reset());
    }

    pub fn on_game_closed(&mut self) {
        self.login_at = None;
        self.safely(|j| j.recorder.reset());
    }

    /// No fight will come: the game has been updated and calls everything by other numbers, or a
    /// mistake is in here.
    pub fn is_lost(&self, at: i64) -> bool {
        let silent = self.login_at.is_some_and(|login| at - login > TEAM_MS);
        self.broken || (silent && !self.recorder.knows_team())
    }

    pub fn knows_team(&self) -> bool {
        self.recorder.knows_team()
    }

    /// How many fights are written.
    pub fn saved(&self) -> usize {
        self.saved
    }

    pub fn on_command(&mut self, at: i64, command: u16, body: &[u8]) {
        self.safely(|j| j.recorder.command(at, command, body));
    }

    /// `missed`: since the login.
    pub fn on_missed(&mut self, missed: u64) {
        let new = missed.saturating_sub(self.missed);
        self.missed = missed;
        if new > 0 {
            self.safely(|j| j.recorder.missed(new));
        }
    }

    /// `artifact`: what the stash knows about the guid.
    pub fn tick(&mut self, at: i64, artifact: impl Fn(u64) -> Option<Artifact>) {
        self.safely(|j| {
            j.recorder.tick(at);
            j.write(artifact);
        });
    }

    /// The recording is turned off or the program ends: what there is of the last fight is kept.
    /// How many it has written in all.
    pub fn close(mut self, artifact: impl Fn(u64) -> Option<Artifact>) -> usize {
        self.safely(|j| {
            j.recorder.cut();
            j.write(artifact);
        });
        self.saved
    }

    fn write(&mut self, artifact: impl Fn(u64) -> Option<Artifact>) {
        let recorder = concat!("irminsul ", env!("CARGO_PKG_VERSION"));
        let fights: Vec<Fight> = self.recorder.take().collect();
        for fight in fights {
            let Some(file) = File::new(&fight, recorder, &artifact) else {
                continue;
            };
            let written = fs::create_dir_all(&self.dir)
                .and_then(|()| file.write(&self.dir))
                .and_then(|size| prune(&self.dir, KEEP).map(|()| size));
            match written {
                Ok(size) => {
                    self.saved += 1;
                    tracing::info!("fights: one more, {size} bytes");
                }
                Err(e) => tracing::error!("fights: can't be written: {e}"),
            }
        }
    }
}

/// The oldest go. Only our own files: a number and `.json`.
fn prune(dir: &Path, keep: usize) -> io::Result<()> {
    let mut fights: Vec<(i64, PathBuf)> = fs::read_dir(dir)?
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let ours = path.extension()? == "json";
            let at = path.file_stem()?.to_str()?.parse().ok()?;
            ours.then_some((at, path))
        })
        .collect();
    fights.sort_unstable();
    for (_, path) in fights.iter().rev().skip(keep) {
        fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_oldest_fights_go_and_other_files_stay() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["9.json", "10.json", "11.json", "notes.json", "1.txt"] {
            fs::write(dir.path().join(name), "{}").unwrap();
        }
        prune(dir.path(), 2).unwrap();
        let mut left: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["1.txt", "10.json", "11.json", "notes.json"]);
    }

    #[test]
    fn a_game_with_other_numbers_is_noticed() {
        use crate::fight::tests::{TEAM, team};
        let dir = tempfile::tempdir().unwrap();
        let mut journal = Journal::new(dir.path().into());
        assert!(!journal.is_lost(TEAM_MS * 9), "nobody has logged in");
        journal.on_login(0);
        assert!(!journal.is_lost(TEAM_MS), "the world may still be loading");
        assert!(journal.is_lost(TEAM_MS + 1));
        journal.on_command(TEAM_MS + 2, TEAM, &team().0);
        assert!(!journal.is_lost(TEAM_MS + 3));
        journal.on_game_closed();
        assert!(!journal.is_lost(TEAM_MS * 9));
    }

    #[test]
    fn a_mistake_stops_only_the_fights() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = Journal::new(dir.path().into());
        journal.safely(|_| panic!("on purpose"));
        assert!(journal.broken);
        journal.on_command(0, 1, &[]);
        journal.on_login(0);
        journal.tick(0, |_| None);
        assert!(journal.is_lost(0));
        journal.close(|_| None);
    }
}

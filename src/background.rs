//! genshin-lab: `--headless`, the unattended export without a window.
//!
//! The dashboard starts this process, but does not own it: the process lives through a restart of
//! the dashboard, and an elevated one could not be stopped from outside at all. So they talk through
//! the export folder. The dashboard keeps rewriting [`CONTROL_FILE`], like a lease: `run stash` means
//! somebody still needs us and for what ([`Parts`]), `stop` or silence means it is time to leave.

use std::fs::{self, File, TryLockError};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use tokio::sync::{mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::capture::BackendType;
use crate::follow::STATUS_FILE;
use crate::monitor::Monitor;
use crate::parts::Parts;
use crate::{AppState, ReloadHandle};

/// The dashboard looks for this text in the exe: an older build would exit on an unknown flag.
const MARKER: &str = "genshin-lab headless v1";
const CONTROL_FILE: &str = "irminsul-control.txt";
const LOCK_FILE: &str = "irminsul.lock";
const STOP: &str = "stop";
/// Seconds without a word from the dashboard. A new version of it takes over in 5 (three updates of
/// December 2026).
const LEASE: u32 = 60;
/// The longest order with every part in it is shorter.
const ORDER: u64 = 64;

/// Watches the lease. Counts its own ticks and not the clock: after the PC wakes up the file is
/// hours old, and the dashboard has not had a chance to touch it yet.
struct Lease {
    file: PathBuf,
    written: Option<SystemTime>,
    silent: u32,
}

impl Lease {
    fn new(file: PathBuf) -> Self {
        Self {
            file,
            written: None,
            silent: 0,
        }
    }

    /// Once a second: is it time to leave?
    fn is_over(&mut self) -> bool {
        let written = fs::metadata(&self.file).and_then(|m| m.modified()).ok();
        if written.is_some() && written != self.written {
            self.written = written;
            self.silent = 0;
        } else {
            self.silent += 1;
        }
        let told = head(&self.file).is_ok_and(|text| text.trim() == STOP);
        told || self.silent >= LEASE
    }

    /// None: the file says nothing clear right now.
    fn parts(&self) -> Option<Parts> {
        Parts::read(&head(&self.file).ok()?)
    }
}

/// The file is somebody else's, and this process may have more rights than they do.
fn head(file: &Path) -> io::Result<String> {
    if !fs::symlink_metadata(file)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut text = String::new();
    File::open(file)?.take(ORDER).read_to_string(&mut text)?;
    Ok(text)
}

/// None: another copy works in this folder. The lock goes away with the process, whatever ends it.
#[allow(clippy::incompatible_msrv)] // try_lock is newer than rust-version, but the build is always nightly
pub fn lock(dir: &Path) -> io::Result<Option<File>> {
    fs::create_dir_all(dir)?;
    let file = File::create(dir.join(LOCK_FILE))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

pub fn run(dir: PathBuf, backend: BackendType, tracing: ReloadHandle) -> Result<()> {
    tracing::info!("{MARKER}: {}", dir.display());
    let Some(_lock) = lock(&dir).context("can't lock the export folder")? else {
        tracing::info!("another copy is already working");
        return Ok(());
    };
    work(&dir, &dir.join(CONTROL_FILE), backend, tracing)
}

/// The folder is ours alone. `control` may be in another one: an elevated copy keeps its own files
/// where nobody else can write.
pub fn work(
    dir: &Path,
    control: &Path,
    backend: BackendType,
    mut tracing: ReloadHandle,
) -> Result<()> {
    tracing.set_filter(crate::follow::LOG_FILTER);
    let runtime = tokio::runtime::Runtime::new()?;
    let lease = Lease::new(control.to_path_buf());
    let result = runtime.block_on(follow(dir.to_path_buf(), lease, backend));
    // Packet threads block in the driver until the next packet.
    runtime.shutdown_background();
    // Nobody has to wait until the status gets old to see that we are gone.
    let _ = fs::remove_file(dir.join(STATUS_FILE));
    result
}

async fn follow(dir: PathBuf, mut lease: Lease, backend: BackendType) -> Result<()> {
    // The window's ends of the channels: nobody presses anything, packets are never logged.
    let (_ui_tx, ui_rx) = mpsc::unbounded_channel();
    let (state_tx, _state_rx) = watch::channel(AppState::new());
    let (_log_packets_tx, log_packets_rx) = watch::channel(false);
    // Nothing is read before the file says what.
    let (parts_tx, parts_rx) = watch::channel(lease.parts().unwrap_or_default());
    let monitor = Monitor::new(state_tx, ui_rx, log_packets_rx, backend, Some(dir)).await?;
    let monitor = monitor.obey(parts_rx);
    let over = async {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if lease.is_over() {
                break;
            }
            let Some(parts) = lease.parts() else {
                continue;
            };
            if parts.is_empty() {
                tracing::info!("nothing to read: {:?}", parts.unknown);
                break;
            }
            parts_tx.send_if_modified(|now| {
                let news = *now != parts;
                if news {
                    tracing::info!("reading {:?}, unknown {:?}", parts.names(), parts.unknown);
                    *now = parts;
                }
                news
            });
        }
    };
    tokio::select! {
        () = monitor.run() => (),
        () = over => tracing::info!("not needed any more"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn works_while_the_dashboard_keeps_asking() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(CONTROL_FILE);
        let mut lease = Lease::new(file.clone());
        for time in 1..=20 {
            fs::write(&file, "run stash\n").unwrap();
            let at = SystemTime::UNIX_EPOCH + Duration::from_secs(time * 30);
            File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(at)
                .unwrap();
            assert!((0..30).all(|_| !lease.is_over()));
        }
        // The dashboard is gone.
        assert!((0..LEASE - 30).all(|_| !lease.is_over()));
        assert!(lease.is_over());
    }

    #[test]
    fn leaves_when_told_or_when_nobody_ever_asks() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(CONTROL_FILE);
        let mut lease = Lease::new(file.clone());
        assert!((1..LEASE).all(|_| !lease.is_over()));
        assert!(lease.is_over());

        fs::write(&file, "stop\n").unwrap();
        assert!(Lease::new(file.clone()).is_over());

        fs::write(&file, "stop".repeat(1000)).unwrap();
        assert!(!Lease::new(file).is_over(), "only the first bytes are read");
    }

    #[test]
    fn one_copy_per_folder() {
        let dir = tempfile::tempdir().unwrap();
        let first = lock(dir.path()).unwrap();
        assert!(first.is_some());
        assert!(lock(dir.path()).unwrap().is_none());
        drop(first);
        assert!(lock(dir.path()).unwrap().is_some());
    }
}

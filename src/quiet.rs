//! genshin-lab: the log says a thing once.
//!
//! Without a window nobody reads the log until something breaks, and a capture that can't start is
//! tried again every few seconds for days. So what repeats is counted and not written, and a file
//! of one day has a limit.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use chrono::Utc;

/// The start of the name of a log file, the day comes after it.
pub const LOG_PREFIX: &str = "log";
/// Bytes in the log of one day. An ordinary day is far below 1 MB.
const DAY_LIMIT: u64 = 10 * 1024 * 1024;
const FULL: &[u8] = b"The log of this day is full, the rest of the day is not written.\n";

/// What the log said last, by subject.
#[derive(Default)]
pub struct Repeats {
    last: HashMap<String, (String, u32)>,
}

impl Repeats {
    /// None: the same as the last time, it is only counted. Otherwise it should be written, and the
    /// number says how many times the one before it was kept silent.
    pub fn news(&mut self, about: &str, text: &str) -> Option<u32> {
        match self.last.get_mut(about) {
            Some((last, silent)) if last == text => {
                *silent = silent.saturating_add(1);
                None
            }
            Some(last) => Some(std::mem::replace(last, (text.into(), 0)).1),
            None => {
                self.last.insert(about.into(), (text.into(), 0));
                Some(0)
            }
        }
    }

    /// It has passed, so next time it is news again. None: there was nothing.
    pub fn over(&mut self, about: &str) -> Option<u32> {
        self.last.remove(about).map(|(_, silent)| silent)
    }
}

/// The end of a line that takes the place of `silent` lines.
pub fn before(silent: u32) -> String {
    match silent {
        0 => String::new(),
        _ => format!(" (the previous one was repeated {silent} more times)"),
    }
}

/// For the capture: every try makes a new backend, so it can't remember what it has said.
pub fn capture() -> MutexGuard<'static, Repeats> {
    static CAPTURE: LazyLock<Mutex<Repeats>> = LazyLock::new(Mutex::default);
    CAPTURE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Stops writing when the file is full. Looks at the file itself: it may be left from an earlier
/// start, and another copy may write to it too.
pub struct Limited<W> {
    to: W,
    file: Box<dyn Fn() -> PathBuf + Send>,
    limit: u64,
}

impl<W: Write> Limited<W> {
    /// `to` writes to a new file every day (UTC).
    pub fn daily(to: W, dir: PathBuf) -> Self {
        let today = move || dir.join(format!("{LOG_PREFIX}.{}", Utc::now().format("%Y-%m-%d")));
        Self {
            to,
            file: Box::new(today),
            limit: DAY_LIMIT,
        }
    }
}

impl<W: Write> Write for Limited<W> {
    /// One call is one whole line.
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        let size = std::fs::metadata((self.file)()).map_or(0, |file| file.len());
        let after = |bytes: &[u8]| size + bytes.len() as u64;
        // Room for the last words is always left.
        if after(line) + FULL.len() as u64 <= self.limit {
            self.to.write_all(line)?;
        } else if size < self.limit && after(FULL) <= self.limit {
            self.to.write_all(FULL)?;
        }
        Ok(line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use tracing_appender::rolling::{Builder, Rotation};

    use super::*;

    #[test]
    fn a_repeat_is_counted_and_not_written() {
        let mut log = Repeats::default();
        assert_eq!(log.news("cards", "a"), Some(0));
        assert_eq!(log.news("cards", "a"), None);
        assert_eq!(log.news("cards", "a"), None);
        assert_eq!(log.news("cards", "b"), Some(2), "changed");
        assert_eq!(log.news("cards", "a"), Some(0), "changed back");
    }

    #[test]
    fn what_has_passed_is_news_again() {
        let mut log = Repeats::default();
        assert_eq!(log.over("capture"), None);
        log.news("capture", "no device");
        log.news("capture", "no device");
        assert_eq!(log.over("capture"), Some(1));
        assert_eq!(log.over("capture"), None);
        assert_eq!(log.news("capture", "no device"), Some(0));
    }

    #[test]
    fn subjects_do_not_mix() {
        let mut log = Repeats::default();
        for _ in 0..2 {
            log.news("one card", "error 1");
            log.news("another card", "error 2");
        }
        assert_eq!(log.over("one card"), Some(1));
        assert_eq!(log.over("another card"), Some(1));
    }

    #[test]
    fn the_count_is_said_only_when_there_is_one() {
        assert_eq!(before(0), "");
        assert!(before(7).contains("7 more times"));
    }

    fn appender(dir: &std::path::Path) -> impl Write + use<> {
        Builder::new()
            .filename_prefix(LOG_PREFIX)
            .rotation(Rotation::DAILY)
            .build(dir)
            .unwrap()
    }

    /// With the real appender: the name of its file is ours to guess.
    #[test]
    fn a_day_has_a_limit_also_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        for _ in 0..3 {
            let mut log = Limited::daily(appender(dir.path()), dir.path().into());
            log.limit = 1000;
            for _ in 0..100 {
                log.write_all(b"the same nineteen b\n").unwrap();
            }
        }
        let files: Vec<_> = fs::read_dir(dir.path()).unwrap().flatten().collect();
        // Two when the test runs at midnight.
        for file in &files {
            let text = fs::read(file.path()).unwrap();
            assert!(text.len() <= 1000, "{}", text.len());
            assert!(text.starts_with(b"the same"));
        }
        let last = fs::read(files[0].path()).unwrap();
        assert!(last.len() > 900 && last.ends_with(FULL));
    }

    #[test]
    fn a_new_day_starts_from_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let day = Arc::new(AtomicU32::new(1));
        let path = dir.path().to_path_buf();
        let today = {
            let day = day.clone();
            move || path.join(day.load(Ordering::Relaxed).to_string())
        };
        struct Files<F>(F);
        impl<F: Fn() -> PathBuf> Write for Files<F> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                fs::File::options()
                    .append(true)
                    .create(true)
                    .open((self.0)())?
                    .write(bytes)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut log = Limited {
            to: Files(today.clone()),
            file: Box::new(today),
            limit: 200,
        };
        for _ in 0..50 {
            log.write_all(b"one line\n").unwrap();
        }
        let first = fs::read(dir.path().join("1")).unwrap();
        assert!(first.len() <= 200 && first.ends_with(FULL));
        day.store(2, Ordering::Relaxed);
        log.write_all(b"one line\n").unwrap();
        assert_eq!(fs::read(dir.path().join("2")).unwrap(), b"one line\n");
    }

    #[test]
    fn one_huge_line_does_not_break_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = Limited::daily(appender(dir.path()), dir.path().into());
        log.limit = 100;
        assert_eq!(log.write(&[b'a'; 5000]).unwrap(), 5000, "as if written");
        for file in fs::read_dir(dir.path()).unwrap().flatten() {
            assert!(file.metadata().unwrap().len() <= 100);
        }
    }
}

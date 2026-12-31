//! genshin-lab: one program at a time listens to the game on this computer.
//!
//! The window and the copy that works for the dashboard would record every fight twice. Whoever
//! begins first puts up a mark, the other one waits and says why. The mark is a name of Windows and
//! not a file: an ordinary program sees the one of an administrator, and it goes away with its
//! process, whatever ends it. Nobody owns it as a mutex, that it exists is all that matters.

/// Somebody listens. The number is the version of this agreement.
pub const LISTENS: &str = "Irminsul.capture.v1";
/// The one who listens is a window that records the fights.
pub const RECORDS: &str = "Irminsul.fights.v1";

/// Is there until it is dropped.
pub struct Mark(#[allow(dead_code)] Option<here::Held>);

/// None: somebody else has it.
pub fn take(name: &str) -> Option<Mark> {
    match here::take(name) {
        Ok(held) => held.map(|held| Mark(Some(held))),
        // Two recordings are better than none.
        Err(e) => {
            tracing::warn!("nobody else can see that we listen: {e}");
            Some(Mark(None))
        }
    }
}

pub fn is_taken(name: &str) -> bool {
    take(name).is_none()
}

#[cfg(windows)]
mod here {
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE,
    };
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::{Error, HRESULT, HSTRING};

    pub struct Held(HANDLE);

    // A handle belongs to the process and not to a thread.
    unsafe impl Send for Held {}

    impl Drop for Held {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    pub fn take(name: &str) -> Result<Option<Held>, Error> {
        let name = HSTRING::from(format!(r"Global\{name}"));
        let (made, last) = unsafe { (CreateMutexW(None, false, &name), GetLastError()) };
        match made {
            Ok(handle) => {
                let held = Held(handle);
                Ok((last != ERROR_ALREADY_EXISTS).then_some(held))
            }
            // An administrator or another user of Windows has made it.
            Err(e) if e.code() == HRESULT::from_win32(ERROR_ACCESS_DENIED.0) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

#[cfg(not(windows))]
mod here {
    use std::fs::{File, TryLockError};
    use std::io;

    pub type Held = File;

    #[allow(clippy::incompatible_msrv)] // as in background.rs
    pub fn take(name: &str) -> io::Result<Option<Held>> {
        let file = File::create(std::env::temp_dir().join(name))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }
}

/// A place of its own for every monitor of the tests: they run side by side.
#[cfg(test)]
pub fn test_name(name: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{name}.test-{}-{next}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_one_has_it_until_it_leaves() {
        let name = test_name(LISTENS);
        assert!(!is_taken(&name), "looking does not take it");
        let first = take(&name);
        assert!(first.is_some());
        assert!(take(&name).is_none());
        assert!(is_taken(&name));
        assert!(!is_taken(&test_name(LISTENS)));
        drop(first);
        assert!(take(&name).is_some());
    }
}

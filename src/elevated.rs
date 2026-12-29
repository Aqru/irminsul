//! genshin-lab: `--without-npcap`, the same work as `--headless` when Npcap is not installed.
//!
//! Windows lets only an administrator read the network without a driver, so this process asks for
//! that (the usual UAC window) and leaves at once; its copy with the rights does the work. The
//! dashboard waits for the first one and learns from its exit code how it went.
//!
//! The copy with the rights trusts nothing that an ordinary program could have prepared. It writes
//! only into a folder in ProgramData that it makes itself and others can't change, and of the
//! player's own files it only reads the first bytes of the control file.

/// Exit codes, the dashboard knows them (IrminsulLauncher.kt).
pub const STARTED: i32 = 0;
/// The player said «No» to Windows.
pub const REFUSED: i32 = 3;
pub const FAILED: i32 = 4;
/// Another copy works on this PC, perhaps of another Windows user.
pub const BUSY: i32 = 5;

/// `C:\...`: a network path would show the administrator's name to somebody else's computer.
fn is_local(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() > 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && b[2] == b'\\'
        && !path[2..].contains(':')
}

/// One person: a local or domain account, or a Microsoft Entra one. A group (S-1-1-0 is everybody)
/// would open the stash to others. It goes into a security descriptor, so nothing else may be in it.
fn is_person(sid: &str) -> bool {
    let rest = ["S-1-5-21-", "S-1-12-1-"]
        .iter()
        .find_map(|start| sid.strip_prefix(start));
    rest.is_some_and(|rest| {
        rest.len() < 60
            && rest.split('-').count() == 4
            && rest
                .split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    })
}

#[cfg(windows)]
pub use here::run;

#[cfg(windows)]
mod here {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::{fs, io};

    use anyhow::{Context, Result, bail};
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, ERROR_CANCELLED, HANDLE, HLOCAL, LocalFree,
        WAIT_OBJECT_0,
    };
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT, SetSecurityInfo,
    };
    use windows::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, GetAce, GetSecurityDescriptorDacl,
        GetTokenInformation, IsWellKnownSid, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
        TOKEN_QUERY, TOKEN_USER, TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
    };
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetDriveTypeW, GetFileInformationByHandle, OPEN_EXISTING, READ_CONTROL, WRITE_DAC,
    };
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject,
    };
    use windows::Win32::UI::Shell::{
        FOLDERID_ProgramData, IsUserAnAdmin, KF_FLAG_DEFAULT, SEE_MASK_NO_CONSOLE,
        SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHGetKnownFolderPath, ShellExecuteExW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{HRESULT, PCWSTR, PWSTR, w};

    use super::{BUSY, FAILED, REFUSED, STARTED, is_local, is_person};
    use crate::background;
    use crate::capture::BackendType;
    use crate::follow::{EXPORT_FILE, STATUS_FILE};

    /// The dashboard looks for this text in the exe.
    const MARKER: &str = "genshin-lab without npcap v1";
    /// In ProgramData.
    const FOLDER: &str = "GenshinLab";
    const LOG_FOLDER: &str = "log";
    /// Whose stash is in the folder.
    const READER_FILE: &str = "irminsul-reader.txt";
    /// A copy that can't work leaves within this time, with a code that says why.
    const SETTLES_MS: u32 = 5000;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOVABLE: u32 = 2;

    fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        text.as_ref().encode_wide().chain(Some(0)).collect()
    }

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    /// Freed with LocalFree, like everything the security functions give.
    struct Local(*mut c_void);

    impl Drop for Local {
        fn drop(&mut self) {
            unsafe { LocalFree(Some(HLOCAL(self.0))) };
        }
    }

    /// `reader`: only the copy with the rights has it.
    pub fn run(control: &Path, reader: Option<&str>) -> i32 {
        let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
        match reader {
            None => ask(control).unwrap_or(FAILED),
            Some(reader) => work(control, reader).unwrap_or(FAILED),
        }
    }

    fn my_sid() -> Result<String> {
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
            let token = Handle(token);
            let mut buffer = [0u64; 32];
            let mut size = 0;
            GetTokenInformation(
                token.0,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                size_of_val(&buffer) as u32,
                &mut size,
            )?;
            let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
            let mut text = PWSTR::null();
            ConvertSidToStringSidW(user.User.Sid, &mut text)?;
            let _text = Local(text.0.cast());
            Ok(text.to_string()?)
        }
    }

    fn ask(control: &Path) -> Result<i32> {
        let exe = wide(std::env::current_exe()?);
        let args = wide(format!(
            "--without-npcap \"{}\" --reader {}",
            control.display(),
            my_sid()?
        ));
        unsafe {
            let mut options = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NO_CONSOLE,
                lpVerb: w!("runas"),
                lpFile: PCWSTR(exe.as_ptr()),
                lpParameters: PCWSTR(args.as_ptr()),
                nShow: SW_HIDE.0,
                ..Default::default()
            };
            if let Err(e) = ShellExecuteExW(&mut options) {
                let refused = e.code() == HRESULT::from_win32(ERROR_CANCELLED.0);
                return Ok(if refused { REFUSED } else { FAILED });
            }
            let process = Handle(options.hProcess);
            let mut code = STARTED as u32;
            if WaitForSingleObject(process.0, SETTLES_MS) == WAIT_OBJECT_0 {
                GetExitCodeProcess(process.0, &mut code)?;
            }
            Ok(code as i32)
        }
    }

    fn work(control: &Path, reader: &str) -> Result<i32> {
        if !unsafe { IsUserAnAdmin().as_bool() } || !is_person(reader) || !is_on_this_pc(control) {
            return Ok(FAILED);
        }
        let folder = Folder::open()?;
        let Some(_lock) = background::lock(&folder.path)? else {
            return Ok(BUSY);
        };
        folder.give_to(reader)?;
        let (_guard, tracing) = crate::tracing_init(&folder.path.join(LOG_FOLDER))?;
        tracing::info!("{MARKER}");
        if let Err(e) = background::work(&folder.path, control, BackendType::Raw, tracing) {
            tracing::error!("without npcap: {e:#}");
            return Ok(FAILED);
        }
        Ok(STARTED)
    }

    fn is_on_this_pc(path: &Path) -> bool {
        let Some(path) = path.to_str().filter(|p| is_local(p)) else {
            return false;
        };
        let kind = unsafe { GetDriveTypeW(PCWSTR(wide(&path[..3]).as_ptr())) };
        kind == DRIVE_FIXED || kind == DRIVE_REMOVABLE
    }

    /// The administrators' own folder. Everybody may make folders in ProgramData, so somebody could
    /// have made this one first, to read the stash or to turn our writes into other files.
    struct Folder {
        path: PathBuf,
        /// Kept open: while it is, nobody can put another folder in its place.
        handle: Handle,
    }

    fn descriptor(sddl: &str) -> Result<Local> {
        let mut result = PSECURITY_DESCRIPTOR::default();
        let sddl = wide(sddl);
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut result,
                None,
            )?;
        }
        Ok(Local(result.0))
    }

    fn gone(removed: io::Result<()>) -> io::Result<()> {
        match removed {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    fn is_ours(sid: PSID) -> bool {
        unsafe {
            IsWellKnownSid(sid, WinBuiltinAdministratorsSid).as_bool()
                || IsWellKnownSid(sid, WinLocalSystemSid).as_bool()
        }
    }

    /// Every entry is a plain «allow», and only ours have more than reading. No list at all means
    /// that everybody may do everything.
    unsafe fn only_we_write(acl: *const ACL) -> bool {
        let Some(list) = (unsafe { acl.as_ref() }) else {
            return false;
        };
        (0..u32::from(list.AceCount)).all(|index| unsafe {
            let mut entry = std::ptr::null_mut();
            if GetAce(acl, index, &mut entry).is_err() {
                return false;
            }
            let entry = &*entry.cast::<ACCESS_ALLOWED_ACE>();
            let sid = PSID((&raw const entry.SidStart).cast_mut().cast());
            entry.Header.AceType == ACCESS_ALLOWED
                && (is_ours(sid) || entry.Mask & !READ_AND_LOOK == 0)
        })
    }

    /// The only kind of entry we make.
    const ACCESS_ALLOWED: u8 = 0;
    /// Read, and look into the folder.
    const READ_AND_LOOK: u32 = 0x1200a9;
    /// Windows itself and administrators, nothing from the parent folder.
    const OURS: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

    impl Folder {
        fn open() -> Result<Self> {
            let path = unsafe {
                let base = SHGetKnownFolderPath(&FOLDERID_ProgramData, KF_FLAG_DEFAULT, None)?;
                let text = base.to_string();
                CoTaskMemFree(Some(base.0.cast()));
                Path::new(&text?).join(FOLDER)
            };
            let name = wide(&path);
            let ours = descriptor(OURS)?;
            let security = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: ours.0,
                bInheritHandle: false.into(),
            };
            unsafe {
                if let Err(e) = CreateDirectoryW(PCWSTR(name.as_ptr()), Some(&security))
                    && e.code() != HRESULT::from_win32(ERROR_ALREADY_EXISTS.0)
                {
                    return Err(e).context("can't make the folder");
                }
                let access = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL | WRITE_DAC;
                let handle = Handle(CreateFileW(
                    PCWSTR(name.as_ptr()),
                    access.0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                    None,
                )?);
                let mut info = BY_HANDLE_FILE_INFORMATION::default();
                GetFileInformationByHandle(handle.0, &mut info)?;
                if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0
                    || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
                {
                    bail!("not a folder");
                }
                let mut owner = PSID::default();
                let mut acl: *mut ACL = std::ptr::null_mut();
                let mut found = PSECURITY_DESCRIPTOR::default();
                GetSecurityInfo(
                    handle.0,
                    SE_FILE_OBJECT,
                    OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                    Some(&mut owner),
                    None,
                    Some(&mut acl),
                    None,
                    Some(&mut found),
                )
                .ok()?;
                let _found = Local(found.0);
                if !is_ours(owner) || !only_we_write(acl) {
                    bail!("somebody else's folder");
                }
                Ok(Self { path, handle })
            }
        }

        /// The one who asked may read it, and nobody else.
        fn give_to(&self, reader: &str) -> Result<()> {
            let mark = self.path.join(READER_FILE);
            if fs::read_to_string(&mark).is_ok_and(|last| last != reader) {
                // Before the new name is written: what could not be removed now is tried again next time.
                for old in [EXPORT_FILE, STATUS_FILE] {
                    gone(fs::remove_file(self.path.join(old)))?;
                }
                gone(fs::remove_dir_all(self.path.join(LOG_FOLDER)))?;
            }
            fs::write(&mark, reader)?;
            let wanted = descriptor(&format!("{OURS}(A;OICI;{READ_AND_LOOK:#x};;;{reader})"))?;
            unsafe {
                let mut acl: *mut ACL = std::ptr::null_mut();
                let (mut present, mut default) = (false.into(), false.into());
                GetSecurityDescriptorDacl(
                    PSECURITY_DESCRIPTOR(wanted.0),
                    &mut present,
                    &mut acl,
                    &mut default,
                )?;
                SetSecurityInfo(
                    self.handle.0,
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    None,
                    None,
                    Some(acl),
                    None,
                )
                .ok()?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_control_file_is_on_a_local_disk() {
        assert!(is_local(
            r"C:\Users\me\.genshin-lab\irminsul\irminsul-control.txt"
        ));
        for bad in [
            r"\\server\share\a.txt",
            r"\\.\pipe\a",
            r"\\?\C:\a.txt",
            r"C:a.txt",
            r"C:\a.txt:stream",
            "a.txt",
            "",
        ] {
            assert!(!is_local(bad), "{bad}");
        }
    }

    #[test]
    fn a_reader_is_one_person_and_nothing_more() {
        assert!(is_person("S-1-5-21-1004336348-1177238915-682003330-1001"));
        assert!(is_person("S-1-12-1-1004336348-1177238915-682003330-512"));
        for bad in [
            "",
            "S-1-1-0",
            "S-1-5-11",
            "S-1-5-32-545",
            "WD",
            "S-1-5-21-1-2-3",
            "S-1-5-21-1-2-3-",
            "S-1-5-21-1-2-3-4)(A;;FA;;;WD",
        ] {
            assert!(!is_person(bad), "{bad}");
        }
    }
}

//! genshin-lab: is the game open? Nobody listens to the network without it.
//!
//! Only the names of the running programs are read, never the game itself.

#[cfg(any(windows, test))]
const GAMES: [&str; 2] = ["GenshinImpact.exe", "YuanShen.exe"];

#[cfg(any(windows, test))]
fn is_game(exe: &str) -> bool {
    GAMES.iter().any(|game| game.eq_ignore_ascii_case(exe))
}

/// None: Windows did not say.
#[cfg(windows)]
pub fn is_open() -> Option<bool> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut one = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut next = Process32FirstW(list, &mut one);
        let read = next.is_ok();
        let mut open = false;
        while next.is_ok() && !open {
            let name = one.szExeFile.split(|c| *c == 0).next().unwrap_or_default();
            open = is_game(&String::from_utf16_lossy(name));
            next = Process32NextW(list, &mut one);
        }
        let _ = CloseHandle(list);
        read.then_some(open)
    }
}

/// The game runs on Windows only.
#[cfg(not(windows))]
pub fn is_open() -> Option<bool> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_game_itself() {
        assert!(is_game("GenshinImpact.exe"));
        assert!(is_game("yuanshen.EXE"));
        assert!(!is_game("GenshinImpact"));
        assert!(!is_game("Genshin Lab.exe"));
    }
}

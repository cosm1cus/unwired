//! Запущені програми — для профілів ігор. Знімок процесів (Toolhelp) коштує менше мілісекунди,
//! а робимо його лише раз на кілька секунд і лише коли є хоч один профіль.

use crate::xbox::Persona;
use std::collections::HashSet;

/// Профіль гри: коли запущено `exe`, Windows бачить геймпади в режимі `mode`.
#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(default)]
pub struct GameProfile {
    /// ім'я exe, як у Диспетчері завдань → Подробиці (напр. "eldenring.exe")
    pub exe: String,
    /// "dualsense" | "xbox360"
    pub mode: String,
}

/// "EldenRing" / "eldenring.EXE " → "eldenring.exe"
pub fn normalize_exe(s: &str) -> String {
    let s = s.trim().rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
    if s.is_empty() || s.ends_with(".exe") { s } else { format!("{s}.exe") }
}

/// Режим з першого профілю, чия гра зараз запущена (і її exe); інакше — режим за замовчуванням.
pub fn pick_mode(profiles: &[GameProfile], running: &HashSet<String>, default: Persona) -> (Persona, Option<String>) {
    for p in profiles {
        let exe = normalize_exe(&p.exe);
        if !exe.is_empty() && running.contains(&exe) {
            return (Persona::from_setting(&p.mode), Some(exe));
        }
    }
    (default, None)
}

/// Імена exe всіх запущених процесів (малими літерами).
#[cfg(windows)]
pub fn running_exes() -> HashSet<String> {
    snapshot().into_iter().map(|(_, n)| n).collect()
}
#[cfg(not(windows))]
pub fn running_exes() -> HashSet<String> {
    HashSet::new()
}

/// Програми з видимими вікнами — список «вибрати з запущених» у налаштуваннях.
#[cfg(windows)]
pub fn windowed_apps() -> Vec<String> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible};
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> i32 {
        unsafe {
            if IsWindowVisible(h) != 0 {
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, &mut pid);
                (*(l as *mut HashSet<u32>)).insert(pid);
            }
        }
        1
    }
    let mut pids: HashSet<u32> = HashSet::new();
    unsafe { EnumWindows(Some(cb), &mut pids as *mut _ as LPARAM) };
    let me = std::process::id();
    const SKIP: [&str; 6] = ["explorer.exe", "applicationframehost.exe", "textinputhost.exe", "systemsettings.exe", "shellexperiencehost.exe", "searchhost.exe"];
    let mut v: Vec<String> = snapshot()
        .into_iter()
        .filter(|(pid, n)| *pid != me && pids.contains(pid) && !SKIP.contains(&n.as_str()))
        .map(|(_, n)| n)
        .collect();
    v.sort();
    v.dedup();
    v
}
#[cfg(not(windows))]
pub fn windowed_apps() -> Vec<String> {
    Vec::new()
}

#[cfg(windows)]
fn snapshot() -> Vec<(u32, String)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e);
        while ok != 0 {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            out.push((e.th32ProcessID, String::from_utf16_lossy(&e.szExeFile[..n]).to_lowercase()));
            ok = Process32NextW(snap, &mut e);
        }
        CloseHandle(snap);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prof(exe: &str, mode: &str) -> GameProfile {
        GameProfile { exe: exe.into(), mode: mode.into() }
    }

    #[test]
    fn exe_names_are_normalized() {
        assert_eq!(normalize_exe(" EldenRing.EXE "), "eldenring.exe");
        assert_eq!(normalize_exe("Cemu"), "cemu.exe");
        assert_eq!(normalize_exe(r"C:\Games\Foo\foo.exe"), "foo.exe");
        assert_eq!(normalize_exe("  "), "");
    }

    #[test]
    fn first_running_profile_wins() {
        let ps = vec![prof("game1.exe", "xbox360"), prof("Game2", "dualsense"), prof("", "xbox360")];
        let run: HashSet<String> = ["game2.exe".to_string(), "explorer.exe".to_string()].into();
        assert_eq!(pick_mode(&ps, &run, Persona::Xbox360), (Persona::DualSense, Some("game2.exe".into())));
        let run: HashSet<String> = ["game1.exe".to_string(), "game2.exe".to_string()].into();
        assert_eq!(pick_mode(&ps, &run, Persona::DualSense).0, Persona::Xbox360, "порядок у списку — пріоритет");
        assert_eq!(pick_mode(&ps, &HashSet::new(), Persona::DualSense), (Persona::DualSense, None), "нічого не запущено — режим за замовчуванням");
    }

    #[test]
    fn snapshot_sees_this_process() {
        #[cfg(windows)]
        {
            let me = std::env::current_exe().unwrap();
            let name = me.file_name().unwrap().to_string_lossy().to_lowercase();
            assert!(running_exes().contains(&name));
        }
    }
}

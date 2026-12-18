//! The bridge runs with administrator rights: otherwise PC control cannot click into windows
//! running as administrator (Windows UIPI). To avoid a UAC prompt every time, the bridge
//! creates two Task Scheduler tasks with "highest privileges":
//!   "Unwired"            — on-demand start (a normal exe launch calls it);
//!   "Unwired Autostart"  — at Windows logon, minimized (checkbox in settings).
//!
//! The tasks do not start the exe from the bridge's folder (any program without administrator
//! rights can modify it, silently gaining administrator through the task) but a protected copy in
//! `Program Files\Unwired\`. Next to the copy is `home.txt` with the path to the bridge's folder
//! (data\, logs\). Only an administrator can write both files. If the exe in the bridge's folder
//! changed (new build) or the folder was moved, the task does not start: a UAC prompt appears once
//! and the admin process updates the copy.

#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const TASK: &str = "Unwired";
pub const TASK_AUTO: &str = "Unwired Autostart";
const NO_WINDOW: u32 = 0x0800_0000;
const INSTALL_DIR: &str = "Unwired";
const EXE_NAME: &str = "unwired.exe";
const HOME_FILE: &str = "home.txt";
/// Old name (DS5 Bridge): its tasks and the copy in Program Files are removed by `migrate_legacy`.
const LEGACY_TASK: &str = "DS5 Bridge";
const LEGACY_TASK_AUTO: &str = "DS5 Bridge Autostart";
const LEGACY_DIR: &str = "DS5 Bridge";

/// Program Files comes from the system, not from an environment variable (the user can override that).
#[cfg(windows)]
pub fn program_files() -> PathBuf {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath};
    unsafe {
        let mut p: *mut u16 = std::ptr::null_mut();
        let hr = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, std::ptr::null_mut(), &mut p);
        let mut out = None;
        if hr >= 0 && !p.is_null() {
            let mut n = 0;
            while *p.add(n) != 0 {
                n += 1;
            }
            out = Some(PathBuf::from(String::from_utf16_lossy(std::slice::from_raw_parts(p, n))));
        }
        if !p.is_null() {
            CoTaskMemFree(p as *const core::ffi::c_void);
        }
        out.unwrap_or_else(|| PathBuf::from("C:\\Program Files"))
    }
}
#[cfg(not(windows))]
pub fn program_files() -> PathBuf {
    PathBuf::from("/opt")
}

/// The protected copy of the exe that the tasks run.
pub fn secure_exe_path() -> PathBuf {
    program_files().join(INSTALL_DIR).join(EXE_NAME)
}

/// The bridge's folder for an exe started from `exe_dir`: if home.txt is next to it (protected copy),
/// the path from it, otherwise None (the bridge's folder is where the exe is).
pub fn installed_home(exe_dir: &Path) -> Option<PathBuf> {
    let s = std::fs::read_to_string(exe_dir.join(HOME_FILE)).ok()?;
    let p = PathBuf::from(s.trim_start_matches('\u{feff}').trim());
    (p.is_absolute() && p.is_dir()).then_some(p)
}

fn same_content(a: &Path, b: &Path) -> bool {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(ma), Ok(mb)) if ma.len() == mb.len() => {}
        _ => return false,
    }
    matches!((std::fs::read(a), std::fs::read(b)), (Ok(x), Ok(y)) if x == y)
}

/// The task will launch the same thing the user launched: the copy matches this exe,
/// and home.txt points to this bridge folder.
pub fn secure_copy_current() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let dst = secure_exe_path();
    let home = dst.parent().and_then(installed_home);
    same_content(&exe, &dst) && home.is_some_and(|h| same_dir(&h, &crate::base_dir()))
}

/// Windows paths are case-insensitive (a shortcut may give "c:\…" instead of "C:\…").
fn same_dir(a: &Path, b: &Path) -> bool {
    let n = |p: &Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    n(a) == n(b)
}

/// Put this exe and home.txt into Program Files (administrator rights only).
/// Returns the path to the copy; None — failed (then the tasks won't point to it).
fn install_secure_copy() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dst = secure_exe_path();
    let dir = dst.parent()?.to_path_buf();
    let home = crate::base_dir();
    let r: std::io::Result<()> = (|| {
        std::fs::create_dir_all(&dir)?;
        if !same_content(&exe, &dst) {
            let tmp = dir.join(format!("{EXE_NAME}.new"));
            std::fs::copy(&exe, &tmp)?;
            if let Err(e) = std::fs::rename(&tmp, &dst) {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
            log::info!("Protected copy of the bridge updated: {}", dst.display());
        }
        if !installed_home(&dir).is_some_and(|h| same_dir(&h, &home)) {
            let tmp = dir.join(format!("{HOME_FILE}.new"));
            std::fs::write(&tmp, home.to_string_lossy().as_bytes())?;
            std::fs::rename(&tmp, dir.join(HOME_FILE))?;
        }
        Ok(())
    })();
    match r {
        Ok(()) => Some(dst),
        Err(e) => {
            log::warn!("failed to update the protected copy in {}: {e}", dir.display());
            None
        }
    }
}

/// The command the task runs (None — no task).
fn task_command(name: &str) -> Option<String> {
    let mut c = Command::new("schtasks.exe");
    c.args(["/Query", "/TN", name, "/XML"]);
    #[cfg(windows)]
    c.creation_flags(NO_WINDOW);
    let o = c.output().ok().filter(|o| o.status.success())?;
    let xml = String::from_utf8_lossy(&o.stdout);
    let a = xml.find("<Command>")? + "<Command>".len();
    let b = a + xml[a..].find("</Command>")?;
    Some(xml[a..b].trim().trim_matches('"').replace("&amp;", "&"))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
pub fn is_elevated() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
            return false;
        }
        let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0u32;
        let ok = GetTokenInformation(tok, TokenElevation, &mut e as *mut _ as *mut _, std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len);
        CloseHandle(tok);
        ok != 0 && e.TokenIsElevated != 0
    }
}
#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    true
}

fn schtasks(args: &[&str]) -> bool {
    let mut c = Command::new("schtasks.exe");
    c.args(args);
    #[cfg(windows)]
    c.creation_flags(NO_WINDOW);
    c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

pub fn task_exists(name: &str) -> bool {
    schtasks(&["/Query", "/TN", name])
}

/// Is a second instance already running (mutex exists)? Does not create the mutex — for non-admin launch.
#[cfg(windows)]
pub fn instance_running() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::OpenMutexW;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    unsafe {
        let m = OpenMutexW(SYNCHRONIZE, 0, wide("Local\\Unwired.Instance").as_ptr());
        if m.is_null() {
            return false;
        }
        CloseHandle(m);
        true
    }
}

/// Restart with administrator rights. true — a new process was started, this one must exit.
#[cfg(windows)]
pub fn relaunch_elevated(args: &[String]) -> bool {
    // no arguments — via the task: no UAC prompt (only if the task launches this very exe)
    if args.is_empty() && task_exists(TASK) && secure_copy_current() && schtasks(&["/Run", "/TN", TASK]) {
        return true;
    }
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let exe = std::env::current_exe().unwrap_or_default();
    let params = args.iter().map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() }).collect::<Vec<_>>().join(" ");
    let dir = exe.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            wide("runas").as_ptr(),
            wide(&exe.to_string_lossy()).as_ptr(),
            wide(&params).as_ptr(),
            wide(&dir).as_ptr(),
            SW_SHOWNORMAL,
        )
    };
    r as usize > 32
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Create/update the task (administrator rights only).
fn write_task(name: &str, exe: &Path, args: &str, at_logon: bool) -> bool {
    let user = format!("{}\\{}", std::env::var("USERDOMAIN").unwrap_or_default(), std::env::var("USERNAME").unwrap_or_default());
    let dir = exe.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let trigger = if at_logon {
        format!("<Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{}</UserId><Delay>PT10S</Delay></LogonTrigger></Triggers>", xml_escape(&user))
    } else {
        String::new()
    };
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Unwired — run with administrator rights without a UAC prompt</Description></RegistrationInfo>
  {trigger}
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{exe}</Command><Arguments>{args}</Arguments><WorkingDirectory>{dir}</WorkingDirectory></Exec></Actions>
</Task>
"#,
        user = xml_escape(&user),
        exe = xml_escape(&exe.to_string_lossy()),
        args = xml_escape(args),
        dir = xml_escape(&dir),
    );
    // Put the XML next to the protected copy (only an administrator can write there), not in %TEMP%:
    // otherwise an unprivileged program could swap the file between the write and /Create.
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_else(std::env::temp_dir);
    let p = dir.join(format!("task_{}.xml", if at_logon { "auto" } else { "run" }));
    let mut bytes = vec![0xFF, 0xFE];
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    if std::fs::write(&p, bytes).is_err() {
        return false;
    }
    let ok = schtasks(&["/Create", "/TN", name, "/XML", &p.to_string_lossy(), "/F"]);
    let _ = std::fs::remove_file(&p);
    ok
}

/// Call from the admin process: the on-demand launch task (and migration of the old autostart).
pub fn ensure_tasks() {
    if !is_elevated() {
        return;
    }
    let Some(exe) = install_secure_copy() else {
        // tasks that still launch an exe from a folder anyone can modify — remove
        let secure = secure_exe_path();
        for name in [TASK, TASK_AUTO] {
            if task_command(name).is_some_and(|c| !same_dir(Path::new(&c), &secure)) {
                let _ = schtasks(&["/Delete", "/TN", name, "/F"]);
                log::warn!("task '{name}' removed: it launched an unprotected exe");
            }
        }
        log::warn!("tasks not updated — launch will ask for administrator rights");
        return;
    };
    let legacy_auto = migrate_legacy();
    // the old task from autostart_on.bat had a logon trigger — that was the autostart
    let old_logon = legacy_auto || {
        let mut c = Command::new("schtasks.exe");
        c.args(["/Query", "/TN", TASK, "/XML"]);
        #[cfg(windows)]
        c.creation_flags(NO_WINDOW);
        c.output().map(|o| String::from_utf8_lossy(&o.stdout).contains("LogonTrigger")).unwrap_or(false)
    };
    if write_task(TASK, &exe, "--from-task", false) {
        log::info!("Task '{TASK}' updated: subsequent launches run with administrator rights without a UAC prompt");
    } else {
        log::warn!("failed to create task '{TASK}' — launch will ask for administrator rights");
    }
    // old autostart via the registry (no administrator rights) → task
    #[cfg(windows)]
    if crate::ui::autostart_reg_get() || old_logon {
        crate::ui::autostart_reg_clear();
        let _ = set_autostart(true);
    } else if task_exists(TASK_AUTO) {
        let _ = set_autostart(true); // move the old task to the protected copy
    }
}

/// Remove the tasks and protected copy under the old name "DS5 Bridge".
/// true — autostart was enabled under the old name (it must be migrated).
fn migrate_legacy() -> bool {
    let auto = task_exists(LEGACY_TASK_AUTO);
    for name in [LEGACY_TASK, LEGACY_TASK_AUTO] {
        if task_exists(name) && schtasks(&["/Delete", "/TN", name, "/F"]) {
            log::info!("Task with the old name '{name}' removed");
        }
    }
    let dir = program_files().join(LEGACY_DIR);
    if dir.is_dir() {
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => log::info!("Old protected copy removed: {}", dir.display()),
            Err(e) => log::warn!("failed to remove {}: {e}", dir.display()),
        }
    }
    auto
}

/// Remove everything the bridge created outside its folder: tasks and the protected copy in Program Files.
/// Called by the uninstaller (`unwired.exe --uninstall`, with administrator rights).
/// Exit code: 0 — removed, 2 — no administrator rights, 3 — the bridge is still running.
pub fn uninstall() -> i32 {
    if instance_running() {
        return 3;
    }
    if !is_elevated() {
        return 2;
    }
    for name in [TASK, TASK_AUTO, LEGACY_TASK, LEGACY_TASK_AUTO] {
        if task_exists(name) {
            let _ = schtasks(&["/Delete", "/TN", name, "/F"]);
        }
    }
    #[cfg(windows)]
    crate::ui::autostart_reg_clear();
    for dir in [INSTALL_DIR, LEGACY_DIR] {
        let d = program_files().join(dir);
        if d.is_dir() {
            let _ = std::fs::remove_dir_all(&d);
        }
    }
    0
}

pub fn autostart_get() -> bool {
    task_exists(TASK_AUTO)
}

pub fn set_autostart(on: bool) -> bool {
    if on {
        match install_secure_copy() {
            Some(exe) => write_task(TASK_AUTO, &exe, "--minimized --from-task", true),
            None => false,
        }
    } else {
        !task_exists(TASK_AUTO) || schtasks(&["/Delete", "/TN", TASK_AUTO, "/F"])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_dir_ignores_case_and_trailing_slash() {
        assert!(same_dir(Path::new(r"C:\DS5-Bridge\x\"), Path::new(r"c:\ds5-bridge\X")));
        assert!(!same_dir(Path::new(r"C:\a"), Path::new(r"C:\ab")));
    }

    #[test]
    fn installed_home_reads_home_txt() {
        let dir = std::env::temp_dir().join(format!("ds5_home_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        assert_eq!(installed_home(&dir), None, "without home.txt — the exe is in its own folder");
        let target = std::env::temp_dir();
        std::fs::write(dir.join(HOME_FILE), format!("\u{feff}{}\r\n", target.display())).unwrap();
        assert_eq!(installed_home(&dir), Some(target), "BOM and line break don't interfere");
        std::fs::write(dir.join(HOME_FILE), r"relative\path").unwrap();
        assert_eq!(installed_home(&dir), None, "relative path not accepted");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

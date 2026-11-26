//! Міст працює з правами адміністратора: інакше режим ПК не може клікати у вікна,
//! запущені від адміністратора (Windows UIPI). Щоб не питати UAC щоразу, міст сам
//! заводить у Планувальнику завдань дві задачі з «найвищими правами»:
//!   «DS5 Bridge»            — запуск на вимогу (звичайний запуск exe її й викликає);
//!   «DS5 Bridge Autostart»  — при вході в Windows, згорнутим (галочка в налаштуваннях).

#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

pub const TASK: &str = "DS5 Bridge";
pub const TASK_AUTO: &str = "DS5 Bridge Autostart";
const NO_WINDOW: u32 = 0x0800_0000;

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

/// Другий екземпляр уже працює (м'ютекс є)? Не створює м'ютекс — для неадмінського запуску.
#[cfg(windows)]
pub fn instance_running() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::OpenMutexW;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    unsafe {
        let m = OpenMutexW(SYNCHRONIZE, 0, wide("Local\\DS5Bridge.Instance").as_ptr());
        if m.is_null() {
            return false;
        }
        CloseHandle(m);
        true
    }
}

/// Перезапуститись з правами адміністратора. true — новий процес запущено, цей має вийти.
#[cfg(windows)]
pub fn relaunch_elevated(args: &[String]) -> bool {
    // без аргументів — через задачу: без запиту UAC
    if args.is_empty() && task_exists(TASK) && schtasks(&["/Run", "/TN", TASK]) {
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

/// Створити/оновити задачу (лише з правами адміністратора).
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
  <RegistrationInfo><Description>DS5 Bridge — run with administrator rights without a UAC prompt</Description></RegistrationInfo>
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
    let p = std::env::temp_dir().join(format!("ds5bridge_{}.xml", if at_logon { "auto" } else { "run" }));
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

/// Викликати з адмінського процесу: задача запуску на вимогу (і перенос старого автостарту).
pub fn ensure_tasks() {
    if !is_elevated() {
        return;
    }
    let exe = std::env::current_exe().unwrap_or_default();
    // стара задача з autostart_on.bat мала тригер входу — це й був автостарт
    let old_logon = {
        let mut c = Command::new("schtasks.exe");
        c.args(["/Query", "/TN", TASK, "/XML"]);
        #[cfg(windows)]
        c.creation_flags(NO_WINDOW);
        c.output().map(|o| String::from_utf8_lossy(&o.stdout).contains("LogonTrigger")).unwrap_or(false)
    };
    if write_task(TASK, &exe, "--from-task", false) {
        log::info!("Задача «{TASK}» оновлена: наступні запуски — з правами адміністратора без запиту UAC");
    } else {
        log::warn!("не вдалося створити задачу «{TASK}» — запуск проситиме права адміністратора");
    }
    // старий автостарт через реєстр (без прав адміністратора) → задача
    #[cfg(windows)]
    if crate::ui::autostart_reg_get() || old_logon {
        crate::ui::autostart_reg_clear();
        let _ = set_autostart(true);
    } else if task_exists(TASK_AUTO) {
        let _ = set_autostart(true); // оновити шлях, якщо папку перенесли
    }
}

pub fn autostart_get() -> bool {
    task_exists(TASK_AUTO)
}

pub fn set_autostart(on: bool) -> bool {
    if on {
        let exe = std::env::current_exe().unwrap_or_default();
        write_task(TASK_AUTO, &exe, "--minimized --from-task", true)
    } else {
        !task_exists(TASK_AUTO) || schtasks(&["/Delete", "/TN", TASK_AUTO, "/F"])
    }
}

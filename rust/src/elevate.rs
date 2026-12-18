//! Міст працює з правами адміністратора: інакше режим ПК не може клікати у вікна,
//! запущені від адміністратора (Windows UIPI). Щоб не питати UAC щоразу, міст сам
//! заводить у Планувальнику завдань дві задачі з «найвищими правами»:
//!   «Unwired»            — запуск на вимогу (звичайний запуск exe її й викликає);
//!   «Unwired Autostart»  — при вході в Windows, згорнутим (галочка в налаштуваннях).
//!
//! Задачі запускають не exe з папки моста (її може змінити будь-яка програма без прав
//! адміністратора — і тихо отримати адміністратора через задачу), а захищену копію в
//! `Program Files\Unwired\`. Поруч із копією — `home.txt` зі шляхом до папки моста
//! (data\, logs\). Обидва файли може записати лише адміністратор. Якщо exe у папці моста
//! змінився (нова збірка) або папку перенесли, задача не запускається: один раз з'являється
//! запит UAC, і адмінський процес оновлює копію.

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
/// Стара назва (DS5 Bridge): її задачі й копію в Program Files прибирає `migrate_legacy`.
const LEGACY_TASK: &str = "DS5 Bridge";
const LEGACY_TASK_AUTO: &str = "DS5 Bridge Autostart";
const LEGACY_DIR: &str = "DS5 Bridge";

/// Program Files — від системи, а не зі змінної середовища (її користувач може підмінити).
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

/// Захищена копія exe, яку запускають задачі.
pub fn secure_exe_path() -> PathBuf {
    program_files().join(INSTALL_DIR).join(EXE_NAME)
}

/// Папка моста для exe, запущеного з `exe_dir`: якщо поруч лежить home.txt (захищена копія) —
/// шлях із нього, інакше None (папка моста — там, де exe).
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

/// Задача запустить те саме, що запустив користувач: копія збігається з цим exe,
/// а home.txt вказує на цю папку моста.
pub fn secure_copy_current() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let dst = secure_exe_path();
    let home = dst.parent().and_then(installed_home);
    same_content(&exe, &dst) && home.is_some_and(|h| same_dir(&h, &crate::base_dir()))
}

/// Шляхи Windows не чутливі до регістру (ярлик може дати «c:\…» замість «C:\…»).
fn same_dir(a: &Path, b: &Path) -> bool {
    let n = |p: &Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    n(a) == n(b)
}

/// Покласти цей exe і home.txt у Program Files (лише з правами адміністратора).
/// Повертає шлях до копії; None — не вдалося (тоді задачі на неї не вказуватимуть).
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
            log::info!("Захищена копія моста оновлена: {}", dst.display());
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
            log::warn!("не вдалося оновити захищену копію в {}: {e}", dir.display());
            None
        }
    }
}

/// Команда, яку запускає задача (None — задачі немає).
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

/// Другий екземпляр уже працює (м'ютекс є)? Не створює м'ютекс — для неадмінського запуску.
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

/// Перезапуститись з правами адміністратора. true — новий процес запущено, цей має вийти.
#[cfg(windows)]
pub fn relaunch_elevated(args: &[String]) -> bool {
    // без аргументів — через задачу: без запиту UAC (лише якщо задача запустить цей самий exe)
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
    // XML кладемо поруч із захищеною копією (пише лише адміністратор), а не в %TEMP%:
    // інакше програма без прав могла б підмінити файл між записом і /Create.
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

/// Викликати з адмінського процесу: задача запуску на вимогу (і перенос старого автостарту).
pub fn ensure_tasks() {
    if !is_elevated() {
        return;
    }
    let Some(exe) = install_secure_copy() else {
        // задачі, що досі запускають exe з папки, яку може змінити будь-хто, — прибрати
        let secure = secure_exe_path();
        for name in [TASK, TASK_AUTO] {
            if task_command(name).is_some_and(|c| !same_dir(Path::new(&c), &secure)) {
                let _ = schtasks(&["/Delete", "/TN", name, "/F"]);
                log::warn!("задачу «{name}» видалено: вона запускала незахищений exe");
            }
        }
        log::warn!("задачі не оновлено — запуск проситиме права адміністратора");
        return;
    };
    let legacy_auto = migrate_legacy();
    // стара задача з autostart_on.bat мала тригер входу — це й був автостарт
    let old_logon = legacy_auto || {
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
        let _ = set_autostart(true); // перевести стару задачу на захищену копію
    }
}

/// Прибрати задачі й захищену копію під старою назвою «DS5 Bridge».
/// true — під старою назвою був увімкнений автостарт (його треба перенести).
fn migrate_legacy() -> bool {
    let auto = task_exists(LEGACY_TASK_AUTO);
    for name in [LEGACY_TASK, LEGACY_TASK_AUTO] {
        if task_exists(name) && schtasks(&["/Delete", "/TN", name, "/F"]) {
            log::info!("Задачу зі старою назвою «{name}» видалено");
        }
    }
    let dir = program_files().join(LEGACY_DIR);
    if dir.is_dir() {
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => log::info!("Стару захищену копію видалено: {}", dir.display()),
            Err(e) => log::warn!("не вдалося видалити {}: {e}", dir.display()),
        }
    }
    auto
}

/// Прибрати все, що міст завів поза своєю папкою: задачі й захищену копію в Program Files.
/// Викликає деінсталятор (`unwired.exe --uninstall`, з правами адміністратора).
/// Код виходу: 0 — прибрано, 2 — немає прав адміністратора, 3 — міст ще працює.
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
        assert_eq!(installed_home(&dir), None, "без home.txt — exe у своїй папці");
        let target = std::env::temp_dir();
        std::fs::write(dir.join(HOME_FILE), format!("\u{feff}{}\r\n", target.display())).unwrap();
        assert_eq!(installed_home(&dir), Some(target), "BOM і перенос рядка не заважають");
        std::fs::write(dir.join(HOME_FILE), r"relative\path").unwrap();
        assert_eq!(installed_home(&dir), None, "відносний шлях не приймаємо");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

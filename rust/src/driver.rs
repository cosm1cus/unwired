//! Windows: switching the dongle to WinUSB on any USB port (no Zadig),
//! process priority and timer resolution, usbip attach/detach.
//!
//! Windows binds a driver to the device instance (i.e. the port) and on a new port installs
//! its own Bluetooth driver again. We find the already installed Zadig package (oemNN.inf) and
//! force-install it via UpdateDriverForPlugAndPlayDevices.

#[allow(unused_imports)]
use log::{info, warn};
use std::collections::HashSet;
use parking_lot::Mutex;
use std::time::Duration;

#[derive(Debug, PartialEq, Eq)]
pub enum DriverState {
    Ok,
    Absent,
    Fixed,
    Failed,
}

static STUCK: Mutex<Option<HashSet<String>>> = Mutex::new(None);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(40);

#[cfg(windows)]
fn ps(cmd: &str) -> String {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", cmd])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

#[cfg(windows)]
fn hwid(vid: u16, pid: u16) -> String {
    format!("USB\\VID_{vid:04X}&PID_{pid:04X}")
}

#[cfg(windows)]
fn present_devices(vid: u16, pid: u16) -> Vec<(String, String)> {
    let out = ps(&format!(
        "Get-PnpDevice -PresentOnly | Where-Object {{ $_.InstanceId -like '{}\\*' }} | ForEach-Object {{ \
         $s = (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_Service \
         -ErrorAction SilentlyContinue).Data; \"$($_.InstanceId)|$s\" }}",
        hwid(vid, pid)
    ));
    out.lines()
        .filter_map(|l| l.trim().split_once('|').map(|(a, b)| (a.to_string(), b.to_string())))
        .collect()
}

#[cfg(windows)]
fn find_winusb_inf(vid: u16, pid: u16) -> Option<String> {
    let out = ps(&format!(
        "Get-PnpDevice | Where-Object {{ $_.InstanceId -like '{}\\*' }} | ForEach-Object {{ \
         $s = (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_Service \
         -ErrorAction SilentlyContinue).Data; \
         $i = (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_DriverInfPath \
         -ErrorAction SilentlyContinue).Data; \"$s|$i\" }}",
        hwid(vid, pid)
    ));
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    for l in out.lines() {
        if let Some((svc, inf)) = l.trim().split_once('|') {
            if svc.eq_ignore_ascii_case("winusb") && !inf.is_empty() {
                let p = format!("{windir}\\INF\\{inf}");
                if std::path::Path::new(&p).exists() {
                    return Some(p);
                }
            }
        }
    }
    // fallback: scan oem*.inf
    let want = hwid(vid, pid).to_uppercase();
    let mut best: Option<(std::time::SystemTime, String)> = None;
    for e in std::fs::read_dir(format!("{windir}\\INF")).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_lowercase();
        if !(name.starts_with("oem") && name.ends_with(".inf")) {
            continue;
        }
        let Some(text) = read_inf(&e.path()) else { continue };
        if text.contains(&want) && text.contains("WINUSB") {
            let mt = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            if best.as_ref().map(|b| mt > b.0).unwrap_or(true) {
                best = Some((mt, e.path().to_string_lossy().into_owned()));
            }
        }
    }
    best.map(|b| b.1)
}

/// INF of the Windows Bluetooth driver for the dongle (the one that loads the Barrot firmware):
/// taken from any dongle instance that was on BTHUSB; the vendor oem*.inf goes first.
#[cfg(windows)]
fn find_bt_inf(vid: u16, pid: u16) -> Option<String> {
    let out = ps(&format!(
        "Get-PnpDevice | Where-Object {{ $_.InstanceId -like '{}\\*' }} | ForEach-Object {{ \
         $s = (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_Service \
         -ErrorAction SilentlyContinue).Data; \
         $i = (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_DriverInfPath \
         -ErrorAction SilentlyContinue).Data; \"$s|$i\" }}",
        hwid(vid, pid)
    ));
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let mut infs: Vec<String> = out
        .lines()
        .filter_map(|l| l.trim().split_once('|'))
        .filter(|(svc, inf)| svc.eq_ignore_ascii_case("bthusb") && !inf.is_empty())
        .map(|(_, inf)| inf.to_string())
        .collect();
    infs.sort_by_key(|i| !i.to_lowercase().starts_with("oem"));
    if let Some(p) = infs
        .into_iter()
        .map(|i| format!("{windir}\\INF\\{i}"))
        .find(|p| std::path::Path::new(p).exists())
    {
        return Some(p);
    }
    // All ports are already on WinUSB — look for the Barrot driver package itself: first the published
    // oem*.inf, then the Windows driver store.
    let want = format!("VID_{vid:04X}&PID_{pid:04X}");
    let is_bt = |path: &std::path::Path| {
        read_inf(path).map(|t| t.contains(&want) && !t.contains("WINUSB")).unwrap_or(false)
    };
    if let Ok(rd) = std::fs::read_dir(format!("{windir}\\INF")) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_lowercase();
            if n.starts_with("oem") && n.ends_with(".inf") && is_bt(&e.path()) {
                return Some(e.path().to_string_lossy().into_owned());
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(format!("{windir}\\System32\\DriverStore\\FileRepository")) {
        for d in rd.flatten() {
            let Ok(files) = std::fs::read_dir(d.path()) else { continue };
            for f in files.flatten() {
                let n = f.file_name().to_string_lossy().to_lowercase();
                if n.ends_with(".inf") && is_bt(&f.path()) {
                    return Some(f.path().to_string_lossy().into_owned());
                }
            }
        }
    }
    None
}

/// INF text in upper case (UTF-8/ANSI or UTF-16 with or without BOM).
#[cfg(windows)]
fn read_inf(path: &std::path::Path) -> Option<String> {
    let raw = std::fs::read(path).ok()?;
    let utf16 = raw.starts_with(&[0xFF, 0xFE]) || (raw.len() > 4 && raw[1] == 0 && raw[3] == 0);
    let text = if utf16 {
        let start = if raw.starts_with(&[0xFF, 0xFE]) { 2 } else { 0 };
        let u: Vec<u16> = raw[start..].chunks(2).map(|c| u16::from_le_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect();
        String::from_utf16_lossy(&u)
    } else {
        String::from_utf8_lossy(&raw).into_owned()
    };
    Some(text.to_uppercase())
}

/// After a full power loss the Barrot dongle wakes up with its built-in old firmware,
/// with which the controller does not connect. The real firmware is loaded only by the Barrot
/// Windows driver. So: install the Windows driver for ~10 s, then switch back to WinUSB.
#[cfg(windows)]
pub fn reload_firmware(vid: u16, pid: u16) -> Result<(), String> {
    let bt = find_bt_inf(vid, pid).ok_or("Windows Bluetooth driver for the dongle not found")?;
    let wu = find_winusb_inf(vid, pid).ok_or("WinUSB driver for the dongle not found")?;
    info!(
        "The dongle is running its built-in firmware — letting the Windows driver ({}) load the real one ...",
        bt.rsplit('\\').next().unwrap_or(&bt)
    );
    match run_elevated(
        &format!("--reload-firmware {vid:04X} {pid:04X} \"{bt}\" \"{wu}\""),
        INSTALL_TIMEOUT * 2 + FIRMWARE_LOAD,
    )? {
        true => Ok(()),
        false => Err("Windows did not switch the driver in time".into()),
    }
}

/// How long to wait for the Windows driver to load the firmware into the dongle.
pub const FIRMWARE_LOAD: Duration = Duration::from_secs(10);

/// Service mode `--reload-firmware VID PID BT_INF WINUSB_INF` (with administrator rights).
#[cfg(windows)]
pub fn reload_firmware_elevated(vid: u16, pid: u16, bt_inf: &str, wu_inf: &str) -> Result<(), String> {
    force_install(vid, pid, bt_inf)?;
    std::thread::sleep(FIRMWARE_LOAD);
    force_install(vid, pid, wu_inf)?;
    Ok(())
}

#[cfg(not(windows))]
pub fn reload_firmware(_vid: u16, _pid: u16) -> Result<(), String> {
    Err("Windows only".into())
}
#[cfg(not(windows))]
pub fn reload_firmware_elevated(_v: u16, _p: u16, _a: &str, _b: &str) -> Result<(), String> {
    Err("Windows only".into())
}

/// Runs in a separate process (`--install-driver VID PID INF`): Windows sometimes hangs
/// on a driver replacement, and the process can be killed on timeout.
#[cfg(windows)]
pub fn force_install(vid: u16, pid: u16, inf: &str) -> Result<bool, String> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::UpdateDriverForPlugAndPlayDevicesW;
    let w = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let id = w(&hwid(vid, pid));
    let inf = w(inf);
    let mut reboot = 0i32;
    // INSTALLFLAG_FORCE | INSTALLFLAG_NONINTERACTIVE
    let ok = unsafe { UpdateDriverForPlugAndPlayDevicesW(std::ptr::null_mut(), id.as_ptr(), inf.as_ptr(), 0x1 | 0x4, &mut reboot) };
    if ok != 0 {
        Ok(reboot != 0)
    } else {
        Err(format!("{}", std::io::Error::last_os_error()))
    }
}

#[cfg(windows)]
pub fn ensure_winusb(vid: u16, pid: u16) -> DriverState {
    let devs = present_devices(vid, pid);
    if devs.is_empty() {
        *STUCK.lock() = None;
        return DriverState::Absent;
    }
    if devs.iter().all(|(_, s)| s.eq_ignore_ascii_case("winusb")) {
        return DriverState::Ok;
    }
    let todo: HashSet<String> =
        devs.iter().filter(|(_, s)| !s.eq_ignore_ascii_case("winusb")).map(|(i, _)| i.clone()).collect();
    if let Some(stuck) = STUCK.lock().as_ref() {
        if todo.is_subset(stuck) {
            return DriverState::Failed; // already tried — waiting for the dongle to be replugged
        }
    }
    let Some(inf) = find_winusb_inf(vid, pid) else {
        crate::ui::set_dongle(crate::ui::Dongle::Problem(
            "The dongle uses the Windows Bluetooth driver. Run Zadig once and install WinUSB for it.".into(),
        ));
        warn!("!! The dongle is held by the Windows Bluetooth driver, and no WinUSB package from Zadig was found. \
               Run tools\\zadig-*.exe once → USB2.0-BT/BARROT ({vid:04X} {pid:04X}) → WinUSB.");
        return DriverState::Failed;
    };
    let ports: Vec<&str> = todo.iter().map(|i| i.rsplit('\\').next().unwrap_or(i)).collect();
    info!(
        "Dongle on a new port ({}) with the Windows driver — switching to WinUSB ({}) ...",
        ports.join(", "),
        inf.rsplit('\\').next().unwrap_or(&inf)
    );
    crate::ui::set_dongle(crate::ui::Dongle::DriverSetup);
    crate::ui::event(crate::ui::Kind::Info, "The dongle is in a new USB port — switching it to WinUSB (confirm the Windows prompt)…");
    match run_elevated_install(vid, pid, &inf) {
        Ok(true) => {
            info!("  WinUSB installed");
            DriverState::Fixed
        }
        Ok(false) => {
            STUCK.lock().get_or_insert_with(HashSet::new).extend(todo);
            warn!("!! Windows did not replace the driver within {} s. Unplug the dongle, wait 5 s \
                   and plug it back in — the bridge will try again.", INSTALL_TIMEOUT.as_secs());
            DriverState::Failed
        }
        Err(e) => {
            STUCK.lock().get_or_insert_with(HashSet::new).extend(todo);
            warn!("!! Failed to switch the driver: {e}");
            DriverState::Failed
        }
    }
}

/// Runs `unwired.exe --install-driver …` with administrator rights (UAC prompt if
/// the bridge was started without them). Ok(true) — success, Ok(false) — timeout.
#[cfg(windows)]
fn run_elevated_install(vid: u16, pid: u16, inf: &str) -> Result<bool, String> {
    run_elevated(&format!("--install-driver {vid:04X} {pid:04X} \"{inf}\""), INSTALL_TIMEOUT)
}

#[cfg(windows)]
fn run_elevated(args: &str, timeout: Duration) -> Result<bool, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, TerminateProcess, WaitForSingleObject};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let w = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let exe = w(&std::env::current_exe().map_err(|e| e.to_string())?.to_string_lossy());
    let params = w(args);
    let verb = w("runas");
    // ShellExecuteEx should be called with COM initialized (the thread is from the tokio pool)
    unsafe {
        use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
        CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
    }
    let mut sei: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    sei.fMask = SEE_MASK_NOCLOSEPROCESS;
    sei.lpVerb = verb.as_ptr();
    sei.lpFile = exe.as_ptr();
    sei.lpParameters = params.as_ptr();
    sei.nShow = SW_HIDE;
    if unsafe { ShellExecuteExW(&mut sei) } == 0 || sei.hProcess.is_null() {
        let e = std::io::Error::last_os_error();
        return Err(if e.raw_os_error() == Some(1223) {
            "administrator rights request was cancelled".into()
        } else {
            e.to_string()
        });
    }
    let h = sei.hProcess;
    let r = unsafe { WaitForSingleObject(h, timeout.as_millis() as u32) };
    let out = if r == WAIT_OBJECT_0 {
        let mut code = 1u32;
        unsafe { GetExitCodeProcess(h, &mut code) };
        if code == 0 { Ok(true) } else { Err(format!("code {code}. Run Zadig manually")) }
    } else {
        unsafe { TerminateProcess(h, 1) };
        Ok(false)
    };
    unsafe { CloseHandle(h) };
    out
}

#[cfg(not(windows))]
pub fn ensure_winusb(_vid: u16, _pid: u16) -> DriverState {
    DriverState::Ok
}
#[cfg(not(windows))]
pub fn force_install(_vid: u16, _pid: u16, _inf: &str) -> Result<bool, String> {
    Err("Windows only".into())
}

/// 1 ms timer and high process priority (audio to the controller goes out every 21.33 ms).
/// For minimized/hidden windows Windows 11 "rounds" timers up to 15.6 ms (power saving) —
/// we disable this power saving for the bridge.
pub fn tune_process() {
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::Media::timeBeginPeriod(1);
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, ProcessPowerThrottling, SetPriorityClass, SetProcessInformation,
            HIGH_PRIORITY_CLASS, PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
        };
        SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
        // ControlMask — what we control, StateMask 0 — "do not restrict"
        let st = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: 0,
        };
        let ok = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &st as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
        if ok == 0 {
            log::debug!("SetProcessInformation(power throttling): {}", std::io::Error::last_os_error());
        }
    }
}

/// Precise sleep for the audio stream: Windows high-resolution timer (independent of whether the
/// window is minimized), highest thread priority.
pub struct PreciseSleeper {
    #[cfg(windows)]
    timer: windows_sys::Win32::Foundation::HANDLE,
}
unsafe impl Send for PreciseSleeper {}

impl PreciseSleeper {
    pub fn new_for_audio_thread() -> PreciseSleeper {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Threading::{
                CreateWaitableTimerExW, GetCurrentThread, SetThreadPriority, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                THREAD_PRIORITY_TIME_CRITICAL, TIMER_ALL_ACCESS,
            };
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
            let t = CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            );
            if t.is_null() {
                log::warn!("high-resolution timer unavailable: {}", std::io::Error::last_os_error());
            }
            PreciseSleeper { timer: t }
        }
        #[cfg(not(windows))]
        PreciseSleeper {}
    }

    pub fn sleep(&self, d: Duration) {
        #[cfg(windows)]
        unsafe {
            if !self.timer.is_null() {
                use windows_sys::Win32::System::Threading::{SetWaitableTimer, WaitForSingleObject, INFINITE};
                let due: i64 = -((d.as_nanos() / 100) as i64); // relative, in 100 ns units
                if SetWaitableTimer(self.timer, &due, 0, None, std::ptr::null(), 0) != 0 {
                    WaitForSingleObject(self.timer, INFINITE);
                    return;
                }
            }
        }
        std::thread::sleep(d);
    }
}

/// Disables "QuickEdit" in the console: otherwise a click in the window pauses the output.
pub fn disable_quick_edit() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::{GetConsoleMode, GetStdHandle, SetConsoleMode, STD_INPUT_HANDLE};
        let h = GetStdHandle(STD_INPUT_HANDLE);
        let mut mode = 0u32;
        if GetConsoleMode(h, &mut mode) != 0 {
            // ENABLE_QUICK_EDIT_MODE = 0x40, ENABLE_EXTENDED_FLAGS = 0x80
            SetConsoleMode(h, (mode & !0x40) | 0x80);
        }
    }
}

pub fn find_usbip() -> Option<String> {
    let pf = crate::elevate::program_files();
    let std_path = pf.join("USBip").join("usbip.exe");
    if std_path.exists() {
        return Some(std_path.to_string_lossy().into_owned());
    }
    // With administrator rights — only from Program Files, where nothing can be placed without administrator:
    // otherwise a foreign usbip.exe from a folder in the user's PATH would run as administrator.
    let elevated = crate::elevate::is_elevated();
    let pf_lc = format!("{}\\", pf.to_string_lossy().to_lowercase());
    let trusted = |d: &std::path::Path| d.to_string_lossy().to_lowercase().starts_with(&pf_lc);
    if let Ok(path) = std::env::var("PATH") {
        for d in std::env::split_paths(&path) {
            if elevated && !trusted(&d) {
                continue;
            }
            for n in ["usbip.exe", "usbip"] {
                let p = d.join(n);
                if p.exists() {
                    return Some(p.to_string_lossy().into_owned());
                }
            }
        }
    }
    None
}

pub async fn run_cmd(exe: &str, args: &[&str]) -> (bool, String) {
    let mut c = tokio::process::Command::new(exe);
    c.args(args);
    #[cfg(windows)]
    {
        c.creation_flags(0x0800_0000);
    }
    match c.output().await {
        Ok(o) => {
            let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
            s.push_str(&String::from_utf8_lossy(&o.stderr));
            (o.status.success(), s.trim().to_string())
        }
        Err(e) => (false, e.to_string()),
    }
}

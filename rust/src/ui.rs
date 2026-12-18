//! State for the window: dongle, controllers P1–P4, activity log, settings, commands.
//!
//! The window itself is app.rs (Tauri) + ui/app (HTML/CSS/JS). The bridge runs in background threads; the window
//! only reads state (`Status`, bridges) and sends commands to the supervisor (`Cmd`). The detailed log is in logs\.

use crate::bridge::Bridge;
use crate::hci::Addr;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::collections::VecDeque;
use parking_lot::Mutex;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

pub const SLOTS: usize = 4;
pub const TITLE: &str = "Unwired";

// ---------------------------------------------------------------------------- shared state
/// Commands from the window to the supervisor.
pub enum Cmd {
    Pair,
    CancelPair,
    Forget(Addr),
    Disconnect(usize),
    /// the mode or game profiles changed: recompute how Windows sees the controllers
    ModeSettings,
}

#[derive(Clone, PartialEq)]
pub enum Dongle {
    Starting,
    Absent,
    DriverSetup,
    Firmware,
    Ready(String),
    Problem(String),
}

#[derive(Clone, Default, PartialEq)]
pub struct SlotView {
    pub addr: Option<Addr>,
    pub connected: bool,
    pub since: Option<Instant>,
    pub usb_port: Option<String>,
    /// when the virtual device is removed from Windows (the controller did not come back)
    pub detach_at: Option<Instant>,
    pub rate_in: u32,
    pub lat_in: Option<f32>,
    pub lat_audio: Option<f32>,
    pub stalls: u64,
}

#[derive(Clone, PartialEq)]
pub struct PairingView {
    pub until: Instant,
    pub found: Option<Addr>,
}

#[derive(Clone)]
pub struct Status {
    pub dongle: Dongle,
    pub usbip: Option<bool>,
    pub fatal: Option<String>,
    pub pairing: Option<PairingView>,
    pub slots: Vec<SlotView>,
    pub paired: Vec<Addr>,
    /// current mode (name) and the game profile that enabled it
    pub mode: (String, Option<String>),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Info,
    Good,
    Warn,
}

struct Event {
    time: String,
    kind: Kind,
    text: String,
}

pub struct Shared {
    pub status: Mutex<Status>,
    events: Mutex<VecDeque<Event>>,
    /// slot bridges P1–P4 (set by the supervisor)
    pub bridges: OnceLock<Vec<Arc<Bridge>>>,
    cmd_tx: mpsc::UnboundedSender<Cmd>,
    pub cmd_rx: Mutex<Option<mpsc::UnboundedReceiver<Cmd>>>,
    pub stop: watch::Sender<bool>,
    pub settings: Mutex<Settings>,
}

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

pub fn init(settings: Settings) -> Arc<Shared> {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (stop, _) = watch::channel(false);
    let sh = Arc::new(Shared {
        status: Mutex::new(Status {
            dongle: Dongle::Starting,
            usbip: None,
            fatal: None,
            pairing: None,
            slots: vec![SlotView::default(); SLOTS],
            paired: Vec::new(),
            mode: (String::new(), None),
        }),
        events: Mutex::new(VecDeque::new()),
        bridges: OnceLock::new(),
        cmd_tx,
        cmd_rx: Mutex::new(Some(cmd_rx)),
        stop,
        settings: Mutex::new(settings),
    });
    let _ = SHARED.set(sh.clone());
    sh
}

/// There is a window (not console mode).
pub fn shared() -> Option<&'static Arc<Shared>> {
    SHARED.get()
}

pub fn request_repaint() {
    repaint();
}

/// Hide the minimized window in the tray (setting).
pub fn minimize_to_tray() -> bool {
    SHARED.get().map(|s| s.settings.lock().minimize_to_tray).unwrap_or(true)
}

/// Tooltip on the tray icon: slot state.
pub fn tray_tooltip() -> String {
    let Some(sh) = SHARED.get() else { return TITLE.into() };
    let st = sh.status.lock().clone();
    let bridges = sh.bridges.get().cloned().unwrap_or_default();
    let mut parts = Vec::new();
    for (i, v) in st.slots.iter().enumerate() {
        if v.connected {
            let bat = bridges
                .get(i)
                .and_then(|b| b.peek_input())
                .as_deref()
                .and_then(Pad::parse)
                .map(|p| format!(" {}%{}", p.battery, if p.charging { "+" } else { "" }))
                .unwrap_or_default();
            parts.push(format!("P{} connected{bat}", i + 1));
        }
    }
    let line = match &st.dongle {
        Dongle::Ready(_) if parts.is_empty() => "No controller connected".to_string(),
        Dongle::Ready(_) => parts.join(" · "),
        Dongle::Absent => "Dongle not found".into(),
        Dongle::Problem(_) => "Dongle problem".into(),
        _ => "Starting…".into(),
    };
    let mut t = format!("{TITLE} — {line}");
    t.truncate(120);
    t
}

/// State change counter: the window redraws when it changes.
static VERSION: AtomicU64 = AtomicU64::new(0);

fn repaint() {
    VERSION.fetch_add(1, Ordering::Relaxed);
}

pub fn version() -> u64 {
    VERSION.load(Ordering::Relaxed)
}

/// Activity log for the window: (time, kind, text).
pub fn events() -> Vec<(String, Kind, String)> {
    SHARED.get().map(|s| s.events.lock().iter().map(|e| (e.time.clone(), e.kind, e.text.clone())).collect()).unwrap_or_default()
}

/// Command to the supervisor (from the window).
pub fn send_cmd(c: Cmd) {
    if let Some(sh) = SHARED.get() {
        let _ = sh.cmd_tx.send(c);
    }
}

/// New settings from the window: apply to the bridges, save, recompute the mode.
pub fn apply_settings(s: Settings) {
    let Some(sh) = SHARED.get() else { return };
    let before = sh.settings.lock().clone();
    if s == before {
        return;
    }
    if let Some(bs) = sh.bridges.get() {
        for b in bs {
            b.set_gain(s.haptics_gain);
            b.no_speaker.store(!s.speaker, std::sync::atomic::Ordering::Relaxed);
            b.spk_auto.store(s.speaker_auto, std::sync::atomic::Ordering::Relaxed);
            b.quiet_floor.store(s.quiet_haptics, std::sync::atomic::Ordering::Relaxed);
            b.ps_off.store(s.ps_triple_off, std::sync::atomic::Ordering::Relaxed);
            *b.resample.lock() = s.haptic_resample();
            if s.latency != before.latency {
                b.set_adaptive(s.adaptive());
                if !s.adaptive() {
                    b.set_single(false);
                    b.set_profile(s.controller_buffer(), 2);
                }
            }
        }
    }
    if s.latency != before.latency {
        // settings in the window take precedence over the test profile from the bat files
        let _ = std::fs::remove_file(crate::base_dir().join("data").join("live_profile.txt"));
    }
    crate::pcmode::configure(s.pc_control, &s.pc_chord, s.pc_speed);
    let mode_changed = s.controller_mode != before.controller_mode || s.profiles != before.profiles;
    s.save();
    *sh.settings.lock() = s;
    if mode_changed {
        send_cmd(Cmd::ModeSettings);
    }
    repaint();
}

/// Event for the activity log in the window (in English).
pub fn event(kind: Kind, text: impl Into<String>) {
    let Some(sh) = SHARED.get() else { return };
    let mut ev = sh.events.lock();
    ev.push_back(Event { time: clock(), kind, text: text.into() });
    while ev.len() > 300 {
        ev.pop_front();
    }
    drop(ev);
    repaint();
}

pub fn update(f: impl FnOnce(&mut Status)) {
    if let Some(sh) = SHARED.get() {
        f(&mut sh.status.lock());
        repaint();
    }
}

pub fn set_dongle(d: Dongle) {
    update(|s| s.dongle = d);
}

fn clock() -> String {
    #[cfg(windows)]
    unsafe {
        let mut t: windows_sys::Win32::Foundation::SYSTEMTIME = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
        format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
    }
    #[cfg(not(windows))]
    {
        let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
        format!("{:02}:{:02}:{:02}", s / 3600 % 24, s / 60 % 60, s % 60)
    }
}

// ---------------------------------------------------------------------------- settings
#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// haptics strength (1.0 = same as over the cable)
    pub haptics_gain: f32,
    /// game audio to the controller's speaker/headphones
    pub speaker: bool,
    /// hide the minimized window in the tray
    pub minimize_to_tray: bool,
    /// latency: "adaptive" (40×1 when the radio carries only haptics; 64×2 when audio/microphone too)
    /// | "reliable" (64×2 always) | legacy "low" (48) / "balanced" (56)
    pub latency: String,
    /// send the quietest events, which would vanish at 8 bits, with strength 1 of 127
    pub quiet_haptics: bool,
    /// audio to the speaker only when it is present (Auto); false — always full packets
    pub speaker_auto: bool,
    /// PC control from the controller
    pub pc_control: bool,
    /// chord that toggles PC control
    pub pc_chord: String,
    /// cursor speed (1.0 is normal)
    pub pc_speed: f32,
    /// how Windows sees the controllers: "dualsense" | "xbox360"
    pub controller_mode: String,
    /// warn about low battery (20% and 10%)
    pub battery_alerts: bool,
    /// three quick PS presses turn the controller off
    pub ps_triple_off: bool,
    /// game profiles: exe running → its own mode
    pub profiles: Vec<crate::procs::GameProfile>,
    /// DSU motion server for emulators (UDP 26760)
    pub dsu_server: bool,
    /// haptics feel: "authentic" (same as over the cable, no filter) | "smooth" (FIR up to 1350 Hz)
    pub haptics_character: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            haptics_gain: 1.0,
            speaker: true,
            minimize_to_tray: true,
            latency: "adaptive".into(),
            quiet_haptics: false,
            speaker_auto: true,
            pc_control: true,
            pc_chord: crate::pcmode::DEFAULT_CHORD.into(),
            pc_speed: 1.0,
            controller_mode: "dualsense".into(),
            battery_alerts: true,
            ps_triple_off: true,
            profiles: Vec::new(),
            dsu_server: false,
            haptics_character: "authentic".into(),
        }
    }
}

impl Settings {
    fn path() -> std::path::PathBuf {
        crate::base_dir().join("data").join("settings.json")
    }
    /// Haptics conversion 48→3 kHz according to the setting.
    pub fn haptic_resample(&self) -> crate::bridge::HapticResample {
        if self.haptics_character == "smooth" { crate::bridge::HapticResample::Fir } else { crate::bridge::HapticResample::Point }
    }

    pub fn adaptive(&self) -> bool {
        self.latency == "adaptive"
    }

    pub fn controller_buffer(&self) -> u8 {
        match self.latency.as_str() {
            "balanced" => 56,
            "low" => 48,
            _ => 64,
        }
    }
    pub fn load() -> Settings {
        std::fs::read_to_string(Self::path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    pub fn save(&self) {
        let p = Self::path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(p, s);
        }
    }
}

// ---------------------------------------------------------------------------- autostart
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
pub fn autostart_get() -> bool {
    crate::elevate::autostart_get() || autostart_reg_get()
}

#[cfg(windows)]
pub fn autostart_set(on: bool) -> bool {
    autostart_reg_clear();
    crate::elevate::set_autostart(on)
}

/// Legacy autostart via HKCU\...\Run (from before launching with administrator rights).
#[cfg(windows)]
pub fn autostart_reg_get() -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let mut len = 0u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(RUN_KEY).as_ptr(),
            wide(TITLE).as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut len,
        )
    };
    r == 0
}

#[cfg(windows)]
pub fn autostart_reg_clear() {
    use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, HKEY_CURRENT_USER};
    unsafe {
        RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), wide(TITLE).as_ptr());
    }
}

#[cfg(not(windows))]
pub fn autostart_get() -> bool {
    false
}
#[cfg(not(windows))]
pub fn autostart_set(_on: bool) -> bool {
    false
}

/// Is another instance already running? Then show its window.
#[cfg(windows)]
pub fn already_running() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE};
    unsafe {
        let m = CreateMutexW(std::ptr::null(), 0, wide("Local\\Unwired.Instance").as_ptr());
        if !m.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
            let w = FindWindowW(std::ptr::null(), wide(TITLE).as_ptr());
            if !w.is_null() {
                ShowWindow(w, SW_RESTORE);
                SetForegroundWindow(w);
            }
            return true;
        }
    }
    false
}
#[cfg(not(windows))]
pub fn already_running() -> bool {
    false
}

pub fn open_folder(p: std::path::PathBuf) {
    let _ = std::fs::create_dir_all(&p);
    let _ = std::process::Command::new("explorer").arg(p).spawn();
}

pub fn open_file(p: std::path::PathBuf) {
    let _ = std::process::Command::new("notepad").arg(p).spawn();
}

// ---------------------------------------------------------------------------- players
pub const PLAYER_RGB: [(u8, u8, u8); SLOTS] = [(0, 0, 255), (255, 0, 0), (0, 255, 0), (255, 0, 255)];
pub const PLAYER_LEDS: [u8; SLOTS] = [0x04, 0x0A, 0x15, 0x1B];

// ---------------------------------------------------------------------------- input
#[derive(Default, Clone)]
struct Pad {
    lx: u8,
    ly: u8,
    rx: u8,
    ry: u8,
    l2: u8,
    r2: u8,
    b: [u8; 3],
    gyro: [i16; 3],
    accel: [i16; 3],
    touch: [Option<(u16, u16)>; 2],
    battery: u8,
    charging: bool,
    full: bool,
    headphones: bool,
}

impl Pad {
    /// USB input 0x01 (64 bytes).
    fn parse(d: &[u8]) -> Option<Pad> {
        if d.len() < 64 || d[0] != 0x01 {
            return None;
        }
        let i16_at = |i: usize| i16::from_le_bytes([d[i], d[i + 1]]);
        let touch = |i: usize| {
            if d[i] & 0x80 != 0 {
                None
            } else {
                let x = d[i + 1] as u16 | ((d[i + 2] as u16 & 0x0F) << 8);
                let y = (d[i + 2] as u16 >> 4) | ((d[i + 3] as u16) << 4);
                Some((x, y))
            }
        };
        let bat = d[53];
        Some(Pad {
            lx: d[1],
            ly: d[2],
            rx: d[3],
            ry: d[4],
            l2: d[5],
            r2: d[6],
            b: [d[8], d[9], d[10]],
            gyro: [i16_at(16), i16_at(18), i16_at(20)],
            accel: [i16_at(22), i16_at(24), i16_at(26)],
            touch: [touch(33), touch(37)],
            battery: ((bat & 0x0F) * 10 + 5).min(100),
            charging: bat >> 4 == 1,
            full: bat >> 4 == 2,
            headphones: d[54] & 0x01 != 0,
        })
    }
    fn hat(&self) -> u8 {
        self.b[0] & 0x0F
    }
    fn up(&self) -> bool {
        matches!(self.hat(), 7 | 0 | 1)
    }
    fn right(&self) -> bool {
        matches!(self.hat(), 1..=3)
    }
    fn down(&self) -> bool {
        matches!(self.hat(), 3..=5)
    }
    fn left(&self) -> bool {
        matches!(self.hat(), 5..=7)
    }
    fn bit(&self, byte: usize, bit: u8) -> bool {
        self.b[byte] & (1 << bit) != 0
    }
}

// ---------------------------------------------------------------------------- demo
/// `--ui-demo`: fake state without a dongle, for looking at the window.
pub fn demo(view: &str) {
    let sh = init(Settings::default());
    if view == "pairing" {
        update(|s| s.pairing = Some(PairingView { until: Instant::now() + Duration::from_secs(33), found: None }));
    }
    let bridges: Vec<Arc<Bridge>> = (0..SLOTS).map(|_| Bridge::new(1.0, 48)).collect();
    let _ = sh.bridges.set(bridges.clone());
    let a1 = Addr([0x44, 0x33, 0x00, 0xCC, 0xBB, 0xAA]);
    let a2 = Addr([0x21, 0x43, 0x65, 0x87, 0xA9, 0xCB]);
    update(|s| {
        s.dongle = Dongle::Ready("02:00:00:DA:00:01".into());
        s.usbip = Some(true);
        s.paired = vec![a1, a2];
        s.slots[0] = SlotView {
            addr: Some(a1),
            connected: true,
            since: Some(Instant::now() - Duration::from_secs(1234)),
            usb_port: Some("1".into()),
            detach_at: None,
            rate_in: 250,
            lat_in: Some(0.1),
            lat_audio: Some(19.8),
            stalls: 0,
        };
        s.slots[1] = SlotView {
            addr: Some(a2),
            detach_at: Some(Instant::now() + Duration::from_secs(97)),
            usb_port: Some("2".into()),
            ..Default::default()
        };
    });
    for (k, t) in [
        (Kind::Good, "Dongle ready (02:00:00:DA:00:01). Press the PS button on a paired controller."),
        (Kind::Good, "P1: controller AA:BB:CC:00:33:44 connected."),
        (Kind::Good, "P1: Windows sees the controller as a wired DualSense (USB port 1)."),
        (Kind::Info, "P2: controller out of range or link lost — waiting for it to come back."),
    ] {
        event(k, t);
    }
    std::thread::spawn(move || {
        let t0 = Instant::now();
        loop {
            let t = t0.elapsed().as_secs_f32();
            let mut d = vec![0u8; 64];
            d[0] = 0x01;
            d[1] = (128.0 + 100.0 * (t * 1.3).cos()) as u8;
            d[2] = (128.0 + 100.0 * (t * 1.3).sin()) as u8;
            d[3] = (128.0 + 60.0 * (t * 0.7).sin()) as u8;
            d[4] = 128;
            d[5] = ((t * 0.9).sin().abs() * 255.0) as u8;
            d[6] = ((t * 0.5).cos().abs() * 200.0) as u8;
            let step = (t * 1.5) as u32;
            d[8] = (if step % 3 == 0 { 2 } else { 8 }) | if step % 4 == 1 { 0x20 } else { 0 } | if step % 5 == 2 { 0x80 } else { 0 };
            d[9] = if step % 6 == 3 { 0x01 } else { 0 };
            d[10] = 0;
            for (i, v) in [(16, (t * 2.0).sin() * 3000.0), (18, (t * 1.1).cos() * 1500.0), (20, 400.0)] {
                d[i..i + 2].copy_from_slice(&(v as i16).to_le_bytes());
            }
            for (i, v) in [(22, 300.0), (24, 8192.0 + (t * 3.0).sin() * 600.0), (26, -1200.0)] {
                d[i..i + 2].copy_from_slice(&(v as i16).to_le_bytes());
            }
            let (x, y) = ((960.0 + 700.0 * (t * 0.8).sin()) as u16, (540.0 + 300.0 * (t * 1.6).sin()) as u16);
            d[33] = 0x01;
            d[34] = x as u8;
            d[35] = ((x >> 8) as u8 & 0x0F) | ((y as u8 & 0x0F) << 4);
            d[36] = (y >> 4) as u8;
            d[37] = 0x80;
            d[53] = 0x07;
            bridges[0].demo_input(d);
            std::thread::sleep(Duration::from_millis(8));
        }
    });
}

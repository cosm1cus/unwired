//! Вікно моста (egui): донгл, геймпади P1–P4, живий інпут, тести, журнал подій.
//!
//! Інтерфейс — англійською (для GitHub). Міст працює у фонових потоках; вікно лише читає
//! стан (`Status`, мости) і шле команди супервізору (`Cmd`). Детальний лог — у logs\.

use crate::bridge::{Bridge, TestSignal, TriggerTest};
use crate::hci::Addr;
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, FontFamily, FontId, Frame, Id, Layout, Margin, Pos2, Rect, RichText,
    Sense, Shape, Stroke, StrokeKind, Ui, Vec2,
};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use parking_lot::Mutex;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

pub const SLOTS: usize = 4;
pub const TITLE: &str = "DS5 Bridge";

// ---------------------------------------------------------------------------- спільний стан
/// Команди з вікна супервізору.
pub enum Cmd {
    Pair,
    CancelPair,
    Forget(Addr),
    Disconnect(usize),
    /// змінились режим або профілі ігор — перерахувати, як Windows бачить геймпади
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
    /// коли віртуальний пристрій приберуть з Windows (контролер не повернувся)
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
    /// поточний режим (назва) і гра з профілю, через яку він увімкнений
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
    /// мости слотів P1–P4 (ставить супервізор)
    pub bridges: OnceLock<Vec<Arc<Bridge>>>,
    cmd_tx: mpsc::UnboundedSender<Cmd>,
    pub cmd_rx: Mutex<Option<mpsc::UnboundedReceiver<Cmd>>>,
    pub stop: watch::Sender<bool>,
    ctx: OnceLock<egui::Context>,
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
        ctx: OnceLock::new(),
        settings: Mutex::new(settings),
    });
    let _ = SHARED.set(sh.clone());
    sh
}

/// Є вікно (а не консольний режим).
pub fn shared() -> Option<&'static Arc<Shared>> {
    SHARED.get()
}

pub fn request_repaint() {
    repaint();
}

/// Згорнуте вікно ховати в трей (налаштування).
pub fn minimize_to_tray() -> bool {
    SHARED.get().map(|s| s.settings.lock().minimize_to_tray).unwrap_or(true)
}

/// Підказка на іконці в треї: стан слотів.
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

fn repaint() {
    if let Some(c) = SHARED.get().and_then(|s| s.ctx.get()) {
        c.request_repaint();
    }
}

/// Подія для журналу у вікні (англійською).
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

// ---------------------------------------------------------------------------- налаштування
#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// сила хаптики (1.0 = як по кабелю)
    pub haptics_gain: f32,
    /// звук гри на динамік/навушники геймпада
    pub speaker: bool,
    /// згорнуте вікно ховати в трей
    pub minimize_to_tray: bool,
    /// буфер геймпада: "low" (48) | "balanced" (56) | "reliable" (64)
    pub latency: String,
    /// найтихіші події, що в 8 бітах зникли б, слати з силою 1 з 127
    pub quiet_haptics: bool,
    /// звук на динамік лише коли він є (Auto); false — завжди повні пакети
    pub speaker_auto: bool,
    /// керування ПК з геймпада
    pub pc_control: bool,
    /// комбінація, що вмикає/вимикає режим ПК
    pub pc_chord: String,
    /// швидкість курсора (1.0 — звичайна)
    pub pc_speed: f32,
    /// як Windows бачить геймпади: "dualsense" | "xbox360"
    pub controller_mode: String,
    /// попереджати про низький заряд (20 % і 10 %)
    pub battery_alerts: bool,
    /// профілі ігор: запущено exe → свій режим
    pub profiles: Vec<crate::procs::GameProfile>,
    /// DSU-сервер руху для емуляторів (UDP 26760)
    pub dsu_server: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            haptics_gain: 1.0,
            speaker: true,
            minimize_to_tray: true,
            latency: "reliable".into(),
            quiet_haptics: false,
            speaker_auto: true,
            pc_control: true,
            pc_chord: crate::pcmode::DEFAULT_CHORD.into(),
            pc_speed: 1.0,
            controller_mode: "dualsense".into(),
            battery_alerts: true,
            profiles: Vec::new(),
            dsu_server: false,
        }
    }
}

impl Settings {
    fn path() -> std::path::PathBuf {
        crate::base_dir().join("data").join("settings.json")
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

// ---------------------------------------------------------------------------- автозапуск
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn autostart_get() -> bool {
    crate::elevate::autostart_get() || autostart_reg_get()
}

#[cfg(windows)]
fn autostart_set(on: bool) -> bool {
    autostart_reg_clear();
    crate::elevate::set_autostart(on)
}

/// Старий автостарт через HKCU\...\Run (до запуску з правами адміністратора).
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
fn autostart_get() -> bool {
    false
}
#[cfg(not(windows))]
fn autostart_set(_on: bool) -> bool {
    false
}

/// Інший екземпляр уже працює? Тоді показуємо його вікно.
#[cfg(windows)]
pub fn already_running() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE};
    unsafe {
        let m = CreateMutexW(std::ptr::null(), 0, wide("Local\\DS5Bridge.Instance").as_ptr());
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

fn open_folder(p: std::path::PathBuf) {
    let _ = std::fs::create_dir_all(&p);
    let _ = std::process::Command::new("explorer").arg(p).spawn();
}

fn open_file(p: std::path::PathBuf) {
    let _ = std::process::Command::new("notepad").arg(p).spawn();
}

// ---------------------------------------------------------------------------- кольори
const BG: Color32 = Color32::from_rgb(0x0E, 0x10, 0x15);
const PANEL: Color32 = Color32::from_rgb(0x13, 0x16, 0x1D);
const CARD: Color32 = Color32::from_rgb(0x19, 0x1D, 0x26);
const CARD_HI: Color32 = Color32::from_rgb(0x20, 0x25, 0x31);
const BORDER: Color32 = Color32::from_rgb(0x27, 0x2C, 0x38);
const TEXT: Color32 = Color32::from_rgb(0xE7, 0xE9, 0xEE);
const WEAK: Color32 = Color32::from_rgb(0x8C, 0x93, 0xA4);
const FAINT: Color32 = Color32::from_rgb(0x5A, 0x61, 0x70);
const ACCENT: Color32 = Color32::from_rgb(0x4C, 0x8D, 0xFF);
const GOOD: Color32 = Color32::from_rgb(0x3D, 0xD6, 0x8C);
const WARN: Color32 = Color32::from_rgb(0xF5, 0xB0, 0x41);
const BAD: Color32 = Color32::from_rgb(0xF2, 0x6D, 0x6D);
const OFF: Color32 = Color32::from_rgb(0x25, 0x2A, 0x35);
const LINE: Color32 = Color32::from_rgb(0x38, 0x3F, 0x4E);

/// Кольори гравців — як лайтбар (P1 синій, P2 червоний, P3 зелений, P4 рожевий).
const PLAYER_UI: [Color32; SLOTS] = [
    Color32::from_rgb(0x4C, 0x8D, 0xFF),
    Color32::from_rgb(0xFF, 0x5C, 0x6C),
    Color32::from_rgb(0x3D, 0xD6, 0x8C),
    Color32::from_rgb(0xE0, 0x6B, 0xFF),
];
pub const PLAYER_RGB: [(u8, u8, u8); SLOTS] = [(0, 0, 255), (255, 0, 0), (0, 255, 0), (255, 0, 255)];
pub const PLAYER_LEDS: [u8; SLOTS] = [0x04, 0x0A, 0x15, 0x1B];

const SWATCHES: [(u8, u8, u8); 6] = [(255, 255, 255), (255, 90, 0), (255, 220, 0), (0, 255, 120), (0, 200, 255), (255, 0, 120)];

fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

// ---------------------------------------------------------------------------- інпут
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
    /// USB-інпут 0x01 (64 байти).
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

// ---------------------------------------------------------------------------- застосунок
static DEMO_VIEW: OnceLock<String> = OnceLock::new();

struct App {
    sh: Arc<Shared>,
    sel: usize,
    settings_open: bool,
    log_open: bool,
    trig: [TriggerTest; SLOTS],
    lightbar: [Option<(u8, u8, u8)>; SLOTS],
    autostart: bool,
    /// запис нової комбінації: максимум одночасно натиснутих кнопок
    chord_rec: Option<u32>,
    forget: Option<Addr>,
    prev_conn: [bool; SLOTS],
    minimize: bool,
    /// поле «exe нового профілю» і список програм з вікнами для вибору
    new_profile: String,
    running_apps: Vec<String>,
}

pub fn run(minimized: bool) -> eframe::Result {
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(TITLE)
            .with_inner_size([1100.0, 860.0])
            .with_min_inner_size([880.0, 600.0])
            .with_icon(Arc::new(icon())),
        ..Default::default()
    };
    let sh = SHARED.get().expect("ui::init").clone();
    eframe::run_native(
        TITLE,
        opts,
        Box::new(move |cc| {
            let _ = sh.ctx.set(cc.egui_ctx.clone());
            setup_style(&cc.egui_ctx);
            #[cfg(windows)]
            {
                let ic = icon();
                crate::tray::start(ic.rgba, ic.width);
            }
            let demo = DEMO_VIEW.get().map(|s| s.as_str()).unwrap_or("");
            Ok(Box::new(App {
                sh,
                sel: if demo == "empty" { 2 } else if demo == "offline" { 1 } else { 0 },
                settings_open: demo == "settings",
                log_open: true,
                trig: [TriggerTest::Off; SLOTS],
                lightbar: [None; SLOTS],
                autostart: autostart_get(),
                chord_rec: None,
                forget: None,
                prev_conn: [demo != "", false, false, false],
                minimize: minimized,
                new_profile: String::new(),
                running_apps: Vec::new(),
            }))
        }),
    )
}

fn setup_style(ctx: &egui::Context) {
    // Segoe UI — як у Windows; якщо немає — вбудовані шрифти egui
    let mut fonts = egui::FontDefinitions::default();
    let dir = std::path::Path::new("C:\\Windows\\Fonts");
    let mut semibold_fam = Vec::new();
    if let Ok(b) = std::fs::read(dir.join("segoeui.ttf")) {
        fonts.font_data.insert("segoe".into(), Arc::new(egui::FontData::from_owned(b)));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "segoe".into());
    }
    if let Ok(b) = std::fs::read(dir.join("seguisb.ttf")) {
        fonts.font_data.insert("segoe-sb".into(), Arc::new(egui::FontData::from_owned(b)));
        semibold_fam.push("segoe-sb".to_string());
    }
    let prop = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    semibold_fam.extend(prop);
    fonts.families.insert(FontFamily::Name("semibold".into()), semibold_fam);
    ctx.set_fonts(fonts);

    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |s| {
        use egui::TextStyle::*;
        s.text_styles.insert(Body, FontId::proportional(14.0));
        s.text_styles.insert(Button, FontId::proportional(14.0));
        s.text_styles.insert(Small, FontId::proportional(12.0));
        s.text_styles.insert(Heading, semibold(20.0));
        s.text_styles.insert(Monospace, FontId::monospace(12.5));
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 6.0);
        s.spacing.interact_size.y = 28.0;
        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = CARD;
        v.window_stroke = Stroke::new(1.0, BORDER);
        v.window_corner_radius = 12.into();
        v.extreme_bg_color = Color32::from_rgb(0x0B, 0x0D, 0x11);
        v.faint_bg_color = CARD_HI;
        v.override_text_color = None;
        v.hyperlink_color = ACCENT;
        v.selection.bg_fill = ACCENT.gamma_multiply(0.45);
        v.selection.stroke = Stroke::new(1.0, TEXT);
        let w = &mut v.widgets;
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        for (st, fill) in [
            (&mut w.inactive, Color32::from_rgb(0x26, 0x2B, 0x37)),
            (&mut w.hovered, Color32::from_rgb(0x30, 0x36, 0x44)),
            (&mut w.active, Color32::from_rgb(0x38, 0x3F, 0x4F)),
            (&mut w.open, Color32::from_rgb(0x30, 0x36, 0x44)),
        ] {
            st.bg_fill = fill;
            st.weak_bg_fill = fill;
            st.corner_radius = 8.into();
            st.bg_stroke = Stroke::NONE;
            st.fg_stroke = Stroke::new(1.0, TEXT);
            st.expansion = 0.0;
        }
        w.hovered.bg_stroke = Stroke::new(1.0, LINE);
    });
}

/// Іконка вікна: синій квадрат зі «стіком».
pub fn icon() -> egui::IconData {
    let n = 64usize;
    let mut rgba = vec![0u8; n * n * 4];
    for y in 0..n {
        for x in 0..n {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            // скруглений квадрат
            let r = 14.0;
            let cx = fx.clamp(r, n as f32 - r);
            let cy = fy.clamp(r, n as f32 - r);
            let inside = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt() <= r;
            if !inside {
                continue;
            }
            let d = ((fx - 32.0).powi(2) + (fy - 32.0).powi(2)).sqrt();
            let ring = (d - 17.0).abs() < 3.2;
            let dot = ((fx - 36.0).powi(2) + (fy - 28.0).powi(2)).sqrt() < 7.0;
            let c = if ring || dot { [255, 255, 255] } else { [0x2F, 0x6B, 0xF0] };
            let i = (y * n + x) * 4;
            rgba[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
        }
    }
    egui::IconData { rgba, width: n as u32, height: n as u32 }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.minimize {
            self.minimize = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        let st = self.sh.status.lock().clone();
        let bridges = self.sh.bridges.get().cloned().unwrap_or_default();

        // щойно підключений геймпад — показати, якщо зараз вибрано порожній слот
        for i in 0..SLOTS {
            let c = st.slots[i].connected;
            if c && !self.prev_conn[i] && !st.slots[self.sel].connected {
                self.sel = i;
            }
            self.prev_conn[i] = c;
        }

        self.top_bar(ui, &st);
        self.side_bar(ui, &st, &bridges);
        self.activity(ui);
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(22, 18)))
            .show(ui, |ui| {
                if let Some(f) = &st.fatal {
                    fatal_card(ui, f);
                    return;
                }
                self.page_header(ui, &st);
                ui.add_space(10.0);
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    let b = bridges.get(self.sel).cloned();
                    self.controller_page(ui, &st, b);
                });
            });

        self.pairing_modal(&ctx, &st);
        self.settings_window(&ctx, &st);
        if !self.settings_open && self.chord_rec.take().is_some() {
            // вікно закрили посеред запису комбінації — повертаємо збережене
            let s = self.sh.settings.lock().clone();
            crate::pcmode::configure(s.pc_control, &s.pc_chord, s.pc_speed);
        }
        self.forget_modal(&ctx);

        // живий інпут — 60 к/с, лише коли вікно у фокусі (за грою — 10 к/с, щоб не їсти ресурси)
        let live = st.slots[self.sel].connected || bridges.iter().any(|b| b.test_running());
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        ctx.request_repaint_after(match (live, focused) {
            (true, true) => Duration::from_millis(16),
            (true, false) => Duration::from_millis(100),
            _ => Duration::from_millis(250),
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let _ = self.sh.stop.send(true);
    }
}

impl App {
    fn cmd(&self, c: Cmd) {
        let _ = self.sh.cmd_tx.send(c);
    }

    // ------------------------------------------------------------------ верхня панель
    fn top_bar(&mut self, ui: &mut Ui, st: &Status) {
        egui::Panel::top("top")
            .exact_size(58.0)
            .frame(Frame::new().fill(PANEL).inner_margin(Margin::symmetric(18, 0)).stroke(Stroke::new(1.0, BORDER)))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(r, 7, Color32::from_rgb(0x2F, 0x6B, 0xF0));
                    p.circle_stroke(r.center(), 7.5, Stroke::new(2.2, Color32::WHITE));
                    p.circle_filled(r.center() + vec2(2.0, -2.0), 3.0, Color32::WHITE);
                    ui.add_space(2.0);
                    ui.label(RichText::new(TITLE).font(semibold(17.0)).color(TEXT));
                    ui.add_space(14.0);

                    let (c, t, tip) = match &st.dongle {
                        Dongle::Starting => (WEAK, "Starting dongle…".to_string(), "Opening the Bluetooth dongle"),
                        Dongle::Absent => (WARN, "Dongle not found".into(), "Plug in the Bluetooth dongle"),
                        Dongle::DriverSetup => (WARN, "Setting up driver…".into(), "Confirm the Windows prompt to switch the dongle to WinUSB"),
                        Dongle::Firmware => (WARN, "Loading dongle firmware…".into(), "The dongle lost power; Windows reloads its firmware (~15 s)"),
                        Dongle::Ready(a) => (GOOD, "Dongle ready".into(), a.as_str()),
                        Dongle::Problem(m) => (BAD, "Dongle problem".into(), m.as_str()),
                    };
                    pill(ui, c, &t).on_hover_text(tip);
                    match st.usbip {
                        Some(true) => {
                            pill(ui, GOOD, "Virtual USB ready").on_hover_text("usbip-win2 found");
                        }
                        Some(false) => {
                            pill(ui, BAD, "usbip-win2 missing").on_hover_text("Install usbip-win2 to expose the controller to Windows");
                        }
                        None => {}
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let gear = ui.add(egui::Button::new("").min_size(vec2(34.0, 32.0)).selected(self.settings_open));
                        settings_icon(ui.painter(), gear.rect.center(), TEXT);
                        if gear.on_hover_text("Settings").clicked() {
                            self.settings_open = !self.settings_open;
                        }
                        let ready = matches!(st.dongle, Dongle::Ready(_));
                        let free = st.slots.iter().any(|s| !s.connected);
                        let b = egui::Button::new(RichText::new("+  Pair controller").color(Color32::WHITE).font(semibold(14.0)))
                            .fill(ACCENT)
                            .min_size(vec2(0.0, 32.0));
                        let r = ui.add_enabled(ready && st.pairing.is_none() && free, b);
                        let r = if !ready {
                            r.on_disabled_hover_text("Waiting for the dongle")
                        } else if !free {
                            r.on_disabled_hover_text("All four slots are in use")
                        } else {
                            r.on_hover_text("Pair a new DualSense with the dongle")
                        };
                        if r.clicked() {
                            self.cmd(Cmd::Pair);
                        }
                    });
                });
            });
    }

    // ------------------------------------------------------------------ слоти
    fn side_bar(&mut self, ui: &mut Ui, st: &Status, bridges: &[Arc<Bridge>]) {
        egui::Panel::left("slots")
            .exact_size(250.0)
            .resizable(false)
            .frame(Frame::new().fill(PANEL).inner_margin(Margin::symmetric(14, 16)).stroke(Stroke::new(1.0, BORDER)))
            .show(ui, |ui| {
                ui.label(RichText::new("CONTROLLERS").size(11.5).color(FAINT));
                ui.add_space(2.0);
                for i in 0..SLOTS {
                    let pad = bridges.get(i).and_then(|b| if st.slots[i].connected { b.peek_input() } else { None });
                    let pad = pad.as_deref().and_then(Pad::parse);
                    if slot_card(ui, i, &st.slots[i], pad.as_ref(), self.sel == i).clicked() {
                        self.sel = i;
                    }
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Press the PS button on a paired controller to connect it.")
                        .size(12.0)
                        .color(FAINT),
                );
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.label(RichText::new(format!("v{}", env!("CARGO_PKG_VERSION"))).size(11.5).color(FAINT));
                });
            });
    }

    // ------------------------------------------------------------------ журнал
    fn activity(&mut self, ui: &mut Ui) {
        let panel = egui::Panel::bottom("activity")
            .frame(Frame::new().fill(PANEL).inner_margin(Margin::symmetric(18, 8)).stroke(Stroke::new(1.0, BORDER)));
        let panel = if self.log_open {
            panel.resizable(true).default_size(132.0).min_size(90.0).max_size(400.0)
        } else {
            panel.resizable(false).exact_size(38.0)
        };
        panel.show(ui, |ui| {
            ui.horizontal(|ui| {
                let (cr, _) = ui.allocate_exact_size(vec2(10.0, 18.0), Sense::hover());
                chevron(ui.painter(), cr.center(), self.log_open, WEAK);
                let h = ui.add(
                    egui::Label::new(RichText::new("Activity").font(semibold(13.0)).color(WEAK)).sense(Sense::click()),
                );
                if h.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.log_open = !self.log_open;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(egui::Label::new(RichText::new("Open full log").size(12.0).color(ACCENT)).sense(Sense::click()))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        open_file(crate::base_dir().join("logs").join("bridge_log.txt"));
                    }
                });
            });
            if !self.log_open {
                return;
            }
            let ev = self.sh.events.lock();
            egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                if ev.is_empty() {
                    ui.label(RichText::new("Nothing yet.").size(12.5).color(FAINT));
                }
                for e in ev.iter() {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&e.time).font(FontId::monospace(12.0)).color(FAINT));
                        let c = match e.kind {
                            Kind::Info => WEAK,
                            Kind::Good => GOOD,
                            Kind::Warn => WARN,
                        };
                        let (r, _) = ui.allocate_exact_size(vec2(8.0, 14.0), Sense::hover());
                        ui.painter().circle_filled(r.center(), 3.0, c);
                        ui.label(RichText::new(&e.text).size(13.0).color(if e.kind == Kind::Warn { WARN } else { TEXT }));
                    });
                }
            });
        });
    }

    // ------------------------------------------------------------------ сторінка контролера
    fn page_header(&mut self, ui: &mut Ui, st: &Status) {
        let i = self.sel;
        let sv = &st.slots[i];
        let color = PLAYER_UI[i];
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(6.0, 34.0), Sense::hover());
            ui.painter().rect_filled(r, 3, if sv.connected { color } else { FAINT });
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(RichText::new(format!("Player {}", i + 1)).font(semibold(21.0)).color(TEXT));
                let sub = match (sv.addr, sv.connected) {
                    (Some(a), true) => format!("DualSense  ·  {a}"),
                    (Some(a), false) => format!("DualSense  ·  {a}  ·  offline"),
                    (None, _) => "Empty slot".into(),
                };
                ui.label(RichText::new(sub).size(12.5).color(WEAK));
            });
            if sv.connected {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Disconnect").on_hover_text("Turn the controller's Bluetooth link off").clicked() {
                        self.cmd(Cmd::Disconnect(i));
                    }
                });
            }
        });
    }

    fn controller_page(&mut self, ui: &mut Ui, st: &Status, b: Option<Arc<Bridge>>) {
        let i = self.sel;
        let sv = &st.slots[i];
        let color = PLAYER_UI[i];

        let (Some(b), true) = (b, sv.connected) else {
            empty_state(ui, st, i, sv, |c| self.cmd(c));
            return;
        };
        let pad = b.peek_input().as_deref().and_then(Pad::parse).unwrap_or_default();

        // живий геймпад
        card(ui, "", |ui| {
            ui.horizontal(|ui| {
                chip(ui, battery_text(&pad), battery_color(&pad));
                if pad.headphones {
                    chip(ui, "Headphones".into(), WEAK);
                }
                if b.mic_active() {
                    chip(ui, "Mic in use".into(), GOOD);
                }
                if b.audio_stream_on() {
                    if b.speaker_packets() {
                        chip(ui, "Haptics + speaker".into(), ACCENT);
                    } else {
                        chip(ui, "Haptics".into(), ACCENT);
                    }
                }
                match &sv.usb_port {
                    Some(p) => chip(ui, format!("Windows: USB port {p}"), WEAK),
                    None => chip(ui, "Windows: connecting…".into(), WARN),
                };
            });
            ui.add_space(4.0);
            draw_pad(ui, &pad, color);
        });
        ui.add_space(12.0);

        // тести й зв'язок
        let gap = 12.0;
        let w1 = ((ui.available_width() - gap) * 0.6).max(440.0);
        let w2 = ui.available_width() - gap - w1;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.vertical(|ui| {
                ui.set_width(w1);
                card(ui, "TESTS", |ui| self.tests(ui, i, &b));
            });
            ui.vertical(|ui| {
                ui.set_width(w2);
                card(ui, "LINK", |ui| link(ui, sv, &b));
            });
        });
        ui.add_space(12.0);
        card(ui, "MOTION", |ui| {
            ui.columns(2, |cols| {
                motion_gyro(&mut cols[0], &pad);
                motion_accel(&mut cols[1], &pad);
            });
        });
    }

    fn tests(&mut self, ui: &mut Ui, i: usize, b: &Arc<Bridge>) {
        let speaker = self.sh.settings.lock().speaker;
        egui::Grid::new("tests").num_columns(2).spacing([18.0, 12.0]).show(ui, |ui| {
            ui.label(RichText::new("Haptics").color(WEAK));
            ui.horizontal(|ui| {
                if ui.button("Left").on_hover_text("Three taps on the left side").clicked() {
                    b.play_test(TestSignal::HapticLeft);
                }
                if ui.button("Right").on_hover_text("Three taps on the right side").clicked() {
                    b.play_test(TestSignal::HapticRight);
                }
                if ui.button("Sweep").on_hover_text("40 Hz → 1 kHz on both sides").clicked() {
                    b.play_test(TestSignal::HapticSweep);
                }
            });
            ui.end_row();

            ui.label(RichText::new("Speaker").color(WEAK));
            ui.horizontal(|ui| {
                let r = ui.add_enabled(speaker && b.has_opus(), egui::Button::new("Play chime"));
                let r = if speaker { r.on_hover_text("Short chime on the controller speaker (or headphones)") } else {
                    r.on_disabled_hover_text("Controller audio is off in Settings")
                };
                if r.clicked() {
                    b.play_test(TestSignal::Speaker);
                }
            });
            ui.end_row();

            ui.label(RichText::new("Adaptive triggers").color(WEAK));
            ui.horizontal(|ui| {
                let before = self.trig[i];
                segmented(
                    ui,
                    &mut self.trig[i],
                    &[(TriggerTest::Off, "Off"), (TriggerTest::Resistance, "Resistance"), (TriggerTest::Click, "Click")],
                );
                if self.trig[i] != before {
                    b.set_triggers(self.trig[i]);
                }
            });
            ui.end_row();

            ui.label(RichText::new("Light bar").color(WEAK));
            ui.horizontal(|ui| {
                let player = PLAYER_RGB[i];
                let cur = self.lightbar[i].unwrap_or(player);
                for rgb in std::iter::once(player).chain(SWATCHES) {
                    if swatch(ui, rgb, cur == rgb).clicked() {
                        self.lightbar[i] = Some(rgb);
                        b.send_lightbar(rgb, PLAYER_LEDS[i]);
                    }
                }
                ui.add_space(4.0);
                if ui.small_button("Reset").on_hover_text("Back to the player colour (a game may set its own)").clicked() {
                    self.lightbar[i] = None;
                    b.send_lightbar(player, PLAYER_LEDS[i]);
                }
            });
            ui.end_row();
        });
        ui.add_space(2.0);
        ui.add(
            egui::Label::new(
                RichText::new("Press L2 / R2 to feel the triggers. A running game overrides triggers and light bar.")
                    .size(12.0)
                    .color(FAINT),
            )
            .wrap(),
        );
    }

    // ------------------------------------------------------------------ вікна
    fn pairing_modal(&mut self, ctx: &egui::Context, st: &Status) {
        let Some(p) = &st.pairing else { return };
        egui::Modal::new(Id::unique("ds5.pairing"))
            .frame(Frame::new().fill(CARD).stroke(Stroke::new(1.0, BORDER)).corner_radius(14).inner_margin(Margin::same(24)))
            .show(ctx, |ui| {
                ui.set_width(400.0);
                ui.label(RichText::new("Pair a new controller").font(semibold(19.0)).color(TEXT));
                ui.add_space(6.0);
                ui.label(
                    RichText::new("On the DualSense, hold Create and PS together until the light bar starts blinking rapidly.")
                        .color(WEAK),
                );
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(18.0).color(ACCENT));
                    let left = p.until.saturating_duration_since(Instant::now()).as_secs();
                    match p.found {
                        Some(a) => ui.label(RichText::new(format!("Found {a} — pairing…")).color(TEXT)),
                        None => ui.label(RichText::new(format!("Searching…  {left} s")).color(TEXT)),
                    };
                });
                ui.add_space(16.0);
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if ui.button("Cancel").clicked() {
                        self.cmd(Cmd::CancelPair);
                    }
                });
            });
        ctx.request_repaint_after(Duration::from_millis(200));
    }

    fn forget_modal(&mut self, ctx: &egui::Context) {
        let Some(a) = self.forget else { return };
        let r = egui::Modal::new(Id::unique("ds5.forget"))
            .frame(Frame::new().fill(CARD).stroke(Stroke::new(1.0, BORDER)).corner_radius(14).inner_margin(Margin::same(24)))
            .show(ctx, |ui| {
                ui.set_width(380.0);
                ui.label(RichText::new("Forget this controller?").font(semibold(18.0)).color(TEXT));
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("{a} will be disconnected and will have to be paired again to use it."))
                        .color(WEAK),
                );
                ui.add_space(16.0);
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if ui.add(egui::Button::new(RichText::new("Forget").color(Color32::WHITE)).fill(BAD)).clicked() {
                        self.cmd(Cmd::Forget(a));
                        self.forget = None;
                    }
                    if ui.button("Cancel").clicked() {
                        self.forget = None;
                    }
                });
            });
        if r.should_close() {
            self.forget = None;
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context, st: &Status) {
        if !self.settings_open {
            return;
        }
        let mut open = true;
        egui::Window::new(RichText::new("Settings").font(semibold(16.0)))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::RIGHT_TOP, vec2(-16.0, 66.0))
            .frame(Frame::new().fill(CARD).stroke(Stroke::new(1.0, BORDER)).corner_radius(12).inner_margin(Margin::same(18)))
            .show(ctx, |ui| {
                ui.set_width(340.0);
                let mut s = self.sh.settings.lock().clone();
                let before = s.clone();

                section(ui, "CONTROLLER");
                ui.horizontal(|ui| {
                    ui.label(if s.profiles.is_empty() { "Windows sees" } else { "Default" });
                    let mut m: &str = if s.controller_mode == "xbox360" { "xbox360" } else { "dualsense" };
                    segmented(ui, &mut m, &[("dualsense", "DualSense"), ("xbox360", "Xbox 360")]);
                    s.controller_mode = m.to_string();
                });
                if let (name, Some(exe)) = &st.mode {
                    ui.label(RichText::new(format!("Now: {name} — {exe} is running")).size(12.0).color(ACCENT));
                }
                ui.add(
                    egui::Label::new(
                        RichText::new(if s.controller_mode == "xbox360" {
                            "For games without PlayStation controller support: works everywhere through XInput. Rumble only — no adaptive triggers, HD haptics, speaker or mic."
                        } else {
                            "Full DualSense: adaptive triggers, HD haptics, speaker, headphones and mic. Use it for games that support the DualSense (and for Steam Input)."
                        })
                        .size(12.0)
                        .color(FAINT),
                    )
                    .wrap(),
                );
                ui.add_space(6.0);
                ui.label(RichText::new("Game profiles").strong());
                ui.label(
                    RichText::new("While a listed game is running, controllers switch to its mode, then back when it closes.")
                        .size(12.0)
                        .color(FAINT),
                );
                let mut remove = None;
                for (i, p) in s.profiles.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&p.exe).font(FontId::monospace(13.0)));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("Remove").clicked() {
                                remove = Some(i);
                            }
                            let mut m: &str = if p.mode == "xbox360" { "xbox360" } else { "dualsense" };
                            segmented(ui, &mut m, &[("xbox360", "Xbox 360"), ("dualsense", "DualSense")]);
                            p.mode = m.to_string();
                        });
                    });
                }
                if let Some(i) = remove {
                    s.profiles.remove(i);
                }
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.new_profile).hint_text("game.exe").desired_width(150.0));
                    let pick = egui::ComboBox::from_id_salt("running_apps").selected_text("running…").width(110.0).show_ui(ui, |ui| {
                        if self.running_apps.is_empty() {
                            ui.label(RichText::new("no windows found").color(FAINT));
                        }
                        for a in &self.running_apps {
                            if ui.selectable_label(false, a).clicked() {
                                self.new_profile = a.clone();
                            }
                        }
                    });
                    if pick.response.clicked() {
                        self.running_apps = crate::procs::windowed_apps();
                    }
                    let exe = crate::procs::normalize_exe(&self.new_profile);
                    let dup = s.profiles.iter().any(|p| crate::procs::normalize_exe(&p.exe) == exe);
                    if ui.add_enabled(!exe.is_empty() && !dup, egui::Button::new("Add")).clicked() {
                        s.profiles.push(crate::procs::GameProfile { exe, mode: "xbox360".into() });
                        self.new_profile.clear();
                    }
                });
                ui.add_space(6.0);
                ui.checkbox(&mut s.dsu_server, "Motion server for emulators (DSU)")
                    .on_hover_text("cemuhook protocol on 127.0.0.1:26760 for Cemu, Dolphin, Ryujinx/yuzu forks, Azahar. Only needed if an emulator is set to DSU, or for gyro in Xbox 360 mode. Off — no extra work at all.");
                ui.add_space(6.0);
                ui.checkbox(&mut s.battery_alerts, "Warn when the battery is low")
                    .on_hover_text("At 20% and 10%: a Windows notification and short clicks in the controller.");

                section(ui, "HAPTICS");
                ui.horizontal(|ui| {
                    ui.label("Strength");
                    ui.add(egui::Slider::new(&mut s.haptics_gain, 0.25..=2.0).step_by(0.05).custom_formatter(|v, _| format!("{:.0}%", v * 100.0)));
                });
                ui.label(RichText::new("100% feels the same as with a USB cable.").size(12.0).color(FAINT));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Latency");
                    let mut l: &str = match s.latency.as_str() {
                        "balanced" => "balanced",
                        "low" => "low",
                        _ => "reliable",
                    };
                    segmented(ui, &mut l, &[("low", "Low"), ("balanced", "Balanced"), ("reliable", "Reliable")]);
                    s.latency = l.to_string();
                });
                ui.add(
                    egui::Label::new(
                        RichText::new(match s.latency.as_str() {
                            "balanced" => "Controller buffer 56: about +6 ms, fewer dropped short clicks.",
                            "low" => "Controller buffer 48: fastest; a few short clicks may drop when the radio is busy.",
                            _ => "Controller buffer 64: about +15 ms, short clicks almost never drop.",
                        })
                        .size(12.0)
                        .color(FAINT),
                    )
                    .wrap(),
                );
                ui.add_space(6.0);
                ui.checkbox(&mut s.quiet_haptics, "Quiet haptics");
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "Very faint effects that Bluetooth's 8-bit format would round to silence are sent at the weakest possible strength instead of being dropped.",
                        )
                        .size(12.0)
                        .color(FAINT),
                    )
                    .wrap(),
                );

                section(ui, "AUDIO");
                ui.horizontal(|ui| {
                    ui.label("Controller audio");
                    let mut m: &str = match (s.speaker, s.speaker_auto) {
                        (false, _) => "off",
                        (true, true) => "auto",
                        (true, false) => "always",
                    };
                    segmented(ui, &mut m, &[("auto", "Auto"), ("always", "Always on"), ("off", "Off")]);
                    s.speaker = m != "off";
                    s.speaker_auto = m == "auto";
                });
                ui.add(
                    egui::Label::new(
                        RichText::new(match (s.speaker, s.speaker_auto) {
                            (false, _) => "Only haptics are sent; the controller speaker and headphone jack stay silent.",
                            (true, true) => "Game audio goes to the controller speaker / headphones only while there is some. During silence only haptics are sent: less radio traffic, faster buttons, no mic dropouts.",
                            (true, false) => "Speaker audio is always sent, even silence. Uses the most radio time.",
                        })
                        .size(12.0)
                        .color(FAINT),
                    )
                    .wrap(),
                );

                section(ui, "PC CONTROL");
                ui.checkbox(&mut s.pc_control, "Control the PC with the controller");
                ui.add_enabled_ui(s.pc_control, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Toggle with");
                        if let Some(rec) = self.chord_rec {
                            // що зараз натиснуто на будь-якому підключеному геймпаді
                            let mut now = 0u32;
                            if let Some(bs) = self.sh.bridges.get() {
                                for b in bs {
                                    if b.input_age() < Duration::from_millis(500) {
                                        if let Some(d) = b.peek_input() {
                                            now |= crate::pcmode::pressed(&d);
                                        }
                                    }
                                }
                            }
                            let max = if now.count_ones() > rec.count_ones() { now } else { rec };
                            if now == 0 && max.count_ones() >= 2 {
                                s.pc_chord = crate::pcmode::chord_name(max);
                                self.chord_rec = None;
                            } else {
                                self.chord_rec = Some(max);
                                let txt = if max == 0 {
                                    "hold 2–4 buttons on the controller, then release…".to_string()
                                } else {
                                    format!("{} …", crate::pcmode::chord_name(max))
                                };
                                ui.label(RichText::new(txt).color(ACCENT));
                                if ui.small_button("Cancel").clicked() {
                                    self.chord_rec = None;
                                }
                                ctx.request_repaint_after(Duration::from_millis(30));
                            }
                        } else {
                            ui.label(RichText::new(&s.pc_chord).strong());
                            if ui.small_button("Change…").clicked() {
                                self.chord_rec = Some(0);
                            }
                            if s.pc_chord != crate::pcmode::DEFAULT_CHORD && ui.small_button("Default").clicked() {
                                s.pc_chord = crate::pcmode::DEFAULT_CHORD.into();
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Pointer speed");
                        ui.add(egui::Slider::new(&mut s.pc_speed, 0.3..=3.0).fixed_decimals(1).suffix("×"));
                    });
                });
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "Left stick or touchpad — cursor · right stick or two fingers — scroll · R2 or touchpad click — left click · L2 — right click · ✕ Enter · ○ Esc · D-pad — arrows. While it is on, the game sees an idle controller. Two short taps = on, one = off.",
                        )
                        .size(12.0)
                        .color(FAINT),
                    )
                    .wrap(),
                );
                // поки записуємо нову комбінацію, стара не має перемикати режим
                crate::pcmode::configure(s.pc_control && self.chord_rec.is_none(), &s.pc_chord, s.pc_speed);

                section(ui, "SYSTEM");
                ui.label(
                    RichText::new(if crate::elevate::is_elevated() {
                        "✔ Running as administrator — PC control works in every window."
                    } else {
                        "Not running as administrator — PC control can't click in admin windows."
                    })
                    .size(12.0)
                    .color(if crate::elevate::is_elevated() { GOOD } else { WARN }),
                );
                ui.checkbox(&mut s.minimize_to_tray, "Minimize to tray")
                    .on_hover_text("The minimize button hides the window to the notification area. Closing the window still quits.");
                if ui.checkbox(&mut self.autostart, "Start with Windows (minimized)").changed() && !autostart_set(self.autostart) {
                    self.autostart = autostart_get();
                }
                ui.horizontal(|ui| {
                    if ui.button("Open logs folder").clicked() {
                        open_folder(crate::base_dir().join("logs"));
                    }
                    if ui.button("Open data folder").clicked() {
                        open_folder(crate::base_dir().join("data"));
                    }
                });

                section(ui, "PAIRED CONTROLLERS");
                if st.paired.is_empty() {
                    ui.label(RichText::new("None yet — use “Pair controller”.").color(FAINT));
                }
                for a in &st.paired {
                    ui.horizontal(|ui| {
                        let slot = st.slots.iter().position(|v| v.addr == Some(*a));
                        ui.label(RichText::new(a.to_string()).font(FontId::monospace(13.0)));
                        if let Some(n) = slot {
                            let on = st.slots[n].connected;
                            ui.label(RichText::new(format!("P{}{}", n + 1, if on { " · connected" } else { "" })).size(12.0).color(WEAK));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("Forget").clicked() {
                                self.forget = Some(*a);
                            }
                        });
                    });
                }

                let mode_changed = s.controller_mode != before.controller_mode || s.profiles != before.profiles;
                if s != before {
                    if let Some(bs) = self.sh.bridges.get() {
                        for b in bs {
                            b.set_gain(s.haptics_gain);
                            b.no_speaker.store(!s.speaker, std::sync::atomic::Ordering::Relaxed);
                            b.spk_auto.store(s.speaker_auto, std::sync::atomic::Ordering::Relaxed);
                            b.quiet_floor.store(s.quiet_haptics, std::sync::atomic::Ordering::Relaxed);
                            if s.latency != before.latency {
                                b.set_profile(s.controller_buffer(), 2);
                            }
                        }
                    }
                    if s.latency != before.latency {
                        // налаштування у вікні головніші за тестовий профіль із bat-файлів
                        let _ = std::fs::remove_file(crate::base_dir().join("data").join("live_profile.txt"));
                    }
                    s.save();
                    *self.sh.settings.lock() = s;
                    if mode_changed {
                        self.cmd(Cmd::ModeSettings);
                    }
                }
            });
        if !open {
            self.settings_open = false;
        }
    }
}

// ---------------------------------------------------------------------------- демо
/// `--ui-demo`: вікно з вигаданими даними (перевірка вигляду, скріншоти для README).
pub fn demo(view: &str) {
    let _ = DEMO_VIEW.set(view.to_string());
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

// ---------------------------------------------------------------------------- віджети
fn card<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(12)
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !title.is_empty() {
                ui.label(RichText::new(title).size(11.5).color(FAINT));
                ui.add_space(2.0);
            }
            add(ui)
        })
        .inner
}

fn section(ui: &mut Ui, t: &str) {
    ui.add_space(10.0);
    ui.label(RichText::new(t).size(11.5).color(FAINT));
}

fn pill(ui: &mut Ui, c: Color32, text: &str) -> egui::Response {
    let font = FontId::proportional(12.5);
    let g = ui.painter().layout_no_wrap(text.to_string(), font, TEXT);
    let size = vec2(g.size().x + 32.0, 26.0);
    let (r, resp) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 13, c.gamma_multiply(0.13));
    p.circle_filled(pos2(r.min.x + 14.0, r.center().y), 3.5, c);
    p.galley(pos2(r.min.x + 24.0, r.center().y - g.size().y / 2.0), g, TEXT);
    resp
}

/// Іконка «повзунки» (налаштування).
fn settings_icon(p: &egui::Painter, c: Pos2, col: Color32) {
    let st = Stroke::new(1.6, col);
    for (dy, kx) in [(-5.0, 3.0), (0.0, -3.5), (5.0, 1.5)] {
        p.line_segment([c + vec2(-8.0, dy), c + vec2(8.0, dy)], st);
        p.circle_filled(c + vec2(kx, dy), 2.6, col);
    }
}

/// Трикутник-стрілка: вправо (згорнуто) або вниз (розгорнуто).
fn chevron(p: &egui::Painter, c: Pos2, open: bool, col: Color32) {
    let pts = if open {
        vec![c + vec2(-4.0, -2.0), c + vec2(4.0, -2.0), c + vec2(0.0, 3.0)]
    } else {
        vec![c + vec2(-2.0, -4.0), c + vec2(3.0, 0.0), c + vec2(-2.0, 4.0)]
    };
    p.add(Shape::convex_polygon(pts, col, Stroke::NONE));
}

fn chip(ui: &mut Ui, text: String, c: Color32) {
    Frame::new()
        .fill(c.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0, c.gamma_multiply(0.35)))
        .corner_radius(10)
        .inner_margin(Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(12.0).color(if c == WEAK { TEXT } else { c }));
        });
}

fn segmented<T: PartialEq + Copy>(ui: &mut Ui, v: &mut T, opts: &[(T, &str)]) {
    Frame::new().fill(Color32::from_rgb(0x12, 0x15, 0x1B)).corner_radius(9).inner_margin(Margin::same(3)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for (val, label) in opts {
            let on = *v == *val;
            let b = egui::Button::new(RichText::new(*label).size(13.0).color(if on { Color32::WHITE } else { WEAK }))
                .fill(if on { ACCENT } else { Color32::TRANSPARENT })
                .corner_radius(7)
                .min_size(vec2(0.0, 24.0));
            if ui.add(b).clicked() {
                *v = *val;
            }
        }
    });
}

fn swatch(ui: &mut Ui, rgb: (u8, u8, u8), selected: bool) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
    let c = Color32::from_rgb(rgb.0, rgb.1, rgb.2);
    let p = ui.painter();
    p.circle_filled(r.center(), 9.0, c);
    if selected {
        p.circle_stroke(r.center(), 11.5, Stroke::new(2.0, TEXT));
    } else if resp.hovered() {
        p.circle_stroke(r.center(), 11.5, Stroke::new(1.5, LINE));
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn battery_text(p: &Pad) -> String {
    if p.full {
        "Battery full".into()
    } else if p.charging {
        format!("Battery {}% · charging", p.battery)
    } else {
        format!("Battery {}%", p.battery)
    }
}

fn battery_color(p: &Pad) -> Color32 {
    if p.charging || p.full {
        GOOD
    } else if p.battery <= 15 {
        BAD
    } else if p.battery <= 35 {
        WARN
    } else {
        WEAK
    }
}

fn slot_card(ui: &mut Ui, i: usize, sv: &SlotView, pad: Option<&Pad>, selected: bool) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 62.0), Sense::click());
    let p = ui.painter();
    let fill = if selected {
        CARD_HI
    } else if resp.hovered() {
        Color32::from_rgb(0x1C, 0x20, 0x2A)
    } else {
        CARD
    };
    p.rect(rect, 10, fill, Stroke::new(1.0, if selected { LINE } else { BORDER }), StrokeKind::Inside);
    let col = PLAYER_UI[i];
    let bar = Rect::from_min_size(rect.min + vec2(10.0, 14.0), vec2(4.0, rect.height() - 28.0));
    p.rect_filled(bar, 2, if sv.connected { col } else { col.gamma_multiply(0.25) });

    let x = rect.min.x + 26.0;
    p.text(pos2(x, rect.min.y + 20.0), Align2::LEFT_CENTER, format!("Player {}", i + 1), semibold(14.5), TEXT);
    let (status, sc) = match (sv.addr, sv.connected) {
        (_, true) => ("Connected".to_string(), GOOD),
        (Some(_), false) => match sv.detach_at {
            Some(_) => ("Offline · reconnecting".to_string(), WARN),
            None => ("Offline".to_string(), WEAK),
        },
        (None, _) => ("Empty".to_string(), FAINT),
    };
    p.text(pos2(x, rect.min.y + 41.0), Align2::LEFT_CENTER, status, FontId::proportional(12.5), sc);

    // батарея праворуч
    if let (true, Some(pad)) = (sv.connected, pad) {
        let r = Rect::from_min_size(pos2(rect.max.x - 44.0, rect.center().y - 6.0), vec2(24.0, 12.0));
        p.rect_stroke(r, 3, Stroke::new(1.2, WEAK), StrokeKind::Inside);
        p.rect_filled(Rect::from_min_size(pos2(r.max.x + 1.0, r.center().y - 3.0), vec2(2.5, 6.0)), 1, WEAK);
        let frac = pad.battery as f32 / 100.0;
        let inner = Rect::from_min_size(r.min + vec2(2.5, 2.5), vec2((r.width() - 5.0) * frac, r.height() - 5.0));
        p.rect_filled(inner, 1, battery_color(pad).gamma_multiply(if battery_color(pad) == WEAK { 1.4 } else { 1.0 }));
        p.text(
            pos2(r.center().x, r.max.y + 9.0),
            Align2::CENTER_CENTER,
            if pad.charging { format!("⚡{}%", pad.battery) } else { format!("{}%", pad.battery) },
            FontId::proportional(10.5),
            WEAK,
        );
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn empty_state(ui: &mut Ui, st: &Status, i: usize, sv: &SlotView, cmd: impl Fn(Cmd)) {
    card(ui, "", |ui| {
        ui.add_space(30.0);
        ui.vertical_centered(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
            let p = ui.painter();
            p.circle_stroke(r.center(), 28.0, Stroke::new(2.0, LINE));
            p.circle_stroke(r.center(), 12.0, Stroke::new(2.0, PLAYER_UI[i].gamma_multiply(0.7)));
            ui.add_space(8.0);
            let ready = matches!(st.dongle, Dongle::Ready(_));
            let (title, text) = match (sv.addr, ready) {
                (_, false) => (
                    "Waiting for the dongle",
                    match &st.dongle {
                        Dongle::Absent => "Plug in the Bluetooth dongle — the bridge picks it up automatically.".to_string(),
                        Dongle::DriverSetup => "Confirm the Windows prompt so the bridge can use the dongle.".into(),
                        Dongle::Firmware => "The dongle is reloading its firmware. This takes about 15 seconds.".into(),
                        Dongle::Problem(m) => m.clone(),
                        _ => "Starting…".into(),
                    },
                ),
                (Some(a), true) => (
                    "Controller offline",
                    match sv.detach_at {
                        Some(t) => format!(
                            "Press the PS button on {a} to reconnect. The virtual controller stays in Windows for {} s more.",
                            t.saturating_duration_since(Instant::now()).as_secs()
                        ),
                        None => format!("Press the PS button on {a} to reconnect."),
                    },
                ),
                (None, true) => (
                    "No controller in this slot",
                    "Press the PS button on a paired controller, or pair a new one.".into(),
                ),
            };
            ui.label(RichText::new(title).font(semibold(17.0)).color(TEXT));
            ui.add(egui::Label::new(RichText::new(text).color(WEAK)).wrap());
            if ready && sv.addr.is_none() && st.pairing.is_none() {
                ui.add_space(8.0);
                if ui
                    .add(egui::Button::new(RichText::new("+  Pair controller").color(Color32::WHITE).font(semibold(14.0))).fill(ACCENT))
                    .clicked()
                {
                    cmd(Cmd::Pair);
                }
            }
        });
        ui.add_space(30.0);
    });
}

fn fatal_card(ui: &mut Ui, msg: &str) {
    card(ui, "", |ui| {
        ui.label(RichText::new("The bridge stopped").font(semibold(18.0)).color(BAD));
        ui.add_space(4.0);
        ui.add(egui::Label::new(RichText::new(msg).color(TEXT)).wrap());
        ui.add_space(6.0);
        if ui.button("Open log").clicked() {
            open_file(crate::base_dir().join("logs").join("bridge_log.txt"));
        }
    });
}

/// Гіро/акселерометр: шкали від центру.
fn motion_gyro(ui: &mut Ui, p: &Pad) {
    const GYRO_PER_DPS: f32 = 1024.0 / 64.0; // ~16 одиниць на °/с (див. hid-playstation)
    ui.label(RichText::new("Gyroscope, °/s").size(12.0).color(WEAK));
    for (n, v) in ["Pitch", "Yaw", "Roll"].iter().zip(p.gyro) {
        centered_bar(ui, n, v as f32 / GYRO_PER_DPS, 500.0, "", 0);
    }
}

fn motion_accel(ui: &mut Ui, p: &Pad) {
    const ACC_PER_G: f32 = 8192.0;
    ui.label(RichText::new("Accelerometer, g").size(12.0).color(WEAK));
    for (n, v) in ["X", "Y", "Z"].iter().zip(p.accel) {
        centered_bar(ui, n, v as f32 / ACC_PER_G, 2.0, "", 2);
    }
}

fn centered_bar(ui: &mut Ui, label: &str, v: f32, range: f32, unit: &str, dec: usize) {
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(vec2(w, 18.0), Sense::hover());
    let p = ui.painter();
    p.text(pos2(r.min.x, r.center().y), Align2::LEFT_CENTER, label, FontId::proportional(12.5), WEAK);
    let bar = Rect::from_min_max(pos2(r.min.x + 48.0, r.center().y - 4.0), pos2(r.max.x - 58.0, r.center().y + 4.0));
    p.rect_filled(bar, 4, OFF);
    let cx = bar.center().x;
    let f = (v / range).clamp(-1.0, 1.0);
    let x = cx + f * bar.width() / 2.0;
    p.rect_filled(Rect::from_min_max(pos2(cx.min(x), bar.min.y), pos2(cx.max(x), bar.max.y)), 4, ACCENT);
    p.line_segment([pos2(cx, bar.min.y - 3.0), pos2(cx, bar.max.y + 3.0)], Stroke::new(1.0, LINE));
    p.text(
        pos2(r.max.x, r.center().y),
        Align2::RIGHT_CENTER,
        format!("{v:+.dec$}{unit}"),
        FontId::monospace(12.0),
        TEXT,
    );
}

fn link(ui: &mut Ui, sv: &SlotView, b: &Bridge) {
    let ms = |v: Option<f32>| v.map(|x| format!("{x:.1} ms")).unwrap_or_else(|| "—".into());
    egui::Grid::new("link").num_columns(2).spacing([20.0, 7.0]).show(ui, |ui| {
        let row = |ui: &mut Ui, k: &str, v: String, tip: &str| {
            ui.label(RichText::new(k).color(WEAK)).on_hover_text(tip);
            ui.label(RichText::new(v).color(TEXT));
            ui.end_row();
        };
        row(ui, "Input rate", format!("{} Hz", sv.rate_in), "Reports per second from the controller over Bluetooth");
        row(ui, "Input delay in bridge", ms(sv.lat_in), "From Bluetooth report to Windows (average over the last second)");
        row(
            ui,
            "Haptics / audio delay",
            if b.audio_stream_on() { ms(sv.lat_audio) } else { "idle".into() },
            "From the game's USB audio to the controller (bridge part only)",
        );
        row(
            ui,
            "Connected for",
            sv.since.map(|t| fmt_dur(t.elapsed())).unwrap_or_else(|| "—".into()),
            "Time since this Bluetooth connection was made",
        );
        row(
            ui,
            "Link hiccups",
            sv.stalls.to_string(),
            "Times the dongle stopped acknowledging packets for over 0.5 s",
        );
    });
}

fn fmt_dur(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}h {:02}m", s / 3600, s / 60 % 60)
    } else {
        format!("{}m {:02}s", s / 60, s % 60)
    }
}

// ---------------------------------------------------------------------------- схема геймпада
fn draw_pad(ui: &mut Ui, pad: &Pad, color: Color32) {
    const W: f32 = 560.0;
    const H: f32 = 250.0;
    let avail = ui.available_width();
    let s = (avail / W).min(0.95);
    let (rect, _) = ui.allocate_exact_size(vec2(avail, H * s + 8.0), Sense::hover());
    let o = pos2(rect.center().x - W * s / 2.0, rect.min.y + 4.0);
    let at = |x: f32, y: f32| o + vec2(x * s, y * s);
    let box_ = |x0: f32, y0: f32, x1: f32, y1: f32| Rect::from_min_max(at(x0, y0), at(x1, y1));
    let p = ui.painter();
    let on_fill = color;
    let txt = |pos: Pos2, t: &str, size: f32, c: Color32| {
        p.text(pos, Align2::CENTER_CENTER, t, FontId::proportional(size * s.max(0.8)), c);
    };

    // тригери й бампери
    for (x0, val, l1, name1, name2) in [(20.0, pad.l2, pad.bit(1, 0), "L1", "L2"), (440.0, pad.r2, pad.bit(1, 1), "R1", "R2")] {
        let r2 = box_(x0, 8.0, x0 + 100.0, 24.0);
        p.rect_filled(r2, 6.0 * s, OFF);
        let f = val as f32 / 255.0;
        if f > 0.0 {
            p.rect_filled(Rect::from_min_size(r2.min, vec2(r2.width() * f, r2.height())), 6.0 * s, on_fill);
        }
        txt(at(x0 + 14.0, 16.0), name2, 10.5, if f > 0.12 { Color32::WHITE } else { WEAK });
        p.text(
            at(x0 + 94.0, 16.0),
            Align2::RIGHT_CENTER,
            format!("{}", val),
            FontId::monospace(10.5 * s.max(0.8)),
            if f > 0.85 { Color32::WHITE } else { WEAK },
        );
        let r1 = box_(x0, 31.0, x0 + 100.0, 45.0);
        p.rect_filled(r1, 7.0 * s, if l1 { on_fill } else { OFF });
        txt(r1.center(), name1, 10.5, if l1 { Color32::WHITE } else { WEAK });
    }

    // тачпад
    let tp = box_(180.0, 6.0, 380.0, 96.0);
    let tp_click = pad.bit(2, 1);
    p.rect(tp, 12.0 * s, if tp_click { color.gamma_multiply(0.30) } else { OFF }, Stroke::new(1.0, LINE), StrokeKind::Inside);
    for (k, t) in pad.touch.iter().enumerate() {
        if let Some((x, y)) = t {
            let c = pos2(
                tp.min.x + (*x as f32 / 1920.0).clamp(0.0, 1.0) * tp.width(),
                tp.min.y + (*y as f32 / 1080.0).clamp(0.0, 1.0) * tp.height(),
            );
            p.circle_filled(c, 8.0 * s, color.gamma_multiply(0.85));
            p.circle_stroke(c, 8.0 * s, Stroke::new(1.5, Color32::WHITE));
            txt(c, if k == 0 { "1" } else { "2" }, 9.0, Color32::WHITE);
        }
    }
    if pad.touch.iter().all(|t| t.is_none()) {
        txt(tp.center(), "touchpad", 11.0, FAINT);
    }

    // Create / Options
    for (x, on, name) in [(150.0, pad.bit(1, 4), "Create"), (410.0, pad.bit(1, 5), "Options")] {
        let r = Rect::from_center_size(at(x, 36.0), vec2(14.0 * s, 24.0 * s));
        p.rect_filled(r, 5.0 * s, if on { on_fill } else { OFF });
        txt(at(x, 58.0), name, 9.5, if on { TEXT } else { FAINT });
    }

    // хрестовина
    let dc = (70.0, 128.0);
    for (dx, dy, on) in [(0.0, -25.0, pad.up()), (25.0, 0.0, pad.right()), (0.0, 25.0, pad.down()), (-25.0, 0.0, pad.left())] {
        let r = Rect::from_center_size(at(dc.0 + dx, dc.1 + dy), vec2(22.0 * s, 22.0 * s));
        p.rect_filled(r, 5.0 * s, if on { on_fill } else { OFF });
        // стрілка
        let c = r.center();
        let d = vec2(dx, dy).normalized();
        let (ux, uy) = (d.x, d.y);
        let tip = c + vec2(ux, uy) * 5.0 * s;
        let base = c - vec2(ux, uy) * 2.0 * s;
        let side = vec2(-uy, ux) * 4.0 * s;
        p.add(Shape::convex_polygon(vec![tip, base + side, base - side], if on { Color32::WHITE } else { LINE }, Stroke::NONE));
    }

    // кнопки △ ○ ✕ □
    let fc = (490.0, 128.0);
    let face = [
        (0.0, -27.0, pad.bit(0, 7), Color32::from_rgb(0x3D, 0xD6, 0xB0), 0),
        (27.0, 0.0, pad.bit(0, 6), Color32::from_rgb(0xFF, 0x6B, 0x7A), 1),
        (0.0, 27.0, pad.bit(0, 5), Color32::from_rgb(0x7C, 0xA8, 0xFF), 2),
        (-27.0, 0.0, pad.bit(0, 4), Color32::from_rgb(0xF2, 0x8B, 0xE0), 3),
    ];
    for (dx, dy, on, gc, kind) in face {
        let c = at(fc.0 + dx, fc.1 + dy);
        let r = 13.0 * s;
        p.circle_filled(c, r, if on { gc } else { OFF });
        let g = 5.5 * s;
        let st = Stroke::new(1.8 * s.max(0.8), if on { Color32::from_rgb(0x10, 0x13, 0x19) } else { gc });
        match kind {
            0 => {
                p.add(Shape::closed_line(vec![c + vec2(0.0, -g), c + vec2(g * 0.95, g * 0.65), c + vec2(-g * 0.95, g * 0.65)], st));
            }
            1 => {
                p.circle_stroke(c, g * 0.95, st);
            }
            2 => {
                p.line_segment([c + vec2(-g * 0.8, -g * 0.8), c + vec2(g * 0.8, g * 0.8)], st);
                p.line_segment([c + vec2(g * 0.8, -g * 0.8), c + vec2(-g * 0.8, g * 0.8)], st);
            }
            _ => {
                p.rect_stroke(Rect::from_center_size(c, vec2(g * 1.6, g * 1.6)), 1, st, StrokeKind::Middle);
            }
        }
    }

    // PS і Mute
    let ps = pad.bit(2, 0);
    p.circle_filled(at(280.0, 122.0), 12.0 * s, if ps { on_fill } else { OFF });
    txt(at(280.0, 122.0), "PS", 9.5, if ps { Color32::WHITE } else { WEAK });
    let mute = pad.bit(2, 2);
    let mr = Rect::from_center_size(at(280.0, 148.0), vec2(24.0 * s, 9.0 * s));
    p.rect_filled(mr, 4.5 * s, if mute { WARN } else { OFF });

    // стіки
    for (cx, x, y, pressed, name) in [(195.0, pad.lx, pad.ly, pad.bit(1, 6), "L3"), (365.0, pad.rx, pad.ry, pad.bit(1, 7), "R3")] {
        let c = at(cx, 196.0);
        let r = 38.0 * s;
        p.circle(c, r, if pressed { color.gamma_multiply(0.30) } else { OFF }, Stroke::new(1.0, LINE));
        p.line_segment([c - vec2(r * 0.7, 0.0), c + vec2(r * 0.7, 0.0)], Stroke::new(1.0, LINE.gamma_multiply(0.6)));
        p.line_segment([c - vec2(0.0, r * 0.7), c + vec2(0.0, r * 0.7)], Stroke::new(1.0, LINE.gamma_multiply(0.6)));
        let v = vec2((x as f32 - 128.0) / 127.0, (y as f32 - 128.0) / 127.0);
        let v = if v.length() > 1.0 { v.normalized() } else { v };
        let dot = c + v * (r - 10.0 * s);
        p.circle_filled(dot, 9.0 * s, if pressed { Color32::WHITE } else { color });
        p.text(
            c + vec2(r + 6.0 * s, r * 0.75),
            Align2::LEFT_CENTER,
            name,
            FontId::proportional(10.0 * s.max(0.8)),
            if pressed { TEXT } else { FAINT },
        );
        let _: Vec2 = v;
    }
}

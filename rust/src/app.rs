//! Вікно моста на Tauri 2: WebView2 + інтерфейс з ui/app (HTML/CSS/JS, вшитий у exe).
//!
//! Міст працює у фонових потоках, вікно лише показує стан і шле команди:
//!   • подія `state` — знімок стану (донгл, слоти, налаштування, журнал), коли він змінився;
//!   • подія `input` — живий інпут геймпадів ~60 разів на секунду, лише поки вікно видно;
//!   • команди (`invoke`) — сполучення, тести, налаштування тощо.
//! Іконка в треї — теж тут; сповіщення Windows — tray.rs.

use crate::bridge::{Bridge, TestSignal, TriggerTest};
use crate::dsu::Calib;
use crate::hci::Addr;
use crate::ui::{self, Cmd, Dongle, Kind, Settings, PLAYER_LEDS, PLAYER_RGB, SLOTS, TITLE};
use parking_lot::Mutex;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, RunEvent, WindowEvent};

/// Автозапуск питаємо в Планувальника (окремий процес) — тому лише при старті й після зміни.
static AUTOSTART: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------------------- знімок стану
#[derive(Serialize, Clone)]
struct DongleDto {
    /// starting | absent | driver | firmware | ready | problem
    state: &'static str,
    detail: String,
}

#[derive(Serialize, Clone)]
struct PairingDto {
    secs_left: u64,
    found: Option<String>,
}

#[derive(Serialize, Clone)]
struct SlotDto {
    addr: Option<String>,
    connected: bool,
    since_secs: Option<u64>,
    usb_port: Option<String>,
    /// через скільки секунд віртуальний пристрій приберуть з Windows (геймпад не повернувся)
    detach_secs: Option<u64>,
    rate_in: u32,
    lat_in: Option<f32>,
    lat_audio: Option<f32>,
    stalls: u64,
    mic: bool,
    audio: bool,
    speaker: bool,
    has_opus: bool,
}

#[derive(Serialize, Clone)]
struct EventDto {
    time: String,
    kind: &'static str,
    text: String,
}

#[derive(Serialize, Clone)]
struct ModeDto {
    name: String,
    by: Option<String>,
}

#[derive(Serialize, Clone)]
struct Snapshot {
    version: &'static str,
    elevated: bool,
    autostart: bool,
    dongle: DongleDto,
    usbip: Option<bool>,
    fatal: Option<String>,
    pairing: Option<PairingDto>,
    slots: Vec<SlotDto>,
    paired: Vec<String>,
    mode: ModeDto,
    settings: Settings,
    events: Vec<EventDto>,
    player_rgb: [[u8; 3]; SLOTS],
}

fn bridges() -> Vec<Arc<Bridge>> {
    ui::shared().and_then(|s| s.bridges.get().cloned()).unwrap_or_default()
}

fn snapshot() -> Snapshot {
    let sh = ui::shared().expect("ui::init");
    let st = sh.status.lock().clone();
    let bs = bridges();
    let now = Instant::now();
    let (state, detail) = match &st.dongle {
        Dongle::Starting => ("starting", String::new()),
        Dongle::Absent => ("absent", String::new()),
        Dongle::DriverSetup => ("driver", String::new()),
        Dongle::Firmware => ("firmware", String::new()),
        Dongle::Ready(a) => ("ready", a.clone()),
        Dongle::Problem(m) => ("problem", m.clone()),
    };
    let slots = st
        .slots
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let b = bs.get(i);
            SlotDto {
                addr: v.addr.map(|a| a.to_string()),
                connected: v.connected,
                since_secs: v.since.map(|t| t.elapsed().as_secs()),
                usb_port: v.usb_port.clone(),
                detach_secs: v.detach_at.map(|t| t.saturating_duration_since(now).as_secs()),
                rate_in: v.rate_in,
                lat_in: v.lat_in,
                lat_audio: v.lat_audio,
                stalls: v.stalls,
                mic: b.is_some_and(|b| b.mic_active()),
                audio: b.is_some_and(|b| b.audio_stream_on()),
                speaker: b.is_some_and(|b| b.speaker_packets()),
                has_opus: b.is_some_and(|b| b.has_opus()),
            }
        })
        .collect();
    Snapshot {
        version: env!("CARGO_PKG_VERSION"),
        elevated: crate::elevate::is_elevated(),
        autostart: AUTOSTART.load(Ordering::Relaxed),
        dongle: DongleDto { state, detail },
        usbip: st.usbip,
        fatal: st.fatal.clone(),
        pairing: st.pairing.as_ref().map(|p| PairingDto {
            secs_left: p.until.saturating_duration_since(now).as_secs(),
            found: p.found.map(|a| a.to_string()),
        }),
        slots,
        paired: st.paired.iter().map(|a| a.to_string()).collect(),
        mode: ModeDto { name: st.mode.0.clone(), by: st.mode.1.clone() },
        settings: sh.settings.lock().clone(),
        events: ui::events()
            .into_iter()
            .map(|(time, k, text)| EventDto {
                time,
                kind: match k {
                    Kind::Info => "info",
                    Kind::Good => "good",
                    Kind::Warn => "warn",
                },
                text,
            })
            .collect(),
        player_rgb: PLAYER_RGB.map(|(r, g, b)| [r, g, b]),
    }
}

// ---------------------------------------------------------------------------- живий інпут
#[derive(Serialize, Clone)]
struct PadDto {
    slot: usize,
    lx: u8,
    ly: u8,
    rx: u8,
    ry: u8,
    l2: u8,
    r2: u8,
    /// натиснуті кнопки, бітова маска pcmode::pressed (та сама, що для комбінацій)
    buttons: u32,
    battery: u8,
    charging: bool,
    full: bool,
    headphones: bool,
    touch: [Option<[u16; 2]>; 2],
    /// °/с і g в осях DualSense, з калібруванням геймпада
    gyro: [f32; 3],
    accel: [f32; 3],
}

fn pad(slot: usize, d: &[u8], cal: &Calib) -> Option<PadDto> {
    if d.len() < 64 || d[0] != 0x01 {
        return None;
    }
    let touch = |i: usize| {
        (d[i] & 0x80 == 0).then(|| {
            let x = d[i + 1] as u16 | ((d[i + 2] as u16 & 0x0F) << 8);
            let y = (d[i + 2] as u16 >> 4) | ((d[i + 3] as u16) << 4);
            [x, y]
        })
    };
    let bat = d[53];
    let (gyro, accel) = cal.calibrated(d);
    Some(PadDto {
        slot,
        lx: d[1],
        ly: d[2],
        rx: d[3],
        ry: d[4],
        l2: d[5],
        r2: d[6],
        buttons: crate::pcmode::pressed(d),
        battery: ((bat & 0x0F) * 10 + 5).min(100),
        charging: bat >> 4 == 1,
        full: bat >> 4 == 2,
        headphones: d[54] & 0x01 != 0,
        touch: [touch(33), touch(37)],
        gyro,
        accel,
    })
}

// ---------------------------------------------------------------------------- команди
fn bridge(slot: usize) -> Result<Arc<Bridge>, String> {
    bridges().get(slot).cloned().ok_or_else(|| format!("no slot {slot}"))
}

#[tauri::command]
fn get_snapshot() -> Snapshot {
    snapshot()
}

#[tauri::command]
fn pair() {
    ui::send_cmd(Cmd::Pair);
}

#[tauri::command]
fn cancel_pair() {
    ui::send_cmd(Cmd::CancelPair);
}

#[tauri::command]
fn forget(addr: String) -> Result<(), String> {
    let a = Addr::parse(&addr).ok_or("bad address")?;
    ui::send_cmd(Cmd::Forget(a));
    Ok(())
}

#[tauri::command]
fn disconnect(slot: usize) {
    ui::send_cmd(Cmd::Disconnect(slot));
}

#[tauri::command]
fn save_settings(settings: Settings) {
    ui::apply_settings(settings);
}

/// left | right | sweep | speaker
#[tauri::command]
fn test_signal(slot: usize, kind: String) -> Result<(), String> {
    let t = match kind.as_str() {
        "left" => TestSignal::HapticLeft,
        "right" => TestSignal::HapticRight,
        "sweep" => TestSignal::HapticSweep,
        "speaker" => TestSignal::Speaker,
        _ => return Err(format!("unknown test {kind}")),
    };
    bridge(slot)?.play_test(t);
    Ok(())
}

/// off | resistance | click
#[tauri::command]
fn set_triggers(slot: usize, mode: String) -> Result<(), String> {
    let m = match mode.as_str() {
        "resistance" => TriggerTest::Resistance,
        "click" => TriggerTest::Click,
        _ => TriggerTest::Off,
    };
    bridge(slot)?.set_triggers(m);
    Ok(())
}

/// Колір лайтбара; None — колір гравця.
#[tauri::command]
fn set_lightbar(slot: usize, rgb: Option<[u8; 3]>) -> Result<(), String> {
    let c = rgb.map(|[r, g, b]| (r, g, b)).unwrap_or(*PLAYER_RGB.get(slot).ok_or("bad slot")?);
    bridge(slot)?.send_lightbar(c, PLAYER_LEDS[slot]);
    Ok(())
}

#[tauri::command]
fn open_logs() {
    ui::open_folder(crate::base_dir().join("logs"));
}

#[tauri::command]
fn open_data() {
    ui::open_folder(crate::base_dir().join("data"));
}

#[tauri::command]
fn open_log() {
    ui::open_file(crate::base_dir().join("logs").join("bridge_log.txt"));
}

#[tauri::command]
async fn set_autostart(on: bool) -> bool {
    // schtasks — окремий процес; не в головному потоці вікна
    tauri::async_runtime::spawn_blocking(move || {
        if !ui::autostart_set(on) {
            log::warn!("автозапуск: не вдалося {}", if on { "увімкнути" } else { "вимкнути" });
        }
        let now = ui::autostart_get();
        AUTOSTART.store(now, Ordering::Relaxed);
        now
    })
    .await
    .unwrap_or(false)
}

#[tauri::command]
async fn running_apps() -> Vec<String> {
    tauri::async_runtime::spawn_blocking(crate::procs::windowed_apps).await.unwrap_or_default()
}

#[tauri::command]
fn chord_name(mask: u32) -> String {
    crate::pcmode::chord_name(mask)
}

/// Поки вікно записує нову комбінацію, стара не має перемикати режим ПК.
#[tauri::command]
fn chord_recording(on: bool) {
    let s = ui::shared().map(|s| s.settings.lock().clone()).unwrap_or_default();
    crate::pcmode::configure(s.pc_control && !on, &s.pc_chord, s.pc_speed);
}

// ---------------------------------------------------------------------------- вікно і трей
fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn toggle_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let shown = w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false);
        if shown {
            let _ = w.hide();
        } else {
            show_main(app);
        }
    }
}

/// Підказка на іконці трею (стан слотів, заряд).
fn tray_tooltip() -> String {
    let Some(sh) = ui::shared() else { return TITLE.into() };
    let st = sh.status.lock().clone();
    let bs = bridges();
    let mut parts = Vec::new();
    for (i, v) in st.slots.iter().enumerate() {
        if v.connected {
            let bat = bs
                .get(i)
                .and_then(|b| b.battery())
                .map(|(p, c)| format!(" {p}%{}", if c { "+" } else { "" }))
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

/// Потік, що годує вікно: стан — коли змінився (і раз на секунду для лічильників часу),
/// інпут — ~60 разів на секунду; поки вікно сховане, нічого не шле.
fn pump(app: AppHandle) {
    let mut last_ver = u64::MAX;
    let mut last_state = Instant::now() - Duration::from_secs(10);
    let mut last_tip = Instant::now() - Duration::from_secs(10);
    let mut tip = String::new();
    let mut cals: Vec<Option<Calib>> = vec![None; SLOTS];
    loop {
        std::thread::sleep(Duration::from_millis(16));
        if last_tip.elapsed() >= Duration::from_secs(1) {
            last_tip = Instant::now();
            let t = tray_tooltip();
            if t != tip {
                if let Some(tray) = app.tray_by_id("main") {
                    let _ = tray.set_tooltip(Some(&t));
                }
                tip = t;
            }
        }
        let Some(w) = app.get_webview_window("main") else { continue };
        let visible = w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(true);
        if !visible {
            continue;
        }
        let ver = ui::version();
        if ver != last_ver || last_state.elapsed() >= Duration::from_secs(1) {
            last_ver = ver;
            last_state = Instant::now();
            let _ = app.emit("state", snapshot());
        }
        let st = ui::shared().map(|s| s.status.lock().slots.iter().map(|v| v.connected).collect::<Vec<_>>()).unwrap_or_default();
        let mut pads = Vec::new();
        for (i, b) in bridges().iter().enumerate() {
            if !st.get(i).copied().unwrap_or(false) {
                cals[i] = None; // перепідключився — калібрування перечитати
                continue;
            }
            let Some(d) = b.peek_input() else { continue };
            let cal = cals[i].get_or_insert_with(|| b.feature(0x05).and_then(|f| Calib::from_feature(&f)).unwrap_or_default());
            if let Some(p) = pad(i, &d, cal) {
                pads.push(p);
            }
        }
        let _ = app.emit("input", pads);
    }
}

/// Запустити вікно. `on_exit` — коли вікно закрили (Quit у треї або хрестик): зупинити міст.
/// Повертається лише з помилкою (інакше процес завершує Tauri після `on_exit`).
pub fn run(minimized: bool, on_exit: impl FnOnce() + Send + 'static) -> Result<(), String> {
    AUTOSTART.store(ui::autostart_get(), Ordering::Relaxed);
    #[cfg(windows)]
    crate::tray::start();
    let on_exit = Mutex::new(Some(on_exit));
    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            pair,
            cancel_pair,
            forget,
            disconnect,
            save_settings,
            test_signal,
            set_triggers,
            set_lightbar,
            open_logs,
            open_data,
            open_log,
            set_autostart,
            running_apps,
            chord_name,
            chord_recording,
        ])
        .setup(move |app| {
            let open = MenuItem::with_id(app, "open", "Open DS5 Bridge", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(app, &[&open, &sep, &quit])?;
            let mut tray = TrayIconBuilder::with_id("main")
                .tooltip(TITLE)
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| match e.id().as_ref() {
                    "open" => show_main(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, e| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        toggle_main(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;

            if let Some(w) = app.get_webview_window("main") {
                // автозапуск: згорнуто в трей (або на панель задач, якщо трей вимкнено)
                if !minimized {
                    let _ = w.show();
                    let _ = w.set_focus();
                } else if !ui::minimize_to_tray() {
                    let _ = w.show();
                    let _ = w.minimize();
                }
            }
            let handle = app.handle().clone();
            std::thread::Builder::new().name("ui-pump".into()).spawn(move || pump(handle))?;
            Ok(())
        })
        .on_window_event(|w, e| {
            if let WindowEvent::Resized(_) = e {
                // кнопка «згорнути» → у трей
                if ui::minimize_to_tray() && w.is_minimized().unwrap_or(false) {
                    let _ = w.hide();
                }
            }
        })
        .build(tauri::generate_context!())
        .map_err(|e| e.to_string())?;
    app.run(move |_app, ev| {
        if let RunEvent::Exit = ev {
            if let Some(f) = on_exit.lock().take() {
                f();
            }
        }
    });
    Ok(())
}

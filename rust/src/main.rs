//! Unwired — бездротовий DualSense, який Windows бачить як дротовий USB DualSense.
//!
//!   DualSense ──BT (власний стек на USB-донглі)──► міст ──USB/IP──► Windows

#![allow(dead_code)]
// вікно без консолі; консоль створюємо самі для --console / --pair / --bt-test
#![cfg_attr(windows, windows_subsystem = "windows")]

mod bridge;
mod multi;
mod dongle;
mod driver;
mod ds5;
mod hci;
mod host;
mod keys;
#[cfg(windows)]
mod measure;
mod pcap;
mod pcmode;
mod elevate;
mod trace;
mod opus;
#[cfg(windows)]
mod tray;
mod ui;
mod app;
mod usbip;
mod xbox;
mod dsu;
mod procs;

use anyhow::{anyhow, bail, Result};
use bridge::Bridge;
use dongle::Dongle;
use driver::DriverState;
use hci::Addr;
use host::{Host, HostEvent, PSM_HID_CONTROL, PSM_HID_INTERRUPT};
use keys::KeyStore;
use log::{info, warn, LevelFilter};
use std::io::Write;
use std::path::PathBuf;
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// Через скільки секунд без зв'язку вважати контролер втраченим (стандартно — 20 с).
const LINK_SUPERVISION_S: f32 = 3.0;

// ---------------------------------------------------------------------------- лог
/// Пише через окремий потік: якщо консоль «замерзла» (виділення мишкою), міст не зупиняється.
struct Logger {
    tx: Mutex<std::sync::mpsc::Sender<String>>,
    level: LevelFilter,
}

/// Консоль для текстових режимів (exe зібрано як віконний застосунок).
fn open_console() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::{AllocConsole, SetConsoleOutputCP, SetConsoleTitleW};
        AllocConsole();
        SetConsoleOutputCP(65001);
        let t: Vec<u16> = "Unwired (console)".encode_utf16().chain(std::iter::once(0)).collect();
        SetConsoleTitleW(t.as_ptr());
    }
}

fn message_box(text: &str) {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let w = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        MessageBoxW(std::ptr::null_mut(), w(text).as_ptr(), w("Unwired").as_ptr(), MB_OK | MB_ICONERROR);
    }
    #[cfg(not(windows))]
    eprintln!("{text}");
}

impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= self.level && (m.target().starts_with("unwired") || m.level() <= log::Level::Warn)
    }
    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let _ = self.tx.lock().send(format!("{}\n", r.args()));
    }
    fn flush(&self) {}
}

// ---------------------------------------------------------------------------- параметри
struct Args {
    vid: u16,
    pid: u16,
    gain: f32,
    port: u16,
    no_attach: bool,
    no_selftest: bool,
    audio_buffer: u8,
    log: Option<PathBuf>,
    debug: bool,
    mode: Mode,
    seconds: u64,
    dump_haptics: bool,
    no_speaker: bool,
    resample: bridge::HapticResample,
    /// --haptics задано явно (тоді налаштування з вікна не перекривають)
    resample_set: bool,
    /// адаптивна затримка (налаштування Latency = Auto); вимикається --audio-buffer / --single
    adaptive: bool,
    haptic_lpf: Option<bool>,
    jitter: usize,
    single: bool,
    /// відправка аудіо: lock (прив'язка до звуку Windows, за замовч.) | timer | ready
    send: String,
    /// старий консольний вигляд замість вікна
    console: bool,
    /// запуститись згорнутим (автозапуск)
    minimized: bool,
    gain_set: bool,
    buffer_set: bool,
    quiet_floor: bool,
    spk_auto: bool,
}

#[derive(PartialEq)]
enum Mode {
    Bridge,
    Pair,
    BtTest,
}

const HELP: &str = "unwired — DualSense по Bluetooth як дротовий USB DualSense

  unwired.exe                  запустити міст (вікно)
  unwired.exe --console        міст у консолі (з таблицею статистики)
  unwired.exe --minimized      запустити вікно згорнутим (автозапуск)
  unwired.exe --pair           сполучити новий DualSense (Create + PS до швидкого блимання)
  unwired.exe --bt-test        лише Bluetooth: підключити контролер і показати частоту звітів
  unwired.exe --help           усі параметри

  --transport usb:VID:PID   донгл (за замовч. usb:33FA:0001)
  --gain X                  сила хаптики (1.0 = як по кабелю)
  --audio-buffer N          буфер аудіо в контролері (16..128, за замовч. 48)
  --port N                  порт USB/IP (за замовч. 3240)
  --no-attach               не підключати віртуальний пристрій у Windows
  --no-selftest             без тестової вібрації при першому підключенні
  --seconds N               тривалість --bt-test (0 — до Ctrl+C)
  --log FILE                дублювати вивід у файл
  --haptics point|fir|fir2|box  перетворення хаптики 48→3 кГц (за замовч. point — як по кабелю)
  --jitter N                запас аудіо перед стартом, блоків по 10.67 мс (1..6, за замовч. 2)
  --single                  1 кадр на пакет (кожні 10.67 мс) замість 2 — менша затримка
  --haptic-lpf on|off       перемикач «фільтр хаптики» в геймпаді (експеримент)
  --no-speaker              без звуку на динамік/навушники геймпада (лише хаптика)
  --dump-haptics            записати хаптику (від гри і на геймпад) у logs\\haptics_*.raw
  --debug                   докладний лог";

fn parse_args() -> Result<Args> {
    let mut a = Args {
        vid: 0x33FA,
        pid: 0x0001,
        gain: 1.0,
        port: 3240,
        no_attach: false,
        no_selftest: false,
        audio_buffer: 48,
        log: None,
        debug: false,
        mode: Mode::Bridge,
        seconds: 20,
        dump_haptics: false,
        no_speaker: false,
        resample: bridge::HapticResample::Point,
        resample_set: false,
        adaptive: false,
        haptic_lpf: None,
        jitter: 2,
        single: false,
        send: "lock".into(),
        console: false,
        minimized: false,
        gain_set: false,
        buffer_set: false,
        quiet_floor: false,
        spk_auto: true,
    };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        let mut val = || it.next().ok_or_else(|| anyhow!("{x}: потрібне значення"));
        match x.as_str() {
            "--transport" => (a.vid, a.pid) = dongle::parse_vid_pid(&val()?)?,
            "--gain" => {
                a.gain = val()?.parse()?;
                a.gain_set = true;
            }
            "--console" => a.console = true,
            "--minimized" => a.minimized = true,
            "--no-elevate" | "--from-task" => {}
            "--port" => a.port = val()?.parse()?,
            "--audio-buffer" => {
                a.audio_buffer = val()?.parse::<u32>()?.clamp(16, 128) as u8;
                a.buffer_set = true;
            }
            "--log" => a.log = Some(PathBuf::from(val()?)),
            "--seconds" => a.seconds = val()?.parse()?,
            "--no-attach" => a.no_attach = true,
            "--no-selftest" => a.no_selftest = true,
            "--debug" => a.debug = true,
            "--dump-haptics" => a.dump_haptics = true,
            "--trace" => trace::start_global(&pcap::new_trace_path("bt")),
            "--no-speaker" => a.no_speaker = true,
            "--haptics" => {
                a.resample_set = true;
                a.resample = match val()?.as_str() {
                    "fir" => bridge::HapticResample::Fir,
                    "fir2" => bridge::HapticResample::FirSharp,
                    "point" => bridge::HapticResample::Point,
                    "box" => bridge::HapticResample::Box,
                    o => bail!("--haptics: fir | fir2 | point | box, а не {o}"),
                }
            }
            "--jitter" => a.jitter = val()?.parse::<usize>()?.clamp(1, 6),
            "--single" => a.single = true,
            "--send" => {
                let v = val()?.to_lowercase();
                if !matches!(v.as_str(), "lock" | "timer" | "ready") {
                    anyhow::bail!("--send: lock | timer | ready");
                }
                a.send = v;
            }
            "--haptic-lpf" => {
                a.haptic_lpf = match val()?.as_str() {
                    "on" => Some(true),
                    "off" => Some(false),
                    o => bail!("--haptic-lpf: on | off, а не {o}"),
                }
            }
            "--pair" => a.mode = Mode::Pair,
            "--bt-test" => a.mode = Mode::BtTest,
            "-h" | "--help" => {
                open_console();
                println!("{HELP}");
                println!("\nНатисніть Enter ...");
                let _ = std::io::stdin().read_line(&mut String::new());
                std::process::exit(0);
            }
            other => bail!("невідомий параметр {other}\n\n{HELP}"),
        }
    }
    Ok(a)
}

/// Скільки панік було за сеанс.
pub static PANICS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Паніка будь-якого потоку — у лог. Віконний exe не має консолі, тож інакше вона зникала
/// безслідно, а потік просто переставав працювати. Тут лише лог: вікно й інші м'ютекси не
/// чіпаємо — потік, що панікує, може ще тримати їх.
fn install_panic_log() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        PANICS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let th = std::thread::current();
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "?".into());
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        log::error!("!! ПАНІКА в потоці «{}»: {msg} ({at})", th.name().unwrap_or("без назви"));
        default(info);
    }));
}

/// Запускає `body` знову, якщо він запанікував (стан м'ютексів parking_lot не «отруюється»,
/// тож після перезапуску потік працює з тими самими даними). `body` не має повертатися;
/// якщо повернувся — виходимо. Між перезапусками пауза, щоб постійна паніка не крутила CPU.
pub fn run_restarting(name: &str, pause: Duration, mut body: impl FnMut()) {
    loop {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut body)) {
            Ok(()) => return,
            Err(_) => {
                log::warn!("  потік «{name}» перезапускається після паніки");
                ui::event(ui::Kind::Warn, format!("Internal error in the {name} thread — restarted it. Details are in the log."));
                std::thread::sleep(pause);
            }
        }
    }
}

/// Розмір логу, після якого він переїжджає в *_old.txt і починається заново.
const LOG_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// logs\bridge_log.txt + "prev" → logs\bridge_log_prev.txt
fn log_sibling(p: &std::path::Path, suffix: &str) -> PathBuf {
    p.with_file_name(format!(
        "{}_{suffix}.{}",
        p.file_stem().and_then(|x| x.to_str()).unwrap_or("log"),
        p.extension().and_then(|x| x.to_str()).unwrap_or("txt")
    ))
}

/// Папка моста (data\, logs\). Задачі з правами адміністратора запускають захищену копію exe
/// з Program Files — вона бере справжню папку з файлу поруч із собою (див. elevate.rs).
fn base_dir() -> PathBuf {
    static HOME: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_else(|| ".".into());
        elevate::installed_home(&exe_dir).unwrap_or(exe_dir)
    })
    .clone()
}

fn main() {
    // службовий режим: заміна драйвера в окремому процесі (див. driver.rs)
    let argv: Vec<String> = std::env::args().collect();
    if argv.len() == 5 && argv[1] == "--install-driver" {
        let v = u16::from_str_radix(&argv[2], 16).unwrap_or(0);
        let p = u16::from_str_radix(&argv[3], 16).unwrap_or(0);
        match driver::force_install(v, p, &argv[4]) {
            Ok(_) => std::process::exit(0),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1)
            }
        }
    }
    // деінсталятор: прибрати задачі й копію в Program Files (див. elevate::uninstall)
    if argv.len() == 2 && argv[1] == "--uninstall" {
        std::process::exit(elevate::uninstall());
    }
    if argv.len() == 6 && argv[1] == "--reload-firmware" {
        let v = u16::from_str_radix(&argv[2], 16).unwrap_or(0);
        let p = u16::from_str_radix(&argv[3], 16).unwrap_or(0);
        match driver::reload_firmware_elevated(v, p, &argv[4], &argv[5]) {
            Ok(_) => std::process::exit(0),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1)
            }
        }
    }
    if argv.len() >= 2 && argv[1] == "--ui-demo" {
        ui::demo(argv.get(2).map(|s| s.as_str()).unwrap_or(""));
        if let Err(e) = app::run(false, || {}) {
            message_box(&format!("Could not open the window: {e}"));
        }
        return;
    }
    #[cfg(windows)]
    if argv.len() >= 2 && (argv[1] == "--usb-trace" || argv[1] == "--parse-pcap") {
        open_console();
        let r = if argv[1] == "--usb-trace" {
            pcap::usb_trace(argv.get(2).and_then(|s| s.parse().ok()).unwrap_or(90))
        } else {
            let files: Vec<std::path::PathBuf> = argv[2..].iter().map(std::path::PathBuf::from).collect();
            pcap::parse(&files, &pcap::new_trace_path("usb")).map(|s| println!("{s}"))
        };
        if let Err(e) = r {
            println!("\n!! {e:#}");
        }
        println!("\nНатисніть Enter, щоб закрити вікно ...");
        let _ = std::io::stdin().read_line(&mut String::new());
        return;
    }
    #[cfg(windows)]
    if argv.len() >= 2 && (argv[1] == "--measure" || argv[1] == "--record-game" || argv[1] == "--measure-sweep" || argv[1] == "--suite" || argv[1] == "--haptics-ab" || argv[1] == "--triggers") {
        open_console();
        let r = if argv[1] == "--triggers" {
            measure::triggers()
        } else if argv[1] == "--haptics-ab" {
            measure::haptics_ab(argv.get(2).map(|s| s.as_str()).unwrap_or(""))
        } else if argv[1] == "--suite" {
            measure::suite()
        } else if argv[1] == "--measure-sweep" {
            measure::sweep()
        } else if argv[1] == "--measure" {
            let mic = argv.iter().position(|a| a == "--mic").and_then(|i| argv.get(i + 1)).map(|s| s.as_str());
            measure::run(argv.get(2).map(|s| s.as_str()).unwrap_or("test"), mic)
        } else {
            measure::record_game(argv.get(2).and_then(|s| s.parse().ok()).unwrap_or(30))
        };
        if let Err(e) = r {
            println!("\n!! {e:#}");
        }
        println!("\nНатисніть Enter, щоб закрити вікно ...");
        let _ = std::io::stdin().read_line(&mut String::new());
        return;
    }
    let mut args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            message_box(&e.to_string());
            std::process::exit(2)
        }
    };
    let gui = args.mode == Mode::Bridge && !args.console;
    if gui {
        #[cfg(windows)]
        // --from-task: нас уже запустила задача; якщо прав усе одно немає — не зациклюватись
        if !elevate::is_elevated() && !std::env::args().any(|a| a == "--no-elevate" || a == "--from-task") {
            // режим ПК має клікати й у вікна, запущені від адміністратора
            if elevate::instance_running() {
                let _ = ui::already_running(); // покаже вікно вже запущеного
                return;
            }
            let rest: Vec<String> = std::env::args().skip(1).collect();
            if elevate::relaunch_elevated(&rest) {
                return;
            }
            // UAC відхилили — працюємо без прав адміністратора
        }
        if ui::already_running() {
            return; // показали вікно, яке вже працює
        }
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(1));
            if elevate::is_elevated() {
                log::info!("Права адміністратора: є (режим ПК клікає й у вікна від адміністратора)");
                elevate::ensure_tasks();
            } else {
                log::info!("Права адміністратора: НЕМАЄ (запит UAC відхилено або --no-elevate)");
                ui::event(
                    ui::Kind::Warn,
                    "Running without administrator rights — PC control can't click in windows that run as administrator. Restart the bridge and accept the prompt.",
                );
            }
        });
        let st = ui::Settings::load();
        if !args.buffer_set {
            args.audio_buffer = st.controller_buffer();
            args.adaptive = st.adaptive() && !args.single;
        }
        args.quiet_floor = st.quiet_haptics;
        args.spk_auto = st.speaker_auto;
        pcmode::configure(st.pc_control, &st.pc_chord, st.pc_speed);
        if !args.gain_set {
            args.gain = st.haptics_gain;
        }
        if !args.resample_set {
            args.resample = st.haptic_resample();
        }
        if !args.no_speaker {
            args.no_speaker = !st.speaker;
        }
        ui::init(st);
    } else {
        open_console();
    }
    // лог за замовчуванням — logs\ поруч з exe (щоб працювало й без bat-файлу)
    let log_path = args.log.clone().unwrap_or_else(|| {
        base_dir().join("logs").join(match args.mode {
            Mode::Bridge => "bridge_log.txt",
            Mode::Pair => "pair_log.txt",
            Mode::BtTest => "bt_test_log.txt",
        })
    });
    let file = Some(&log_path).and_then(|p| {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        // попередній запуск — у *_prev.txt (щоб новий запуск його не затер)
        if p.exists() {
            let prev = log_sibling(p, "prev");
            let _ = std::fs::remove_file(&prev);
            let _ = std::fs::rename(p, &prev);
        }
        std::fs::File::create(p).ok()
    });
    let level = if args.debug { LevelFilter::Debug } else { LevelFilter::Info };
    let (ltx, lrx) = std::sync::mpsc::channel::<String>();
    {
        let mut file = file;
        let path = log_path.clone();
        std::thread::spawn(move || {
            let mut written = 0u64;
            while let Ok(line) = lrx.recv() {
                // файл — першим: він не блокується, на відміну від консолі
                if let Some(f) = file.as_mut() {
                    let _ = f.write_all(line.as_bytes());
                    written += line.len() as u64;
                }
                // довгий сеанс (тижні в треї): лог не росте без меж — старша половина в *_old.txt
                if written >= LOG_MAX_BYTES && file.is_some() {
                    drop(file.take()); // закрити, щоб Windows дала перейменувати
                    let old = log_sibling(&path, "old");
                    let _ = std::fs::remove_file(&old);
                    let _ = std::fs::rename(&path, &old);
                    file = std::fs::File::create(&path).ok();
                    written = 0;
                }
                if !gui {
                    let _ = std::io::stdout().write_all(line.as_bytes());
                }
            }
        });
    }
    driver::disable_quick_edit();
    let logger = Box::leak(Box::new(Logger { tx: Mutex::new(ltx), level }));
    let _ = log::set_logger(logger);
    log::set_max_level(level);
    install_panic_log();

    info!("Unwired {} — {}", env!("CARGO_PKG_VERSION"), if gui { "вікно" } else { "консоль" });
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build().unwrap();
    if gui {
        // міст — у фоні, вікно — у головному потоці
        let minimized = args.minimized;
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let _bridge = std::thread::Builder::new()
            .name("bridge".into())
            .spawn(move || {
                if let Err(e) = rt.block_on(multi::run(args)) {
                    warn!("!! {e:#}");
                    ui::update(|s| {
                        if s.fatal.is_none() {
                            s.fatal = Some(format!("{e:#}"));
                        }
                    });
                }
                rt.shutdown_timeout(Duration::from_secs(2));
                let _ = done_tx.send(());
            })
            .unwrap();
        // вікно закрили — зупиняємо міст (відключити геймпади, прибрати віртуальні пристрої)
        let done_rx = Arc::new(Mutex::new(done_rx));
        let shutdown = move || {
            if let Some(sh) = ui::shared() {
                let _ = sh.stop.send(true);
            }
            let _ = done_rx.lock().recv_timeout(Duration::from_secs(8));
            std::thread::sleep(Duration::from_millis(200)); // дописати лог
        };
        let stop_now = shutdown.clone();
        if let Err(e) = app::run(minimized, shutdown) {
            warn!("!! вікно: {e}");
            message_box(&format!("Could not open the window: {e}"));
            stop_now();
        }
        std::process::exit(0);
    }
    let r = rt.block_on(async move {
        match args.mode {
            Mode::Bridge => multi::run(args).await,
            Mode::Pair => run_pair(args).await,
            Mode::BtTest => run_bt_test(args).await,
        }
    });
    if let Err(e) = r {
        warn!("!! {e:#}");
    }
    rt.shutdown_timeout(Duration::from_secs(2));
    std::thread::sleep(Duration::from_millis(200)); // дописати лог
    // консоль створив сам exe — не закривати її, поки не прочитали
    println!("\nГотово. Натисніть Enter, щоб закрити вікно ...");
    let _ = std::io::stdin().read_line(&mut String::new());
}

// ---------------------------------------------------------------------------- BT-стек
struct Stack {
    host: Host,
    events: mpsc::UnboundedReceiver<HostEvent>,
    restarts: u32,
}

enum StartError {
    Absent,
    Driver,
    /// перезавантажили прошивку донгла — одразу пробувати знову
    Retry,
    Other(anyhow::Error),
}

fn keystore() -> KeyStore {
    KeyStore::new(base_dir().join("data").join("ds5_keys.json"))
}
fn dongle_file() -> PathBuf {
    base_dir().join("data").join("ds5_dongle.json")
}

/// Відкрити донгл, запустити хост, повернути адресу, з якою сполучено контролери.
/// handle з'єднання → міст його контролера
pub type Router = Arc<Mutex<std::collections::HashMap<u16, Arc<Bridge>>>>;

async fn start_stack(args: &Args, router: Option<Router>, reset_usb: bool) -> Result<Stack, StartError> {
    let (vid, pid) = (args.vid, args.pid);
    match tokio::task::spawn_blocking(move || driver::ensure_winusb(vid, pid)).await.unwrap_or(DriverState::Ok) {
        DriverState::Absent => return Err(StartError::Absent),
        DriverState::Failed => return Err(StartError::Driver),
        DriverState::Fixed => tokio::time::sleep(Duration::from_secs(3)).await,
        DriverState::Ok => {
            if reset_usb {
                info!("  USB-скид донгла ...");
                if dongle::usb_reset(vid, pid).await {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
    }
    info!("Відкриваю донгл usb:{vid:04X}:{pid:04X} ...");
    let (d, rx) = match Dongle::open(vid, pid).await {
        Ok(x) => x,
        Err(e) if e.to_string() == "not found" => {
            if dongle::present(vid, pid).await {
                return Err(StartError::Other(anyhow!(
                    "донгл є, але не відкривається через WinUSB. Запустіть tools\\zadig-2.9.exe → \
                     USB2.0-BT/BARROT → WinUSB."
                )));
            }
            return Err(StartError::Absent);
        }
        Err(e) => return Err(StartError::Other(anyhow!("не вдалося відкрити донгл: {e:#}"))),
    };
    let (host, mut hrx) = Host::start(d, rx, keystore());
    if let Err(e) = tokio::time::timeout(Duration::from_secs(10), host.init()).await.map_err(|_| anyhow!("таймаут")).and_then(|r| r) {
        host.shutdown();
        return Err(StartError::Other(anyhow!("донгл не відповідає на команди ({e})")));
    }
    // Barrot після знеструмлення: вбудована прошивка (HCI 9), з якою контролер не підключається
    static FW_TRIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let ver = host.hci_version.load(std::sync::atomic::Ordering::Relaxed);
    if vid == 0x33FA && ver < 12 && cfg!(windows) {
        if !FW_TRIED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            ui::set_dongle(ui::Dongle::Firmware);
            ui::event(ui::Kind::Warn, "The dongle lost power and woke up with old firmware — reloading it (confirm the Windows prompt)…");
            host.shutdown();
            tokio::time::sleep(Duration::from_millis(300)).await;
            match tokio::task::spawn_blocking(move || driver::reload_firmware(vid, pid)).await.unwrap_or(Err("?".into())) {
                Ok(()) => {
                    info!("  прошивку завантажено, WinUSB повернуто");
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                Err(e) => {
                    warn!("  !! не вдалося перезавантажити прошивку: {e}. Переставте донгл в інший USB-порт.");
                    ui::event(ui::Kind::Warn, "Could not reload the dongle firmware. Move the dongle to another USB port.");
                }
            }
            return Err(StartError::Retry);
        }
        warn!("  !! донгл досі на вбудованій прошивці — контролер може не підключитися. Переставте донгл в інший USB-порт.");
        ui::event(ui::Kind::Warn, "The dongle still runs its old firmware — controllers may not connect. Move it to another USB port.");
    }
    if ver >= 12 {
        FW_TRIED.store(false, std::sync::atomic::Ordering::Relaxed); // наступного разу знову можна
    }
    keep_address(&host).await;
    info!(
        "Донгл готовий ({}), зайвих байтів Barrot викинуто: {}",
        host.local_address(),
        dongle::BARROT_DROPPED.load(std::sync::atomic::Ordering::Relaxed)
    );
    // HID-дані йдуть одразу в міст, решта подій — у головний цикл
    let (tx, events) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(ev) = hrx.recv().await {
            let route = |h: u16| router.as_ref().and_then(|r| r.lock().get(&h).cloned());
            match ev {
                HostEvent::Interrupt { handle, data } => match route(handle) {
                    Some(b) => b.on_bt_interrupt(&data),
                    None => {
                        let _ = tx.send(HostEvent::Interrupt { handle, data });
                    }
                },
                HostEvent::Control { handle, data } => match route(handle) {
                    Some(b) => b.on_bt_control(&data),
                    None => {
                        let _ = tx.send(HostEvent::Control { handle, data });
                    }
                },
                other => {
                    if tx.send(other).is_err() {
                        break;
                    }
                }
            }
        }
    });
    Ok(Stack { host, events, restarts: 0 })
}

/// Контролер шукає донгл за адресою, з якою його сполучили. Windows-драйвер Barrot змінює її,
/// коли донгл потрапляє в новий порт — повертаємо збережену.
async fn keep_address(host: &Host) {
    let Some(want) = keys::load_dongle_address(&dongle_file()) else { return };
    let have = host.local_address();
    if have == want {
        return;
    }
    info!("  Адреса донгла змінилась ({have}) — повертаю {want}, з якою сполучено контролер ...");
    let mut now = have;
    if let Err(e) = host.barrot_set_address(want).await {
        warn!("  !! не вдалося змінити адресу: {e}");
        return;
    }
    if let Ok(a) = host.read_bd_addr().await {
        now = a;
    }
    if now != want {
        // деяким чипам потрібен Reset
        if tokio::time::timeout(Duration::from_secs(10), host.init()).await.is_ok() {
            now = host.local_address();
        }
    }
    if now == want {
        info!("  адресу повернуто");
    } else {
        warn!(
            "  !! донгл лишився з адресою {now}. Контролер його не знайде — сполучіть заново (pair.bat) \
             або поверніть донгл у старий порт."
        );
    }
}

/// Чекаємо контролер: він підключається сам (PS) або ми його кличемо (`chase`).
/// Повертає handle з відкритими HID-каналами.
async fn connect_controller(
    stack: &mut Stack,
    stop: &mut watch::Receiver<bool>,
    chase: Option<(Addr, u64)>,
    stats: Option<&bridge::Stats>,
) -> Result<Option<u16>> {
    let host = stack.host.clone();
    host.set_connectable(true).await?;
    match chase {
        Some((_, s)) => info!("Контролер зник зі зв'язку — кличу його {s} с (або натисніть PS) ..."),
        None => info!("Чекаю на DualSense — натисніть кнопку PS ..."),
    }
    let mut pager = chase.map(|(addr, secs)| {
        let h = host.clone();
        tokio::spawn(async move {
            let until = Instant::now() + Duration::from_secs(secs);
            let mut attempt = 0;
            while Instant::now() < until {
                attempt += 1;
                match h.create_connection(addr, Duration::from_secs(4)).await {
                    Ok(handle) => {
                        info!("  контролер відгукнувся на виклик (спроба {attempt})");
                        let r: Result<()> = async {
                            h.authenticate(handle).await?;
                            h.encrypt(handle).await?;
                            h.l2cap_connect(handle, PSM_HID_CONTROL).await?;
                            h.l2cap_connect(handle, PSM_HID_INTERRUPT).await?;
                            Ok(())
                        }
                        .await;
                        if let Err(e) = r {
                            info!("  !! після виклику: {e}");
                            h.disconnect(handle, 0x13).await;
                        }
                        return attempt;
                    }
                    // пауза: донгл знову слухає ефір, і натиснутий PS проходить одразу
                    Err(_) => tokio::time::sleep(Duration::from_secs(2)).await,
                }
            }
            attempt
        })
    });
    let mut lost = host.lost();
    let t_wait = Instant::now();
    let mut t_acl: Option<Instant> = None;
    let handle = loop {
        tokio::select! {
            ev = stack.events.recv() => match ev {
                Some(HostEvent::HidReady { handle }) => {
                    let ms = |t: Instant| t.duration_since(t_wait).as_millis();
                    match t_acl {
                        Some(a) => info!("  з'єднання: радіо {} мс після початку очікування, HID-канали ще за {} мс",
                            ms(a), Instant::now().duration_since(a).as_millis()),
                        None => info!("  з'єднання: {} мс", ms(Instant::now())),
                    }
                    break Some(handle)
                }
                Some(HostEvent::Connected { addr, .. }) => {
                    t_acl = Some(Instant::now());
                    log::debug!("ACL від {addr}")
                }
                Some(HostEvent::Disconnected { addr, reason, .. }) => log::debug!("{addr} відключився ({})", hci::error_name(reason)),
                Some(_) => {}
                None => bail!("донгл від'єднано"),
            },
            _ = stop.changed() => break None,
            r = lost.changed() => if r.is_err() || *lost.borrow() { bail!("донгл від'єднано") },
            r = async { pager.as_mut().unwrap().await }, if pager.is_some() => {
                let attempts = r.unwrap_or(0);
                if let Some(s) = stats { s.add("page_attempts", attempts as u64) }
                pager = None;
                if !host.handles().iter().any(|h| host.hid_open(*h)) {
                    info!("Контролер не відгукнувся — натисніть PS, щоб підключити його.");
                }
            }
        }
    };
    if let Some(p) = pager {
        p.abort();
    }
    let Some(handle) = handle else { return Ok(None) };
    // поки контролер підключений, сканування не потрібне — не забираємо в нього ефір
    let _ = host.set_connectable(false).await;
    tune_link(&host, handle).await;
    Ok(Some(handle))
}

/// Після підключення: донгл — master, без sniff, швидке виявлення обриву.
async fn tune_link(host: &Host, handle: u16) {
    let mut p = handle.to_le_bytes().to_vec();
    p.extend_from_slice(&1u16.to_le_bytes());
    let _ = host.command(hci::OP_WRITE_LINK_POLICY, &p).await;
    // Роль міняємо у фоні й не одразу: щойно відкрились канали HID, геймпад ще веде
    // власні LMP-процедури, і зустрічна зміна ролі на Barrot інколи рве з'єднання.
    let h = host.clone();
    tokio::spawn(async move { become_central(&h, handle).await });
    let (addr, role) = host.connection(handle).unwrap_or_default();
    info!(
        "DualSense підключився: {addr}, роль донгла {}",
        if role == hci::ROLE_CENTRAL { "CENTRAL" } else { "PERIPHERAL" }
    );
    if keys::load_dongle_address(&dongle_file()).is_none() {
        keys::save_dongle_address(&dongle_file(), host.local_address());
    }
}

/// Донгл стає головним (до двох спроб), потім ставимо supervision timeout — це може лише головний.
async fn become_central(host: &Host, handle: u16) {
    for attempt in 0..2 {
        tokio::time::sleep(Duration::from_millis(if attempt == 0 { 400 } else { 1000 })).await;
        let Some((addr, role)) = host.connection(handle) else { return };
        if role == hci::ROLE_CENTRAL {
            break;
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), host.switch_role_central(addr)).await;
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_millis(2500) {
            tokio::time::sleep(Duration::from_millis(50)).await;
            match host.connection(handle) {
                None => return,
                Some((_, r)) if r == hci::ROLE_CENTRAL => break,
                _ => {}
            }
        }
    }
    let Some((_, role)) = host.connection(handle) else { return };
    if role != hci::ROLE_CENTRAL {
        info!("  донгл лишився підлеглим — зв'язок працює, але без швидкого виявлення обриву");
        return;
    }
    // Головний сам обирає довжину радіопакетів. Після зміни ролі Barrot лишає обмеження,
    // яке поставив геймпад, і повні аудіопакети (547 байт) не пролазять — дозволяємо всі.
    let mut p = handle.to_le_bytes().to_vec();
    p.extend_from_slice(&0xCC18u16.to_le_bytes());
    if let Err(e) = host.command(hci::OP_CHANGE_CONNECTION_PACKET_TYPE, &p).await {
        info!("  (не вдалося змінити типи пакетів: {e})");
    }
    let mut p = handle.to_le_bytes().to_vec();
    p.extend_from_slice(&((LINK_SUPERVISION_S / 0.000625) as u16).to_le_bytes());
    if let Err(e) = host.command_ok(hci::OP_WRITE_LINK_SUPERVISION_TIMEOUT, &p).await {
        info!("  (не вдалося змінити supervision timeout: {e})");
    }
}

async fn wait_or_stop(stop: &mut watch::Receiver<bool>, secs: u64) {
    let _ = tokio::time::timeout(Duration::from_secs(secs), stop.changed()).await;
}

// ---------------------------------------------------------------------------- сполучення
async fn run_pair(args: Args) -> Result<()> {
    let mut s = match start_stack(&args, None, false).await {
        Ok(s) => s,
        Err(StartError::Absent) => bail!("донгл не знайдено"),
        Err(StartError::Driver) => bail!("донгл тримає драйвер Windows"),
        Err(StartError::Retry) => bail!("прошивку донгла перезавантажено — запустіть ще раз"),
        Err(StartError::Other(e)) => return Err(e),
    };
    let host = s.host.clone();
    info!("Затисніть Create + PS, поки лайтбар не почне швидко блимати. Шукаю ...");
    host.start_inquiry(30).await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    let addr = loop {
        match tokio::time::timeout_at(deadline, s.events.recv()).await {
            Ok(Some(HostEvent::InquiryResult { addr, cod, rssi, name })) => {
                let ds = ds5::is_dualsense(cod, name.as_deref());
                info!("  знайдено {addr} CoD=0x{cod:06X} rssi={rssi} name={name:?}{}", if ds { "  <-- DualSense" } else { "" });
                if ds {
                    break addr;
                }
            }
            Ok(Some(HostEvent::InquiryComplete)) => host.start_inquiry(30).await?,
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => {
                host.shutdown();
                bail!("DualSense у режимі сполучення не знайдено");
            }
        }
    };
    host.cancel_inquiry().await;
    host.set_pairing(Some(addr));
    info!("Підключаюсь до {addr} ...");
    let handle = host.create_connection(addr, Duration::from_secs(15)).await?;
    info!("Сполучаюсь ...");
    host.authenticate(handle).await?;
    host.encrypt(handle).await?;
    keys::save_dongle_address(&dongle_file(), host.local_address());
    info!("Сполучено, ключ збережено. Відкриваю HID-канали ...");
    host.l2cap_connect(handle, PSM_HID_CONTROL).await?;
    host.l2cap_connect(handle, PSM_HID_INTERRUPT).await?;
    let b = Bridge::new(1.0, 48);
    b.attach_link(host.clone(), handle);
    b.send_lightbar((0, 255, 0), 0x04);
    info!("Готово! Лайтбар має стати зеленим. Тепер запустіть міст (run_bridge.bat) і натисніть PS.");
    tokio::time::sleep(Duration::from_secs(2)).await;
    host.disconnect(handle, 0x13).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    host.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------- BT-тест
async fn run_bt_test(args: Args) -> Result<()> {
    let mut s = match start_stack(&args, None, false).await {
        Ok(s) => s,
        Err(StartError::Absent) => bail!("донгл не знайдено"),
        Err(StartError::Driver) => bail!("донгл тримає драйвер Windows"),
        Err(StartError::Retry) => bail!("прошивку донгла перезавантажено — запустіть ще раз"),
        Err(StartError::Other(e)) => return Err(e),
    };
    let (stop_tx, mut stop) = watch::channel(false);
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = stop_tx.send(true);
    });
    let Some(handle) = connect_controller(&mut s, &mut stop, None, None).await? else { return Ok(()) };
    let host = s.host.clone();
    let b = Bridge::new(1.0, 48);
    b.attach_link(host.clone(), handle);
    b.send_lightbar((0, 0, 255), 0x04);
    info!("Міряю {} с ...", args.seconds);
    let t0 = Instant::now();
    let (mut count, mut bad, mut last) = (0u64, 0u64, Instant::now());
    let colors = [(255, 0, 0), (0, 255, 0), (0, 0, 255)];
    let mut ci = 0;
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            ev = s.events.recv() => match ev {
                Some(HostEvent::Interrupt { data, .. }) => {
                    if data.len() == 79 && data[1] == 0x31 && ds5::crc_ok(ds5::IN_SEED, &data[1..]) { count += 1 } else { bad += 1 }
                }
                Some(HostEvent::Disconnected { reason, .. }) => { info!("відключився: {}", hci::error_name(reason)); break }
                Some(_) => {}
                None => break,
            }
        }
        if last.elapsed() >= Duration::from_secs(1) {
            info!("{:4.0} с | {count:4} звітів/с | криві {bad} | ACL pending {}", t0.elapsed().as_secs_f32(), host.acl_pending(handle));
            count = 0;
            last = Instant::now();
            ci = (ci + 1) % 3;
            b.send_lightbar(colors[ci], 1 << ci);
            if args.seconds > 0 && t0.elapsed() >= Duration::from_secs(args.seconds) {
                break;
            }
        }
    }
    host.disconnect(handle, 0x13).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    host.shutdown();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restarting_thread_survives_panic() {
        let mut runs = 0;
        run_restarting("test", Duration::ZERO, || {
            runs += 1;
            if runs < 3 {
                panic!("навмисна паніка {runs}");
            }
        });
        assert_eq!(runs, 3, "двічі перезапущено, втретє завершився сам");
    }

    #[test]
    fn mutex_is_not_poisoned_by_panic() {
        let m = Arc::new(Mutex::new(1));
        let m2 = m.clone();
        let r = std::thread::spawn(move || {
            let mut g = m2.lock();
            *g = 2;
            panic!("паніка з м'ютексом у руках");
        })
        .join();
        assert!(r.is_err());
        assert_eq!(*m.lock(), 2, "інші потоки й далі працюють з даними");
    }

    #[test]
    fn log_sibling_names() {
        let p = std::path::Path::new("logs").join("bridge_log.txt");
        assert_eq!(log_sibling(&p, "prev"), std::path::Path::new("logs").join("bridge_log_prev.txt"));
        assert_eq!(log_sibling(&p, "old"), std::path::Path::new("logs").join("bridge_log_old.txt"));
    }
}

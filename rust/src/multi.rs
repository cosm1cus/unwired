//! Міст для кількох контролерів (до 4): кожен — окремий віртуальний DualSense у Windows.
//!
//! Слот P1–P4 закріплюється за контролером: після перепідключення він повертається у свій слот,
//! а віртуальний пристрій лишається у Windows ще 2 хвилини (гра не «втрачає» геймпад).
//! Команди у вікні моста: p — сполучити новий, l — список, f — забути, q — вихід.

use super::*;
use crate::ui::{self, Kind};
use std::collections::{HashMap, VecDeque};

const SLOTS: usize = 4;
/// Колір лайтбара й індикатори гравця — як на PS5.
const PLAYER: [((u8, u8, u8), u8); SLOTS] = [
    ((0, 0, 255), 0x04),
    ((255, 0, 0), 0x0A),
    ((0, 255, 0), 0x15),
    ((255, 0, 255), 0x1B),
];
const DETACH_AFTER: Duration = Duration::from_secs(120);
const PAIR_TIMEOUT: Duration = Duration::from_secs(40);
/// У віконному режимі рядок статистики потрапляє в лог раз на стільки секунд (у консолі — щосекунди).
const GUI_STATS_EVERY: u32 = 60;
/// Лічильники, приріст яких означає проблему: такий рядок пишемо в лог одразу.
const STATS_TROUBLE: [&str; 4] = ["stalls", "bt_in_bad", "h_bursts_lost", "mic_lost"];

/// Чи писати рядок статистики в лог на цьому тику (тик — 1 с, лічиться з 1).
fn stats_due(console: bool, tick: u32, trouble: bool) -> bool {
    console || trouble || tick % GUI_STATS_EVERY == 1
}

struct Slot {
    n: usize,
    busid: String,
    bridge: Arc<Bridge>,
    addr: Option<Addr>,
    handle: Option<u16>,
    port: Arc<Mutex<Option<String>>>,
    detach: Option<tokio::task::JoinHandle<()>>,
    selftested: bool,
    prev: std::collections::BTreeMap<&'static str, u64>,
    since: Option<Instant>,
    detach_at: Option<Instant>,
    rate_in: u32,
    lat_in: Option<f32>,
    lat_au: Option<f32>,
    /// на якому порозі заряду вже попередили (0 — ще ні); див. battery_alert
    bat_alert: u8,
}

/// Режим за налаштуваннями: профіль запущеної гри, інакше режим за замовчуванням.
/// Без профілів процеси не перебираємо зовсім.
fn mode_for(st: &ui::Settings) -> (crate::xbox::Persona, Option<String>) {
    let default = crate::xbox::Persona::from_setting(&st.controller_mode);
    if st.profiles.is_empty() {
        return (default, None);
    }
    crate::procs::pick_mode(&st.profiles, &crate::procs::running_exes(), default)
}

/// Поточні налаштування (вікно тримає їх у пам'яті; у консолі — з файлу).
fn current_settings() -> ui::Settings {
    ui::shared().map(|s| s.settings.lock().clone()).unwrap_or_else(ui::Settings::load)
}

/// Попередження про розряд: (новий стан, чи попереджати зараз). Пороги 20 % і 10 %,
/// кожен — раз; скидається, коли геймпад заряджається або заряд знову ≥ 30 %.
fn battery_alert(prev: u8, pct: u8, charging: bool) -> (u8, bool) {
    if charging || pct >= 30 {
        return (0, false);
    }
    let level = if pct <= 10 {
        10
    } else if pct <= 20 {
        20
    } else {
        0
    };
    if level != 0 && (prev == 0 || level < prev) { (level, true) } else { (prev, false) }
}

/// «Догонялки» після обриву: скільки кликати сам, тривалість виклику, пауза-прослуховування.
const CHASE_FOR: Duration = Duration::from_secs(30);
const CHASE_PAGE: Duration = Duration::from_millis(1300);
const CHASE_LISTEN: Duration = Duration::from_secs(4);

struct Chase {
    addr: Addr,
    until: Instant,
}

struct Pairing {
    until: Instant,
    target: Option<Addr>,
}

struct Ctx {
    args: Args,
    reg: usbip::Registry,
    router: Router,
    slots: Vec<Slot>,
    usbip_exe: Option<String>,
    chase: VecDeque<Chase>,
    pager: Option<tokio::task::JoinHandle<()>>,
    pairing: Option<Pairing>,
    t0: Instant,
    lines: u32,
    /// секунди від старту для print_stats
    stats_tick: u32,
    /// як Windows зараз бачить геймпади і через яку запущену гру (профіль), якщо через неї
    mode: crate::xbox::Persona,
    mode_by: Option<String>,
    /// DSU-сервер (лише коли увімкнено в налаштуваннях)
    dsu: Option<tokio::task::JoinHandle<()>>,
    dsu_initial: bool,
    scan: Option<usize>, // скільки контролерів було підключено при останньому налаштуванні сканування
    paired: Vec<Addr>,
    /// data\live_profile.txt: зміна буфера/запасу на ходу (вимірювач хаптики)
    live_mtime: Option<std::time::SystemTime>,
}

pub async fn run(args: Args) -> Result<()> {
    driver::tune_process();
    let mut slots = Vec::new();
    for n in 1..=SLOTS {
        let b = Bridge::new(args.gain, args.audio_buffer);
        *b.resample.lock() = args.resample;
        *b.haptic_lpf.lock() = args.haptic_lpf;
        b.jitter.store(args.jitter, std::sync::atomic::Ordering::Relaxed);
        b.single.store(args.single, std::sync::atomic::Ordering::Relaxed);
        if args.adaptive {
            b.set_adaptive(true);
        }
        b.no_speaker.store(args.no_speaker, std::sync::atomic::Ordering::Relaxed);
        b.set_send_mode(&args.send);
        b.quiet_floor.store(args.quiet_floor, std::sync::atomic::Ordering::Relaxed);
        b.spk_auto.store(args.spk_auto, std::sync::atomic::Ordering::Relaxed);
        b.player.store(n as u8, std::sync::atomic::Ordering::Relaxed);
        if n == 1 && args.dump_haptics {
            b.enable_haptics_dump(&base_dir().join("logs"));
        }
        slots.push(Slot {
            n,
            busid: format!("1-{n}"),
            bridge: b,
            addr: None,
            handle: None,
            port: Arc::new(Mutex::new(None)),
            detach: None,
            selftested: false,
            prev: Default::default(),
            since: None,
            detach_at: None,
            rate_in: 0,
            lat_in: None,
            lat_au: None,
            bat_alert: 0,
        });
    }
    let start_settings = ui::Settings::load();
    let (persona, mode_by) = mode_for(&start_settings);
    for sl in &slots {
        sl.bridge.set_persona(persona);
        sl.bridge.ps_off.store(start_settings.ps_triple_off, std::sync::atomic::Ordering::Relaxed);
    }
    match &mode_by {
        Some(exe) => info!("Режим: Windows бачить геймпади як {} (профіль: запущено {exe})", persona.name()),
        None if persona != crate::xbox::Persona::DualSense => info!("Режим: Windows бачить геймпади як {}", persona.name()),
        None => {}
    }
    if let Some(sh) = ui::shared() {
        let _ = sh.bridges.set(slots.iter().map(|s| s.bridge.clone()).collect());
    }
    if slots[0].bridge.has_opus() {
        info!("Opus: {} — динамік, навушники й мікрофон контролера увімкнено", opus::version());
    } else {
        warn!("!! Opus недоступний — працює лише хаптика, без динаміка й мікрофона");
    }
    info!(
        "Хаптика: {:?}; аудіо: буфер геймпада {}, відправка {}, запас {} × 10.67 мс, {} кадр(и) на пакет{}",
        args.resample,
        args.audio_buffer,
        args.send,
        args.jitter,
        if args.single { 1 } else { 2 },
        if args.no_speaker { ", без динаміка" } else { "" }
    );

    let reg = usbip::Registry::default();
    if usbip::serve(args.port, reg.clone()).await.is_err() {
        ui::update(|s| {
            s.fatal = Some(format!(
                "Port {} is already in use — DS5 Bridge (or another USB/IP server) is probably already running.",
                args.port
            ))
        });
        bail!(
            "Порт {} зайнятий — схоже, міст уже запущений (шукайте вікно «DS5 Bridge» на панелі задач).",
            args.port
        );
    }
    for s in &slots {
        reg.add(&s.busid, s.bridge.clone());
    }
    let usbip_exe = driver::find_usbip();
    ui::update(|s| s.usbip = Some(usbip_exe.is_some()));
    if usbip_exe.is_none() && !args.no_attach {
        ui::update(|s| s.fatal = Some("usbip-win2 is not installed. Install it (tools\\USBip-…exe) and start DS5 Bridge again.".into()));
        bail!("usbip.exe не знайдено — встановіть usbip-win2");
    }

    // аудіо до контролерів: окремий потік із точним таймером
    {
        let bridges: Vec<Arc<Bridge>> = slots.iter().map(|s| s.bridge.clone()).collect();
        std::thread::Builder::new().name("audio".into()).spawn(move || {
            let sleeper = driver::PreciseSleeper::new_for_audio_thread();
            // паніка в обробці звуку не має назавжди вимкнути хаптику й динамік
            crate::run_restarting("audio", Duration::from_secs(1), || {
                let mut next = Instant::now();
                loop {
                    // що треба: таймер (за замовч.), розклад прив'язаних мостів, опитування
                    let now = Instant::now();
                    let mut target = next;
                    let mut poll = false;
                    for b in &bridges {
                        if b.lock_active() {
                            match b.lock_due() {
                                Some(d) => target = target.min(d),
                                None => poll = true,
                            }
                        } else if b.ready_mode_active() {
                            poll = true;
                        }
                    }
                    if poll && target > now + Duration::from_millis(1) {
                        sleeper.sleep(Duration::from_millis(1));
                    } else if target > now + Duration::from_micros(1500) {
                        sleeper.sleep(target - now - Duration::from_micros(1000));
                        continue;
                    } else {
                        while Instant::now() < target {
                            std::hint::spin_loop();
                        }
                    }
                    let now = Instant::now();
                    let period = bridges[0].period();
                    let timer_due = now >= next;
                    if timer_due {
                        next += period;
                        if now > next + period * 2 {
                            next = now + period;
                        }
                    }
                    for b in &bridges {
                        if b.lock_active() {
                            if b.lock_due().map(|d| d <= now).unwrap_or(true) {
                                b.audio_tick();
                            }
                        } else if b.ready_mode_active() || timer_due {
                            b.audio_tick();
                        }
                    }
                }
            });
        })?;
    }

    // зупинка: закриття вікна або Ctrl+C у консолі; команди — з вікна або з консолі
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<String>();
    let mut ui_rx = ui::shared().and_then(|sh| sh.cmd_rx.lock().take());
    let mut stop = match ui::shared() {
        Some(sh) => sh.stop.subscribe(),
        None => {
            let (tx, rx) = watch::channel(false);
            tokio::spawn(async move {
                if tokio::signal::ctrl_c().await.is_ok() {
                    let _ = tx.send(true);
                }
            });
            std::thread::spawn(move || {
                let stdin = std::io::stdin();
                let mut line = String::new();
                while stdin.read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
                    if cmd_tx.send(line.trim().to_lowercase()).is_err() {
                        break;
                    }
                    line.clear();
                }
            });
            info!("Команди (літера + Enter): p — сполучити новий геймпад, l — список, f — забути геймпад, q — вихід\n");
            rx
        }
    };

    let mut cx = Ctx {
        args,
        reg,
        router: Arc::new(Mutex::new(HashMap::new())),
        slots,
        usbip_exe,
        chase: VecDeque::new(),
        pager: None,
        pairing: None,
        t0: Instant::now(),
        lines: 0,
        stats_tick: 0,
        mode: persona,
        mode_by,
        dsu: None,
        dsu_initial: start_settings.dsu_server,
        scan: None,
        paired: keystore().peers(),
        live_mtime: None,
    };
    cx.publish();

    let mut stack: Option<Stack> = None;
    let mut failed_starts = 0;
    let mut absent_logged = false;
    let mut restarts = 0u32;
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    let mut n_tick = 0u64;
    let mut wd = Watchdog::default();

    'outer: while !*stop.borrow() {
        // ---- Bluetooth-стек (донгл) ----
        if stack.is_none() {
            if failed_starts >= 3 {
                warn!("!! Донгл тричі поспіль не запустився. Витягніть його на 10 с і вставте знову — міст підхопить його сам.");
                ui::set_dongle(ui::Dongle::Problem(
                    "The dongle failed to start three times. Unplug it for 10 s and plug it back in.".into(),
                ));
                ui::event(Kind::Warn, "The dongle failed to start three times — unplug it for 10 s and plug it back in.");
                failed_starts = 0;
                wait_or_stop(&mut stop, 15).await;
                continue;
            }
            if !matches!(ui::shared().map(|s| s.status.lock().dongle.clone()), Some(ui::Dongle::Absent) | Some(ui::Dongle::Problem(_))) {
                ui::set_dongle(ui::Dongle::Starting);
            }
            match start_stack(&cx.args, Some(cx.router.clone()), failed_starts > 0 || restarts > 0).await {
                Ok(s) => {
                    let a = s.host.local_address();
                    ui::set_dongle(ui::Dongle::Ready(a.to_string()));
                    ui::event(Kind::Good, format!("Dongle ready ({a}). Press the PS button on a paired controller."));
                    stack = Some(s);
                    failed_starts = 0;
                    absent_logged = false;
                    cx.scan = None;
                    wd = Watchdog::default();
                    let host = stack.as_ref().unwrap().host.clone();
                    cx.update_scan(&host).await;
                    info!("Чекаю на DualSense — натисніть кнопку PS ...");
                }
                Err(StartError::Absent) => {
                    if !absent_logged {
                        info!("Донгл не вставлено — чекаю, поки він з'явиться ...");
                        ui::set_dongle(ui::Dongle::Absent);
                        ui::event(Kind::Warn, "Bluetooth dongle not found — plug it in.");
                        absent_logged = true;
                    }
                    wait_or_stop(&mut stop, 3).await;
                    continue;
                }
                Err(StartError::Driver) => {
                    ui::set_dongle(ui::Dongle::Problem(
                        "Windows did not switch the dongle to WinUSB. Unplug it, wait 5 s and plug it back in.".into(),
                    ));
                    wait_or_stop(&mut stop, 5).await;
                    continue;
                }
                Err(StartError::Retry) => continue,
                Err(StartError::Other(e)) => {
                    warn!("!! {e}");
                    ui::set_dongle(ui::Dongle::Problem("The dongle is not responding — retrying…".into()));
                    failed_starts += 1;
                    wait_or_stop(&mut stop, 1).await;
                    continue;
                }
            }
        }
        let s = stack.as_mut().unwrap();
        let host = s.host.clone();
        let mut accept_timeouts = 0u32;
        let mut lost = host.lost();

        // ---- події ----
        loop {
            tokio::select! {
                _ = stop.changed() => break 'outer,
                r = lost.changed() => if r.is_err() || *lost.borrow() {
                    cx.teardown(&mut stack, "донгл від'єднано");
                    restarts += 1;
                    continue 'outer;
                },
                ev = s.events.recv() => match ev {
                    Some(HostEvent::HidReady { handle }) => {
                        accept_timeouts = 0;
                        cx.on_ready(&host, handle).await
                    }
                    Some(HostEvent::Disconnected { handle, addr, reason }) => cx.on_disconnect(&host, handle, addr, reason).await,
                    Some(HostEvent::InquiryResult { addr, cod, name, .. }) => cx.on_inquiry(&host, addr, cod, name).await,
                    Some(HostEvent::InquiryComplete) => {
                        if cx.pairing.as_ref().map(|p| p.target.is_none() && Instant::now() < p.until).unwrap_or(false) {
                            let _ = host.start_inquiry(30).await;
                        }
                    }
                    Some(HostEvent::RoleChange { addr, role }) => {
                        if let Some(sl) = cx.slots.iter().find(|x| x.addr == Some(addr) && x.handle.is_some()) {
                            info!("  P{}: роль донгла {}", sl.n, if role == 0 { "CENTRAL" } else { "PERIPHERAL" });
                        }
                    }
                    Some(HostEvent::ConnectFailed { status, .. }) => {
                        // Barrot інколи «зависає»: приймає виклики, але не встигає їх прийняти
                        // (CONNECTION_ACCEPT_TIMEOUT раз за разом). Лікується лише перезапуском донгла.
                        if status == 0x10 {
                            accept_timeouts += 1;
                            if accept_timeouts >= 2 && cx.connected() == 0 {
                                cx.teardown(&mut stack, "донгл не встигає приймати виклики — перезапускаю");
                                restarts += 1;
                                continue 'outer;
                            }
                        } else {
                            accept_timeouts = 0;
                        }
                    }
                    Some(HostEvent::HardwareError(c)) => {
                        cx.teardown(&mut stack, &format!("апаратна помилка донгла {c:#04x}"));
                        restarts += 1;
                        continue 'outer;
                    }
                    Some(_) => {}
                    None => {
                        cx.teardown(&mut stack, "донгл від'єднано");
                        restarts += 1;
                        continue 'outer;
                    }
                },
                c = cmd_rx.recv() => if let Some(c) = c {
                    if cx.command(&host, &c).await {
                        break 'outer;
                    }
                },
                c = async { ui_rx.as_mut().unwrap().recv().await }, if ui_rx.is_some() => match c {
                    Some(c) => cx.ui_command(&host, c).await,
                    None => ui_rx = None,
                },
                _ = tick.tick() => {
                    n_tick += 1;
                    if let Some(why) = wd.check(&host, &cx).await {
                        cx.teardown(&mut stack, &why);
                        restarts += 1;
                        continue 'outer;
                    }
                    cx.run_pager(&host);
                    if let Some(p) = &cx.pairing {
                        if Instant::now() > p.until {
                            info!("Сполучення: DualSense у режимі сполучення не знайдено (40 с). Спробуйте ще раз: p");
                            ui::event(Kind::Warn, "Pairing: no controller in pairing mode was found.");
                            host.cancel_inquiry().await;
                            host.set_pairing(None);
                            cx.pairing = None;
                        }
                    }
                    if n_tick % 10 == 0 {
                        cx.print_stats(&host);
                        cx.write_live_stats();
                        cx.check_batteries();
                        cx.update_dsu();
                    }
                    if n_tick % 30 == 0 {
                        cx.apply_mode();
                    }
                    cx.publish();
                    if n_tick % 5 == 0 {
                        cx.live_profile(&host).await;
                    }
                }
            }
        }
    }

    // ---- завершення ----
    if let Some(s) = stack.as_ref() {
        for sl in &cx.slots {
            if let Some(h) = sl.handle {
                s.host.disconnect(h, 0x13).await;
            }
        }
    }
    for sl in cx.slots.iter_mut() {
        if let Some(t) = sl.detach.take() {
            t.abort();
        }
        detach(&cx.usbip_exe, &sl.port).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    if cx.slots.iter().any(|sl| cx.reg.sessions(&sl.busid) > 0) {
        if let Some(exe) = &cx.usbip_exe {
            let (_, out) = driver::run_cmd(exe, &["detach", "-all"]).await;
            info!("usbip detach -all -> {out}");
        }
    }
    if let Some(s) = stack {
        tokio::time::sleep(Duration::from_millis(200)).await;
        s.host.shutdown();
    }
    info!("\nЗа весь час:");
    for sl in &cx.slots {
        let st = sl.bridge.stats.snapshot();
        if st.is_empty() {
            continue;
        }
        info!("  P{}:", sl.n);
        for (k, v) in st {
            info!("    {k}: {v}");
        }
    }
    Ok(())
}

/// Підключити віртуальний пристрій слота до Windows (usbip attach), якщо ще не підключено.
async fn attach_virtual(b: &Bridge, busid: &str, port: &Arc<Mutex<Option<String>>>, reg: &usbip::Registry, exe: &Option<String>, n: usize) {
    if port.lock().is_some() {
        return;
    }
    let what = b.persona().name();
    if reg.sessions(busid) > 0 {
        info!("  P{n}: Windows уже підключена до віртуального пристрою ({busid})");
        *port.lock() = Some("?".into());
        return;
    }
    let Some(exe) = exe else { return };
    let (ok, out) = driver::run_cmd(exe, &["attach", "-r", "127.0.0.1", "-b", busid, "--once", "-t"]).await;
    let p = out.trim().to_string();
    if ok && !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) {
        info!("  P{n}: віртуальний пристрій ({what}) підключено (usbip порт {p})");
        let as_what = if what == "DualSense" { "a wired DualSense".to_string() } else { format!("an {what}") };
        ui::event(Kind::Good, format!("P{n}: Windows sees the controller as {as_what} (USB port {p})."));
        *port.lock() = Some(p);
    } else {
        warn!("  P{n}: usbip attach -> помилка: {out}");
        ui::event(Kind::Warn, format!("P{n}: could not attach the virtual controller to Windows: {out}"));
    }
}

async fn detach(exe: &Option<String>, port: &Arc<Mutex<Option<String>>>) {
    let p = port.lock().take();
    if let (Some(exe), Some(p)) = (exe, p) {
        let (_, out) = driver::run_cmd(exe, &["detach", "-p", &p]).await;
        info!("usbip detach -> {out}");
    }
}

impl Ctx {
    fn connected(&self) -> usize {
        self.slots.iter().filter(|s| s.handle.is_some()).count()
    }

    /// Поки контролерів немає — донгл слухає ефір майже безперервно (швидке підключення).
    /// Коли є — рідше (щоб не забирати ефір), але ще можна підключити наступний.
    async fn update_scan(&mut self, host: &Host) {
        let n = self.connected();
        if self.scan == Some(n) {
            return;
        }
        self.scan = Some(n);
        if n >= SLOTS {
            let _ = host.set_connectable(false).await;
            return;
        }
        if n == 0 {
            host.set_page_scan_activity(0x0024, 0x0012).await;
        } else {
            host.set_page_scan_activity(0x0800, 0x0012).await;
        }
        let _ = host.set_connectable(true).await;
    }

    fn teardown(&mut self, stack: &mut Option<Stack>, why: &str) {
        warn!("!! {why} — перезапускаю донгл ...");
        ui::event(Kind::Warn, "Lost contact with the dongle — restarting it…");
        ui::set_dongle(ui::Dongle::Starting);
        for sl in self.slots.iter_mut() {
            if let Some(h) = sl.handle.take() {
                self.router.lock().remove(&h);
                sl.bridge.detach_link();
                if let Some(a) = sl.addr {
                    self.chase.push_back(Chase { addr: a, until: Instant::now() + CHASE_FOR });
                }
                sl.since = None;
            }
        }
        self.publish();
        if let Some(p) = self.pager.take() {
            p.abort();
        }
        self.pairing = None;
        if let Some(s) = stack.take() {
            s.host.shutdown();
        }
    }

    async fn on_ready(&mut self, host: &Host, handle: u16) {
        if self.slots.iter().any(|s| s.handle == Some(handle)) {
            return;
        }
        let Some((addr, _)) = host.connection(handle) else { return };
        // слот цього контролера, інакше — вільний, інакше — не підключений
        let idx = self
            .slots
            .iter()
            .position(|s| s.addr == Some(addr))
            .or_else(|| self.slots.iter().position(|s| s.addr.is_none()))
            .or_else(|| self.slots.iter().position(|s| s.handle.is_none()));
        let Some(idx) = idx else {
            warn!("!! {addr}: уже підключено {SLOTS} геймпади — більше не підтримується");
            host.disconnect(handle, 0x13).await;
            return;
        };
        self.chase.retain(|c| c.addr != addr);
        if self.pairing.as_ref().map(|p| p.target == Some(addr)).unwrap_or(false) {
            info!("Сполучення завершено: {addr}");
            ui::event(Kind::Good, format!("Paired {addr}."));
            host.set_pairing(None);
            self.pairing = None;
        }
        self.paired = keystore().peers();
        tune_link(host, handle).await;
        let sl = &mut self.slots[idx];
        if sl.addr != Some(addr) {
            sl.selftested = false;
        }
        sl.addr = Some(addr);
        sl.handle = Some(handle);
        sl.since = Some(Instant::now());
        sl.detach_at = None;
        sl.rate_in = 0;
        sl.lat_in = None;
        sl.lat_au = None;
        if let Some(t) = sl.detach.take() {
            t.abort();
        }
        self.router.lock().insert(handle, sl.bridge.clone());
        sl.bridge.attach_link(host.clone(), handle);
        info!("P{}: DualSense {addr} на зв'язку", sl.n);
        ui::event(Kind::Good, format!("P{}: controller {addr} connected.", sl.n));

        // ініціалізація контролера й віртуального пристрою — окремою задачею
        let b = sl.bridge.clone();
        let (rgb, leds) = PLAYER[sl.n - 1];
        let selftest = !sl.selftested && !self.args.no_selftest;
        sl.selftested = true;
        let (busid, port, reg, exe, no_attach, n) =
            (sl.busid.clone(), sl.port.clone(), self.reg.clone(), self.usbip_exe.clone(), self.args.no_attach, sl.n);
        tokio::spawn(async move {
            let got = b.fetch_feature(0x05, Duration::from_millis(300)).await;
            if got.is_none() {
                info!("  P{n}: калібрування (0x05): немає відповіді");
            }
            b.restore_output_player(rgb, leds);
            tokio::time::sleep(Duration::from_millis(300)).await;
            b.apply_audio_state();
            if b.mic_active() {
                b.send_mic_state();
            }
            if selftest {
                b.selftest_haptics().await;
            }
            for rid in &bridge::FEATURES_AT_START[1..] {
                if !b.has_feature(*rid) {
                    b.fetch_feature(*rid, Duration::from_millis(300)).await;
                }
            }
            if no_attach {
                return;
            }
            attach_virtual(&b, &busid, &port, &reg, &exe, n).await;
        });
        self.lines = 0; // заголовок статистики — знову
        self.update_scan(host).await;
    }

    async fn on_disconnect(&mut self, host: &Host, handle: u16, addr: Addr, reason: u8) {
        let Some(sl) = self.slots.iter_mut().find(|s| s.handle == Some(handle)) else { return };
        self.router.lock().remove(&handle);
        sl.bridge.detach_link();
        sl.handle = None;
        sl.since = None;
        sl.detach_at = Some(Instant::now() + DETACH_AFTER);
        ui::event(
            Kind::Info,
            match reason {
                0x08 | 0x22 => format!("P{}: controller out of range or link lost — waiting for it to come back.", sl.n),
                0x13 => format!("P{}: controller turned off.", sl.n),
                0x16 => format!("P{}: controller disconnected.", sl.n),
                _ => format!("P{}: controller disconnected ({}).", sl.n, hci::error_name(reason)),
            },
        );
        info!(
            "P{}: DualSense відключився ({}). Віртуальний пристрій лишається у Windows ще {} с.",
            sl.n,
            hci::error_name(reason),
            DETACH_AFTER.as_secs()
        );
        let (exe, port, n) = (self.usbip_exe.clone(), sl.port.clone(), sl.n);
        sl.detach = Some(tokio::spawn(async move {
            tokio::time::sleep(DETACH_AFTER).await;
            info!("P{n}: геймпад не повернувся — прибираю віртуальний пристрій з Windows");
            ui::event(Kind::Info, format!("P{n}: controller did not come back — removed the virtual controller from Windows."));
            detach(&exe, &port).await;
        }));
        if matches!(reason, 0x08 | 0x22) {
            info!("  {addr}: обрив — 30 с кликатиму сам (короткими спробами, між ними слухаю ефір)");
            self.chase.push_back(Chase { addr, until: Instant::now() + CHASE_FOR });
        }
        self.update_scan(host).await;
    }

    /// Кличемо зниклі контролери по одному (донгл може кликати лише один за раз).
    fn run_pager(&mut self, host: &Host) {
        if self.pager.as_ref().map(|p| !p.is_finished()).unwrap_or(false) || self.pairing.is_some() {
            return;
        }
        self.pager = None;
        let now = Instant::now();
        let online: Vec<Addr> = host.handles().iter().filter_map(|h| host.connection(*h).map(|c| c.0)).collect();
        self.chase.retain(|c| c.until > now && !online.contains(&c.addr));
        let Some(c) = self.chase.pop_front() else { return };
        let (addr, until) = (c.addr, c.until);
        self.chase.push_back(Chase { addr, until }); // по колу, якщо їх кілька
        let h = host.clone();
        self.pager = Some(tokio::spawn(async move {
            // коротко кличемо (донгл у цей час не чує вхідних викликів), довго слухаємо:
            // натиснутий PS майже завжди потрапляє у вікно, коли донгл слухає
            match h.create_connection(addr, CHASE_PAGE).await {
                Ok(handle) => {
                    info!("  {addr}: відгукнувся на виклик");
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
                }
                // пауза: донгл знову слухає ефір, і натиснутий PS проходить одразу
                Err(_) => tokio::time::sleep(CHASE_LISTEN).await,
            }
        }));
    }

    async fn on_inquiry(&mut self, host: &Host, addr: Addr, cod: u32, name: Option<String>) {
        let Some(p) = self.pairing.as_mut() else { return };
        if p.target.is_some() || !ds5::is_dualsense(cod, name.as_deref()) {
            return;
        }
        if self.slots.iter().any(|s| s.handle.is_some() && s.addr == Some(addr)) {
            return;
        }
        p.target = Some(addr);
        host.cancel_inquiry().await;
        host.set_pairing(Some(addr));
        info!("Сполучення: знайдено {addr}, підключаюсь ...");
        ui::event(Kind::Info, format!("Pairing: found {addr}, connecting…"));
        let h = host.clone();
        tokio::spawn(async move {
            let r: Result<()> = async {
                let handle = h.create_connection(addr, Duration::from_secs(15)).await?;
                h.authenticate(handle).await?;
                h.encrypt(handle).await?;
                keys::save_dongle_address(&dongle_file(), h.local_address());
                h.l2cap_connect(handle, PSM_HID_CONTROL).await?;
                h.l2cap_connect(handle, PSM_HID_INTERRUPT).await?;
                Ok(())
            }
            .await;
            if let Err(e) = r {
                warn!("!! Сполучення не вдалося: {e}. Спробуйте ще раз: p");
                ui::event(Kind::Warn, "Pairing failed. Put the controller in pairing mode and try again.");
                h.set_pairing(None);
            }
        });
    }

    /// true — вийти.
    async fn command(&mut self, host: &Host, c: &str) -> bool {
        let mut it = c.split_whitespace();
        match it.next() {
            Some("q") => return true,
            Some("p") => self.start_pairing(host).await,
            Some("l") => {
                info!("Геймпади:");
                for sl in &self.slots {
                    match (sl.addr, sl.handle) {
                        (Some(a), Some(_)) => {
                            let bat = sl
                                .bridge
                                .battery()
                                .map(|(p, ch)| format!(", батарея {p}%{}", if ch { " (заряджається)" } else { "" }))
                                .unwrap_or_default();
                            info!("  P{}: {a} — на зв'язку{bat}", sl.n)
                        }
                        (Some(a), None) => info!("  P{}: {a} — не на зв'язку", sl.n),
                        _ => info!("  P{}: вільний", sl.n),
                    }
                }
                let ks = keystore().peers();
                info!("Сполучені ({}): {}", ks.len(), ks.iter().map(|a| a.to_string()).collect::<Vec<_>>().join(", "));
            }
            Some("f") => {
                let peers = keystore().peers();
                match it.next().and_then(|x| x.parse::<usize>().ok()) {
                    Some(i) if i >= 1 && i <= peers.len() => self.forget(host, peers[i - 1]).await,
                    _ => {
                        info!("Сполучені геймпади — щоб забути, введіть f і номер (напр. f 2):");
                        for (i, a) in peers.iter().enumerate() {
                            info!("  {}: {a}", i + 1);
                        }
                    }
                }
            }
            Some(other) => info!("Невідома команда «{other}». p — сполучити, l — список, f — забути, q — вихід"),
            None => {}
        }
        false
    }

    async fn start_pairing(&mut self, host: &Host) {
        if self.pairing.is_some() {
            info!("Сполучення вже йде ...");
        } else if self.connected() >= SLOTS {
            info!("Уже підключено {SLOTS} геймпади — більше не можна");
            ui::event(Kind::Warn, "All four slots are in use.");
        } else {
            if let Some(pg) = self.pager.take() {
                pg.abort();
            }
            info!("Сполучення: затисніть на новому DualSense Create + PS, поки лайтбар не почне швидко блимати ...");
            match host.start_inquiry(30).await {
                Ok(_) => {
                    ui::event(Kind::Info, "Pairing: hold Create + PS on the controller until the light bar blinks rapidly.");
                    self.pairing = Some(Pairing { until: Instant::now() + PAIR_TIMEOUT, target: None });
                }
                Err(e) => {
                    warn!("!! не вдалося почати пошук: {e}");
                    ui::event(Kind::Warn, "Pairing: the dongle could not start searching.");
                }
            }
        }
        self.publish();
    }

    async fn forget(&mut self, host: &Host, a: Addr) {
        keystore().remove(a);
        self.chase.retain(|c| c.addr != a);
        if let Some(sl) = self.slots.iter_mut().find(|s| s.addr == Some(a)) {
            if let Some(h) = sl.handle {
                host.disconnect(h, 0x13).await;
            }
            sl.addr = None;
        }
        self.paired = keystore().peers();
        info!("Забуто {a}. Щоб знову ним користуватися — сполучіть заново (p).");
        ui::event(Kind::Info, format!("Forgot {a}. Pair it again to use it."));
        self.publish();
    }

    async fn ui_command(&mut self, host: &Host, c: ui::Cmd) {
        match c {
            ui::Cmd::Pair => self.start_pairing(host).await,
            ui::Cmd::CancelPair => {
                if self.pairing.take().is_some() {
                    host.cancel_inquiry().await;
                    host.set_pairing(None);
                    info!("Сполучення скасовано");
                    ui::event(Kind::Info, "Pairing cancelled.");
                }
                self.publish();
            }
            ui::Cmd::Forget(a) => self.forget(host, a).await,
            ui::Cmd::Disconnect(i) => {
                if let Some(h) = self.slots.get(i).and_then(|s| s.handle) {
                    info!("P{}: відключаю за командою з вікна", i + 1);
                    host.disconnect(h, 0x13).await;
                }
            }
            ui::Cmd::ModeSettings => self.apply_mode(),
        }
    }

    /// Перерахувати режим (налаштування змінились або гра з профілю запустилась/закрилась).
    fn apply_mode(&mut self) {
        let (want, by) = mode_for(&current_settings());
        if by != self.mode_by {
            match (&by, &self.mode_by) {
                (Some(exe), _) => {
                    info!("Профіль: запущено {exe} → {}", want.name());
                    if want != self.mode {
                        ui::event(Kind::Info, format!("{exe} started — switching controllers to {}.", want.name()));
                    }
                }
                (None, Some(exe)) => {
                    info!("Профіль: {exe} закрито → {}", want.name());
                    if want != self.mode {
                        ui::event(Kind::Info, format!("{exe} closed — back to {}.", want.name()));
                    }
                }
                (None, None) => {}
            }
            self.mode_by = by;
        }
        if want != self.mode {
            self.mode = want;
            self.set_mode(want);
        }
        self.publish();
    }

    /// DSU-сервер: запустити або зупинити за налаштуванням.
    fn update_dsu(&mut self) {
        let want = ui::shared().map(|s| s.settings.lock().dsu_server).unwrap_or(self.dsu_initial);
        if want && self.dsu.is_none() {
            let bridges: Vec<Arc<Bridge>> = self.slots.iter().map(|s| s.bridge.clone()).collect();
            self.dsu = Some(tokio::spawn(crate::dsu::serve(bridges)));
        } else if !want {
            if let Some(t) = self.dsu.take() {
                t.abort();
                info!("DSU: сервер вимкнено");
            }
        }
    }

    /// Новий режим (DualSense / Xbox 360): Windows має перепідключити віртуальні пристрої,
    /// бо вони тепер інші (інші VID/PID і драйвер).
    fn set_mode(&mut self, p: crate::xbox::Persona) {
        info!("Режим: {}", p.name());
        for sl in &self.slots {
            if sl.bridge.persona() == p {
                continue;
            }
            sl.bridge.set_persona(p);
            let (b, busid, port, reg, exe, n, connected) =
                (sl.bridge.clone(), sl.busid.clone(), sl.port.clone(), self.reg.clone(), self.usbip_exe.clone(), sl.n, sl.handle.is_some());
            let no_attach = self.args.no_attach;
            tokio::spawn(async move {
                if port.lock().is_some() {
                    detach(&exe, &port).await;
                    // нова сесія можлива лише після того, як Windows закрила стару
                    let t0 = Instant::now();
                    while reg.sessions(&busid) > 0 && t0.elapsed() < Duration::from_secs(5) {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
                if connected && !no_attach {
                    attach_virtual(&b, &busid, &port, &reg, &exe, n).await;
                }
            });
        }
    }

    /// Раз на секунду: попередити про розряд (вікно, сповіщення Windows, клацання в геймпаді).
    fn check_batteries(&mut self) {
        let on = ui::shared().map(|s| s.settings.lock().battery_alerts).unwrap_or(true);
        for sl in self.slots.iter_mut() {
            if sl.handle.is_none() {
                continue;
            }
            let Some((pct, charging)) = sl.bridge.battery() else { continue };
            let (state, fire) = battery_alert(sl.bat_alert, pct, charging);
            sl.bat_alert = state;
            if !fire || !on {
                continue;
            }
            let n = sl.n;
            info!("P{n}: низький заряд геймпада — {pct}%");
            ui::event(Kind::Warn, format!("P{n}: controller battery low — {pct}%. Plug it in soon."));
            #[cfg(windows)]
            crate::tray::notify("DS5 Bridge", &format!("P{n}: controller battery low — {pct}%"));
            // у грі на весь екран сповіщень Windows не видно — клацання в руках помітні завжди
            sl.bridge.play_test(bridge::TestSignal::Ticks(if state <= 10 { 3 } else { 2 }));
        }
    }

    /// Профіль з data\live_profile.txt: "buffer=64 jitter=2". Читаємо, коли файл змінився.
    async fn live_profile(&mut self, host: &Host) {
        let p = base_dir().join("data").join("live_profile.txt");
        let Ok(m) = std::fs::metadata(&p).and_then(|m| m.modified()) else { return };
        if self.live_mtime == Some(m) {
            return;
        }
        self.live_mtime = Some(m);
        let Ok(t) = std::fs::read_to_string(&p) else { return };
        let mut buf = None;
        let mut jit = None;
        let mut ready = None;
        let mut qos: Option<u32> = None;
        let mut single: Option<bool> = None;
        let mut spk: Option<String> = None;
        let mut adaptive = false;
        for kv in t.split_whitespace() {
            match kv.split_once('=') {
                Some(("buffer", v)) => buf = v.parse::<u8>().ok(),
                Some(("jitter", v)) => jit = v.parse::<usize>().ok(),
                Some(("send", v)) => ready = Some(v.to_string()),
                Some(("single", v)) => single = Some(v == "1" || v == "on"),
                Some(("spk", v)) => spk = Some(v.to_string()),
                Some(("adaptive", v)) => adaptive = v == "1" || v == "on",
                Some(("qos", v)) => qos = if v == "off" { Some(0) } else { v.parse().ok() },
                _ => {}
            }
        }
        let Some(b) = buf else { return };
        let j = jit.unwrap_or(2).clamp(1, 6);
        let send = ready.unwrap_or_else(|| "timer".into());
        for sl in &self.slots {
            // тестовий профіль задає буфер і кадри вручну; adaptive=1 повертає авто
            sl.bridge.set_adaptive(false);
            sl.bridge.set_profile(b.clamp(8, 128), j);
            sl.bridge.set_send_mode(&send);
        }
        let mode = match send.as_str() {
            "ready" => "щойно готово",
            "lock" => "прив'язка до звуку Windows",
            _ => "таймер",
        };
        info!("Профіль з live_profile.txt: буфер геймпада {b}, запас {j}, відправка: {mode}");
        ui::event(Kind::Info, format!("Test profile: controller buffer {b}, send mode {send}."));
        if let Some(m) = &spk {
            for sl in &self.slots {
                sl.bridge.no_speaker.store(m == "off", std::sync::atomic::Ordering::Relaxed);
                sl.bridge.spk_auto.store(m == "auto", std::sync::atomic::Ordering::Relaxed);
            }
            info!("  звук на динамік: {m}");
        }
        if let Some(on) = single {
            for sl in &self.slots {
                sl.bridge.set_single(on);
            }
            info!("  пакети: {}", if on { "по 1 кадру (0x36, 94/с)" } else { "по 2 кадри (0x39, 47/с)" });
        }
        if adaptive {
            for sl in &self.slots {
                sl.bridge.set_adaptive(true);
            }
            info!("  затримка: адаптивна (40×1 / 64×2 за навантаженням)");
        }
        if let Some(q) = qos {
            for sl in &self.slots {
                if let Some(h) = sl.handle {
                    match host.qos_setup(h, q).await {
                        Ok(()) => info!(
                            "  P{}: QoS {} — чекаю відповідь донгла",
                            sl.n,
                            if q == 0 { "best effort".to_string() } else { format!("опитування ≤ {q} мкс") }
                        ),
                        Err(e) => warn!("  P{}: QoS не прийнято: {e}", sl.n),
                    }
                }
            }
        }
    }

    /// data\live_stats.json раз на секунду: лічильники кожного підключеного слота
    /// (для автотесту `--suite`, який працює окремим процесом).
    fn write_live_stats(&self) {
        let slots: Vec<serde_json::Value> = self
            .slots
            .iter()
            .filter(|sl| sl.handle.is_some())
            .map(|sl| {
                let st: std::collections::BTreeMap<String, u64> =
                    sl.bridge.stats.snapshot().into_iter().map(|(k, v)| (k.to_string(), v)).collect();
                serde_json::json!({
                    "slot": sl.n,
                    "addr": sl.addr.map(|a| a.to_string()),
                    "buffer": sl.bridge.buf_len(),
                    "speaker_packets": sl.bridge.speaker_packets(),
                    "lat_in_ms": sl.lat_in,
                    "lat_audio_ms": sl.lat_au,
                    "stats": st,
                })
            })
            .collect();
        let v = serde_json::json!({ "t": self.t0.elapsed().as_secs_f64(), "slots": slots });
        let dir = base_dir().join("data");
        let tmp = dir.join("live_stats.tmp");
        if std::fs::write(&tmp, v.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join("live_stats.json"));
        }
    }

    /// Стан для вікна (лише якщо щось змінилось).
    fn publish(&self) {
        let Some(sh) = ui::shared() else { return };
        let views: Vec<ui::SlotView> = self
            .slots
            .iter()
            .map(|sl| ui::SlotView {
                addr: sl.addr,
                connected: sl.handle.is_some(),
                since: sl.since,
                usb_port: sl.port.lock().clone(),
                detach_at: if sl.handle.is_none() && sl.detach.as_ref().map(|t| !t.is_finished()).unwrap_or(false) {
                    sl.detach_at
                } else {
                    None
                },
                rate_in: sl.rate_in,
                lat_in: sl.lat_in,
                lat_audio: sl.lat_au,
                stalls: sl.bridge.stats.get("stalls"),
            })
            .collect();
        let pairing = self.pairing.as_ref().map(|p| ui::PairingView { until: p.until, found: p.target });
        let mode = (self.mode.name().to_string(), self.mode_by.clone());
        let changed = {
            let s = sh.status.lock();
            s.slots != views || s.pairing != pairing || s.paired != self.paired || s.mode != mode
        };
        if changed {
            ui::update(|s| {
                s.slots = views;
                s.pairing = pairing;
                s.paired = self.paired.clone();
                s.mode = mode;
            });
        }
    }

    /// Щосекунди: рахує швидкості для вікна й пише рядок статистики в лог — у консолі щосекунди,
    /// у віконному режимі раз на `GUI_STATS_EVERY` с або одразу, якщо щось пішло не так.
    fn print_stats(&mut self, host: &Host) {
        let t = self.t0.elapsed().as_secs_f32();
        self.stats_tick = self.stats_tick.wrapping_add(1);
        for i in 0..self.slots.len() {
            let Some(handle) = self.slots[i].handle else { continue };
            let cur = self.slots[i].bridge.stats.snapshot();
            let prev = &self.slots[i].prev;
            let d = |k: &'static str| cur.get(k).copied().unwrap_or(0).saturating_sub(prev.get(k).copied().unwrap_or(0));
            let trouble = STATS_TROUBLE.iter().any(|&k| d(k) > 0);
            let rate_in = d("bt_in") as u32;
            if !stats_due(self.args.console, self.stats_tick, trouble) {
                let sl = &mut self.slots[i];
                let (lin, lau) = sl.bridge.take_latency();
                sl.rate_in = rate_in;
                sl.lat_in = lin.avg_ms();
                sl.lat_au = lau.avg_ms();
                sl.prev = cur;
                continue;
            }
            if self.lines % 30 == 0 {
                info!(
                    " сек | P | BT інпут/с | USB інпут/с | гра→BT/с | аудіо пак/с | хаптика кадрів/пакетів/с \
                     | черга | ACL | динамік пак/с | мік пак/с | завис | інпут мс | звук мс"
                );
            }
            self.lines += 1;
            let sl = &mut self.slots[i];
            let d = |k: &'static str| cur.get(k).copied().unwrap_or(0).saturating_sub(sl.prev.get(k).copied().unwrap_or(0));
            let (lin, lau) = sl.bridge.take_latency();
            sl.rate_in = d("bt_in") as u32;
            sl.lat_in = lin.avg_ms();
            sl.lat_au = lau.avg_ms();
            info!(
                "{:4.0} | {} | {:10} | {:11} | {:8} | {:11} | {:6} / {:<6}           | {:5} | {:3} | {:13} | {:9} | {:5} | {:8} | {}",
                t, sl.n, d("bt_in"), d("usb_in"), d("bt_out"), d("audio_pkts"), d("h_frames_in"), d("h_sent") + d("spk_sent"),
                sl.bridge.queued_pairs(), host.acl_pending(handle), d("spk_sent"), d("mic_pkts"), d("stalls"),
                lin.show(), lau.show()
            );
            sl.prev = cur;
        }
    }
}

/// Сторож: чи не завис канал до контролерів (донгл перестав підтверджувати пакети).
#[derive(Default)]
struct Watchdog {
    last_completed: u64,
    last_change: Option<Instant>,
    sent_at_change: u64,
    episode: Option<Instant>,
}

impl Watchdog {
    async fn check(&mut self, host: &Host, cx: &Ctx) -> Option<String> {
        let (sent, completed) = host.acl_totals();
        let now = Instant::now();
        let handles: Vec<u16> = cx.slots.iter().filter_map(|s| s.handle).collect();
        let pending: usize = handles.iter().map(|h| host.acl_pending(*h)).sum();
        let last_change = *self.last_change.get_or_insert(now);
        if completed != self.last_completed {
            if self.episode.take().is_some() {
                info!("  [сторож] канал ожив: ACL pending {pending}");
            }
            self.last_completed = completed;
            self.last_change = Some(now);
            self.sent_at_change = sent;
            return None;
        }
        if pending > 0 && now - last_change > Duration::from_millis(500) && sent - self.sent_at_change >= 2 {
            match self.episode {
                None => {
                    self.episode = Some(now);
                    for s in &cx.slots {
                        if s.handle.is_some() {
                            s.bridge.stats.inc("stalls");
                        }
                    }
                    ui::event(Kind::Warn, "Bluetooth link hiccup: the dongle stopped acknowledging packets.");
                    info!(
                        "  [сторож] ACL завис: pending {pending}, {:.1} с без підтверджень; USB OUT {}",
                        (now - last_change).as_secs_f32(),
                        if host.usb_out_busy() { "зайнятий" } else { "вільний" }
                    );
                    for h in &handles {
                        let _ = host.command(hci::OP_FLUSH, &h.to_le_bytes()).await;
                    }
                }
                Some(t) if now - t > Duration::from_secs(3) => {
                    return Some("канал до контролерів не ожив за 3 с".into());
                }
                _ => {}
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_alert_thresholds() {
        assert_eq!(battery_alert(0, 55, false), (0, false));
        assert_eq!(battery_alert(0, 15, false), (20, true), "перший поріг");
        assert_eq!(battery_alert(20, 15, false), (20, false), "двічі не попереджаємо");
        assert_eq!(battery_alert(20, 5, false), (10, true), "другий поріг");
        assert_eq!(battery_alert(10, 5, false), (10, false));
        assert_eq!(battery_alert(10, 5, true), (0, false), "заряджається — скидання");
        assert_eq!(battery_alert(20, 25, false), (20, false), "25 % — ще не скидаємо");
        assert_eq!(battery_alert(20, 35, false), (0, false));
        assert_eq!(battery_alert(0, 5, false), (10, true), "підключили вже розрядженим");
    }

    #[test]
    fn stats_line_schedule() {
        assert!(stats_due(true, 7, false), "у консолі — щосекунди");
        assert!(stats_due(false, 1, false), "у вікні — перший рядок одразу");
        assert!(!stats_due(false, 2, false));
        assert!(stats_due(false, GUI_STATS_EVERY + 1, false));
        assert!(stats_due(false, 2, true), "проблема — пишемо одразу");
    }
}

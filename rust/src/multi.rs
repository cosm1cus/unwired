//! Bridge for several controllers (up to 4): each one is a separate virtual DualSense in Windows.
//!
//! The slot P1–P4 is bound to a controller: after reconnecting it returns to its slot,
//! and the virtual device stays in Windows for another 2 minutes (the game does not "lose" the controller).
//! Commands in the bridge window: p — pair a new one, l — list, f — forget, q — quit.

use super::*;
use crate::ui::{self, Kind};
use std::collections::{HashMap, VecDeque};

const SLOTS: usize = 4;
/// Light bar color and player indicators — as on the PS5.
const PLAYER: [((u8, u8, u8), u8); SLOTS] = [
    ((0, 0, 255), 0x04),
    ((255, 0, 0), 0x0A),
    ((0, 255, 0), 0x15),
    ((255, 0, 255), 0x1B),
];
const DETACH_AFTER: Duration = Duration::from_secs(120);
const PAIR_TIMEOUT: Duration = Duration::from_secs(40);
/// In windowed mode the statistics line goes to the log once per this many seconds (in the console — every second).
const GUI_STATS_EVERY: u32 = 60;
/// Counters whose growth means a problem: such a line is written to the log immediately.
const STATS_TROUBLE: [&str; 4] = ["stalls", "bt_in_bad", "h_bursts_lost", "mic_lost"];

/// Whether to write the statistics line to the log on this tick (a tick is 1 s, counted from 1).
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
    /// the charge threshold already warned about (0 — none yet); see battery_alert
    bat_alert: u8,
}

/// Mode from the settings: the profile of the running game, otherwise the default mode.
/// Without profiles we do not enumerate processes at all.
fn mode_for(st: &ui::Settings) -> (crate::xbox::Persona, Option<String>) {
    let default = crate::xbox::Persona::from_setting(&st.controller_mode);
    if st.profiles.is_empty() {
        return (default, None);
    }
    crate::procs::pick_mode(&st.profiles, &crate::procs::running_exes(), default)
}

/// Current settings (the window keeps them in memory; in the console — from the file).
fn current_settings() -> ui::Settings {
    ui::shared().map(|s| s.settings.lock().clone()).unwrap_or_else(ui::Settings::load)
}

/// Low-battery warning: (new state, whether to warn now). Thresholds 20 % and 10 %,
/// each once; resets when the controller charges or the charge is ≥ 30 % again.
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

/// "Chase" after a link loss: how long we call by ourselves, call duration, listen pause.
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
    /// seconds since start for print_stats
    stats_tick: u32,
    /// how Windows currently sees the controllers and through which running game (profile), if through one
    mode: crate::xbox::Persona,
    mode_by: Option<String>,
    /// DSU server (only when enabled in the settings)
    dsu: Option<tokio::task::JoinHandle<()>>,
    dsu_initial: bool,
    scan: Option<usize>, // how many controllers were connected at the last scan setup
    paired: Vec<Addr>,
    /// data\live_profile.txt: change buffer/headroom on the fly (haptics meter)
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
        Some(exe) => info!("Mode: Windows sees the controllers as {} (profile: {exe} is running)", persona.name()),
        None if persona != crate::xbox::Persona::DualSense => info!("Mode: Windows sees the controllers as {}", persona.name()),
        None => {}
    }
    if let Some(sh) = ui::shared() {
        let _ = sh.bridges.set(slots.iter().map(|s| s.bridge.clone()).collect());
    }
    if slots[0].bridge.has_opus() {
        info!("Opus: {} — the controller's speaker, headphones and mic are enabled", opus::version());
    } else {
        warn!("!! Opus unavailable — only haptics work, no speaker or mic");
    }
    info!(
        "Haptics: {:?}; audio: controller buffer {}, send {}, headroom {} × 10.67 ms, {} frame(s) per packet{}",
        args.resample,
        args.audio_buffer,
        args.send,
        args.jitter,
        if args.single { 1 } else { 2 },
        if args.no_speaker { ", no speaker" } else { "" }
    );

    let reg = usbip::Registry::default();
    if usbip::serve(args.port, reg.clone()).await.is_err() {
        ui::update(|s| {
            s.fatal = Some(format!(
                "Port {} is already in use — Unwired (or another USB/IP server) is probably already running.",
                args.port
            ))
        });
        bail!(
            "Port {} is busy — the bridge seems to be running already (look for the \"Unwired\" window on the taskbar).",
            args.port
        );
    }
    for s in &slots {
        reg.add(&s.busid, s.bridge.clone());
    }
    let usbip_exe = driver::find_usbip();
    ui::update(|s| s.usbip = Some(usbip_exe.is_some()));
    if usbip_exe.is_none() && !args.no_attach {
        ui::update(|s| s.fatal = Some("usbip-win2 is not installed. Install it (tools\\USBip-…exe) and start Unwired again.".into()));
        bail!("usbip.exe not found — install usbip-win2");
    }

    // audio to the controllers: a separate thread with a precise timer
    {
        let bridges: Vec<Arc<Bridge>> = slots.iter().map(|s| s.bridge.clone()).collect();
        std::thread::Builder::new().name("audio".into()).spawn(move || {
            let sleeper = driver::PreciseSleeper::new_for_audio_thread();
            // a panic in sound handling must not disable haptics and the speaker for good
            crate::run_restarting("audio", Duration::from_secs(1), || {
                let mut next = Instant::now();
                loop {
                    // what is needed: timer (default), schedule of the bound bridges, polling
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

    // stop: window closed or Ctrl+C in the console; commands — from the window or the console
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
            info!("Commands (letter + Enter): p — pair a new controller, l — list, f — forget a controller, q — quit\n");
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
        // ---- Bluetooth stack (dongle) ----
        if stack.is_none() {
            if failed_starts >= 3 {
                warn!("!! The dongle failed to start three times in a row. Unplug it for 10 s and plug it back in — the bridge will pick it up by itself.");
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
                    info!("Waiting for DualSense — press the PS button ...");
                }
                Err(StartError::Absent) => {
                    if !absent_logged {
                        info!("Dongle not plugged in — waiting for it to appear ...");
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

        // ---- events ----
        loop {
            tokio::select! {
                _ = stop.changed() => break 'outer,
                r = lost.changed() => if r.is_err() || *lost.borrow() {
                    cx.teardown(&mut stack, "dongle disconnected");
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
                            info!("  P{}: dongle role {}", sl.n, if role == 0 { "CENTRAL" } else { "PERIPHERAL" });
                        }
                    }
                    Some(HostEvent::ConnectFailed { status, .. }) => {
                        // Barrot sometimes "hangs": it accepts calls but cannot get round to accepting them
                        // (CONNECTION_ACCEPT_TIMEOUT over and over). Only restarting the dongle fixes it.
                        if status == 0x10 {
                            accept_timeouts += 1;
                            if accept_timeouts >= 2 && cx.connected() == 0 {
                                cx.teardown(&mut stack, "dongle cannot accept calls — restarting");
                                restarts += 1;
                                continue 'outer;
                            }
                        } else {
                            accept_timeouts = 0;
                        }
                    }
                    Some(HostEvent::HardwareError(c)) => {
                        cx.teardown(&mut stack, &format!("dongle hardware error {c:#04x}"));
                        restarts += 1;
                        continue 'outer;
                    }
                    Some(_) => {}
                    None => {
                        cx.teardown(&mut stack, "dongle disconnected");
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
                            info!("Pairing: no DualSense in pairing mode found (40 s). Try again: p");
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

    // ---- shutdown ----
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
    info!("\nOver the whole run:");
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

/// Attach the slot's virtual device to Windows (usbip attach) if not attached yet.
async fn attach_virtual(b: &Bridge, busid: &str, port: &Arc<Mutex<Option<String>>>, reg: &usbip::Registry, exe: &Option<String>, n: usize) {
    if port.lock().is_some() {
        return;
    }
    let what = b.persona().name();
    if reg.sessions(busid) > 0 {
        info!("  P{n}: Windows is already attached to the virtual device ({busid})");
        *port.lock() = Some("?".into());
        return;
    }
    let Some(exe) = exe else { return };
    let (ok, out) = driver::run_cmd(exe, &["attach", "-r", "127.0.0.1", "-b", busid, "--once", "-t"]).await;
    let p = out.trim().to_string();
    if ok && !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) {
        info!("  P{n}: virtual device ({what}) attached (usbip port {p})");
        let as_what = if what == "DualSense" { "a wired DualSense".to_string() } else { format!("an {what}") };
        ui::event(Kind::Good, format!("P{n}: Windows sees the controller as {as_what} (USB port {p})."));
        *port.lock() = Some(p);
    } else {
        warn!("  P{n}: usbip attach -> error: {out}");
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

    /// While there are no controllers, the dongle listens to the air almost continuously (fast connect).
    /// When there are some — less often (so as not to take the air away), but the next one can still connect.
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
        warn!("!! {why} — restarting the dongle ...");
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
        // this controller's slot, otherwise a free one, otherwise not connected
        let idx = self
            .slots
            .iter()
            .position(|s| s.addr == Some(addr))
            .or_else(|| self.slots.iter().position(|s| s.addr.is_none()))
            .or_else(|| self.slots.iter().position(|s| s.handle.is_none()));
        let Some(idx) = idx else {
            warn!("!! {addr}: {SLOTS} controllers are already connected — more are not supported");
            host.disconnect(handle, 0x13).await;
            return;
        };
        self.chase.retain(|c| c.addr != addr);
        if self.pairing.as_ref().map(|p| p.target == Some(addr)).unwrap_or(false) {
            info!("Pairing finished: {addr}");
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
        info!("P{}: DualSense {addr} connected", sl.n);
        ui::event(Kind::Good, format!("P{}: controller {addr} connected.", sl.n));

        // controller and virtual device initialization — as a separate task
        let b = sl.bridge.clone();
        let (rgb, leds) = PLAYER[sl.n - 1];
        let selftest = !sl.selftested && !self.args.no_selftest;
        sl.selftested = true;
        let (busid, port, reg, exe, no_attach, n) =
            (sl.busid.clone(), sl.port.clone(), self.reg.clone(), self.usbip_exe.clone(), self.args.no_attach, sl.n);
        tokio::spawn(async move {
            let got = b.fetch_feature(0x05, Duration::from_millis(300)).await;
            if got.is_none() {
                info!("  P{n}: calibration (0x05): no response");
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
        self.lines = 0; // statistics header — again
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
            "P{}: DualSense disconnected ({}). The virtual device stays in Windows for another {} s.",
            sl.n,
            hci::error_name(reason),
            DETACH_AFTER.as_secs()
        );
        let (exe, port, n) = (self.usbip_exe.clone(), sl.port.clone(), sl.n);
        sl.detach = Some(tokio::spawn(async move {
            tokio::time::sleep(DETACH_AFTER).await;
            info!("P{n}: controller did not come back — removing the virtual device from Windows");
            ui::event(Kind::Info, format!("P{n}: controller did not come back — removed the virtual controller from Windows."));
            detach(&exe, &port).await;
        }));
        if matches!(reason, 0x08 | 0x22) {
            info!("  {addr}: link lost — I will call it myself for 30 s (short attempts, listening to the air in between)");
            self.chase.push_back(Chase { addr, until: Instant::now() + CHASE_FOR });
        }
        self.update_scan(host).await;
    }

    /// Call the lost controllers one at a time (the dongle can call only one at a time).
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
        self.chase.push_back(Chase { addr, until }); // round-robin if there are several
        let h = host.clone();
        self.pager = Some(tokio::spawn(async move {
            // call briefly (the dongle cannot hear incoming calls meanwhile), listen long:
            // a pressed PS almost always lands in the window while the dongle is listening
            match h.create_connection(addr, CHASE_PAGE).await {
                Ok(handle) => {
                    info!("  {addr}: answered the call");
                    let r: Result<()> = async {
                        h.authenticate(handle).await?;
                        h.encrypt(handle).await?;
                        h.l2cap_connect(handle, PSM_HID_CONTROL).await?;
                        h.l2cap_connect(handle, PSM_HID_INTERRUPT).await?;
                        Ok(())
                    }
                    .await;
                    if let Err(e) = r {
                        info!("  !! after the call: {e}");
                        h.disconnect(handle, 0x13).await;
                    }
                }
                // pause: the dongle listens to the air again, and a pressed PS gets through right away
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
        info!("Pairing: found {addr}, connecting ...");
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
                warn!("!! Pairing failed: {e}. Try again: p");
                ui::event(Kind::Warn, "Pairing failed. Put the controller in pairing mode and try again.");
                h.set_pairing(None);
            }
        });
    }

    /// true — quit.
    async fn command(&mut self, host: &Host, c: &str) -> bool {
        let mut it = c.split_whitespace();
        match it.next() {
            Some("q") => return true,
            Some("p") => self.start_pairing(host).await,
            Some("l") => {
                info!("Controllers:");
                for sl in &self.slots {
                    match (sl.addr, sl.handle) {
                        (Some(a), Some(_)) => {
                            let bat = sl
                                .bridge
                                .battery()
                                .map(|(p, ch)| format!(", battery {p}%{}", if ch { " (charging)" } else { "" }))
                                .unwrap_or_default();
                            info!("  P{}: {a} — connected{bat}", sl.n)
                        }
                        (Some(a), None) => info!("  P{}: {a} — not connected", sl.n),
                        _ => info!("  P{}: free", sl.n),
                    }
                }
                let ks = keystore().peers();
                info!("Paired ({}): {}", ks.len(), ks.iter().map(|a| a.to_string()).collect::<Vec<_>>().join(", "));
            }
            Some("f") => {
                let peers = keystore().peers();
                match it.next().and_then(|x| x.parse::<usize>().ok()) {
                    Some(i) if i >= 1 && i <= peers.len() => self.forget(host, peers[i - 1]).await,
                    _ => {
                        info!("Paired controllers — to forget one, enter f and its number (e.g. f 2):");
                        for (i, a) in peers.iter().enumerate() {
                            info!("  {}: {a}", i + 1);
                        }
                    }
                }
            }
            Some(other) => info!("Unknown command «{other}». p — pair, l — list, f — forget, q — quit"),
            None => {}
        }
        false
    }

    async fn start_pairing(&mut self, host: &Host) {
        if self.pairing.is_some() {
            info!("Pairing is already in progress ...");
        } else if self.connected() >= SLOTS {
            info!("{SLOTS} controllers are already connected — no more allowed");
            ui::event(Kind::Warn, "All four slots are in use.");
        } else {
            if let Some(pg) = self.pager.take() {
                pg.abort();
            }
            info!("Pairing: hold Create + PS on the new DualSense until the light bar blinks fast ...");
            match host.start_inquiry(30).await {
                Ok(_) => {
                    ui::event(Kind::Info, "Pairing: hold Create + PS on the controller until the light bar blinks rapidly.");
                    self.pairing = Some(Pairing { until: Instant::now() + PAIR_TIMEOUT, target: None });
                }
                Err(e) => {
                    warn!("!! could not start the search: {e}");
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
        info!("Forgotten {a}. To use it again — pair again (p).");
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
                    info!("Pairing cancelled");
                    ui::event(Kind::Info, "Pairing cancelled.");
                }
                self.publish();
            }
            ui::Cmd::Forget(a) => self.forget(host, a).await,
            ui::Cmd::Disconnect(i) => {
                if let Some(h) = self.slots.get(i).and_then(|s| s.handle) {
                    info!("P{}: disconnecting on a command from the window", i + 1);
                    host.disconnect(h, 0x13).await;
                }
            }
            ui::Cmd::ModeSettings => self.apply_mode(),
        }
    }

    /// Recompute the mode (settings changed or a profile game started/closed).
    fn apply_mode(&mut self) {
        let (want, by) = mode_for(&current_settings());
        if by != self.mode_by {
            match (&by, &self.mode_by) {
                (Some(exe), _) => {
                    info!("Profile: {exe} started → {}", want.name());
                    if want != self.mode {
                        ui::event(Kind::Info, format!("{exe} started — switching controllers to {}.", want.name()));
                    }
                }
                (None, Some(exe)) => {
                    info!("Profile: {exe} closed → {}", want.name());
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

    /// DSU server: start or stop per the setting.
    fn update_dsu(&mut self) {
        let want = ui::shared().map(|s| s.settings.lock().dsu_server).unwrap_or(self.dsu_initial);
        if want && self.dsu.is_none() {
            let bridges: Vec<Arc<Bridge>> = self.slots.iter().map(|s| s.bridge.clone()).collect();
            self.dsu = Some(tokio::spawn(crate::dsu::serve(bridges)));
        } else if !want {
            if let Some(t) = self.dsu.take() {
                t.abort();
                info!("DSU: server disabled");
            }
        }
    }

    /// New mode (DualSense / Xbox 360): Windows has to reconnect the virtual devices,
    /// because they are different now (different VID/PID and driver).
    fn set_mode(&mut self, p: crate::xbox::Persona) {
        info!("Mode: {}", p.name());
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
                    // a new session is possible only after Windows has closed the old one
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

    /// Once a second: warn about low battery (window, Windows notification, click in the controller).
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
            info!("P{n}: low controller battery — {pct}%");
            ui::event(Kind::Warn, format!("P{n}: controller battery low — {pct}%. Plug it in soon."));
            #[cfg(windows)]
            crate::tray::notify("Unwired", &format!("P{n}: controller battery low — {pct}%"));
            // a full-screen game hides Windows notifications — a click in the hands is always noticeable
            sl.bridge.play_test(bridge::TestSignal::Ticks(if state <= 10 { 3 } else { 2 }));
        }
    }

    /// Profile from data\live_profile.txt: "buffer=64 jitter=2". Read when the file changes.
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
            // the test profile sets the buffer and frames by hand; adaptive=1 brings back auto
            sl.bridge.set_adaptive(false);
            sl.bridge.set_profile(b.clamp(8, 128), j);
            sl.bridge.set_send_mode(&send);
        }
        let mode = match send.as_str() {
            "ready" => "as soon as ready",
            "lock" => "tied to Windows audio",
            _ => "timer",
        };
        info!("Profile from live_profile.txt: controller buffer {b}, headroom {j}, send: {mode}");
        ui::event(Kind::Info, format!("Test profile: controller buffer {b}, send mode {send}."));
        if let Some(m) = &spk {
            for sl in &self.slots {
                sl.bridge.no_speaker.store(m == "off", std::sync::atomic::Ordering::Relaxed);
                sl.bridge.spk_auto.store(m == "auto", std::sync::atomic::Ordering::Relaxed);
            }
            info!("  audio to the speaker: {m}");
        }
        if let Some(on) = single {
            for sl in &self.slots {
                sl.bridge.set_single(on);
            }
            info!("  packets: {}", if on { "1 frame each (0x36, 94/s)" } else { "2 frames each (0x39, 47/s)" });
        }
        if adaptive {
            for sl in &self.slots {
                sl.bridge.set_adaptive(true);
            }
            info!("  latency: adaptive (40×1 / 64×2 depending on load)");
        }
        if let Some(q) = qos {
            for sl in &self.slots {
                if let Some(h) = sl.handle {
                    match host.qos_setup(h, q).await {
                        Ok(()) => info!(
                            "  P{}: QoS {} — waiting for the dongle's response",
                            sl.n,
                            if q == 0 { "best effort".to_string() } else { format!("polling ≤ {q} µs") }
                        ),
                        Err(e) => warn!("  P{}: QoS not accepted: {e}", sl.n),
                    }
                }
            }
        }
    }

    /// data\live_stats.json once a second: counters of each connected slot
    /// (for the `--suite` autotest, which runs as a separate process).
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

    /// State for the window (only if something changed).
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

    /// Every second: computes rates for the window and writes the statistics line to the log — every second in the console,
    /// in windowed mode once per `GUI_STATS_EVERY` s or immediately if something went wrong.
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
                    " sec | P | BT input/s | USB input/s | game→BT/s | audio pkt/s | haptics frames/packets/s \
                     | queue | ACL | speaker pkt/s | mic pkt/s | hang | input ms | audio ms"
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

/// Watchdog: checks whether the channel to the controllers has hung (the dongle stopped acknowledging packets).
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
                info!("  [watchdog] channel came back: ACL pending {pending}");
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
                        "  [watchdog] ACL hung: pending {pending}, {:.1} s without acknowledgements; USB OUT {}",
                        (now - last_change).as_secs_f32(),
                        if host.usb_out_busy() { "busy" } else { "free" }
                    );
                    for h in &handles {
                        let _ = host.command(hci::OP_FLUSH, &h.to_le_bytes()).await;
                    }
                }
                Some(t) if now - t > Duration::from_secs(3) => {
                    return Some("channel to the controllers did not come back within 3 s".into());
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
        assert_eq!(battery_alert(0, 15, false), (20, true), "first threshold");
        assert_eq!(battery_alert(20, 15, false), (20, false), "no second warning");
        assert_eq!(battery_alert(20, 5, false), (10, true), "second threshold");
        assert_eq!(battery_alert(10, 5, false), (10, false));
        assert_eq!(battery_alert(10, 5, true), (0, false), "charging — reset");
        assert_eq!(battery_alert(20, 25, false), (20, false), "25 % — not reset yet");
        assert_eq!(battery_alert(20, 35, false), (0, false));
        assert_eq!(battery_alert(0, 5, false), (10, true), "connected already discharged");
    }

    #[test]
    fn stats_line_schedule() {
        assert!(stats_due(true, 7, false), "in the console — every second");
        assert!(stats_due(false, 1, false), "in the window — first line immediately");
        assert!(!stats_due(false, 2, false));
        assert!(stats_due(false, GUI_STATS_EVERY + 1, false));
        assert!(stats_due(false, 2, true), "problem — write immediately");
    }
}

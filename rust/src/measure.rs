//! Haptics meter: plays test signals to the "DualSense" audio device in Windows and records
//! the controller's accelerometer (HID). The Windows path is the same for the cable and the bridge, so recordings
//! can be compared directly.
//!
//!   unwired.exe --measure usb       controller over cable, bridge off
//!   unwired.exe --measure bt        through the bridge (cable unplugged)
//!   unwired.exe --record-game 30    record the game's haptics over cable (loopback) → logs\measure\game.wav
//!
//! Result: logs\measure\<label>\{imu.csv, play.csv, segments.csv, info.txt}

use anyhow::{bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SR: f32 = 48_000.0;

fn out_dir() -> PathBuf {
    crate::base_dir().join("logs").join("measure")
}

/// Test sequence: (frames [spkL, spkR, hapL, hapR] in -1..1, segments).
struct Seq {
    frames: Vec<[f32; 4]>,
    segs: Vec<(usize, usize, String)>,
}

impl Seq {
    fn silence(&mut self, sec: f32) {
        self.frames.extend(std::iter::repeat_n([0.0; 4], (sec * SR) as usize));
    }
    /// Append a signal (haptic channels only) and remember the segment.
    fn add(&mut self, name: String, l: bool, r: bool, sig: impl IntoIterator<Item = f32>) {
        let a = self.frames.len();
        for v in sig {
            self.frames.push([0.0, 0.0, if l { v } else { 0.0 }, if r { v } else { 0.0 }]);
        }
        self.segs.push((a, self.frames.len(), name));
    }
}

fn db(x: f32) -> f32 {
    10f32.powf(x / 20.0)
}

/// Click: 2 sine periods with a Hann window.
fn click(f: f32, amp: f32) -> Vec<f32> {
    let n = (2.0 / f * SR) as usize;
    (0..n)
        .map(|i| {
            let w = 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos();
            amp * w * (2.0 * std::f32::consts::PI * f * i as f32 / SR).sin()
        })
        .collect()
}

/// Tone burst with smooth edges (10 ms).
fn burst(f: f32, amp: f32, sec: f32) -> Vec<f32> {
    let n = (sec * SR) as usize;
    let fade = (0.010 * SR) as usize;
    (0..n)
        .map(|i| {
            let e = (i.min(n - 1 - i) as f32 / fade as f32).min(1.0);
            amp * e * (2.0 * std::f32::consts::PI * f * i as f32 / SR).sin()
        })
        .collect()
}

/// Decaying "tick" like in the menu: 8 ms attack/decay, carrier f.
fn tick(f: f32, amp: f32) -> Vec<f32> {
    let n = (0.040 * SR) as usize;
    (0..n)
        .map(|i| {
            let t = i as f32 / SR;
            amp * (-t / 0.008).exp() * (2.0 * std::f32::consts::PI * f * t).sin()
        })
        .collect()
}

fn noise(amp: f32, sec: f32, seed: &mut u32) -> Vec<f32> {
    (0..(sec * SR) as usize)
        .map(|_| {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 17;
            *seed ^= *seed << 5;
            amp * ((*seed as f32 / u32::MAX as f32) * 2.0 - 1.0)
        })
        .collect()
}

fn build_sequence(game: Option<Vec<[f32; 4]>>) -> Seq {
    let mut s = Seq { frames: Vec::new(), segs: Vec::new() };
    s.silence(2.0);
    // sync pulse
    s.add("sync".into(), true, true, click(150.0, 0.9));
    s.silence(1.5);

    // 1) 150 Hz clicks from 0 to -54 dB: where quiet details get lost
    for d in (0..=54).step_by(6) {
        for k in 0..5 {
            s.add(format!("click150 -{d}dB #{k}"), true, true, click(150.0, 0.9 * db(-(d as f32))));
            s.silence(0.35);
        }
        s.silence(0.3);
    }
    // 2) menu ticks on different carriers
    for f in [80.0, 150.0, 250.0, 400.0, 700.0] {
        for k in 0..4 {
            s.add(format!("tick{f} #{k}"), true, true, tick(f, 0.8));
            s.silence(0.35);
        }
    }
    s.silence(0.5);
    // 3) tone bursts: frequency response
    for f in [30.0, 50.0, 80.0, 120.0, 160.0, 200.0, 250.0, 320.0, 400.0, 500.0, 650.0, 800.0, 1000.0, 1300.0] {
        s.add(format!("tone{f}"), true, true, burst(f, db(-12.0), 0.35));
        s.silence(0.45);
    }
    // 4) sharp pulses (1 ms rectangle)
    for k in 0..5 {
        s.add(format!("pulse1ms #{k}"), true, true, std::iter::repeat_n(0.9, 48));
        s.silence(0.4);
    }
    // 5) left / right
    for (name, l, r) in [("left", true, false), ("right", false, true)] {
        for k in 0..3 {
            s.add(format!("{name} #{k}"), l, r, burst(160.0, db(-6.0), 0.12));
            s.silence(0.3);
        }
    }
    // 6) quiet "texture" (noise): -30 / -40 / -50 dB
    let mut seed = 0x1234_5678u32;
    for d in [30, 40, 50] {
        s.add(format!("noise -{d}dB"), true, true, noise(db(-(d as f32)), 1.0, &mut seed));
        s.silence(0.5);
    }
    // 7) loss test: 120 identical 150 Hz ticks (-6 dB) every 0.2 s, measure the fraction that vanish
    for k in 0..120 {
        s.add(format!("loss #{k}"), true, true, tick(150.0, 0.5));
        s.silence(0.2 - 0.040);
    }
    s.silence(0.5);
    // 8) game excerpt
    if let Some(g) = game {
        s.silence(0.5);
        let a = s.frames.len();
        s.frames.extend(g.into_iter().map(|f| [0.0, 0.0, f[2], f[3]]));
        s.segs.push((a, s.frames.len(), "game".into()));
    }
    s.silence(1.5);
    s
}

/// Mic for the measurement: by part of the name (`--mic ...`), otherwise the Windows default mic,
/// but not the DualSense (it is processed differently over cable and BT, and over BT it loads the radio).
fn find_input(want: Option<&str>) -> Option<cpal::Device> {
    let host = cpal::default_host();
    let all: Vec<cpal::Device> = host.input_devices().ok()?.collect();
    println!("  Microphones in Windows:");
    for d in &all {
        println!("    - {d}");
    }
    // default is the USB headset (our measurement mic), but not the DualSense
    let w = want.unwrap_or("usb headset").to_lowercase();
    if let Some(i) = all
        .iter()
        .position(|d| { let n = d.to_string(); n.to_lowercase().contains(&w) && !n.contains("DualSense") })
    {
        return Some(all.into_iter().nth(i).unwrap());
    }
    if want.is_some() {
        return None;
    }
    println!("  !! 'USB Headset' not found, using the Windows default mic");
    if let Some(d) = host.default_input_device() {
        if !d.to_string().contains("DualSense") {
            return Some(d);
        }
    }
    all.into_iter().find(|d| !d.to_string().contains("DualSense"))
}

/// Controller mic: all samples + when each callback arrived (for time alignment).
struct Mic {
    stream: cpal::Stream,
    data: Arc<Mutex<Vec<f32>>>,
    times: Arc<Mutex<Vec<(u64, u64)>>>,
    ch: usize,
    rate: u32,
    name: String,
}

impl Mic {
    fn start(t0: Instant, want: Option<&str>) -> Result<Mic> {
        let dev = find_input(want).context("mic not found")?;
        let cfg = dev.default_input_config()?;
        let ch = cfg.channels() as usize;
        let rate = cfg.sample_rate();
        let data = Arc::new(Mutex::new(Vec::with_capacity(rate as usize * ch * 120)));
        let times = Arc::new(Mutex::new(Vec::new()));
        let (d2, t2) = (data.clone(), times.clone());
        let stream = dev.build_input_stream::<f32, _, _>(
            cfg.config(),
            move |x: &[f32], _| {
                let now = t0.elapsed().as_micros() as u64;
                let mut d = d2.lock();
                t2.lock().push((now, (d.len() / ch) as u64));
                d.extend_from_slice(x);
            },
            |e| println!("  !! mic: {e}"),
            None,
        )?;
        stream.play()?;
        Ok(Mic { stream, data, times, ch, rate, name: dev.to_string() })
    }

    fn finish(self, dir: &Path) -> Result<usize> {
        drop(self.stream);
        let d = self.data.lock();
        write_wav(&dir.join("mic.wav"), self.ch, self.rate, &d)?;
        let mut f = std::io::BufWriter::new(std::fs::File::create(dir.join("mic_times.csv"))?);
        writeln!(f, "host_us,frame")?;
        for (t, n) in self.times.lock().iter() {
            writeln!(f, "{t},{n}")?;
        }
        Ok(d.len() / self.ch)
    }
}

fn write_wav(p: &Path, ch: usize, rate: u32, x: &[f32]) -> Result<()> {
    let mut f = std::io::BufWriter::new(std::fs::File::create(p)?);
    let data_len = (x.len() * 2) as u32;
    f.write_all(b"RIFF")?;
    f.write_all(&(36 + data_len).to_le_bytes())?;
    f.write_all(b"WAVEfmt ")?;
    f.write_all(&16u32.to_le_bytes())?;
    f.write_all(&1u16.to_le_bytes())?;
    f.write_all(&(ch as u16).to_le_bytes())?;
    f.write_all(&rate.to_le_bytes())?;
    f.write_all(&(rate * ch as u32 * 2).to_le_bytes())?;
    f.write_all(&((ch * 2) as u16).to_le_bytes())?;
    f.write_all(&16u16.to_le_bytes())?;
    f.write_all(b"data")?;
    f.write_all(&data_len.to_le_bytes())?;
    for v in x {
        f.write_all(&((v.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes())?;
    }
    Ok(())
}

fn find_output() -> Result<cpal::Device> {
    let host = cpal::default_host();
    let mut names = Vec::new();
    for d in host.output_devices()? {
        let n = d.to_string();
        if n.contains("DualSense") {
            return Ok(d);
        }
        names.push(n);
    }
    bail!("DualSense audio device not found. Available: {}", names.join(" | "))
}

/// Reads the DualSense HID input (USB format 0x01) in the background.
struct Imu {
    stop: Arc<AtomicBool>,
    rows: Arc<Mutex<Vec<(u64, [u8; 64])>>>,
    th: Option<std::thread::JoinHandle<()>>,
    name: String,
}

impl Imu {
    fn start(t0: Instant) -> Result<Imu> {
        let api = hidapi::HidApi::new().context("HID")?;
        let found: Vec<_> = api
            .device_list()
            .filter(|d| d.vendor_id() == 0x054C && matches!(d.product_id(), 0x0CE6 | 0x0DF2))
            .collect();
        if found.is_empty() {
            bail!("DualSense HID not found (connect the cable or start the bridge)");
        }
        if found.len() > 1 {
            println!("  Warning: found {} DualSense HID devices, using the first. Better to leave only one.", found.len());
        }
        let info = found[0];
        let name = format!(
            "{} {} ({:04x}:{:04x})",
            info.manufacturer_string().unwrap_or(""),
            info.product_string().unwrap_or(""),
            info.vendor_id(),
            info.product_id()
        );
        let dev = info.open_device(&api).context("open DualSense HID")?;
        let stop = Arc::new(AtomicBool::new(false));
        let rows = Arc::new(Mutex::new(Vec::with_capacity(200_000)));
        let (s2, r2) = (stop.clone(), rows.clone());
        let th = std::thread::spawn(move || {
            crate::driver::tune_process();
            let mut buf = [0u8; 128];
            while !s2.load(Ordering::Relaxed) {
                match dev.read_timeout(&mut buf, 50) {
                    Ok(n) if n >= 64 && buf[0] == 0x01 => {
                        let t = t0.elapsed().as_micros() as u64;
                        let mut r = [0u8; 64];
                        r.copy_from_slice(&buf[..64]);
                        r2.lock().push((t, r));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        println!("  !! HID: {e}");
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        });
        Ok(Imu { stop, rows, th: Some(th), name })
    }

    fn finish(mut self) -> Vec<(u64, [u8; 64])> {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.th.take() {
            let _ = t.join();
        }
        std::mem::take(&mut self.rows.lock())
    }
}

fn read_wav4(p: &Path) -> Result<Vec<[f32; 4]>> {
    let b = std::fs::read(p)?;
    if b.len() < 44 || &b[0..4] != b"RIFF" {
        bail!("not a WAV");
    }
    // look for fmt and data
    let mut i = 12;
    let (mut ch, mut bits, mut data) = (0u16, 0u16, None);
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let len = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        if id == b"fmt " {
            ch = u16::from_le_bytes([b[i + 10], b[i + 11]]);
            bits = u16::from_le_bytes([b[i + 22], b[i + 23]]);
        } else if id == b"data" {
            data = Some(&b[i + 8..(i + 8 + len).min(b.len())]);
        }
        i += 8 + len + (len & 1);
    }
    let d = data.context("no data chunk")?;
    if ch != 4 || bits != 16 {
        bail!("expected 4 channels, 16 bit; got {ch} × {bits}");
    }
    Ok(d.chunks_exact(8)
        .map(|f| {
            let s = |k: usize| i16::from_le_bytes([f[2 * k], f[2 * k + 1]]) as f32 / 32768.0;
            [s(0), s(1), s(2), s(3)]
        })
        .collect())
}

pub fn run(label: &str, mic_want: Option<&str>) -> Result<()> {
    let dir = out_dir().join(label);
    std::fs::create_dir_all(&dir)?;
    println!("Haptics measurement '{label}'");
    println!("  Put the controller on the mat buttons up, with the PC mic right next to the left grip,");
    println!("  the same in both runs. Don't touch it until the end (~1.5 min), keep the room quiet.");
    println!("  The 'DualSense' volume in Windows must be 100%, as must the haptics strength in the bridge.\n");

    let dev = find_output()?;
    let cfg = dev.default_output_config()?;
    let ch = cfg.channels() as usize;
    let rate = cfg.sample_rate();
    println!("  Audio: {dev} — {ch} channels, {rate} Hz, {:?}", cfg.sample_format());
    if ch != 4 || rate != 48_000 {
        bail!("expected 4 channels, 48 kHz (like the DualSense); got {ch} × {rate}");
    }
    let game_path = out_dir().join("game.wav");
    let game = if game_path.exists() {
        match read_wav4(&game_path) {
            Ok(g) => {
                println!("  + game excerpt: {} s", g.len() as f32 / SR);
                Some(g)
            }
            Err(e) => {
                println!("  !! game.wav: {e}, skipping");
                None
            }
        }
    } else {
        None
    };
    let seq = build_sequence(game);
    let total = seq.frames.len();
    println!("  Duration: {:.0} s\n", total as f32 / SR);

    let t0 = Instant::now();
    let imu = Imu::start(t0)?;
    println!("  HID: {}", imu.name);
    let mic = match Mic::start(t0, mic_want) {
        Ok(m) => {
            println!("  Recording from mic: {} — {} ch, {} Hz", m.name, m.ch, m.rate);
            Some(m)
        }
        Err(e) => {
            println!("  !! {e}, recording the accelerometer only");
            None
        }
    };
    std::thread::sleep(Duration::from_millis(500));

    let frames = Arc::new(seq.frames);
    let pos = Arc::new(AtomicU64::new(0));
    let play_log: Arc<Mutex<Vec<(u64, u64, u64)>>> = Arc::new(Mutex::new(Vec::new()));
    let (f2, p2, l2) = (frames.clone(), pos.clone(), play_log.clone());
    let stream = dev.build_output_stream::<f32, _, _>(
        cfg.config(),
        move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
            let now = t0.elapsed().as_micros() as u64;
            let ts = info.timestamp();
            let lat = ts.playback.saturating_duration_since(ts.callback).as_micros() as u64;
            let p = p2.load(Ordering::Relaxed) as usize;
            l2.lock().push((now, p as u64, lat));
            let mut k = p;
            for fr in data.chunks_exact_mut(4) {
                let s = f2.get(k).copied().unwrap_or([0.0; 4]);
                fr.copy_from_slice(&s);
                k += 1;
            }
            p2.store(k as u64, Ordering::Relaxed);
        },
        |e| println!("  !! audio: {e}"),
        None,
    )?;
    stream.play()?;
    let mut last = 0;
    loop {
        let p = pos.load(Ordering::Relaxed) as usize;
        if p >= total {
            break;
        }
        let sec = p / 48_000;
        if sec / 5 != last {
            last = sec / 5;
            print!("\r  {:>3} / {:.0} s ", sec, total as f32 / SR);
            let _ = std::io::stdout().flush();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(800));
    drop(stream);
    let rows = imu.finish();
    let mic_info = match mic {
        Some(m) => {
            let name = m.name.clone();
            let n = m.finish(&dir)?;
            println!("  Mic: {:.1} s", n as f32 / SR);
            format!("{name}, {n} frames")
        }
        None => "none".into(),
    };
    println!("\r  Done: {} input reports in {:.1} s", rows.len(), t0.elapsed().as_secs_f32());

    // write out
    let mut f = std::io::BufWriter::new(std::fs::File::create(dir.join("imu.csv"))?);
    writeln!(f, "host_us,sensor_ts,seq,gx,gy,gz,ax,ay,az")?;
    for (t, r) in &rows {
        let i16_at = |i: usize| i16::from_le_bytes([r[i], r[i + 1]]);
        let ts = u32::from_le_bytes([r[28], r[29], r[30], r[31]]);
        writeln!(
            f,
            "{t},{ts},{},{},{},{},{},{},{}",
            r[7],
            i16_at(16),
            i16_at(18),
            i16_at(20),
            i16_at(22),
            i16_at(24),
            i16_at(26)
        )?;
    }
    drop(f);
    let mut f = std::io::BufWriter::new(std::fs::File::create(dir.join("play.csv"))?);
    writeln!(f, "host_us,frame,est_latency_us")?;
    for (t, p, l) in play_log.lock().iter() {
        writeln!(f, "{t},{p},{l}")?;
    }
    drop(f);
    let mut f = std::io::BufWriter::new(std::fs::File::create(dir.join("segments.csv"))?);
    writeln!(f, "start_frame,end_frame,name")?;
    for (a, b, n) in &seq.segs {
        writeln!(f, "{a},{b},{n}")?;
    }
    drop(f);
    std::fs::write(
        dir.join("info.txt"),
        format!(
            "label={label}\naudio={dev}\nhid={}\nreports={}\nmic={mic_info}\n",
            imu_name_hint(&rows),
            rows.len()
        ),
    )?;
    println!("  Saved to {}", dir.display());
    Ok(())
}

fn imu_name_hint(rows: &[(u64, [u8; 64])]) -> String {
    if rows.len() < 2 {
        return "?".into();
    }
    let dur = (rows[rows.len() - 1].0 - rows[0].0) as f64 / 1e6;
    format!("{:.0} reports/s", rows.len() as f64 / dur)
}

/// Record what the game sends to the DualSense (WASAPI loopback) into logs\measure\game.wav.
pub fn record_game(sec: u64) -> Result<()> {
    let dev = find_output()?;
    let cfg = dev.default_output_config()?;
    let ch = cfg.channels() as usize;
    if ch != 4 || cfg.sample_rate() != 48_000 {
        bail!("expected 4 channels, 48 kHz; got {ch} × {}", cfg.sample_rate());
    }
    println!("Recording the game's haptics from '{dev}' ({sec} s). Play / click through menus; recording starts at the first signal.");
    let buf: Arc<Mutex<Vec<[f32; 4]>>> = Arc::new(Mutex::new(Vec::new()));
    let started = Arc::new(AtomicBool::new(false));
    let (b2, s2) = (buf.clone(), started.clone());
    let stream = dev.build_input_stream::<f32, _, _>(
        cfg.config(),
        move |data: &[f32], _| {
            let mut b = b2.lock();
            for fr in data.chunks_exact(4) {
                if !s2.load(Ordering::Relaxed) {
                    if fr[2].abs() + fr[3].abs() < 1e-4 {
                        continue;
                    }
                    s2.store(true, Ordering::Relaxed);
                }
                b.push([fr[0], fr[1], fr[2], fr[3]]);
            }
        },
        |e| println!("  !! audio: {e}"),
        None,
    )?;
    stream.play()?;
    while buf.lock().len() < sec as usize * 48_000 {
        std::thread::sleep(Duration::from_millis(200));
        let n = buf.lock().len();
        print!("\r  {:.1} / {sec} s ", n as f32 / SR);
        let _ = std::io::stdout().flush();
    }
    drop(stream);
    let b = buf.lock();
    let dir = out_dir();
    std::fs::create_dir_all(&dir)?;
    let p = dir.join("game.wav");
    let flat: Vec<f32> = b.iter().flatten().copied().collect();
    write_wav(&p, 4, 48_000, &flat)?;
    println!("\n  Saved {} ({:.1} s)", p.display(), b.len() as f32 / SR);
    Ok(())
}

/// Several measurements in a row with different controller buffers. The bridge must be running and connected:
/// it picks up the profile from data\live_profile.txt without a restart.
pub fn sweep() -> Result<()> {
    let profiles: [(&str, u8, &str); 5] =
        [("l48", 48, "lock"), ("l56", 56, "lock"), ("l64", 64, "lock"), ("t48", 48, "timer"), ("l56b", 56, "lock")];
    let f = crate::base_dir().join("data").join("live_profile.txt");
    println!("Measurement series: {} profiles of ~1.7 min each. The bridge must be running and the controller connected.\n", profiles.len());
    for (i, (name, buf, send)) in profiles.iter().enumerate() {
        println!("=== {}/{}: controller buffer {buf}, send {send} ===", i + 1, profiles.len());
        std::fs::write(&f, format!("buffer={buf} jitter=2 send={send}\n"))?;
        std::thread::sleep(Duration::from_secs(4));
        run(&format!("sw-{name}"), None)?;
        println!();
    }
    std::fs::write(&f, "buffer=48 jitter=2 send=timer\n")?;
    std::thread::sleep(Duration::from_secs(2));
    let _ = std::fs::remove_file(&f);
    println!("Done. Restored buffer 48 and timer-based send.");
    Ok(())
}

// ============================================================================ auto test
//
//   unwired.exe --suite      (bridge running, controller connected, PC mic nearby)
//
// Switches the bridge modes one by one (via data\live_profile.txt); in each one it enables the
// controller mic, plays 100 haptic ticks and a chime to the speaker, records with the PC mic and reads
// the bridge counters from data\live_stats.json. The summary goes to logs\suite\<time>\report.txt.

fn stamp() -> String {
    #[cfg(windows)]
    unsafe {
        let mut t: windows_sys::Win32::Foundation::SYSTEMTIME = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
        format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
    }
    #[cfg(not(windows))]
    {
        format!("{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs())
    }
}

/// Counters of the first connected slot from data\live_stats.json.
fn bridge_stats() -> Result<(f64, serde_json::Value)> {
    // the file is rewritten every second, so retry a few times
    let mut last = None;
    for _ in 0..5 {
        match bridge_stats_once() {
            Ok(v) => return Ok(v),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Err(last.unwrap())
}

fn bridge_stats_once() -> Result<(f64, serde_json::Value)> {
    let p = crate::base_dir().join("data").join("live_stats.json");
    let age = std::fs::metadata(&p)?.modified()?.elapsed().unwrap_or_default();
    if age > Duration::from_secs(5) {
        bail!("the bridge is not updating statistics (running? controller connected?)");
    }
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p)?)?;
    let slot = v["slots"].get(0).cloned().context("no controller is connected to the bridge")?;
    Ok((v["t"].as_f64().unwrap_or(0.0), slot))
}

fn stat(v: &serde_json::Value, k: &str) -> f64 {
    v["stats"][k].as_f64().unwrap_or(0.0)
}

/// Sequence of one run: sync, 100 ticks, chime to the speaker.
fn suite_sequence() -> (Vec<[f32; 4]>, Vec<usize>, (usize, usize)) {
    let mut s = Seq { frames: Vec::new(), segs: Vec::new() };
    s.silence(1.5);
    s.add("sync".into(), true, true, click(150.0, 0.9));
    s.silence(1.0);
    let mut ticks = Vec::new();
    for k in 0..100 {
        ticks.push(s.frames.len());
        s.add(format!("tick #{k}"), true, true, tick(150.0, 0.5));
        s.silence(0.2 - 0.040);
    }
    s.silence(2.5); // > 2 s of silence: in Auto mode the bridge must switch to "haptics only"
    let a = s.frames.len();
    for f in [660.0f32, 880.0] {
        let n = (0.28 * SR) as usize;
        for i in 0..n {
            let e = (i.min(n - 1 - i) as f32 / 240.0).min(1.0);
            let v = 0.3 * e * (2.0 * std::f32::consts::PI * f * i as f32 / SR).sin();
            s.frames.push([v, v, 0.0, 0.0]);
        }
    }
    let b = s.frames.len();
    s.silence(1.5);
    (s.frames, ticks, (a, b))
}

/// Play frames to the DualSense; returns (callback host_us, frame) for each callback.
fn play_frames(dev: &cpal::Device, cfg: &cpal::SupportedStreamConfig, frames: Vec<[f32; 4]>, t0: Instant) -> Result<Vec<(f64, f64)>> {
    let total = frames.len();
    let frames = Arc::new(frames);
    let pos = Arc::new(AtomicU64::new(0));
    let log: Arc<Mutex<Vec<(f64, f64)>>> = Arc::new(Mutex::new(Vec::new()));
    let (f2, p2, l2) = (frames.clone(), pos.clone(), log.clone());
    let stream = dev.build_output_stream::<f32, _, _>(
        cfg.config(),
        move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
            let now = t0.elapsed().as_micros() as f64;
            let p = p2.load(Ordering::Relaxed) as usize;
            l2.lock().push((now, p as f64));
            let mut k = p;
            for fr in data.chunks_exact_mut(4) {
                fr.copy_from_slice(&f2.get(k).copied().unwrap_or([0.0; 4]));
                k += 1;
            }
            p2.store(k as u64, Ordering::Relaxed);
        },
        |e| println!("  !! audio: {e}"),
        None,
    )?;
    stream.play()?;
    while (pos.load(Ordering::Relaxed) as usize) < total {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(600));
    drop(stream);
    let v = std::mem::take(&mut *log.lock());
    Ok(v)
}

/// Linear regression y = a*x + b.
fn fit(pts: &[(f64, f64)]) -> (f64, f64) {
    let n = pts.len() as f64;
    let (sx, sy) = pts.iter().fold((0.0, 0.0), |a, p| (a.0 + p.0, a.1 + p.1));
    let (mx, my) = (sx / n, sy / n);
    let (mut num, mut den) = (0.0, 0.0);
    for p in pts {
        num += (p.0 - mx) * (p.1 - my);
        den += (p.0 - mx) * (p.0 - mx);
    }
    let a = if den > 0.0 { num / den } else { 0.0 };
    (a, my - a * mx)
}

struct Hp {
    b: [f64; 3],
    a: [f64; 2],
}
/// 2nd-order Butterworth high-pass filter.
fn highpass(fc: f64, fs: f64) -> Hp {
    let w = (std::f64::consts::PI * fc / fs).tan();
    let k = 1.0 / (1.0 + std::f64::consts::SQRT_2 * w + w * w);
    Hp { b: [k, -2.0 * k, k], a: [2.0 * (w * w - 1.0) * k, (1.0 - std::f64::consts::SQRT_2 * w + w * w) * k] }
}
fn filt(h: &Hp, x: &[f32]) -> Vec<f32> {
    let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
    x.iter()
        .map(|&v| {
            let v = v as f64;
            let y = h.b[0] * v + h.b[1] * x1 + h.b[2] * x2 - h.a[0] * y1 - h.a[1] * y2;
            x2 = x1;
            x1 = v;
            y2 = y1;
            y1 = y;
            y as f32
        })
        .collect()
}

struct PhaseResult {
    name: String,
    secs: f64,
    buttons: f64,
    mic_pkts: f64,
    mic_lost: f64,
    ds_mic_level: f64,
    full_pkts: f64,
    hap_pkts: f64,
    bridge_drops: f64,
    lock_late: f64,
    bridge_lat: Option<f64>,
    lost_ticks: usize,
    lat_ms: f64,
    lat_spread: f64,
    chime_snr: f64,
    chime_head: f64,
    tick_quality: f64,
    gated: bool,
}

pub fn suite() -> Result<()> {
    println!("Unwired auto test (~1.5 min). Don't touch the controller; the PC mic must be next to it.\n");
    let (_, s0) = bridge_stats()?;
    println!("  Controller P{} {}", s0["slot"], s0["addr"].as_str().unwrap_or(""));
    let settings = crate::ui::Settings::load();
    let dir = crate::base_dir().join("logs").join("suite").join(stamp());
    std::fs::create_dir_all(&dir)?;

    let dev = find_output()?;
    let cfg = dev.default_output_config()?;
    if cfg.channels() != 4 || cfg.sample_rate() != 48_000 {
        bail!("expected DualSense 4 channels, 48 kHz; got {} × {}", cfg.channels(), cfg.sample_rate());
    }
    let t0 = Instant::now();
    let pc_mic = Mic::start(t0, None).context("PC mic")?;
    println!("  PC mic: {}", pc_mic.name);
    // controller mic: just open it (enables mic traffic) and compute the level
    let ds_lvl = Arc::new(Mutex::new((0f64, 0u64)));
    let ds_mic = {
        let host = cpal::default_host();
        let d = host.input_devices()?.find(|d| d.to_string().contains("DualSense")).context("DualSense mic not found")?;
        let c = d.default_input_config()?;
        let l = ds_lvl.clone();
        let st = d.build_input_stream::<f32, _, _>(
            c.config(),
            move |x: &[f32], _| {
                let mut g = l.lock();
                for v in x {
                    g.0 += (*v as f64) * (*v as f64);
                }
                g.1 += x.len() as u64;
            },
            |e| println!("  !! controller mic: {e}"),
            None,
        )?;
        st.play()?;
        println!("  Controller mic: {d} — enabled");
        st
    };

    let (frames, ticks, chime) = suite_sequence();
    let phases = [("Always on", "always"), ("Auto", "auto")];
    let prof = crate::base_dir().join("data").join("live_profile.txt");
    let buf = settings.controller_buffer();
    let mut res: Vec<(PhaseResult, Vec<(f64, f64)>)> = Vec::new();
    let mut raw: Vec<(String, serde_json::Value, serde_json::Value, Vec<(f64, f64)>)> = Vec::new();
    for (name, spk) in phases {
        println!("\n=== Mode '{name}' ===");
        std::fs::write(&prof, format!("buffer={buf} jitter=2 send=lock spk={spk}\n"))?;
        std::thread::sleep(Duration::from_secs(4));
        *ds_lvl.lock() = (0.0, 0);
        let (ta, a) = bridge_stats()?;
        let play = play_frames(&dev, &cfg, frames.clone(), t0)?;
        let (tb, b) = bridge_stats()?;
        let (lv, ln) = *ds_lvl.lock();
        let secs = (tb - ta).max(1.0);
        let d = |k: &str| (stat(&b, k) - stat(&a, k)) / secs;
        let mut r = PhaseResult {
            name: name.into(),
            secs,
            buttons: d("bt_in"),
            mic_pkts: d("mic_pkts"),
            mic_lost: stat(&b, "mic_lost") - stat(&a, "mic_lost"),
            ds_mic_level: if ln > 0 { 10.0 * ((lv / ln as f64) + 1e-12).log10() } else { -200.0 },
            full_pkts: d("spk_sent"),
            hap_pkts: d("h_sent"),
            bridge_drops: stat(&b, "h_dropped") - stat(&a, "h_dropped"),
            lock_late: stat(&b, "lock_late") - stat(&a, "lock_late"),
            bridge_lat: b["lat_audio_ms"].as_f64(),
            lost_ticks: 0,
            lat_ms: 0.0,
            lat_spread: 0.0,
            chime_snr: 0.0,
            chime_head: 0.0,
            tick_quality: 0.0,
            gated: false,
        };
        println!(
            "  buttons {:.0}/s, mic {:.0}/s (lost {}), full packets {:.0}/s, haptics only {:.0}/s",
            r.buttons, r.mic_pkts, r.mic_lost, r.full_pkts, r.hap_pkts
        );
        raw.push((name.into(), a, b, play.clone()));
        r.secs = secs;
        res.push((r, play));
    }
    drop(ds_mic);
    // restore the user's settings
    let spk = if !settings.speaker { "off" } else if settings.speaker_auto { "auto" } else { "always" };
    std::fs::write(&prof, format!("buffer={buf} jitter=2 send=lock spk={spk}\n"))?;
    std::thread::sleep(Duration::from_secs(2));
    let _ = std::fs::remove_file(&prof);

    // ---- analysis of the PC mic recording
    std::thread::sleep(Duration::from_millis(300));
    let ch = pc_mic.ch;
    let mic_rate = pc_mic.rate as f64;
    let mic_x: Vec<f32> = {
        let d = pc_mic.data.lock();
        d.chunks_exact(ch).map(|f| f.iter().sum::<f32>() / ch as f32).collect()
    };
    let mic_times: Vec<(f64, f64)> = pc_mic.times.lock().iter().map(|&(t, f)| (f as f64, t as f64)).collect();
    let name_pc = pc_mic.name.clone();
    pc_mic.finish(&dir)?;
    let (ma, mb) = fit(&mic_times); // host_us = ma*frame + mb
    let mic_f = |host_us: f64| (host_us - mb) / ma;
    let y = filt(&highpass(40.0, mic_rate), &mic_x);
    let w = (mic_rate / 1000.0) as usize; // 1 ms
    let mut env = vec![0f32; y.len()];
    {
        let mut acc = 0f64;
        for i in 0..y.len() {
            acc += (y[i] as f64).powi(2);
            if i >= w {
                acc -= (y[i - w] as f64).powi(2);
            }
            env[i] = (acc.max(0.0) / w as f64).sqrt() as f32;
        }
    }
    let ms = |m: f64| (m * mic_rate / 1000.0) as isize;
    for (r, play) in res.iter_mut() {
        let (pa, pb) = fit(play); // playback frame -> host_us: invert (play: host, frame)
        let play_host = |frame: f64| (frame - pb) / pa;
        let tick_pos: Vec<isize> = ticks.iter().map(|&f| mic_f(play_host(f as f64)) as isize).collect();
        // noise: 20th percentile of the envelope within the run
        let lo = (tick_pos[0] - ms(500.0)).max(0) as usize;
        let hi = ((*tick_pos.last().unwrap() + ms(500.0)) as usize).min(env.len());
        let mut e2: Vec<f32> = env[lo..hi].to_vec();
        e2.sort_by(|a, b| a.partial_cmp(b).unwrap());
        // a gated mic gives clean silence, so the floor is no lower than -90 dB
        let noise = (e2[e2.len() / 5] as f64).powi(2).max(1e-9);
        // common delay: maximum of the summed peak envelopes
        let peak_in = |s: isize, len: isize| -> f32 {
            let a = s.max(0) as usize;
            let b = ((s + len).max(0) as usize).min(env.len());
            env[a.min(b)..b].iter().copied().fold(0.0, f32::max)
        };
        let mut best = (0f64, 0isize);
        for l in (0..400).map(|v| v as f64) {
            let s: f64 = tick_pos.iter().map(|&p| peak_in(p + ms(l), ms(40.0)) as f64).sum();
            if s > best.0 {
                best = (s, ms(l));
            }
        }
        let lag = best.1;
        r.lat_ms = lag as f64 * 1000.0 / mic_rate;
        let mut onsets = Vec::new();
        // recording quality: median tick peak above the floor
        let mut pk_snr: Vec<f64> = tick_pos
            .iter()
            .map(|&p| 20.0 * ((peak_in(p + lag, ms(40.0)) as f64).max(1e-9) / noise.sqrt()).log10())
            .collect();
        pk_snr.sort_by(|a, b| a.partial_cmp(b).unwrap());
        r.tick_quality = pk_snr[pk_snr.len() / 2];
        r.gated = e2[e2.len() / 5] == 0.0;
        for &p in &tick_pos {
            let a = (p + lag - ms(10.0)).max(0) as usize;
            let b = ((p + lag + ms(70.0)) as usize).min(y.len());
            let pw = y[a..b].iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / (b - a) as f64 - noise;
            let snr = 10.0 * (pw.max(1e-14) / noise).log10();
            if snr < 4.0 {
                r.lost_ticks += 1;
            } else {
                let mx = env[a..b].iter().copied().fold(0.0, f32::max);
                if let Some(i) = env[a..b].iter().position(|&v| v > mx * 0.3) {
                    onsets.push(i as f64 * 1000.0 / mic_rate);
                }
            }
        }
        if onsets.len() > 2 {
            let m = onsets.iter().sum::<f64>() / onsets.len() as f64;
            r.lat_spread = (onsets.iter().map(|v| (v - m).powi(2)).sum::<f64>() / onsets.len() as f64).sqrt();
        }
        // chime: 660 Hz energy (Goertzel) in the chime window, first 60 ms separately
        let goertzel = |a: usize, b: usize, f: f64| -> f64 {
            let k = 2.0 * (2.0 * std::f64::consts::PI * f / mic_rate).cos();
            let (mut s1, mut s2) = (0.0, 0.0);
            for &v in &mic_x[a.min(mic_x.len())..b.min(mic_x.len())] {
                let s = v as f64 + k * s1 - s2;
                s2 = s1;
                s1 = s;
            }
            (s1 * s1 + s2 * s2 - k * s1 * s2) / ((b - a).max(1) as f64).powi(2)
        };
        let c0 = (mic_f(play_host(chime.0 as f64)) as isize + lag).max(0) as usize;
        let n280 = ms(280.0) as usize;
        let sig = goertzel(c0, c0 + n280, 660.0);
        let head = goertzel(c0, c0 + ms(60.0) as usize, 660.0);
        let bg = goertzel(c0.saturating_sub(3 * n280), c0.saturating_sub(2 * n280), 660.0).max(1e-12);
        r.chime_snr = 10.0 * (sig / bg).log10();
        r.chime_head = 10.0 * (head / sig.max(1e-18)).log10();
    }

    // ---- report
    let mut t = String::new();
    t += &format!("Unwired — auto test {}\n", stamp());
    t += &format!("Controller: P{} {}\n", s0["slot"], s0["addr"].as_str().unwrap_or(""));
    t += &format!("Controller buffer: {buf}; PC mic: {name_pc}\n\n");
    t += &format!("{:<34}", "");
    for (r, _) in &res {
        t += &format!("{:>14}", r.name);
    }
    t += "\n";
    let mut row = |label: &str, f: &dyn Fn(&PhaseResult) -> String| {
        t += &format!("{label:<34}");
        for (r, _) in &res {
            t += &format!("{:>14}", f(r));
        }
        t += "\n";
    };
    row("Buttons, reports/s", &|r| format!("{:.0}", r.buttons));
    row("Controller mic, packets/s", &|r| format!("{:.0}", r.mic_pkts));
    row("Mic: packets lost", &|r| format!("{:.0}", r.mic_lost));
    row("Mic: level, dBFS", &|r| format!("{:.0}", r.ds_mic_level));
    row("Full packets (with audio)/s", &|r| format!("{:.1}", r.full_pkts));
    row("Haptics-only packets/s", &|r| format!("{:.1}", r.hap_pkts));
    let ok = |r: &PhaseResult| r.tick_quality >= 15.0;
    row("Ticks: audibility in PC mic, dB", &|r| format!("{:.0}{}", r.tick_quality, if r.gated { " (gated)" } else { "" }));
    row("Ticks: lost of 100", &|r| if ok(r) { format!("{}", r.lost_ticks) } else { "unreliable".into() });
    row("Latency (PC -> PC mic), ms", &|r| if ok(r) { format!("{:.0}", r.lat_ms) } else { "unreliable".into() });
    row("  timing spread, ms", &|r| if ok(r) { format!("{:.1}", r.lat_spread) } else { "-".into() });
    row("Bridge: audio latency, ms", &|r| r.bridge_lat.map(|v| format!("{v:.1}")).unwrap_or("-".into()));
    row("Bridge: frames dropped", &|r| format!("{:.0}", r.bridge_drops));
    row("Bridge: sync lateness", &|r| format!("{:.0}", r.lock_late));
    row("Chime: signal/background, dB", &|r| format!("{:.1}", r.chime_snr));
    row("Chime: first 60 ms, dB", &|r| format!("{:.1}", r.chime_head));
    if res.iter().any(|(r, _)| r.tick_quality < 15.0) {
        t += "\n!! The PC mic hears the haptics too weakly (need >= 15 dB); the tick and latency rows are unreliable.\n   Check the mic level in Windows (100) and that it sits ~1 cm from the controller grip.\n";
    }
    t += "\nNotes: 'Latency' is from Windows to the PC mic (for the cable with this mic it was ~128 ms before).\n";
    t += "'Chime: first 60 ms' ~ 0 dB means the start is intact; strongly negative means the start is clipped.\n";
    std::fs::write(dir.join("report.txt"), &t)?;
    let rawj: Vec<serde_json::Value> = raw
        .iter()
        .map(|(n, a, b, _)| serde_json::json!({"phase": n, "before": a, "after": b}))
        .collect();
    std::fs::write(dir.join("bridge_stats.json"), serde_json::to_string_pretty(&rawj)?)?;
    println!("\n{t}\nReport: {}", dir.join("report.txt").display());
    Ok(())
}

// ---------------------------------------------------------------------------- haptics profile A/B
/// Profiles to compare: (name, live_profile.txt line).
const AB_PROFILES: [(&str, &str); 10] = [
    ("64 x2 (current)", "buffer=64 jitter=2 send=lock single=0 spk=auto"),
    ("56 x2", "buffer=56 jitter=2 send=lock single=0 spk=auto"),
    ("48 x2", "buffer=48 jitter=2 send=lock single=0 spk=auto"),
    ("40 x2 (like PS5)", "buffer=40 jitter=2 send=lock single=0 spk=auto"),
    ("48 x2 jitter1", "buffer=48 jitter=1 send=lock single=0 spk=auto"),
    ("48 x1", "buffer=48 jitter=2 send=lock single=1 spk=auto"),
    ("40 x1", "buffer=40 jitter=2 send=lock single=1 spk=auto"),
    ("64 x2 +speaker", "buffer=64 jitter=2 send=lock single=0 spk=always"),
    ("48 x2 +speaker", "buffer=48 jitter=2 send=lock single=0 spk=always"),
    ("40 x2 +speaker", "buffer=40 jitter=2 send=lock single=0 spk=always"),
];

/// Second series (--haptics-ab single): 1 frame per packet under speaker load.
const AB_ADAPTIVE: [(&str, &str); 4] = [
    ("Auto (adaptive)", "buffer=64 jitter=2 send=lock single=0 spk=auto adaptive=1"),
    ("Auto +speaker", "buffer=64 jitter=2 send=lock single=0 spk=always adaptive=1"),
    ("Reliable 64 x2", "buffer=64 jitter=2 send=lock single=0 spk=auto"),
    ("Reliable +speaker", "buffer=64 jitter=2 send=lock single=0 spk=always"),
];

/// Load (--haptics-ab stress): "mic=1" makes the test open the controller mic (incoming
/// radio traffic, like in voice chat); this key is not passed to the bridge profile.
const AB_STRESS: [(&str, &str); 9] = [
    ("Auto", "buffer=64 jitter=2 send=lock single=0 spk=auto adaptive=1"),
    ("Auto +spk", "buffer=64 jitter=2 send=lock single=0 spk=always adaptive=1"),
    ("Auto +mic", "buffer=64 jitter=2 send=lock single=0 spk=auto adaptive=1 mic=1"),
    ("Auto +spk+mic", "buffer=64 jitter=2 send=lock single=0 spk=always adaptive=1 mic=1"),
    ("40 x1 fixed", "buffer=40 jitter=2 send=lock single=1 spk=auto"),
    ("48 x1 fixed", "buffer=48 jitter=2 send=lock single=1 spk=auto"),
    ("64 x2", "buffer=64 jitter=2 send=lock single=0 spk=auto"),
    ("64 x2 +spk+mic", "buffer=64 jitter=2 send=lock single=0 spk=always mic=1"),
    ("Auto (again)", "buffer=64 jitter=2 send=lock single=0 spk=auto adaptive=1"),
];

/// Heavy load, alternating (--haptics-ab heavy): is Auto under load no worse than Reliable.
const AB_HEAVY: [(&str, &str); 6] = [
    ("Auto +spk+mic #1", "buffer=64 jitter=2 send=lock single=0 spk=always adaptive=1 mic=1"),
    ("Rel. +spk+mic #1", "buffer=64 jitter=2 send=lock single=0 spk=always mic=1"),
    ("Auto +spk+mic #2", "buffer=64 jitter=2 send=lock single=0 spk=always adaptive=1 mic=1"),
    ("Rel. +spk+mic #2", "buffer=64 jitter=2 send=lock single=0 spk=always mic=1"),
    ("Auto +spk+mic #3", "buffer=64 jitter=2 send=lock single=0 spk=always adaptive=1 mic=1"),
    ("Rel. +spk+mic #3", "buffer=64 jitter=2 send=lock single=0 spk=always mic=1"),
];

const AB_SINGLE: [(&str, &str); 9] = [
    ("40 x1", "buffer=40 jitter=2 send=lock single=1 spk=auto"),
    ("48 x1", "buffer=48 jitter=2 send=lock single=1 spk=auto"),
    ("56 x1", "buffer=56 jitter=2 send=lock single=1 spk=auto"),
    ("64 x1", "buffer=64 jitter=2 send=lock single=1 spk=auto"),
    ("40 x1 +speaker", "buffer=40 jitter=2 send=lock single=1 spk=always"),
    ("48 x1 +speaker", "buffer=48 jitter=2 send=lock single=1 spk=always"),
    ("56 x1 +speaker", "buffer=56 jitter=2 send=lock single=1 spk=always"),
    ("64 x1 +speaker", "buffer=64 jitter=2 send=lock single=1 spk=always"),
    ("64 x2 +speaker", "buffer=64 jitter=2 send=lock single=0 spk=always"),
];

/// Comparison of haptics profiles by the controller accelerometer: for each, 100 ticks, the latency
/// from Windows to vibration (median, spread, p95) and how many ticks the controller did not reproduce.
/// Run: unwired.exe --haptics-ab   (bridge running, controller lying still).
/// `set` = "single": the second series (1 frame per packet under load).
pub fn haptics_ab(set: &str) -> Result<()> {
    let profiles: &[(&str, &str)] = match set {
        "single" => &AB_SINGLE,
        "adaptive" => &AB_ADAPTIVE,
        "stress" => &AB_STRESS,
        "heavy" => &AB_HEAVY,
        _ => &AB_PROFILES,
    };
    println!("Haptics profile A/B (~{} min). The controller lies still; don't touch it.\n", profiles.len() * 30 / 60 + 1);
    let (_, s0) = bridge_stats()?;
    println!("  Controller P{} {}", s0["slot"], s0["addr"].as_str().unwrap_or(""));
    let settings = crate::ui::Settings::load();
    let dev = find_output()?;
    let cfg = dev.default_output_config()?;
    if cfg.channels() != 4 || cfg.sample_rate() != 48_000 {
        bail!("expected DualSense 4 channels, 48 kHz; got {} × {}", cfg.channels(), cfg.sample_rate());
    }
    // 60 ticks 400 ms apart (150 Hz, -6 dB): the actuator rings for ~150 ms, so there is silence between ticks
    let mut s = Seq { frames: Vec::new(), segs: Vec::new() };
    s.silence(1.0);
    let mut ticks = Vec::new();
    for k in 0..60 {
        ticks.push(s.frames.len());
        s.add(format!("tick #{k}"), true, true, tick(150.0, 0.5));
        s.silence(0.4 - 0.040);
    }
    s.silence(0.5);
    let prof = crate::base_dir().join("data").join("live_profile.txt");
    let raw_dir = crate::base_dir().join("logs").join("suite").join(format!("haptics-ab-{}-raw", stamp()));
    std::fs::create_dir_all(&raw_dir)?;
    let t0 = Instant::now();
    let imu = Imu::start(t0)?;
    let mut rows_out = Vec::new();
    for &(name, p) in profiles {
        print!("  {name:<18}");
        let _ = std::io::stdout().flush();
        std::fs::write(&prof, format!("{}\n", p.replace(" mic=1", "")))?;
        // controller mic: just open the stream; the bridge will enable mic traffic
        let mic = if p.contains("mic=1") {
            let host = cpal::default_host();
            let dm = host.input_devices()?.find(|d| d.to_string().contains("DualSense")).context("DualSense mic not found")?;
            let c = dm.default_input_config()?;
            let st = dm.build_input_stream::<f32, _, _>(c.config(), |_: &[f32], _| {}, |e| println!("  !! mic: {e}"), None)?;
            st.play()?;
            Some(st)
        } else {
            None
        };
        std::thread::sleep(Duration::from_secs(4));
        let (ta, a) = bridge_stats()?;
        let play = play_frames(&dev, &cfg, s.frames.clone(), t0)?;
        let (tb, b) = bridge_stats()?;
        drop(mic);
        let d = |k: &str| stat(&b, k) - stat(&a, k);
        let (pa, pb) = fit(&play); // frame = pa*host + pb
        let host_of = |frame: f64| (frame - pb) / pa;
        let samples: Vec<(f64, f64)> = imu
            .rows
            .lock()
            .iter()
            .map(|(t, r)| {
                let i16_at = |i: usize| i16::from_le_bytes([r[i], r[i + 1]]) as f64;
                (*t as f64, (i16_at(22).powi(2) + i16_at(24).powi(2) + i16_at(26).powi(2)).sqrt())
            })
            .collect();
        let mut lat = Vec::new();
        let mut no_edge = 0;
        let mut missed = 0;
        // rest level comes from the pause before the series (the previous tick still rings between ticks)
        let first = host_of(ticks[0] as f64);
        let base: Vec<f64> = samples.iter().filter(|(ts, _)| *ts >= first - 900_000.0 && *ts < first - 50_000.0).map(|s| s.1).collect();
        if base.len() < 20 {
            bail!("not enough accelerometer data before the series");
        }
        let m = base.iter().sum::<f64>() / base.len() as f64;
        let sd = (base.iter().map(|v| (v - m).powi(2)).sum::<f64>() / base.len() as f64).sqrt();
        let thr = (6.0 * sd).max(60.0);
        for &f in &ticks {
            let t = host_of(f as f64);
            // edge: two consecutive samples above the threshold after at least 15 ms of silence
            let win: Vec<&(f64, f64)> = samples.iter().filter(|(ts, _)| *ts >= t - 20_000.0 && *ts < t + 380_000.0).collect();
            let mut quiet_since: Option<f64> = None;
            let mut hit = None;
            for w in win.windows(2) {
                let (t1, v1) = *w[0];
                let (_t2, v2) = *w[1];
                let above1 = (v1 - m).abs() > thr;
                let above2 = (v2 - m).abs() > thr;
                if !above1 {
                    quiet_since.get_or_insert(t1);
                } else if above2 && quiet_since.is_some_and(|q| t1 - q >= 15_000.0) && t1 >= t {
                    hit = Some(t1);
                    break;
                } else if !above2 {
                    // a lone spike is noise, keep waiting
                } else {
                    quiet_since = None;
                }
            }
            // "lost" only if there is no vibration in the window at all (reports over radio can arrive in bursts,
            // so the edge may be missed; then the hit is there but without an exact time)
            let present = win.iter().any(|(ts, v)| *ts >= t + 20_000.0 && (v - m).abs() > thr);
            match (hit, present) {
                (Some(ts), _) => lat.push((ts - t) / 1000.0),
                (None, true) => no_edge += 1,
                (None, false) => missed += 1,
            }
        }
        // raw run data, for re-analysis
        if let Ok(f) = std::fs::File::create(raw_dir.join(format!("{:02}.csv", rows_out.len()))) {
            let mut f = std::io::BufWriter::new(f);
            let _ = writeln!(f, "# {name}: {p}");
            let _ = writeln!(f, "# ticks_host_us,{}", ticks.iter().map(|&k| format!("{:.0}", host_of(k as f64))).collect::<Vec<_>>().join(","));
            let _ = writeln!(f, "host_us,accel_mag");
            for (ts, v) in samples.iter().filter(|(ts, _)| *ts >= first - 1_000_000.0) {
                let _ = writeln!(f, "{ts:.0},{v:.1}");
            }
        }
        lat.sort_by(|x, y| x.partial_cmp(y).unwrap());
        let q = |p: f64| if lat.is_empty() { f64::NAN } else { lat[((lat.len() - 1) as f64 * p).round() as usize] };
        let mean = lat.iter().sum::<f64>() / lat.len().max(1) as f64;
        let sd = (lat.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / lat.len().max(1) as f64).sqrt();
        let secs = (tb - ta).max(1.0);
        let cols = format!(
            "{:>9.1}{:>8.1}{:>8.1}{:>8}{:>8}{:>8.0}{:>8.0}{:>8.0}{:>10}{:>8.0}{:>8.0}{:>8.0}",
            q(0.5),
            sd,
            q(0.95),
            missed,
            no_edge,
            d("h_dropped"),
            d("lock_late"),
            d("h_bursts_lost"),
            b["lat_audio_ms"].as_f64().map(|v| format!("{v:.1}")).unwrap_or("-".into()),
            d("bt_in") / secs,
            d("stalls"),
            d("mic_lost")
        );
        println!("{cols}");
        rows_out.push(format!("{name:<18}{cols}"));
        let _ = (ta, tb);
    }
    let _ = imu.finish();
    // restore the user's settings
    let spk = if !settings.speaker { "off" } else if settings.speaker_auto { "auto" } else { "always" };
    std::fs::write(
        &prof,
        format!("buffer={} jitter=2 send=lock single=0 spk={spk} adaptive={}\n", settings.controller_buffer(), settings.adaptive() as u8),
    )?;
    std::thread::sleep(Duration::from_secs(2));
    let _ = std::fs::remove_file(&prof);
    let mut t = format!("Unwired — haptics profile A/B {}\nController: P{} {}\n\n", stamp(), s0["slot"], s0["addr"].as_str().unwrap_or(""));
    t += &format!(
        "{:<18}{:>9}{:>8}{:>8}{:>8}{:>8}{:>8}{:>8}{:>8}{:>10}{:>8}{:>8}{:>8}\n",
        "profile", "median", "spread", "p95", "lost", "no edge", "drop.", "late", "lost hits", "bridge ms", "BT/s", "stalls", "mic lost"
    );
    for r in &rows_out {
        t += r;
        t += "\n";
    }
    t += "\nLatency, ms: from Windows to the first oscillation on the controller accelerometer (including a constant Windows/IMU part).\n";
    t += "lost: ticks out of 60 with no oscillation; drop./late/lost hits: bridge counters (h_dropped, lock_late, h_bursts_lost).\n";
    let dir = crate::base_dir().join("logs").join("suite");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("haptics-ab-{}.txt", stamp()));
    std::fs::write(&path, &t)?;
    println!("\n{t}Report: {}", path.display());
    Ok(())
}

// ---------------------------------------------------------------------------- adaptive triggers
/// Trigger effects (the 11-byte effect field in the output report): old codes and new (0x2x) ones, as games send them.
const TRIGGER_EFFECTS: [(&str, [u8; 11]); 6] = [
    ("resistance (0x01)", [0x01, 0x30, 0xC0, 0, 0, 0, 0, 0, 0, 0, 0]),
    ("release (0x02)", [0x02, 0x50, 0xA0, 0xFF, 0, 0, 0, 0, 0, 0, 0]),
    ("vibration (0x06)", [0x06, 0x30, 0xFF, 0x20, 0, 0, 0, 0, 0, 0, 0]),
    ("resistance (0x21)", [0x21, 0xFE, 0x03, 0xF8, 0xFF, 0xFF, 0x3F, 0, 0, 0, 0]),
    ("weapon (0x25)", [0x25, 0x08, 0x01, 0x07, 0, 0, 0, 0, 0, 0, 0]),
    ("vibration (0x26)", [0x26, 0xFC, 0x03, 0x00, 0xC0, 0xFF, 0x3F, 0, 0, 0, 30]),
];
const TRIGGER_OFF: [u8; 11] = [0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

/// Output report 0x02 (USB, 48 bytes) with an effect on both triggers, as the game sends it.
fn trigger_report(eff: &[u8; 11]) -> Vec<u8> {
    let mut r = vec![0u8; 48];
    r[0] = 0x02;
    r[1] = 0x04 | 0x08; // permission: right and left trigger
    r[11..22].copy_from_slice(eff);
    r[22..33].copy_from_slice(eff);
    r
}

/// Latency and delivery of adaptive trigger effects: send an effect (like a game) and wait until the
/// controller reports a trigger state change in its input report (bytes 41, 42, 47). Don't
/// press the triggers. Works the same through the bridge and over cable.   unwired.exe --triggers
pub fn triggers() -> Result<()> {
    println!("Adaptive trigger test (~1 min). Don't press the triggers.\n");
    let api = hidapi::HidApi::new().context("HID")?;
    let info = api
        .device_list()
        .find(|d| d.vendor_id() == 0x054C && matches!(d.product_id(), 0x0CE6 | 0x0DF2))
        .context("DualSense HID not found (bridge running? controller connected?)")?
        .clone();
    let writer = info.open_device(&api).context("open HID for writing")?;
    let t0 = Instant::now();
    let imu = Imu::start(t0)?;
    println!("  HID: {}", imu.name);
    let state = |r: &[u8; 64]| (r[41], r[42], r[47]);
    let send = |eff: &[u8; 11]| -> Result<f64> {
        let t = t0.elapsed().as_micros() as f64;
        writer.write(&trigger_report(eff)).context("write output report")?;
        Ok(t)
    };
    let last_state = |after: f64| -> Option<(u8, u8, u8)> {
        imu.rows.lock().iter().rev().find(|(t, _)| (*t as f64) < after).map(|(_, r)| state(r))
    };
    let mut lines = Vec::new();
    let mut seen_codes = Vec::new();
    for (name, eff) in TRIGGER_EFFECTS {
        let mut lat = Vec::new();
        let mut fails = 0;
        let mut on_state = None;
        for _ in 0..8 {
            send(&TRIGGER_OFF)?;
            std::thread::sleep(Duration::from_millis(350));
            let tw = send(&eff)?;
            let Some(off) = last_state(tw) else { continue };
            std::thread::sleep(Duration::from_millis(350));
            let hit = imu.rows.lock().iter().find(|(t, r)| (*t as f64) >= tw && state(r) != off).map(|(t, r)| (*t as f64, state(r)));
            match hit {
                Some((t, s)) => {
                    lat.push((t - tw) / 1000.0);
                    on_state = Some((off, s));
                }
                None => fails += 1,
            }
        }
        lat.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let q = |p: f64| if lat.is_empty() { f64::NAN } else { lat[((lat.len() - 1) as f64 * p).round() as usize] };
        let st = on_state.map(|(o, s)| format!("{:02x} {:02x} {:02x} → {:02x} {:02x} {:02x}", o.0, o.1, o.2, s.0, s.1, s.2)).unwrap_or("-".into());
        let l = format!("{name:<18}{:>9.1}{:>8.1}{:>8.1}{:>8}   {st}", q(0.5), lat.first().copied().unwrap_or(f64::NAN), q(0.95), fails);
        println!("  {l}");
        lines.push(l);
        if let Some((_, s)) = on_state {
            seen_codes.push((name, s.2));
        }
    }
    send(&TRIGGER_OFF)?;
    std::thread::sleep(Duration::from_millis(200));
    let rate = {
        let rows = imu.rows.lock();
        let n = rows.len() as f64;
        let span = rows.last().map(|r| r.0).unwrap_or(1).saturating_sub(rows.first().map(|r| r.0).unwrap_or(0)) as f64 / 1e6;
        n / span.max(0.001)
    };
    let _ = imu.finish();
    let mut t = format!("Unwired — adaptive trigger test {}\nHID: {}, reports/s: {rate:.0}\n\n", stamp(), info.product_string().unwrap_or(""));
    t += &format!("{:<18}{:>9}{:>8}{:>8}{:>8}   trigger state in the controller report (bytes 41 42 47): off -> on\n", "effect", "median", "min", "p95", "no effect");
    for l in &lines {
        t += l;
        t += "\n";
    }
    t += "\nLatency, ms: from the output report write in Windows to the first input report where the controller showed the new trigger state\n";
    t += "(round trip: effect to the controller + report back). 'no effect': the state did not change within 350 ms in any of 8 attempts.\n";
    let dir = crate::base_dir().join("logs").join("suite");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("triggers-{}.txt", stamp()));
    std::fs::write(&path, &t)?;
    println!("\n{t}Report: {}", path.display());
    Ok(())
}

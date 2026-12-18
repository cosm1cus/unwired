//! Bridge for one controller: BT DualSense <-> virtual wired DualSense.
//!
//!   BT input 0x31            → USB input 0x01   (buttons, sticks, gyro, touchpad)
//!   USB output 0x02 from game → BT 0x31         (triggers, light, rumble)
//!   USB feature requests     ↔ BT feature       (calibration, MAC, firmware)
//!   USB audio channels 3–4   → BT haptics 3 kHz (HD vibration)
//!   USB audio channels 1–2   → Opus → controller speaker/headphones
//!   controller mic           → Opus → USB mic

use crate::ds5::{self, crc_ok, seal, IN_SEED, OUT_SEED};
use crate::host::Host;
use crate::opus;
use log::info;
use std::collections::{BTreeMap, HashMap, VecDeque};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, Notify};

pub const FEATURES_AT_START: [u8; 4] = [0x05, 0x09, 0x20, 0x22];
/// Adaptive latency (Latency = Auto setting): while the radio carries only haptics, buffer 40
/// and 1 frame per packet (cable-like latency as measured with --haptics-ab); when the speaker or
/// the controller mic is active, 64 and 2 frames (under that load only this runs without gaps).
pub const ADAPTIVE_FAST: (u8, bool) = (40, true);
pub const ADAPTIVE_SAFE: (u8, bool) = (64, false);
/// We do not forward SET_REPORT feature from games/programs to the controller: this is how DualSense is re-paired,
/// how its flash and settings are written, and some of them (e.g. 0x08) also drop the BT link.
/// Exception: the 0x80 test commands from this list (device, action): read-only and a speaker test
/// tone. Nothing that changes the controller permanently.
const TEST_COMMAND_ALLOWLIST: [(u8, u8); 16] = [
    (0x01, 0x04), // READ_PCBAID
    (0x01, 0x09), // GET_MCU_UNIQUE_ID
    (0x01, 0x11), // READ_PCBAID_FULL
    (0x01, 0x13), // READ_SERIAL_NUMBER
    (0x01, 0x15), // READ_ASSEMBLE_PARTS_INFO
    (0x01, 0x18), // READ_BATTERY_BARCODE
    (0x01, 0x1A), // READ_VCM_LEFT_BARCODE
    (0x01, 0x1C), // READ_VCM_RIGHT_BARCODE
    (0x04, 0x03), // battery voltage
    (0x06, 0x02), // WAVEOUT_CTRL: 1 kHz test tone (goes away after power-off)
    (0x06, 0x04), // BUILTIN_MIC_CALIB_DATA_VERIFY
    (0x05, 0x02), // touchpad ID
    (0x05, 0x04), // touchpad firmware version
    (0x07, 0x25), // trigger motor info
    (0x09, 0x02), // READ_BDADR
    (0x70, 0x01), // telemetry (counters)
];
/// Feature reports whose last 4 bytes over BT are a CRC (zeros over the cable).
const FEATURE_CRC_TRAILER: [u8; 5] = [0x05, 0x09, 0x0B, 0x20, 0x22];
/// 0x0B is 17 bytes over the cable; over BT the pairing key follows, which we do not hand to programs.
const FEATURE_0B_WIRED_LEN: usize = 17;

const HAPTIC_DECIM: usize = 16; // 48 kHz → 3 kHz
pub const FRAME_BYTES: usize = 64; // 32 stereo int8 samples
pub const HAPTIC_PERIOD: Duration = Duration::from_micros(21_333); // 2 frames
const AUDIO_MAX_QUEUE: usize = 6;
const AUDIO_TRIM_TO: usize = 3;
const BLOCK_FRAMES: usize = 512; // USB audio frames per haptics/speaker frame (10.67 ms)
const OPUS_FRAMES: usize = 480;
const OPUS_BYTES: usize = 200;
const MIC_OPUS_BYTES: usize = 71;
const MIC_PREBUFFER: usize = 20 * 48;
const MIC_MAX: usize = 100 * 48;
const MIC_TRIM_TO: usize = 40 * 48;

/// Latency per second: average and maximum, µs.
#[derive(Default, Clone, Copy)]
pub struct Lat {
    sum: u64,
    n: u64,
    max: u64,
}
impl Lat {
    fn add(&mut self, d: Duration) {
        let us = d.as_micros() as u64;
        self.sum += us;
        self.n += 1;
        self.max = self.max.max(us);
    }
    pub fn avg_ms(&self) -> Option<f32> {
        (self.n > 0).then(|| self.sum as f32 / self.n as f32 / 1000.0)
    }
    pub fn max_ms(&self) -> Option<f32> {
        (self.n > 0).then(|| self.max as f32 / 1000.0)
    }
    /// "avg/max" in ms or "-"
    pub fn show(&self) -> String {
        if self.n == 0 {
            return "-".into();
        }
        format!("{:.1}/{:.0}", self.sum as f64 / self.n as f64 / 1000.0, self.max as f64 / 1000.0)
    }
}

/// How to convert 48 kHz haptics → 3 kHz.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HapticResample {
    /// low-pass filter (windowed-sinc, cutoff ~1.35 kHz), then every 16th sample
    Fir,
    /// sharper filter (Kaiser, 385 taps): passes up to ~1.25 kHz, cuts from ~1.75 kHz
    FirSharp,
    /// every 16th sample without a filter (as DS5Dongle does)
    Point,
    /// average over 16 samples
    Box,
}

const FIR_TAPS: usize = 193; // 4 ms at 48 kHz
const FIR2_TAPS: usize = 385; // 8 ms at 48 kHz
const HIST: usize = FIR2_TAPS - 1;

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..50 {
        term *= (x / 2.0) / k as f64;
        sum += term * term;
    }
    sum
}

fn fir_kernel_sharp() -> Vec<f32> {
    let (fc, beta) = (1450.0 / 48000.0, 6.0f64);
    let m = (FIR2_TAPS - 1) as f64;
    let mut k: Vec<f64> = (0..FIR2_TAPS)
        .map(|i| {
            let x = i as f64 - m / 2.0;
            let sinc = if x == 0.0 { 2.0 * fc } else { (2.0 * std::f64::consts::PI * fc * x).sin() / (std::f64::consts::PI * x) };
            let r = 2.0 * i as f64 / m - 1.0;
            sinc * bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / bessel_i0(beta)
        })
        .collect();
    let sum: f64 = k.iter().sum();
    k.iter_mut().for_each(|v| *v /= sum);
    k.into_iter().map(|v| v as f32).collect()
}

fn fir_kernel() -> Vec<f32> {
    let fc = 1350.0 / 48000.0;
    let m = (FIR_TAPS - 1) as f32;
    let mut k: Vec<f32> = (0..FIR_TAPS)
        .map(|i| {
            let x = i as f32 - m / 2.0;
            let sinc = if x == 0.0 { 2.0 * fc } else { (2.0 * std::f32::consts::PI * fc * x).sin() / (std::f32::consts::PI * x) };
            let w = 0.42 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / m).cos()
                + 0.08 * (4.0 * std::f32::consts::PI * i as f32 / m).cos(); // Blackman
            sinc * w
        })
        .collect();
    let sum: f32 = k.iter().sum();
    k.iter_mut().for_each(|v| *v /= sum);
    k
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TestSignal {
    HapticLeft,
    HapticRight,
    HapticSweep,
    Speaker,
    /// short "clicks" with both hands: the signal to turn PC control on/off
    Ticks(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TriggerTest {
    Off,
    Resistance,
    Click,
}

#[derive(Default)]
pub struct Stats(Mutex<BTreeMap<&'static str, u64>>);
impl Stats {
    pub fn add(&self, k: &'static str, n: u64) {
        *self.0.lock().entry(k).or_default() += n;
    }
    pub fn inc(&self, k: &'static str) {
        self.add(k, 1)
    }
    pub fn get(&self, k: &'static str) -> u64 {
        self.0.lock().get(k).copied().unwrap_or(0)
    }
    pub fn snapshot(&self) -> BTreeMap<&'static str, u64> {
        self.0.lock().clone()
    }
}

struct Audio {
    blk: Vec<i16>,
    pairs: VecDeque<(Vec<u8>, Option<Vec<u8>>, Instant)>,
    h_last_zero: bool,
    enc: Option<opus::Encoder>,
    dec: Option<opus::Decoder>,
    silent_opus: Vec<u8>,
    spk_streaming: bool,
    last_audio_send: Option<Instant>,
    /// tied to Windows audio: when the next send is due; margin (ms) of the latest packets
    lock_next: Option<Instant>,
    slack: VecDeque<f32>,
    lock_sent: u64,
    /// Auto: we are currently sending full packets (with Opus); when the speaker last had sound
    spk_on: bool,
    spk_last: Option<Instant>,
    h_pkt_counter: u8,
    mic_fifo: VecDeque<i16>,
    mic_started: bool,
    /// Windows keeps the DualSense audio output open (SET_INTERFACE alt 1)
    stream_on: bool,
    burst: Option<(u32, i32, u8)>, // (blocks, peak from the game, peak sent to the controller) of the current pulse
    bursts_logged: u32,
    /// history of channels 3–4 for the FIR (last FIR_TAPS frames)
    hist: Vec<(f32, f32)>,
    fir: Vec<f32>,
    fir2: Vec<f32>,
    /// Haptics recording: (USB 48 kHz s16 2 channels, BT 3 kHz s8 2 channels, tail blocks left)
    dump: Option<(std::fs::File, std::fs::File, u32, usize)>,
    /// Test signal from the UI: 48 kHz, 4 channels (speaker L/R, haptics L/R); mixed into the sound
    /// from the game or, when Windows has not opened the audio output, played instead of it.
    test: VecDeque<[i16; 4]>,
    /// the test signal contains speaker sound
    test_spk: bool,
}

struct State {
    seq: u8,
    features: HashMap<u8, Vec<u8>>,
    latest_input: Option<Vec<u8>>,
    input_t: Instant,
    fresh: bool,
    pending_output: Option<Vec<u8>>,
    last_game_output: Option<Vec<u8>>,
    last_forward: Option<Instant>,
    /// when the allowed 0x80 test command was last forwarded
    last_test_cmd: Option<Instant>,
    headphones: bool,
    spk_mute: bool,
    mic_gain: f32,
    mic_mute: bool,
    mic_active: bool,
    mic_dbg: u8,
    mic_seq: Option<u8>,
    vol: HashMap<(u8, u8), i16>,
}

pub struct Bridge {
    st: Mutex<State>,
    au: Mutex<Audio>,
    link: Mutex<Option<(Host, u16)>>,
    waiters: Mutex<HashMap<u8, Vec<oneshot::Sender<Vec<u8>>>>>,
    pub input_notify: Notify,
    pub stats: Stats,
    in_lat: Mutex<Lat>,
    au_lat: Mutex<Lat>,
    /// haptics strength (f32 as bits; 1.0 = same as over the cable)
    gain: std::sync::atomic::AtomicU32,
    /// controller buffer length (a field in every audio packet); changes on the fly
    buf: std::sync::atomic::AtomicU8,
    /// Do not send sound to the controller speaker/headphones (haptics only, 0x32 packets)
    pub no_speaker: std::sync::atomic::AtomicBool,
    pub resample: Mutex<HapticResample>,
    /// "Haptics filter" switch in the controller state (SetStateData: flag1 bit 5, byte 39 bit 0)
    pub haptic_lpf: Mutex<Option<bool>>,
    /// How many block pairs (10.67 ms each) to collect before starting the stream (margin against stutter)
    pub jitter: std::sync::atomic::AtomicUsize,
    /// send an audio packet as soon as the queue holds enough frames for one packet (not on a timer)
    pub on_ready: std::sync::atomic::AtomicBool,
    /// send on a schedule tied to the arrival of sound from Windows
    pub sync: std::sync::atomic::AtomicBool,
    /// «Quiet haptics»: an event that would round to zero in 8 bits is sent with strength 1 of 127
    pub quiet_floor: std::sync::atomic::AtomicBool,
    /// speaker sound only when there is some: in silence, haptics-only packets (three times less airtime)
    pub spk_auto: std::sync::atomic::AtomicBool,
    /// One frame per packet (every 10.67 ms) instead of two (every 21.33 ms)
    pub single: std::sync::atomic::AtomicBool,
    /// adaptive latency: buffer and frames per packet depend on radio load (ADAPTIVE_*)
    adaptive: std::sync::atomic::AtomicBool,
    /// PC control mode (mouse from the controller)
    pub pc: Mutex<crate::pcmode::PcState>,
    /// PS ×3 turns the controller off ("Turn off with PS × 3" setting)
    pub ps_off: std::sync::atomic::AtomicBool,
    triple: Mutex<crate::pcmode::TripleTap>,
    /// player number for messages (1, 2…)
    pub player: std::sync::atomic::AtomicU8,
    /// how Windows sees this controller (xbox::Persona); changes only between USB sessions
    persona: std::sync::atomic::AtomicU8,
    t0: Instant,
    notes: Mutex<u32>,
}

impl Bridge {
    pub fn new(gain: f32, buf_len: u8) -> Arc<Bridge> {
        let mut enc = opus::Encoder::new(OPUS_BYTES);
        let silent_opus = enc
            .as_mut()
            .and_then(|e| e.encode(&[0i16; OPUS_FRAMES * 2]))
            .unwrap_or_else(|| vec![0; OPUS_BYTES]);
        let mut vol = HashMap::new();
        for k in [(2, 1), (2, 2), (5, 1), (5, 2)] {
            vol.insert(k, 0i16);
        }
        Arc::new(Bridge {
            st: Mutex::new(State {
                seq: 0,
                features: HashMap::new(),
                latest_input: None,
                input_t: Instant::now(),
                fresh: false,
                pending_output: None,
                last_game_output: None,
                last_forward: None,
                last_test_cmd: None,
                headphones: false,
                spk_mute: false,
                mic_gain: 1.0,
                mic_mute: false,
                mic_active: false,
                mic_dbg: 0,
                mic_seq: None,
                vol,
            }),
            au: Mutex::new(Audio {
                blk: Vec::new(),
                pairs: VecDeque::new(),
                h_last_zero: true,
                enc,
                dec: opus::Decoder::new(),
                silent_opus,
                spk_streaming: false,
                last_audio_send: None,
                lock_next: None,
                slack: VecDeque::new(),
                lock_sent: 0,
                spk_on: false,
                spk_last: None,
                h_pkt_counter: 0,
                mic_fifo: VecDeque::new(),
                mic_started: false,
                stream_on: false,
                burst: None,
                bursts_logged: 0,
                dump: None,
                hist: vec![(0.0, 0.0); HIST],
                fir: fir_kernel(),
                fir2: fir_kernel_sharp(),
                test: VecDeque::new(),
                test_spk: false,
            }),
            link: Mutex::new(None),
            waiters: Mutex::new(HashMap::new()),
            input_notify: Notify::new(),
            stats: Stats::default(),
            in_lat: Mutex::new(Lat::default()),
            au_lat: Mutex::new(Lat::default()),
            gain: std::sync::atomic::AtomicU32::new(gain.to_bits()),
            buf: std::sync::atomic::AtomicU8::new(buf_len),
            no_speaker: std::sync::atomic::AtomicBool::new(false),
            resample: Mutex::new(HapticResample::Point),
            haptic_lpf: Mutex::new(None),
            jitter: std::sync::atomic::AtomicUsize::new(2),
            on_ready: std::sync::atomic::AtomicBool::new(false),
            sync: std::sync::atomic::AtomicBool::new(false),
            quiet_floor: std::sync::atomic::AtomicBool::new(false),
            spk_auto: std::sync::atomic::AtomicBool::new(true),
            single: std::sync::atomic::AtomicBool::new(false),
            adaptive: std::sync::atomic::AtomicBool::new(false),
            pc: Mutex::new(Default::default()),
            ps_off: std::sync::atomic::AtomicBool::new(true),
            triple: Mutex::new(Default::default()),
            player: std::sync::atomic::AtomicU8::new(1),
            persona: std::sync::atomic::AtomicU8::new(0),
            t0: Instant::now(),
            notes: Mutex::new(0),
        })
    }

    /// Record haptics to files (for analysis): pulses + 3 blocks after each, up to 8 MB.
    pub fn enable_haptics_dump(&self, dir: &std::path::Path) {
        let _ = std::fs::create_dir_all(dir);
        let a = std::fs::File::create(dir.join("haptics_usb_48k_s16le_2ch.raw"));
        let b = std::fs::File::create(dir.join("haptics_bt_3k_s8_2ch.raw"));
        if let (Ok(a), Ok(b)) = (a, b) {
            self.au.lock().dump = Some((a, b, 0, 0));
            info!("Haptics recording: logs\\haptics_*.raw");
        }
    }

    pub fn has_opus(&self) -> bool {
        self.au.lock().enc.is_some()
    }

    // ------------------------------------------------------------------ BT link
    pub fn attach_link(&self, host: Host, handle: u16) {
        *self.link.lock() = Some((host, handle));
    }
    pub fn detach_link(&self) {
        {
            // link dropped in the middle of PC control: do not leave mouse buttons and keys held down
            let mut pc = self.pc.lock();
            pc.release_all();
            pc.active = false;
        }
        *self.link.lock() = None;
        self.waiters.lock().clear();
    }
    fn link(&self) -> Option<(Host, u16)> {
        self.link.lock().clone()
    }
    /// Address of the connected controller.
    pub fn peer_addr(&self) -> Option<crate::hci::Addr> {
        let (h, hd) = self.link()?;
        h.connection(hd).map(|c| c.0)
    }

    /// Feature report from the cache (read from the controller on connect).
    pub fn feature(&self, rid: u8) -> Option<Vec<u8>> {
        self.st.lock().features.get(&rid).cloned()
    }

    pub fn linked(&self) -> bool {
        self.link().map(|(h, hd)| h.hid_open(hd)).unwrap_or(false)
    }
    pub fn acl_pending(&self) -> usize {
        self.link().map(|(h, hd)| h.acl_pending(hd)).unwrap_or(0)
    }

    fn next_seq(st: &mut State) -> u8 {
        let s = st.seq;
        st.seq = (s + 1) & 0x0F;
        s
    }

    fn send_raw(&self, r: &[u8]) -> bool {
        match self.link() {
            Some((h, hd)) => h.send_interrupt(hd, r),
            None => false,
        }
    }

    // ------------------------------------------------------------------ BT → USB
    pub fn on_bt_interrupt(&self, pdu: &[u8]) {
        if pdu.len() < 3 || pdu[0] != 0xA1 || pdu[1] != 0x31 {
            return;
        }
        let report = &pdu[1..];
        if report[1] & 0x02 != 0 {
            // diagnostics: the first mic packets after enabling: size and header
            {
                let mut st = self.st.lock();
                // byte 3 is the mic packet counter: gaps = lost packets
                if pdu.len() > 3 {
                    let seq = pdu[3];
                    if let Some(prev) = st.mic_seq {
                        let gap = seq.wrapping_sub(prev).wrapping_sub(1);
                        if gap > 0 && gap < 100 {
                            self.stats.add("mic_lost", gap as u64);
                        }
                    }
                    st.mic_seq = Some(seq);
                }
                if st.mic_dbg < 12 {
                    st.mic_dbg += 1;
                    let n = pdu.len().min(12);
                    info!("  [mic packet] {} bytes: {:02x?} … tail {:02x?}", pdu.len(), &pdu[..n], &pdu[pdu.len().saturating_sub(6)..]);
                }
            }
            // this packet carries a mic Opus frame
            if pdu.len() >= 4 + MIC_OPUS_BYTES {
                self.on_mic_packet(&pdu[4..4 + MIC_OPUS_BYTES]);
            }
            return;
        }
        if report.len() != 78 || !crc_ok(IN_SEED, report) {
            self.stats.inc("bt_in_bad");
            return;
        }
        self.stats.inc("bt_in");
        let hp = report[55] & 0x01 != 0;
        let mut input = Vec::with_capacity(64);
        input.push(0x01);
        input.extend_from_slice(&report[2..65]);
        {
            let mut st = self.st.lock();
            if hp != st.headphones {
                st.headphones = hp;
                info!("  headphones {}", if hp { "connected" } else { "disconnected" });
            }
            st.latest_input = Some(input.clone());
            st.input_t = Instant::now();
            st.fresh = true;
        }
        if self.ps_off.load(std::sync::atomic::Ordering::Relaxed) && self.triple.lock().feed(&input, Instant::now()) {
            self.power_off_by_gesture();
        }
        let toggled = self.pc.lock().process(&input);
        if let Some(on) = toggled {
            let p = self.player.load(std::sync::atomic::Ordering::Relaxed);
            info!("P{p}: PC control {}", if on { "on" } else { "off" });
            crate::ui::event(
                crate::ui::Kind::Info,
                if on {
                    format!("P{p}: PC control on — sticks/touchpad move the mouse; the game sees an idle controller.")
                } else {
                    format!("P{p}: PC control off — back to the game.")
                },
            );
            self.play_test(TestSignal::Ticks(if on { 2 } else { 1 }));
        }
        self.input_notify.notify_one();
    }

    /// PS ×3: a short click as confirmation, then drop the link; the DualSense powers off.
    fn power_off_by_gesture(&self) {
        let p = self.player.load(std::sync::atomic::Ordering::Relaxed);
        info!("P{p}: PS ×3: turning the controller off");
        crate::ui::event(crate::ui::Kind::Info, format!("P{p}: PS pressed 3 times — turning the controller off."));
        self.play_test(TestSignal::Ticks(1));
        let (Some((h, hd)), Ok(rt)) = (self.link(), tokio::runtime::Handle::try_current()) else { return };
        rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(250)).await; // so the click has time to play
            h.disconnect(hd, 0x13).await;
        });
    }

    /// Latest input for USB (and clears the "fresh" mark).
    pub fn take_input(&self, only_fresh: bool) -> Option<Vec<u8>> {
        let mut st = self.st.lock();
        if only_fresh && !st.fresh {
            return None;
        }
        if st.fresh {
            self.in_lat.lock().add(st.input_t.elapsed());
        }
        st.fresh = false;
        let mut v = st.latest_input.clone();
        drop(st);
        if let Some(d) = v.as_mut() {
            self.pc.lock().filter(d);
        }
        v
    }

    pub fn is_fresh(&self) -> bool {
        self.st.lock().fresh
    }

    pub fn on_bt_control(&self, pdu: &[u8]) {
        if pdu.len() >= 2 && pdu[0] == 0xA3 {
            let rid = pdu[1];
            self.st.lock().features.insert(rid, pdu[1..].to_vec());
            for w in self.waiters.lock().remove(&rid).unwrap_or_default() {
                let _ = w.send(pdu[1..].to_vec());
            }
        }
    }

    pub async fn fetch_feature(&self, rid: u8, timeout: Duration) -> Option<Vec<u8>> {
        let (h, hd) = self.link()?;
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().entry(rid).or_default().push(tx);
        if !h.send_control(hd, &[0x43, rid]) {
            return None;
        }
        tokio::time::timeout(timeout, rx).await.ok()?.ok()
    }

    pub fn has_feature(&self, rid: u8) -> bool {
        self.st.lock().features.contains_key(&rid)
    }

    pub async fn get_feature_for_usb(&self, rid: u8, wlen: usize) -> Vec<u8> {
        self.stats.inc("usb_get_feature");
        if rid == 0x81 {
            // Reply to a test command. If there was no command: like a wired controller,
            // 0x81 and zeros, immediately, without a radio request.
            let pending = self.st.lock().last_test_cmd.map(|t| t.elapsed() < Duration::from_secs(2)).unwrap_or(false);
            if !pending {
                let mut d = vec![0u8; 64];
                d[0] = 0x81;
                d.truncate(wlen);
                return d;
            }
        }
        let live = rid == 0x81 || (0x70..0x7C).contains(&rid);
        let mut data = None;
        if live || !self.has_feature(rid) {
            data = self.fetch_feature(rid, Duration::from_millis(250)).await;
        }
        let mut d = data
            .or_else(|| self.st.lock().features.get(&rid).cloned())
            .unwrap_or_else(|| vec![rid]);
        if FEATURE_CRC_TRAILER.contains(&rid) && d.len() > 4 {
            let n = d.len();
            d[n - 4..].fill(0);
        }
        if rid == 0x0B {
            d.truncate(FEATURE_0B_WIRED_LEN);
        }
        d.truncate(wlen);
        if let Some((tr, t)) = crate::trace::get() {
            tr.feature_get(t, rid, d.len());
        }
        d
    }

    pub fn set_feature_from_usb(&self, data: &[u8]) {
        if data.len() < 5 {
            return;
        }
        let allowed = data[0] == 0x80 && TEST_COMMAND_ALLOWLIST.contains(&(data[1], data[2]));
        if !allowed {
            self.stats.inc("usb_set_feature_skipped");
            if self.stats.get("usb_set_feature_skipped") <= 5 {
                if data[0] == 0x80 {
                    info!("  program sent test command 0x80 {:02x}/{:02x}: NOT forwarding (not on the safe list)", data[1], data[2]);
                } else {
                    info!("  program sent feature {:#04x} ({} bytes): NOT forwarding", data[0], data.len());
                }
            }
            return;
        }
        self.st.lock().last_test_cmd = Some(Instant::now());
        info!("  test command 0x80 {:02x}/{:02x} → controller", data[1], data[2]);
        let mut body = vec![0x53];
        body.extend_from_slice(data);
        // the CRC is computed over [0x53] + data without the last 4 bytes
        let n = body.len() - 4;
        let c = ds5::crc32(0x53, &body[1..n]);
        body[n..].copy_from_slice(&c.to_le_bytes());
        if let Some((h, hd)) = self.link() {
            h.send_control(hd, &body);
        }
    }

    // ------------------------------------------------------------------ USB → BT: output
    pub fn on_usb_output(&self, data: &[u8]) {
        if let Some((tr, t)) = crate::trace::get() {
            if data.first() == Some(&0x02) {
                tr.out_report(t, data);
            }
        }
        if data.first() != Some(&0x02) {
            self.stats.inc("usb_out_other");
            return;
        }
        self.stats.inc("usb_out");
        // Steam and some games send ~100 identical output reports per second. Unchanged ones
        // are forwarded at most once per 500 ms, leaving the airtime for haptics.
        {
            let mut st = self.st.lock();
            let same = st.last_game_output.as_deref() == Some(data);
            let recent = st.last_forward.map(|t| t.elapsed() < Duration::from_millis(500)).unwrap_or(false);
            if same && recent {
                drop(st);
                self.stats.inc("usb_out_dup");
                return;
            }
            st.last_forward = Some(Instant::now());
        }
        let mut r = vec![0u8; 78];
        r[0] = 0x31;
        r[2] = 0x10;
        let n = (data.len() - 1).min(47);
        r[3..3 + n].copy_from_slice(&data[1..1 + n]);
        {
            let mut st = self.st.lock();
            st.last_game_output = Some(data.to_vec());
            st.pending_output = Some(r);
        }
        if self.stats.get("usb_out") <= 3 {
            info!("  game → controller output: {:02x?} …", &data[..data.len().min(12)]);
        }
        self.flush_output();
    }

    pub fn flush_output(&self) {
        if self.link().is_none() {
            return;
        }
        if self.acl_pending() > 4 {
            self.stats.inc("usb_out_deferred");
            return;
        }
        let r = {
            let mut st = self.st.lock();
            let Some(mut r) = st.pending_output.take() else { return };
            r[1] = Self::next_seq(&mut st) << 4;
            seal(OUT_SEED, &mut r);
            r
        };
        if self.send_raw(&r) {
            self.stats.inc("bt_out");
        }
    }

    /// After a reconnect: restore the state from the game or set a blue light bar.
    /// After a reconnect: restore the state from the game or set the color and player number.
    pub fn restore_output_player(&self, rgb: (u8, u8, u8), leds: u8) {
        let last = {
            let mut st = self.st.lock();
            st.last_forward = None;
            st.last_game_output.clone()
        };
        match last {
            Some(d) => self.on_usb_output(&d),
            None => {
                let seq = Self::next_seq(&mut self.st.lock());
                self.send_raw(&ds5::lightbar_report(seq, rgb, leds, true));
            }
        }
    }

    pub fn persona(&self) -> crate::xbox::Persona {
        crate::xbox::Persona::from_u8(self.persona.load(std::sync::atomic::Ordering::Relaxed))
    }
    pub fn set_persona(&self, p: crate::xbox::Persona) {
        self.persona.store(p.to_u8(), std::sync::atomic::Ordering::Relaxed);
    }

    /// Rumble from the game in Xbox 360 mode → DualSense vibration (through the normal output-report path).
    pub fn set_rumble(&self, large: u8, small: u8) {
        self.on_usb_output(&crate::xbox::dualsense_rumble_report(large, small));
    }

    /// Battery charge: (percent, charging) from the latest input.
    pub fn battery(&self) -> Option<(u8, bool)> {
        let st = self.st.lock();
        let inp = st.latest_input.as_ref()?;
        let b = *inp.get(53)?;
        Some((((b & 0x0F) * 10 + 5).min(100), b >> 4 == 1))
    }

    pub fn restore_output(&self) {
        let last = {
            let mut st = self.st.lock();
            st.last_forward = None; // after a reconnect: must forward
            st.last_game_output.clone()
        };
        match last {
            Some(d) => self.on_usb_output(&d),
            None => {
                let seq = Self::next_seq(&mut self.st.lock());
                self.send_raw(&ds5::lightbar_report(seq, (0, 0, 255), 0x04, true));
            }
        }
    }

    pub fn send_lightbar(&self, rgb: (u8, u8, u8), leds: u8) {
        let seq = Self::next_seq(&mut self.st.lock());
        self.send_raw(&ds5::lightbar_report(seq, rgb, leds, false));
    }

    // ------------------------------------------------------------------ controller state
    fn send_state(&self, f0: u8, f1: u8, fields: &[(usize, u8)]) {
        let mut r = vec![0u8; 78];
        r[0] = 0x31;
        r[2] = 0x10;
        r[3] = f0;
        r[4] = f1;
        for &(off, v) in fields {
            r[3 + off] = v;
        }
        r[1] = Self::next_seq(&mut self.st.lock()) << 4;
        seal(OUT_SEED, &mut r);
        self.send_raw(&r);
    }

    /// Speaker/headphones volume and mute: the way the PS5 does it, through the controller state
    /// (Windows slider −60…0 dB → 40…100).
    pub fn apply_audio_state(&self) {
        let (vol, bits) = {
            let st = self.st.lock();
            let v = (100.0 + st.vol[&(2, 2)] as f32 / 256.0).round().clamp(0.0, 100.0) as u8;
            let bits = if st.spk_mute { 0x20 | 0x40 } else { 0 } | if st.mic_mute { 0x10 } else { 0 };
            (v, bits)
        };
        // AllowHeadphoneVolume | AllowSpeakerVolume | AllowAudioControl; AllowAudioMute;
        // MicSelect=auto + NoiseCancelEnable (without it the speaker is quieter)
        match *self.haptic_lpf.lock() {
            Some(on) => self.send_state(
                0x10 | 0x20 | 0x80,
                0x02 | 0x20, // + AllowHapticLowPassFilter
                &[(4, vol), (5, vol), (7, 0x08), (9, bits), (39, on as u8)],
            ),
            None => self.send_state(0x10 | 0x20 | 0x80, 0x02, &[(4, vol), (5, vol), (7, 0x08), (9, bits)]),
        }
        self.stats.inc("audio_state_sent");
    }

    pub fn set_volume(&self, unit: u8, cs: u8, data: &[u8]) {
        {
            let mut st = self.st.lock();
            let mut mute = None;
            if cs == 1 && !data.is_empty() {
                st.vol.insert((unit, 1), data[0] as i16);
                mute = Some(data[0] != 0);
            } else if cs == 2 && data.len() >= 2 {
                st.vol.insert((unit, 2), i16::from_le_bytes([data[0], data[1]]));
            } else {
                return;
            }
            let db = st.vol[&(unit, 2)] as f32 / 256.0;
            if unit == 2 {
                if let Some(m) = mute {
                    st.spk_mute = m;
                }
            } else {
                st.mic_gain = 10f32.powf(db / 20.0);
                if let Some(m) = mute {
                    st.mic_mute = m;
                }
            }
        }
        if unit == 2 {
            self.stats.inc("spk_volume_changes");
        }
        self.apply_audio_state();
    }

    pub fn get_volume(&self, unit: u8, cs: u8) -> i16 {
        self.st.lock().vol.get(&(unit, cs)).copied().unwrap_or(0)
    }

    // ------------------------------------------------------------------ mic
    pub fn mic_active(&self) -> bool {
        self.st.lock().mic_active
    }

    pub fn send_mic_state(&self) {
        let on = self.mic_active();
        let mut r = vec![0u8; 142];
        r[0] = 0x32;
        r[1] = Self::next_seq(&mut self.st.lock()) << 4;
        r[2] = 0x91;
        r[3] = 1;
        r[4] = if on { 0b11 } else { 0b10 };
        seal(OUT_SEED, &mut r);
        self.send_raw(&r);
    }

    pub fn set_mic_active(&self, on: bool) {
        {
            let mut st = self.st.lock();
            if st.mic_active == on {
                return;
            }
            st.mic_active = on;
            st.mic_dbg = 0;
        }
        {
            let mut au = self.au.lock();
            au.mic_fifo.clear();
            au.mic_started = false;
        }
        info!("  controller mic: {}", if on { "on" } else { "off" });
        self.send_mic_state();
    }

    fn on_mic_packet(&self, payload: &[u8]) {
        self.stats.inc("mic_pkts");
        let (active, mute, gain) = {
            let st = self.st.lock();
            (st.mic_active, st.mic_mute, st.mic_gain)
        };
        if !active {
            return;
        }
        let mut au = self.au.lock();
        let Some(dec) = au.dec.as_mut() else { return };
        let Some(mut pcm) = dec.decode(payload) else {
            self.stats.inc("mic_decode_err");
            return;
        };
        if mute {
            pcm.iter_mut().for_each(|v| *v = 0);
        } else if gain != 1.0 {
            pcm.iter_mut().for_each(|v| *v = (*v as f32 * gain).clamp(-32768.0, 32767.0) as i16);
        }
        au.mic_fifo.extend(pcm);
        if au.mic_fifo.len() > MIC_MAX {
            let drop = au.mic_fifo.len() - MIC_TRIM_TO;
            au.mic_fifo.drain(..drop);
            self.stats.inc("mic_trimmed");
        }
    }

    /// `n` mono samples for USB; silence until the buffer has filled.
    pub fn take_mic(&self, n: usize) -> Vec<i16> {
        let mut au = self.au.lock();
        if !au.mic_started {
            if au.mic_fifo.len() < MIC_PREBUFFER {
                return vec![0; n];
            }
            au.mic_started = true;
        }
        if au.mic_fifo.len() < n {
            au.mic_started = false;
            self.stats.inc("mic_underrun");
            return vec![0; n];
        }
        au.mic_fifo.drain(..n).collect()
    }

    // ------------------------------------------------------------------ audio → haptics/speaker
    pub fn feed_audio(&self, pkt: &[u8]) {
        if let Some((tr, t)) = crate::trace::get() {
            tr.audio(t, pkt);
        }
        let n = pkt.len() / 8 * 8;
        let mut au = self.au.lock();
        if au.test.is_empty() {
            au.blk.extend(pkt[..n].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
        } else {
            for fr in pkt[..n].chunks_exact(8) {
                let t = au.test.pop_front().unwrap_or_default();
                for c in 0..4 {
                    let v = i16::from_le_bytes([fr[2 * c], fr[2 * c + 1]]);
                    au.blk.push(v.saturating_add(t[c]));
                }
            }
            if au.test.is_empty() {
                au.test_spk = false;
            }
        }
        while au.blk.len() >= BLOCK_FRAMES * 4 {
            let block: Vec<i16> = au.blk.drain(..BLOCK_FRAMES * 4).collect();
            self.process_block(&mut au, &block);
        }
    }

    fn process_block(&self, au: &mut Audio, v: &[i16]) {
        // haptics: channels 3–4, 48 kHz → 3 kHz (every 16th frame). By default (Authentic) —
        // WITHOUT a filter, like the wired DualSense itself: it also takes 3 kHz without a filter (DS5Dongle measurements,
        // A/B by accelerometer: the difference is ~1.5 dB), so anything above 1.5 kHz aliases into "graininess".
        // Smooth: FIR up to 1350 Hz: softer, but rough textures are ~6 dB weaker (our measurement).
        let g = self.gain() * 127.0 / 32768.0;
        let mut h = vec![0u8; FRAME_BYTES];
        let mut raw_peak = 0i32;
        let mut raw_ch = [0i32; 2];
        for f in 0..BLOCK_FRAMES {
            raw_ch[0] = raw_ch[0].max((v[f * 4 + 2] as i32).abs());
            raw_ch[1] = raw_ch[1].max((v[f * 4 + 3] as i32).abs());
        }
        raw_peak = raw_peak.max(raw_ch[0]).max(raw_ch[1]);
        let mut pre = [[0f32; FRAME_BYTES / 2]; 2]; // before rounding (for "Quiet haptics")
        let mode = *self.resample.lock();
        // history + this block (for the FIR)
        let n_hist = au.hist.len();
        let mut x: Vec<(f32, f32)> = Vec::with_capacity(n_hist + BLOCK_FRAMES);
        x.extend_from_slice(&au.hist);
        x.extend((0..BLOCK_FRAMES).map(|f| (v[f * 4 + 2] as f32, v[f * 4 + 3] as f32)));
        for i in 0..FRAME_BYTES / 2 {
            let f = i * HAPTIC_DECIM; // frame within the block
            let (a, b) = match mode {
                HapticResample::Point => x[n_hist + f],
                HapticResample::Box => {
                    let (mut a, mut b) = (0.0, 0.0);
                    for k in 0..HAPTIC_DECIM {
                        a += x[n_hist + f + k].0;
                        b += x[n_hist + f + k].1;
                    }
                    (a / HAPTIC_DECIM as f32, b / HAPTIC_DECIM as f32)
                }
                HapticResample::Fir | HapticResample::FirSharp => {
                    // output is delayed by (taps-1)/2 frames: 2 or 4 ms
                    let ker = if mode == HapticResample::Fir { &au.fir } else { &au.fir2 };
                    let end = n_hist + f; // last frame of the window
                    let (mut a, mut b) = (0.0, 0.0);
                    for (k, c) in ker.iter().enumerate() {
                        let s = x[end + 1 - ker.len() + k];
                        a += s.0 * c;
                        b += s.1 * c;
                    }
                    (a, b)
                }
            };
            pre[0][i] = a * g;
            pre[1][i] = b * g;
            h[2 * i] = ((a * g).round() as i32).clamp(-128, 127) as i8 as u8;
            h[2 * i + 1] = ((b * g).round() as i32).clamp(-128, 127) as i8 as u8;
        }
        // "Quiet haptics": the game sends an event (> −60 dBFS), but in 8 bits it would all become zero:
        // raise its strongest samples to ±1 (the smallest step), leave the rest at zero.
        if self.quiet_floor.load(std::sync::atomic::Ordering::Relaxed) {
            for ch in 0..2 {
                let all_zero = (0..FRAME_BYTES / 2).all(|i| h[2 * i + ch] == 0);
                if raw_ch[ch] > 32 && all_zero {
                    let pk = pre[ch].iter().fold(0f32, |m, v| m.max(v.abs()));
                    if pk > 0.0 {
                        for i in 0..FRAME_BYTES / 2 {
                            let x = pre[ch][i];
                            if x.abs() >= pk * 0.5 {
                                h[2 * i + ch] = (if x > 0.0 { 1i8 } else { -1i8 }) as u8;
                            }
                        }
                        self.stats.inc("h_quiet_lifted");
                    }
                }
            }
        }
        let keep = x.len() - n_hist;
        au.hist = x[keep..].to_vec();
        let out_peak = h.iter().map(|&b| (b as i8).unsigned_abs()).max().unwrap_or(0);
        self.track_burst(au, raw_peak, out_peak);
        if let Some((fa, fb, tail, written)) = au.dump.as_mut() {
            use std::io::Write;
            if raw_peak > 32 {
                *tail = 3;
            }
            if *tail > 0 && *written < 8 << 20 {
                if raw_peak <= 32 {
                    *tail -= 1;
                }
                let mut buf = Vec::with_capacity(BLOCK_FRAMES * 4);
                for f in 0..BLOCK_FRAMES {
                    buf.extend_from_slice(&v[f * 4 + 2].to_le_bytes());
                    buf.extend_from_slice(&v[f * 4 + 3].to_le_bytes());
                }
                let _ = fa.write_all(&buf);
                let _ = fb.write_all(&h);
                *written += buf.len();
            }
        }
        // speaker/headphones: channels 1–2 → 512→480 samples → Opus
        let spk_mute = self.st.lock().spk_mute;
        // Auto: is there anything on the speaker (threshold −54 dBFS; the game's noise "dust" does not count)
        {
            let mut spk_peak = 0i32;
            for f in 0..BLOCK_FRAMES {
                spk_peak = spk_peak.max((v[f * 4] as i32).abs()).max((v[f * 4 + 1] as i32).abs());
            }
            let now = Instant::now();
            if spk_peak > 64 && !spk_mute {
                au.spk_last = Some(now);
                if !au.spk_on {
                    au.spk_on = true;
                    if self.stats.get("spk_auto_on") < 20 {
                        info!("  speaker: sound present, full packets (haptics + sound)");
                    }
                    self.stats.inc("spk_auto_on");
                }
            } else if au.spk_on && au.spk_last.map(|t| now - t > Duration::from_secs(2)).unwrap_or(true) {
                au.spk_on = false;
                if self.stats.get("spk_auto_off") < 20 {
                    info!("  speaker: 2 s of silence, haptics only");
                }
                self.stats.inc("spk_auto_off");
            }
        }
        let mut opus_frame = None;
        // encode every block (silence too): a continuous Opus stream, as in DS5Dongle
        if (au.stream_on || au.test_spk) && !self.no_speaker.load(std::sync::atomic::Ordering::Relaxed) {
            if let Some(enc) = au.enc.as_mut() {
                let mut out = vec![0i16; OPUS_FRAMES * 2];
                let step = BLOCK_FRAMES as f32 / OPUS_FRAMES as f32;
                for j in 0..if spk_mute { 0 } else { OPUS_FRAMES } {
                    let x = j as f32 * step;
                    let i0 = x as usize;
                    let i1 = (i0 + 1).min(BLOCK_FRAMES - 1);
                    let f = x - i0 as f32;
                    for c in 0..2 {
                        let a = v[i0 * 4 + c] as f32;
                        let b = v[i1 * 4 + c] as f32;
                        out[2 * j + c] = (a + (b - a) * f).clamp(-32768.0, 32767.0) as i16;
                    }
                }
                match enc.encode(&out) {
                    Some(o) => {
                        opus_frame = Some(o);
                        self.stats.inc("spk_frames");
                    }
                    None => self.stats.inc("spk_encode_err"),
                }
            }
        }
        au.pairs.push_back((h, opus_frame, Instant::now()));
        self.stats.inc("h_frames_in");
        if au.pairs.len() > AUDIO_MAX_QUEUE {
            // no controller (disconnected, virtual device still in Windows): these are not losses
            let counted = self.linked();
            while au.pairs.len() > AUDIO_TRIM_TO {
                au.pairs.pop_front();
                if counted {
                    self.stats.inc("h_dropped");
                }
            }
        }
    }

    /// DualSense audio output in Windows opened/closed.
    pub fn set_audio_stream(&self, on: bool) {
        self.au.lock().stream_on = on;
        if !on {
            self.reset_audio();
        }
    }

    /// Haptics pulse log (first 80): what came from the game over USB and what went to the controller.
    fn track_burst(&self, au: &mut Audio, raw_peak: i32, out_peak: u8) {
        let active = raw_peak > 32; // > −60 dBFS
        match (&mut au.burst, active) {
            (None, false) => {}
            (None, true) => au.burst = Some((1, raw_peak, out_peak)),
            (Some((n, rp, op)), true) => {
                *n += 1;
                *rp = (*rp).max(raw_peak);
                *op = (*op).max(out_peak);
            }
            (Some((n, rp, op)), false) => {
                let (n, rp, op) = (*n, *rp, *op);
                au.burst = None;
                self.stats.inc("h_bursts");
                if op == 0 {
                    self.stats.inc("h_bursts_lost");
                }
                au.bursts_logged += 1;
                if au.bursts_logged <= 80 {
                    info!(
                        "  [haptics {:7.2} s] pulse from game: {:.0} ms, peak {:.0} dBFS → controller peak {op} of 127{}",
                        self.t0.elapsed().as_secs_f32(),
                        n as f32 * 10.67,
                        20.0 * (rp as f32 / 32768.0).log10(),
                        if op == 0 { "  !! LOST" } else { "" }
                    );
                }
            }
        }
    }

    pub fn reset_audio(&self) {
        let silence_needed = {
            let mut au = self.au.lock();
            au.pairs.clear();
            au.blk.clear();
            au.spk_on = false;
            au.spk_last = None;
            !au.h_last_zero
        };
        if silence_needed {
            let mut au = self.au.lock();
            self.send_haptics(&mut au, &[0u8; 2 * FRAME_BYTES]);
        }
    }

    fn audio_header(&self, r: &mut [u8], nflags: u8, flags: u8) {
        let mut st = self.st.lock();
        r[1] = Self::next_seq(&mut st) << 4;
        r[2] = 0x91; // block 0x11: audio settings
        r[3] = nflags;
        r[4] = flags | if st.mic_active { 1 } else { 0 };
    }

    fn headphones(&self) -> bool {
        self.st.lock().headphones
    }

    /// 0x32: haptics only (2 frames).
    fn send_haptics(&self, au: &mut Audio, frames: &[u8]) {
        let mut r = vec![0u8; 142];
        r[0] = 0x32;
        self.audio_header(&mut r, 4, 0b0110_0110);
        r[5] = self.buf_len();
        r[6] = self.buf_len();
        r[7] = au.h_pkt_counter;
        au.h_pkt_counter = au.h_pkt_counter.wrapping_add(2);
        r[8] = 0x12 | 0x40 | 0x80;
        r[9] = FRAME_BYTES as u8;
        r[10..10 + frames.len()].copy_from_slice(frames);
        seal(OUT_SEED, &mut r);
        self.send_raw(&r);
        au.h_last_zero = frames.iter().all(|&b| b == 0);
        self.stats.inc("h_sent");
    }

    /// 0x32: haptics only, 1 frame.
    fn send_haptics_single(&self, au: &mut Audio, frame: &[u8]) {
        let mut r = vec![0u8; 142];
        r[0] = 0x32;
        self.audio_header(&mut r, 4, 0b0110_0110);
        r[5] = self.buf_len();
        r[6] = self.buf_len();
        r[7] = au.h_pkt_counter;
        au.h_pkt_counter = au.h_pkt_counter.wrapping_add(1);
        r[8] = 0x12 | 0x80;
        r[9] = FRAME_BYTES as u8;
        r[10..10 + frame.len()].copy_from_slice(frame);
        seal(OUT_SEED, &mut r);
        self.send_raw(&r);
        au.h_last_zero = frame.iter().all(|&b| b == 0);
        self.stats.inc("h_sent");
    }

    /// Audio tick period: 10.67 ms (1 frame per packet) or 21.33 ms (2 frames).
    pub fn period(&self) -> Duration {
        if self.single.load(std::sync::atomic::Ordering::Relaxed) {
            HAPTIC_PERIOD / 2
        } else {
            HAPTIC_PERIOD
        }
    }

    /// 0x39: 2 haptics frames + 2 Opus frames of speaker/headphones.
    fn send_audio(&self, au: &mut Audio, frames: &[u8], o1: &[u8], o2: &[u8]) {
        let mut r = vec![0u8; 547];
        r[0] = 0x39;
        self.audio_header(&mut r, 6, 0b0111_1110);
        r[5..9].fill(self.buf_len());
        // frame counter: the same for all packet kinds (number of the first frame)
        r[9] = au.h_pkt_counter;
        au.h_pkt_counter = au.h_pkt_counter.wrapping_add(2);
        r[10] = 0x12 | 0x40 | 0x80;
        r[11] = FRAME_BYTES as u8;
        r[12..12 + 2 * FRAME_BYTES].copy_from_slice(frames);
        r[140] = if self.headphones() { 0x16 } else { 0x13 } | 0x40 | 0x80;
        r[141] = OPUS_BYTES as u8;
        r[142..142 + OPUS_BYTES].copy_from_slice(o1);
        r[142 + OPUS_BYTES..142 + 2 * OPUS_BYTES].copy_from_slice(o2);
        seal(OUT_SEED, &mut r);
        self.send_raw(&r);
        au.h_last_zero = frames.iter().all(|&b| b == 0);
        self.stats.inc("spk_sent");
    }

    /// 0x36: 1 haptics frame + 1 Opus frame, for when the buffer holds only one pair.
    fn send_audio_single(&self, au: &mut Audio, frame: &[u8], o: &[u8]) {
        let mut r = vec![0u8; 398];
        r[0] = 0x36;
        self.audio_header(&mut r, 7, 0b1111_1110);
        r[5..10].fill(self.buf_len());
        r[10] = au.h_pkt_counter;
        au.h_pkt_counter = au.h_pkt_counter.wrapping_add(1);
        r[11] = 0x12 | 0x80;
        r[12] = FRAME_BYTES as u8;
        r[13..13 + FRAME_BYTES].copy_from_slice(frame);
        r[77] = if self.headphones() { 0x16 } else { 0x13 } | 0x80;
        r[78] = OPUS_BYTES as u8;
        r[79..79 + OPUS_BYTES].copy_from_slice(o);
        seal(OUT_SEED, &mut r);
        self.send_raw(&r);
        self.stats.inc("spk_sent_single");
    }

    fn timing_note(&self, au: &Audio, what: &str) {
        self.stats.inc("timing_notes");
        let mut n = self.notes.lock();
        *n += 1;
        if *n <= 60 {
            info!("  [audio {:7.2} s] {what} (in buffer {})", self.t0.elapsed().as_secs_f32(), au.pairs.len());
        }
    }

    fn note_send(&self, au: &mut Audio) {
        let now = Instant::now();
        if au.spk_streaming {
            if let Some(last) = au.last_audio_send {
                let gap = now - last;
                if gap > self.period() * 3 / 2 {
                    self.stats.inc("spk_late");
                    self.timing_note(au, &format!("gap between audio packets {} ms", gap.as_millis()));
                }
            }
        }
        au.last_audio_send = Some(now);
    }

    /// One audio tick (every 21.33 ms): haptics and sound to the controller.
    ///
    /// As in DS5Dongle: while Windows keeps the audio output open, the packet kind does not change:
    /// always "haptics + sound" (0x39, with silence when there is no sound), or always "haptics
    /// only" (0x32, with --no-speaker). Switching between them mid-stream (a menu click sound
    /// + the click vibration at the same time) confused the controller, and short vibrations were lost.
    pub fn audio_tick(&self) {
        self.flush_output();
        if !self.linked() {
            return;
        }
        let pending = self.acl_pending();
        let mut au = self.au.lock();
        let au = &mut *au;
        use std::sync::atomic::Ordering::Relaxed;
        if self.adaptive.load(Relaxed) {
            // do not reset the send schedule: lock_gate adjusts the phase to the new step itself
            let busy = self.radio_busy(au);
            let (buf, single) = if busy { ADAPTIVE_SAFE } else { ADAPTIVE_FAST };
            if self.single.load(Relaxed) != single || self.buf.load(Relaxed) != buf {
                self.single.store(single, Relaxed);
                self.buf.store(buf, Relaxed);
                self.stats.inc("adaptive_switch");
                if self.stats.get("adaptive_switch") <= 30 {
                    info!(
                        "  haptics: {}",
                        if busy { "speaker / mic active: buffer 64, 2 frames per packet (reliable)" } else { "haptics only: buffer 40, 1 frame per packet (like the cable)" }
                    );
                }
            }
        }
        let single = self.single.load(Relaxed);
        let per_pkt = if single { 1 } else { 2 };
        // UI test when the game/Windows is not sending sound: feed it in blocks ourselves
        if !au.stream_on && !au.test.is_empty() {
            for _ in 0..per_pkt {
                let mut block = Vec::with_capacity(BLOCK_FRAMES * 4);
                for _ in 0..BLOCK_FRAMES {
                    block.extend_from_slice(&au.test.pop_front().unwrap_or_default());
                }
                self.process_block(au, &block);
            }
        }
        let test_spk = au.test_spk;
        if au.test.is_empty() && au.pairs.is_empty() {
            au.test_spk = false;
        }
        let speaker_mode = (au.stream_on || test_spk)
            && au.enc.is_some()
            && !self.no_speaker.load(Relaxed)
            && (au.spk_on || test_spk || !self.spk_auto.load(Relaxed));
        // tied to Windows audio (see lock_gate)
        if !au.stream_on {
            au.lock_next = None;
        }
        if self.sync.load(Relaxed) && au.stream_on && !self.lock_gate(au, per_pkt) {
            return;
        }
        // "as soon as ready" mode: the audio stream wakes us every millisecond; send when there are enough frames for a packet
        if self.on_ready.load(Relaxed) && au.stream_on && !self.sync.load(Relaxed) {
            if au.pairs.len() < per_pkt {
                return;
            }
            au.spk_streaming = true;
        }
        // jitter buffer: at stream start wait for N pairs (default 3, ~32 ms margin)
        if !au.spk_streaming {
            if au.pairs.len() < self.jitter.load(Relaxed).max(per_pkt) {
                return;
            }
            au.spk_streaming = true;
            au.last_audio_send = None;
        }
        if au.pairs.len() < per_pkt {
            if au.stream_on {
                self.stats.inc("spk_underflow");
                self.timing_note(au, "audio buffer empty: tick skipped");
            }
            if au.pairs.is_empty() {
                au.spk_streaming = false; // will build up the margin again
            }
            return;
        }
        if pending > 4 {
            for _ in 0..per_pkt {
                au.pairs.pop_front();
            }
            self.stats.add("h_dropped", per_pkt as u64);
            self.timing_note(au, &format!("dongle busy (ACL {pending}): packet skipped"));
            return;
        }
        if single {
            let (h1, o1, t1) = au.pairs.pop_front().unwrap();
            self.au_lat.lock().add(t1.elapsed());
            if speaker_mode {
                self.note_send(au);
                let o = o1.unwrap_or_else(|| au.silent_opus.clone());
                self.send_audio_single(au, &h1, &o);
            } else if !(h1.iter().all(|&b| b == 0) && au.h_last_zero && !au.stream_on) {
                self.send_haptics_single(au, &h1);
            }
            return;
        }
        let (h1, o1, t1) = au.pairs.pop_front().unwrap();
        let (h2, o2, _) = au.pairs.pop_front().unwrap();
        let mut frames = h1;
        frames.extend_from_slice(&h2);
        if speaker_mode {
            self.note_send(au);
            self.au_lat.lock().add(t1.elapsed());
            let s = au.silent_opus.clone();
            let a = o1.unwrap_or_else(|| s.clone());
            let b = o2.unwrap_or(s);
            self.send_audio(au, &frames, &a, &b);
            return;
        }
        // Skip silence only when Windows has closed the audio output.
        if frames.iter().all(|&b| b == 0) && au.h_last_zero && !au.stream_on {
            self.stats.inc("h_silent_skipped");
            return;
        }
        self.au_lat.lock().add(t1.elapsed());
        self.send_haptics(au, &frames);
    }

    /// Tying sending to the sound from Windows. A packet goes on a schedule with a 21.33 ms step,
    /// and the schedule phase is adjusted so that the margin between "packet ready" and "send"
    /// over the last ~5 s is ≈1 ms. If it was late, wait (up to 15 ms) and shift the phase later.
    /// true: time to send now.
    fn lock_gate(&self, au: &mut Audio, per_pkt: usize) -> bool {
        const START_MARGIN: Duration = Duration::from_millis(8);
        const MAX_WAIT: Duration = Duration::from_millis(15);
        const TARGET_MS: f32 = 1.0;
        const WINDOW: usize = 256;
        let now = Instant::now();
        let period = self.period();
        let Some(due) = au.lock_next else {
            // stream start: first send = first packet ready + margin
            if au.pairs.len() < per_pkt {
                return false;
            }
            au.lock_next = Some(au.pairs[per_pkt - 1].2 + START_MARGIN);
            au.slack.clear();
            au.spk_streaming = true;
            return false;
        };
        if now < due {
            return false;
        }
        if au.pairs.len() < per_pkt {
            if now - due > MAX_WAIT {
                // frames never arrived: skip the tick, keep the phase
                au.lock_next = Some(due + period);
                self.stats.inc("lock_skip");
                self.timing_note(au, "sync: frames did not arrive, tick skipped");
            }
            return false;
        }
        let ready_t = au.pairs[per_pkt - 1].2;
        let mut next = due + period;
        let slack = if ready_t <= due {
            (due - ready_t).as_secs_f32() * 1000.0
        } else {
            // packet was late: shift the phase later by the lateness (+0.5 ms)
            next += ready_t - due + Duration::from_micros(500);
            self.stats.inc("lock_late");
            0.0
        };
        au.slack.push_back(slack);
        while au.slack.len() > WINDOW {
            au.slack.pop_front();
        }
        // the margin is consistently larger than needed: gradually (≤0.1 ms per packet) shift earlier
        if au.slack.len() >= 64 {
            let mn = au.slack.iter().copied().fold(f32::MAX, f32::min);
            if mn > TARGET_MS {
                let shift = ((mn - TARGET_MS) * 0.05).min(0.1);
                next -= Duration::from_secs_f32(shift / 1000.0);
            }
        }
        au.lock_next = Some(next);
        // the queue must not grow (Windows supplied too much ahead)
        while au.pairs.len() > per_pkt + 4 {
            au.pairs.pop_front();
            self.stats.inc("lock_trim");
        }
        au.lock_sent += 1;
        if au.lock_sent % 470 == 0 {
            let mut v: Vec<f32> = au.slack.iter().copied().collect();
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            info!(
                "  sync: margin min {:.1} / median {:.1} ms; late {}, skipped {}; mic: received {}, lost {}",
                v[0],
                v[v.len() / 2],
                self.stats.get("lock_late"),
                self.stats.get("lock_skip"),
                self.stats.get("mic_pkts"),
                self.stats.get("mic_lost")
            );
        }
        true
    }

    /// The radio is busy with more than haptics: speaker sound is playing or the controller mic is active.
    fn radio_busy(&self, au: &Audio) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let speaker = (au.stream_on || au.test_spk)
            && au.enc.is_some()
            && !self.no_speaker.load(Relaxed)
            && (au.spk_on || au.test_spk || !self.spk_auto.load(Relaxed));
        speaker || self.mic_active()
    }

    /// Enable/disable adaptive latency. When disabled, set_profile / set_single apply.
    pub fn set_adaptive(&self, on: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        self.adaptive.store(on, Relaxed);
        if on {
            self.buf.store(ADAPTIVE_FAST.0, Relaxed);
            self.single.store(ADAPTIVE_FAST.1, Relaxed);
        }
    }

    pub fn adaptive(&self) -> bool {
        self.adaptive.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Send mode: "timer" | "ready" | "lock".
    /// One frame per packet (0x36, every 10.67 ms) instead of two (0x39, every 21.33 ms).
    pub fn set_single(&self, on: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        if self.single.swap(on, Relaxed) == on {
            return;
        }
        let mut au = self.au.lock();
        au.lock_next = None;
        au.spk_streaming = false;
    }

    pub fn set_send_mode(&self, m: &str) {
        use std::sync::atomic::Ordering::Relaxed;
        self.on_ready.store(m == "ready", Relaxed);
        self.sync.store(m == "lock", Relaxed);
        let mut au = self.au.lock();
        au.lock_next = None;
    }

    /// Full packets with speaker sound are being sent (not just haptics).
    pub fn speaker_packets(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let au = self.au.lock();
        au.stream_on && au.enc.is_some() && !self.no_speaker.load(Relaxed) && (au.spk_on || !self.spk_auto.load(Relaxed))
    }

    /// Lock mode is active (Windows is sending sound).
    pub fn lock_active(&self) -> bool {
        self.sync.load(std::sync::atomic::Ordering::Relaxed) && self.au.lock().stream_on
    }

    /// When the next scheduled send is due; None: must poll every millisecond.
    pub fn lock_due(&self) -> Option<Instant> {
        let au = self.au.lock();
        let per_pkt = if self.single.load(std::sync::atomic::Ordering::Relaxed) { 1 } else { 2 };
        match au.lock_next {
            None => None,
            Some(d) if Instant::now() >= d && au.pairs.len() < per_pkt => None,
            Some(d) => Some(d),
        }
    }

    /// "As soon as ready" mode is active (Windows is sending sound).
    pub fn ready_mode_active(&self) -> bool {
        self.on_ready.load(std::sync::atomic::Ordering::Relaxed) && self.au.lock().stream_on
    }

    pub fn buf_len(&self) -> u8 {
        self.buf.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Change the controller buffer and the bridge margin on the fly (for measurements). The queue is trimmed to the new margin.
    pub fn set_profile(&self, buf: u8, jitter: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        self.buf.store(buf, Relaxed);
        self.jitter.store(jitter, Relaxed);
        let per_pkt = if self.single.load(Relaxed) { 1 } else { 2 };
        let mut au = self.au.lock();
        let keep = jitter.max(per_pkt);
        while au.pairs.len() > keep {
            au.pairs.pop_front();
        }
    }

    pub fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(std::sync::atomic::Ordering::Relaxed))
    }
    pub fn set_gain(&self, g: f32) {
        self.gain.store(g.clamp(0.0, 4.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
    }

    /// Latest input (USB format, 64 bytes) for the UI; does not touch the "fresh" mark.
    pub fn peek_input(&self) -> Option<Vec<u8>> {
        self.st.lock().latest_input.clone()
    }
    /// Window demo mode: inject input.
    pub fn demo_input(&self, d: Vec<u8>) {
        self.st.lock().latest_input = Some(d);
    }
    /// How many ms ago the latest input arrived.
    pub fn input_age(&self) -> Duration {
        self.st.lock().input_t.elapsed()
    }
    pub fn headphones_on(&self) -> bool {
        self.headphones()
    }
    /// Windows keeps the controller audio output open (the game/system sends sound and haptics).
    pub fn audio_stream_on(&self) -> bool {
        self.au.lock().stream_on
    }
    /// A test signal is playing (not all of it has been played yet).
    pub fn test_running(&self) -> bool {
        let au = self.au.lock();
        !au.test.is_empty()
    }

    /// UI test: a 48 kHz signal takes the same path as sound from the game (FIR, Opus).
    pub fn play_test(&self, t: TestSignal) {
        let sr = 48_000.0f32;
        let mut v: Vec<[i16; 4]> = Vec::new();
        let tone = |f: f32, i: usize| (2.0 * std::f32::consts::PI * f * i as f32 / sr).sin();
        let env = |i: usize, n: usize, fade: usize| {
            let a = (i.min(n - 1 - i) as f32 / fade as f32).min(1.0);
            a * a
        };
        let mut spk = false;
        match t {
            TestSignal::HapticLeft | TestSignal::HapticRight => {
                // three "hits" of 70 ms, 160 Hz
                let ch = if t == TestSignal::HapticLeft { 2 } else { 3 };
                for _ in 0..3 {
                    let n = (0.07 * sr) as usize;
                    for i in 0..n {
                        let mut f = [0i16; 4];
                        f[ch] = (tone(160.0, i) * env(i, n, 120) * 26000.0) as i16;
                        v.push(f);
                    }
                    v.extend(std::iter::repeat_n([0i16; 4], (0.12 * sr) as usize));
                }
            }
            TestSignal::HapticSweep => {
                // 1.6 s: 40 → 1000 Hz (logarithmic), both hands
                let n = (1.6 * sr) as usize;
                let (f0, f1) = (40.0f32, 1000.0f32);
                let k = (f1 / f0).ln() / n as f32;
                let mut ph = 0.0f32;
                for i in 0..n {
                    let f = f0 * (k * i as f32).exp();
                    ph += 2.0 * std::f32::consts::PI * f / sr;
                    let s = (ph.sin() * env(i, n, 2400) * 24000.0) as i16;
                    v.push([0, 0, s, s]);
                }
            }
            TestSignal::Ticks(n) => {
                for _ in 0..n {
                    let k = (0.035 * sr) as usize;
                    for i in 0..k {
                        let s = (tone(220.0, i) * env(i, k, 60) * 24000.0) as i16;
                        v.push([0, 0, s, s]);
                    }
                    v.extend(std::iter::repeat_n([0i16; 4], (0.07 * sr) as usize));
                }
            }
            TestSignal::Speaker => {
                // chime: 660 Hz, then 880 Hz
                spk = true;
                for f in [660.0, 880.0] {
                    let n = (0.28 * sr) as usize;
                    for i in 0..n {
                        let decay = (-(i as f32) / (0.12 * sr)).exp();
                        let s = (tone(f, i) * env(i, n, 240) * decay * 9000.0) as i16;
                        v.push([s, s, 0, 0]);
                    }
                }
                v.extend(std::iter::repeat_n([0i16; 4], (0.1 * sr) as usize));
            }
        }
        let mut au = self.au.lock();
        au.test.clear();
        au.test.extend(v);
        au.test_spk = spk;
    }

    /// Adaptive triggers (both): test from the UI. The game sets its own afterwards anyway.
    pub fn set_triggers(&self, mode: TriggerTest) {
        let eff: [u8; 11] = match mode {
            TriggerTest::Off => [0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            // constant resistance from ~20% of travel
            TriggerTest::Resistance => [0x01, 0x30, 0xC0, 0, 0, 0, 0, 0, 0, 0, 0],
            // "click" in the middle of travel (like a weapon trigger pull)
            TriggerTest::Click => [0x02, 0x50, 0xA0, 0xFF, 0, 0, 0, 0, 0, 0, 0],
        };
        let mut fields = Vec::with_capacity(22);
        for (i, b) in eff.iter().enumerate() {
            fields.push((10 + i, *b));
            fields.push((21 + i, *b));
        }
        self.send_state(0x04 | 0x08, 0, &fields);
    }

    /// 1.2 s of test vibration: left, then right hand.
    pub async fn selftest_haptics(&self) {
        let Some((h, _)) = self.link() else { return };
        let (_, c0) = h.acl_totals();
        for k in 0..56usize {
            let mut fr = Vec::with_capacity(2 * FRAME_BYTES);
            for i in 0..64usize {
                let t = (k * 64 + i) as f32 / 3000.0;
                let v = (100.0 * (2.0 * std::f32::consts::PI * 120.0 * t).sin()) as i8 as u8;
                if k < 28 {
                    fr.extend_from_slice(&[v, 0]);
                } else {
                    fr.extend_from_slice(&[0, v]);
                }
            }
            {
                let mut au = self.au.lock();
                self.send_haptics(&mut au, &fr);
            }
            tokio::time::sleep(HAPTIC_PERIOD).await;
        }
        {
            let mut au = self.au.lock();
            self.send_haptics(&mut au, &[0u8; 2 * FRAME_BYTES]);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let (_, c1) = h.acl_totals();
        info!("  haptics self-test: sent 57, acknowledged by the dongle {}", c1 - c0);
    }

    /// Latency over the last period and reset: (input BT→USB, sound USB→BT).
    pub fn take_latency(&self) -> (Lat, Lat) {
        (
            std::mem::take(&mut *self.in_lat.lock()),
            std::mem::take(&mut *self.au_lat.lock()),
        )
    }

    pub fn queued_pairs(&self) -> usize {
        self.au.lock().pairs.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// BT input 0x31 in the HIDP wrapper (0xA1), with a correct CRC and the controller at rest.
    fn bt_input() -> Vec<u8> {
        let mut r = vec![0u8; 78];
        r[0] = 0x31;
        for (i, b) in r.iter_mut().enumerate().take(74).skip(2) {
            *b = i as u8;
        }
        // buttons (USB bytes 8..10 = BT bytes 9..11): nothing pressed, d-pad at rest
        r[9] = 0x08;
        r[10] = 0;
        r[11] = 0;
        r[55] = 0; // headphones not plugged in
        seal(IN_SEED, &mut r);
        let mut pdu = vec![0xA1];
        pdu.extend(r);
        pdu
    }

    #[test]
    fn bt_input_becomes_usb_report() {
        let b = Bridge::new(1.0, 48);
        let pdu = bt_input();
        b.on_bt_interrupt(&pdu);
        let usb = b.take_input(true).expect("fresh input");
        assert_eq!(usb.len(), 64);
        assert_eq!(usb[0], 0x01, "USB report id");
        assert_eq!(&usb[1..], &pdu[3..66], "BT bytes 2..65 → USB 1..64");
        assert!(b.take_input(true).is_none(), "the same input is not fresh a second time");
        assert_eq!(b.stats.get("bt_in"), 1);
    }

    #[test]
    fn bt_input_with_bad_crc_is_dropped() {
        let b = Bridge::new(1.0, 48);
        let mut pdu = bt_input();
        pdu[20] ^= 0xFF;
        b.on_bt_interrupt(&pdu);
        assert!(b.take_input(false).is_none());
        assert_eq!(b.stats.get("bt_in_bad"), 1);
    }

    #[test]
    fn headphone_flag_is_tracked() {
        let b = Bridge::new(1.0, 48);
        let mut pdu = bt_input();
        pdu[1 + 55] |= 0x01;
        seal(IN_SEED, &mut pdu[1..]);
        b.on_bt_interrupt(&pdu);
        assert!(b.headphones_on());
    }

    #[test]
    fn game_output_is_wrapped_for_bt_and_deduplicated() {
        let b = Bridge::new(1.0, 48);
        let mut out = vec![0u8; 48];
        out[0] = 0x02;
        out[1] = 0xFF;
        out[45] = 0x7F;
        b.on_usb_output(&out); // without a BT link the report stays queued
        let r = b.st.lock().pending_output.clone().expect("report for BT");
        assert_eq!(r.len(), 78);
        assert_eq!((r[0], r[2]), (0x31, 0x10));
        assert_eq!(&r[3..50], &out[1..48], "USB bytes 1..48 → BT 3..50");
        b.on_usb_output(&out);
        assert_eq!(b.stats.get("usb_out_dup"), 1, "the same report within <500 ms is not forwarded");
        out[1] = 0x00;
        b.on_usb_output(&out);
        assert_eq!(b.stats.get("usb_out_dup"), 1, "a changed report goes out immediately");
        b.on_usb_output(&[0x05, 1, 2]);
        assert_eq!(b.stats.get("usb_out_other"), 1);
    }

    #[test]
    fn trigger_effects_reach_bt_report_byte_for_byte() {
        let b = Bridge::new(1.0, 48);
        let mut out = vec![0u8; 48];
        out[0] = 0x02;
        out[1] = 0x04 | 0x08; // enable flags: right and left trigger
        let right = [0x26, 0xFC, 0x03, 0x00, 0xC0, 0xFF, 0x3F, 0x11, 0x22, 0x33, 30];
        let left = [0x21, 0xFE, 0x03, 0xF8, 0xFF, 0xFF, 0x3F, 0x44, 0x55, 0x66, 0x77];
        out[11..22].copy_from_slice(&right);
        out[22..33].copy_from_slice(&left);
        b.on_usb_output(&out);
        let r = b.st.lock().pending_output.clone().unwrap();
        // BT 0x31: [0x31, seq, 0x10, then the same state as in USB from byte 1]
        assert_eq!(r[3], 0x04 | 0x08, "enable flags");
        assert_eq!(&r[3 + 10..3 + 21], &right, "right trigger unchanged");
        assert_eq!(&r[3 + 21..3 + 32], &left, "left trigger unchanged");
    }

    #[test]
    fn fir_kernels_are_normalized_symmetric_lowpass() {
        for (k, taps) in [(fir_kernel(), FIR_TAPS), (fir_kernel_sharp(), FIR2_TAPS)] {
            assert_eq!(k.len(), taps);
            let sum: f32 = k.iter().sum();
            assert!((sum - 1.0).abs() < 1e-4, "DC component passes unchanged (sum {sum})");
            for i in 0..taps / 2 {
                assert!((k[i] - k[taps - 1 - i]).abs() < 1e-6, "linear phase: symmetry at {i}");
            }
            let mid = k[taps / 2];
            assert!(k.iter().all(|&v| v <= mid), "maximum at the center");
        }
    }
}

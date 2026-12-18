//! DSU server (cemuhook protocol, UDP 127.0.0.1:26760): buttons, sticks, touchpad and, most importantly,
//! gyroscope/accelerometer for emulators that support DSU (Cemu, Dolphin, Ryujinx-like, yuzu-like,
//! Azahar). Needed when the emulator is configured for DSU or when the bridge is in Xbox 360 mode (XInput has
//! no channel for motion). Enabled in settings; when disabled there is no port and no work either.
//!
//! Motion axes: DSU clients expect the DS4 coordinate system. The conversion follows the convention of Azahar, which
//! reduces both DSU and SDL to a single system (src/input_common/udp/client.cpp and sdl/sdl_impl.cpp):
//! accel_dsu = −accel_sdl / g, gyro_dsu = (pitch, −yaw, −roll) in °/s, and SDL is the raw
//! DualSense axes after calibration (SDL_hidapi_ps5.c).

use crate::bridge::Bridge;
use log::{info, warn};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const PORT: u16 = 26760;
const PROTOCOL: u16 = 1001;
const MSG_VERSION: u32 = 0x10_0000;
const MSG_PORTS: u32 = 0x10_0001;
const MSG_PAD: u32 = 0x10_0002;
/// A client with no requests for longer than this is unsubscribed (they repeat the request once a second).
const CLIENT_TIMEOUT: Duration = Duration::from_secs(5);

const GYRO_RES_PER_DEGREE: f32 = 1024.0;
const ACCEL_RES_PER_G: f32 = 8192.0;

/// Calibration from feature report 0x05 (as in SDL): for each axis (offset, multiplier).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Calib {
    axes: [(f32, f32); 6],
}

impl Default for Calib {
    /// Without calibration — as in SDL: raw values (gyroscope ×64).
    fn default() -> Self {
        Calib { axes: [(0.0, 64.0), (0.0, 64.0), (0.0, 64.0), (0.0, 1.0), (0.0, 1.0), (0.0, 1.0)] }
    }
}

impl Calib {
    /// From feature 0x05 (≥ 35 bytes). Invalid calibration (some controllers have it) — None.
    pub fn from_feature(f: &[u8]) -> Option<Calib> {
        if f.len() < 35 {
            return None;
        }
        let v = |i: usize| i16::from_le_bytes([f[i], f[i + 1]]) as f32;
        let num = (v(19) + v(21)) * GYRO_RES_PER_DEGREE;
        let mut axes = [(0.0f32, 0.0f32); 6];
        for k in 0..3 {
            let (plus, minus) = (v(7 + k * 4), v(9 + k * 4));
            axes[k] = (v(1 + k * 2), num / (plus - minus));
        }
        for k in 0..3 {
            let (plus, minus) = (v(23 + k * 4), v(25 + k * 4));
            let range = plus - minus;
            axes[3 + k] = (plus - (range / 2.0).trunc(), 2.0 * ACCEL_RES_PER_G / range);
        }
        for (i, &(bias, sens)) in axes.iter().enumerate() {
            let nominal = if i < 3 { 64.0 } else { 1.0 };
            if !sens.is_finite() || bias.abs() > 1024.0 || (1.0 - sens / nominal).abs() > 0.5 {
                return None;
            }
        }
        Some(Calib { axes })
    }

    fn apply(&self, i: usize, raw: i16) -> f32 {
        let (bias, sens) = self.axes[i];
        (raw as f32 - bias) * sens
    }

    /// (gyro in °/s, accel in g) in the DualSense's own axes (as in SDL) from the USB input (bytes 16..27).
    pub fn calibrated(&self, d: &[u8]) -> ([f32; 3], [f32; 3]) {
        let r = |i: usize| i16::from_le_bytes([d[i], d[i + 1]]);
        let gyro = |k: usize| self.apply(k, r(16 + k * 2)) / GYRO_RES_PER_DEGREE;
        let accel = |k: usize| self.apply(3 + k, r(22 + k * 2)) / ACCEL_RES_PER_G;
        ([gyro(0), gyro(1), gyro(2)], [accel(0), accel(1), accel(2)])
    }

    /// (accel in g, gyro in °/s) in the DSU system.
    pub fn motion(&self, d: &[u8]) -> ([f32; 3], [f32; 3]) {
        let (g, a) = self.calibrated(d);
        ([-a[0], -a[1], -a[2]], [g[0], -g[1], -g[2]])
    }
}

/// Server packet: header (DSUS, version, length, CRC, id) + type + data.
fn packet(server_id: u32, msg: u32, body: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(20 + body.len());
    p.extend_from_slice(b"DSUS");
    p.extend_from_slice(&PROTOCOL.to_le_bytes());
    p.extend_from_slice(&((4 + body.len()) as u16).to_le_bytes());
    p.extend_from_slice(&[0; 4]); // CRC — below
    p.extend_from_slice(&server_id.to_le_bytes());
    p.extend_from_slice(&msg.to_le_bytes());
    p.extend_from_slice(body);
    let c = crate::ds5::crc32_plain(&p);
    p[8..12].copy_from_slice(&c.to_le_bytes());
    p
}

/// Slot state for DSU.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SlotInfo {
    pub connected: bool,
    pub mac: [u8; 6],
    /// battery (percent, charging)
    pub battery: Option<(u8, bool)>,
}

/// Shared 11 bytes of slot description (number, state, model, connection type, MAC, battery).
fn slot_header(slot: u8, s: &SlotInfo) -> [u8; 11] {
    let battery = match s.battery {
        None => 0x00,
        Some((p, true)) if p >= 100 => 0xEF,
        Some((_, true)) => 0xEE,
        Some((p, false)) if p <= 10 => 0x01,
        Some((p, false)) if p <= 25 => 0x02,
        Some((p, false)) if p <= 60 => 0x03,
        Some((p, false)) if p < 95 => 0x04,
        Some(_) => 0x05,
    };
    let mut h = [0u8; 11];
    h[0] = slot;
    if s.connected {
        h[1] = 2; // connected
        h[2] = 2; // full gyroscope
        h[3] = 2; // Bluetooth (which is true — the controller reaches the bridge over radio)
        h[4..10].copy_from_slice(&s.mac);
        h[10] = battery;
    }
    h
}

fn version_packet(id: u32) -> Vec<u8> {
    let mut b = PROTOCOL.to_le_bytes().to_vec();
    b.extend_from_slice(&[0, 0]);
    packet(id, MSG_VERSION, &b)
}

fn port_packet(id: u32, slot: u8, s: &SlotInfo) -> Vec<u8> {
    let mut b = slot_header(slot, s).to_vec();
    b.push(0);
    packet(id, MSG_PORTS, &b)
}

/// Controller data: `d` — DualSense USB input (report 0x01, 64 bytes).
pub fn pad_packet(id: u32, slot: u8, s: &SlotInfo, counter: u32, d: &[u8], motion_us: u64, cal: &Calib) -> Vec<u8> {
    let mut b = Vec::with_capacity(80);
    b.extend_from_slice(&slot_header(slot, s));
    b.push(s.connected as u8);
    b.extend_from_slice(&counter.to_le_bytes());
    let (b0, b1, b2) = (d[8], d[9], d[10]);
    let hat = b0 & 0x0F;
    let up = matches!(hat, 7 | 0 | 1);
    let right = matches!(hat, 1..=3);
    let down = matches!(hat, 3..=5);
    let left = matches!(hat, 5..=7);
    let bit = |c: bool, m: u8| if c { m } else { 0 };
    // Share L3 R3 Options Up Right Down Left
    b.push(bit(b1 & 0x10 != 0, 0x01) | bit(b1 & 0x40 != 0, 0x02) | bit(b1 & 0x80 != 0, 0x04) | bit(b1 & 0x20 != 0, 0x08)
        | bit(up, 0x10) | bit(right, 0x20) | bit(down, 0x40) | bit(left, 0x80));
    // L2 R2 L1 R1 △ ○ ✕ □
    b.push(bit(b1 & 0x04 != 0, 0x01) | bit(b1 & 0x08 != 0, 0x02) | bit(b1 & 0x01 != 0, 0x04) | bit(b1 & 0x02 != 0, 0x08)
        | bit(b0 & 0x80 != 0, 0x10) | bit(b0 & 0x40 != 0, 0x20) | bit(b0 & 0x20 != 0, 0x40) | bit(b0 & 0x10 != 0, 0x80));
    b.push(b2 & 0x01); // PS
    b.push((b2 & 0x02 != 0) as u8); // touchpad press
    b.extend_from_slice(&[d[1], 255 - d[2], d[3], 255 - d[4]]); // in DSU, Y "up" is larger
    let a = |c: bool| if c { 0xFF } else { 0 };
    b.extend_from_slice(&[a(left), a(down), a(right), a(up)]);
    b.extend_from_slice(&[a(b0 & 0x10 != 0), a(b0 & 0x20 != 0), a(b0 & 0x40 != 0), a(b0 & 0x80 != 0)]); // □ ✕ ○ △
    b.extend_from_slice(&[a(b1 & 0x02 != 0), a(b1 & 0x01 != 0), d[6], d[5]]); // R1 L1 R2 L2
    for t in [&d[33..37], &d[37..41]] {
        let active = t[0] & 0x80 == 0;
        let x = t[1] as u16 | ((t[2] & 0x0F) as u16) << 8;
        let y = (t[2] >> 4) as u16 | (t[3] as u16) << 4;
        b.push(active as u8);
        b.push(t[0] & 0x7F);
        b.extend_from_slice(&x.to_le_bytes());
        b.extend_from_slice(&y.to_le_bytes());
    }
    b.extend_from_slice(&motion_us.to_le_bytes());
    let (acc, gyr) = cal.motion(d);
    for v in acc.iter().chain(gyr.iter()) {
        b.extend_from_slice(&v.to_le_bytes());
    }
    packet(id, MSG_PAD, &b)
}

/// Client request: (type, body) — None if this is not a DSU client.
fn parse_request(p: &[u8]) -> Option<(u32, &[u8])> {
    if p.len() < 20 || &p[0..4] != b"DSUC" {
        return None;
    }
    Some((u32::from_le_bytes([p[16], p[17], p[18], p[19]]), &p[20..]))
}

/// Which slots the client subscribed to with a PadData request (flags: 0 — all, 1 — by number, 2 — by MAC).
fn subscription(body: &[u8], slots: &[SlotInfo]) -> [bool; 4] {
    let mut sub = [false; 4];
    let (flags, slot, mac) = match body {
        [f, s, m @ ..] if m.len() >= 6 => (*f, *s, &m[..6]),
        [f, s, ..] => (*f, *s, &[][..]),
        _ => (0, 0, &[][..]),
    };
    for (i, s) in slots.iter().enumerate().take(4) {
        sub[i] = flags == 0 || (flags & 1 != 0 && slot as usize == i) || (flags & 2 != 0 && mac == s.mac);
    }
    sub
}

struct Client {
    addr: SocketAddr,
    slots: [bool; 4],
    seen: Instant,
}

/// Counters of one slot: packets and motion time (controller timestamp in 1/3 µs → µs since start).
#[derive(Default)]
struct Motion {
    counter: u32,
    last_tick: Option<u32>,
    us_x3: u64,
}

/// The server; lives until the task is cancelled (disabled in settings).
pub async fn serve(bridges: Vec<Arc<Bridge>>) {
    let sock = match tokio::net::UdpSocket::bind(("127.0.0.1", PORT)).await {
        Ok(s) => s,
        Err(e) => {
            warn!("DSU: port {PORT} is in use ({e}) — maybe DS4Windows or DSX is running");
            crate::ui::event(crate::ui::Kind::Warn, format!("Motion server (DSU): port {PORT} is busy — another app (DS4Windows, DSX…) already runs one."));
            return;
        }
    };
    info!("DSU: motion server for emulators listening on 127.0.0.1:{PORT}");
    let id = std::process::id() ^ 0x4453_5542;
    let mut clients: Vec<Client> = Vec::new();
    let mut motion: Vec<Motion> = bridges.iter().map(|_| Motion::default()).collect();
    let mut cals: Vec<Option<Calib>> = vec![None; bridges.len()];
    let mut tick = tokio::time::interval(Duration::from_millis(2));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut buf = [0u8; 256];
    let infos = |bridges: &[Arc<Bridge>]| -> Vec<SlotInfo> {
        bridges
            .iter()
            .map(|b| match b.peer_addr() {
                // in HCI the address bytes are reversed; clients show the MAC in the usual order
                Some(a) => {
                    let mut mac = a.0;
                    mac.reverse();
                    SlotInfo { connected: true, mac, battery: b.battery() }
                }
                None => SlotInfo::default(),
            })
            .collect()
    };
    loop {
        tokio::select! {
            r = sock.recv_from(&mut buf) => {
                let Ok((n, from)) = r else { continue };
                let Some((msg, body)) = parse_request(&buf[..n]) else { continue };
                let slots = infos(&bridges);
                match msg {
                    MSG_VERSION => { let _ = sock.send_to(&version_packet(id), from).await; }
                    MSG_PORTS => {
                        let count = body.get(..4).map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])).unwrap_or(0).clamp(0, 4) as usize;
                        for &slot in body.iter().skip(4).take(count) {
                            if let Some(s) = slots.get(slot as usize) {
                                let _ = sock.send_to(&port_packet(id, slot, s), from).await;
                            }
                        }
                    }
                    MSG_PAD => {
                        let sub = subscription(body, &slots);
                        match clients.iter_mut().find(|c| c.addr == from) {
                            Some(c) => {
                                for i in 0..4 { c.slots[i] |= sub[i]; }
                                c.seen = Instant::now();
                            }
                            None => {
                                info!("DSU: client {from} connected");
                                clients.push(Client { addr: from, slots: sub, seen: Instant::now() });
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ = tick.tick(), if !clients.is_empty() => {
                clients.retain(|c| {
                    let alive = c.seen.elapsed() < CLIENT_TIMEOUT;
                    if !alive { info!("DSU: client {} disconnected", c.addr); }
                    alive
                });
                let slots = infos(&bridges);
                for (i, b) in bridges.iter().enumerate().take(4) {
                    if !slots[i].connected || !clients.iter().any(|c| c.slots[i]) {
                        continue;
                    }
                    let Some(d) = b.peek_input() else { continue };
                    if d.len() < 64 {
                        continue;
                    }
                    // new sensor sample? (controller timestamp, bytes 28..31)
                    let t = u32::from_le_bytes([d[28], d[29], d[30], d[31]]);
                    let m = &mut motion[i];
                    match m.last_tick {
                        Some(prev) if prev == t => continue,
                        Some(prev) => m.us_x3 += t.wrapping_sub(prev) as u64,
                        None => {}
                    }
                    m.last_tick = Some(t);
                    m.counter = m.counter.wrapping_add(1);
                    if cals[i].is_none() {
                        cals[i] = Some(b.feature(0x05).and_then(|f| Calib::from_feature(&f)).unwrap_or_default());
                    }
                    let p = pad_packet(id, i as u8, &slots[i], m.counter, &d, m.us_x3 / 3, cals[i].as_ref().unwrap());
                    for c in clients.iter().filter(|c| c.slots[i]) {
                        let _ = sock.send_to(&p, c.addr).await;
                    }
                }
                // controller reconnected — re-read the calibration
                for (i, s) in slots.iter().enumerate() {
                    if !s.connected { cals[i] = None; motion[i].last_tick = None; }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feature 0x05 from a real controller (captured via hid.dll from the virtual DualSense).
    fn real_calib() -> Vec<u8> {
        let v: [i16; 17] = [-2, -2, 2, 8779, -8784, 8844, -8850, 8955, -8947, 540, 540, 8166, -8200, 8305, -8133, 8179, -8173];
        let mut f = vec![0x05];
        for x in v {
            f.extend_from_slice(&x.to_le_bytes());
        }
        f.resize(41, 0);
        f
    }

    fn input(gyro: [i16; 3], accel: [i16; 3]) -> Vec<u8> {
        let mut d = vec![0u8; 64];
        d[0] = 0x01;
        d[1..5].fill(0x80);
        d[8] = 0x08;
        d[33] = 0x80;
        d[37] = 0x80;
        for k in 0..3 {
            d[16 + k * 2..18 + k * 2].copy_from_slice(&gyro[k].to_le_bytes());
            d[22 + k * 2..24 + k * 2].copy_from_slice(&accel[k].to_le_bytes());
        }
        d
    }

    #[test]
    fn calibration_from_real_controller_is_valid() {
        let c = Calib::from_feature(&real_calib()).expect("valid calibration");
        assert!((c.axes[0].1 / 64.0 - 1.0).abs() < 0.1, "gyroscope sensitivity ≈ 64: {:?}", c.axes[0]);
        assert!(Calib::from_feature(&real_calib()[..20]).is_none(), "report too short");
        let mut bad = real_calib();
        bad[1..3].copy_from_slice(&5000i16.to_le_bytes());
        assert!(Calib::from_feature(&bad).is_none(), "offset too large — as in SDL, not trusted");
    }

    #[test]
    fn controller_flat_on_table_gives_minus_one_g_on_y() {
        // this is how the controller lay on the table during the live test (SDL showed ≈ (−0.2, 9.7, 1.8) m/s²)
        let c = Calib::from_feature(&real_calib()).unwrap();
        let (acc, gyr) = c.motion(&input([-2, -2, 2], [-180, 8130, 1480]));
        assert!((acc[1] + 1.0).abs() < 0.05, "DSU: lying flat → accel Y ≈ −1 g, not {acc:?}");
        assert!(acc[0].abs() < 0.1 && acc[2].abs() < 0.3);
        assert!(gyr.iter().all(|g| g.abs() < 0.5), "at rest the gyroscope ≈ 0: {gyr:?}");
    }

    #[test]
    fn gyro_signs_follow_azahar_mapping() {
        let c = Calib::default();
        let (_, g) = c.motion(&input([1000, 1000, 1000], [0, 0, 0]));
        assert!(g[0] > 0.0 && g[1] < 0.0 && g[2] < 0.0, "pitch as is, yaw and roll negated: {g:?}");
    }

    #[test]
    fn packets_have_valid_header_and_crc() {
        let p = version_packet(7);
        assert_eq!(&p[0..4], b"DSUS");
        assert_eq!(u16::from_le_bytes([p[4], p[5]]), PROTOCOL);
        assert_eq!(u16::from_le_bytes([p[6], p[7]]) as usize, p.len() - 16);
        let mut z = p.clone();
        z[8..12].fill(0);
        assert_eq!(u32::from_le_bytes([p[8], p[9], p[10], p[11]]), crate::ds5::crc32_plain(&z));
        assert_eq!(u32::from_le_bytes([p[16], p[17], p[18], p[19]]), MSG_VERSION);
        assert_eq!(port_packet(7, 0, &SlotInfo::default()).len(), 32);
    }

    #[test]
    fn pad_packet_layout() {
        let s = SlotInfo { connected: true, mac: [1, 2, 3, 4, 5, 6], battery: Some((55, false)) };
        let mut d = input([0; 3], [0, 8192, 0]);
        d[8] = 0x20 | 0x00; // ✕ and D-pad up
        d[9] = 0x08; // R2 (button)
        d[6] = 200; // R2 (analog)
        d[10] = 0x01; // PS
        d[2] = 0; // left stick fully up
        d[33] = 0x05; // finger on the touchpad, id 5
        d[34] = 0x34;
        d[35] = 0x12;
        d[36] = 0x56;
        let p = pad_packet(1, 0, &s, 9, &d, 123_456, &Calib::default());
        assert_eq!(p.len(), 100, "PadData is always 100 bytes");
        let b = &p[20..];
        assert_eq!(&b[0..4], &[0, 2, 2, 2], "slot 0, connected, full gyroscope, Bluetooth");
        assert_eq!(&b[4..10], &[1, 2, 3, 4, 5, 6]);
        assert_eq!(b[10], 0x03, "55 % — 'medium' charge");
        assert_eq!(b[11], 1);
        assert_eq!(u32::from_le_bytes([b[12], b[13], b[14], b[15]]), 9);
        assert_eq!(b[16], 0x10, "D-pad up");
        assert_eq!(b[17], 0x02 | 0x40, "R2 and ✕");
        assert_eq!(b[18], 1, "PS");
        assert_eq!(b[21], 255, "stick up → 255 in DSU");
        assert_eq!(b[27], 0xFF, "analog 'up'");
        assert_eq!(b[29], 0xFF, "analog ✕");
        assert_eq!(b[34], 200, "analog R2");
        assert_eq!((b[36], b[37]), (1, 5), "touch active, id 5");
        assert_eq!(u16::from_le_bytes([b[38], b[39]]), 0x234, "x");
        assert_eq!(u16::from_le_bytes([b[40], b[41]]), 0x561, "y");
        assert_eq!(b[42], 0, "no second touch");
        assert_eq!(u64::from_le_bytes(b[48..56].try_into().unwrap()), 123_456);
        let ay = f32::from_le_bytes(b[60..64].try_into().unwrap());
        assert!((ay + 1.0).abs() < 1e-3, "raw 8192 on Y without calibration = −1 g in DSU");
    }

    #[test]
    fn subscriptions() {
        let slots = [SlotInfo { connected: true, mac: [9; 6], battery: None }, SlotInfo::default(), SlotInfo::default(), SlotInfo::default()];
        assert_eq!(subscription(&[0, 0, 0, 0, 0, 0, 0, 0], &slots), [true; 4], "all slots");
        assert_eq!(subscription(&[1, 2, 0, 0, 0, 0, 0, 0], &slots), [false, false, true, false], "by number");
        assert_eq!(subscription(&[2, 0, 9, 9, 9, 9, 9, 9], &slots), [true, false, false, false], "by MAC");
        assert!(parse_request(b"DSUS0000000000000000").is_none(), "a server packet is not a request");
    }
}

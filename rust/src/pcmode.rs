//! PC control from the controller. The chord (PS + L2 + R2 by default) toggles the mode.
//! In the mode: left stick or touchpad — cursor, right stick or two fingers on the touchpad — scroll,
//! R2 / touchpad click — left button, L2 — right, ✕ — Enter, ○ — Esc, d-pad — arrows.
//! While the mode is on, the game sees an idle controller (sticks centered, nothing pressed).

use parking_lot::Mutex;
use std::time::{Duration, Instant};

/// (name, USB input byte, mask). The d-pad is counted separately — from the hat in byte 8.
const BTNS: [(&str, usize, u8); 15] = [
    ("Square", 8, 0x10),
    ("Cross", 8, 0x20),
    ("Circle", 8, 0x40),
    ("Triangle", 8, 0x80),
    ("L1", 9, 0x01),
    ("R1", 9, 0x02),
    ("L2", 9, 0x04),
    ("R2", 9, 0x08),
    ("Create", 9, 0x10),
    ("Options", 9, 0x20),
    ("L3", 9, 0x40),
    ("R3", 9, 0x80),
    ("PS", 10, 0x01),
    ("Touchpad", 10, 0x02),
    ("Mute", 10, 0x04),
];
const DPAD: [&str; 4] = ["Up", "Right", "Down", "Left"];
const BIT_PS: u32 = 1 << 12;
const BIT_TOUCH: u32 = 1 << 13;
const BIT_CROSS: u32 = 1 << 1;
const BIT_CIRCLE: u32 = 1 << 2;
const BIT_DPAD0: u32 = 15; // Up, Right, Down, Left — bits 15..18

pub const DEFAULT_CHORD: &str = "PS + L2 + R2";

/// Pressed buttons as a bit mask (order — BTNS, then the d-pad).
pub fn pressed(d: &[u8]) -> u32 {
    if d.len() < 11 {
        return 0;
    }
    let mut m = 0u32;
    for (i, (_, byte, mask)) in BTNS.iter().enumerate() {
        if d[*byte] & mask != 0 {
            m |= 1 << i;
        }
    }
    let hat = d[8] & 0x0F;
    let dirs: [&[u8]; 4] = [&[7, 0, 1], &[1, 2, 3], &[3, 4, 5], &[5, 6, 7]];
    for (i, set) in dirs.iter().enumerate() {
        if set.contains(&hat) {
            m |= 1 << (BIT_DPAD0 + i as u32);
        }
    }
    m
}

pub fn chord_name(m: u32) -> String {
    let mut v: Vec<&str> = vec![];
    // PS first — easier to read that way
    if m & BIT_PS != 0 {
        v.push("PS");
    }
    for (i, (n, _, _)) in BTNS.iter().enumerate() {
        if m & (1 << i) != 0 && 1 << i != BIT_PS {
            v.push(n);
        }
    }
    for (i, n) in DPAD.iter().enumerate() {
        if m & (1 << (BIT_DPAD0 + i as u32)) != 0 {
            v.push(n);
        }
    }
    v.join(" + ")
}

pub fn parse_chord(s: &str) -> u32 {
    let mut m = 0;
    for part in s.split('+').map(|p| p.trim()) {
        if let Some(i) = BTNS.iter().position(|(n, _, _)| n.eq_ignore_ascii_case(part)) {
            m |= 1 << i;
        }
        if let Some(i) = DPAD.iter().position(|n| n.eq_ignore_ascii_case(part)) {
            m |= 1 << (BIT_DPAD0 + i as u32);
        }
    }
    m
}

#[derive(Clone, Copy)]
struct Config {
    enabled: bool,
    chord: u32,
    speed: f32,
}
static CFG: Mutex<Config> = Mutex::new(Config { enabled: true, chord: (1 << 12) | (1 << 6) | (1 << 7), speed: 1.0 });

pub fn configure(enabled: bool, chord: &str, speed: f32) {
    let c = parse_chord(chord);
    let mut g = CFG.lock();
    g.enabled = enabled;
    if c.count_ones() >= 2 {
        g.chord = c;
    }
    g.speed = speed.clamp(0.2, 4.0);
}

#[derive(Default)]
pub struct PcState {
    pub active: bool,
    latched: bool,
    /// buttons the game must not see until they are released
    mask: u32,
    prev: u32,
    ps_at: Option<Instant>,
    ps_replay_until: Option<Instant>,
    last: Option<Instant>,
    acc: (f32, f32),
    wheel: (f32, f32),
    touch_prev: Option<(u8, i32, i32)>,
    two_prev: Option<i32>,
    lbtn: bool,
    rbtn: bool,
    keys: u32,
}

/// PS delay, to have time to collect the chord — PS must not "leak" into Steam/the game.
const PS_HOLD: Duration = Duration::from_millis(200);

impl PcState {
    /// Process fresh input. Returns Some(enabled) if the mode has just toggled.
    pub fn process(&mut self, d: &[u8]) -> Option<bool> {
        let cfg = *CFG.lock();
        let now = Instant::now();
        let b = pressed(d);
        self.mask &= b;
        let mut toggled = None;
        let all = cfg.enabled && cfg.chord != 0 && b & cfg.chord == cfg.chord;
        if all && !self.latched {
            self.latched = true;
            self.active = !self.active;
            self.mask |= cfg.chord;
            self.ps_at = None;
            self.ps_replay_until = None;
            toggled = Some(self.active);
            self.release_all();
            self.touch_prev = None;
            self.two_prev = None;
            self.acc = (0.0, 0.0);
            self.wheel = (0.0, 0.0);
        }
        if !all {
            self.latched = false;
        }
        if !cfg.enabled && self.active {
            self.active = false;
            self.release_all();
            toggled = Some(false);
        }
        // PS from the chord is held back; a short lone PS is "replayed" later
        if !self.active && cfg.chord & BIT_PS != 0 && self.mask & BIT_PS == 0 {
            let ps = b & BIT_PS != 0;
            let was = self.prev & BIT_PS != 0;
            if ps && !was {
                self.ps_at = Some(now);
            }
            if !ps && was {
                if let Some(t) = self.ps_at.take() {
                    if t.elapsed() < PS_HOLD {
                        self.ps_replay_until = Some(now + Duration::from_millis(100));
                    }
                }
            }
        }
        let dt = self.last.map(|t| now.duration_since(t).as_secs_f32()).unwrap_or(0.0).min(0.05);
        self.last = Some(now);
        if self.active {
            self.drive(d, b & !self.mask, dt, cfg.speed);
        }
        self.prev = b;
        toggled
    }

    /// What to give the game instead of the real input.
    pub fn filter(&self, d: &mut [u8]) {
        if d.len() < 41 {
            return;
        }
        if self.active {
            d[1..5].fill(0x80);
            d[5] = 0;
            d[6] = 0;
            d[8] = 0x08;
            d[9] = 0;
            d[10] = 0;
            d[33] |= 0x80;
            d[37] |= 0x80;
            return;
        }
        let mut hide = self.mask;
        if let Some(t) = self.ps_at {
            if t.elapsed() < PS_HOLD {
                hide |= BIT_PS;
            }
        }
        for (i, (_, byte, mask)) in BTNS.iter().enumerate() {
            if hide & (1 << i) != 0 {
                d[*byte] &= !mask;
                if *byte == 9 && *mask == 0x04 {
                    d[5] = 0;
                }
                if *byte == 9 && *mask == 0x08 {
                    d[6] = 0;
                }
            }
        }
        if hide & (0xF << BIT_DPAD0) != 0 {
            d[8] = (d[8] & 0xF0) | 0x08;
        }
        if self.ps_replay_until.map(|t| Instant::now() < t).unwrap_or(false) {
            d[10] |= 0x01;
        }
    }

    fn drive(&mut self, d: &[u8], b: u32, dt: f32, speed: f32) {
        let axis = |v: u8| (v as f32 - 128.0) / 127.0;
        let curve = |x: f32, y: f32, dz: f32| -> (f32, f32) {
            let m = (x * x + y * y).sqrt();
            if m < dz {
                return (0.0, 0.0);
            }
            let k = ((m - dz) / (1.0 - dz)).min(1.0);
            let k = k * k;
            (x / m * k, y / m * k)
        };
        // left stick — cursor
        let (sx, sy) = curve(axis(d[1]), axis(d[2]), 0.12);
        self.acc.0 += sx * 1600.0 * speed * dt;
        self.acc.1 += sy * 1600.0 * speed * dt;
        // touchpad: one finger — cursor, two — scroll
        let t0 = (d[33] & 0x80 == 0).then(|| (d[33] & 0x7F, d[34] as i32 | ((d[35] as i32 & 0x0F) << 8), (d[35] as i32 >> 4) | ((d[36] as i32) << 4)));
        let two = d[37] & 0x80 == 0;
        match (t0, two) {
            (Some((id, x, y)), false) => {
                if let Some((pid, px, py)) = self.touch_prev {
                    if pid == id {
                        self.acc.0 += (x - px) as f32 * 1.4 * speed;
                        self.acc.1 += (y - py) as f32 * 1.4 * speed;
                    }
                }
                self.touch_prev = Some((id, x, y));
                self.two_prev = None;
            }
            (Some((_, _, y)), true) => {
                if let Some(py) = self.two_prev {
                    self.wheel.1 -= (y - py) as f32 * 4.0;
                }
                self.two_prev = Some(y);
                self.touch_prev = None;
            }
            _ => {
                self.touch_prev = None;
                self.two_prev = None;
            }
        }
        // right stick — scroll (up to ~20 wheel "clicks" per second)
        let (wx, wy) = curve(axis(d[3]), axis(d[4]), 0.15);
        self.wheel.0 += wx * 120.0 * 20.0 * dt;
        self.wheel.1 -= wy * 120.0 * 20.0 * dt;

        let mut ev = Events::default();
        let (mx, my) = (self.acc.0.trunc(), self.acc.1.trunc());
        self.acc.0 -= mx;
        self.acc.1 -= my;
        if mx != 0.0 || my != 0.0 {
            ev.mouse_move(mx as i32, my as i32);
        }
        let (hx, hy) = (self.wheel.0.trunc(), self.wheel.1.trunc());
        self.wheel.0 -= hx;
        self.wheel.1 -= hy;
        if hy != 0.0 {
            ev.wheel(hy as i32, false);
        }
        if hx != 0.0 {
            ev.wheel(hx as i32, true);
        }
        // mouse buttons: R2/touchpad — left, L2 — right (with hysteresis on the trigger travel)
        let r2_on = if self.lbtn { d[6] > 50 } else { d[6] > 110 };
        let l2_on = if self.rbtn { d[5] > 50 } else { d[5] > 110 };
        let r2 = (r2_on && b & (1 << 7) != 0) || b & BIT_TOUCH != 0;
        let l2 = l2_on && b & (1 << 6) != 0;
        if r2 != self.lbtn {
            self.lbtn = r2;
            ev.button(false, r2);
        }
        if l2 != self.rbtn {
            self.rbtn = l2;
            ev.button(true, l2);
        }
        // keys
        let want = b & (BIT_CROSS | BIT_CIRCLE | (0xF << BIT_DPAD0));
        let changed = want ^ self.keys;
        for (bit, vk) in KEYS {
            if changed & bit != 0 {
                ev.key(vk, want & bit != 0);
            }
        }
        self.keys = want;
        ev.send();
    }

    /// Release everything the mode holds pressed (leaving the mode, link loss).
    pub fn release_all(&mut self) {
        let mut ev = Events::default();
        if self.lbtn {
            ev.button(false, false);
        }
        if self.rbtn {
            ev.button(true, false);
        }
        for (bit, vk) in KEYS {
            if self.keys & bit != 0 {
                ev.key(vk, false);
            }
        }
        self.lbtn = false;
        self.rbtn = false;
        self.keys = 0;
        ev.send();
    }
}

// VK: Enter, Esc, arrows
const KEYS: [(u32, u16); 6] = [
    (BIT_CROSS, 0x0D),
    (BIT_CIRCLE, 0x1B),
    (1 << BIT_DPAD0, 0x26),
    (1 << (BIT_DPAD0 + 1), 0x27),
    (1 << (BIT_DPAD0 + 2), 0x28),
    (1 << (BIT_DPAD0 + 3), 0x25),
];

#[derive(Default)]
struct Events {
    #[cfg(windows)]
    v: Vec<windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT>,
}

#[cfg(windows)]
mod win {
    pub use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
}

impl Events {
    #[cfg(windows)]
    fn mouse(&mut self, dx: i32, dy: i32, data: i32, flags: u32) {
        use win::*;
        self.v.push(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        });
    }
    #[cfg(windows)]
    fn mouse_move(&mut self, dx: i32, dy: i32) {
        self.mouse(dx, dy, 0, win::MOUSEEVENTF_MOVE);
    }
    #[cfg(windows)]
    fn wheel(&mut self, amount: i32, horizontal: bool) {
        self.mouse(0, 0, amount, if horizontal { win::MOUSEEVENTF_HWHEEL } else { win::MOUSEEVENTF_WHEEL });
    }
    #[cfg(windows)]
    fn button(&mut self, right: bool, down: bool) {
        use win::*;
        let f = match (right, down) {
            (false, true) => MOUSEEVENTF_LEFTDOWN,
            (false, false) => MOUSEEVENTF_LEFTUP,
            (true, true) => MOUSEEVENTF_RIGHTDOWN,
            (true, false) => MOUSEEVENTF_RIGHTUP,
        };
        self.mouse(0, 0, 0, f);
    }
    #[cfg(windows)]
    fn key(&mut self, vk: u16, down: bool) {
        use win::*;
        let ext = matches!(vk, 0x25..=0x28);
        let mut flags = if down { 0 } else { KEYEVENTF_KEYUP };
        if ext {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        self.v.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        });
    }
    #[cfg(windows)]
    fn send(self) {
        if !self.v.is_empty() {
            unsafe {
                win::SendInput(self.v.len() as u32, self.v.as_ptr(), std::mem::size_of::<win::INPUT>() as i32);
            }
        }
    }

    #[cfg(not(windows))]
    fn mouse_move(&mut self, _: i32, _: i32) {}
    #[cfg(not(windows))]
    fn wheel(&mut self, _: i32, _: bool) {}
    #[cfg(not(windows))]
    fn button(&mut self, _: bool, _: bool) {}
    #[cfg(not(windows))]
    fn key(&mut self, _: u16, _: bool) {}
    #[cfg(not(windows))]
    fn send(self) {}
}

/// Three quick PS presses (without other buttons) — turn the controller off.
/// Each press is shorter than `MAX_HOLD`, all three within `WINDOW`; fires on the release of the
/// third. Any other button together with PS (e.g. the PC control chord) resets the count.
#[derive(Default)]
pub struct TripleTap {
    prev: bool,
    down_at: Option<Instant>,
    taps: std::collections::VecDeque<Instant>,
}

impl TripleTap {
    pub const MAX_HOLD: Duration = Duration::from_millis(400);
    pub const WINDOW: Duration = Duration::from_millis(1200);

    /// `d` — DualSense USB input. true — the third quick press has just completed.
    pub fn feed(&mut self, d: &[u8], now: Instant) -> bool {
        let b = pressed(d);
        let ps = b & BIT_PS != 0;
        if b & !BIT_PS != 0 {
            // together with other buttons — not our gesture
            self.taps.clear();
            self.down_at = None;
            self.prev = ps;
            return false;
        }
        let mut fired = false;
        if ps && !self.prev {
            self.down_at = Some(now);
        } else if !ps && self.prev {
            match self.down_at.take() {
                Some(t) if now.duration_since(t) <= Self::MAX_HOLD => {
                    self.taps.push_back(now);
                    while self.taps.front().is_some_and(|&f| now.duration_since(f) > Self::WINDOW) {
                        self.taps.pop_front();
                    }
                    if self.taps.len() >= 3 {
                        self.taps.clear();
                        fired = true;
                    }
                }
                _ => self.taps.clear(), // a long hold is not a "press"
            }
        }
        self.prev = ps;
        fired
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle() -> Vec<u8> {
        let mut d = vec![0u8; 64];
        d[0] = 0x01;
        d[8] = 0x08; // d-pad at rest
        d
    }

    /// Feed a sequence (ms from start, PS pressed?, other buttons?) — how many times it fired.
    fn taps(seq: &[(u64, bool, bool)]) -> usize {
        let t0 = Instant::now();
        let mut t = TripleTap::default();
        seq.iter()
            .filter(|&&(ms, ps, other)| {
                let mut d = idle();
                if ps {
                    d[10] = 0x01;
                }
                if other {
                    d[9] = 0x04; // L2
                }
                t.feed(&d, t0 + Duration::from_millis(ms))
            })
            .count()
    }

    #[test]
    fn three_quick_ps_taps_fire_once() {
        let q = [(0, true, false), (100, false, false), (250, true, false), (350, false, false), (500, true, false), (600, false, false)];
        assert_eq!(taps(&q), 1);
        // a fourth right after — a new count, does not fire
        let mut more = q.to_vec();
        more.extend([(750, true, false), (850, false, false)]);
        assert_eq!(taps(&more), 1);
    }

    #[test]
    fn slow_or_long_or_chord_presses_do_not_fire() {
        // slow: between the first and the third > 1.2 s
        assert_eq!(taps(&[(0, true, false), (100, false, false), (700, true, false), (800, false, false), (1400, true, false), (1500, false, false)]), 0);
        // the second press is long (hold)
        assert_eq!(taps(&[(0, true, false), (100, false, false), (200, true, false), (900, false, false), (1000, true, false), (1100, false, false)]), 0);
        // PS together with L2 (the PC control chord)
        assert_eq!(taps(&[(0, true, false), (100, false, false), (200, true, true), (300, false, false), (400, true, false), (500, false, false)]), 0);
        // only two presses
        assert_eq!(taps(&[(0, true, false), (100, false, false), (200, true, false), (300, false, false)]), 0);
    }

    #[test]
    fn default_chord_is_ps_l2_r2() {
        let m = parse_chord(DEFAULT_CHORD);
        assert_eq!(m, BIT_PS | (1 << 6) | (1 << 7));
        assert_eq!(chord_name(m), DEFAULT_CHORD);
        assert_eq!(parse_chord("ps+l2 + R2"), m, "case and spaces do not matter");
    }

    #[test]
    fn chord_name_roundtrip_with_dpad() {
        let m = parse_chord("Options + Up + Left");
        assert_eq!(parse_chord(&chord_name(m)), m);
        assert_eq!(m.count_ones(), 3);
    }

    #[test]
    fn pressed_buttons_and_hat() {
        assert_eq!(pressed(&idle()), 0);
        let mut d = idle();
        d[8] = 0x20 | 0x08;
        assert_eq!(pressed(&d), BIT_CROSS);
        d[8] = 0x01; // up-right
        assert_eq!(pressed(&d), (1 << BIT_DPAD0) | (1 << (BIT_DPAD0 + 1)));
        d[8] = 0x08;
        d[10] = 0x01;
        assert_eq!(pressed(&d), BIT_PS);
        assert_eq!(pressed(&[0u8; 5]), 0, "report too short");
    }
}

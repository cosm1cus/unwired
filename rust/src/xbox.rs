//! "Xbox 360" mode: Windows sees a wired Xbox 360 controller (045E:028E) with the built-in
//! XInput driver, for games that do not know DualSense. DualSense buttons, sticks and triggers
//! are translated into an XInput report, and the game's rumble into DualSense rumble.
//! Adaptive triggers, HD haptics, speaker and microphone are unavailable in this mode (XInput has none).

/// How Windows sees the controller.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Persona {
    #[default]
    DualSense,
    Xbox360,
}

impl Persona {
    /// Value from settings.json: "dualsense" | "xbox360" (unknown means DualSense).
    pub fn from_setting(s: &str) -> Persona {
        if s.eq_ignore_ascii_case("xbox360") { Persona::Xbox360 } else { Persona::DualSense }
    }
    pub fn setting(self) -> &'static str {
        match self {
            Persona::DualSense => "dualsense",
            Persona::Xbox360 => "xbox360",
        }
    }
    pub fn to_u8(self) -> u8 {
        self as u8
    }
    pub fn from_u8(v: u8) -> Persona {
        if v == Persona::Xbox360 as u8 { Persona::Xbox360 } else { Persona::DualSense }
    }
    /// Name for the log and the window.
    pub fn name(self) -> &'static str {
        match self {
            Persona::DualSense => "DualSense",
            Persona::Xbox360 => "Xbox 360 controller",
        }
    }
}

pub const VID: u16 = 0x045E;
pub const PID: u16 = 0x028E;
pub const BCD: u16 = 0x0114;

/// Endpoints: 0x81 — controller reports (IN), 0x01 — rumble and LEDs (OUT).
pub const EP_IN: u32 = 1;
pub const EP_OUT: u32 = 1;

pub const DEVICE_DESC: [u8; 18] = [
    0x12, 0x01, 0x00, 0x02, 0xFF, 0xFF, 0xFF, 0x40, 0x5E, 0x04, 0x8E, 0x02, 0x14, 0x01, 0x01, 0x02, 0x03, 0x01,
];

/// Minimal configuration of a wired Xbox 360 controller: one XInput interface (FF/5D/01),
/// the vendor descriptor 0x21 and two interrupt endpoints. This configuration is enough for the
/// Windows driver (xusb22) — hardware adapters that pretend to be an Xbox 360 controller do the same.
pub const CONFIG_DESC: [u8; 48] = [
    0x09, 0x02, 0x30, 0x00, 0x01, 0x01, 0x00, 0x80, 0xFA, // configuration: 48 bytes, 1 interface, 500 mA
    0x09, 0x04, 0x00, 0x00, 0x02, 0xFF, 0x5D, 0x01, 0x00, // interface 0: 2 endpoints, XInput class
    0x10, 0x21, 0x10, 0x01, 0x01, 0x24, 0x81, 0x14, 0x03, 0x00, 0x03, 0x13, 0x01, 0x00, 0x03, 0x00,
    0x07, 0x05, 0x81, 0x03, 0x20, 0x00, 0x01, // IN 0x81, interrupt, 32 bytes, every 1 ms
    0x07, 0x05, 0x01, 0x03, 0x20, 0x00, 0x08, // OUT 0x01, interrupt, 32 bytes, every 8 ms
];

/// String descriptors (index → text).
pub fn string(idx: u8) -> Option<&'static str> {
    match idx {
        1 => Some("©Microsoft Corporation"),
        2 => Some("Controller"),
        3 => Some("UNWIRED"),
        _ => None,
    }
}

/// DualSense USB input (report 0x01, ≥ 11 bytes) → 20-byte XInput report.
pub fn input_report(ds: &[u8]) -> [u8; 20] {
    let mut r = [0u8; 20];
    r[1] = 0x14;
    if ds.len() < 11 {
        return r;
    }
    let (b0, b1, b2) = (ds[8], ds[9], ds[10]);
    // d-pad: hat 0..7 clockwise from "up", 8 — released
    let hat = b0 & 0x0F;
    let mut lo = 0u8;
    if matches!(hat, 7 | 0 | 1) {
        lo |= 0x01; // up
    }
    if matches!(hat, 3..=5) {
        lo |= 0x02; // down
    }
    if matches!(hat, 5..=7) {
        lo |= 0x04; // left
    }
    if matches!(hat, 1..=3) {
        lo |= 0x08; // right
    }
    if b1 & 0x20 != 0 {
        lo |= 0x10; // Options → Start
    }
    if b1 & 0x10 != 0 || b2 & 0x02 != 0 {
        lo |= 0x20; // Create or touchpad click → Back
    }
    if b1 & 0x40 != 0 {
        lo |= 0x40; // L3
    }
    if b1 & 0x80 != 0 {
        lo |= 0x80; // R3
    }
    let mut hi = 0u8;
    if b1 & 0x01 != 0 {
        hi |= 0x01; // L1 → LB
    }
    if b1 & 0x02 != 0 {
        hi |= 0x02; // R1 → RB
    }
    if b2 & 0x01 != 0 {
        hi |= 0x04; // PS → Guide
    }
    if b0 & 0x20 != 0 {
        hi |= 0x10; // ✕ → A
    }
    if b0 & 0x40 != 0 {
        hi |= 0x20; // ○ → B
    }
    if b0 & 0x10 != 0 {
        hi |= 0x40; // □ → X
    }
    if b0 & 0x80 != 0 {
        hi |= 0x80; // △ → Y
    }
    r[2] = lo;
    r[3] = hi;
    r[4] = ds[5]; // L2
    r[5] = ds[6]; // R2
    r[6..8].copy_from_slice(&axis(ds[1]).to_le_bytes());
    r[8..10].copy_from_slice(&(!axis(ds[2])).to_le_bytes()); // in XInput "up" is positive
    r[10..12].copy_from_slice(&axis(ds[3]).to_le_bytes());
    r[12..14].copy_from_slice(&(!axis(ds[4])).to_le_bytes());
    r
}

/// 0..255 (center 128) → -32768..32767.
fn axis(v: u8) -> i16 {
    (((v as i32) << 8 | v as i32) - 32768) as i16
}

/// Report from the game on the OUT endpoint. Rumble: 00 08 00 <large motor> <small motor> 00 00 00.
/// Returns (large, small); LEDs (01 03 xx) and anything else — None.
pub fn rumble(out: &[u8]) -> Option<(u8, u8)> {
    (out.len() >= 5 && out[0] == 0x00 && out[1] >= 0x05).then(|| (out[3], out[4]))
}

/// DualSense USB output report 0x02 with rumble only (compatibility mode): the rest of the state
/// (light bar, triggers) is left alone — flags for the motors only.
pub fn dualsense_rumble_report(large: u8, small: u8) -> Vec<u8> {
    let mut r = vec![0u8; 48];
    r[0] = 0x02;
    r[1] = 0x01 | 0x02; // rumble in compatibility mode + select haptics instead of audio
    r[3] = small; // right (small) motor
    r[4] = large; // left (large) motor
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle() -> Vec<u8> {
        let mut d = vec![0u8; 64];
        d[0] = 0x01;
        d[1..5].fill(0x80);
        d[8] = 0x08;
        d
    }

    #[test]
    fn config_descriptor_is_well_formed() {
        assert_eq!(u16::from_le_bytes([CONFIG_DESC[2], CONFIG_DESC[3]]) as usize, CONFIG_DESC.len());
        let mut i = 0;
        while i < CONFIG_DESC.len() {
            assert!(CONFIG_DESC[i] >= 2);
            i += CONFIG_DESC[i] as usize;
        }
        assert_eq!(i, CONFIG_DESC.len());
        assert_eq!(u16::from_le_bytes([DEVICE_DESC[8], DEVICE_DESC[9]]), VID);
        assert_eq!(u16::from_le_bytes([DEVICE_DESC[10], DEVICE_DESC[11]]), PID);
        assert_eq!(u16::from_le_bytes([DEVICE_DESC[12], DEVICE_DESC[13]]), BCD);
    }

    #[test]
    fn idle_controller_is_centered() {
        let r = input_report(&idle());
        assert_eq!(&r[..6], &[0x00, 0x14, 0, 0, 0, 0]);
        for i in [6, 8, 10, 12] {
            let v = i16::from_le_bytes([r[i], r[i + 1]]);
            assert!(v.abs() <= 256, "stick at center: {v} at byte {i}");
        }
    }

    #[test]
    fn sticks_full_range_and_y_inverted() {
        let mut d = idle();
        d[1] = 0; // left stick left
        d[2] = 0; // and up
        d[3] = 255; // right stick right
        d[4] = 255; // and down
        let r = input_report(&d);
        let v = |i: usize| i16::from_le_bytes([r[i], r[i + 1]]);
        assert_eq!(v(6), -32768);
        assert_eq!(v(8), 32767, "up on DualSense is positive in XInput");
        assert_eq!(v(10), 32767);
        assert_eq!(v(12), -32768);
    }

    #[test]
    fn buttons_map_to_xbox_layout() {
        let mut d = idle();
        d[8] = 0x20 | 0x40 | 0x10 | 0x80 | 0x08; // ✕ ○ □ △, d-pad released
        d[9] = 0x01 | 0x02 | 0x10 | 0x20 | 0x40 | 0x80; // L1 R1 Create Options L3 R3
        d[10] = 0x01; // PS
        d[5] = 200;
        d[6] = 30;
        let r = input_report(&d);
        assert_eq!(r[2], 0x10 | 0x20 | 0x40 | 0x80, "Start, Back, L3, R3; d-pad released");
        assert_eq!(r[3], 0x01 | 0x02 | 0x04 | 0x10 | 0x20 | 0x40 | 0x80);
        assert_eq!((r[4], r[5]), (200, 30));
    }

    #[test]
    fn dpad_diagonals() {
        let mut d = idle();
        for (hat, want) in [(0, 0x01), (1, 0x09), (2, 0x08), (3, 0x0A), (4, 0x02), (5, 0x06), (6, 0x04), (7, 0x05), (8, 0)] {
            d[8] = hat;
            assert_eq!(input_report(&d)[2], want, "hat {hat}");
        }
    }

    #[test]
    fn touchpad_click_is_back() {
        let mut d = idle();
        d[10] = 0x02;
        assert_eq!(input_report(&d)[2], 0x20);
    }

    #[test]
    fn rumble_parse_and_dualsense_report() {
        assert_eq!(rumble(&[0x00, 0x08, 0x00, 0xC0, 0x40, 0, 0, 0]), Some((0xC0, 0x40)));
        assert_eq!(rumble(&[0x01, 0x03, 0x06]), None, "LEDs are not rumble");
        let r = dualsense_rumble_report(0xC0, 0x40);
        assert_eq!(r.len(), 48);
        assert_eq!((r[0], r[1], r[2], r[3], r[4]), (0x02, 0x03, 0x00, 0x40, 0xC0));
    }

    #[test]
    fn persona_setting_roundtrip() {
        for p in [Persona::DualSense, Persona::Xbox360] {
            assert_eq!(Persona::from_setting(p.setting()), p);
            assert_eq!(Persona::from_u8(p.to_u8()), p);
        }
        assert_eq!(Persona::from_setting("whatever"), Persona::DualSense);
    }
}

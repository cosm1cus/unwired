//! Режим «Xbox 360»: Windows бачить дротовий геймпад Xbox 360 (045E:028E) з вбудованим
//! драйвером XInput — для ігор, які не знають DualSense. Кнопки, стіки й тригери DualSense
//! перекладаємо у звіт XInput, а вібрацію гри — у вібрацію DualSense.
//! Адаптивні тригери, HD-хаптика, динамік і мікрофон у цьому режимі недоступні (XInput їх не має).

/// Як Windows бачить геймпад.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Persona {
    #[default]
    DualSense,
    Xbox360,
}

impl Persona {
    /// Значення з settings.json: "dualsense" | "xbox360" (невідоме — DualSense).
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
    /// Назва для логу й вікна.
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

/// Ендпоінти: 0x81 — звіти геймпада (IN), 0x01 — вібрація й світлодіоди (OUT).
pub const EP_IN: u32 = 1;
pub const EP_OUT: u32 = 1;

pub const DEVICE_DESC: [u8; 18] = [
    0x12, 0x01, 0x00, 0x02, 0xFF, 0xFF, 0xFF, 0x40, 0x5E, 0x04, 0x8E, 0x02, 0x14, 0x01, 0x01, 0x02, 0x03, 0x01,
];

/// Мінімальна конфігурація дротового геймпада Xbox 360: один інтерфейс XInput (FF/5D/01),
/// фірмовий дескриптор 0x21 і два interrupt-ендпоінти. Такої конфігурації досить драйверу
/// Windows (xusb22) — так роблять і апаратні адаптери, що прикидаються геймпадом Xbox 360.
pub const CONFIG_DESC: [u8; 48] = [
    0x09, 0x02, 0x30, 0x00, 0x01, 0x01, 0x00, 0x80, 0xFA, // конфігурація: 48 байт, 1 інтерфейс, 500 мА
    0x09, 0x04, 0x00, 0x00, 0x02, 0xFF, 0x5D, 0x01, 0x00, // інтерфейс 0: 2 ендпоінти, клас XInput
    0x10, 0x21, 0x10, 0x01, 0x01, 0x24, 0x81, 0x14, 0x03, 0x00, 0x03, 0x13, 0x01, 0x00, 0x03, 0x00,
    0x07, 0x05, 0x81, 0x03, 0x20, 0x00, 0x01, // IN 0x81, interrupt, 32 байти, кожну 1 мс
    0x07, 0x05, 0x01, 0x03, 0x20, 0x00, 0x08, // OUT 0x01, interrupt, 32 байти, кожні 8 мс
];

/// Рядкові дескриптори (індекс → текст).
pub fn string(idx: u8) -> Option<&'static str> {
    match idx {
        1 => Some("©Microsoft Corporation"),
        2 => Some("Controller"),
        3 => Some("DS5BRIDGE"),
        _ => None,
    }
}

/// USB-інпут DualSense (звіт 0x01, ≥ 11 байт) → 20-байтний звіт XInput.
pub fn input_report(ds: &[u8]) -> [u8; 20] {
    let mut r = [0u8; 20];
    r[1] = 0x14;
    if ds.len() < 11 {
        return r;
    }
    let (b0, b1, b2) = (ds[8], ds[9], ds[10]);
    // хрестовина: «капелюшок» 0..7 за годинниковою стрілкою від «вгору», 8 — відпущено
    let hat = b0 & 0x0F;
    let mut lo = 0u8;
    if matches!(hat, 7 | 0 | 1) {
        lo |= 0x01; // вгору
    }
    if matches!(hat, 3..=5) {
        lo |= 0x02; // вниз
    }
    if matches!(hat, 5..=7) {
        lo |= 0x04; // вліво
    }
    if matches!(hat, 1..=3) {
        lo |= 0x08; // вправо
    }
    if b1 & 0x20 != 0 {
        lo |= 0x10; // Options → Start
    }
    if b1 & 0x10 != 0 || b2 & 0x02 != 0 {
        lo |= 0x20; // Create або натискання тачпада → Back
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
    r[8..10].copy_from_slice(&(!axis(ds[2])).to_le_bytes()); // у XInput «вгору» — плюс
    r[10..12].copy_from_slice(&axis(ds[3]).to_le_bytes());
    r[12..14].copy_from_slice(&(!axis(ds[4])).to_le_bytes());
    r
}

/// 0..255 (центр 128) → -32768..32767.
fn axis(v: u8) -> i16 {
    (((v as i32) << 8 | v as i32) - 32768) as i16
}

/// Звіт від гри на ендпоінт OUT. Вібрація: 00 08 00 <великий мотор> <малий мотор> 00 00 00.
/// Повертає (великий, малий); світлодіоди (01 03 xx) та інше — None.
pub fn rumble(out: &[u8]) -> Option<(u8, u8)> {
    (out.len() >= 5 && out[0] == 0x00 && out[1] >= 0x05).then(|| (out[3], out[4]))
}

/// USB output-звіт DualSense 0x02 з самою вібрацією (режим сумісності): решту стану
/// (лайтбар, тригери) не чіпаємо — прапорці лише для моторів.
pub fn dualsense_rumble_report(large: u8, small: u8) -> Vec<u8> {
    let mut r = vec![0u8; 48];
    r[0] = 0x02;
    r[1] = 0x01 | 0x02; // вібрація в режимі сумісності + вибір хаптики замість аудіо
    r[3] = small; // правий (малий) мотор
    r[4] = large; // лівий (великий) мотор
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
            assert!(v.abs() <= 256, "стік у центрі: {v} на байті {i}");
        }
    }

    #[test]
    fn sticks_full_range_and_y_inverted() {
        let mut d = idle();
        d[1] = 0; // лівий стік вліво
        d[2] = 0; // і вгору
        d[3] = 255; // правий вправо
        d[4] = 255; // і вниз
        let r = input_report(&d);
        let v = |i: usize| i16::from_le_bytes([r[i], r[i + 1]]);
        assert_eq!(v(6), -32768);
        assert_eq!(v(8), 32767, "вгору на DualSense — плюс у XInput");
        assert_eq!(v(10), 32767);
        assert_eq!(v(12), -32768);
    }

    #[test]
    fn buttons_map_to_xbox_layout() {
        let mut d = idle();
        d[8] = 0x20 | 0x40 | 0x10 | 0x80 | 0x08; // ✕ ○ □ △, хрестовина відпущена
        d[9] = 0x01 | 0x02 | 0x10 | 0x20 | 0x40 | 0x80; // L1 R1 Create Options L3 R3
        d[10] = 0x01; // PS
        d[5] = 200;
        d[6] = 30;
        let r = input_report(&d);
        assert_eq!(r[2], 0x10 | 0x20 | 0x40 | 0x80, "Start, Back, L3, R3; хрестовина відпущена");
        assert_eq!(r[3], 0x01 | 0x02 | 0x04 | 0x10 | 0x20 | 0x40 | 0x80);
        assert_eq!((r[4], r[5]), (200, 30));
    }

    #[test]
    fn dpad_diagonals() {
        let mut d = idle();
        for (hat, want) in [(0, 0x01), (1, 0x09), (2, 0x08), (3, 0x0A), (4, 0x02), (5, 0x06), (6, 0x04), (7, 0x05), (8, 0)] {
            d[8] = hat;
            assert_eq!(input_report(&d)[2], want, "капелюшок {hat}");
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
        assert_eq!(rumble(&[0x01, 0x03, 0x06]), None, "світлодіоди — не вібрація");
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

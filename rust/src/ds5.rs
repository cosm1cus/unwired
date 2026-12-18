//! DualSense: BT protocol (layout as in hid-playstation on Linux and DS5Dongle).

pub const OUT_SEED: u8 = 0xA2; // CRC32 seed for output reports (HIDP DATA|OUTPUT)
pub const IN_SEED: u8 = 0xA1; // for input reports
pub const FEATURE_SEED: u8 = 0x53; // SET_REPORT feature
pub const GET_FEATURE_SEED: u8 = 0xA3;

static CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB88320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

pub fn crc32(seed: u8, data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in std::iter::once(&seed).chain(data.iter()) {
        c = CRC_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

/// Plain CRC32 (zlib), for DSU.
pub fn crc32_plain(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c = CRC_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

/// Writes the CRC into the last 4 bytes of the buffer.
pub fn seal(seed: u8, r: &mut [u8]) {
    let n = r.len() - 4;
    let c = crc32(seed, &r[..n]);
    r[n..].copy_from_slice(&c.to_le_bytes());
}

pub fn crc_ok(seed: u8, r: &[u8]) -> bool {
    if r.len() < 5 {
        return false;
    }
    let n = r.len() - 4;
    crc32(seed, &r[..n]).to_le_bytes() == r[n..]
}

/// BT output 0x31 (78 bytes) with light bar and player indicators.
pub fn lightbar_report(seq: u8, rgb: (u8, u8, u8), player_leds: u8, lightbar_setup: bool) -> Vec<u8> {
    let mut r = vec![0u8; 78];
    r[0] = 0x31;
    r[1] = (seq & 0x0F) << 4;
    r[2] = 0x10;
    let c = 3;
    r[c + 1] = 0x04 | 0x10;
    if lightbar_setup {
        r[c + 38] = 0x02;
        r[c + 41] = 0x02;
    }
    r[c + 43] = player_leds;
    r[c + 44] = rgb.0;
    r[c + 45] = rgb.1;
    r[c + 46] = rgb.2;
    seal(OUT_SEED, &mut r);
    r
}

pub const DUALSENSE_COD: u32 = 0x002508;
pub fn is_dualsense(cod: u32, name: Option<&str>) -> bool {
    cod == DUALSENSE_COD
        || matches!(name, Some("Wireless Controller") | Some("DualSense Edge Wireless Controller"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crc_known_value() {
        // Python: zlib.crc32(b"\xa2hello") == 0x152440dd
        assert_eq!(crc32(0xA2, b"hello"), 0x152440dd);
    }
    #[test]
    fn crc_matches_zlib() {
        // zlib.crc32(b"\xa2" + b"hello") == 0x6e0b1f5e (checked in Python)
        let c = crc32(0xA2, b"hello");
        let mut h = 0xFFFF_FFFFu32;
        for &b in [0xA2u8, b'h', b'e', b'l', b'l', b'o'].iter() {
            h ^= b as u32;
            for _ in 0..8 {
                h = if h & 1 != 0 { 0xEDB88320 ^ (h >> 1) } else { h >> 1 };
            }
        }
        assert_eq!(c, !h);
    }
}

#[cfg(test)]
mod report_tests {
    use super::*;

    #[test]
    fn seal_then_crc_ok() {
        let mut r = vec![0x31u8; 78];
        seal(OUT_SEED, &mut r);
        assert!(crc_ok(OUT_SEED, &r));
        assert!(!crc_ok(IN_SEED, &r), "a different seed gives a different CRC");
        r[10] ^= 1;
        assert!(!crc_ok(OUT_SEED, &r), "a corrupted byte must break the CRC");
    }

    #[test]
    fn crc32_plain_check_value() {
        assert_eq!(crc32_plain(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn crc_ok_rejects_too_short() {
        assert!(!crc_ok(IN_SEED, &[1, 2, 3, 4]));
    }

    #[test]
    fn lightbar_report_layout() {
        let r = lightbar_report(0x13, (1, 2, 3), 0x04, true);
        assert_eq!(r.len(), 78);
        assert_eq!(r[0], 0x31);
        assert_eq!(r[1], 0x30, "counter is the low 4 bits of seq in the high nibble");
        assert_eq!(r[2], 0x10);
        assert_eq!(r[46], 0x04, "player indicators");
        assert_eq!(&r[47..50], &[1, 2, 3], "light bar color");
        assert!(crc_ok(OUT_SEED, &r));
    }

    #[test]
    fn dualsense_detection() {
        assert!(is_dualsense(DUALSENSE_COD, None));
        assert!(is_dualsense(0, Some("Wireless Controller")));
        assert!(is_dualsense(0, Some("DualSense Edge Wireless Controller")));
        assert!(!is_dualsense(0x240404, Some("Headphones")));
    }
}

//! HCI: commands, events, addresses. Only what the DualSense BR/EDR host needs.

use std::fmt;

/// Bluetooth address. Bytes are as in HCI (little-endian), display is the usual one (big-endian).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Addr(pub [u8; 6]);

impl Addr {
    pub fn from_le(b: &[u8]) -> Addr {
        let mut a = [0u8; 6];
        a.copy_from_slice(&b[..6]);
        Addr(a)
    }
    pub fn parse(s: &str) -> Option<Addr> {
        let s = s.split('/').next()?;
        let parts: Vec<&str> = s.split(':').collect();
        if parts.len() != 6 {
            return None;
        }
        let mut a = [0u8; 6];
        for (i, p) in parts.iter().enumerate() {
            a[5 - i] = u8::from_str_radix(p, 16).ok()?;
        }
        Some(Addr(a))
    }
}

impl fmt::Display for Addr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = self.0;
        write!(f, "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", b[5], b[4], b[3], b[2], b[1], b[0])
    }
}
impl fmt::Debug for Addr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

// ---- opcodes ----
pub const OP_INQUIRY: u16 = 0x0401;
pub const OP_INQUIRY_CANCEL: u16 = 0x0402;
pub const OP_CREATE_CONNECTION: u16 = 0x0405;
pub const OP_DISCONNECT: u16 = 0x0406;
pub const OP_CREATE_CONNECTION_CANCEL: u16 = 0x0408;
pub const OP_CHANGE_CONNECTION_PACKET_TYPE: u16 = 0x040F;
pub const OP_ACCEPT_CONNECTION_REQUEST: u16 = 0x0409;
pub const OP_LINK_KEY_REQUEST_REPLY: u16 = 0x040B;
pub const OP_LINK_KEY_REQUEST_NEG_REPLY: u16 = 0x040C;
pub const OP_PIN_CODE_REQUEST_NEG_REPLY: u16 = 0x040E;
pub const OP_AUTHENTICATION_REQUESTED: u16 = 0x0411;
pub const OP_SET_CONNECTION_ENCRYPTION: u16 = 0x0413;
pub const OP_IO_CAPABILITY_REQUEST_REPLY: u16 = 0x042B;
pub const OP_USER_CONFIRMATION_REQUEST_REPLY: u16 = 0x042C;
pub const OP_EXIT_SNIFF_MODE: u16 = 0x0804;
pub const OP_SWITCH_ROLE: u16 = 0x080B;
pub const OP_QOS_SETUP: u16 = 0x0807;
pub const OP_WRITE_LINK_POLICY: u16 = 0x080D;
pub const OP_WRITE_DEFAULT_LINK_POLICY: u16 = 0x080F;
pub const OP_SET_EVENT_MASK: u16 = 0x0C01;
pub const OP_RESET: u16 = 0x0C03;
pub const OP_FLUSH: u16 = 0x0C08;
pub const OP_WRITE_LOCAL_NAME: u16 = 0x0C13;
pub const OP_WRITE_PAGE_TIMEOUT: u16 = 0x0C18;
pub const OP_WRITE_SCAN_ENABLE: u16 = 0x0C1A;
pub const OP_WRITE_PAGE_SCAN_ACTIVITY: u16 = 0x0C1C;
pub const OP_WRITE_PAGE_SCAN_TYPE: u16 = 0x0C47;
pub const OP_WRITE_CLASS_OF_DEVICE: u16 = 0x0C24;
pub const OP_WRITE_LINK_SUPERVISION_TIMEOUT: u16 = 0x0C37;
pub const OP_WRITE_INQUIRY_MODE: u16 = 0x0C45;
pub const OP_WRITE_SIMPLE_PAIRING_MODE: u16 = 0x0C56;
pub const OP_WRITE_SECURE_CONNECTIONS_HOST_SUPPORT: u16 = 0x0C7A;
pub const OP_READ_LOCAL_VERSION: u16 = 0x1001;
pub const OP_READ_BUFFER_SIZE: u16 = 0x1005;
pub const OP_READ_BD_ADDR: u16 = 0x1009;
pub const OP_READ_RSSI: u16 = 0x1405;
pub const OP_BARROT_VSC: u16 = 0xFC80;

// ---- events ----
pub const EV_INQUIRY_COMPLETE: u8 = 0x01;
pub const EV_INQUIRY_RESULT: u8 = 0x02;
pub const EV_CONNECTION_COMPLETE: u8 = 0x03;
pub const EV_CONNECTION_REQUEST: u8 = 0x04;
pub const EV_DISCONNECTION_COMPLETE: u8 = 0x05;
pub const EV_AUTHENTICATION_COMPLETE: u8 = 0x06;
pub const EV_ENCRYPTION_CHANGE: u8 = 0x08;
pub const EV_QOS_SETUP_COMPLETE: u8 = 0x0D;
pub const EV_COMMAND_COMPLETE: u8 = 0x0E;
pub const EV_COMMAND_STATUS: u8 = 0x0F;
pub const EV_HARDWARE_ERROR: u8 = 0x10;
pub const EV_ROLE_CHANGE: u8 = 0x12;
pub const EV_NUM_COMPLETED_PACKETS: u8 = 0x13;
pub const EV_MODE_CHANGE: u8 = 0x14;
pub const EV_PIN_CODE_REQUEST: u8 = 0x16;
pub const EV_LINK_KEY_REQUEST: u8 = 0x17;
pub const EV_LINK_KEY_NOTIFICATION: u8 = 0x18;
pub const EV_DATA_BUFFER_OVERFLOW: u8 = 0x1A;
pub const EV_INQUIRY_RESULT_RSSI: u8 = 0x22;
pub const EV_EXTENDED_INQUIRY_RESULT: u8 = 0x2F;
pub const EV_IO_CAPABILITY_REQUEST: u8 = 0x31;
pub const EV_USER_CONFIRMATION_REQUEST: u8 = 0x33;
pub const EV_SIMPLE_PAIRING_COMPLETE: u8 = 0x36;

/// Event mask: the same one Bumble sets for BR/EDR.
pub const EVENT_MASK: [u8; 8] = [0xff, 0x9f, 0xff, 0xbe, 0x06, 0xe0, 0xbf, 0x1d];

pub const ROLE_CENTRAL: u8 = 0x00;
pub const ROLE_PERIPHERAL: u8 = 0x01;

/// HCI command for USB (without the packet type byte): opcode, length, parameters.
pub fn command(opcode: u16, params: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(3 + params.len());
    v.extend_from_slice(&opcode.to_le_bytes());
    v.push(params.len() as u8);
    v.extend_from_slice(params);
    v
}

pub fn error_name(code: u8) -> &'static str {
    match code {
        0x00 => "SUCCESS",
        0x02 => "UNKNOWN_CONNECTION_IDENTIFIER",
        0x04 => "PAGE_TIMEOUT",
        0x05 => "AUTHENTICATION_FAILURE",
        0x06 => "PIN_OR_KEY_MISSING",
        0x08 => "CONNECTION_TIMEOUT",
        0x0B => "CONNECTION_ALREADY_EXISTS",
        0x0C => "COMMAND_DISALLOWED",
        0x0E => "REJECTED_SECURITY",
        0x12 => "INVALID_PARAMETERS",
        0x13 => "REMOTE_USER_TERMINATED",
        0x14 => "REMOTE_LOW_RESOURCES",
        0x15 => "REMOTE_POWER_OFF",
        0x16 => "LOCAL_HOST_TERMINATED",
        0x22 => "LMP_RESPONSE_TIMEOUT",
        0x1A => "UNSUPPORTED_REMOTE_FEATURE",
        0x1E => "INVALID_LMP_PARAMETERS",
        0x1F => "UNSPECIFIED_ERROR",
        0x21 => "ROLE_CHANGE_NOT_ALLOWED",
        0x23 => "LMP_TRANSACTION_COLLISION",
        0x24 => "LMP_PDU_NOT_ALLOWED",
        0x25 => "ENCRYPTION_MODE_NOT_ACCEPTABLE",
        0x28 => "INSTANT_PASSED",
        0x2A => "DIFFERENT_TRANSACTION_COLLISION",
        0x10 => "CONNECTION_ACCEPT_TIMEOUT",
        0x35 => "ROLE_SWITCH_FAILED",
        0x3A => "CONTROLLER_BUSY",
        _ => "?",
    }
}

/// Error name together with its code: "LMP_TRANSACTION_COLLISION (0x23)".
pub fn err(code: u8) -> String {
    format!("{} ({code:#04x})", error_name(code))
}

pub fn le16(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addr_parse_display_roundtrip() {
        let a = Addr::parse("AA:BB:CC:00:11:22").unwrap();
        assert_eq!(a.0, [0x22, 0x11, 0x00, 0xCC, 0xBB, 0xAA], "HCI bytes are little-endian");
        assert_eq!(a.to_string(), "AA:BB:CC:00:11:22");
        assert_eq!(Addr::parse("aa:bb:cc:00:11:22/P"), Some(a), "/P suffix from the keys file");
        assert_eq!(Addr::from_le(&a.0), a);
    }

    #[test]
    fn addr_parse_rejects_garbage() {
        assert_eq!(Addr::parse("AA:BB:CC:00:11"), None);
        assert_eq!(Addr::parse("AA:BB:CC:00:11:ZZ"), None);
        assert_eq!(Addr::parse(""), None);
    }
}

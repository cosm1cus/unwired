//! Pairing keys. The file format is the same as Bumble's (data/ds5_keys.json), so the Python and
//! Rust versions of the bridge use the same keys.

use crate::hci::Addr;
use serde_json::{json, Map, Value};
use std::path::PathBuf;

#[derive(Clone)]
pub struct KeyStore {
    path: PathBuf,
}

impl KeyStore {
    pub fn new(path: PathBuf) -> KeyStore {
        KeyStore { path }
    }

    fn load(&self) -> Map<String, Value> {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }

    fn ns(root: &Map<String, Value>) -> Map<String, Value> {
        root.get("__DEFAULT__").and_then(|v| v.as_object().cloned()).unwrap_or_default()
    }

    pub fn get(&self, addr: Addr) -> Option<[u8; 16]> {
        let root = self.load();
        let ns = Self::ns(&root);
        let entry = ns.get(&format!("{addr}/P"))?;
        let hex = entry.get("link_key")?.get("value")?.as_str()?;
        let bytes = hex_decode(hex)?;
        bytes.try_into().ok()
    }

    pub fn put(&self, addr: Addr, key: [u8; 16], key_type: u8) {
        let mut root = self.load();
        let mut ns = Self::ns(&root);
        let authenticated = matches!(key_type, 5 | 8);
        ns.insert(
            format!("{addr}/P"),
            json!({"link_key": {"value": hex_encode(&key), "authenticated": authenticated},
                   "link_key_type": key_type}),
        );
        root.insert("__DEFAULT__".into(), Value::Object(ns));
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&self.path, serde_json::to_string_pretty(&Value::Object(root)).unwrap());
    }

    pub fn remove(&self, addr: Addr) {
        let mut root = self.load();
        let mut ns = Self::ns(&root);
        ns.remove(&format!("{addr}/P"));
        root.insert("__DEFAULT__".into(), Value::Object(ns));
        let _ = std::fs::write(&self.path, serde_json::to_string_pretty(&Value::Object(root)).unwrap());
    }

    /// All paired controllers.
    pub fn peers(&self) -> Vec<Addr> {
        Self::ns(&self.load()).keys().filter_map(|k| Addr::parse(k)).collect()
    }
}

pub fn hex_encode(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    // non-ASCII: slicing s[i..i + 2] could otherwise panic in the middle of a character
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// Address of the dongle the controllers are paired with (data/ds5_dongle.json).
pub fn load_dongle_address(path: &PathBuf) -> Option<Addr> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    Addr::parse(v.get("address")?.as_str()?)
}

pub fn save_dongle_address(path: &PathBuf, addr: Addr) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, json!({"address": addr.to_string()}).to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_roundtrip() {
        let b = [0x00, 0x7f, 0xab, 0xff];
        assert_eq!(hex_encode(&b), "007fabff");
        assert_eq!(hex_decode("007fabff").unwrap(), b);
        assert_eq!(hex_decode("007FABFF").unwrap(), b);
    }

    #[test]
    fn hex_decode_rejects_bad_input_without_panic() {
        assert_eq!(hex_decode("abc"), None);
        assert_eq!(hex_decode("zz"), None);
        assert_eq!(hex_decode("aé0"), None, "non-ASCII must not panic at a character boundary");
    }

    #[test]
    fn keystore_put_get_remove() {
        let path = std::env::temp_dir().join(format!("ds5_keys_test_{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let ks = KeyStore::new(path.clone());
        let a = Addr::parse("AA:BB:CC:00:11:22").unwrap();
        let key = [7u8; 16];
        assert_eq!(ks.get(a), None);
        ks.put(a, key, 4);
        assert_eq!(ks.get(a), Some(key));
        assert_eq!(ks.peers(), vec![a]);
        ks.remove(a);
        assert_eq!(ks.get(a), None);
        assert!(ks.peers().is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn dongle_address_roundtrip() {
        let path = std::env::temp_dir().join(format!("ds5_dongle_test_{}.json", std::process::id()));
        let a = Addr::parse("02:00:00:DA:00:01").unwrap();
        save_dongle_address(&path, a);
        assert_eq!(load_dongle_address(&path), Some(a));
        let _ = std::fs::remove_file(&path);
    }
}

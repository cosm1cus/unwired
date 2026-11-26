//! Ключі сполучення. Формат файлу — як у Bumble (data/ds5_keys.json), тож Python- і
//! Rust-версії моста користуються тими самими ключами.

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

    /// Усі сполучені контролери.
    pub fn peers(&self) -> Vec<Addr> {
        Self::ns(&self.load()).keys().filter_map(|k| Addr::parse(k)).collect()
    }
}

pub fn hex_encode(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// Адреса донгла, з якою сполучено контролери (data/ds5_dongle.json).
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

//! USB dongle as an HCI transport (WinUSB via nusb, no libusb).
//!
//! Commands are control OUT (0x20), events are interrupt IN, ACL is bulk IN/OUT.

use anyhow::{anyhow, bail, Context, Result};
use log::{info, warn};
use nusb::descriptors::TransferType;
use nusb::transfer::{Buffer, Bulk, ControlOut, ControlType, In, Interrupt, Out, Recipient};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// How many stray Barrot bytes we dropped (see `EventSplitter`).
pub static BARROT_DROPPED: AtomicU64 = AtomicU64::new(0);

pub struct Dongle {
    pub cmd_tx: mpsc::UnboundedSender<Vec<u8>>,
    pub acl_tx: mpsc::UnboundedSender<Vec<u8>>,
    /// true when the dongle is unplugged or USB stopped responding
    pub lost: watch::Receiver<bool>,
    pub out_busy: Arc<AtomicBool>,
    device: nusb::Device,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    traffic: Arc<Traffic>,
}

// ---------------------------------------------------------------------------- drop diagnostics
/// Recent dongle traffic, kept in memory and written out only when the dongle drops
/// (logs\dongle_drop_<time>.txt): what the dongle was doing right before it stopped answering.
/// Every drop also gets a line in logs\dongle_drops.txt, which is never rotated.
struct Traffic {
    t0: Instant,
    /// commands and events (~100 events/s of completed-packet counts, so ~10 s)
    hci: Mutex<VecDeque<Rec>>,
    /// ACL both ways (~400 packets/s while playing, so ~10 s)
    acl: Mutex<VecDeque<Rec>>,
    /// when the ACL OUT transfer in flight was submitted (µs since t0; 0 = none)
    out_since: AtomicU64,
    /// close() was called: errors from cancelled transfers are expected, not a drop
    closing: AtomicBool,
    /// the first error has already been written out
    fired: AtomicBool,
}

const HCI_KEEP: usize = 1024;
const ACL_KEEP: usize = 4096;

#[derive(Clone, Copy, PartialEq)]
enum RecKind {
    Cmd,
    Evt,
    AclIn,
    AclOut,
}

#[derive(Clone, Copy)]
struct Rec {
    t: Instant,
    kind: RecKind,
    len: u16,
    n: u8,
    head: [u8; 16],
    /// ACL OUT: how long the transfer took, µs
    us: u32,
}

impl Traffic {
    fn new() -> Traffic {
        Traffic {
            t0: Instant::now(),
            hci: Mutex::new(VecDeque::with_capacity(HCI_KEEP)),
            acl: Mutex::new(VecDeque::with_capacity(ACL_KEEP)),
            out_since: AtomicU64::new(0),
            closing: AtomicBool::new(false),
            fired: AtomicBool::new(false),
        }
    }

    fn push(&self, kind: RecKind, data: &[u8], us: u32) {
        let n = data.len().min(16);
        let mut head = [0u8; 16];
        head[..n].copy_from_slice(&data[..n]);
        let r = Rec { t: Instant::now(), kind, len: data.len().min(u16::MAX as usize) as u16, n: n as u8, head, us };
        let (q, keep) = match kind {
            RecKind::Cmd | RecKind::Evt => (&self.hci, HCI_KEEP),
            RecKind::AclIn | RecKind::AclOut => (&self.acl, ACL_KEEP),
        };
        let mut q = q.lock();
        if q.len() >= keep {
            q.pop_front();
        }
        q.push_back(r);
    }

    fn us(&self) -> u64 {
        self.t0.elapsed().as_micros() as u64 + 1
    }

    /// A USB error on one of the dongle's endpoints: on the first one, write out what came before it.
    fn lost(&self, lost: &watch::Sender<bool>, what: &str) {
        if !self.closing.load(Ordering::Relaxed) && !self.fired.swap(true, Ordering::Relaxed) {
            let now = crate::Clock::now();
            let dir = crate::base_dir().join("logs");
            let name = format!("dongle_drop_{}.txt", now.stamp());
            let _ = std::fs::create_dir_all(&dir);
            match std::fs::write(dir.join(&name), self.report(what, &now)) {
                Ok(()) => info!("  dongle traffic before the drop: logs\\{name}"),
                Err(e) => warn!("  could not write logs\\{name}: {e}"),
            }
            let line = format!(
                "{} {}  {what}  (dongle up {:.0} s)  {name}\n",
                now.date(),
                now.time(),
                self.t0.elapsed().as_secs_f64()
            );
            let _ = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("dongle_drops.txt"))
                .and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
        }
        let _ = lost.send(true);
    }

    fn report(&self, what: &str, now: &crate::Clock) -> String {
        let end = Instant::now();
        let hci: Vec<Rec> = self.hci.lock().iter().copied().collect();
        let acl: Vec<Rec> = self.acl.lock().iter().copied().collect();
        let ago = |r: &Rec| end.saturating_duration_since(r.t).as_secs_f64() * 1000.0;
        let mut t = String::new();
        let _ = writeln!(t, "Unwired {}: dongle drop at {} {}", env!("CARGO_PKG_VERSION"), now.date(), now.time());
        let _ = writeln!(t, "First error: {what}");
        let _ = writeln!(t, "Dongle open for {:.1} s", self.t0.elapsed().as_secs_f64());
        let since = self.out_since.load(Ordering::Relaxed);
        if since > 0 {
            let _ = writeln!(t, "ACL OUT transfer in flight for {:.1} ms", (self.us().saturating_sub(since)) as f64 / 1000.0);
        } else {
            let _ = writeln!(t, "No ACL OUT transfer in flight");
        }
        for kind in [RecKind::Cmd, RecKind::Evt, RecKind::AclIn, RecKind::AclOut] {
            let src = if matches!(kind, RecKind::Cmd | RecKind::Evt) { &hci } else { &acl };
            let last = src.iter().rev().find(|r| r.kind == kind);
            let in5 = src.iter().filter(|r| r.kind == kind && ago(r) <= 5000.0).count();
            let _ = writeln!(
                t,
                "{:<8} last {}, in the last 5 s: {in5}",
                kind_name(kind),
                last.map(|r| format!("{:.1} ms ago", ago(r))).unwrap_or_else(|| "none kept".into()),
            );
        }
        let slow: Vec<&Rec> = acl.iter().filter(|r| r.kind == RecKind::AclOut).collect();
        if !slow.is_empty() {
            let mut us: Vec<u32> = slow.iter().map(|r| r.us).collect();
            us.sort_unstable();
            let _ = writeln!(
                t,
                "ACL OUT transfer time over the kept {}: median {:.2} ms, p99 {:.2} ms, max {:.2} ms",
                us.len(),
                us[us.len() / 2] as f64 / 1000.0,
                us[(us.len() * 99 / 100).min(us.len() - 1)] as f64 / 1000.0,
                us[us.len() - 1] as f64 / 1000.0
            );
        }
        let _ = writeln!(t, "\nTimes are milliseconds before the drop. ACL: handle, length, then the first bytes (L2CAP header first).");
        let _ = writeln!(t, "\n---- commands and events (last {}) ----", hci.len());
        for r in &hci {
            line(&mut t, r, ago(r));
        }
        let _ = writeln!(t, "\n---- ACL (last {}) ----", acl.len());
        for r in &acl {
            line(&mut t, r, ago(r));
        }
        t
    }
}

fn kind_name(k: RecKind) -> &'static str {
    match k {
        RecKind::Cmd => "command",
        RecKind::Evt => "event",
        RecKind::AclIn => "ACL in",
        RecKind::AclOut => "ACL out",
    }
}

fn line(t: &mut String, r: &Rec, ago_ms: f64) {
    let h = &r.head[..r.n as usize];
    let hex: String = h.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ");
    let _ = match r.kind {
        RecKind::Cmd if h.len() >= 2 => writeln!(t, "{ago_ms:>10.1}  CMD  {:04x}  len {:<4} {hex}", u16::from_le_bytes([h[0], h[1]]), r.len),
        RecKind::Evt if !h.is_empty() => writeln!(t, "{ago_ms:>10.1}  EVT  {:02x}    len {:<4} {hex}", h[0], r.len),
        RecKind::AclIn | RecKind::AclOut if h.len() >= 2 => writeln!(
            t,
            "{ago_ms:>10.1}  {}  h={:03x} len {:<4} {hex}{}",
            if r.kind == RecKind::AclIn { "IN " } else { "OUT" },
            u16::from_le_bytes([h[0], h[1]]) & 0x0FFF,
            r.len,
            if r.kind == RecKind::AclOut { format!("  ({:.2} ms)", r.us as f64 / 1000.0) } else { String::new() }
        ),
        _ => writeln!(t, "{ago_ms:>10.1}  ???  len {:<4} {hex}", r.len),
    };
}

pub struct DongleRx {
    pub events: mpsc::UnboundedReceiver<Vec<u8>>,
    pub acl: mpsc::UnboundedReceiver<Vec<u8>>,
}

pub fn parse_vid_pid(spec: &str) -> Result<(u16, u16)> {
    let s = spec.trim_start_matches("usb:");
    let mut it = s.split(':');
    let v = u16::from_str_radix(it.next().unwrap_or(""), 16)?;
    let p = u16::from_str_radix(it.next().unwrap_or(""), 16)?;
    Ok((v, p))
}

pub async fn present(vid: u16, pid: u16) -> bool {
    match nusb::list_devices().await {
        Ok(mut it) => it.any(|d| d.vendor_id() == vid && d.product_id() == pid),
        Err(_) => true,
    }
}

/// USB reset of the dongle (like a brief replug).
pub async fn usb_reset(vid: u16, pid: u16) -> bool {
    let Ok(mut it) = nusb::list_devices().await else { return false };
    let Some(info) = it.find(|d| d.vendor_id() == vid && d.product_id() == pid) else { return false };
    match info.open().await {
        Ok(dev) => {
            let _ = dev.reset().await;
            true
        }
        Err(_) => false,
    }
}

impl Dongle {
    pub async fn open(vid: u16, pid: u16) -> Result<(Dongle, DongleRx)> {
        let info = nusb::list_devices()
            .await?
            .find(|d| d.vendor_id() == vid && d.product_id() == pid)
            .ok_or_else(|| anyhow!("not found"))?;
        let device = info.open().await.context("open")?;
        let iface = device.claim_interface(0).await.context("claim interface 0")?;

        let (mut ev_addr, mut in_addr, mut out_addr) = (None, None, None);
        if let Some(d) = iface.descriptor() {
            for ep in d.endpoints() {
                let a = ep.address();
                match (ep.transfer_type(), a & 0x80 != 0) {
                    (TransferType::Interrupt, true) if ev_addr.is_none() => ev_addr = Some(a),
                    (TransferType::Bulk, true) if in_addr.is_none() => in_addr = Some(a),
                    (TransferType::Bulk, false) if out_addr.is_none() => out_addr = Some(a),
                    _ => {}
                }
            }
        }
        let (Some(ev_addr), Some(in_addr), Some(out_addr)) = (ev_addr, in_addr, out_addr) else {
            bail!("the dongle has no required HCI endpoints");
        };

        let mut ev_ep = iface.endpoint::<Interrupt, In>(ev_addr)?;
        let mut in_ep = iface.endpoint::<Bulk, In>(in_addr)?;
        let mut out_ep = iface.endpoint::<Bulk, Out>(out_addr)?;

        let (lost_tx, lost_rx) = watch::channel(false);
        let lost_tx = Arc::new(lost_tx);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let (aclin_tx, aclin_rx) = mpsc::unbounded_channel();
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (acl_tx, mut acl_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let out_busy = Arc::new(AtomicBool::new(false));
        let traffic = Arc::new(Traffic::new());
        let mut tasks = Vec::new();

        // ---- events ----
        {
            let lost = lost_tx.clone();
            let tr = traffic.clone();
            tasks.push(tokio::spawn(async move {
                let mps = ev_ep.max_packet_size().max(1);
                let len = (1024 / mps).max(1) * mps;
                for _ in 0..2 {
                    ev_ep.submit(Buffer::new(len));
                }
                let mut sp = EventSplitter::default();
                loop {
                    let c = ev_ep.next_complete().await;
                    if let Err(e) = c.status {
                        warn!("USB: events: {e:?}");
                        tr.lost(&lost, &format!("events: {e:?}"));
                        return;
                    }
                    for ev in sp.feed(&c.buffer[..c.actual_len]) {
                        tr.push(RecKind::Evt, &ev, 0);
                        if ev_tx.send(ev).is_err() {
                            return;
                        }
                    }
                    let mut b = c.buffer;
                    b.clear();
                    b.set_requested_len(len);
                    ev_ep.submit(b);
                }
            }));
        }
        // ---- ACL in ----
        {
            let lost = lost_tx.clone();
            let tr = traffic.clone();
            tasks.push(tokio::spawn(async move {
                let mps = in_ep.max_packet_size().max(1);
                let len = (4096 / mps).max(1) * mps;
                for _ in 0..4 {
                    in_ep.submit(Buffer::new(len));
                }
                let mut sp = AclSplitter::default();
                loop {
                    let c = in_ep.next_complete().await;
                    if let Err(e) = c.status {
                        warn!("USB: ACL in: {e:?}");
                        tr.lost(&lost, &format!("ACL in: {e:?}"));
                        return;
                    }
                    for p in sp.feed(&c.buffer[..c.actual_len]) {
                        tr.push(RecKind::AclIn, &p, 0);
                        if aclin_tx.send(p).is_err() {
                            return;
                        }
                    }
                    let mut b = c.buffer;
                    b.clear();
                    b.set_requested_len(len);
                    in_ep.submit(b);
                }
            }));
        }
        // ---- ACL out (one transfer at a time, like Bumble) ----
        {
            let lost = lost_tx.clone();
            let busy = out_busy.clone();
            let tr = traffic.clone();
            tasks.push(tokio::spawn(async move {
                while let Some(p) = acl_rx.recv().await {
                    let mut b = Buffer::new(p.len());
                    b.extend_from_slice(&p);
                    busy.store(true, Ordering::Relaxed);
                    let t = tr.us();
                    tr.out_since.store(t, Ordering::Relaxed);
                    out_ep.submit(b);
                    let c = out_ep.next_complete().await;
                    busy.store(false, Ordering::Relaxed);
                    if let Err(e) = c.status {
                        warn!("USB: ACL out: {e:?}");
                        tr.lost(&lost, &format!("ACL out: {e:?}"));
                        return;
                    }
                    tr.out_since.store(0, Ordering::Relaxed);
                    tr.push(RecKind::AclOut, &p, tr.us().saturating_sub(t).min(u32::MAX as u64) as u32);
                }
            }));
        }
        // ---- commands ----
        {
            let lost = lost_tx.clone();
            let iface = iface.clone();
            let tr = traffic.clone();
            tasks.push(tokio::spawn(async move {
                while let Some(cmd) = cmd_rx.recv().await {
                    tr.push(RecKind::Cmd, &cmd, 0);
                    let r = iface
                        .control_out(
                            ControlOut {
                                control_type: ControlType::Class,
                                recipient: Recipient::Device,
                                request: 0,
                                value: 0,
                                index: 0,
                                data: &cmd,
                            },
                            Duration::from_secs(2),
                        )
                        .await;
                    if let Err(e) = r {
                        warn!("USB: command {:02x}{:02x}: {e:?}", cmd[1], cmd[0]);
                        tr.lost(&lost, &format!("command {:02x}{:02x}: {e:?}", cmd[1], cmd[0]));
                        return;
                    }
                }
            }));
        }
        info!("dongle {vid:04X}:{pid:04X} opened (endpoints {ev_addr:#04x}/{in_addr:#04x}/{out_addr:#04x})");
        Ok((
            Dongle { cmd_tx, acl_tx, lost: lost_rx, out_busy, device, tasks, traffic },
            DongleRx { events: ev_rx, acl: aclin_rx },
        ))
    }

    /// Stops all USB tasks and releases the interface (so the dongle can be opened again).
    pub fn close(&self) {
        self.traffic.closing.store(true, Ordering::Relaxed);
        for t in &self.tasks {
            t.abort();
        }
    }

    pub async fn reset(&self) {
        let _ = self.device.reset().await;
    }
}

/// Reassembles events from USB transfers. Works around a Barrot bug: if a tail shorter
/// than an event header (2 bytes) is left after a transfer, it is a stray byte; drop it (as btusb does on Linux).
#[derive(Default)]
struct EventSplitter {
    buf: Vec<u8>,
}

impl EventSplitter {
    fn feed(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        loop {
            if self.buf.len() < 2 {
                break;
            }
            let need = 2 + self.buf[1] as usize;
            if self.buf.len() < need {
                break;
            }
            out.push(self.buf.drain(..need).collect());
        }
        if !self.buf.is_empty() && self.buf.len() < 2 {
            BARROT_DROPPED.fetch_add(1, Ordering::Relaxed);
            self.buf.clear();
        }
        out
    }
}

#[derive(Default)]
struct AclSplitter {
    buf: Vec<u8>,
}

impl AclSplitter {
    fn feed(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        while self.buf.len() >= 4 {
            let need = 4 + u16::from_le_bytes([self.buf[2], self.buf[3]]) as usize;
            if self.buf.len() < need {
                break;
            }
            out.push(self.buf.drain(..need).collect());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_split_across_transfers() {
        let mut s = EventSplitter::default();
        assert!(s.feed(&[0x0E, 0x04, 0x01]).is_empty(), "incomplete event waits for the rest");
        let out = s.feed(&[0x03, 0x0C, 0x00, 0x13, 0x01, 0xAA]);
        assert_eq!(out, vec![vec![0x0E, 0x04, 0x01, 0x03, 0x0C, 0x00], vec![0x13, 0x01, 0xAA]]);
    }

    #[test]
    fn barrot_stray_byte_is_dropped() {
        let mut s = EventSplitter::default();
        let before = BARROT_DROPPED.load(Ordering::Relaxed);
        let out = s.feed(&[0x0E, 0x01, 0x00, 0xFF]);
        assert_eq!(out, vec![vec![0x0E, 0x01, 0x00]]);
        assert!(BARROT_DROPPED.load(Ordering::Relaxed) > before);
        // the next transfer starts with a clean buffer
        assert_eq!(s.feed(&[0x0F, 0x00]), vec![vec![0x0F, 0x00]]);
    }

    #[test]
    fn traffic_keeps_only_the_latest_and_reports_them() {
        let tr = Traffic::new();
        for i in 0..(ACL_KEEP + 10) {
            tr.push(RecKind::AclIn, &[0x40, 0x20, 0x04, 0x00, i as u8, 0, 0x41, 0], 0);
        }
        tr.push(RecKind::AclOut, &[0x40, 0x00, 0x08, 0x00, 0x04, 0x00, 0x42, 0x00, 0xA2, 0x32], 420);
        tr.push(RecKind::Cmd, &[0x13, 0x0C, 0x00], 0);
        tr.push(RecKind::Evt, &[0x13, 0x05, 0x01, 0x40, 0x00, 0x01, 0x00], 0);
        assert_eq!(tr.acl.lock().len(), ACL_KEEP, "the ring does not grow");
        let r = tr.report("ACL out: Stall", &crate::Clock::now());
        assert!(r.contains("First error: ACL out: Stall"));
        assert!(r.contains("OUT  h=040 len 10"));
        assert!(r.contains("(0.42 ms)"));
        assert!(r.contains("CMD  0c13"));
        assert!(r.contains("EVT  13"));
    }

    #[test]
    fn acl_split_across_transfers() {
        let mut s = AclSplitter::default();
        assert!(s.feed(&[0x01, 0x20, 0x03, 0x00, 0x0A, 0x0B]).is_empty());
        let out = s.feed(&[0x0C, 0x01, 0x20, 0x00, 0x00]);
        assert_eq!(out, vec![vec![0x01, 0x20, 0x03, 0x00, 0x0A, 0x0B, 0x0C], vec![0x01, 0x20, 0x00, 0x00]]);
    }
}

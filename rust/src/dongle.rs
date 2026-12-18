//! USB dongle as an HCI transport (WinUSB via nusb, no libusb).
//!
//! Commands are control OUT (0x20), events are interrupt IN, ACL is bulk IN/OUT.

use anyhow::{anyhow, bail, Context, Result};
use log::{info, warn};
use nusb::descriptors::TransferType;
use nusb::transfer::{Buffer, Bulk, ControlOut, ControlType, In, Interrupt, Out, Recipient};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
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
        let mut tasks = Vec::new();

        // ---- events ----
        {
            let lost = lost_tx.clone();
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
                        let _ = lost.send(true);
                        return;
                    }
                    for ev in sp.feed(&c.buffer[..c.actual_len]) {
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
                        let _ = lost.send(true);
                        return;
                    }
                    for p in sp.feed(&c.buffer[..c.actual_len]) {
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
            tasks.push(tokio::spawn(async move {
                while let Some(p) = acl_rx.recv().await {
                    let mut b = Buffer::new(p.len());
                    b.extend_from_slice(&p);
                    busy.store(true, Ordering::Relaxed);
                    out_ep.submit(b);
                    let c = out_ep.next_complete().await;
                    busy.store(false, Ordering::Relaxed);
                    if let Err(e) = c.status {
                        warn!("USB: ACL out: {e:?}");
                        let _ = lost.send(true);
                        return;
                    }
                }
            }));
        }
        // ---- commands ----
        {
            let lost = lost_tx.clone();
            let iface = iface.clone();
            tasks.push(tokio::spawn(async move {
                while let Some(cmd) = cmd_rx.recv().await {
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
                        let _ = lost.send(true);
                        return;
                    }
                }
            }));
        }
        info!("dongle {vid:04X}:{pid:04X} opened (endpoints {ev_addr:#04x}/{in_addr:#04x}/{out_addr:#04x})");
        Ok((
            Dongle { cmd_tx, acl_tx, lost: lost_rx, out_busy, device, tasks },
            DongleRx { events: ev_rx, acl: aclin_rx },
        ))
    }

    /// Stops all USB tasks and releases the interface (so the dongle can be opened again).
    pub fn close(&self) {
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
    fn acl_split_across_transfers() {
        let mut s = AclSplitter::default();
        assert!(s.feed(&[0x01, 0x20, 0x03, 0x00, 0x0A, 0x0B]).is_empty());
        let out = s.feed(&[0x0C, 0x01, 0x20, 0x00, 0x00]);
        assert_eq!(out, vec![vec![0x01, 0x20, 0x03, 0x00, 0x0A, 0x0B, 0x0C], vec![0x01, 0x20, 0x00, 0x00]]);
    }
}

//! USB/IP server: a virtual wired DualSense for Windows (client — usbip-win2).
//!
//! 4-channel 48 kHz sound card (channels 3–4 = haptics), microphone and HID controller.
//! The descriptors match a wired DualSense (based on the open-source DS5Dongle project).

use crate::bridge::Bridge;
use log::{info, warn};
use std::collections::{HashMap, HashSet, VecDeque};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use crate::xbox::{self, Persona};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::Instant;

pub const VID: u16 = 0x054C;
pub const PID: u16 = 0x0CE6;
const BCD: u16 = 0x0100;

const DEVICE_DESC: [u8; 18] = [
    0x12, 0x01, 0x00, 0x02, 0x00, 0x00, 0x00, 0x40, 0x4C, 0x05, 0xE6, 0x0C, 0x00, 0x01, 0x01, 0x02, 0x00, 0x01,
];
const CONFIG_DESC_HEX: &str = "0902e300040100c0fa0904000000010100000a2401000149000201020c24020101010604330000000c24060201010300000000000924030301030402000c2402040204030203000000092406050401030000092403060101010500090401000001020000090401010101020000072401010101000b2402010402100180bb0009050109880101000007250100000000090402000001020000090402010101020000072401060101000b2402010202100180bb0009058205c400010000072501000000000904030002030000000921110100012251010705840340000107050303400001";
const HID_REPORT_DESC_HEX: &str = "05010905a1018501093009310932093509330934150026ff007508950681020600ff09209501810205010939150025073500463b016514750495018142650005091901290f150025017501950f81020600ff0921950d81020600ff0922150026ff0075089534810285020923952f9102850509339528b10285080934952fb102850909249513b102850a0925951ab102850b09419529b102850c09429529b10285200926953fb102852109279504b10285220940953fb10285800928953fb10285810929953fb1028582092a9509b1028583092b953fb1028584092c953fb1028585092d9502b10285a0092e9501b10285e0092f953fb10285f00930953fb10285f10931953fb10285f20932950fb10285f40935953fb10285f509369503b10285f60937953fb10285f70938953fb10285f80939953fb10285f9093a953fb10285fa093b953fb10285fb093c953fb102c0";
const HID_DESC: [u8; 9] = [0x09, 0x21, 0x11, 0x01, 0x00, 0x01, 0x22, 0x51, 0x01];

const EP_AUDIO_OUT: u32 = 1;
const EP_AUDIO_IN: u32 = 2;
const EP_HID_OUT: u32 = 3;
const EP_HID_IN: u32 = 4;

const USBIP_VERSION: u16 = 0x0111;
const OP_REQ_DEVLIST: u16 = 0x8005;
const OP_REP_DEVLIST: u16 = 0x0005;
const OP_REQ_IMPORT: u16 = 0x8003;
const OP_REP_IMPORT: u16 = 0x0003;
const CMD_SUBMIT: u32 = 1;
const CMD_UNLINK: u32 = 2;
const RET_SUBMIT: u32 = 3;
const RET_UNLINK: u32 = 4;
const EPIPE: i32 = -32;
const ECONNRESET: i32 = -104;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

/// Exported devices: busid → controller bridge.
#[derive(Clone, Default)]
pub struct Registry(Arc<Mutex<HashMap<String, Arc<Bridge>>>>, Arc<Mutex<HashMap<String, usize>>>);

impl Registry {
    /// How many connections Windows currently holds to this device.
    pub fn sessions(&self, busid: &str) -> usize {
        self.1.lock().get(busid).copied().unwrap_or(0)
    }
    fn session_delta(&self, busid: &str, up: bool) {
        let mut m = self.1.lock();
        let e = m.entry(busid.to_string()).or_default();
        *e = if up { *e + 1 } else { e.saturating_sub(1) };
    }
    pub fn add(&self, busid: &str, b: Arc<Bridge>) {
        self.0.lock().insert(busid.to_string(), b);
    }
    pub fn remove(&self, busid: &str) {
        self.0.lock().remove(busid);
    }
    fn get(&self, busid: &str) -> Option<Arc<Bridge>> {
        self.0.lock().get(busid).cloned()
    }
    fn persona(&self, busid: &str) -> Persona {
        self.get(busid).map(|b| b.persona()).unwrap_or_default()
    }
    fn list(&self) -> Vec<String> {
        let mut v: Vec<String> = self.0.lock().keys().cloned().collect();
        v.sort();
        v
    }
}

fn device_struct(busid: &str, persona: Persona) -> Vec<u8> {
    let devnum: u32 = busid.rsplit('-').next().and_then(|x| x.parse().ok()).unwrap_or(1) + 1;
    let mut v = Vec::with_capacity(312);
    let mut path = format!("/sys/devices/unwired/{busid}").into_bytes();
    path.resize(256, 0);
    v.extend_from_slice(&path);
    let mut b = busid.as_bytes().to_vec();
    b.resize(32, 0);
    v.extend_from_slice(&b);
    v.extend_from_slice(&1u32.to_be_bytes()); // busnum
    v.extend_from_slice(&devnum.to_be_bytes());
    v.extend_from_slice(&2u32.to_be_bytes()); // speed: full
    match persona {
        Persona::DualSense => {
            v.extend_from_slice(&VID.to_be_bytes());
            v.extend_from_slice(&PID.to_be_bytes());
            v.extend_from_slice(&BCD.to_be_bytes());
            // device class/subclass/protocol, configuration number, number of configurations, number of interfaces
            v.extend_from_slice(&[0, 0, 0, 1, 1, 4]);
        }
        Persona::Xbox360 => {
            v.extend_from_slice(&xbox::VID.to_be_bytes());
            v.extend_from_slice(&xbox::PID.to_be_bytes());
            v.extend_from_slice(&xbox::BCD.to_be_bytes());
            v.extend_from_slice(&[0xFF, 0xFF, 0xFF, 1, 1, 1]);
        }
    }
    v
}

/// Interfaces for OP_REP_DEVLIST: (class, subclass, protocol).
fn interfaces(persona: Persona) -> &'static [(u8, u8, u8)] {
    match persona {
        Persona::DualSense => &[(1, 1, 0), (1, 2, 0), (1, 2, 0), (3, 0, 0)],
        Persona::Xbox360 => &[(0xFF, 0x5D, 0x01)],
    }
}

/// The server; lives for as long as the bridge runs. Error — the port is busy (the bridge is already running).
pub async fn serve(port: u16, reg: Registry) -> std::io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else { continue };
            let _ = sock.set_nodelay(true);
            let reg = reg.clone();
            tokio::spawn(async move {
                if let Err(e) = handle_client(sock, reg).await {
                    if e.kind() != std::io::ErrorKind::UnexpectedEof
                        && e.kind() != std::io::ErrorKind::ConnectionReset
                    {
                        warn!("USB/IP: {e}");
                    }
                }
            });
        }
    });
    Ok(())
}

async fn handle_client(mut sock: TcpStream, reg: Registry) -> std::io::Result<()> {
    let mut hdr = [0u8; 8];
    sock.read_exact(&mut hdr).await?;
    let code = u16::from_be_bytes([hdr[2], hdr[3]]);
    if code == OP_REQ_DEVLIST {
        let list = reg.list();
        let mut out = Vec::new();
        out.extend_from_slice(&USBIP_VERSION.to_be_bytes());
        out.extend_from_slice(&OP_REP_DEVLIST.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(list.len() as u32).to_be_bytes());
        for busid in list {
            let persona = reg.persona(&busid);
            out.extend_from_slice(&device_struct(&busid, persona));
            for &(c, s, p) in interfaces(persona) {
                out.extend_from_slice(&[c, s, p, 0]);
            }
        }
        sock.write_all(&out).await?;
        return Ok(());
    }
    if code != OP_REQ_IMPORT {
        return Ok(());
    }
    let mut busid = [0u8; 32];
    sock.read_exact(&mut busid).await?;
    let busid = String::from_utf8_lossy(&busid).trim_end_matches('\0').to_string();
    let Some(bridge) = reg.get(&busid) else {
        let mut out = USBIP_VERSION.to_be_bytes().to_vec();
        out.extend_from_slice(&OP_REP_IMPORT.to_be_bytes());
        out.extend_from_slice(&1u32.to_be_bytes());
        sock.write_all(&out).await?;
        return Ok(());
    };
    let mut out = USBIP_VERSION.to_be_bytes().to_vec();
    out.extend_from_slice(&OP_REP_IMPORT.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    let persona = bridge.persona();
    out.extend_from_slice(&device_struct(&busid, persona));
    sock.write_all(&out).await?;
    info!("Windows attached the virtual device: {} ({busid})", persona.name());
    bridge.stats.inc("usb_sessions");
    reg.session_delta(&busid, true);
    let r = Session::run(sock, bridge.clone()).await;
    reg.session_delta(&busid, false);
    info!("Windows detached the virtual device ({busid})");
    r
}

struct Session {
    bridge: Arc<Bridge>,
    /// how Windows sees the device in this session (does not change while the session is alive)
    persona: Persona,
    out: mpsc::UnboundedSender<Vec<u8>>,
    pending_in: Arc<Mutex<VecDeque<u32>>>,
    timers: Arc<Mutex<HashSet<u32>>>,
    audio_clock: Instant,
    mic_clock: Instant,
    alt: HashMap<u16, u16>,
    seen: HashSet<(u8, u8, u16, u16)>,
}

fn ret_submit(seq: u32, status: i32, data: &[u8], actual: i32, npk: i32, iso: &[u8], start_frame: i32) -> Vec<u8> {
    let mut v = Vec::with_capacity(48 + data.len() + iso.len());
    for x in [RET_SUBMIT, seq, 0, 0, 0] {
        v.extend_from_slice(&x.to_be_bytes());
    }
    for x in [status, actual, start_frame, npk, 0] {
        v.extend_from_slice(&x.to_be_bytes());
    }
    v.extend_from_slice(&[0u8; 8]);
    v.extend_from_slice(data);
    v.extend_from_slice(iso);
    v
}

impl Session {
    async fn run(sock: TcpStream, bridge: Arc<Bridge>) -> std::io::Result<()> {
        let (mut rd, mut wr) = sock.into_split();
        let (out, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let writer = tokio::spawn(async move {
            while let Some(b) = out_rx.recv().await {
                if wr.write_all(&b).await.is_err() {
                    break;
                }
            }
        });
        let now = Instant::now();
        let persona = bridge.persona();
        let mut s = Session {
            bridge: bridge.clone(),
            persona,
            out: out.clone(),
            pending_in: Arc::new(Mutex::new(VecDeque::new())),
            timers: Arc::new(Mutex::new(HashSet::new())),
            audio_clock: now,
            mic_clock: now,
            alt: HashMap::new(),
            seen: HashSet::new(),
        };
        // input from the controller → pending HID IN URBs
        let deliver = {
            let b = bridge.clone();
            let pend = s.pending_in.clone();
            let out = out.clone();
            tokio::spawn(async move {
                loop {
                    b.input_notify.notified().await;
                    deliver_input(&b, &pend, &out, persona);
                }
            })
        };
        let r = s.read_loop(&mut rd).await;
        deliver.abort();
        writer.abort();
        bridge.set_audio_stream(false);
        r
    }

    async fn read_loop(&mut self, rd: &mut tokio::net::tcp::OwnedReadHalf) -> std::io::Result<()> {
        let mut hdr = [0u8; 48];
        loop {
            rd.read_exact(&mut hdr).await?;
            let w = |i: usize| u32::from_be_bytes([hdr[i], hdr[i + 1], hdr[i + 2], hdr[i + 3]]);
            let cmd = w(0);
            let seq = w(4);
            let dir = w(12);
            let ep = w(16);
            match cmd {
                CMD_SUBMIT => {
                    let tlen = w(24) as i32;
                    let start_frame = w(28) as i32;
                    let npk = w(32) as i32;
                    let mut setup = [0u8; 8];
                    setup.copy_from_slice(&hdr[40..48]);
                    let mut data = vec![];
                    if dir == 0 && tlen > 0 {
                        data = vec![0u8; tlen as usize];
                        rd.read_exact(&mut data).await?;
                    }
                    let mut iso = vec![];
                    if npk > 0 {
                        iso = vec![0u8; 16 * npk as usize];
                        rd.read_exact(&mut iso).await?;
                    }
                    self.on_submit(seq, dir, ep, start_frame, npk, setup, data, iso);
                }
                CMD_UNLINK => {
                    let victim = w(20);
                    let mut found = false;
                    {
                        let mut p = self.pending_in.lock();
                        if let Some(i) = p.iter().position(|&x| x == victim) {
                            p.remove(i);
                            found = true;
                        }
                    }
                    if self.timers.lock().remove(&victim) {
                        found = true;
                    }
                    let mut v = Vec::with_capacity(48);
                    for x in [RET_UNLINK, seq, 0, 0, 0] {
                        v.extend_from_slice(&x.to_be_bytes());
                    }
                    v.extend_from_slice(&(if found { ECONNRESET } else { 0 }).to_be_bytes());
                    v.extend_from_slice(&[0u8; 24]);
                    let _ = self.out.send(v);
                }
                _ => {
                    warn!("USB/IP: unknown command {cmd}");
                    return Ok(());
                }
            }
        }
    }

    fn reply(&self, seq: u32, status: i32, data: &[u8], actual: i32) {
        let _ = self.out.send(ret_submit(seq, status, data, actual, -1, &[], 0));
    }

    #[allow(clippy::too_many_arguments)]
    fn on_submit(&mut self, seq: u32, dir: u32, ep: u32, start_frame: i32, npk: i32, setup: [u8; 8], data: Vec<u8>, iso: Vec<u8>) {
        if self.persona == Persona::Xbox360 {
            return self.on_submit_xbox(seq, dir, ep, setup, data);
        }
        match (ep, dir) {
            (0, _) => self.control(seq, dir, setup, data),
            (EP_AUDIO_OUT, 0) => self.audio_out(seq, npk, &data, &iso, start_frame),
            (EP_AUDIO_IN, 1) => self.mic_in(seq, npk, &iso, start_frame),
            (EP_HID_IN, 1) => {
                self.pending_in.lock().push_back(seq);
                if self.bridge.is_fresh() {
                    self.bridge.input_notify.notify_one();
                }
            }
            (EP_HID_OUT, 0) => {
                self.bridge.on_usb_output(&data);
                self.reply(seq, 0, &[], data.len() as i32);
            }
            _ => {
                warn!("USB/IP: URB to unknown endpoint ep={ep} dir={dir}");
                self.reply(seq, EPIPE, &[], 0);
            }
        }
    }

    /// Xbox 360 mode: control requests, controller reports (IN) and rumble (OUT).
    fn on_submit_xbox(&mut self, seq: u32, dir: u32, ep: u32, setup: [u8; 8], data: Vec<u8>) {
        match (ep, dir) {
            (0, _) => self.control_xbox(seq, dir, setup, data),
            (xbox::EP_IN, 1) => {
                self.pending_in.lock().push_back(seq);
                if self.bridge.is_fresh() {
                    self.bridge.input_notify.notify_one();
                }
            }
            (xbox::EP_OUT, 0) => {
                if let Some((large, small)) = xbox::rumble(&data) {
                    self.bridge.set_rumble(large, small);
                }
                self.reply(seq, 0, &[], data.len() as i32);
            }
            _ => {
                warn!("USB/IP (Xbox): URB to unknown endpoint ep={ep} dir={dir}");
                self.reply(seq, EPIPE, &[], 0);
            }
        }
    }

    fn control_xbox(&mut self, seq: u32, dir: u32, setup: [u8; 8], data: Vec<u8>) {
        let (bm, req) = (setup[0], setup[1]);
        let wv = u16::from_le_bytes([setup[2], setup[3]]);
        let wi = u16::from_le_bytes([setup[4], setup[5]]);
        let wl = u16::from_le_bytes([setup[6], setup[7]]) as usize;
        let mut status = 0;
        let mut resp: Vec<u8> = vec![];
        match (bm, req) {
            (0x80, 0x06) => match (wv >> 8, (wv & 0xFF) as u8) {
                (1, _) => resp = xbox::DEVICE_DESC.to_vec(),
                (2, _) => resp = xbox::CONFIG_DESC.to_vec(),
                (3, 0) => resp = vec![4, 3, 9, 4],
                (3, idx) => match xbox::string(idx) {
                    Some(s) => {
                        let u: Vec<u8> = s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
                        resp = vec![(u.len() + 2) as u8, 3];
                        resp.extend(u);
                    }
                    None => status = EPIPE,
                },
                _ => status = EPIPE,
            },
            (0x80, 0x00) => resp = vec![0, 0],
            (0x81 | 0x82, 0x00) => resp = vec![0, 0],
            (0x80, 0x08) => resp = vec![1],
            (0x00, 0x09) => info!("  SET_CONFIGURATION {wv} (Xbox 360)"),
            (0x00..=0x02, 0x01 | 0x03) => {}
            (0x01, 0x0B) => {
                self.alt.insert(wi, wv);
            }
            (0x81, 0x0A) => resp = vec![*self.alt.get(&wi).unwrap_or(&0) as u8],
            _ => {
                status = EPIPE;
                if self.seen.insert((bm, req, wv, wi)) {
                    info!("  ?? (Xbox) unknown request bm={bm:#04x} req={req:#04x} wValue={wv:#06x} wIndex={wi:#06x} wLength={wl} -> STALL");
                }
            }
        }
        if req == 0x06 && status == 0 && self.seen.insert((bm, req, wv, wi)) {
            info!("  GET_DESCRIPTOR {wv:#06x} (Xbox) -> {} bytes", resp.len().min(wl));
        }
        resp.truncate(wl);
        if dir == 1 {
            let n = resp.len() as i32;
            self.reply(seq, status, &resp, n);
        } else {
            self.reply(seq, status, &[], data.len() as i32);
        }
    }

    fn iso_descs(iso: &[u8], npk: i32) -> Vec<(u32, u32)> {
        (0..npk.max(0) as usize)
            .map(|i| {
                let d = &iso[i * 16..i * 16 + 16];
                (u32::from_be_bytes([d[0], d[1], d[2], d[3]]), u32::from_be_bytes([d[4], d[5], d[6], d[7]]))
            })
            .collect()
    }

    /// A real device consumes 1 packet per 1 ms — we hand URBs back at the same pace.
    fn schedule(&self, seq: u32, at: Instant, msg: Vec<u8>) {
        self.timers.lock().insert(seq);
        let timers = self.timers.clone();
        let out = self.out.clone();
        tokio::spawn(async move {
            tokio::time::sleep_until(at).await;
            if timers.lock().remove(&seq) {
                let _ = out.send(msg);
            }
        });
    }

    fn audio_out(&mut self, seq: u32, npk: i32, data: &[u8], iso: &[u8], start_frame: i32) {
        let descs = Self::iso_descs(iso, npk);
        let mut total = 0i32;
        let mut out_iso = Vec::with_capacity(iso.len());
        for &(off, len) in &descs {
            let (o, l) = (off as usize, len as usize);
            if o + l <= data.len() {
                self.bridge.feed_audio(&data[o..o + l]);
            }
            total += len as i32;
            for x in [off, len, len, 0] {
                out_iso.extend_from_slice(&x.to_be_bytes());
            }
        }
        self.bridge.stats.add("audio_pkts", descs.len() as u64);
        let now = Instant::now();
        self.audio_clock = self.audio_clock.max(now) + Duration::from_millis(npk.max(0) as u64);
        self.schedule(seq, self.audio_clock, ret_submit(seq, 0, &[], total, npk, &out_iso, start_frame));
    }

    /// Microphone: data is taken at the moment the packet is returned — lower latency.
    fn mic_in(&mut self, seq: u32, npk: i32, iso: &[u8], start_frame: i32) {
        let descs = Self::iso_descs(iso, npk);
        let now = Instant::now();
        self.mic_clock = self.mic_clock.max(now) + Duration::from_millis(npk.max(0) as u64);
        let at = self.mic_clock;
        self.timers.lock().insert(seq);
        let timers = self.timers.clone();
        let out = self.out.clone();
        let b = self.bridge.clone();
        tokio::spawn(async move {
            tokio::time::sleep_until(at).await;
            if !timers.lock().remove(&seq) {
                return;
            }
            let mut payload = Vec::new();
            let mut out_iso = Vec::new();
            for &(off, len) in &descs {
                let n = (len.min(192) / 4) as usize; // stereo frames (48 per 1 ms)
                let mono = b.take_mic(n);
                let start = payload.len();
                for v in mono {
                    let le = v.to_le_bytes();
                    payload.extend_from_slice(&le);
                    payload.extend_from_slice(&le);
                }
                let got = (payload.len() - start) as u32;
                for x in [off, len, got, 0] {
                    out_iso.extend_from_slice(&x.to_be_bytes());
                }
            }
            let actual = payload.len() as i32;
            let _ = out.send(ret_submit(seq, 0, &payload, actual, npk, &out_iso, start_frame));
        });
    }

    fn control(&mut self, seq: u32, dir: u32, setup: [u8; 8], data: Vec<u8>) {
        let bm = setup[0];
        let req = setup[1];
        let wv = u16::from_le_bytes([setup[2], setup[3]]);
        let wi = u16::from_le_bytes([setup[4], setup[5]]);
        let wl = u16::from_le_bytes([setup[6], setup[7]]) as usize;
        let b = self.bridge.clone();
        if let Some((tr, t)) = crate::trace::get() {
            // output reports and GET feature are written via bridge.on_usb_output / get_feature_for_usb
            let is_out = bm == 0x21 && req == 0x09 && wv >> 8 == 2;
            let is_get = bm == 0xA1 && req == 0x01 && wv >> 8 == 3;
            if !is_out && !is_get {
                tr.control(t, &setup, if bm & 0x80 == 0 { &data } else { &[] }, None);
            }
        }

        // --- requests served by the bridge ---
        if bm == 0xA1 && req == 0x01 && wv >> 8 == 3 {
            // GET_REPORT feature: asynchronous (may query the controller live)
            let out = self.out.clone();
            let rid = (wv & 0xFF) as u8;
            tokio::spawn(async move {
                let d = b.get_feature_for_usb(rid, wl).await;
                let n = d.len() as i32;
                let _ = out.send(ret_submit(seq, 0, &d, n, -1, &[], 0));
            });
            return;
        }
        if bm == 0x21 && req == 0x09 {
            match wv >> 8 {
                3 => b.set_feature_from_usb(&data),
                2 => b.on_usb_output(&data),
                _ => {}
            }
            self.reply(seq, 0, &[], data.len() as i32);
            return;
        }
        if bm == 0x21 && req == 0x01 && matches!(wi >> 8, 2 | 5) {
            b.set_volume((wi >> 8) as u8, (wv >> 8) as u8, &data);
            self.reply(seq, 0, &[], data.len() as i32);
            return;
        }
        if bm == 0xA1 && req == 0x81 && matches!(wi >> 8, 2 | 5) {
            let (unit, cs) = ((wi >> 8) as u8, (wv >> 8) as u8);
            let v = b.get_volume(unit, cs);
            let mut resp = if cs == 1 { vec![v as u8] } else { v.to_le_bytes().to_vec() };
            resp.truncate(wl);
            let n = resp.len() as i32;
            self.reply(seq, 0, &resp, n);
            return;
        }
        if bm == 0x01 && req == 0x0B {
            if wi == 1 {
                b.set_audio_stream(wv != 0);
            }
            if wi == 2 {
                b.set_mic_active(wv == 1);
            }
        }

        // --- standard requests ---
        let mut status = 0;
        let mut resp: Vec<u8> = vec![];
        match (bm, req) {
            (0x80, 0x06) => {
                let (t, idx) = (wv >> 8, wv & 0xFF);
                match t {
                    1 => resp = DEVICE_DESC.to_vec(),
                    2 => resp = unhex(CONFIG_DESC_HEX),
                    3 => match idx {
                        0 => resp = vec![4, 3, 9, 4],
                        1 | 2 => {
                            let s = if idx == 1 { "Sony Interactive Entertainment" } else { "DualSense Wireless Controller" };
                            let u: Vec<u8> = s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
                            resp = vec![(u.len() + 2) as u8, 3];
                            resp.extend(u);
                        }
                        _ => status = EPIPE,
                    },
                    _ => status = EPIPE,
                }
            }
            (0x81, 0x06) => match wv >> 8 {
                0x22 => resp = unhex(HID_REPORT_DESC_HEX),
                0x21 => resp = HID_DESC.to_vec(),
                _ => status = EPIPE,
            },
            (0x80, 0x00) => resp = vec![1, 0],
            (0x81 | 0x82, 0x00) => resp = vec![0, 0],
            (0x80, 0x08) => resp = vec![1],
            (0x00, 0x09) => info!("  SET_CONFIGURATION {wv}"),
            (0x00..=0x02, 0x01 | 0x03) => {} // CLEAR/SET_FEATURE
            (0x01, 0x0B) => {
                self.alt.insert(wi, wv);
                let name = match wi {
                    1 => "speaker/haptics (OUT)",
                    2 => "microphone (IN)",
                    _ => "?",
                };
                info!("  SET_INTERFACE {name}: alt {wv} ({})", if wv != 0 { "enabled" } else { "disabled" });
            }
            (0x81, 0x0A) => resp = vec![*self.alt.get(&wi).unwrap_or(&0) as u8],
            (0xA1, 0x01) => {
                resp = vec![0u8; 64];
                resp[0] = (wv & 0xFF) as u8;
            }
            (0x21, 0x0A | 0x0B) => {}
            (0xA1, 0x81..=0x84) => {
                if wv >> 8 == 1 {
                    resp = vec![0];
                } else {
                    let v: i16 = match req {
                        0x82 => -60 * 256,
                        0x84 => 256,
                        _ => 0,
                    };
                    resp = v.to_le_bytes().to_vec();
                }
            }
            (0x21, 0x01) => {}
            (0x22, 0x01) => {
                if data.len() >= 3 {
                    info!("  sample rate: {} Hz (ep {wi:#x})", u32::from_le_bytes([data[0], data[1], data[2], 0]));
                }
            }
            (0xA2, 0x81) => resp = vec![0x80, 0xBB, 0x00],
            _ => {
                status = EPIPE;
                if self.seen.insert((bm, req, wv, wi)) {
                    info!("  ?? unknown request bm={bm:#04x} req={req:#04x} wValue={wv:#06x} wIndex={wi:#06x} wLength={wl} -> STALL");
                }
            }
        }
        if req == 0x06 && status == 0 && self.seen.insert((bm, req, wv, wi)) {
            info!("  GET_DESCRIPTOR {wv:#06x} -> {} bytes", resp.len().min(wl));
        }
        resp.truncate(wl);
        if dir == 1 {
            let n = resp.len() as i32;
            self.reply(seq, status, &resp, n);
        } else {
            self.reply(seq, status, &[], data.len() as i32);
        }
    }
}

fn deliver_input(b: &Bridge, pend: &Mutex<VecDeque<u32>>, out: &mpsc::UnboundedSender<Vec<u8>>, persona: Persona) {
    let seq = {
        let mut p = pend.lock();
        if p.is_empty() {
            return;
        }
        let Some(mut inp) = b.take_input(true) else { return };
        if persona == Persona::Xbox360 {
            inp = xbox::input_report(&inp).to_vec();
        }
        let seq = p.pop_front().unwrap();
        let _ = out.send(ret_submit(seq, 0, &inp, inp.len() as i32, -1, &[], 0));
        seq
    };
    let _ = seq;
    b.stats.inc("usb_in");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_descriptor_is_well_formed() {
        let cfg = unhex(CONFIG_DESC_HEX);
        assert_eq!(u16::from_le_bytes([cfg[2], cfg[3]]) as usize, cfg.len(), "wTotalLength");
        // descriptors follow back to back: sum of bLength = total length
        let mut i = 0;
        while i < cfg.len() {
            assert!(cfg[i] >= 2, "zero/oversized descriptor length at {i}");
            i += cfg[i] as usize;
        }
        assert_eq!(i, cfg.len());
        assert!(cfg.windows(HID_DESC.len()).any(|w| w == HID_DESC), "HID descriptor inside the configuration");
    }

    #[test]
    fn hid_report_descriptor_length_matches() {
        let rep = unhex(HID_REPORT_DESC_HEX);
        assert_eq!(u16::from_le_bytes([HID_DESC[7], HID_DESC[8]]) as usize, rep.len());
    }

    #[test]
    fn device_descriptor_is_dualsense() {
        assert_eq!(DEVICE_DESC[0] as usize, DEVICE_DESC.len());
        assert_eq!(u16::from_le_bytes([DEVICE_DESC[8], DEVICE_DESC[9]]), VID);
        assert_eq!(u16::from_le_bytes([DEVICE_DESC[10], DEVICE_DESC[11]]), PID);
    }

    #[test]
    fn device_struct_layout() {
        let v = device_struct("1-3", Persona::DualSense);
        assert_eq!(v.len(), 312);
        assert!(v[..256].starts_with(b"/sys/devices/unwired/1-3"));
        assert_eq!(&v[256..259], b"1-3");
        assert_eq!(u32::from_be_bytes(v[288..292].try_into().unwrap()), 1, "busnum");
        assert_eq!(u32::from_be_bytes(v[292..296].try_into().unwrap()), 4, "devnum = port + 1");
        assert_eq!(u16::from_be_bytes([v[300], v[301]]), VID);
        assert_eq!(u16::from_be_bytes([v[302], v[303]]), PID);
    }

    #[test]
    fn device_struct_xbox() {
        let v = device_struct("1-1", Persona::Xbox360);
        assert_eq!(v.len(), 312);
        assert_eq!(u16::from_be_bytes([v[300], v[301]]), xbox::VID);
        assert_eq!(u16::from_be_bytes([v[302], v[303]]), xbox::PID);
        assert_eq!(&v[306..312], &[0xFF, 0xFF, 0xFF, 1, 1, 1]);
        assert_eq!(interfaces(Persona::Xbox360).len(), 1);
    }

    #[test]
    fn ret_submit_header() {
        let v = ret_submit(0x11223344, -32, &[9, 8, 7], 3, 0, &[], 0);
        assert_eq!(v.len(), 48 + 3);
        assert_eq!(u32::from_be_bytes(v[0..4].try_into().unwrap()), RET_SUBMIT);
        assert_eq!(u32::from_be_bytes(v[4..8].try_into().unwrap()), 0x11223344);
        assert_eq!(i32::from_be_bytes(v[20..24].try_into().unwrap()), EPIPE);
        assert_eq!(i32::from_be_bytes(v[24..28].try_into().unwrap()), 3);
        assert_eq!(&v[48..], &[9, 8, 7]);
    }

    #[test]
    fn iso_descriptors_parse() {
        let mut iso = vec![0u8; 32];
        iso[0..4].copy_from_slice(&0u32.to_be_bytes());
        iso[4..8].copy_from_slice(&192u32.to_be_bytes());
        iso[16..20].copy_from_slice(&192u32.to_be_bytes());
        iso[20..24].copy_from_slice(&196u32.to_be_bytes());
        assert_eq!(Session::iso_descs(&iso, 2), vec![(0, 192), (192, 196)]);
        assert!(Session::iso_descs(&iso, -1).is_empty());
    }
}

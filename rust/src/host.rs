//! Мінімальний BR/EDR-хост: HCI-команди з чергою, з'єднання, безпека (SSP, ключі),
//! L2CAP (сигналізація + канали), HID-канали DualSense, мінімальний SDP.

use crate::dongle::{Dongle, DongleRx};
use crate::hci::{self, le16, Addr};
use crate::keys::KeyStore;
use anyhow::{anyhow, bail, Result};
use log::{debug, info, warn};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, Notify};

pub const PSM_SDP: u16 = 0x0001;
pub const PSM_HID_CONTROL: u16 = 0x0011;
pub const PSM_HID_INTERRUPT: u16 = 0x0013;
const OUR_MTU: u16 = 1024;

/// Події для застосунку.
#[derive(Debug)]
pub enum HostEvent {
    Connected { handle: u16, addr: Addr },
    ConnectFailed { addr: Addr, status: u8 },
    Disconnected { handle: u16, addr: Addr, reason: u8 },
    RoleChange { addr: Addr, role: u8 },
    HidReady { handle: u16 },
    Interrupt { handle: u16, data: Vec<u8> },
    Control { handle: u16, data: Vec<u8> },
    Paired { addr: Addr },
    InquiryResult { addr: Addr, cod: u32, rssi: i8, name: Option<String> },
    InquiryComplete,
    HardwareError(u8),
}

struct CmdReq {
    opcode: u16,
    pkt: Vec<u8>,
    resp: Option<oneshot::Sender<Result<Vec<u8>>>>,
}

#[derive(Default)]
struct Channel {
    psm: u16,
    remote: u16,
    remote_mtu: u16,
    our_cfg_done: bool,
    their_cfg_done: bool,
    open: bool,
}

pub struct Conn {
    pub handle: u16,
    pub addr: Addr,
    pub role: u8,
    pub encrypted: bool,
    rx_buf: Vec<u8>,
    rx_need: usize,
    channels: HashMap<u16, Channel>, // за нашим (local) CID
    next_cid: u16,
    sig_id: u8,
    hid_ready_sent: bool,
}

impl Conn {
    fn new(handle: u16, addr: Addr, role: u8) -> Conn {
        Conn {
            handle,
            addr,
            role,
            encrypted: false,
            rx_buf: Vec::new(),
            rx_need: 0,
            channels: HashMap::new(),
            next_cid: 0x0040,
            sig_id: 0,
            hid_ready_sent: false,
        }
    }
    fn next_sig_id(&mut self) -> u8 {
        self.sig_id = self.sig_id.wrapping_add(1).max(1);
        self.sig_id
    }
    pub fn channel_for_psm(&self, psm: u16) -> Option<(u16, u16)> {
        self.channels.iter().find(|(_, c)| c.psm == psm && c.open).map(|(l, c)| (*l, c.remote))
    }
}

#[derive(Default)]
struct AclFlow {
    credits: usize,
    max_len: usize,
    queue: VecDeque<(u16, Vec<u8>)>,
    in_flight: HashMap<u16, usize>,
    sent_total: u64,
    completed_total: u64,
}

struct State {
    pending_cmd: Option<(u16, Option<oneshot::Sender<Result<Vec<u8>>>>)>,
    conns: HashMap<u16, Conn>,
    acl: AclFlow,
    connect_waiters: HashMap<Addr, oneshot::Sender<Result<u16>>>,
    auth_waiters: HashMap<u16, oneshot::Sender<u8>>,
    enc_waiters: HashMap<u16, oneshot::Sender<u8>>,
    chan_waiters: HashMap<(u16, u16), oneshot::Sender<Result<()>>>,
    /// адреса, яку зараз сполучаємо заново (для неї — без старого ключа)
    pairing: Option<Addr>,
    /// Role Change приходить ще до Connection Complete — запам'ятовуємо
    early_roles: HashMap<Addr, u8>,
    /// коли в останнє не вдалася зміна ролі з цим геймпадом
    role_failed: HashMap<Addr, Instant>,
    /// чи має донгл слухати ефір (останнє, що просили через set_connectable)
    scan_on: bool,
}

/// Мітка часу для логу підключень (секунди від старту).
fn ts() -> String {
    static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    format!("[{:8.3}]", T0.get_or_init(Instant::now).elapsed().as_secs_f64())
}

#[derive(Clone)]
pub struct Host {
    st: Arc<Mutex<State>>,
    cmd_q: mpsc::UnboundedSender<CmdReq>,
    cmd_done: Arc<Notify>,
    dongle: Arc<Dongle>,
    ev_tx: mpsc::UnboundedSender<HostEvent>,
    keys: KeyStore,
    pub local_addr: Arc<Mutex<Addr>>,
    /// версія HCI донгла (Barrot: 12 — з прошивкою від Windows-драйвера, 9 — вбудована)
    pub hci_version: Arc<std::sync::atomic::AtomicU8>,
    tasks: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl Host {
    pub fn start(dongle: Dongle, rx: DongleRx, keys: KeyStore) -> (Host, mpsc::UnboundedReceiver<HostEvent>) {
        let (cmd_q, mut cmd_rx) = mpsc::unbounded_channel::<CmdReq>();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let host = Host {
            st: Arc::new(Mutex::new(State {
                pending_cmd: None,
                conns: HashMap::new(),
                acl: AclFlow { credits: 0, max_len: 0, ..Default::default() },
                connect_waiters: HashMap::new(),
                auth_waiters: HashMap::new(),
                enc_waiters: HashMap::new(),
                chan_waiters: HashMap::new(),
                pairing: None,
                early_roles: HashMap::new(),
                role_failed: HashMap::new(),
                scan_on: false,
            })),
            cmd_q,
            cmd_done: Arc::new(Notify::new()),
            dongle: Arc::new(dongle),
            ev_tx,
            keys,
            local_addr: Arc::new(Mutex::new(Addr::default())),
            hci_version: Arc::new(std::sync::atomic::AtomicU8::new(0)),
            tasks: Arc::new(Mutex::new(Vec::new())),
        };

        // Команди — по одній (як Bumble), чекаємо Command Complete/Status до 3 с.
        {
            let h = host.clone();
            let t = tokio::spawn(async move {
                while let Some(req) = cmd_rx.recv().await {
                    h.st.lock().unwrap().pending_cmd = Some((req.opcode, req.resp));
                    if h.dongle.cmd_tx.send(req.pkt).is_err() {
                        return;
                    }
                    let done = tokio::time::timeout(Duration::from_secs(3), h.cmd_done.notified()).await;
                    if done.is_err() {
                        let p = h.st.lock().unwrap().pending_cmd.take();
                        if let Some((op, Some(tx))) = p {
                            let _ = tx.send(Err(anyhow!("команда {op:#06x}: немає відповіді від донгла")));
                        }
                        warn!("HCI: команда {:#06x} без відповіді", req.opcode);
                    }
                }
            });
            host.tasks.lock().unwrap().push(t);
        }
        // Події та ACL
        {
            let h = host.clone();
            let DongleRx { mut events, mut acl } = rx;
            let t = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        ev = events.recv() => match ev { Some(e) => h.on_event(&e), None => break },
                        p = acl.recv() => match p { Some(p) => h.on_acl(&p), None => break },
                    }
                }
            });
            host.tasks.lock().unwrap().push(t);
        }
        (host, ev_rx)
    }

    /// Зупинити хост і звільнити донгл.
    pub fn shutdown(&self) {
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        self.dongle.close();
    }

    pub fn lost(&self) -> tokio::sync::watch::Receiver<bool> {
        self.dongle.lost.clone()
    }
    pub fn usb_out_busy(&self) -> bool {
        self.dongle.out_busy.load(Ordering::Relaxed)
    }
    pub async fn usb_reset(&self) {
        self.dongle.reset().await
    }
    /// Сполучаємо цю адресу заново: на запит ключа відповідаємо «немає» (лише для неї).
    pub fn set_pairing(&self, addr: Option<Addr>) {
        self.st.lock().unwrap().pairing = addr;
    }

    /// Як часто донгл слухає ефір: (інтервал, вікно) у одиницях 0.625 мс.
    pub async fn set_page_scan_activity(&self, interval: u16, window: u16) {
        let mut p = interval.to_le_bytes().to_vec();
        p.extend_from_slice(&window.to_le_bytes());
        let _ = self.command(hci::OP_WRITE_PAGE_SCAN_ACTIVITY, &p).await;
    }

    // ------------------------------------------------------------------ команди
    /// Надсилає команду й чекає відповіді. Command Complete → параметри (статус першим),
    /// Command Status → [статус].
    pub async fn command(&self, opcode: u16, params: &[u8]) -> Result<Vec<u8>> {
        let (tx, rx) = oneshot::channel();
        self.cmd_q
            .send(CmdReq { opcode, pkt: hci::command(opcode, params), resp: Some(tx) })
            .map_err(|_| anyhow!("хост зупинено"))?;
        rx.await.map_err(|_| anyhow!("хост зупинено"))?
    }

    /// Те саме, але вимагає статус 0.
    pub async fn command_ok(&self, opcode: u16, params: &[u8]) -> Result<Vec<u8>> {
        let r = self.command(opcode, params).await?;
        match r.first() {
            Some(0) => Ok(r),
            Some(s) => bail!("команда {opcode:#06x}: {} ({s:#04x})", hci::error_name(*s)),
            None => Ok(r),
        }
    }

    /// HCI QoS Setup: попросити донгл опитувати геймпад не рідше ніж раз на `latency_us`.
    /// latency_us = 0 — повернути «best effort» (як за замовчуванням).
    pub async fn qos_setup(&self, handle: u16, latency_us: u32) -> Result<()> {
        let mut p = handle.to_le_bytes().to_vec();
        p.push(0); // unused
        if latency_us == 0 {
            p.push(0x01); // best effort
            p.extend_from_slice(&0u32.to_le_bytes());
            p.extend_from_slice(&0u32.to_le_bytes());
            p.extend_from_slice(&u32::MAX.to_le_bytes());
            p.extend_from_slice(&u32::MAX.to_le_bytes());
        } else {
            p.push(0x02); // guaranteed
            p.extend_from_slice(&40_000u32.to_le_bytes()); // ~ 40 КБ/с (аудіо 26 КБ/с + інпут)
            p.extend_from_slice(&0u32.to_le_bytes());
            p.extend_from_slice(&latency_us.to_le_bytes());
            p.extend_from_slice(&u32::MAX.to_le_bytes());
        }
        self.command_ok(hci::OP_QOS_SETUP, &p).await?;
        Ok(())
    }

    fn command_nowait(&self, opcode: u16, params: &[u8]) {
        let _ = self.cmd_q.send(CmdReq { opcode, pkt: hci::command(opcode, params), resp: None });
    }

    pub async fn init(&self) -> Result<()> {
        self.command_ok(hci::OP_RESET, &[]).await?;
        let v = self.command_ok(hci::OP_READ_LOCAL_VERSION, &[]).await?;
        if v.len() >= 9 {
            info!("донгл: HCI {} rev {:#06x}, LMP {} , виробник {:#06x}", v[1], le16(&v, 2), v[4], le16(&v, 5));
            self.hci_version.store(v[1], Ordering::Relaxed);
        }
        let a = self.command_ok(hci::OP_READ_BD_ADDR, &[]).await?;
        *self.local_addr.lock().unwrap() = Addr::from_le(&a[1..7]);
        let b = self.command_ok(hci::OP_READ_BUFFER_SIZE, &[]).await?;
        {
            let mut st = self.st.lock().unwrap();
            st.acl.max_len = le16(&b, 1) as usize;
            st.acl.credits = le16(&b, 4) as usize;
            info!("ACL-буфери донгла: {} × {} байт", st.acl.credits, st.acl.max_len);
        }
        self.command_ok(hci::OP_SET_EVENT_MASK, &hci::EVENT_MASK).await?;
        let mut name = [0u8; 248];
        name[..10].copy_from_slice(b"DS5 Bridge");
        self.command(hci::OP_WRITE_LOCAL_NAME, &name).await?;
        self.command(hci::OP_WRITE_CLASS_OF_DEVICE, &[0, 0, 0]).await?;
        self.command(hci::OP_WRITE_SIMPLE_PAIRING_MODE, &[1]).await?;
        self.command(hci::OP_WRITE_SECURE_CONNECTIONS_HOST_SUPPORT, &[1]).await?;
        // лише role switch — без sniff/hold (sniff різко зменшує частоту звітів)
        self.command_ok(hci::OP_WRITE_DEFAULT_LINK_POLICY, &1u16.to_le_bytes()).await?;
        // Швидке підключення: переплетене сканування (дві частоти за вікно) і часті вікна —
        // донгл слухає ефір майже безперервно, поки чекає контролер.
        let _ = self.command(hci::OP_WRITE_PAGE_SCAN_TYPE, &[1]).await;
        let mut p = 0x0024u16.to_le_bytes().to_vec(); // інтервал 22.5 мс
        p.extend_from_slice(&0x0012u16.to_le_bytes()); // вікно 11.25 мс
        if let Ok(r) = self.command(hci::OP_WRITE_PAGE_SCAN_ACTIVITY, &p).await {
            if r.first() != Some(&0) {
                debug!("page scan activity не прийнято: {:?}", r.first());
            }
        }
        // власний виклик контролера — короткий (2.56 с), щоб не заважати йому підключитися самому
        let _ = self.command(hci::OP_WRITE_PAGE_TIMEOUT, &0x1000u16.to_le_bytes()).await;
        Ok(())
    }

    pub fn local_address(&self) -> Addr {
        *self.local_addr.lock().unwrap()
    }

    pub async fn read_bd_addr(&self) -> Result<Addr> {
        let a = self.command_ok(hci::OP_READ_BD_ADDR, &[]).await?;
        let addr = Addr::from_le(&a[1..7]);
        *self.local_addr.lock().unwrap() = addr;
        Ok(addr)
    }

    /// Вендорська команда Barrot 0xFC80/0x0005: задає адресу донгла.
    pub async fn barrot_set_address(&self, addr: Addr) -> Result<()> {
        let mut p = vec![0x05, 0x00];
        p.extend_from_slice(&addr.0);
        let r = tokio::time::timeout(Duration::from_secs(2), self.command(hci::OP_BARROT_VSC, &p)).await??;
        if r.first() != Some(&0) {
            bail!("Barrot VSC: статус {:?}", r.first());
        }
        Ok(())
    }

    pub async fn set_connectable(&self, on: bool) -> Result<()> {
        self.st.lock().unwrap().scan_on = on;
        self.command_ok(hci::OP_WRITE_SCAN_ENABLE, &[if on { 0x02 } else { 0x00 }]).await?;
        Ok(())
    }

    pub async fn create_connection(&self, addr: Addr, timeout: Duration) -> Result<u16> {
        let (tx, rx) = oneshot::channel();
        self.st.lock().unwrap().connect_waiters.insert(addr, tx);
        let mut p = addr.0.to_vec();
        // packet types (DM/DH 1/3/5), R2, reserved, clock offset, role switch заборонено:
        // донгл лишається master (так контролер шле звіти частіше)
        p.extend_from_slice(&[0x18, 0xCC, 0x02, 0x00, 0x00, 0x00, 0x00]);
        let st = self.command(hci::OP_CREATE_CONNECTION, &p).await?;
        if st.first() != Some(&0) {
            self.st.lock().unwrap().connect_waiters.remove(&addr);
            bail!("Create_Connection: {}", hci::error_name(st[0]));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => bail!("перервано"),
            Err(_) => {
                self.st.lock().unwrap().connect_waiters.remove(&addr);
                let _ = self.command(hci::OP_CREATE_CONNECTION_CANCEL, &addr.0).await;
                bail!("контролер не відповів")
            }
        }
    }

    pub async fn authenticate(&self, handle: u16) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.st.lock().unwrap().auth_waiters.insert(handle, tx);
        self.command_ok(hci::OP_AUTHENTICATION_REQUESTED, &handle.to_le_bytes()).await?;
        let s = tokio::time::timeout(Duration::from_secs(30), rx).await??;
        if s != 0 {
            bail!("автентифікація: {}", hci::error_name(s));
        }
        Ok(())
    }

    pub async fn encrypt(&self, handle: u16) -> Result<()> {
        if self.st.lock().unwrap().conns.get(&handle).map(|c| c.encrypted).unwrap_or(false) {
            return Ok(());
        }
        let (tx, rx) = oneshot::channel();
        self.st.lock().unwrap().enc_waiters.insert(handle, tx);
        let mut p = handle.to_le_bytes().to_vec();
        p.push(1);
        self.command_ok(hci::OP_SET_CONNECTION_ENCRYPTION, &p).await?;
        let s = tokio::time::timeout(Duration::from_secs(10), rx).await??;
        if s != 0 {
            bail!("шифрування: {}", hci::error_name(s));
        }
        Ok(())
    }

    pub async fn disconnect(&self, handle: u16, reason: u8) {
        let mut p = handle.to_le_bytes().to_vec();
        p.push(reason);
        let _ = self.command(hci::OP_DISCONNECT, &p).await;
    }

    pub async fn switch_role_central(&self, addr: Addr) -> Result<()> {
        let mut p = addr.0.to_vec();
        p.push(hci::ROLE_CENTRAL);
        self.command_ok(hci::OP_SWITCH_ROLE, &p).await?;
        Ok(())
    }

    pub async fn start_inquiry(&self, seconds: u8) -> Result<()> {
        self.command(hci::OP_WRITE_INQUIRY_MODE, &[0x02]).await?;
        let len = ((seconds as f32) / 1.28).ceil().clamp(1.0, 48.0) as u8;
        self.command_ok(hci::OP_INQUIRY, &[0x33, 0x8B, 0x9E, len, 0]).await?;
        Ok(())
    }

    pub async fn cancel_inquiry(&self) {
        let _ = self.command(hci::OP_INQUIRY_CANCEL, &[]).await;
    }

    pub fn connection(&self, handle: u16) -> Option<(Addr, u8)> {
        self.st.lock().unwrap().conns.get(&handle).map(|c| (c.addr, c.role))
    }
    /// Чи не вдалася щойно (за 3 с) зміна ролі з цим геймпадом.
    pub fn role_failed_recently(&self, addr: Addr) -> bool {
        self.st.lock().unwrap().role_failed.get(&addr).map(|t| t.elapsed() < Duration::from_secs(3)).unwrap_or(false)
    }
    pub fn handles(&self) -> Vec<u16> {
        self.st.lock().unwrap().conns.keys().copied().collect()
    }
    pub fn hid_open(&self, handle: u16) -> bool {
        let st = self.st.lock().unwrap();
        st.conns
            .get(&handle)
            .map(|c| c.channel_for_psm(PSM_HID_CONTROL).is_some() && c.channel_for_psm(PSM_HID_INTERRUPT).is_some())
            .unwrap_or(false)
    }

    // ------------------------------------------------------------------ ACL / L2CAP
    /// Пакетів для з'єднання, ще не підтверджених донглом (у черзі + в дорозі).
    pub fn acl_pending(&self, handle: u16) -> usize {
        let st = self.st.lock().unwrap();
        st.acl.in_flight.get(&handle).copied().unwrap_or(0)
            + st.acl.queue.iter().filter(|(h, _)| *h == handle).count()
    }
    pub fn acl_totals(&self) -> (u64, u64) {
        let st = self.st.lock().unwrap();
        (st.acl.sent_total, st.acl.completed_total)
    }

    fn send_l2cap_locked(st: &mut State, dongle: &Dongle, handle: u16, cid: u16, payload: &[u8]) {
        let mut pdu = Vec::with_capacity(4 + payload.len());
        pdu.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        pdu.extend_from_slice(&cid.to_le_bytes());
        pdu.extend_from_slice(payload);
        let max = st.acl.max_len.max(27);
        for (i, chunk) in pdu.chunks(max).enumerate() {
            let pb: u16 = if i == 0 { 0b00 } else { 0b01 };
            let mut p = Vec::with_capacity(4 + chunk.len());
            p.extend_from_slice(&(handle | (pb << 12)).to_le_bytes());
            p.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
            p.extend_from_slice(chunk);
            st.acl.queue.push_back((handle, p));
        }
        Self::drain_acl(st, dongle);
    }

    fn drain_acl(st: &mut State, dongle: &Dongle) {
        while st.acl.credits > 0 {
            let Some((h, p)) = st.acl.queue.pop_front() else { break };
            st.acl.credits -= 1;
            *st.acl.in_flight.entry(h).or_default() += 1;
            st.acl.sent_total += 1;
            let _ = dongle.acl_tx.send(p);
        }
    }

    fn send_signal(&self, st: &mut State, handle: u16, code: u8, id: u8, data: &[u8]) {
        let mut p = vec![code, id];
        p.extend_from_slice(&(data.len() as u16).to_le_bytes());
        p.extend_from_slice(data);
        Self::send_l2cap_locked(st, &self.dongle, handle, 0x0001, &p);
    }

    fn send_config_request(&self, st: &mut State, handle: u16, local: u16) {
        let Some(conn) = st.conns.get_mut(&handle) else { return };
        let Some(ch) = conn.channels.get(&local) else { return };
        let remote = ch.remote;
        let id = conn.next_sig_id();
        let mut d = remote.to_le_bytes().to_vec();
        d.extend_from_slice(&[0, 0, 0x01, 0x02]);
        d.extend_from_slice(&OUR_MTU.to_le_bytes());
        self.send_signal(st, handle, 0x04, id, &d);
    }

    /// Відкрити L2CAP-канал до контролера (коли ми ініціатор).
    pub async fn l2cap_connect(&self, handle: u16, psm: u16) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        {
            let mut st = self.st.lock().unwrap();
            let conn = st.conns.get_mut(&handle).ok_or_else(|| anyhow!("немає з'єднання"))?;
            let local = conn.next_cid;
            conn.next_cid += 1;
            conn.channels.insert(local, Channel { psm, ..Default::default() });
            let id = conn.next_sig_id();
            st.chan_waiters.insert((handle, local), tx);
            let mut d = psm.to_le_bytes().to_vec();
            d.extend_from_slice(&local.to_le_bytes());
            self.send_signal(&mut st, handle, 0x02, id, &d);
        }
        tokio::time::timeout(Duration::from_secs(10), rx).await??
    }

    fn send_on_psm(&self, handle: u16, psm: u16, data: &[u8]) -> bool {
        let mut st = self.st.lock().unwrap();
        let Some(remote) = st.conns.get(&handle).and_then(|c| c.channel_for_psm(psm)).map(|x| x.1) else {
            return false;
        };
        Self::send_l2cap_locked(&mut st, &self.dongle, handle, remote, data);
        true
    }

    /// HID DATA|OUTPUT (0xA2) на interrupt-канал.
    pub fn send_interrupt(&self, handle: u16, report: &[u8]) -> bool {
        let mut p = Vec::with_capacity(1 + report.len());
        p.push(0xA2);
        p.extend_from_slice(report);
        self.send_on_psm(handle, PSM_HID_INTERRUPT, &p)
    }

    /// Сирий HID-пакет на control-канал (GET_REPORT/SET_REPORT тощо).
    pub fn send_control(&self, handle: u16, pdu: &[u8]) -> bool {
        self.send_on_psm(handle, PSM_HID_CONTROL, pdu)
    }

    // ------------------------------------------------------------------ події
    fn emit(&self, e: HostEvent) {
        let _ = self.ev_tx.send(e);
    }

    fn on_event(&self, e: &[u8]) {
        let code = e[0];
        let p = &e[2..];
        match code {
            hci::EV_COMMAND_COMPLETE if p.len() >= 3 => {
                let op = le16(p, 1);
                if op == 0 {
                    return;
                }
                let pend = self.st.lock().unwrap().pending_cmd.take();
                match pend {
                    Some((pop, tx)) if pop == op => {
                        if let Some(tx) = tx {
                            let _ = tx.send(Ok(p[3..].to_vec()));
                        }
                    }
                    other => {
                        debug!("Command Complete {op:#06x} без очікування");
                        self.st.lock().unwrap().pending_cmd = other;
                        return;
                    }
                }
                self.cmd_done.notify_one();
            }
            hci::EV_COMMAND_STATUS if p.len() >= 4 => {
                let op = le16(p, 2);
                if op == 0 {
                    return;
                }
                let pend = self.st.lock().unwrap().pending_cmd.take();
                match pend {
                    Some((pop, tx)) if pop == op => {
                        if p[0] != 0 {
                            debug!("Command Status {op:#06x}: {}", hci::error_name(p[0]));
                        }
                        if let Some(tx) = tx {
                            let _ = tx.send(Ok(vec![p[0]]));
                        }
                    }
                    other => {
                        self.st.lock().unwrap().pending_cmd = other;
                        return;
                    }
                }
                self.cmd_done.notify_one();
            }
            hci::EV_CONNECTION_REQUEST if p.len() >= 10 => {
                let addr = Addr::from_le(&p[0..6]);
                if p[9] == 0x01 {
                    // На час встановлення з'єднання донгл перестає слухати ефір: інакше він
                    // половину часу сканує, і зміна ролі зривається (ROLE_SWITCH_FAILED), після
                    // чого Barrot сам рве зв'язок. Через 3 с слухання повертаємо.
                    let (scan, switch) = {
                        let mut st = self.st.lock().unwrap();
                        st.role_failed.retain(|_, t| t.elapsed() < Duration::from_secs(30));
                        (st.scan_on, !st.role_failed.contains_key(&addr))
                    };
                    if scan {
                        self.command_nowait(hci::OP_WRITE_SCAN_ENABLE, &[0x00]);
                        let h = self.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_secs(3)).await;
                            if h.st.lock().unwrap().scan_on {
                                h.command_nowait(hci::OP_WRITE_SCAN_ENABLE, &[0x02]);
                            }
                        });
                    }
                    // Зазвичай одразу просимо роль головного (як PS5). Якщо щойно з цим
                    // геймпадом зміна ролі не вдалась — приймаємо як є, роль міняємо пізніше.
                    info!(
                        "  {} {addr}: геймпад кличе донгл — приймаю{}",
                        ts(),
                        if switch { "" } else { " без зміни ролі (минула не вдалась)" }
                    );
                    let mut d = addr.0.to_vec();
                    d.push(if switch { hci::ROLE_CENTRAL } else { hci::ROLE_PERIPHERAL });
                    self.command_nowait(hci::OP_ACCEPT_CONNECTION_REQUEST, &d);
                } else {
                    let mut d = addr.0.to_vec();
                    d.push(0x0D);
                    self.command_nowait(0x040A, &d);
                }
            }
            hci::EV_CONNECTION_COMPLETE if p.len() >= 11 => {
                let status = p[0];
                let handle = le16(p, 1) & 0x0FFF;
                let addr = Addr::from_le(&p[3..9]);
                let waiter = self.st.lock().unwrap().connect_waiters.remove(&addr);
                if status != 0 {
                    if waiter.is_none() {
                        info!("  {} {addr}: вхідне з'єднання не вдалося: {}", ts(), hci::err(status));
                    }
                    if let Some(w) = waiter {
                        let _ = w.send(Err(anyhow!("{}", hci::error_name(status))));
                    }
                    self.emit(HostEvent::ConnectFailed { addr, status });
                    return;
                }
                let initiated = waiter.is_some();
                {
                    let mut st = self.st.lock().unwrap();
                    // ми кличемо — ми master; контролер кличе — ми slave, доки не прийде Role Change
                    let role = st.early_roles.remove(&addr).unwrap_or(if initiated {
                        hci::ROLE_CENTRAL
                    } else {
                        hci::ROLE_PERIPHERAL
                    });
                    st.conns.insert(handle, Conn::new(handle, addr, role));
                    st.acl.in_flight.insert(handle, 0);
                }
                if let Some(w) = waiter {
                    let _ = w.send(Ok(handle));
                }
                debug!("з'єднання {addr} handle {handle:#05x} ({})", if initiated { "ми" } else { "контролер" });
                self.emit(HostEvent::Connected { handle, addr });
            }
            hci::EV_DISCONNECTION_COMPLETE if p.len() >= 4 => {
                let handle = le16(p, 1) & 0x0FFF;
                let reason = p[3];
                let conn = {
                    let mut st = self.st.lock().unwrap();
                    let c = st.conns.remove(&handle);
                    let fl = st.acl.in_flight.remove(&handle).unwrap_or(0);
                    st.acl.credits += fl; // донгл звільнив буфери цього з'єднання
                    st.acl.queue.retain(|(h, _)| *h != handle);
                    st.chan_waiters.retain(|(h, _), _| *h != handle);
                    st.auth_waiters.remove(&handle);
                    st.enc_waiters.remove(&handle);
                    Self::drain_acl(&mut st, &self.dongle);
                    c
                };
                if let Some(c) = conn {
                    info!("  {} {}: з'єднання закрито: {}", ts(), c.addr, hci::err(reason));
                    if !c.hid_ready_sent {
                        info!(
                            "  {}: з'єднання закрилось ще до відкриття HID ({}, шифрування: {})",
                            c.addr,
                            hci::error_name(reason),
                            if c.encrypted { "так" } else { "ні" }
                        );
                    }
                    self.emit(HostEvent::Disconnected { handle, addr: c.addr, reason });
                }
            }
            hci::EV_ROLE_CHANGE if p.len() >= 8 => {
                let addr = Addr::from_le(&p[1..7]);
                info!(
                    "  {} {addr}: зміна ролі {} — донгл {}",
                    ts(),
                    if p[0] == 0 { "успішна".to_string() } else { format!("НЕ вдалася ({})", hci::err(p[0])) },
                    if p[7] == hci::ROLE_CENTRAL { "головний" } else { "підлеглий" }
                );
                if p[0] != 0 {
                    self.st.lock().unwrap().role_failed.insert(addr, Instant::now());
                }
                if p[0] == 0 {
                    let mut st = self.st.lock().unwrap();
                    let mut found = false;
                    for c in st.conns.values_mut() {
                        if c.addr == addr {
                            c.role = p[7];
                            found = true;
                        }
                    }
                    if !found {
                        st.early_roles.insert(addr, p[7]);
                    }
                }
                self.emit(HostEvent::RoleChange { addr, role: p[7] });
            }
            hci::EV_NUM_COMPLETED_PACKETS if !p.is_empty() => {
                let n = p[0] as usize;
                let mut st = self.st.lock().unwrap();
                for i in 0..n {
                    if p.len() < 1 + 4 * (i + 1) {
                        break;
                    }
                    let h = le16(p, 1 + 4 * i) & 0x0FFF;
                    let cnt = le16(p, 3 + 4 * i) as usize;
                    st.acl.credits += cnt;
                    st.acl.completed_total += cnt as u64;
                    if let Some(f) = st.acl.in_flight.get_mut(&h) {
                        *f = f.saturating_sub(cnt);
                    }
                }
                Self::drain_acl(&mut st, &self.dongle);
            }
            hci::EV_LINK_KEY_REQUEST if p.len() >= 6 => {
                let addr = Addr::from_le(&p[0..6]);
                let pairing = self.st.lock().unwrap().pairing == Some(addr);
                match if pairing { None } else { self.keys.get(addr) } {
                    Some(k) => {
                        let mut d = addr.0.to_vec();
                        d.extend_from_slice(&k);
                        self.command_nowait(hci::OP_LINK_KEY_REQUEST_REPLY, &d);
                    }
                    None => {
                        info!("{addr}: ключа немає");
                        self.command_nowait(hci::OP_LINK_KEY_REQUEST_NEG_REPLY, &addr.0);
                    }
                }
            }
            hci::EV_LINK_KEY_NOTIFICATION if p.len() >= 23 => {
                let addr = Addr::from_le(&p[0..6]);
                let mut k = [0u8; 16];
                k.copy_from_slice(&p[6..22]);
                self.keys.put(addr, k, p[22]);
                info!("{addr}: ключ сполучення збережено (тип {})", p[22]);
                self.emit(HostEvent::Paired { addr });
            }
            hci::EV_PIN_CODE_REQUEST if p.len() >= 6 => {
                self.command_nowait(hci::OP_PIN_CODE_REQUEST_NEG_REPLY, &p[0..6]);
            }
            hci::EV_IO_CAPABILITY_REQUEST if p.len() >= 6 => {
                let mut d = p[0..6].to_vec();
                // NoInputNoOutput, без OOB, general bonding без MITM
                d.extend_from_slice(&[0x03, 0x00, 0x04]);
                self.command_nowait(hci::OP_IO_CAPABILITY_REQUEST_REPLY, &d);
            }
            hci::EV_USER_CONFIRMATION_REQUEST if p.len() >= 6 => {
                self.command_nowait(hci::OP_USER_CONFIRMATION_REQUEST_REPLY, &p[0..6]);
            }
            hci::EV_SIMPLE_PAIRING_COMPLETE if p.len() >= 7 => {
                if p[0] != 0 {
                    warn!("сполучення не вдалося: {}", hci::error_name(p[0]));
                }
            }
            hci::EV_AUTHENTICATION_COMPLETE if p.len() >= 3 => {
                let handle = le16(p, 1) & 0x0FFF;
                if let Some(w) = self.st.lock().unwrap().auth_waiters.remove(&handle) {
                    let _ = w.send(p[0]);
                }
            }
            hci::EV_ENCRYPTION_CHANGE if p.len() >= 4 => {
                let handle = le16(p, 1) & 0x0FFF;
                let mut st = self.st.lock().unwrap();
                if p[0] == 0 {
                    if let Some(c) = st.conns.get_mut(&handle) {
                        c.encrypted = p[3] != 0;
                    }
                }
                if let Some(w) = st.enc_waiters.remove(&handle) {
                    let _ = w.send(p[0]);
                }
            }
            hci::EV_MODE_CHANGE if p.len() >= 6 => {
                if p[0] == 0 && p[3] == 2 {
                    warn!("з'єднання перейшло в sniff — виходимо");
                    self.command_nowait(hci::OP_EXIT_SNIFF_MODE, &p[1..3]);
                }
            }
            hci::EV_INQUIRY_RESULT | hci::EV_INQUIRY_RESULT_RSSI | hci::EV_EXTENDED_INQUIRY_RESULT => {
                self.on_inquiry(code, p);
            }
            hci::EV_INQUIRY_COMPLETE => self.emit(HostEvent::InquiryComplete),
            hci::EV_HARDWARE_ERROR => {
                warn!("донгл повідомив про апаратну помилку {:?}", p.first());
                self.emit(HostEvent::HardwareError(p.first().copied().unwrap_or(0)));
            }
            hci::EV_DATA_BUFFER_OVERFLOW => warn!("донгл: переповнення буфера ACL"),
            hci::EV_QOS_SETUP_COMPLETE if p.len() >= 21 => {
                let u32_at = |i: usize| u32::from_le_bytes([p[i], p[i + 1], p[i + 2], p[i + 3]]);
                info!(
                    "  QoS від донгла: статус {:#04x}, тип {}, швидкість {} Б/с, пік {} Б/с, затримка {} мкс, розкид {} мкс",
                    p[0],
                    p[4],
                    u32_at(5),
                    u32_at(9),
                    u32_at(13),
                    u32_at(17)
                );
            }
            _ => {}
        }
    }

    fn on_inquiry(&self, code: u8, p: &[u8]) {
        let n = *p.first().unwrap_or(&0) as usize;
        for i in 0..n {
            let (addr, cod, rssi, name) = match code {
                hci::EV_INQUIRY_RESULT => {
                    let o = 1 + i * 14;
                    if p.len() < o + 14 {
                        break;
                    }
                    (Addr::from_le(&p[o..]), cod(&p[o + 9..]), 0i8, None)
                }
                hci::EV_INQUIRY_RESULT_RSSI => {
                    let o = 1 + i * 14;
                    if p.len() < o + 14 {
                        break;
                    }
                    (Addr::from_le(&p[o..]), cod(&p[o + 8..]), p[o + 13] as i8, None)
                }
                _ => {
                    if p.len() < 15 {
                        break;
                    }
                    (Addr::from_le(&p[1..]), cod(&p[9..]), p[14] as i8, eir_name(&p[15..]))
                }
            };
            self.emit(HostEvent::InquiryResult { addr, cod, rssi, name });
        }
    }

    fn on_acl(&self, pkt: &[u8]) {
        if pkt.len() < 4 {
            return;
        }
        let hdr = le16(pkt, 0);
        let handle = hdr & 0x0FFF;
        let pb = (hdr >> 12) & 0x3;
        let data = &pkt[4..];
        let pdu = {
            let mut st = self.st.lock().unwrap();
            let Some(conn) = st.conns.get_mut(&handle) else { return };
            if pb == 0b10 || pb == 0b00 {
                conn.rx_buf.clear();
                if data.len() < 2 {
                    return;
                }
                conn.rx_need = 4 + le16(data, 0) as usize;
                conn.rx_buf.extend_from_slice(data);
            } else {
                if conn.rx_buf.is_empty() {
                    return;
                }
                conn.rx_buf.extend_from_slice(data);
            }
            if conn.rx_buf.len() < conn.rx_need {
                return;
            }
            std::mem::take(&mut conn.rx_buf)
        };
        if pdu.len() < 4 {
            return;
        }
        let cid = le16(&pdu, 2);
        let payload = &pdu[4..];
        if cid == 0x0001 {
            self.on_signaling(handle, payload);
            return;
        }
        let psm = {
            let st = self.st.lock().unwrap();
            st.conns.get(&handle).and_then(|c| c.channels.get(&cid)).map(|c| c.psm)
        };
        match psm {
            Some(PSM_HID_INTERRUPT) => self.emit(HostEvent::Interrupt { handle, data: payload.to_vec() }),
            Some(PSM_HID_CONTROL) => self.emit(HostEvent::Control { handle, data: payload.to_vec() }),
            Some(PSM_SDP) => self.on_sdp(handle, cid, payload),
            _ => {}
        }
    }

    fn on_signaling(&self, handle: u16, mut buf: &[u8]) {
        while buf.len() >= 4 {
            let code = buf[0];
            let id = buf[1];
            let len = le16(buf, 2) as usize;
            if buf.len() < 4 + len {
                break;
            }
            let d = &buf[4..4 + len];
            self.on_signal(handle, code, id, d);
            buf = &buf[4 + len..];
        }
    }

    fn on_signal(&self, handle: u16, code: u8, id: u8, d: &[u8]) {
        let mut st = self.st.lock().unwrap();
        let st = &mut *st;
        match code {
            // Connection Request
            0x02 if d.len() >= 4 => {
                let psm = le16(d, 0);
                let scid = le16(d, 2);
                let Some(conn) = st.conns.get_mut(&handle) else { return };
                if !matches!(psm, PSM_HID_CONTROL | PSM_HID_INTERRUPT | PSM_SDP) {
                    let mut r = 0u16.to_le_bytes().to_vec();
                    r.extend_from_slice(&scid.to_le_bytes());
                    r.extend_from_slice(&[0x02, 0x00, 0x00, 0x00]); // PSM not supported
                    self.send_signal(st, handle, 0x03, id, &r);
                    return;
                }
                // повторне відкриття того самого PSM — прибираємо старий канал
                conn.channels.retain(|_, c| c.psm != psm);
                conn.hid_ready_sent = false;
                let local = conn.next_cid;
                conn.next_cid += 1;
                conn.channels.insert(local, Channel { psm, remote: scid, remote_mtu: 672, ..Default::default() });
                let mut r = local.to_le_bytes().to_vec();
                r.extend_from_slice(&scid.to_le_bytes());
                r.extend_from_slice(&[0, 0, 0, 0]);
                self.send_signal(st, handle, 0x03, id, &r);
                self.send_config_request(st, handle, local);
            }
            // Connection Response
            0x03 if d.len() >= 8 => {
                let dcid = le16(d, 0);
                let scid = le16(d, 2);
                let result = le16(d, 4);
                if result == 1 {
                    return; // pending
                }
                if result != 0 {
                    if let Some(c) = st.conns.get_mut(&handle) {
                        c.channels.remove(&scid);
                    }
                    if let Some(w) = st.chan_waiters.remove(&(handle, scid)) {
                        let _ = w.send(Err(anyhow!("L2CAP: контролер відхилив канал ({result})")));
                    }
                    return;
                }
                if let Some(ch) = st.conns.get_mut(&handle).and_then(|c| c.channels.get_mut(&scid)) {
                    ch.remote = dcid;
                    ch.remote_mtu = 672;
                }
                self.send_config_request(st, handle, scid);
            }
            // Configuration Request
            0x04 if d.len() >= 4 => {
                let dcid = le16(d, 0);
                let Some(conn) = st.conns.get_mut(&handle) else { return };
                let Some(ch) = conn.channels.get_mut(&dcid) else {
                    // невідомий канал — Command Reject (invalid CID)
                    let mut r = 0x0002u16.to_le_bytes().to_vec();
                    r.extend_from_slice(&dcid.to_le_bytes());
                    r.extend_from_slice(&0u16.to_le_bytes());
                    self.send_signal(st, handle, 0x01, id, &r);
                    return;
                };
                let mut opts = &d[4..];
                while opts.len() >= 2 {
                    let t = opts[0] & 0x7F;
                    let l = opts[1] as usize;
                    if opts.len() < 2 + l {
                        break;
                    }
                    if t == 0x01 && l >= 2 {
                        ch.remote_mtu = le16(opts, 2);
                    }
                    opts = &opts[2 + l..];
                }
                ch.their_cfg_done = true;
                let remote = ch.remote;
                let mut r = remote.to_le_bytes().to_vec();
                r.extend_from_slice(&[0, 0, 0, 0]); // flags 0, result success
                self.send_signal(st, handle, 0x05, id, &r);
                self.check_open(st, handle, dcid);
            }
            // Configuration Response
            0x05 if d.len() >= 6 => {
                let scid = le16(d, 0);
                let result = le16(d, 4);
                if let Some(ch) = st.conns.get_mut(&handle).and_then(|c| c.channels.get_mut(&scid)) {
                    if result == 0 {
                        ch.our_cfg_done = true;
                    } else {
                        warn!("L2CAP: контролер не прийняв налаштування каналу ({result})");
                        ch.our_cfg_done = true;
                    }
                }
                self.check_open(st, handle, scid);
            }
            // Disconnection Request
            0x06 if d.len() >= 4 => {
                let dcid = le16(d, 0);
                let scid = le16(d, 2);
                if let Some(c) = st.conns.get_mut(&handle) {
                    c.channels.remove(&dcid);
                    c.hid_ready_sent = false;
                }
                let _ = scid;
                let r = d[0..4].to_vec();
                self.send_signal(st, handle, 0x07, id, &r);
            }
            // Disconnection Response
            0x07 if d.len() >= 4 => {
                let scid = le16(d, 2);
                if let Some(c) = st.conns.get_mut(&handle) {
                    c.channels.remove(&scid);
                }
            }
            // Echo Request
            0x08 => self.send_signal(st, handle, 0x09, id, d),
            // Information Request
            0x0A if d.len() >= 2 => {
                let t = le16(d, 0);
                let mut r = t.to_le_bytes().to_vec();
                match t {
                    1 => {
                        r.extend_from_slice(&[0, 0]);
                        r.extend_from_slice(&OUR_MTU.to_le_bytes());
                    }
                    2 => {
                        r.extend_from_slice(&[0, 0]);
                        r.extend_from_slice(&0x0000_0080u32.to_le_bytes());
                    }
                    3 => {
                        r.extend_from_slice(&[0, 0]);
                        r.extend_from_slice(&[0x02, 0, 0, 0, 0, 0, 0, 0]);
                    }
                    _ => r.extend_from_slice(&[1, 0]),
                }
                self.send_signal(st, handle, 0x0B, id, &r);
            }
            0x01 => debug!("L2CAP Command Reject: {:02x?}", d),
            0x0B | 0x09 => {}
            _ => {
                let r = 0u16.to_le_bytes();
                self.send_signal(st, handle, 0x01, id, &r);
            }
        }
    }

    fn check_open(&self, st: &mut State, handle: u16, local: u16) {
        let Some(conn) = st.conns.get_mut(&handle) else { return };
        let Some(ch) = conn.channels.get_mut(&local) else { return };
        if ch.open || !(ch.our_cfg_done && ch.their_cfg_done) {
            return;
        }
        ch.open = true;
        debug!("L2CAP: канал PSM {:#06x} відкрито (MTU контролера {})", ch.psm, ch.remote_mtu);
        let ready = !conn.hid_ready_sent
            && conn.channel_for_psm(PSM_HID_CONTROL).is_some()
            && conn.channel_for_psm(PSM_HID_INTERRUPT).is_some();
        if ready {
            conn.hid_ready_sent = true;
        }
        if let Some(w) = st.chan_waiters.remove(&(handle, local)) {
            let _ = w.send(Ok(()));
        }
        if ready {
            self.emit(HostEvent::HidReady { handle });
        }
    }

    /// Мінімальний SDP-сервер: записів немає, на будь-який пошук — порожня відповідь.
    fn on_sdp(&self, handle: u16, cid: u16, d: &[u8]) {
        if d.len() < 5 {
            return;
        }
        let tid = [d[1], d[2]];
        let resp: Vec<u8> = match d[0] {
            0x02 => vec![0x03, tid[0], tid[1], 0x00, 0x05, 0, 0, 0, 0, 0x00],
            0x04 => vec![0x05, tid[0], tid[1], 0x00, 0x05, 0x00, 0x02, 0x35, 0x00, 0x00],
            0x06 => vec![0x07, tid[0], tid[1], 0x00, 0x05, 0x00, 0x02, 0x35, 0x00, 0x00],
            _ => vec![0x01, tid[0], tid[1], 0x00, 0x02, 0x00, 0x03],
        };
        let mut st = self.st.lock().unwrap();
        let remote = st.conns.get(&handle).and_then(|c| c.channels.get(&cid)).map(|c| c.remote);
        if let Some(r) = remote {
            Self::send_l2cap_locked(&mut st, &self.dongle, handle, r, &resp);
        }
    }
}

fn cod(b: &[u8]) -> u32 {
    b[0] as u32 | (b[1] as u32) << 8 | (b[2] as u32) << 16
}

fn eir_name(mut eir: &[u8]) -> Option<String> {
    while eir.len() >= 2 {
        let l = eir[0] as usize;
        if l == 0 || eir.len() < 1 + l {
            break;
        }
        let t = eir[1];
        if t == 0x08 || t == 0x09 {
            return Some(String::from_utf8_lossy(&eir[2..1 + l]).into_owned());
        }
        eir = &eir[1 + l..];
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eir_name_finds_complete_or_short_name() {
        assert_eq!(eir_name(&[0x05, 0x09, b'A', b'B', b'C', b'D', 0x00]).as_deref(), Some("ABCD"));
        // спершу інший запис (прапорці), далі коротке ім'я
        assert_eq!(eir_name(&[0x02, 0x01, 0x06, 0x03, 0x08, b'D', b'S']).as_deref(), Some("DS"));
    }

    #[test]
    fn eir_name_handles_truncated_or_empty() {
        assert_eq!(eir_name(&[0x09, 0x09, b'A']), None, "довжина більша за дані");
        assert_eq!(eir_name(&[0x00, 0x09]), None);
        assert_eq!(eir_name(&[]), None);
    }

    #[test]
    fn class_of_device_little_endian() {
        assert_eq!(cod(&[0x08, 0x25, 0x00]), crate::ds5::DUALSENSE_COD);
    }
}

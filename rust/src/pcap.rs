//! Запис справжнього USB через USBPcap і розбір .pcap у той самий формат, що й trace.rs.
//! `--usb-trace [сек]`: запускає USBPcapCMD на всіх кореневих хабах, чекає, зупиняє,
//! знаходить у записі DualSense (054C:0CE6/0DF2) і пише logs\trace\<час>_usb.txt.
//! `--parse-pcap файл...`: лише розбір уже записаних файлів.

use crate::trace::Tracer;
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

struct Rec {
    t: f64,
    irp: u64,
    info: u8,
    bus: u16,
    dev: u16,
    ep: u8,
    xfer: u8,
    stage: Option<u8>,
    iso: Vec<(u32, u32)>,
    data: Vec<u8>,
}

fn read_pcap(path: &Path, recs: &mut Vec<Rec>) -> Result<()> {
    let b = std::fs::read(path).with_context(|| format!("читаю {}", path.display()))?;
    if b.len() < 24 {
        return Ok(());
    }
    let le = match u32::from_le_bytes([b[0], b[1], b[2], b[3]]) {
        0xa1b2c3d4 => true,
        _ => bail!("{}: не pcap", path.display()),
    };
    let _ = le;
    let link = u32::from_le_bytes([b[20], b[21], b[22], b[23]]);
    if link != 249 {
        bail!("{}: linktype {link}, а не USBPcap", path.display());
    }
    let u16_ = |p: usize| u16::from_le_bytes([b[p], b[p + 1]]);
    let u32_ = |p: usize| u32::from_le_bytes([b[p], b[p + 1], b[p + 2], b[p + 3]]);
    let mut p = 24;
    while p + 16 <= b.len() {
        let ts = u32_(p) as f64 + u32_(p + 4) as f64 / 1e6;
        let incl = u32_(p + 8) as usize;
        let r = p + 16;
        p = r + incl;
        if p > b.len() || incl < 27 {
            break; // обрізаний хвіст (зупинили запис)
        }
        let hl = u16_(r) as usize;
        if hl > incl {
            continue;
        }
        let xfer = b[r + 22];
        let stage = if xfer == 2 && hl >= 28 { Some(b[r + 27]) } else { None };
        let mut iso = vec![];
        if xfer == 0 && hl >= 39 {
            let n = u32_(r + 31) as usize;
            for i in 0..n {
                let o = r + 39 + i * 12;
                if o + 12 > r + hl {
                    break;
                }
                iso.push((u32_(o), u32_(o + 4)));
            }
        }
        recs.push(Rec {
            t: ts,
            irp: u64::from_le_bytes(b[r + 2..r + 10].try_into().unwrap()),
            info: b[r + 16],
            bus: u16_(r + 17),
            dev: u16_(r + 19),
            ep: b[r + 21],
            xfer,
            stage,
            iso,
            data: b[r + hl..r + incl].to_vec(),
        });
    }
    Ok(())
}

pub fn parse(files: &[PathBuf], out: &Path) -> Result<String> {
    let mut recs = vec![];
    for f in files {
        if let Err(e) = read_pcap(f, &mut recs) {
            println!("  {e:#}");
        }
    }
    if recs.is_empty() {
        bail!("у записі немає жодного пакета — USBPcap нічого не зловив (можливо, потрібне перезавантаження після встановлення)");
    }
    recs.sort_by(|a, b| a.t.partial_cmp(&b.t).unwrap());
    // DualSense: за дескриптором пристрою (VID 054C, PID 0CE6/0DF2)
    let mut ds: Vec<(u16, u16)> = vec![];
    for r in &recs {
        if r.xfer == 2 && r.data.len() >= 12 && r.data[0] == 18 && r.data[1] == 1 {
            let vid = u16::from_le_bytes([r.data[8], r.data[9]]);
            let pid = u16::from_le_bytes([r.data[10], r.data[11]]);
            if vid == 0x054C && (pid == 0x0CE6 || pid == 0x0DF2) && !ds.contains(&(r.bus, r.dev)) {
                ds.push((r.bus, r.dev));
            }
        }
    }
    if ds.is_empty() {
        // запасний шлях: пристрій з ізохронним OUT на ep 0x01 і HID OUT на ep 0x03
        let mut score: HashMap<(u16, u16), usize> = HashMap::new();
        for r in &recs {
            if (r.xfer == 0 && r.ep == 0x01) || (r.xfer == 1 && r.ep == 0x03) {
                *score.entry((r.bus, r.dev)).or_default() += 1;
            }
        }
        if let Some((k, _)) = score.into_iter().max_by_key(|(_, n)| *n) {
            ds.push(k);
        }
    }
    let Some(&(bus, dev)) = ds.first() else { bail!("DualSense у записі не знайдено") };
    let t0 = recs.iter().find(|r| r.bus == bus && r.dev == dev).map(|r| r.t).unwrap_or(0.0);
    let tr = Tracer::create(out, &format!("Справжній USB: що гра шле DualSense (USBPcap, шина {bus}, пристрій {dev})"))?;
    let mut setups: HashMap<u64, ([u8; 8], Vec<u8>)> = HashMap::new();
    let mut last_t = 0.0;
    let (mut n_out, mut n_iso, mut n_ctl) = (0, 0, 0);
    for r in recs.iter().filter(|r| r.bus == bus && r.dev == dev) {
        let t = r.t - t0;
        last_t = t;
        let to_dev = r.info & 1 == 0; // подання IRP (хост → пристрій)
        match r.xfer {
            2 => match r.stage {
                Some(0) if r.data.len() >= 8 => {
                    setups.insert(r.irp, (r.data[..8].try_into().unwrap(), vec![]));
                }
                Some(1) if to_dev => {
                    if let Some(s) = setups.get_mut(&r.irp) {
                        s.1 = r.data.clone();
                    }
                }
                Some(1) | Some(2) | Some(3) => {
                    if let Some((setup, outd)) = setups.remove(&r.irp) {
                        let inp = if setup[0] & 0x80 != 0 { Some(r.data.as_slice()) } else { None };
                        tr.control(t, &setup, &outd, inp);
                        n_ctl += 1;
                    }
                }
                _ => {}
            },
            1 if r.ep == 0x03 && to_dev && !r.data.is_empty() => {
                tr.out_report(t, &r.data);
                n_out += 1;
            }
            0 if r.ep & 0x80 == 0 && to_dev => {
                // у поданні OUT-URB USBPcap пише довжини пакетів нулями — беремо з офсетів
                for (i, &(off, len)) in r.iso.iter().enumerate() {
                    let next = r.iso.get(i + 1).map(|x| x.0 as usize).unwrap_or(r.data.len());
                    let o = off as usize;
                    let l = if len == 0 { next.saturating_sub(o) } else { len as usize };
                    if o + l <= r.data.len() {
                        tr.audio(t, &r.data[o..o + l]);
                    }
                }
                if r.iso.is_empty() {
                    tr.audio(t, &r.data);
                }
                n_iso += 1;
            }
            _ => {}
        }
    }
    tr.finish(last_t);
    Ok(format!("DualSense: шина {bus}, пристрій {dev}; output-репортів {n_out}, керівних запитів {n_ctl}, аудіопакетів {n_iso}"))
}

fn stamp() -> String {
    #[cfg(windows)]
    unsafe {
        let mut t: windows_sys::Win32::Foundation::SYSTEMTIME = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
        return format!("{:04}{:02}{:02}_{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    }
    #[allow(unreachable_code)]
    "now".into()
}

pub fn trace_dir() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.parent().unwrap_or(Path::new(".")).join("logs").join("trace")
}

pub fn new_trace_path(kind: &str) -> PathBuf {
    trace_dir().join(format!("{}_{kind}.txt", stamp()))
}

#[cfg(windows)]
pub fn usb_trace(secs: u64) -> Result<()> {
    use std::process::{Command, Stdio};
    let cmd = [r"C:\Program Files\USBPcap\USBPcapCMD.exe", r"C:\Program Files (x86)\USBPcap\USBPcapCMD.exe"]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.exists())
        .context("USBPcap не встановлено (немає C:\\Program Files\\USBPcap\\USBPcapCMD.exe) — запустіть tools\\USBPcapSetup-1.5.4.0.exe і перезавантажте ПК")?;
    let dir = trace_dir();
    std::fs::create_dir_all(&dir)?;
    let st = stamp();
    println!("Запис справжнього USB (USBPcap) — {secs} с.");
    println!("DualSense має бути підключений КАБЕЛЕМ, а наш міст — закритий.");
    println!("Запустіть гру й робіть те саме, що й під час запису через міст.\n");
    let mut kids = vec![];
    let mut files = vec![];
    for n in 1..=12 {
        let f = dir.join(format!("{st}_usb_hub{n}.pcap"));
        let child = Command::new(&cmd)
            .args(["-d", &format!(r"\\.\USBPcap{n}"), "-o"])
            .arg(&f)
            .args(["-A", "--inject-descriptors", "-b", "8388608"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(c) = child {
            kids.push(c);
            files.push(f);
        }
    }
    std::thread::sleep(std::time::Duration::from_secs(2));
    // хаби, яких немає, USBPcapCMD закриває одразу
    let mut live = 0;
    for k in kids.iter_mut() {
        if matches!(k.try_wait(), Ok(None)) {
            live += 1;
        }
    }
    if live == 0 {
        bail!("USBPcapCMD не запустився на жодному хабі — потрібні права адміністратора й перезавантаження після встановлення USBPcap");
    }
    println!("Пишу з {live} хабів. Грайте… (Enter — зупинити раніше)");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = std::io::stdin().read_line(&mut String::new());
        let _ = tx.send(());
    });
    let t0 = std::time::Instant::now();
    while t0.elapsed().as_secs() < secs {
        if rx.recv_timeout(std::time::Duration::from_secs(1)).is_ok() {
            break;
        }
        let left = secs.saturating_sub(t0.elapsed().as_secs());
        if left % 10 == 0 {
            println!("  ще {left} с");
        }
    }
    println!("Зупиняю запис…");
    for k in kids.iter_mut() {
        let _ = k.kill();
        let _ = k.wait();
    }
    let (files, empty): (Vec<PathBuf>, Vec<PathBuf>) =
        files.into_iter().partition(|f| f.metadata().map(|m| m.len() > 24).unwrap_or(false));
    for f in empty {
        let _ = std::fs::remove_file(f);
    }
    let out = dir.join(format!("{st}_usb.txt"));
    let s = parse(&files, &out)?;
    println!("{s}\nГотово: {}", out.display());
    Ok(())
}

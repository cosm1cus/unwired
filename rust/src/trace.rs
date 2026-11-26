//! Трасування того, що гра робить з DualSense: output-репорти (лише змінені поля),
//! feature-запити, керівні USB-запити (гучність, SET_INTERFACE) і рівні 4 аудіоканалів
//! щосекунди. Один формат для двох джерел — нашого моста (--trace) і справжнього USB
//! (запис USBPcap, --usb-trace), щоб їх можна було порівняти рядок у рядок.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Назви байтів output-репорту 0x02 (USB; індекс 0 — id репорту).
fn out_field(i: usize) -> String {
    match i {
        1 => "flags0".into(),
        2 => "flags1".into(),
        3 => "motor_R".into(),
        4 => "motor_L".into(),
        5 => "headphone_vol".into(),
        6 => "speaker_vol".into(),
        7 => "mic_vol".into(),
        8 => "audio_ctl".into(),
        9 => "mute_led".into(),
        10 => "power_save".into(),
        11..=21 => format!("trigR[{}]", i - 11),
        22..=32 => format!("trigL[{}]", i - 22),
        39 => "flags2".into(),
        40 => "haptic_lpf?".into(),
        42 => "lightbar_setup".into(),
        43 => "led_brightness".into(),
        44 => "player_leds".into(),
        45 => "rgb_R".into(),
        46 => "rgb_G".into(),
        47 => "rgb_B".into(),
        _ => format!("b{i}"),
    }
}

struct AudioAcc {
    sec: i64,
    peak: [i32; 4],
    sumsq: [f64; 4],
    frames: u64,
}

pub struct Tracer {
    w: Mutex<BufWriter<File>>,
    prev_out: Mutex<Vec<u8>>,
    out_n: Mutex<(i64, u32, u32)>, // секунда, репортів, змінених
    au: Mutex<AudioAcc>,
}

fn db(v: f64) -> String {
    if v <= 0.0 {
        "  -inf".into()
    } else {
        format!("{:6.1}", 20.0 * (v / 32768.0).log10())
    }
}

impl Tracer {
    pub fn create(path: &Path, title: &str) -> std::io::Result<Self> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut w = BufWriter::new(File::create(path)?);
        writeln!(w, "# {title}")?;
        writeln!(w, "# час у секундах; OUT — лише змінені байти output-репорту 0x02; AUDIO — пік/RMS dBFS каналів 1–4 за секунду")?;
        Ok(Self {
            w: Mutex::new(w),
            prev_out: Mutex::new(vec![]),
            out_n: Mutex::new((-1, 0, 0)),
            au: Mutex::new(AudioAcc { sec: -1, peak: [0; 4], sumsq: [0.0; 4], frames: 0 }),
        })
    }

    pub fn line(&self, t: f64, s: &str) {
        let _ = writeln!(self.w.lock().unwrap(), "{t:9.3}  {s}");
    }

    fn rate_tick(&self, t: f64, changed: bool) {
        let sec = t.floor() as i64;
        let mut n = self.out_n.lock().unwrap();
        if n.0 != sec {
            if n.0 >= 0 && n.1 > 0 {
                let (s, a, c) = *n;
                drop(n);
                self.line(s as f64 + 0.999, &format!("OUT rate: {a}/с (змінених {c})"));
                n = self.out_n.lock().unwrap();
            }
            *n = (sec, 0, 0);
        }
        n.1 += 1;
        if changed {
            n.2 += 1;
        }
    }

    /// Output-репорт 0x02 (з id на початку).
    pub fn out_report(&self, t: f64, d: &[u8]) {
        let mut prev = self.prev_out.lock().unwrap();
        let first = prev.is_empty();
        let mut ch = vec![];
        for (i, &b) in d.iter().enumerate().skip(1) {
            let p = prev.get(i).copied().unwrap_or(0);
            if first || b != p {
                if first && b == 0 {
                    continue;
                }
                ch.push(format!("{}={:02x}{}", out_field(i), b, if first { String::new() } else { format!("(було {p:02x})") }));
            }
        }
        let changed = first || !ch.is_empty();
        *prev = d.to_vec();
        drop(prev);
        self.rate_tick(t, changed);
        if changed {
            self.line(t, &format!("OUT {} байт{}: {}", d.len(), if first { " (перший)" } else { "" }, ch.join(" ")));
        }
    }

    pub fn feature_get(&self, t: f64, rid: u8, len: usize) {
        self.line(t, &format!("FEATURE GET {rid:#04x} → {len} байт"));
    }

    pub fn feature_set(&self, t: f64, d: &[u8]) {
        let n = d.len().min(16);
        self.line(t, &format!("FEATURE SET {:#04x} ({} байт): {:02x?}{}", d[0], d.len(), &d[..n], if d.len() > n { " …" } else { "" }));
    }

    /// Керівний запит. HID SET/GET_REPORT розбираються окремо, дескриптори пропускаються.
    pub fn control(&self, t: f64, setup: &[u8; 8], out: &[u8], inp: Option<&[u8]>) {
        let (bm, req) = (setup[0], setup[1]);
        let wv = u16::from_le_bytes([setup[2], setup[3]]);
        let wi = u16::from_le_bytes([setup[4], setup[5]]);
        let wl = u16::from_le_bytes([setup[6], setup[7]]);
        if req == 0x06 && bm & 0x80 != 0 {
            return; // GET_DESCRIPTOR
        }
        if bm == 0x21 && req == 0x09 {
            match wv >> 8 {
                2 if !out.is_empty() => return self.out_report(t, out),
                3 if !out.is_empty() => return self.feature_set(t, out),
                _ => {}
            }
        }
        if bm == 0xA1 && req == 0x01 && wv >> 8 == 3 {
            return self.feature_get(t, (wv & 0xFF) as u8, inp.map(|d| d.len()).unwrap_or(0));
        }
        let what = match (bm, req) {
            (0x00, 0x09) => "SET_CONFIGURATION".to_string(),
            (0x01, 0x0B) => format!("SET_INTERFACE iface {wi} alt {wv}"),
            (0x21, 0x01) => format!("UAC SET_CUR unit {} cs {} ch {}", wi >> 8, wv >> 8, wv & 0xFF),
            (0xA1, 0x81) => format!("UAC GET_CUR unit {} cs {} ch {}", wi >> 8, wv >> 8, wv & 0xFF),
            (0xA1, 0x82) => format!("UAC GET_MIN unit {} cs {}", wi >> 8, wv >> 8),
            (0xA1, 0x83) => format!("UAC GET_MAX unit {} cs {}", wi >> 8, wv >> 8),
            (0xA1, 0x84) => format!("UAC GET_RES unit {} cs {}", wi >> 8, wv >> 8),
            (0x22, 0x01) => format!("UAC SET_CUR endpoint {wi:#04x} cs {}", wv >> 8),
            (0x21, 0x0A) => format!("HID SET_IDLE {wv:#06x}"),
            _ => format!("CTRL bm={bm:#04x} req={req:#04x} wValue={wv:#06x} wIndex={wi:#06x} wLength={wl}"),
        };
        let mut s = what;
        if !out.is_empty() {
            s += &format!(" дані {:02x?}", &out[..out.len().min(16)]);
        }
        if let Some(d) = inp {
            if !d.is_empty() {
                s += &format!(" → {:02x?}", &d[..d.len().min(16)]);
            }
        }
        self.line(t, &s);
    }

    /// Аудіо до пристрою: s16le, 4 канали впереміш.
    pub fn audio(&self, t: f64, pkt: &[u8]) {
        let sec = t.floor() as i64;
        let mut a = self.au.lock().unwrap();
        if a.sec != sec {
            if a.sec >= 0 && a.frames > 0 {
                let mut s = format!("AUDIO {:5} кадрів  пік/RMS:", a.frames);
                for c in 0..4 {
                    let rms = (a.sumsq[c] / a.frames as f64).sqrt();
                    s += &format!("  ch{} {}/{}", c + 1, db(a.peak[c] as f64), db(rms));
                }
                let at = a.sec as f64 + 0.999;
                *a = AudioAcc { sec, peak: [0; 4], sumsq: [0.0; 4], frames: 0 };
                drop(a);
                self.line(at, &s);
                a = self.au.lock().unwrap();
            }
            a.sec = sec;
        }
        for fr in pkt[..pkt.len() / 8 * 8].chunks_exact(8) {
            for c in 0..4 {
                let v = i16::from_le_bytes([fr[2 * c], fr[2 * c + 1]]) as i32;
                a.peak[c] = a.peak[c].max(v.abs());
                a.sumsq[c] += (v as f64) * (v as f64);
            }
            a.frames += 1;
        }
    }

    /// Дописати незакриту секунду (аудіо й частоту репортів).
    pub fn finish(&self, t: f64) {
        self.audio(t + 2.0, &[]);
        let n = *self.out_n.lock().unwrap();
        if n.0 >= 0 && n.1 > 0 {
            self.line(n.0 as f64 + 0.999, &format!("OUT rate: {}/с (змінених {})", n.1, n.2));
        }
        self.line(t, "кінець запису");
        self.flush();
    }

    pub fn flush(&self) {
        let _ = self.w.lock().unwrap().flush();
    }
}

// ---------------------------------------------------------------- глобальний (міст)
static GLOBAL: OnceLock<(Tracer, Instant)> = OnceLock::new();

pub fn start_global(path: &Path) {
    match Tracer::create(path, "DS5 Bridge: що гра шле віртуальному DualSense (Bluetooth через міст)") {
        Ok(t) => {
            let _ = GLOBAL.set((t, Instant::now()));
            log::info!("Трасування гри → {}", path.display());
            std::thread::spawn(|| loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                if let Some((t, _)) = GLOBAL.get() {
                    t.flush();
                }
            });
        }
        Err(e) => log::warn!("не вдалося створити файл трасування: {e}"),
    }
}

pub fn get() -> Option<(&'static Tracer, f64)> {
    GLOBAL.get().map(|(t, t0)| (t, t0.elapsed().as_secs_f64()))
}

//! ESP-SDR source: an ESP32 running the ESP-SDR firmware (github.com/ESPARGOS/esp-sdr) on its
//! USB Serial/JTAG port. Every chip speaks the same line protocol (`SYNC`, `INFO`, `CAPS`,
//! `RANGE?`, `LIMITS?`, `FREQ`, `GAIN`, `CAP16`); `INFO` names the chip ("S3SDR 6 burst 16380").
//!
//! - ESP32-S3 with `IQS` in CAPS: continuous, decimated I/Q (below), the full receiver.
//! - ESP32-C6 with `IQS` and `IQNCO` in CAPS (experimental firmware): continuous I/Q as well.
//!   `FREQ <MHz>` sets the LO, `IQNCO <Hz>` (within +-500 kHz) the on-chip NCO, `IQS 0 <dec> 8 6`
//!   starts the same IQS1 frames. Small retunes (Doppler) shift on the host, larger ones restart.
//! - Every other chip (C5, C6, C61, C3, S2, S31's ordinary firmware ...): `CAP16` snapshots of up
//!   to 16380 samples with gaps between them. They feed the spectrum and the waterfall (the C5
//!   also at 5 GHz); blocks are marked `gapped`, so the engine does not demodulate them.
//!
//! S3 stream:
//! Text commands (one per line, the firmware answers "OK" / "ERR ..."):
//! `CAPS`, `VERSION?`, `FREQ <MHz>`, `FOFS <kHz>`, `GAIN MANUAL <0..82>`,
//! `IQS 0 <decimation> <bits> 6 <shift> 2` starts the IQ stream, any byte ends it
//! (the firmware then sends an `IQSEND ...` report), `T <MHz> <kHz>` retunes inside the stream
//! (firmware with IQTUNE). Frames: "IQS1", u32 frame, u64 sample index, u16 samples, u8 bits,
//! u8 flags, u16 decimation, u8 shift, then I/Q (8 or 16 bit), then CRC32 (zlib).
//!
//! The LO sits fs/4 = 4 MHz below the wanted frequency in 1 kHz steps; the chip shifts by +fs/4
//! before its FIR, so LO leakage stays outside the band. The sub-kHz rest is removed here with
//! an NCO. The S3's spectrum is mirrored (RF above the LO comes out negative): conjugated here.

use crate::usb::{CdcPort, UsbId};
use crate::{Block, Complex32, Sink, Source, SourceError, SourceInfo};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const FMIN: f64 = 2204e6;
pub const FMAX: f64 = 2804e6;
/// Width of the notch on the C6's folded LO leakage (it wobbles by a few hundred Hz)
const LEAK_NOTCH_HZ: f64 = 1500.0;
pub const RATES: [f64; 3] = [250_000.0, 125_000.0, 62_500.0];

pub fn crc32(p: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, v) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *v = c;
        }
        t
    });
    let mut c = 0xFFFF_FFFFu32;
    for &b in p {
        c = t[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

/// 8-bit link at >= 250 kS/s, 16-bit below
pub fn link_bits(rate: f64) -> u32 {
    if rate >= 250_000.0 { 8 } else { 16 }
}

pub fn decimation(rate: f64) -> u32 {
    (16e6 / rate) as u32
}

/// 8-bit link: keep the noise floor a few LSB above 0 (gain index -> output shift)
pub fn out_shift(gain: i32) -> i32 {
    const GI: [i32; 8] = [0, 10, 20, 40, 50, 60, 70, 82];
    const GD: [f64; 8] = [0.0, 10.3, 21.1, 30.2, 41.9, 51.3, 61.3, 73.3];
    let mut db = GD[7];
    for i in 0..7 {
        if gain <= GI[i + 1] {
            db = GD[i] + (GD[i + 1] - GD[i]) * (gain - GI[i]) as f64 / (GI[i + 1] - GI[i]) as f64;
            break;
        }
    }
    ((4.0 - (51.3 - db) / 6.02).round() as i32).clamp(0, 4)
}

/// LO plan: (MHz, kHz, residual Hz the host NCO removes)
pub fn lo_plan(freq: f64, ppm: f64) -> (i64, i64, f64) {
    let f = freq * (1.0 - ppm * 1e-6);
    let fk = ((f / 1e3).round() as i64).clamp((FMIN / 1e3) as i64, (FMAX / 1e3) as i64);
    let lo = fk - 4000;
    (lo / 1000, lo % 1000, f - 4e6 - lo as f64 * 1e3)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Settings {
    freq: f64,
    rate: f64,
    gain: i32,
    ppm: f64,
    /// hardware AGC (snapshot chips; the S3 stream always runs with a manual gain)
    agc: bool,
}

/// IQS1 frame parser with DC removal, conjugation and the fine-tuning NCO.
pub struct Parser {
    buf: Vec<u8>,
    fresh: bool,
    next: Option<u64>,
    dc_i: f64,
    dc_q: f64,
    nco_ph: f64,
    nco_step: f64,
    pub crc_errors: u64,
    pub gaps: u64,
    expect_dec: u32,
    /// C6: notch for the LO leakage folded into the band (rotation per sample, pole radius, state)
    notch: Option<(Complex32, f32, Complex32)>,
    /// C6: blind I/Q imbalance correction (images mirror around the chip's LO, not the centre)
    iq_fix: Option<IqFix>,
}

/// y = x + w conj(x) e^{j 2 pi 2 f_lo n}, w adapted so that y is circular (E[y_lo^2] = 0).
#[derive(Clone, Copy)]
struct IqFix {
    w: Complex32,
    ph: Complex32,
    rot: Complex32,
    p: f32,
    n: u32,
}

impl Parser {
    pub fn new(rate: f64, resid: f64) -> Self {
        Parser {
            buf: Vec::new(),
            fresh: true,
            next: None,
            dc_i: 0.0,
            dc_q: 0.0,
            nco_ph: 0.0,
            nco_step: if resid.abs() < rate / 4.0 { -2.0 * std::f64::consts::PI * resid / rate } else { 0.0 },
            crc_errors: 0,
            gaps: 0,
            expect_dec: decimation(rate),
            notch: None,
            iq_fix: None,
        }
    }

    /// Correct the I/Q imbalance of a receiver whose LO sits `lo_hz` from the stream centre
    /// (RF orientation). `w` carries the estimate over from the previous stream.
    pub fn set_iq_fix(&mut self, rate: f64, lo_hz: f64, w: Complex32) {
        let a = 2.0 * std::f64::consts::PI * 2.0 * lo_hz / rate;
        self.iq_fix = Some(IqFix {
            w,
            ph: Complex32::new(1.0, 0.0),
            rot: Complex32::new(a.cos() as f32, a.sin() as f32),
            p: 0.0,
            n: 0,
        });
    }

    /// The current image-correction coefficient (zero when off)
    pub fn iq_w(&self) -> Complex32 {
        self.iq_fix.map(|f| f.w).unwrap_or_default()
    }

    /// Notch a tone at `hz` from the stream centre (RF orientation), `bw` Hz wide.
    pub fn set_notch(&mut self, rate: f64, hz: f64, bw: f64) {
        let w = 2.0 * std::f64::consts::PI * hz / rate;
        let r = (1.0 - std::f64::consts::PI * bw / rate).clamp(0.9, 0.9999) as f32;
        self.notch = Some((Complex32::new(w.cos() as f32, w.sin() as f32), r, Complex32::new(0.0, 0.0)));
    }

    pub fn set_residual(&mut self, rate: f64, resid: f64) {
        self.nco_step = if resid.abs() < rate / 4.0 { -2.0 * std::f64::consts::PI * resid / rate } else { 0.0 };
    }

    pub fn push(&mut self, data: &[u8], out: &mut Vec<Complex32>) {
        self.buf.extend_from_slice(data);
        let mut pos = 0;
        loop {
            let Some(rel) = self.buf[pos..].windows(4).position(|w| w == b"IQS1") else {
                pos = self.buf.len().saturating_sub(3).max(pos);
                break;
            };
            let i = pos + rel;
            if self.buf.len() < i + 24 {
                pos = i;
                break;
            }
            let h = &self.buf[i..];
            let fr = u32::from_le_bytes([h[4], h[5], h[6], h[7]]);
            let sidx = u64::from_le_bytes([h[8], h[9], h[10], h[11], h[12], h[13], h[14], h[15]]);
            let ns = u16::from_le_bytes([h[16], h[17]]) as usize;
            let bits = h[18] as usize;
            let dec = u16::from_le_bytes([h[20], h[21]]) as u32;
            let sh = h[23] as i32;
            if (bits != 8 && bits != 16) || ns == 0 || ns > 1024 {
                pos = i + 4;
                continue;
            }
            let len = 24 + ns * bits / 4 + 4;
            if self.buf.len() < i + len {
                pos = i;
                break;
            }
            pos = i + len;
            let crc = u32::from_le_bytes([h[len - 4], h[len - 3], h[len - 2], h[len - 1]]);
            if crc32(&h[..len - 4]) != crc {
                self.crc_errors += 1;
                continue;
            }
            if self.fresh {
                // A new run counts frames from 0: skip the old run's tail
                if fr != 0 || dec != self.expect_dec {
                    continue;
                }
                self.fresh = false;
            }
            if let Some(n) = self.next {
                if sidx != n {
                    self.gaps += 1;
                    let lost = sidx.wrapping_sub(n) as f64;
                    self.nco_ph = (self.nco_ph + self.nco_step * lost) % (2.0 * std::f64::consts::PI);
                }
            }
            self.next = Some(sidx + ns as u64);
            let k = (1i32 << sh) as f32 / 32768.0;
            let p = &h[24..24 + ns * bits / 4];
            let start = out.len();
            let (mut si, mut sq) = (0.0f64, 0.0f64);
            for j in 0..ns {
                let (vi, vq) = if bits == 8 {
                    (p[2 * j] as i8 as f32 * k, p[2 * j + 1] as i8 as f32 * k)
                } else {
                    (i16::from_le_bytes([p[4 * j], p[4 * j + 1]]) as f32 * k, i16::from_le_bytes([p[4 * j + 2], p[4 * j + 3]]) as f32 * k)
                };
                si += vi as f64;
                sq += vq as f64;
                out.push(Complex32::new(vi, vq));
            }
            self.dc_i = 0.98 * self.dc_i + 0.02 * si / ns as f64;
            self.dc_q = 0.98 * self.dc_q + 0.02 * sq / ns as f64;
            for v in out[start..].iter_mut() {
                // DC removal, and conjugate: the S3 puts RF above the LO at negative frequencies
                *v = Complex32::new(v.re - self.dc_i as f32, -(v.im - self.dc_q as f32));
                if let Some(ref mut f) = self.iq_fix {
                    let x = *v;
                    let y = x + f.w * x.conj() * f.ph;
                    f.p = 0.999 * f.p + 0.001 * y.norm_sqr();
                    if f.p > 0.0 {
                        // step normalised by the power: about 0.2 s to settle at 250 kS/s
                        let g = y * y * f.ph.conj();
                        f.w -= g * (2e-5 / f.p);
                    }
                    f.ph *= f.rot;
                    f.n += 1;
                    if f.n & 1023 == 0 {
                        f.ph /= f.ph.norm();
                    }
                    *v = y;
                }
                if let Some((rot, r, ref mut z)) = self.notch {
                    // y = x - e^{jw} x[-1] + r e^{jw} y[-1]: zero on the unit circle at w, pole just inside
                    let x = *v;
                    let y = x + *z;
                    *z = rot * (y * r - x);
                    *v = y;
                }
                if self.nco_step != 0.0 {
                    let (s, c) = self.nco_ph.sin_cos();
                    *v *= Complex32::new(c as f32, s as f32);
                    self.nco_ph += self.nco_step;
                }
            }
            self.nco_ph %= 2.0 * std::f64::consts::PI;
        }
        self.buf.drain(..pos.min(self.buf.len()));
    }
}


/// What the board on the port is, from `INFO`, `CAPS`, `RANGE?` and `LIMITS?`.
#[derive(Debug, Clone, PartialEq)]
pub struct EspProfile {
    /// "S3", "C5", "C6", "S31" ... (INFO's family without "SDR")
    pub chip: String,
    /// continuous I/Q (S3 `IQS`)
    pub stream: bool,
    /// in-stream retune `T <MHz> <kHz>` (firmware with IQTUNE)
    pub iq_tune: bool,
    /// C6/C5 stream: whole-MHz LO plus on-chip NCO (`IQNCO`) instead of the S3's FOFS plan
    pub iq_nco: bool,
    /// input rate of that stream and its `IQS` rate code (C6 16 MS/s code 6, C5 4 MS/s code 5)
    pub nco_fs: f64,
    pub nco_code: u32,
    pub min_hz: f64,
    pub max_hz: f64,
    /// snapshot sample rates the firmware offers, Hz (LIMITS?)
    pub burst_rates: Vec<f64>,
    pub gain_min: i32,
    pub gain_max: i32,
    /// longest snapshot, samples (INFO)
    pub max_samples: usize,
    /// build date and revision (VERSION?)
    pub firmware: String,
}

impl EspProfile {
    /// An ESP32-S3 with the stream firmware: what the app assumes before it has asked the board.
    pub fn s3_default() -> Self {
        EspProfile {
            chip: "S3".into(),
            stream: true,
            iq_tune: false,
            iq_nco: false,
            nco_fs: 0.0,
            nco_code: 0,
            min_hz: FMIN,
            max_hz: FMAX,
            burst_rates: vec![80e6, 40e6, 16e6],
            gain_min: 0,
            gain_max: 82,
            max_samples: 16380,
            firmware: String::new(),
        }
    }

    pub fn name(&self) -> String {
        format!("ESP-SDR (ESP32-{})", self.chip)
    }

    /// Sample rates the source offers to the engine
    pub fn rates(&self) -> Vec<f64> {
        if self.stream { RATES.to_vec() } else { self.burst_rates.clone() }
    }

    /// Build a profile from the board's answers (None when INFO is not an ESP-SDR reply).
    pub fn from_replies(info: &str, caps: &str, range: Option<&str>, limits: Option<&str>) -> Option<Self> {
        // "S3SDR 6 burst 16380"
        let mut it = info.split_whitespace();
        let fam = it.next()?.strip_suffix("SDR")?.to_string();
        let max_samples = it.nth(2).and_then(|t| t.parse().ok()).unwrap_or(16380);
        let caps = format!(" {} ", caps.trim());
        let iq_nco = (fam == "C6" || fam == "C5") && caps.contains(" IQS ") && caps.contains(" IQNCO ");
        let (nco_fs, nco_code) = match (iq_nco, fam.as_str()) {
            (true, "C6") => (16e6, 6),
            (true, _) => (4e6, 5),
            _ => (0.0, 0),
        };
        let stream = (fam == "S3" && caps.contains(" IQS ")) || iq_nco;
        let mut p = EspProfile {
            chip: fam,
            stream,
            iq_tune: caps.contains(" IQTUNE "),
            iq_nco,
            nco_fs,
            nco_code,
            min_hz: 100e6,
            max_hz: 6000e6,
            burst_rates: vec![16e6],
            gain_min: 0,
            gain_max: 82,
            max_samples,
            firmware: String::new(),
        };
        // "RANGE 100 6000 1" (MHz)
        if let Some(r) = range {
            let v: Vec<f64> = r.split_whitespace().skip(1).filter_map(|t| t.parse().ok()).collect();
            if v.len() >= 2 && v[0] < v[1] {
                p.min_hz = v[0] * 1e6;
                p.max_hz = v[1] * 1e6;
            }
        }
        // LIMITS {"gain":[0,82,1],"bandwidth":[...],"rates":[80000000,...],"bits":[8,10]}
        if let Some(l) = limits {
            let arr = |key: &str| -> Vec<f64> {
                let k = format!("\"{key}\":[");
                l.find(&k)
                    .and_then(|a| l[a + k.len()..].split(']').next())
                    .map(|t| t.split(',').filter_map(|x| x.trim().parse().ok()).collect())
                    .unwrap_or_default()
            };
            let g = arr("gain");
            if g.len() >= 2 {
                p.gain_min = g[0] as i32;
                p.gain_max = g[1] as i32;
            }
            let r: Vec<f64> = arr("rates").into_iter().filter(|&x| rate_code(x).is_some()).collect();
            if !r.is_empty() {
                p.burst_rates = r;
            }
        }
        // The synthesizer reaches 100..6000 MHz, but the RF front end only works in the Wi-Fi
        // bands: keep the tuning range (and the satellite list) to S band, plus 5 GHz on the C5.
        p.min_hz = p.min_hz.max(2150e6);
        p.max_hz = p.max_hz.min(if p.chip == "C5" { 6000e6 } else { 2900e6 });
        if p.stream && !p.iq_nco {
            // the S3 stream tunes with an LO fs/4 below and a kHz offset: its own range
            p.min_hz = FMIN;
            p.max_hz = FMAX;
        }
        // Lowest snapshot rate first: the narrowest span, the finest bins
        p.burst_rates.sort_by(|a, b| a.partial_cmp(b).unwrap());
        Some(p)
    }
}

/// CAP rate codes (docs/protocol.md)
pub fn rate_code(hz: f64) -> Option<u32> {
    const T: [(f64, u32); 10] =
        [(80e6, 0), (40e6, 1), (20e6, 2), (10e6, 3), (8e6, 4), (4e6, 5), (16e6, 6), (32e6, 7), (10_666_667.0, 8), (6.4e6, 9)];
    T.iter().find(|(f, _)| (f - hz).abs() < 1000.0).map(|&(_, c)| c)
}

/// Stop anything left running from an earlier session, wait for a quiet line, then SYNC.
fn handshake(port: &mut CdcPort, run: &AtomicBool) -> Result<(), String> {
    std::thread::sleep(Duration::from_millis(300));
    port.flush_input();
    let mut junk = Vec::new();
    for attempt in 0..3u64 {
        if !run.load(Ordering::SeqCst) {
            return Err("stopped".into());
        }
        let _ = port.write(b"\n");
        let mut quiet = Instant::now();
        let give_up = Instant::now() + Duration::from_secs(3);
        while Instant::now() < give_up {
            junk.clear();
            if port.read(&mut junk, 65536, Duration::from_millis(50)).is_err() {
                return Err("board unplugged".into());
            }
            if !junk.is_empty() {
                quiet = Instant::now();
            } else if quiet.elapsed() > Duration::from_millis(250) {
                break;
            }
        }
        port.flush_input();
        let nonce = 4711 + attempt;
        if command(port, &format!("SYNC {nonce}"), &format!("SYNC {nonce}"), Duration::from_millis(1500)).is_some() {
            return Ok(());
        }
        // Older S3 firmware has no SYNC: CAPS answers the same purpose
        if command(port, "CAPS", "CAPS", Duration::from_millis(1500)).is_some() {
            return Ok(());
        }
    }
    Err("no ESP-SDR firmware answering".into())
}

/// Ask the board what it is (it is left idle).
fn identify(port: &mut CdcPort) -> Result<EspProfile, String> {
    let t = Duration::from_millis(1500);
    let caps = command(port, "CAPS", "CAPS", t).unwrap_or_default();
    // Old S3 stream firmware has no INFO: it is an S3
    let info = command(port, "INFO", "", t).filter(|s| s.contains("SDR ")).unwrap_or_else(|| "S3SDR 6 burst 16380".into());
    let range = command(port, "RANGE?", "RANGE", t);
    let limits = command(port, "LIMITS?", "LIMITS", t);
    let mut p = EspProfile::from_replies(&info, &caps, range.as_deref(), limits.as_deref()).ok_or_else(|| format!("not an ESP-SDR board ({info})"))?;
    if format!("{caps} ").contains(" VERSION ") {
        if let Some(v) = command(port, "VERSION?", "VERSION", t) {
            let field = |k: &str| -> String {
                let key = format!("\"{k}\":\"");
                v.find(&key).and_then(|a| v[a + key.len()..].split('"').next().map(|s| s.to_string())).unwrap_or_default()
            };
            let rev = field("revision");
            p.firmware = format!("{} {}{}", field("build_date"), &rev[..rev.len().min(7)], if rev.contains("-dirty") { "+" } else { "" });
        }
    }
    Ok(p)
}

/// Open the board, find out what it is, close it again.
pub fn probe(id: &UsbId) -> Result<EspProfile, SourceError> {
    let mut port = CdcPort::open(id)?;
    let run = AtomicBool::new(true);
    handshake(&mut port, &run).map_err(SourceError::Device)?;
    let p = identify(&mut port).map_err(SourceError::Device)?;
    let _ = command(&mut port, "RELEASE", "OK", Duration::from_millis(500));
    Ok(p)
}

struct Shared {
    want: Mutex<Settings>,
    dirty: AtomicBool,
    run: AtomicBool,
    info: Mutex<String>,
    error: Mutex<String>,
}

pub struct EspSource {
    id: UsbId,
    profile: EspProfile,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl EspSource {
    pub fn new(id: UsbId) -> Self {
        Self::with_profile(id, EspProfile::s3_default())
    }

    /// A board that `probe` has identified
    pub fn with_profile(id: UsbId, profile: EspProfile) -> Self {
        let rate = profile.rates()[0];
        // C5 (4 MS/s NCO path): below ~70 the C5's own ADC noise sets the floor (measured
        // 2026-12-21: C/N0 33/42/44/45 dB-Hz at gain 50/60/70/80 for the same tone)
        let gain = if profile.iq_nco && profile.nco_fs < 8e6 {
            72
        } else if profile.iq_nco {
            50
        } else if profile.stream {
            60
        } else { (profile.gain_min + profile.gain_max) / 2 };
        EspSource {
            id,
            profile,
            shared: Arc::new(Shared {
                want: Mutex::new(Settings { freq: 2450e6, rate, gain, ppm: 0.0, agc: false }),
                dirty: AtomicBool::new(true),
                run: AtomicBool::new(false),
                info: Mutex::new(String::new()),
                error: Mutex::new(String::new()),
            }),
            thread: None,
        }
    }

    pub fn firmware(&self) -> String {
        self.shared.info.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn want(&self) -> Settings {
        *self.shared.want.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_want(&self, f: impl FnOnce(&mut Settings)) {
        let mut w = self.shared.want.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut w);
        self.shared.dirty.store(true, Ordering::SeqCst);
    }
}

/// Send a command and wait for a line starting with `expect` (or ERR).
fn command(port: &mut CdcPort, c: &str, expect: &str, timeout: Duration) -> Option<String> {
    port.write(format!("{c}\n").as_bytes()).ok()?;
    let end = Instant::now() + timeout;
    let mut line = Vec::new();
    let mut b = Vec::new();
    while Instant::now() < end {
        b.clear();
        port.read(&mut b, 4096, Duration::from_millis(50)).ok()?;
        for &x in &b {
            if x == b'\n' {
                let s = String::from_utf8_lossy(&line).trim().to_string();
                if s.starts_with("ERR") {
                    return None;
                }
                if s.starts_with(expect) {
                    return Some(s);
                }
                line.clear();
            } else if line.len() < 512 {
                line.push(x);
            }
        }
    }
    None
}

/// End the running stream: any byte stops it, wait for the end report, then a quiet line.
fn stop_stream(port: &mut CdcPort) {
    let _ = port.write(b"\n");
    let end = Instant::now() + Duration::from_secs(2);
    let mut tail = Vec::new();
    let mut b = Vec::new();
    while Instant::now() < end {
        b.clear();
        if port.read(&mut b, 65536, Duration::from_millis(50)).is_err() {
            return;
        }
        tail.extend_from_slice(&b);
        if tail.len() > 8192 {
            tail.drain(..tail.len() - 8192);
        }
        if let Some(p) = tail.windows(6).rposition(|w| w == b"IQSEND") {
            if tail[p..].contains(&b'\n') {
                break;
            }
        }
    }
    std::thread::sleep(Duration::from_millis(50));
    port.flush_input();
}

/// C6 plan: (LO MHz, on-chip NCO Hz) for a stream centred on `freq`
pub fn nco_plan(freq: f64, ppm: f64) -> (i64, i64) {
    let f = freq * (1.0 - ppm * 1e-6);
    let mhz = (f / 1e6).round() as i64;
    (mhz, (f - mhz as f64 * 1e6).round() as i64)
}

/// How far the C6 stream may sit from the wanted frequency before it restarts: the rest is
/// shifted on the host, so Doppler tracking does not interrupt the stream.
pub fn nco_slack(rate: f64) -> f64 {
    rate / 8.0
}

/// Where the C6's LO leakage shows up in its stream, Hz from the centre: at -NCO, folded into the
/// band by the on-chip decimation (it sits on the grid of multiples of the output rate from the LO).
pub fn leak_offset(nco: i64, rate: f64) -> f64 {
    let f = -(nco as f64);
    f - rate * (f / rate).round()
}

/// on-chip decimation of a C6/C5 narrow stream at `rate`
pub fn nco_decimation(p: &EspProfile, rate: f64) -> u32 {
    (p.nco_fs / rate).round() as u32
}

fn start_stream_nco(port: &mut CdcPort, s: &Settings, p: &EspProfile) -> f64 {
    let (mhz, nco) = nco_plan(s.freq, s.ppm);
    command(port, &format!("FREQ {mhz}"), "OK", Duration::from_millis(1500));
    command(port, &format!("GAIN MANUAL {}", s.gain), "OK", Duration::from_millis(1500));
    command(port, &format!("IQNCO {nco}"), "OK", Duration::from_millis(1500));
    let _ = port.write(format!("IQS 0 {} 8 {}\n", nco_decimation(p, s.rate), p.nco_code).as_bytes());
    // the stream's centre
    (mhz * 1_000_000 + nco) as f64 / (1.0 - s.ppm * 1e-6)
}

fn start_stream(port: &mut CdcPort, s: &Settings) -> f64 {
    let (mhz, khz, resid) = lo_plan(s.freq, s.ppm);
    let bits = link_bits(s.rate);
    let sh = if bits == 8 { out_shift(s.gain) } else { 0 };
    command(port, &format!("FREQ {mhz}"), "OK", Duration::from_millis(1500));
    command(port, &format!("FOFS {khz}"), "OK", Duration::from_millis(1500));
    command(port, &format!("GAIN MANUAL {}", s.gain), "OK", Duration::from_millis(1500));
    let _ = port.write(format!("IQS 0 {} {} 6 {} 2\n", decimation(s.rate), bits, sh).as_bytes());
    resid
}

fn worker(id: UsbId, sh: Arc<Shared>, sink: Sink) {
    let fail = |e: String| {
        log::warn!("ESP-SDR: {e}");
        if let Ok(mut x) = sh.error.lock() {
            *x = e;
        }
    };
    let mut port = match CdcPort::open(&id) {
        Ok(p) => p,
        Err(e) => return fail(format!("cannot open the board: {e}")),
    };
    if let Err(e) = handshake(&mut port, &sh.run) {
        if sh.run.load(Ordering::SeqCst) {
            fail(e);
        }
        return;
    }
    let prof = match identify(&mut port) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let mut iq_tune = prof.iq_tune;
    let fw = if prof.firmware.is_empty() { "old firmware (no version info)".to_string() } else { prof.firmware.clone() };
    if let Ok(mut x) = sh.info.lock() {
        *x = format!(
            "ESP32-{}, {fw}{}",
            prof.chip,
            if !prof.stream {
                ", snapshots: spectrum only"
            } else if prof.iq_nco {
                ", narrow I/Q (experimental)"
            } else if iq_tune {
                ", smooth tuning"
            } else {
                ""
            }
        );
    }
    log::info!("ESP-SDR: {prof:?}");
    if !prof.stream {
        burst_worker(&mut port, &prof, &sh, &sink);
        let _ = command(&mut port, "RELEASE", "OK", Duration::from_millis(500));
        return;
    }

    let mut cur: Option<Settings> = None;
    // C6: where the running stream is centred (RF Hz)
    let mut center = 0.0f64;
    let mut iq_w = Complex32::new(0.0, 0.0);
    let mut parser = Parser::new(RATES[0], 0.0);
    let mut last_apply = Instant::now() - Duration::from_secs(1);
    let mut tail: Vec<u8> = Vec::new();
    let mut ends = 0;
    let mut ends_since = Instant::now();
    let mut tune_failures = 0;
    let mut rx = Vec::with_capacity(65536);
    let mut samples = Vec::with_capacity(8192);
    while sh.run.load(Ordering::SeqCst) {
        // Apply new settings: smooth in-stream retune when only the frequency changed
        let min_gap = if iq_tune { Duration::from_millis(100) } else { Duration::from_millis(350) };
        if sh.dirty.load(Ordering::SeqCst) && (cur.is_none() || last_apply.elapsed() >= min_gap) {
            sh.dirty.store(false, Ordering::SeqCst);
            let want = *sh.want.lock().unwrap_or_else(|e| e.into_inner());
            match cur {
                Some(c)
                    if prof.iq_nco
                        && c.rate == want.rate
                        && c.gain == want.gain
                        && c.ppm == want.ppm
                        && (want.freq - center).abs() <= nco_slack(want.rate) =>
                {
                    parser.set_residual(want.rate, want.freq - center);
                }
                Some(c) if iq_tune && c.rate == want.rate && c.gain == want.gain && c.ppm == want.ppm => {
                    let (mhz, khz, resid) = lo_plan(want.freq, want.ppm);
                    let _ = port.write(format!("T {mhz} {khz}\n").as_bytes());
                    parser.set_residual(want.rate, resid);
                }
                _ => {
                    if cur.is_some() {
                        stop_stream(&mut port);
                    }
                    let resid = if prof.iq_nco {
                        center = start_stream_nco(&mut port, &want, &prof);
                        want.freq - center
                    } else {
                        start_stream(&mut port, &want)
                    };
                    iq_w = parser.iq_w();
                    parser = Parser::new(want.rate, resid);
                    if prof.iq_nco {
                        parser.expect_dec = nco_decimation(&prof, want.rate);
                        let nco = nco_plan(center, want.ppm).1;
                        parser.set_notch(want.rate, leak_offset(nco, want.rate), LEAK_NOTCH_HZ);
                        parser.set_iq_fix(want.rate, -(nco as f64), iq_w);
                    }
                    tail.clear();
                }
            }
            cur = Some(want);
            last_apply = Instant::now();
        }
        rx.clear();
        if port.read(&mut rx, 65536, Duration::from_millis(50)).is_err() {
            fail("board unplugged".into());
            break;
        }
        if rx.is_empty() {
            continue;
        }
        let Some(c) = cur else { continue };
        // The firmware ended the run on its own (ring overrun): restart instead of going silent
        tail.extend_from_slice(&rx);
        if tail.len() > 512 {
            tail.drain(..tail.len() - 512);
        }
        if let Some(p) = tail.windows(7).rposition(|w| w == b"IQSEND ") {
            if let Some(e) = tail[p..].iter().position(|&x| x == b'\n') {
                let line = String::from_utf8_lossy(&tail[p..p + e]).to_string();
                let nums: Vec<u64> = line[7..].split_whitespace().map_while(|t| t.parse().ok()).collect();
                tail.clear();
                if nums.len() >= 2 {
                    log::warn!("ESP-SDR: firmware ended the stream: {line}");
                    if iq_tune && nums.len() > 13 && nums[13] > 0 && nums[0] != 0 {
                        tune_failures += 1;
                        if tune_failures >= 2 {
                            iq_tune = false;
                            log::warn!("ESP-SDR: in-stream retune off for this session");
                        }
                    }
                    if ends_since.elapsed() > Duration::from_secs(5) {
                        ends_since = Instant::now();
                        ends = 0;
                    }
                    ends += 1;
                    if ends > 5 {
                        fail("the stream keeps ending".into());
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                    port.flush_input();
                    // restart where the stream was; keep the host shift for the current frequency
                    let resid = if prof.iq_nco {
                        let mut at = c;
                        at.freq = center;
                        start_stream_nco(&mut port, &at, &prof);
                        c.freq - center
                    } else {
                        start_stream(&mut port, &c)
                    };
                    iq_w = parser.iq_w();
                    parser = Parser::new(c.rate, resid);
                    if prof.iq_nco {
                        parser.expect_dec = nco_decimation(&prof, c.rate);
                        let nco = nco_plan(center, c.ppm).1;
                        parser.set_notch(c.rate, leak_offset(nco, c.rate), LEAK_NOTCH_HZ);
                        parser.set_iq_fix(c.rate, -(nco as f64), iq_w);
                    }
                    continue;
                }
            }
        }
        samples.clear();
        parser.push(&rx, &mut samples);
        if !samples.is_empty() && !sink.push(Block { center_hz: c.freq, rate: c.rate, samples: std::mem::take(&mut samples), gapped: false }) {
            break;
        }
    }
    if cur.is_some() {
        stop_stream(&mut port);
    }
}


/// One `CAP16` reply in a byte stream: "DATA <n> <crc32-hex> <us>\n" then n (I, -Q) int8 pairs.
/// Returns the samples (I, Q, DC removed, scaled to +-1) and how many bytes were used;
/// None = not complete yet. Lines before DATA ("OK", logs) are skipped; Some(Err) = bad CRC.
pub fn parse_capture(buf: &[u8]) -> Option<(Result<Vec<Complex32>, ()>, usize)> {
    let mut pos = 0;
    loop {
        let nl = buf[pos..].iter().position(|&b| b == b'\n')? + pos;
        let line = String::from_utf8_lossy(&buf[pos..nl]).trim().to_string();
        let start = nl + 1;
        if let Some(rest) = line.strip_prefix("DATA ") {
            let f: Vec<&str> = rest.split_whitespace().collect();
            let (Some(n), Some(crc)) = (f.first().and_then(|t| t.parse::<usize>().ok()), f.get(1).and_then(|t| u32::from_str_radix(t, 16).ok())) else {
                pos = start;
                continue;
            };
            let end = start + 2 * n;
            if buf.len() < end {
                return None;
            }
            let p = &buf[start..end];
            if crc32(p) != crc {
                return Some((Err(()), end));
            }
            let (mut si, mut sq) = (0.0f32, 0.0f32);
            let mut v: Vec<Complex32> = (0..n)
                .map(|k| {
                    // the firmware sends (I, -Q)
                    let c = Complex32::new(p[2 * k] as i8 as f32 / 128.0, -(p[2 * k + 1] as i8 as f32) / 128.0);
                    si += c.re;
                    sq += c.im;
                    c
                })
                .collect();
            let dc = Complex32::new(si / n.max(1) as f32, sq / n.max(1) as f32);
            for x in v.iter_mut() {
                *x -= dc;
            }
            return Some((Ok(v), end));
        }
        pos = start;
    }
}

/// Snapshot chips: CAP16 bursts, one after the other, as gapped blocks.
fn burst_worker(port: &mut CdcPort, prof: &EspProfile, sh: &Arc<Shared>, sink: &Sink) {
    let t = Duration::from_millis(1500);
    let mut cur: Option<(Settings, f64)> = None;
    let mut buf: Vec<u8> = Vec::with_capacity(65536);
    let mut rx = Vec::with_capacity(65536);
    let mut bad = 0u32;
    // Automatic gain in software: the firmware's hardware AGC settles again for every capture
    // (about 150 ms each, a third of the capture rate on a C6)
    let mut auto_gain = (prof.gain_min + prof.gain_max) / 2;
    let mut sent_gain: Option<i32> = None;
    while sh.run.load(Ordering::SeqCst) {
        if sh.dirty.swap(false, Ordering::SeqCst) || cur.is_none() {
            let w = *sh.want.lock().unwrap_or_else(|e| e.into_inner());
            // FREQ takes whole MHz; the engine gets the real centre and shifts its VFO offset
            let mhz = ((w.freq * (1.0 - w.ppm * 1e-6)) / 1e6).round().clamp(prof.min_hz / 1e6, prof.max_hz / 1e6) as i64;
            if command(port, &format!("FREQ {mhz}"), "OK", t).is_none() {
                log::warn!("ESP-SDR: FREQ {mhz} refused");
            }
            sent_gain = None;
            cur = Some((w, mhz as f64 * 1e6 / (1.0 - w.ppm * 1e-6)));
        }
        let Some((w, center)) = cur else { continue };
        let g = if w.agc { auto_gain } else { w.gain.clamp(prof.gain_min, prof.gain_max) };
        if sent_gain != Some(g) {
            if command(port, &format!("GAIN MANUAL {g}"), "OK", t).is_none() {
                log::warn!("ESP-SDR: GAIN MANUAL {g} refused");
            }
            sent_gain = Some(g);
        }
        let Some(code) = rate_code(w.rate) else { break };
        let n = prof.max_samples.clamp(256, 16380);
        buf.clear();
        if port.write(format!("CAP16 {n} {code}\n").as_bytes()).is_err() {
            if let Ok(mut x) = sh.error.lock() {
                *x = "board unplugged".into();
            }
            break;
        }
        let end = Instant::now() + Duration::from_secs(2);
        let got = loop {
            if let Some(r) = parse_capture(&buf) {
                break Some(r);
            }
            if Instant::now() > end || !sh.run.load(Ordering::SeqCst) {
                break None;
            }
            rx.clear();
            if port.read(&mut rx, 65536, Duration::from_millis(50)).is_err() {
                if let Ok(mut x) = sh.error.lock() {
                    *x = "board unplugged".into();
                }
                return;
            }
            // an ERR line ends this capture
            if rx.starts_with(b"ERR") {
                log::warn!("ESP-SDR: {}", String::from_utf8_lossy(&rx).trim());
                break None;
            }
            buf.extend_from_slice(&rx);
        };
        match got {
            Some((Ok(v), _)) => {
                bad = 0;
                if w.agc {
                    // Peak of the capture (before DC removal it was within +-1): aim for 25-80 % of full scale
                    let peak = v.iter().fold(0.0f32, |m, c| m.max(c.re.abs()).max(c.im.abs()));
                    if peak > 0.8 {
                        auto_gain = (auto_gain - 4).max(prof.gain_min);
                    } else if peak < 0.25 {
                        auto_gain = (auto_gain + 2).min(prof.gain_max);
                    }
                }
                if !sink.push(Block { center_hz: center, rate: w.rate, samples: v, gapped: true }) {
                    break;
                }
            }
            _ => {
                bad += 1;
                if bad > 5 {
                    if let Ok(mut x) = sh.error.lock() {
                        *x = "the board stopped answering captures".into();
                    }
                    break;
                }
                // resynchronise before the next capture
                let _ = handshake(port, &sh.run);
            }
        }
    }
}

impl Source for EspSource {
    fn info(&self) -> SourceInfo {
        let p = &self.profile;
        let gains = if p.stream && !p.iq_nco {
            vec![0.0, 10.0, 20.0, 30.0, 40.0, 50.0, 60.0, 70.0, 82.0]
        } else {
            // gain is a PHY table index, not dB: eight steps over the board's range
            (0..8).map(|k| (p.gain_min + (p.gain_max - p.gain_min) * k / 7) as f32).collect()
        };
        SourceInfo { id: "esp", name: p.name(), min_hz: p.min_hz, max_hz: p.max_hz, sample_rates: p.rates(), gains }
    }

    fn start(&mut self, sink: Sink) -> Result<(), SourceError> {
        if self.thread.is_some() {
            return Ok(());
        }
        self.shared.run.store(true, Ordering::SeqCst);
        self.shared.dirty.store(true, Ordering::SeqCst);
        let (id, sh) = (self.id, self.shared.clone());
        self.thread = Some(std::thread::Builder::new().name("esp-sdr".into()).spawn(move || worker(id, sh, sink)).map_err(|e| SourceError::Device(e.to_string()))?);
        Ok(())
    }

    fn stop(&mut self) {
        self.shared.run.store(false, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    fn running(&self) -> bool {
        self.thread.as_ref().map(|t| !t.is_finished()).unwrap_or(false)
    }

    fn set_frequency(&mut self, hz: f64) -> Result<f64, SourceError> {
        if !(self.profile.min_hz..=self.profile.max_hz).contains(&hz) {
            return Err(SourceError::OutOfRange(hz));
        }
        self.set_want(|w| w.freq = hz);
        // snapshot chips tune in whole MHz
        Ok(if self.profile.stream { hz } else { (hz / 1e6).round() * 1e6 })
    }

    fn frequency(&self) -> f64 {
        self.want().freq
    }

    fn set_sample_rate(&mut self, fs: f64) -> Result<(), SourceError> {
        let rates = self.profile.rates();
        if !rates.contains(&fs) {
            let list: Vec<String> = rates.iter().map(|r| format!("{} kS/s", r / 1e3)).collect();
            return Err(SourceError::Device(format!("ESP32-{} rates: {} (not {fs})", self.profile.chip, list.join(", "))));
        }
        self.set_want(|w| w.rate = fs);
        Ok(())
    }

    fn sample_rate(&self) -> f64 {
        self.want().rate
    }

    /// The crystal correction reaches the board: FREQ/NCO (stream) and the snapshot LO are planned
    /// with it. Until 2026-12-21 this fell through to the trait's no-op, so the app's ppm setting
    /// did nothing on any ESP board.
    fn set_ppm(&mut self, ppm: f64) -> Result<(), SourceError> {
        self.set_want(|w| w.ppm = ppm);
        Ok(())
    }

    fn set_gain(&mut self, db: Option<f32>) -> Result<(), SourceError> {
        let (lo, hi) = (self.profile.gain_min, self.profile.gain_max);
        let stream = self.profile.stream;
        let auto = if self.profile.iq_nco && self.profile.nco_fs < 8e6 {
            72
        } else if self.profile.iq_nco {
            50
        } else if stream {
            60
        } else {
            (lo + hi) / 2
        };
        let g = db.map(|d| d.round() as i32).unwrap_or(auto).clamp(lo, hi);
        // automatic gain: the S3 stream keeps index 60, snapshot chips use the hardware AGC
        self.set_want(|w| {
            w.gain = g;
            w.agc = db.is_none() && !stream;
        });
        Ok(())
    }

    fn status(&self) -> String {
        let e = self.shared.error.lock().map(|s| s.clone()).unwrap_or_default();
        if !e.is_empty() { e } else { self.firmware() }
    }
}

impl Drop for EspSource {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_zlib() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn lo_plan_puts_the_lo_4_mhz_below() {
        let (mhz, khz, resid) = lo_plan(2_450_000_500.0, 0.0);
        assert_eq!((mhz, khz), (2446, 1)); // 2450001 kHz - 4000 kHz
        assert!((resid - -500.0).abs() < 1e-3, "{resid}");
    }

    fn frame(fr: u32, sidx: u64, iq: &[(i8, i8)], dec: u16) -> Vec<u8> {
        let mut f = b"IQS1".to_vec();
        f.extend(fr.to_le_bytes());
        f.extend(sidx.to_le_bytes());
        f.extend((iq.len() as u16).to_le_bytes());
        f.push(8);
        f.push(0);
        f.extend(dec.to_le_bytes());
        f.push(0); // byte 22: reserved
        f.push(0); // byte 23: output shift
        for (i, q) in iq {
            f.push(*i as u8);
            f.push(*q as u8);
        }
        let c = crc32(&f);
        f.extend(c.to_le_bytes());
        f
    }

    #[test]
    fn parses_frames_split_anywhere_and_rejects_bad_crc() {
        let iq: Vec<(i8, i8)> = (0..100).map(|k| ((k % 50) as i8, -((k % 30) as i8))).collect();
        let mut data = b"junk IQSEND 0 1\n".to_vec();
        data.extend(frame(0, 0, &iq, 64));
        let mut bad = frame(1, 100, &iq, 64);
        bad[30] ^= 0xFF;
        data.extend(bad);
        data.extend(frame(2, 200, &iq, 64));
        let mut p = Parser::new(250_000.0, 0.0);
        let mut out = Vec::new();
        for c in data.chunks(7) {
            p.push(c, &mut out);
        }
        assert_eq!(out.len(), 200);
        assert_eq!(p.crc_errors, 1);
        assert_eq!(p.gaps, 1);
        // Conjugated: sample 1 has Q = -1 LSB, it comes out positive
        assert!(out[1].im > 0.0);
    }

    #[test]
    fn skips_the_old_runs_tail() {
        let iq = vec![(1i8, 1i8); 10];
        let mut p = Parser::new(250_000.0, 0.0);
        let mut out = Vec::new();
        p.push(&frame(57, 570, &iq, 64), &mut out); // tail of an earlier run
        assert!(out.is_empty());
        p.push(&frame(0, 0, &iq, 64), &mut out);
        assert_eq!(out.len(), 10);
    }

    #[test]
    fn profiles_from_the_boards_answers() {
        let c5 = EspProfile::from_replies(
            "C5SDR 6 burst 16380",
            "CAPS SPEC SPECN SPECCAPS DCT TUNEEXT VERSION",
            Some("RANGE 100 6000 1"),
            Some(r#"LIMITS {"gain":[0,63,1],"bandwidth":[11,48,1,0],"rates":[80000000,40000000,20000000,10000000,8000000,4000000],"bits":[8,10]}"#),
        )
        .unwrap();
        assert_eq!(c5.chip, "C5");
        assert!(!c5.stream);
        assert_eq!(c5.max_hz, 6000e6);
        assert_eq!(c5.gain_max, 63);
        assert_eq!(c5.rates()[0], 4e6); // narrowest span first
        assert_eq!(c5.name(), "ESP-SDR (ESP32-C5)");
        // a real C5 (DevKit, 2026-12-21, firmware 3ab3b65): snapshots, 2.4 and 5 GHz
        let c5 = EspProfile::from_replies(
            "C5SDR 6 burst 16380",
            "CAPS VERSION GPIO SPEC SPECN SPECCAPS SPECSTAT DCT UARTBAUD RXLIMITS GAIN HWAGC IQ8 SERIALLEASE TUNEEXT LPF LPF12 ALPF DUALSERIAL",
            Some("RANGE 100 6000 1"),
            Some(r#"LIMITS {"gain":[0,79,1],"bandwidth":[11,48,1,0],"rates":[80000000,40000000,20000000,10000000,8000000,4000000],"bits":[8,10]}"#),
        )
        .unwrap();
        assert!(!c5.stream && !c5.iq_nco);
        assert_eq!((c5.min_hz, c5.max_hz, c5.gain_max), (2150e6, 6000e6, 79));
        // with the two-bank firmware (CAPS ... IQS IQNCO): narrow I/Q from 4 MS/s
        let c5s = EspProfile::from_replies(
            "C5SDR 6 burst 16380",
            "CAPS VERSION GPIO SPEC GAIN HWAGC IQ8 LPF LPF12 IQS IQNCO ALPF DUALSERIAL",
            Some("RANGE 100 6000 1"),
            Some(r#"LIMITS {"gain":[0,79,1],"bandwidth":[11,48,1,0],"rates":[80000000,40000000,20000000,10000000,8000000,4000000],"bits":[8,10]}"#),
        )
        .unwrap();
        assert!(c5s.stream && c5s.iq_nco);
        assert_eq!((c5s.nco_fs, c5s.nco_code), (4e6, 5));
        assert_eq!(c5s.rates(), RATES.to_vec());
        assert_eq!(nco_decimation(&c5s, 250e3), 16);
        assert_eq!(nco_decimation(&c5s, 62.5e3), 64);
        assert_eq!(c5.rates(), vec![4e6, 8e6, 10e6, 20e6, 40e6, 80e6]);
        assert!(c5.rates().iter().all(|&r| rate_code(r).is_some()));
        let s3 = EspProfile::from_replies("S3SDR 6 burst 16380", "CAPS IQS IQTUNE VERSION", Some("RANGE 100 6000 1"), None).unwrap();
        assert!(s3.stream && s3.iq_tune);
        assert_eq!((s3.min_hz, s3.max_hz), (FMIN, FMAX));
        assert_eq!(s3.rates(), RATES.to_vec());
        let c6 = EspProfile::from_replies(
            "C6SDR 6 burst 16380",
            "CAPS VERSION SPEC GAIN HWAGC RX16 IQS IQNCO ALPF",
            Some("RANGE 100 6000 1"),
            Some(r#"LIMITS {"gain":[0,79,1],"bandwidth":[12,54,1,0],"rates":[80000000,40000000,16000000],"bits":[8,10]}"#),
        )
        .unwrap();
        assert!(c6.stream && c6.iq_nco && !c6.iq_tune);
        assert_eq!(nco_decimation(&c6, 250e3), 64);
        assert_eq!((c6.min_hz, c6.max_hz), (2150e6, 2900e6)); // S band only, not the synthesizer's reach
        assert_eq!(c6.rates(), RATES.to_vec());
        let c6_old = EspProfile::from_replies("C6SDR 6 burst 16380", "CAPS VERSION SPEC GAIN", None, None).unwrap();
        assert!(!c6_old.stream && !c6_old.iq_nco);
        assert!(EspProfile::from_replies("OK", "", None, None).is_none());
        assert_eq!(rate_code(16e6), Some(6));
        assert_eq!(rate_code(10_666_667.0), Some(8));
    }

    #[test]
    fn notch_removes_a_tone() {
        let rate = 250e3;
        let mut p = Parser::new(rate, 0.0);
        p.set_notch(rate, 26_500.0, 1500.0);
        // feed a tone at +26.5 kHz (RF orientation) as IQS1 frames: the parser conjugates, so send it mirrored
        let n = 8192;
        let iq: Vec<(i8, i8)> = (0..n)
            .map(|k| {
                let ph = -2.0 * std::f64::consts::PI * 26_500.0 * k as f64 / rate;
                ((60.0 * ph.cos()) as i8, (60.0 * ph.sin()) as i8)
            })
            .collect();
        let mut out = Vec::new();
        for (j, c) in iq.chunks(512).enumerate() {
            p.push(&frame(j as u32, (j * 512) as u64, c, 64), &mut out);
        }
        let tail = &out[out.len() - 2048..];
        let pw: f32 = tail.iter().map(|v| v.norm_sqr()).sum::<f32>() / tail.len() as f32;
        let k = (1i32 << 0) as f32 / 32768.0 * 60.0;
        assert!(pw < 0.01 * k * k, "tone left: {pw} vs {}", k * k);
    }

    #[test]
    fn iq_fix_removes_the_image_around_the_lo() {
        // LO 281 kHz below the centre (outside the band): a tone at +20 kHz has its image at
        // 2 * -281 - 20 = -582 kHz, which folds to -82 kHz at 250 kS/s
        let rate = 250e3;
        let (lo, f) = (-281e3, 20e3);
        let n = 120_000;
        let (g, phi) = (1.08f64, 0.07f64); // gain and phase error of Q
        let iq: Vec<(i8, i8)> = (0..n)
            .map(|k| {
                // ideal x in RF orientation, mixed to the LO, distorted, mixed back, then mirrored for the wire
                let t = k as f64 / rate;
                let xl = std::f64::consts::TAU * (f - lo) * t; // phase in the LO domain
                let (i, q) = (xl.cos(), g * (xl + phi).sin());
                let back = std::f64::consts::TAU * lo * t;
                let (yr, yi) = (i * back.cos() - q * back.sin(), i * back.sin() + q * back.cos());
                ((40.0 * yr).round() as i8, (-(40.0 * yi)).round() as i8)
            })
            .collect();
        let image_db = |fix: bool| {
            let mut p = Parser::new(rate, 0.0);
            if fix {
                p.set_iq_fix(rate, lo, Complex32::new(0.0, 0.0));
            }
            let mut out = Vec::new();
            for (j, c) in iq.chunks(512).enumerate() {
                p.push(&frame(j as u32, (j * 512) as u64, c, 64), &mut out);
            }
            let tail = &out[out.len() - 16384..];
            let tone = |hz: f64| {
                let mut acc = Complex32::new(0.0, 0.0);
                for (k, v) in tail.iter().enumerate() {
                    let a = -std::f64::consts::TAU * hz * k as f64 / rate;
                    acc += v * Complex32::new(a.cos() as f32, a.sin() as f32);
                }
                acc.norm()
            };
            let img = 2.0 * lo - f;
            let img = img - rate * (img / rate).round();
            20.0 * (tone(img) / tone(f)).log10()
        };
        let before = image_db(false);
        let after = image_db(true);
        assert!(before > -35.0, "the test needs a visible image: {before:.1} dB");
        assert!(after < before - 20.0, "image {before:.1} dB -> {after:.1} dB");
    }

    #[test]
    fn c6_nco_plan() {
        assert_eq!(nco_plan(2_437_300_000.0, 0.0), (2437, 300_000));
        assert_eq!(nco_plan(2_437_600_000.0, 0.0), (2438, -400_000));
        let (mhz, nco) = nco_plan(2_400_000_000.0, 10.0); // 24 kHz low
        assert_eq!((mhz, nco), (2400, -24_000));
        assert_eq!(nco_slack(250e3), 31_250.0);
        // measured on a C6 (2026-12-17): NCO +37 kHz -> -37 kHz, +223.5 kHz -> +26.5 kHz,
        // -311 kHz -> +61 kHz, +410 kHz -> +90 kHz (250 kS/s)
        assert_eq!(leak_offset(37_000, 250e3), -37_000.0);
        assert_eq!(leak_offset(223_500, 250e3), 26_500.0);
        assert_eq!(leak_offset(-311_000, 250e3), 61_000.0);
        assert_eq!(leak_offset(410_000, 250e3), 90_000.0);
    }

    #[test]
    fn parses_a_capture_reply() {
        let n = 300;
        let payload: Vec<u8> = (0..n).flat_map(|k| [((k % 20) as i8 - 10) as u8, 7u8]).collect();
        let mut data = b"OK\n".to_vec();
        data.extend(format!("DATA {n} {:08x} 1234\n", crc32(&payload)).as_bytes());
        data.extend(&payload);
        assert!(parse_capture(&data[..data.len() - 1]).is_none()); // not complete yet
        let (v, used) = parse_capture(&data).unwrap();
        assert_eq!(used, data.len());
        let v = v.unwrap();
        assert_eq!(v.len(), n);
        // Q is sent negated and every Q is the same, so after DC removal it is 0
        assert!(v.iter().all(|c| c.im.abs() < 1e-6));
        let mut bad = data.clone();
        let l = bad.len();
        bad[l - 1] ^= 1;
        assert!(parse_capture(&bad).unwrap().0.is_err());
    }
}

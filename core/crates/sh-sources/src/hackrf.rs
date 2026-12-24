//! HackRF One as a receiver: the libhackrf USB protocol over `nusb`, 1 MHz - 6 GHz, 2-20 MS/s.
//!
//! USB 1d50:6089, interface 0, bulk IN 0x81 carries interleaved signed 8-bit I/Q. Settings are
//! vendor requests on the default control pipe (libhackrf `hackrf.c`):
//! - 1  SET_TRANSCEIVER_MODE (value 0 off, 1 receive)
//! - 6  SAMPLE_RATE_SET (data: u32 freq_hz, u32 divider)
//! - 7  BASEBAND_FILTER_BANDWIDTH_SET (value = bw & 0xffff, index = bw >> 16)
//! - 14 BOARD_ID_READ (in, 1 byte), 15 VERSION_STRING_READ (in, up to 255 bytes)
//! - 16 SET_FREQ (data: u32 MHz, u32 Hz remainder)
//! - 17 AMP_ENABLE (value 0/1), 23 ANTENNA_ENABLE (value 0/1: antenna port power, the bias tee)
//! - 19 SET_LNA_GAIN (in, index 0-40 in 8 dB steps, 1 byte back)
//! - 20 SET_VGA_GAIN (in, index 0-62 in 2 dB steps, 1 byte back)
//!
//! One gain figure (0-116 dB) is split into amp + LNA + VGA, the LNA first so the noise figure
//! stays low. The HackRF's DC spike is removed with a slow running mean; the engine's decimation
//! (1/2/4/8) filters after that.
//!
//! Tuning: the firmware (`tuning.c` set_freq, HackRF One / r9, firmware 2025.x-2026.x) does not land
//! exactly on the requested frequency. [`tuned_hz`] reproduces its arithmetic (RFFC5072 LO on a
//! 625 kHz grid, MAX2837/MAX2839 fractional-N in 30 MHz / 2^20 = 28.6 Hz steps), and the worker
//! rotates the residual (at most about +-15 Hz, plus the request's rounding to 1 Hz) out of the
//! samples, so a block's `center_hz` is the frequency that was asked for.

use crate::usb::{open, UsbId};
use crate::{Block, Complex32, Sink, Source, SourceError, SourceInfo};
use nusb::transfer::{Buffer, Bulk, ControlIn, ControlOut, ControlType, In, Recipient};
use nusb::{Endpoint, Interface, MaybeFuture};
use sh_dsp::filter::Decimator;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

pub const USB_IDS: [(u16, u16); 3] = [(0x1d50, 0x6089), (0x1d50, 0x604b), (0x1d50, 0xcc15)];
pub const RATES: [f64; 6] = [2e6, 4e6, 8e6, 10e6, 16e6, 20e6];
pub const FMIN: f64 = 1e6;
pub const FMAX: f64 = 6000e6;
/// Baseband filter settings of the MAX2837 (Hz), as libhackrf lists them
const FILTERS: [u32; 16] = [
    1_750_000, 2_500_000, 3_500_000, 5_000_000, 5_500_000, 6_000_000, 7_000_000, 8_000_000, 9_000_000, 10_000_000,
    12_000_000, 14_000_000, 15_000_000, 20_000_000, 24_000_000, 28_000_000,
];
const XFER: usize = 131072;
const QUEUED: usize = 8;

pub fn is_hackrf(vid: u16, pid: u16) -> bool {
    USB_IDS.contains(&(vid, pid))
}

/// The widest baseband filter at or below 0.75 x the sample rate (libhackrf's rule)
pub fn filter_for(rate: f64) -> u32 {
    let want = (0.75 * rate) as u32;
    FILTERS.iter().rev().copied().find(|&f| f <= want).unwrap_or(FILTERS[0])
}

/// Gain in dB -> (amp on, LNA dB, VGA dB). About 45 % goes to the LNA (noise figure) and the
/// rest to the VGA (so the ADC is not left nearly empty); the 14 dB amp only for the top.
pub fn split_gain(db: f32) -> (bool, u32, u32) {
    let g = db.round().clamp(0.0, 116.0) as u32;
    let amp = g >= 76;
    let r = if amp { g - 14 } else { g };
    let lna = ((((r as f32) * 0.45 / 8.0).round() as u32) * 8).min(40);
    let vga = ((r - lna).min(62) / 2) * 2;
    (amp, lna, vga)
}

const MHZ: u64 = 1_000_000;

/// Which path the firmware's set_freq picks (HackRF One, not the HackRF Pro)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    /// below 2170 MHz: low-pass filter, RFFC5072 LO above the signal, MAX2837 IF 2340-2650 MHz
    LowPass,
    /// 2170-2740 MHz: straight into the MAX2837
    Bypass,
    /// 2740-7250 MHz: high-pass filter, RFFC5072 LO below the signal, IF 2170-2740 MHz
    HighPass,
}

/// The synthesizer settings the firmware ends up with for one SET_FREQ
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tuning {
    pub path: Path,
    /// RFFC5072 LO, Hz (0 in bypass)
    pub lo_hz: u64,
    /// What the firmware asks of the MAX2837, Hz
    pub if_hz: u32,
    /// Where the MAX2837 really is, Hz
    pub if_actual_hz: f64,
    /// The RF frequency that lands on DC, Hz
    pub actual_hz: f64,
}

/// RFFC5071/5072 synthesizer (`rffc5071_config_synth`): N with a 24-bit fraction, rounded to a
/// 40 MHz / 2^6 = 625 kHz step (dithering off, P2NLSB = 0). Returns the exact LO, Hz.
pub fn rffc5072_lo(lo: u64) -> u64 {
    const REF: u64 = 40 * MHZ;
    const LO_MAX: u64 = 5400 * MHZ;
    let mut n_lo = 0u32;
    let mut x = LO_MAX >> 1;
    while x >= lo && n_lo < 5 {
        n_lo += 1;
        x >>= 1;
    }
    let fvco = lo << n_lo;
    let fbkdivlog: u32 = if fvco > 3200 * MHZ { 2 } else { 1 };
    let mut n = (fvco << (24 - fbkdivlog)) / REF;
    let d = 24 - fbkdivlog + n_lo - 6;
    n = ((n + (1 << (d - 1))) >> d) << d;
    (n * REF) >> (24 - fbkdivlog + n_lo)
}

/// MAX2837 / MAX2839 synthesizer (`max2837_set_frequency`): LO = 30 MHz x (INT + FRAC / 2^20),
/// the request rounded by adding 14 Hz and truncating. Returns the LO, Hz.
pub fn max283x_lo(freq: u32) -> f64 {
    const STEP: u32 = 30_000_000;
    let f = freq.wrapping_add(STEP >> 21);
    let int = f / STEP;
    let mut rem = f % STEP;
    let mut frac: u32 = 0;
    for _ in 0..20 {
        frac <<= 1;
        rem <<= 1;
        if rem >= STEP {
            frac |= 1;
            rem -= STEP;
        }
    }
    (int as f64 + frac as f64 / (1u64 << 20) as f64) * STEP as f64
}

/// The firmware's set_freq for `freq` Hz (as sent with SET_FREQ), step by step: the IF plan per
/// band, the RFFC5072 LO actually set, then the MAX2837 asked for what is left. Integer widths
/// follow the C source (the RFFC5072 driver returns its LO as u32, the MAX2837 takes a u32: both
/// wrap above 4.29 GHz, harmlessly, because the IF itself fits). None above 7250 MHz.
pub fn tuning(freq: u64) -> Option<Tuning> {
    let mhz = freq / MHZ;
    if mhz < 2170 {
        // IF graduated from 2650 MHz down to 2340 MHz
        let nominal = (2650 * MHZ - freq / 7) as u32 as u64;
        let lo = rffc5072_lo(nominal + freq);
        let if_hz = ((lo as u32 as u64).wrapping_sub(freq)) as u32;
        let if_actual_hz = max283x_lo(if_hz);
        // the LO is above the signal (the CPLD inverts the spectrum back): RF = LO - IF
        Some(Tuning { path: Path::LowPass, lo_hz: lo, if_hz, if_actual_hz, actual_hz: lo as f64 - if_actual_hz })
    } else if mhz < 2740 {
        let if_hz = freq as u32;
        let if_actual_hz = max283x_lo(if_hz);
        Some(Tuning { path: Path::Bypass, lo_hz: 0, if_hz, if_actual_hz, actual_hz: if_actual_hz })
    } else if mhz <= 7250 {
        let nominal = if mhz < 3600 {
            2170 * MHZ + ((freq - 2740 * MHZ) * 57) / 86
        } else if mhz < 5100 {
            2350 * MHZ + (freq - 3600 * MHZ) / 5
        } else {
            2500 * MHZ + (freq - 5100 * MHZ) / 9
        } as u32 as u64;
        let lo = rffc5072_lo(freq - nominal);
        let if_hz = freq.wrapping_sub(lo as u32 as u64) as u32;
        let if_actual_hz = max283x_lo(if_hz);
        // LO below the signal: RF = LO + IF
        Some(Tuning { path: Path::HighPass, lo_hz: lo, if_hz, if_actual_hz, actual_hz: lo as f64 + if_actual_hz })
    } else {
        None
    }
}

/// The RF frequency the HackRF really tunes to for a SET_FREQ of `freq` Hz (on its own clock)
pub fn tuned_hz(freq: u64) -> f64 {
    tuning(freq).map(|t| t.actual_hz).unwrap_or(freq as f64)
}

/// What goes into SET_FREQ for `hz` with the reference `ppm` off (the same convention as the
/// RTL-SDR: the board's clock runs at (1 + ppm) x nominal), and where the band centre then really
/// is minus `hz` (the residual the worker shifts out), Hz.
pub fn hw_request(hz: f64, ppm: f64) -> (u64, f64) {
    let k = 1.0 + ppm * 1e-6;
    let req = (hz / k).round().max(0.0) as u64;
    (req, tuned_hz(req) * k - hz)
}

/// Complex frequency shift with a precomputed phasor step (one f32 complex multiply per sample;
/// the phase restarts from an f64 accumulator every 1024 samples so the rounding does not build up)
#[derive(Debug, Clone, Default)]
pub struct Rotator {
    hz: f64,
    rate: f64,
    /// phase at the next sample, cycles (0..1)
    phase: f64,
}

impl Rotator {
    pub fn set(&mut self, hz: f64, rate: f64) {
        if hz != self.hz || rate != self.rate {
            self.hz = hz;
            self.rate = rate;
            self.phase = 0.0;
        }
    }

    pub fn is_idle(&self) -> bool {
        self.hz.abs() < 1e-3 || self.rate <= 0.0
    }

    /// Multiply `x` by exp(j 2 pi hz t) in place
    pub fn process(&mut self, x: &mut [Complex32]) {
        if self.is_idle() || x.is_empty() {
            return;
        }
        let cyc = self.hz / self.rate;
        let w = std::f64::consts::TAU * cyc;
        let step = Complex32::new(w.cos() as f32, w.sin() as f32);
        // a fresh f64 start every 1024 samples keeps the f32 recursion's error below 1e-4
        for chunk in x.chunks_mut(1024) {
            let (s0, c0) = (std::f64::consts::TAU * self.phase).sin_cos();
            let mut p = Complex32::new(c0 as f32, s0 as f32);
            for v in chunk.iter_mut() {
                *v *= p;
                p *= step;
            }
            self.phase = (self.phase + cyc * chunk.len() as f64).rem_euclid(1.0);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Settings {
    freq: f64,
    rate: f64,
    gain: Option<f32>,
    ppm: f64,
    bias: bool,
}

struct Shared {
    want: Mutex<Settings>,
    dirty: AtomicBool,
    run: AtomicBool,
    decimation: AtomicU64,
    status: Mutex<String>,
    error: Mutex<String>,
}

pub struct HackRfSource {
    id: UsbId,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl HackRfSource {
    pub fn new(id: UsbId) -> Self {
        HackRfSource {
            id,
            shared: Arc::new(Shared {
                want: Mutex::new(Settings { freq: 436e6, rate: RATES[0], gain: None, ppm: 0.0, bias: false }),
                dirty: AtomicBool::new(true),
                run: AtomicBool::new(false),
                decimation: AtomicU64::new(1),
                status: Mutex::new(String::new()),
                error: Mutex::new(String::new()),
            }),
            thread: None,
        }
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

struct Board {
    iface: Interface,
}

const T: Duration = Duration::from_millis(500);

impl Board {
    fn out(&self, request: u8, value: u16, index: u16, data: &[u8]) -> Result<(), String> {
        self.iface
            .control_out(ControlOut { control_type: ControlType::Vendor, recipient: Recipient::Device, request, value, index, data }, T)
            .wait()
            .map_err(|e| format!("request {request}: {e}"))
    }

    fn inp(&self, request: u8, value: u16, index: u16, length: u16) -> Result<Vec<u8>, String> {
        self.iface
            .control_in(ControlIn { control_type: ControlType::Vendor, recipient: Recipient::Device, request, value, index, length }, T)
            .wait()
            .map_err(|e| format!("request {request}: {e}"))
    }

    fn mode(&self, rx: bool) -> Result<(), String> {
        self.out(1, rx as u16, 0, &[])
    }

    fn rate(&self, rate: f64) -> Result<(), String> {
        let mut d = (rate as u32).to_le_bytes().to_vec();
        d.extend(1u32.to_le_bytes());
        self.out(6, 0, 0, &d)?;
        let bw = filter_for(rate);
        self.out(7, (bw & 0xffff) as u16, (bw >> 16) as u16, &[])
    }

    fn freq(&self, hz: u64) -> Result<(), String> {
        let mut d = ((hz / MHZ) as u32).to_le_bytes().to_vec();
        d.extend(((hz % MHZ) as u32).to_le_bytes());
        self.out(16, 0, 0, &d)
    }

    fn gain(&self, g: Option<f32>) -> Result<(bool, u32, u32), String> {
        // "automatic" = a fixed middle setting: the HackRF has no AGC
        let (amp, lna, vga) = match g {
            Some(db) => split_gain(db),
            None => (false, 32, 20),
        };
        self.out(17, amp as u16, 0, &[])?;
        self.inp(19, 0, lna as u16, 1)?;
        self.inp(20, 0, vga as u16, 1)?;
        Ok((amp, lna, vga))
    }

    fn version(&self) -> String {
        let id = self.inp(14, 0, 0, 1).ok().and_then(|b| b.first().copied());
        let v = self.inp(15, 0, 0, 255).map(|b| String::from_utf8_lossy(&b).trim_end_matches('\0').to_string()).unwrap_or_default();
        let board = match id {
            Some(2) => "HackRF One".to_string(),
            Some(4) => "HackRF One r9".to_string(),
            Some(3) => "rad1o".to_string(),
            Some(1) => "Jawbreaker".to_string(),
            Some(n) => format!("HackRF (board {n})"),
            None => "HackRF".to_string(),
        };
        if v.is_empty() { board } else { format!("{board}, firmware {v}") }
    }
}

/// Signed 8-bit I/Q to complex, with a slow DC (LO leakage) removal
pub struct Converter {
    dc: Complex32,
}

impl Default for Converter {
    fn default() -> Self {
        Converter { dc: Complex32::new(0.0, 0.0) }
    }
}

impl Converter {
    pub fn push(&mut self, raw: &[u8], out: &mut Vec<Complex32>) {
        let start = out.len();
        let mut s = Complex32::new(0.0, 0.0);
        for p in raw.chunks_exact(2) {
            let c = Complex32::new(p[0] as i8 as f32 / 128.0, p[1] as i8 as f32 / 128.0);
            s += c;
            out.push(c);
        }
        let n = (out.len() - start).max(1) as f32;
        self.dc = self.dc * 0.95 + s * (0.05 / n);
        for c in out[start..].iter_mut() {
            *c -= self.dc;
        }
    }
}

fn worker(id: UsbId, sh: Arc<Shared>, sink: Sink) {
    let fail = |e: String| {
        log::warn!("HackRF: {e}");
        if let Ok(mut x) = sh.error.lock() {
            *x = e;
        }
    };
    let dev = match open(&id) {
        Ok(d) => d,
        Err(e) => return fail(e.to_string()),
    };
    let iface = match dev.detach_and_claim_interface(0).wait() {
        Ok(i) => i,
        Err(e) => return fail(format!("claim: {e}")),
    };
    let data: Endpoint<Bulk, In> = match iface.endpoint::<Bulk, In>(0x81) {
        Ok(e) => e,
        Err(e) => return fail(format!("endpoint: {e}")),
    };
    let board = Board { iface };
    let name = board.version();
    let _ = board.mode(false);
    let mut data = data;
    let mut cur: Option<Settings> = None;
    let mut dec = Decimator::new(1, RATES[0]);
    let mut conv = Converter::default();
    let mut raw = Vec::with_capacity(XFER / 2);
    let mut out = Vec::with_capacity(XFER / 2);
    let mut streaming = false;
    let mut gains = (false, 0, 0);
    // the tuning residual, shifted out after the decimation
    let mut residual = 0.0f64;
    let mut rot = Rotator::default();
    // transfers queued before a retune still carry the old frequency
    let mut stale = 0usize;
    while sh.run.load(Ordering::SeqCst) {
        if sh.dirty.swap(false, Ordering::SeqCst) {
            let w = *sh.want.lock().unwrap_or_else(|e| e.into_inner());
            let r = (|| -> Result<(), String> {
                if cur.map(|c| c.rate) != Some(w.rate) {
                    board.rate(w.rate)?;
                    dec = Decimator::new(sh.decimation.load(Ordering::SeqCst) as usize, w.rate);
                }
                if cur.map(|c| (c.freq, c.ppm)) != Some((w.freq, w.ppm)) {
                    let (req, r) = hw_request(w.freq, w.ppm);
                    board.freq(req)?;
                    residual = r;
                    if streaming {
                        stale = QUEUED;
                    }
                }
                if cur.map(|c| c.gain) != Some(w.gain) {
                    gains = board.gain(w.gain)?;
                }
                if cur.map(|c| c.bias) != Some(w.bias) {
                    board.out(23, w.bias as u16, 0, &[])?;
                }
                Ok(())
            })();
            if let Err(e) = r {
                return fail(e);
            }
            if !streaming {
                if let Err(e) = board.mode(true) {
                    return fail(format!("start: {e}"));
                }
                for _ in 0..QUEUED {
                    data.submit(Buffer::new(XFER));
                }
                streaming = true;
            }
            cur = Some(w);
            if let Ok(mut s) = sh.status.lock() {
                *s = format!(
                    "{name}, {} MS/s{}, amp {} LNA {} VGA {} dB{}",
                    w.rate / 1e6,
                    if dec.factor() > 1 { format!(" /{}", dec.factor()) } else { String::new() },
                    if gains.0 { "on" } else { "off" },
                    gains.1,
                    gains.2,
                    if w.bias { ", antenna power on" } else { "" }
                );
            }
        }
        let Some(c) = data.wait_next_complete(Duration::from_millis(200)) else { continue };
        let ok = c.status.is_ok();
        raw.clear();
        conv.push(&c.buffer[..c.actual_len.min(c.buffer.len())], &mut raw);
        let mut b = c.buffer;
        b.clear();
        b.set_requested_len(XFER);
        data.submit(b);
        if !ok && c.actual_len == 0 {
            fail("HackRF unplugged".into());
            break;
        }
        let Some(w) = cur else { continue };
        if stale > 0 {
            stale -= 1;
            continue;
        }
        if raw.is_empty() {
            continue;
        }
        dec.process(&raw, &mut out);
        // the hardware sits `residual` above the asked centre: a tone at f shows at
        // f - centre - residual, so turn it up by the residual
        rot.set(residual, w.rate / dec.factor() as f64);
        rot.process(&mut out);
        let block = Block { center_hz: w.freq, rate: w.rate / dec.factor() as f64, samples: std::mem::take(&mut out), gapped: false };
        if !sink.push(block) {
            break;
        }
    }
    let _ = board.mode(false);
    let _ = board.out(23, 0, 0, &[]);
}

impl Source for HackRfSource {
    fn info(&self) -> SourceInfo {
        SourceInfo {
            id: "hackrf",
            name: "HackRF One".into(),
            min_hz: FMIN,
            max_hz: FMAX,
            sample_rates: RATES.to_vec(),
            gains: (0..=29).map(|k| (k * 4) as f32).collect(),
        }
    }

    fn start(&mut self, sink: Sink) -> Result<(), SourceError> {
        if self.thread.is_some() {
            return Ok(());
        }
        self.shared.run.store(true, Ordering::SeqCst);
        self.shared.dirty.store(true, Ordering::SeqCst);
        if let Ok(mut e) = self.shared.error.lock() {
            e.clear();
        }
        let (id, sh) = (self.id, self.shared.clone());
        self.thread = Some(std::thread::Builder::new().name("hackrf".into()).spawn(move || worker(id, sh, sink)).map_err(|e| SourceError::Device(e.to_string()))?);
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
        if !(FMIN..=FMAX).contains(&hz) {
            return Err(SourceError::OutOfRange(hz));
        }
        self.set_want(|w| w.freq = hz);
        Ok(hz)
    }

    fn frequency(&self) -> f64 {
        self.want().freq
    }

    fn set_sample_rate(&mut self, fs: f64) -> Result<(), SourceError> {
        if !RATES.contains(&fs) {
            return Err(SourceError::Device(format!("HackRF rates: 2, 4, 8, 10, 16, 20 MS/s (not {fs})")));
        }
        self.set_want(|w| w.rate = fs);
        Ok(())
    }

    fn sample_rate(&self) -> f64 {
        self.want().rate
    }

    fn set_gain(&mut self, db: Option<f32>) -> Result<(), SourceError> {
        self.set_want(|w| w.gain = db);
        Ok(())
    }

    fn has_bias_tee(&self) -> bool {
        true
    }

    fn set_bias_tee(&mut self, on: bool) -> Result<(), SourceError> {
        self.set_want(|w| w.bias = on);
        Ok(())
    }

    fn set_decimation(&mut self, factor: usize) -> Result<usize, SourceError> {
        let f = Decimator::new(factor, 1.0).factor();
        self.shared.decimation.store(f as u64, Ordering::SeqCst);
        Ok(f)
    }

    fn set_ppm(&mut self, ppm: f64) -> Result<(), SourceError> {
        self.set_want(|w| w.ppm = ppm);
        Ok(())
    }

    fn status(&self) -> String {
        let e = self.shared.error.lock().map(|s| s.clone()).unwrap_or_default();
        if !e.is_empty() { e } else { self.shared.status.lock().map(|s| s.clone()).unwrap_or_default() }
    }
}

impl Drop for HackRfSource {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_follows_libhackrf() {
        assert_eq!(filter_for(2e6), 1_750_000);
        assert_eq!(filter_for(4e6), 2_500_000);
        assert_eq!(filter_for(8e6), 6_000_000);
        assert_eq!(filter_for(10e6), 7_000_000);
        assert_eq!(filter_for(20e6), 15_000_000);
    }

    #[test]
    fn gain_split_is_monotonic_and_in_range() {
        let mut last = -1i32;
        for g in 0..=116 {
            let (amp, lna, vga) = split_gain(g as f32);
            assert!(lna <= 40 && lna % 8 == 0 && vga <= 62 && vga % 2 == 0);
            let total = (amp as i32) * 14 + lna as i32 + vga as i32;
            assert!(total >= last - 1, "gain {g}: {total} after {last}");
            assert!((total - g as i32).abs() <= 9, "gain {g} -> {total}");
            last = total;
        }
        assert_eq!(split_gain(0.0), (false, 0, 0));
        assert_eq!(split_gain(40.0), (false, 16, 24));
        assert_eq!(split_gain(116.0), (true, 40, 62));
    }

    /// Firmware arithmetic, worked by hand from tuning.c / rffc5071.c / max2837.c (2026.01.3)
    #[test]
    fn tuning_follows_the_firmware() {
        let t = |mhz: f64| tuning((mhz * 1e6).round() as u64).unwrap();
        // 145.9 MHz: IF plan 2650 - 145.9/7 = 2629.157 MHz, LO 2775.057 -> 2775.000 (625 kHz grid),
        // the MAX2837 asked for 2629.100 MHz lands at INT 87 + 664405/2^20 -> +11.06 Hz
        let a = t(145.9);
        assert_eq!((a.path, a.lo_hz, a.if_hz), (Path::LowPass, 2_775_000_000, 2_629_100_000));
        assert!((a.actual_hz - 145.9e6 - 11.06).abs() < 0.01, "{a:?}");
        // 436.1 MHz: LO 3023.75 MHz, IF 2587.65 MHz, -3.43 Hz
        let b = t(436.1);
        assert_eq!((b.path, b.lo_hz, b.if_hz), (Path::LowPass, 3_023_750_000, 2_587_650_000));
        assert!((b.actual_hz - 436.1e6 + 3.43).abs() < 0.01, "{b:?}");
        // the default centre for a 436.1 MHz VFO at 2 MS/s (0.2 x rate below)
        assert!((t(435.7).actual_hz - 435.7e6 + 3.05).abs() < 0.01);
        // 1950 MHz: LO 4321.25 MHz is above 2^32 Hz; the firmware's u32 wrap cancels out
        let c = t(1950.0);
        assert_eq!((c.lo_hz, c.if_hz), (4_321_250_000, 2_371_250_000));
        assert!((c.actual_hz - 1950e6 + 9.54).abs() < 0.01);
        // bypass: only the MAX2837
        for (f, e) in [(2439.9, -2.29), (2440.2, 4.58), (2440.3, -2.67), (2440.0, -9.54)] {
            let x = t(f);
            assert_eq!((x.path, x.lo_hz), (Path::Bypass, 0));
            assert!((x.actual_hz - f * 1e6 - e).abs() < 0.01, "{f}: {x:?}");
        }
        // high-pass: LO below the signal
        let d = t(5800.0);
        assert_eq!((d.path, d.lo_hz, d.if_hz), (Path::HighPass, 3_222_500_000, 2_577_500_000));
        assert!((d.actual_hz - 5800e6 - 9.54).abs() < 0.01);
        let e = t(2800.0);
        assert_eq!((e.path, e.lo_hz, e.if_hz), (Path::HighPass, 590_000_000, 2_210_000_000));
        assert!(tuning(7_251_000_000).is_none());
    }

    #[test]
    fn rffc5072_lands_on_625_khz() {
        for lo in [85e6, 600e6, 1351e6, 2700e6, 2775.057e6, 3200e6, 3333.3e6, 4321.3e6, 5399e6] {
            let x = rffc5072_lo(lo as u64);
            assert_eq!(x % 625_000, 0, "{lo}");
            assert!((x as f64 - lo).abs() <= 312_500.0, "{lo} -> {x}");
        }
    }

    #[test]
    fn residual_is_small_everywhere_and_follows_ppm() {
        // every band: within half a MAX2837 step (14.3 Hz) plus the 1 Hz request rounding
        let mut f = 1e6;
        while f <= FMAX {
            let (req, r) = hw_request(f + 0.37, 0.0);
            assert!(r.abs() <= 15.0, "{f}: {r}");
            assert_eq!(req, (f + 0.37).round() as u64);
            f += 7_919_311.0;
        }
        // ppm: the request is scaled down, the residual is still only the synthesizer's
        let (req, r) = hw_request(436.1e6, 10.0);
        assert_eq!(req, (436.1e6 / 1.00001f64).round() as u64);
        assert!(r.abs() <= 15.0);
        assert!((tuned_hz(req) * 1.00001 - 436.1e6 - r).abs() < 1e-3);
    }

    #[test]
    fn rotator_moves_a_tone_by_the_residual() {
        // the hardware sits 11.06 Hz high: a tone exactly at the asked centre shows at -11.06 Hz;
        // after the rotator it must be at DC (constant phase) across block boundaries
        let fs = 250e3;
        let r = 11.06;
        let mut rot = Rotator::default();
        rot.set(r, fs);
        let mut n0 = 0usize;
        let mut last = None;
        for len in [1000usize, 65536, 4097, 30000] {
            let mut x: Vec<Complex32> = (0..len)
                .map(|k| {
                    let t = (n0 + k) as f64 / fs;
                    let p = -std::f64::consts::TAU * r * t + 0.3;
                    Complex32::new(p.cos() as f32, p.sin() as f32)
                })
                .collect();
            rot.process(&mut x);
            for v in &x {
                assert!((v.arg() - 0.3).abs() < 1e-3, "phase {}", v.arg());
                assert!((v.norm() - 1.0).abs() < 1e-3);
            }
            last = x.last().copied();
            n0 += len;
        }
        assert!(last.is_some());
        let mut idle = Rotator::default();
        idle.set(0.0, fs);
        let mut y = vec![Complex32::new(0.5, -0.25); 8];
        idle.process(&mut y);
        assert_eq!(y[7], Complex32::new(0.5, -0.25));
    }

    #[test]
    fn converts_signed_iq_and_removes_dc() {
        let mut c = Converter::default();
        let raw: Vec<u8> = (0..20000).flat_map(|k| if k % 2 == 0 { [(64i8) as u8, 0] } else { [(-64i8) as u8, 0] }).collect();
        let mut out = Vec::new();
        for ch in raw.chunks(4096) {
            c.push(ch, &mut out);
        }
        assert_eq!(out.len(), 20000);
        assert!((out[19999].re.abs() - 0.5).abs() < 0.01);
    }
}

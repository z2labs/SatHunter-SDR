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

    fn freq(&self, hz: f64) -> Result<(), String> {
        let hz = hz.round().max(0.0) as u64;
        let mut d = ((hz / 1_000_000) as u32).to_le_bytes().to_vec();
        d.extend(((hz % 1_000_000) as u32).to_le_bytes());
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
    while sh.run.load(Ordering::SeqCst) {
        if sh.dirty.swap(false, Ordering::SeqCst) {
            let w = *sh.want.lock().unwrap_or_else(|e| e.into_inner());
            let r = (|| -> Result<(), String> {
                if cur.map(|c| c.rate) != Some(w.rate) {
                    board.rate(w.rate)?;
                    dec = Decimator::new(sh.decimation.load(Ordering::SeqCst) as usize, w.rate);
                }
                if cur.map(|c| (c.freq, c.ppm)) != Some((w.freq, w.ppm)) {
                    board.freq(w.freq * (1.0 - w.ppm * 1e-6))?;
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
        if raw.is_empty() {
            continue;
        }
        dec.process(&raw, &mut out);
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

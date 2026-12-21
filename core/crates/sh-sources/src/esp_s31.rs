//! ESP32-S31 with the ESP-SDR streaming firmware (`esp32s31-stream`, github.com/ESPARGOS/esp-sdr,
//! docs/s31-streaming.md) on its high-speed USB port: continuous 8-bit I/Q at 4, 8, 16 or 20 MS/s.
//!
//! USB 303a:4531, one vendor interface (class ff, subclass 53, protocol 02) with three bulk
//! endpoints: 0x01 takes one JSON request, 0x81 returns one JSON reply, 0x82 streams packets.
//! Requests: `{"op":"status"}`, `{"op":"configure",...}`, `{"op":"start"}`, `{"op":"stop"}`.
//! Packets: 1376 bytes, "ESR2", u16 version 2, u16 bits 8, u32 epoch, u32 rate, u64 position,
//! u64 time, then 672 (I, Q) int8 pairs (not negated). Packets are concatenated on the endpoint.
//! A configuration change starts a new epoch; within an epoch a jump in position is lost data.
//!
//! Lower rates take every n-th sample without a digital filter (the analog filter stops at
//! 13 MHz), so strong signals alias in at 4 and 8 MS/s. The engine's decimation (1/2/4/8)
//! filters properly after that.

use crate::usb::{open, UsbId};
use crate::{Block, Complex32, Sink, Source, SourceError, SourceInfo};
use nusb::transfer::{Buffer, Bulk, In, Out};
use nusb::{Endpoint, MaybeFuture};
use sh_dsp::filter::Decimator;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

pub const USB_ID: (u16, u16) = (0x303a, 0x4531);
pub const RATES: [f64; 4] = [8e6, 4e6, 16e6, 20e6];
/// Where the S31 receives (docs/rx-controls.md, measured reception range)
pub const FMIN: f64 = 2150e6;
pub const FMAX: f64 = 2850e6;
pub const PACKET: usize = 1376;
const PAIRS: usize = 672;
/// 32 packets per transfer, as the firmware batches them (a multiple of 512 bytes)
const XFER: usize = 32 * PACKET;
const QUEUED: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Settings {
    freq: f64,
    rate: f64,
    gain: Option<i32>,
    ppm: f64,
}

struct Shared {
    want: Mutex<Settings>,
    dirty: AtomicBool,
    run: AtomicBool,
    decimation: AtomicU64,
    gain_max: AtomicU64,
    status: Mutex<String>,
    error: Mutex<String>,
}

pub struct S31Source {
    id: UsbId,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl S31Source {
    pub fn new(id: UsbId) -> Self {
        S31Source {
            id,
            shared: Arc::new(Shared {
                want: Mutex::new(Settings { freq: 2450e6, rate: RATES[0], gain: None, ppm: 0.0 }),
                dirty: AtomicBool::new(true),
                run: AtomicBool::new(false),
                decimation: AtomicU64::new(1),
                gain_max: AtomicU64::new(60),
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

/// ESR2 packet stream: resynchronises on the magic, reports lost samples within an epoch,
/// removes the DC offset (the S31 stream still has a DC peak).
pub struct Parser {
    buf: Vec<u8>,
    epoch: Option<u32>,
    next: u64,
    dc: Complex32,
    pub lost: u64,
    pub bad: u64,
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser {
    pub fn new() -> Self {
        Parser { buf: Vec::new(), epoch: None, next: 0, dc: Complex32::new(0.0, 0.0), lost: 0, bad: 0 }
    }

    /// Feed bytes; samples of the current epoch go to `out`. Returns the rate of the last packet.
    pub fn push(&mut self, data: &[u8], out: &mut Vec<Complex32>) -> Option<f64> {
        self.buf.extend_from_slice(data);
        let mut pos = 0;
        let mut rate = None;
        while self.buf.len() >= pos + PACKET {
            let p = &self.buf[pos..pos + PACKET];
            if &p[0..4] != b"ESR2" || u16::from_le_bytes([p[4], p[5]]) != 2 || u16::from_le_bytes([p[6], p[7]]) != 8 {
                // lost sync: find the next magic
                self.bad += 1;
                match self.buf[pos + 1..].windows(4).position(|w| w == b"ESR2") {
                    Some(k) => {
                        pos += 1 + k;
                        continue;
                    }
                    None => {
                        pos = self.buf.len().saturating_sub(3);
                        break;
                    }
                }
            }
            let epoch = u32::from_le_bytes([p[8], p[9], p[10], p[11]]);
            let r = u32::from_le_bytes([p[12], p[13], p[14], p[15]]) as f64;
            let position = u64::from_le_bytes(p[16..24].try_into().unwrap());
            if self.epoch != Some(epoch) {
                self.epoch = Some(epoch);
            } else if position != self.next {
                self.lost += position.wrapping_sub(self.next);
            }
            self.next = position + PAIRS as u64;
            rate = Some(r);
            let (mut s, start) = (Complex32::new(0.0, 0.0), out.len());
            for k in 0..PAIRS {
                let c = Complex32::new(p[32 + 2 * k] as i8 as f32 / 128.0, p[33 + 2 * k] as i8 as f32 / 128.0);
                s += c;
                out.push(c);
            }
            self.dc = self.dc * 0.98 + s * (0.02 / PAIRS as f32);
            for c in out[start..].iter_mut() {
                *c -= self.dc;
            }
            pos += PACKET;
        }
        self.buf.drain(..pos.min(self.buf.len()));
        rate
    }
}

struct Link {
    _iface: nusb::Interface,
    req: Endpoint<Bulk, Out>,
    rep: Endpoint<Bulk, In>,
    data: Endpoint<Bulk, In>,
}

impl Link {
    fn open(id: &UsbId) -> Result<Link, String> {
        let dev = open(id).map_err(|e| e.to_string())?;
        let cfg = dev.active_configuration().map_err(|e| e.to_string())?;
        let num = cfg
            .interface_alt_settings()
            .find(|a| a.class() == 0xff && a.subclass() == 0x53 && a.protocol() == 0x02)
            .map(|a| a.interface_number())
            .ok_or("no ESP-SDR stream interface: is the esp32s31-stream firmware on the board?")?;
        let iface = dev.detach_and_claim_interface(num).wait().map_err(|e| e.to_string())?;
        let req = iface.endpoint::<Bulk, Out>(0x01).map_err(|e| e.to_string())?;
        let rep = iface.endpoint::<Bulk, In>(0x81).map_err(|e| e.to_string())?;
        let data = iface.endpoint::<Bulk, In>(0x82).map_err(|e| e.to_string())?;
        Ok(Link { _iface: iface, req, rep, data })
    }

    /// One JSON request, one JSON reply.
    fn request(&mut self, json: &str) -> Result<String, String> {
        self.req.transfer_blocking(Buffer::from(json.as_bytes().to_vec()), Duration::from_secs(2)).status.map_err(|e| format!("USB: {e}"))?;
        let mut b = Buffer::new(1024);
        b.set_requested_len(1024);
        let c = self.rep.transfer_blocking(b, Duration::from_secs(3));
        c.status.map_err(|e| format!("USB: {e}"))?;
        let s = String::from_utf8_lossy(&c.buffer[..c.actual_len.min(c.buffer.len())]).to_string();
        if s.contains("\"error\"") {
            return Err(field(&s, "error").unwrap_or(s));
        }
        Ok(s)
    }
}

/// A string or number field of a flat JSON reply
fn field(s: &str, k: &str) -> Option<String> {
    let key = format!("\"{k}\":");
    let a = s.find(&key)? + key.len();
    let rest = s[a..].trim_start();
    if let Some(r) = rest.strip_prefix('"') {
        r.split('"').next().map(|x| x.to_string())
    } else {
        rest.split(|c: char| c == ',' || c == '}').next().map(|x| x.trim().to_string())
    }
}

fn configure_json(w: &Settings, gain_max: i32) -> String {
    let f = (w.freq * (1.0 - w.ppm * 1e-6)).round() as i64;
    match w.gain {
        Some(g) => format!(
            "{{\"op\":\"configure\",\"frequency\":{f},\"rate\":{},\"gain\":{},\"agc\":0,\"bandwidth\":0}}",
            w.rate as i64,
            g.clamp(0, gain_max)
        ),
        None => format!("{{\"op\":\"configure\",\"frequency\":{f},\"rate\":{},\"agc\":1,\"bandwidth\":0}}", w.rate as i64),
    }
}

fn worker(id: UsbId, sh: Arc<Shared>, sink: Sink) {
    let fail = |e: String| {
        log::warn!("ESP32-S31: {e}");
        if let Ok(mut x) = sh.error.lock() {
            *x = e;
        }
    };
    let mut link = match Link::open(&id) {
        Ok(l) => l,
        Err(e) => return fail(e),
    };
    // A stream left running from an earlier session
    let _ = link.request("{\"op\":\"stop\"}");
    match link.request("{\"op\":\"status\"}") {
        Ok(s) => {
            if let Some(g) = field(&s, "gain_max").and_then(|g| g.parse::<u64>().ok()) {
                sh.gain_max.store(g, Ordering::SeqCst);
            }
            log::info!("ESP32-S31: {s}");
        }
        Err(e) => return fail(format!("no answer from the board: {e}")),
    }
    for _ in 0..QUEUED {
        link.data.submit(Buffer::new(XFER));
    }
    let mut parser = Parser::new();
    let mut started = false;
    let mut cur: Option<Settings> = None;
    let mut dec = Decimator::new(1, RATES[0]);
    let mut raw = Vec::with_capacity(XFER);
    let mut out = Vec::with_capacity(XFER);
    while sh.run.load(Ordering::SeqCst) {
        if sh.dirty.swap(false, Ordering::SeqCst) {
            let w = *sh.want.lock().unwrap_or_else(|e| e.into_inner());
            let gmax = sh.gain_max.load(Ordering::SeqCst) as i32;
            if let Err(e) = link.request(&configure_json(&w, gmax)) {
                fail(format!("configure: {e}"));
            }
            if !started {
                if let Err(e) = link.request("{\"op\":\"start\"}") {
                    return fail(format!("start: {e}"));
                }
                started = true;
            }
            if cur.map(|c| c.rate) != Some(w.rate) {
                dec = Decimator::new(sh.decimation.load(Ordering::SeqCst) as usize, w.rate);
            }
            cur = Some(w);
            if let Ok(mut s) = sh.status.lock() {
                *s = format!(
                    "ESP32-S31 stream, {} MS/s{}, gain {}",
                    w.rate / 1e6,
                    if dec.factor() > 1 { format!(" /{}", dec.factor()) } else { String::new() },
                    w.gain.map(|g| g.to_string()).unwrap_or_else(|| "AGC".into())
                );
            }
        }
        let Some(c) = link.data.wait_next_complete(Duration::from_millis(200)) else { continue };
        let ok = c.status.is_ok();
        raw.clear();
        parser.push(&c.buffer[..c.actual_len.min(c.buffer.len())], &mut raw);
        let mut b = c.buffer;
        b.clear();
        b.set_requested_len(XFER);
        link.data.submit(b);
        if !ok && c.actual_len == 0 {
            fail("board unplugged".into());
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
    let _ = link.request("{\"op\":\"stop\"}");
    if parser.lost > 0 || parser.bad > 0 {
        log::info!("ESP32-S31: {} samples lost, {} bad packets", parser.lost, parser.bad);
    }
}

impl Source for S31Source {
    fn info(&self) -> SourceInfo {
        let gmax = self.shared.gain_max.load(Ordering::SeqCst) as f32;
        SourceInfo {
            id: "s31",
            name: "ESP32-S31 (stream)".into(),
            min_hz: FMIN,
            max_hz: FMAX,
            sample_rates: RATES.to_vec(),
            gains: (0..8).map(|k| (gmax * k as f32 / 7.0).round()).collect(),
        }
    }

    fn start(&mut self, sink: Sink) -> Result<(), SourceError> {
        if self.thread.is_some() {
            return Ok(());
        }
        self.shared.run.store(true, Ordering::SeqCst);
        self.shared.dirty.store(true, Ordering::SeqCst);
        let (id, sh) = (self.id, self.shared.clone());
        self.thread = Some(std::thread::Builder::new().name("esp-s31".into()).spawn(move || worker(id, sh, sink)).map_err(|e| SourceError::Device(e.to_string()))?);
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
            return Err(SourceError::Device(format!("ESP32-S31 rates: 4, 8, 16, 20 MS/s (not {fs})")));
        }
        self.set_want(|w| w.rate = fs);
        Ok(())
    }

    fn sample_rate(&self) -> f64 {
        self.want().rate
    }

    fn set_gain(&mut self, db: Option<f32>) -> Result<(), SourceError> {
        self.set_want(|w| w.gain = db.map(|d| d.round() as i32));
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

impl Drop for S31Source {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(epoch: u32, pos: u64, v: i8) -> Vec<u8> {
        let mut p = b"ESR2".to_vec();
        p.extend(2u16.to_le_bytes());
        p.extend(8u16.to_le_bytes());
        p.extend(epoch.to_le_bytes());
        p.extend(8_000_000u32.to_le_bytes());
        p.extend(pos.to_le_bytes());
        p.extend(0u64.to_le_bytes());
        for k in 0..PAIRS {
            p.push(if k % 2 == 0 { v as u8 } else { (-v) as u8 });
            p.push(0);
        }
        assert_eq!(p.len(), PACKET);
        p
    }

    #[test]
    fn parses_split_packets_and_counts_lost_samples() {
        let mut data = b"xx".to_vec(); // junk before the first packet
        data.extend(packet(1, 0, 50));
        data.extend(packet(1, 672, 50));
        data.extend(packet(1, 3 * 672, 50)); // one packet lost
        data.extend(packet(2, 0, 50)); // new epoch: positions restart
        let mut p = Parser::new();
        let mut out = Vec::new();
        let mut rate = None;
        for ch in data.chunks(1000) {
            rate = p.push(ch, &mut out).or(rate);
        }
        assert_eq!(out.len(), 4 * PAIRS);
        assert_eq!(p.lost, 672);
        assert_eq!(rate, Some(8e6));
        // +-50 alternating I: zero mean, so DC removal leaves the samples alone
        assert!((out[0].re.abs() - 50.0 / 128.0).abs() < 0.02, "{}", out[0].re);
    }

    #[test]
    fn configure_request() {
        let w = Settings { freq: 2442e6, rate: 8e6, gain: Some(99), ppm: 0.0 };
        assert_eq!(configure_json(&w, 60), "{\"op\":\"configure\",\"frequency\":2442000000,\"rate\":8000000,\"gain\":60,\"agc\":0,\"bandwidth\":0}");
        let w = Settings { gain: None, ..w };
        assert!(configure_json(&w, 60).contains("\"agc\":1"));
        assert_eq!(field("{\"gain_max\":60,\"error\":\"bad rate\"}", "error").as_deref(), Some("bad rate"));
        assert_eq!(field("{\"gain_max\":60,\"x\":1}", "gain_max").as_deref(), Some("60"));
    }
}

//! BPSK receiver for cubesat downlinks (CRIMSON-1's 2k4 AX.25 G3RUH, ASRTU-1's 9k6 CCSDS
//! concatenated, and the many other "BPSK" entries in SatNOGS).
//!
//! Channel IQ in (the VFO near the carrier). Chain:
//! - integer decimation to at most ~16 samples per symbol,
//! - coarse carrier acquisition: the squared signal has a line at twice the carrier offset
//!   (the modulation is gone); an FFT of it every ~4k samples finds the offset to a few Hz,
//!   and a mixer takes it out when it moves more than the fine loop can follow,
//! - low-pass (~0.7 x the symbol rate), AGC,
//! - Costas loop (2nd order, decision directed) for phase and the rest of the frequency,
//! - Gardner timing recovery on the real part (linear interpolation, 2 strobes per symbol),
//! - soft symbols (positive = 1, sign ambiguous: the framing resolves it) and hard bits.
//!
//! Framings: G3RUH-scrambled NRZI HDLC (AX.25, the same bit path as the 9k6 FSK decoder; NRZI
//! makes it immune to the 180 degree ambiguity) and CCSDS concatenated coding (`ccsds.rs`).

use crate::afsk::Ax25Frame;
use crate::ccsds::{ConcatDeframer, ConcatParams};
use crate::filter::{lowpass, FirDecim};
use crate::fsk9600::G3ruhDecoder;
use crate::{Complex32, Nco};
use crate::tune::tune;
use rustfft::{Fft, FftPlanner};
use std::collections::VecDeque;
use std::sync::Arc;

const ACQ_N: usize = 4096;

/// Loop constants of a demodulator
#[derive(Debug, Clone, Copy)]
pub struct Loops {
    /// Costas loop bandwidth as a fraction of the symbol rate
    pub costas: f64,
    /// Timing correction in samples per symbol per unit of Gardner error
    pub timing: f64,
    /// Low-pass, as a fraction of the symbol rate
    pub lp: f64,
    /// The carrier line counts from here (dB)
    pub acq_db: f64,
    /// Retune when the estimate and the loop differ by more than this fraction of the symbol rate
    pub jump: f64,
    /// Time constant of the AGC, symbols
    pub agc: f64,
}

/// Locks within a few symbols: every packet of a good signal
pub const QUICK: Loops = Loops { costas: 0.04, timing: 0.4, lp: 0.7, acq_db: 16.0, jump: 0.02, agc: 20.0 };

/// Narrow carrier loop for weak signals (found with tools/lab/evolve.py on noisy recordings): holds
/// where QUICK slips, but needs longer to lock
fn weak() -> Loops {
    Loops { costas: tune!("p_costas", 0.0123), timing: tune!("p_timing", 0.32), lp: tune!("p_lp", 0.64), acq_db: tune!("p_acq", 12.7), jump: tune!("p_jump", 0.0095), agc: tune!("p_agc", 10.5) }
}

pub struct BpskDemod {
    fs: f64,
    baud: f64,
    sps: f64,
    pre: Option<FirDecim>,
    tmp: Vec<Complex32>,
    tmp2: Vec<Complex32>,
    coarse_hz: f64,
    nco: Nco,
    acq: Vec<Complex32>,
    fft: Arc<dyn Fft<f32>>,
    scratch: Vec<Complex32>,
    lp: FirDecim,
    agc: f32,
    // Costas
    ph: f32,
    fr: f32,
    ka: f32,
    kb: f32,
    // Gardner
    t: f64,
    half: bool,
    prev_x: f32,
    prev_on: f32,
    mid: f32,
    tg: f64,
    tgain: f64,
    /// Soft symbols since the caller last cleared them
    pub syms: Vec<f32>,
    /// Signal-to-noise estimate of the acquisition line (dB), 0 when nothing was seen
    pub acq_db: f32,
    /// Carrier offset found (Hz, relative to the input's 0 Hz)
    pub carrier_hz: f64,
    /// Symbols since the carrier was last seen (0 = locked now)
    pub since_seen: u64,
    set: Loops,
}

impl BpskDemod {
    pub fn new(fs_in: f64, baud: f64) -> Self {
        Self::with(fs_in, baud, QUICK)
    }

    pub fn with(fs_in: f64, baud: f64, set: Loops) -> Self {
        let dec = ((fs_in / baud / 10.0).floor() as usize).max(1);
        let pre = (dec > 1).then(|| FirDecim::new(lowpass(1.5 * baud, baud, fs_in), dec));
        let fs = fs_in / dec as f64;
        let sps = fs / baud;
        let mut d = BpskDemod {
            fs,
            baud,
            sps,
            pre,
            tmp: Vec::new(),
            tmp2: Vec::new(),
            coarse_hz: 0.0,
            nco: Nco::new(0.0, fs),
            acq: Vec::with_capacity(ACQ_N),
            fft: FftPlanner::<f32>::new().plan_fft_forward(ACQ_N),
            scratch: Vec::new(),
            lp: FirDecim::new(lowpass(set.lp * baud, 0.4 * baud, fs), 1),
            agc: 1e-6,
            ph: 0.0,
            fr: 0.0,
            ka: 0.0,
            kb: 0.0,
            tgain: 0.0,
            t: 0.0,
            half: false,
            prev_x: 0.0,
            prev_on: 0.0,
            mid: 0.0,
            tg: 0.0,
            syms: Vec::new(),
            acq_db: 0.0,
            carrier_hz: 0.0,
            since_seen: u64::MAX,
            set,
        };
        d.set_loops(set.costas, set.timing);
        d
    }

    /// Costas loop bandwidth as a fraction of the symbol rate; timing correction in samples
    /// per symbol per unit of Gardner error
    pub fn set_loops(&mut self, costas_bw: f64, timing_gain: f64) {
        let w = (2.0 * std::f64::consts::PI * costas_bw * self.baud / self.fs) as f32;
        let damp = 0.707f32;
        let den = 1.0 + 2.0 * damp * w + w * w;
        self.ka = 4.0 * damp * w / den;
        self.kb = 4.0 * w * w / den;
        self.tgain = timing_gain;
    }

    pub fn baud(&self) -> f64 {
        self.baud
    }

    /// Rate after the internal decimation
    pub fn rate(&self) -> f64 {
        self.fs
    }

    pub fn process(&mut self, x: &[Complex32]) {
        let mut buf = std::mem::take(&mut self.tmp);
        buf.clear();
        match self.pre.as_mut() {
            Some(p) => p.process(x, &mut buf),
            None => buf.extend_from_slice(x),
        }
        // acquisition on the coarse-corrected stream, block by block: a correction must be in the
        // samples before the next estimate is made from them (else a long input adds it twice)
        let mut at = 0;
        while at < buf.len() {
            let n = (ACQ_N - self.acq.len()).min(buf.len() - at);
            let part = &mut buf[at..at + n];
            self.nco.mix(part);
            self.acq.extend_from_slice(part);
            at += n;
            if self.acq.len() == ACQ_N {
                self.acquire();
            }
        }
        let mut f = std::mem::take(&mut self.tmp2);
        f.clear();
        self.lp.process(&buf, &mut f);
        for &v in f.iter() {
            self.sample(v);
        }
        self.tmp = buf;
        self.tmp2 = f;
    }

    fn acquire(&mut self) {
        let mut s: Vec<Complex32> = std::mem::take(&mut self.scratch);
        s.clear();
        let n = ACQ_N as f32;
        s.extend(self.acq.iter().enumerate().map(|(k, v)| {
            let w = 0.5 - 0.5 * (2.0 * std::f32::consts::PI * k as f32 / n).cos();
            *v * *v * w
        }));
        self.acq.clear();
        self.fft.process(&mut s);
        // only within +-baud of 0 Hz (x2 for the square): the VFO is near the carrier
        let lim = ((2.0 * self.baud / self.fs * ACQ_N as f64) as usize).min(ACQ_N / 2 - 2);
        let mut best = (0usize, 0f32);
        let mut sum = 0f32;
        let mut cnt = 0usize;
        for k in (0..=lim).chain(ACQ_N - lim..ACQ_N) {
            let p = s[k].norm_sqr();
            sum += p;
            cnt += 1;
            if p > best.1 {
                best = (k, p);
            }
        }
        // interpolate the peak (parabola on the three bins)
        let k = best.0;
        let pm = s[(k + ACQ_N - 1) % ACQ_N].norm_sqr().sqrt();
        let p0 = best.1.sqrt();
        let pp = s[(k + 1) % ACQ_N].norm_sqr().sqrt();
        let d = if 2.0 * p0 - pm - pp > 0.0 { 0.5 * (pp - pm) / (2.0 * p0 - pm - pp) } else { 0.0 };
        let kk = if k > ACQ_N / 2 { k as f64 - ACQ_N as f64 } else { k as f64 } + d as f64;
        let mean = (sum - best.1) / (cnt.max(2) - 1) as f32;
        let snr = 10.0 * (best.1 / mean.max(1e-30)).log10();
        self.scratch = s;
        self.acq_db = snr;
        if snr < self.set.acq_db as f32 {
            self.since_seen = self.since_seen.saturating_add(ACQ_N as u64);
            return;
        }
        self.since_seen = 0;
        let off = kk * self.fs / ACQ_N as f64 / 2.0;
        let fine = self.fr as f64 * self.fs / (2.0 * std::f64::consts::PI);
        self.carrier_hz = self.coarse_hz + off;
        // the Costas loop is off by more than it can pull in: hand it the estimate
        if (off - fine).abs() > self.set.jump * self.baud {
            self.coarse_hz += off;
            self.nco.set(self.coarse_hz, self.fs);
            self.fr = 0.0;
        }
    }

    #[inline]
    fn sample(&mut self, v: Complex32) {
        // AGC to unit power
        let p = v.norm_sqr();
        self.agc += (p - self.agc) * (1.0 / (self.sps as f32 * self.set.agc as f32));
        let v = v / self.agc.max(1e-20).sqrt();
        // Costas
        let (sn, cs) = self.ph.sin_cos();
        let y = Complex32::new(v.re * cs + v.im * sn, v.im * cs - v.re * sn);
        let e = (y.re.signum() * y.im).clamp(-1.0, 1.0);
        self.fr += self.kb * e;
        let fmax = (2.0 * std::f64::consts::PI * 0.1 * self.baud / self.fs) as f32;
        self.fr = self.fr.clamp(-fmax, fmax);
        self.ph += self.fr + self.ka * e;
        if self.ph > std::f32::consts::PI {
            self.ph -= 2.0 * std::f32::consts::PI;
        } else if self.ph < -std::f32::consts::PI {
            self.ph += 2.0 * std::f32::consts::PI;
        }
        // Gardner: strobes every half symbol
        let x = y.re;
        let step = 2.0 / self.sps;
        let before = self.t;
        self.t += step;
        if self.t >= 1.0 {
            self.t -= 1.0;
            // the strobe fell between the previous sample and this one
            let frac = ((1.0 - before) / step).clamp(0.0, 1.0) as f32;
            let s = self.prev_x + (x - self.prev_x) * frac;
            if self.half {
                self.mid = s;
            } else {
                let err = (s - self.prev_on) * self.mid;
                self.prev_on = s;
                self.syms.push(s);
                // timing loop: move the strobe phase
                self.tg = self.tgain * err.clamp(-2.0, 2.0) as f64;
                self.t += self.tg * step;
            }
            self.half = !self.half;
        }
        self.prev_x = x;
    }
}

/// How the bits are framed
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BpskFraming {
    /// AX.25 / HDLC, NRZI, G3RUH scrambler (CRIMSON-1 and most amateur BPSK)
    G3ruhHdlc,
    /// CCSDS concatenated (ASRTU-1: differential, conventional basis)
    Concat(ConcatParams),
}

impl BpskFraming {
    pub fn name(&self) -> &'static str {
        match self {
            BpskFraming::G3ruhHdlc => "AX.25 G3RUH",
            BpskFraming::Concat(_) => "CCSDS concatenated",
        }
    }

    /// Settings key: "G3RUH", "CCSDS-DIFF" (differential, conventional-basis RS: ASRTU-1),
    /// "CCSDS" (dual-basis RS, no differential coding: the CCSDS standard)
    pub fn key(&self) -> &'static str {
        match self {
            BpskFraming::G3ruhHdlc => "G3RUH",
            BpskFraming::Concat(p) if p.differential => "CCSDS-DIFF",
            BpskFraming::Concat(_) => "CCSDS",
        }
    }

    pub fn parse(s: &str) -> Option<BpskFraming> {
        use crate::ccsds::ConvCode;
        match s.to_uppercase().as_str() {
            "G3RUH" | "AX.25" | "AX25" => Some(BpskFraming::G3ruhHdlc),
            "CCSDS-DIFF" | "ASRTU" => Some(BpskFraming::Concat(ConcatParams {
                code: ConvCode::Ccsds,
                differential: true,
                dual_basis: false,
                ..Default::default()
            })),
            "CCSDS" => Some(BpskFraming::Concat(ConcatParams::default())),
            _ => None,
        }
    }
}

/// One frame from the BPSK decoder
#[derive(Debug, Clone, PartialEq)]
pub struct BpskFrame {
    pub data: Vec<u8>,
    pub ax25: Option<Ax25Frame>,
    /// Reed-Solomon corrected bytes (CCSDS framing)
    pub corrected: usize,
}

/// One demodulator with its deframer
struct Branch {
    demod: BpskDemod,
    hdlc: Option<G3ruhDecoder>,
    concat: Option<ConcatDeframer>,
    bad: u64,
}

impl Branch {
    fn new(fs: f64, baud: f64, framing: BpskFraming, set: Loops) -> Self {
        let (hdlc, concat) = match framing {
            BpskFraming::G3ruhHdlc => (Some(G3ruhDecoder::with_params(baud * 4.0, baud, 0.55, 0.1)), None),
            BpskFraming::Concat(p) => (None, Some(ConcatDeframer::new(p))),
        };
        Branch { demod: BpskDemod::with(fs, baud, set), hdlc, concat, bad: 0 }
    }

    /// Frames in `x`; None = end of the recording: the Viterbi decoder gives out what it still holds
    fn process(&mut self, x: Option<&[Complex32]>) -> Vec<BpskFrame> {
        let mut out = Vec::new();
        self.demod.syms.clear();
        if let Some(x) = x {
            self.demod.process(x);
        }
        if let Some(h) = self.hdlc.as_mut() {
            for &s in &self.demod.syms {
                h.push_line_bit((s > 0.0) as u8);
            }
            out.extend(h.frames.drain(..).map(|f| BpskFrame { data: f.data, ax25: f.ax25, corrected: 0 }));
            self.bad = h.bad_crc;
        }
        if let Some(c) = self.concat.as_mut() {
            c.push(&self.demod.syms);
            if x.is_none() {
                c.flush();
            }
            out.extend(c.frames.drain(..).map(|f| BpskFrame { data: f.data, ax25: None, corrected: f.corrected }));
            self.bad = c.bad;
        }
        out
    }
}

/// Two demodulators side by side: one locks quickly, the other holds weak signals. A frame that both
/// get counts once.
pub struct BpskDecoder {
    branches: [Branch; 2],
    framing: BpskFraming,
    pub frames: VecDeque<BpskFrame>,
    pub count: u64,
    pub bad: u64,
    fs_in: f64,
    /// Samples so far; (sample, branch, data) of the last frames
    at: u64,
    recent: VecDeque<(u64, usize, Vec<u8>)>,
}

impl BpskDecoder {
    pub fn new(fs: f64, baud: f64, framing: BpskFraming) -> Self {
        BpskDecoder {
            branches: [QUICK, weak()].map(|l| Branch::new(fs, baud, framing, l)),
            framing,
            frames: VecDeque::new(),
            count: 0,
            bad: 0,
            fs_in: fs,
            at: 0,
            recent: VecDeque::new(),
        }
    }

    pub fn rate(&self) -> f64 {
        self.fs_in
    }

    pub fn baud(&self) -> f64 {
        self.demod().baud
    }

    pub fn framing(&self) -> BpskFraming {
        self.framing
    }

    /// The demodulator that saw the carrier last (for the display)
    pub fn demod(&self) -> &BpskDemod {
        let [a, b] = &self.branches;
        if b.demod.since_seen < a.demod.since_seen { &b.demod } else { &a.demod }
    }

    /// End of a recording: let the Viterbi decoder give out what it still holds
    pub fn flush(&mut self) {
        self.run(None);
    }

    pub fn process_iq(&mut self, x: &[Complex32]) {
        // in short pieces, so that the same frame of both comes at nearly the same time
        for c in x.chunks((0.1 * self.fs_in) as usize + 1) {
            self.at += c.len() as u64;
            self.run(Some(c));
        }
    }

    fn run(&mut self, x: Option<&[Complex32]>) {
        let near = (400.0 / self.baud() * self.fs_in).max(0.3 * self.fs_in) as u64;
        while self.recent.front().is_some_and(|r| r.0 + near < self.at) {
            self.recent.pop_front();
        }
        for (k, b) in self.branches.iter_mut().enumerate() {
            for f in b.process(x) {
                // the other one had it: the same frame, not one sent again
                if let Some(p) = self.recent.iter().position(|r| r.1 != k && r.2 == f.data) {
                    self.recent.remove(p);
                    continue;
                }
                self.recent.push_back((self.at, k, f.data.clone()));
                self.count += 1;
                self.frames.push_back(f);
            }
        }
        self.bad = self.branches.iter().map(|b| b.bad).min().unwrap_or(0);
        while self.frames.len() > 100 {
            self.frames.pop_front();
        }
    }
}

/// Baseband BPSK IQ of a bit stream (for tests and simulators): rectangular-ish pulses
/// smoothed by a short raised-cosine, carrier offset `df` Hz, at `fs`.
pub fn bpsk_iq(bits: &[u8], fs: f64, baud: f64, df: f64, phase: f64) -> Vec<Complex32> {
    let sps = fs / baud;
    let n = (bits.len() as f64 * sps) as usize;
    let mut out = Vec::with_capacity(n);
    for k in 0..n {
        let t = k as f64 / sps;
        let i = t as usize;
        let a = if bits[i.min(bits.len() - 1)] == 1 { 1.0 } else { -1.0 };
        // half-cosine transition into the next symbol over the last 30 % of the bit
        let fpart = t - i as f64;
        let nb = if i + 1 < bits.len() && bits[i + 1] == 1 { 1.0 } else { -1.0 };
        let v = if fpart > 0.7 {
            let w = 0.5 - 0.5 * (std::f64::consts::PI * (fpart - 0.7) / 0.6).cos();
            a * (1.0 - w) + nb * w
        } else {
            a
        };
        let ph = phase + 2.0 * std::f64::consts::PI * df * k as f64 / fs;
        out.push(Complex32::new((v * ph.cos()) as f32, (v * ph.sin()) as f32));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ccsds::ConvCode;

    fn noise(x: &mut [Complex32], sigma: f32, seed: u32) {
        let mut s = seed;
        let mut u = || {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (s >> 8) as f32 / (1u32 << 24) as f32
        };
        for v in x.iter_mut() {
            // Box-Muller
            let (a, b) = (u().max(1e-7), u());
            let r = (-2.0 * a.ln()).sqrt() * sigma;
            let t = 2.0 * std::f32::consts::PI * b;
            *v += Complex32::new(r * t.cos(), r * t.sin());
        }
    }

    #[test]
    fn crimson_style_ax25_over_bpsk() {
        // UI frame 9V1CRM>CQ, as CRIMSON-1 sends
        let mut raw = Vec::new();
        for (c, last) in [("CQ    ", false), ("9V1CRM", true)] {
            raw.extend(c.bytes().map(|b| b << 1));
            raw.push(if last { 0x61 } else { 0xe0 });
        }
        raw.extend([0x03, 0xf0]);
        raw.extend((0..120u32).map(|i| (i * 13 + 1) as u8));
        let bits = crate::fsk9600::g3ruh_bits(&raw, 40, 4);
        let fs = 48_000.0;
        for (df, ph) in [(700.0, 0.3), (-1300.0, 2.0)] {
            let mut iq = vec![Complex32::new(0.0, 0.0); 4800];
            iq.extend(bpsk_iq(&bits, fs, 2400.0, df, ph));
            iq.extend(vec![Complex32::new(0.0, 0.0); 4800]);
            noise(&mut iq, 0.35, 7);
            let mut d = BpskDecoder::new(fs, 2400.0, BpskFraming::G3ruhHdlc);
            for c in iq.chunks(1000) {
                d.process_iq(c);
            }
            // the whole recording in one call gives the same (the frequency correction once)
            let mut w = BpskDecoder::new(fs, 2400.0, BpskFraming::G3ruhHdlc);
            w.process_iq(&iq);
            assert_eq!(w.frames.len(), 1, "one block, df {df}");
            assert_eq!(d.frames.len(), 1, "df {df}");
            assert_eq!(d.frames[0].data, raw);
            assert_eq!(d.frames[0].ax25.as_ref().unwrap().src, "9V1CRM");
        }
    }

    #[test]
    fn ccsds_concatenated_over_bpsk() {
        let p = ConcatParams { code: ConvCode::Ccsds, differential: true, dual_basis: false, frame_size: 223, scrambler: true };
        let frame: Vec<u8> = (0..223u32).map(|i| (i * 31 + 7) as u8).collect();
        let sy = ConcatDeframer::encode(p, &frame, 400);
        let fs = 64_000.0;
        let mut iq = bpsk_iq(&sy, fs, 9600.0, -1400.0, 1.0);
        noise(&mut iq, 0.45, 3);
        let mut d = BpskDecoder::new(fs, 9600.0, BpskFraming::Concat(p));
        for c in iq.chunks(4096) {
            d.process_iq(c);
        }
        d.flush();
        assert_eq!(d.frames.len(), 1, "bad {}", d.bad);
        assert_eq!(d.frames[0].data, frame);
    }
}

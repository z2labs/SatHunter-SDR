//! 9600 bd G3RUH FSK (the usual "FSK 9k6 AX.25" of cubesats and the 9k6 packet network).
//!
//! On air: AX.25 / HDLC frames, NRZI-coded, scrambled with 1 + x^12 + x^17 (G3RUH), sent as
//! filtered NRZ that frequency-modulates the carrier (about +-3 kHz). Here: the FM
//! discriminator's output (not the audio: its low-pass is too narrow) -> low-pass at about 0.6 x
//! the bit rate -> slow DC tracking (the carrier offset) -> bit clock from the zero crossings ->
//! slicer -> descrambler -> NRZI -> HDLC -> CRC-16 -> AX.25 parse. Frames whose CRC is right but
//! that are not AX.25 (AX.100, CSP over HDLC) are kept raw.

use crate::afsk::{crc16, Ax25Frame};
use crate::filter::{lowpass, Fir};
use crate::tune::tune;
use std::collections::VecDeque;

pub const BAUD: f64 = 9600.0;

/// Carrier-offset tracking time in bits for the bursty framings (AX100 ASM)
const DC_FAST_BITS: f64 = 64.0;

/// Frequency estimates per burst in the burst-mode receiver
const PASSES: usize = 3;
/// Blocks (ms) the noise floor is first measured over
const WARM: u32 = 60;

/// Offsets (in bit rates) each burst is demodulated at, around its measured centre
const TRIES: [f64; 7] = [0.0, -0.02, 0.02, -0.04, 0.04, -0.06, 0.06];

/// One received HDLC frame with a good CRC.
#[derive(Debug, Clone, PartialEq)]
pub struct RawFrame {
    pub data: Vec<u8>,
    /// Parsed when it is AX.25
    pub ax25: Option<Ax25Frame>,
    /// Bits repaired with the help of the CRC (sequence detector): such a frame is probably right
    pub fixed: u8,
}

pub struct G3ruhDecoder {
    fs: f64,
    lp: Fir,
    buf: Vec<f32>,
    dc: f32,
    dc_k: f32,
    // bit clock
    pll: f64,
    step: f64,
    pll_gain: f64,
    prev: f32,
    // descrambler, NRZI
    sreg: u32,
    last: u8,
    // HDLC
    ones: u32,
    shift: u8,
    nbits: u32,
    frame: Vec<u8>,
    in_frame: bool,
    pub frames: VecDeque<RawFrame>,
    pub count: u64,
    pub bad_crc: u64,
    /// A second detector with other filter / clock settings, frames merged (same bytes within
    /// 1 s = one frame): the phone's wide discriminator wants a narrow low-pass, some stations'
    /// pre-filtered SatNOGS audio a wider one with a slow clock
    alt: Option<Box<G3ruhDecoder>>,
    seen: VecDeque<(u64, Vec<u8>)>,
    samples: u64,
    reported: u64,
    /// AX100 "ASM + Golay" framing instead of G3RUH HDLC (FORESAIL-1p)
    asm: Option<crate::ccsds::AsmGolayDeframer>,
    /// Geoscan 9k6 CC1125 framing (sync 0x930B51DE, PN9, CRC-16)
    geo: Option<crate::geoscan::GeoscanDeframer>,
    /// Hors 1 38k4: soft symbols into a Viterbi decoder, ASM, CRC-16/ARC
    hors: Option<crate::geoscan::Hors38k4Deframer>,
    /// mean |sample| at the decisions (scales the soft symbols)
    amp: f32,
}

impl G3ruhDecoder {
    /// `fs`: rate of the discriminator samples (at least 4 per bit, 48 kHz is fine).
    pub fn new(fs: f64) -> Self {
        Self::with_rate(fs, BAUD)
    }

    pub fn with_rate(fs: f64, baud: f64) -> Self {
        // tuned on the phone's own discriminator (lab /fm recordings, 2026-11-07) and on SatNOGS
        // audio (testdata/satnogs): low-pass 0.55 x baud, clock gain 0.1; plus 0.7 / 0.05
        let mut d = Self::with_params(fs, baud, tune!("g_lp1", 0.6), tune!("g_pll1", 0.1));
        d.alt = Some(Box::new(Self::with_params(fs, baud, tune!("g_lp2", 0.7), tune!("g_pll2", 0.025))));
        d
    }

    /// GomSpace AX100 / U482C "ASM + Golay" framing (sync 0x1ACFFC1D, Golay length, CCSDS
    /// scrambler, RS(255,223)) on the same FSK / GMSK bit recovery: FORESAIL-1p. Frames come
    /// out RS-corrected, without the parity, as `RawFrame`s with no AX.25.
    pub fn ax100_asm(fs: f64, baud: f64) -> Self {
        // short bursts near the noise floor (FORESAIL-1p recording, 2026-12-25): a slow clock
        // loop does best, and a carrier-offset tracker that settles within the burst
        let mut d = Self::with_params(fs, baud, 0.6, 0.02);
        d.asm = Some(crate::ccsds::AsmGolayDeframer::new());
        d.dc_k = (DC_FAST_BITS * baud.recip() * fs).recip() as f32;
        let mut alt = Self::with_params(fs, baud, 0.7, 0.02);
        alt.asm = Some(crate::ccsds::AsmGolayDeframer::new());
        alt.dc_k = d.dc_k;
        d.alt = Some(Box::new(alt));
        d
    }

    /// The Geoscan 9k6 framing (CC1125 packets: GEOSCAN-EDELVEIS, Geoscan-1 .. -6, TUSUR-GO ...)
    /// on the usual G3RUH-style bit recovery (bursts: the fast carrier tracker)
    pub fn geoscan(fs: f64, baud: f64) -> Self {
        let mut d = Self::with_params(fs, baud, 0.6, 0.05);
        d.geo = Some(crate::geoscan::GeoscanDeframer::new());
        d.dc_k = (DC_FAST_BITS * baud.recip() * fs).recip() as f32;
        let mut alt = Self::with_params(fs, baud, 0.75, 0.02);
        alt.geo = Some(crate::geoscan::GeoscanDeframer::new());
        alt.dc_k = d.dc_k;
        d.alt = Some(Box::new(alt));
        d
    }

    /// Hors 1's 38k4 framing (convolutional code, ASM, CRC-16/ARC): soft decisions into a
    /// Viterbi decoder. `fs` at least ~4 samples per bit (the burst receiver interpolates).
    pub fn hors38k4(fs: f64, baud: f64) -> Self {
        // tuned on the 2026-12-25 recording: +-10 kHz deviation, a filter just over the bit
        // rate and a slow clock loop
        let mut d = Self::with_params(fs, baud, tune!("h_lp1", 0.7), tune!("h_pll1", 0.03));
        d.hors = Some(crate::geoscan::Hors38k4Deframer::new());
        d.dc_k = (DC_FAST_BITS * baud.recip() * fs).recip() as f32;
        let mut alt = Self::with_params(fs, baud, tune!("h_lp2", 0.55), tune!("h_pll2", 0.03));
        alt.hors = Some(crate::geoscan::Hors38k4Deframer::new());
        alt.dc_k = d.dc_k;
        d.alt = Some(Box::new(alt));
        d
    }

    /// The framing's name for labels: "AX.25", "AX100", "Geoscan", "Hors 38k4"
    pub fn framing(&self) -> &'static str {
        if self.asm.is_some() {
            "AX100"
        } else if self.geo.is_some() {
            "Geoscan"
        } else if self.hors.is_some() {
            "Hors 38k4"
        } else {
            "AX.25"
        }
    }

    /// The same detector with the AX100 ASM + Golay framing
    pub fn into_ax100(mut self) -> Self {
        self.asm = Some(crate::ccsds::AsmGolayDeframer::new());
        if let Some(a) = self.alt.take() {
            self.alt = Some(Box::new(a.into_ax100()));
        }
        self
    }

    /// True for the AX100 ASM + Golay framing
    pub fn is_asm(&self) -> bool {
        self.asm.is_some()
    }

    /// `lp`: low-pass cut-off as a fraction of the bit rate; `pll_gain`: clock correction per crossing.
    pub fn with_params(fs: f64, baud: f64, lp: f64, pll_gain: f64) -> Self {
        G3ruhDecoder {
            fs,
            lp: Fir::new(lowpass(lp * baud, 0.4 * baud, fs)),
            buf: Vec::new(),
            dc: 0.0,
            // carrier offset: tracked over about 200 ms (the scrambled stream has no DC)
            dc_k: (1.0 / (0.2 * fs)) as f32,
            pll: 0.0,
            step: baud / fs,
            pll_gain,
            prev: 0.0,
            sreg: 0,
            last: 0,
            ones: 0,
            shift: 0,
            nbits: 0,
            frame: Vec::new(),
            in_frame: false,
            frames: VecDeque::new(),
            count: 0,
            bad_crc: 0,
            alt: None,
            seen: VecDeque::new(),
            samples: 0,
            reported: 0,
            asm: None,
            geo: None,
            hors: None,
            amp: 0.0,
        }
    }

    pub fn rate(&self) -> f64 {
        self.fs
    }

    /// Bit rate the decoder was built for
    pub fn baud(&self) -> f64 {
        self.step * self.fs
    }

    /// Discriminator samples (any scale: the sign decides).
    pub fn process(&mut self, disc: &[f32]) {
        let before = self.frames.len();
        self.run(disc);
        self.samples += disc.len() as u64;
        let Some(mut alt) = self.alt.take() else { return };
        alt.run(disc);
        // merge: each frame once
        let now = self.samples;
        let win = self.fs as u64;
        while self.seen.front().is_some_and(|(t, _)| now.saturating_sub(*t) > win) {
            self.seen.pop_front();
        }
        let mine: Vec<RawFrame> = self.frames.drain(before.min(self.frames.len())..).collect();
        let other: Vec<RawFrame> = alt.frames.drain(..).collect();
        self.alt = Some(alt);
        let mut added = 0u64;
        for f in mine.into_iter().chain(other) {
            if self.seen.iter().any(|(_, d)| *d == f.data) {
                continue;
            }
            self.seen.push_back((now, f.data.clone()));
            self.frames.push_back(f);
            added += 1;
        }
        self.reported += added;
        self.count = self.reported;
        while self.frames.len() > 100 {
            self.frames.pop_front();
        }
    }

    fn run(&mut self, disc: &[f32]) {
        self.buf.clear();
        self.lp.process(disc, &mut self.buf);
        let buf = std::mem::take(&mut self.buf);
        for &v in &buf {
            self.dc += (v - self.dc) * self.dc_k;
            let y = v - self.dc;
            // zero crossing: pull the clock so the decision falls in the middle of the bit
            if (y > 0.0) != (self.prev > 0.0) {
                // where the crossing was, as a fraction of a sample back
                let frac = (y / (y - self.prev)).clamp(0.0, 1.0) as f64;
                let ph = self.pll - frac * self.step; // clock phase at the crossing
                let err = if ph > 0.5 { ph - 1.0 } else { ph };
                self.pll -= self.pll_gain * err;
            }
            self.prev = y;
            self.pll += self.step;
            if self.pll >= 0.5 && self.pll - self.step < 0.5 {
                self.decide(y);
            }
            if self.pll >= 1.0 {
                self.pll -= 1.0;
            }
        }
        self.buf = buf;
    }

    /// One line bit (after the slicer) from another demodulator (BPSK): descrambler, NRZI,
    /// HDLC, CRC as for the FSK bits. Frames land in `frames`.
    pub fn push_line_bit(&mut self, line: u8) {
        self.bit(line);
    }

    /// One decision: soft into the Viterbi framing, hard bits into the others
    fn decide(&mut self, y: f32) {
        if self.hors.is_some() {
            self.amp += (y.abs() - self.amp) * 0.01;
            let v = if self.amp > 0.0 { (y / self.amp).clamp(-3.0, 3.0) } else { 0.0 };
            let h = self.hors.as_mut().unwrap();
            h.push(&[v]);
            self.bad_crc = h.bad;
            while let Some(f) = h.frames.pop_front() {
                self.count += 1;
                self.frames.push_back(f);
            }
            while self.alt.is_none() && self.frames.len() > 100 {
                self.frames.pop_front();
            }
            return;
        }
        self.bit((y > 0.0) as u8);
    }

    fn bit(&mut self, line: u8) {
        if let Some(g) = self.geo.as_mut() {
            g.push_bit(line);
            self.bad_crc = g.bad;
            while let Some(f) = g.frames.pop_front() {
                self.count += 1;
                self.frames.push_back(f);
                while self.alt.is_none() && self.frames.len() > 100 {
                    self.frames.pop_front();
                }
            }
            return;
        }
        if let Some(a) = self.asm.as_mut() {
            a.push_bit(line);
            self.bad_crc = a.bad;
            while let Some(f) = a.frames.pop_front() {
                self.count += 1;
                self.frames.push_back(RawFrame { data: f.data, ax25: None, fixed: 0 });
                while self.alt.is_none() && self.frames.len() > 100 {
                    self.frames.pop_front();
                }
            }
            return;
        }
        // descramble: d = s ^ s[-12] ^ s[-17]
        let d = line ^ ((self.sreg >> 11) & 1) as u8 ^ ((self.sreg >> 16) & 1) as u8;
        self.sreg = (self.sreg << 1) | line as u32;
        // NRZI: no change = 1
        let b = (d == self.last) as u8;
        self.last = d;
        self.hdlc(b);
    }

    fn hdlc(&mut self, b: u8) {
        if b == 1 {
            self.ones += 1;
            if self.ones > 6 {
                self.in_frame = false;
                self.frame.clear();
                return;
            }
            self.push(1);
        } else {
            if self.ones == 6 {
                self.flag();
                self.ones = 0;
                return;
            }
            if self.ones == 5 {
                self.ones = 0; // stuffed
                return;
            }
            self.ones = 0;
            self.push(0);
        }
    }

    fn push(&mut self, b: u8) {
        if !self.in_frame {
            return;
        }
        self.shift = (self.shift >> 1) | (b << 7);
        self.nbits += 1;
        if self.nbits == 8 {
            self.frame.push(self.shift);
            self.nbits = 0;
            if self.frame.len() > 1200 {
                self.in_frame = false;
                self.frame.clear();
            }
        }
    }

    fn flag(&mut self) {
        if self.in_frame && self.frame.len() >= 4 {
            let n = self.frame.len();
            let got = self.frame[n - 2] as u16 | (self.frame[n - 1] as u16) << 8;
            let body = &self.frame[..n - 2];
            if crc16(body) == got {
                self.count += 1;
                self.frames.push_back(RawFrame { data: body.to_vec(), ax25: Ax25Frame::parse(body), fixed: 0 });
                while self.alt.is_none() && self.frames.len() > 100 {
                    self.frames.pop_front();
                }
            } else if n >= 17 {
                self.bad_crc += 1;
            }
        }
        self.in_frame = true;
        self.frame.clear();
        self.nbits = 0;
        self.shift = 0;
    }
}

/// When a transmission begins and ends, and how it is cut out
#[derive(Debug, Clone, Copy)]
struct Gate {
    /// Low-pass around the burst, as a fraction of the bit rate
    cut: f64,
    /// Seconds kept from before the start; seconds of quiet that end it
    pre: f64,
    quiet: f64,
    /// Power over the floor: single 1 ms blocks (a packet begins), smoothed (the gate opens)
    strong: f32,
    loud: f32,
    /// Smoothing, per block
    level: f32,
    /// Step of the frequency tries
    step: f64,
}

impl Gate {
    fn new() -> Self {
        Gate { cut: tune!("b_cut", 0.625), pre: tune!("b_pre", 0.01), quiet: tune!("b_quiet", 0.02), strong: tune!("b_strong", 2.5) as f32, loud: tune!("b_loud", 1.6) as f32, level: tune!("b_level", 0.2) as f32, step: tune!("b_try", 1.0) }
    }

    /// Short 9k6 Geoscan packets close to each other (constants from tools/lab/evolve.py)
    fn geoscan() -> Self {
        Gate { cut: tune!("b_cut", 0.68), pre: tune!("b_pre", 0.0058), quiet: tune!("b_quiet", 0.0133), strong: tune!("b_strong", 2.94) as f32, loud: tune!("b_loud", 1.48) as f32, level: tune!("b_level", 0.117) as f32, step: tune!("b_try", 0.936) }
    }
}

/// Burst-mode FSK / GMSK receiver on channel IQ, for short bursts at an unknown offset
/// (FORESAIL-1p's AX100 frames: 0.1 - 0.3 s each, ~3 kHz off the predicted Doppler in the
/// 2026-12-25 recording). The receiver's NFM channel is much wider than the signal, and FM
/// below threshold loses the frames, so: a power gate finds each burst (with 10 ms before it),
/// buffers it, measures its frequency (discriminator mean through a filter about 1.25 x the
/// bit rate wide, twice, so the second pass is centred), then demodulates the buffer through
/// that filter centred on the burst. A loop that keeps retuning during the burst lost two of
/// three frames; this gets all three. Long transmissions are handled in 1 s pieces that overlap
/// by a frame's length. (Geoscan cubesats send up to 3 s at a time, 39 packets.)
pub struct FskIqDecoder {
    gate: Gate,
    fs: f64,
    baud: f64,
    cut: f64,
    /// samples before the burst kept
    pre: VecDeque<crate::Complex32>,
    pre_n: usize,
    burst: Vec<crate::Complex32>,
    in_burst: bool,
    quiet: usize,
    loud: u32,
    floor: f32,
    /// per 1 ms block, how much of the way to the signal's power the noise floor may rise in a burst
    rise: f32,
    blk_p: f64,
    blk_n: usize,
    /// block power smoothed over about 9 ms
    level: f32,
    /// blocks seen while the noise floor is first measured
    warm: u32,
    /// where in `burst` the power got well over the floor (packets' starts, when the gate opened
    /// early on noise or did not close between them), and the blocks in a row over / not over it
    strong: Vec<usize>,
    strong_n: u32,
    weak_n: u32,
    /// last burst's centre (Hz from the channel centre)
    freq: f64,
    /// how far from the channel centre a burst is searched for
    max_hz: f64,
    /// interpolation factor before the discriminator (fast rates at a low channel rate)
    up: usize,
    tmp: Vec<crate::Complex32>,
    filt: Vec<crate::Complex32>,
    disc: Vec<f32>,
    pub dec: G3ruhDecoder,
    pub bursts: u64,
    recent: VecDeque<Vec<u8>>,
    /// Frames, each once
    pub frames: VecDeque<RawFrame>,
    pub count: u64,
}

impl FskIqDecoder {
    /// Rate the bit detector runs at for channel IQ at `fs`: `fs` itself, or `fs` interpolated
    /// to at least 4 samples per bit (38k4 in a 100 kS/s channel)
    pub fn dec_rate(fs: f64, baud: f64) -> f64 {
        fs * Self::up_factor(fs, baud) as f64
    }

    fn up_factor(fs: f64, baud: f64) -> usize {
        ((4.0 * baud / fs).ceil() as usize).max(1)
    }

    /// Search range for the burst centre: +-5 kHz (Doppler prediction errors of a few kHz,
    /// FORESAIL-1p 2026-12-25: -3.3 kHz), more for fast rates
    pub fn search_hz(baud: f64) -> f64 {
        (0.6 * baud).max(5_000.0)
    }

    /// Channel width the receiver needs around the VFO: the search range both sides plus the
    /// signal (about 1.5 x the bit rate wide) with room for the channel filter's edge (the
    /// FORESAIL-1p bursts 3.3 kHz off decode 4 of 4 from 28 kHz up, 2 of 4 at 25 kHz)
    pub fn channel_bw(baud: f64) -> f64 {
        2.0 * Self::search_hz(baud) + 2.0 * baud + 2_000.0
    }

    /// The receiver with a bit detector `mk(rate, baud)` at the right rate
    pub fn build(fs: f64, baud: f64, mk: fn(f64, f64) -> G3ruhDecoder) -> Self {
        Self::new(fs, baud, mk(Self::dec_rate(fs, baud), baud))
    }

    /// `fs`: channel IQ rate; `dec` built for `dec_rate(fs, baud)` (or for `fs` when that is at
    /// least ~3 x the bit rate)
    pub fn new(fs: f64, baud: f64, dec: G3ruhDecoder) -> Self {
        let up = ((dec.rate() / fs).round() as usize).max(1);
        let gate = if dec.geo.is_some() { Gate::geoscan() } else { Gate::new() };
        FskIqDecoder {
            gate,
            fs,
            baud,
            cut: gate.cut * baud,
            pre: VecDeque::new(),
            pre_n: (gate.pre * fs) as usize,
            burst: Vec::new(),
            in_burst: false,
            quiet: 0,
            loud: 0,
            floor: f32::MAX,
            rise: 0.0,
            blk_p: 0.0,
            blk_n: 0,
            level: 0.0,
            warm: 0,
            strong: Vec::new(),
            strong_n: 0,
            weak_n: 100,
            freq: 0.0,
            max_hz: Self::search_hz(baud).min(0.45 * fs - 0.5 * baud).max(0.3 * baud),
            up,
            tmp: Vec::new(),
            filt: Vec::new(),
            disc: Vec::new(),
            dec,
            bursts: 0,
            recent: VecDeque::new(),
            frames: VecDeque::new(),
            count: 0,
        }
    }

    pub fn rate(&self) -> f64 {
        self.fs
    }

    pub fn baud(&self) -> f64 {
        self.baud
    }

    /// Centre of the last burst (Hz from the channel centre)
    pub fn offset_hz(&self) -> f64 {
        self.freq
    }

    pub fn process_iq(&mut self, x: &[crate::Complex32]) {
        let blk = ((self.fs * 1e-3) as usize).max(16);
        for &v in x {
            if self.in_burst {
                self.burst.push(v);
            } else {
                self.pre.push_back(v);
                if self.pre.len() > self.pre_n {
                    self.pre.pop_front();
                }
            }
            self.blk_p += v.norm_sqr() as f64;
            self.blk_n += 1;
            if self.blk_n < blk {
                continue;
            }
            // power per 1 ms block, against a noise floor that drops quickly, rises slowly
            let p = (self.blk_p / self.blk_n as f64) as f32;
            self.blk_p = 0.0;
            self.blk_n = 0;
            // the first floor: the mean of 50 ms, after the channel filter has filled
            if self.warm < WARM {
                self.warm += 1;
                if self.warm > WARM / 5 {
                    let k = (self.warm - WARM / 5) as f32;
                    self.floor = if k == 1.0 { p } else { self.floor + (p - self.floor) / k };
                    self.level = self.floor;
                }
                continue;
            }
            // The gate opens when the smoothed power (about 9 blocks) is about 1.6 x the floor: at 2.5, single
            // blocks, it missed FrontierSat transmissions that decode (3 - 4 dB over the floor of a
            // 33 kHz channel). Three single blocks in a row at 2.5 x: a packet begins.
            // smoothed: a single block of a 9k6 channel jitters by +-17 %, too much for a low threshold
            if p > self.gate.strong * self.floor {
                self.strong_n += 1;
            } else {
                self.weak_n = if self.strong_n >= 3 { 1 } else { self.weak_n + self.strong_n + 1 };
                self.strong_n = 0;
            }
            self.level += (p - self.level) * self.gate.level;
            let p = self.level;
            let loud = p > self.gate.loud * self.floor;
            // (Upwards in a burst only when a piece of it held no frame: a floor caught too low at the
            // start recovers, and a carrier does not keep the receiver busy for good. It must not
            // rise otherwise: at 7 dB it closed the gate after 0.5 s, in the middle of a transmission.)
            self.floor += (p - self.floor) * if loud { if self.in_burst { self.rise } else { 0.0005 } } else if p < self.floor { 0.05 } else { 0.002 };
            self.loud = if loud { self.loud + 1 } else { 0 };
            if !self.in_burst && self.loud >= 3 {
                self.in_burst = true;
                self.quiet = 0;
                self.rise = 0.0;
                self.burst.clear();
                self.burst.extend(self.pre.drain(..));
                self.strong.clear();
            } else if self.in_burst {
                // a packet starts: three strong blocks after 20 ms without
                if self.strong_n == 3 && self.weak_n >= 20 && self.strong.len() < 8 {
                    self.strong.push(self.burst.len().saturating_sub(3 * blk + self.pre_n));
                }
                self.quiet = if loud { 0 } else { self.quiet + blk };
                let end = self.quiet as f64 > self.gate.quiet * self.fs;
                if end || self.burst.len() as f64 > self.fs {
                    let n = self.count;
                    self.run_burst(end);
                    self.rise = if self.count > n { 0.0 } else { 0.0001 };
                    if end {
                        self.in_burst = false;
                    }
                }
            }
        }
    }

    /// Discriminator of `x` shifted by `hz` through the narrow filter (into self.disc, at the
    /// detector's rate). Returns the power-weighted mean frequency (Hz).
    fn demod(&mut self, hz: f64, from: usize) -> f64 {
        let mut nco = crate::Nco::new(hz, self.fs);
        self.tmp.clear();
        self.tmp.extend_from_slice(&self.burst[from..]);
        nco.mix(&mut self.tmp);
        let up = self.up;
        let fsd = self.fs * up as f64;
        if up > 1 {
            // zero-stuffing; the low-pass below is the interpolation filter
            let x = std::mem::take(&mut self.tmp);
            self.tmp.reserve(x.len() * up);
            for v in &x {
                self.tmp.push(v * up as f32);
                for _ in 1..up {
                    self.tmp.push(crate::Complex32::new(0.0, 0.0));
                }
            }
        }
        let mut lp = crate::filter::FirDecim::new(lowpass(self.cut, 0.3 * self.baud, fsd), 1);
        self.filt.clear();
        lp.process(&self.tmp, &mut self.filt);
        self.disc.clear();
        let mut last = crate::Complex32::new(1.0, 0.0);
        let mut acc = 0f64;
        let mut w = 0f64;
        for v in &self.filt {
            let d = (v * last.conj()).arg();
            last = *v;
            self.disc.push(d);
            // weight by power: the burst, not the noise around it
            let p = v.norm_sqr() as f64;
            acc += d as f64 * p;
            w += p;
        }
        if w > 0.0 { acc / w * fsd / (2.0 * std::f64::consts::PI) } else { 0.0 }
    }

    /// Coarse centre of the burst from its spectrum: the frequency where a window as wide as
    /// the signal (1.2 x the bit rate) holds the most power, within +-max_hz. Works however far
    /// the burst is from where the narrow filter sits (the discriminator mean does not).
    fn coarse(&self) -> f64 {
        let res = self.baud / 32.0;
        let n = ((self.fs / res) as usize).next_power_of_two().clamp(64, 1 << 15);
        if self.burst.len() < n {
            return self.freq;
        }
        let fft = rustfft::FftPlanner::<f32>::new().plan_fft_forward(n);
        let win: Vec<f32> = (0..n).map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos()).collect();
        let mut psd = vec![0f64; n];
        let mut buf = vec![crate::Complex32::new(0.0, 0.0); n];
        let mut k = 0;
        while k + n <= self.burst.len() {
            for i in 0..n {
                buf[i] = self.burst[k + i] * win[i];
            }
            fft.process(&mut buf);
            for i in 0..n {
                psd[i] += buf[i].norm_sqr() as f64;
            }
            k += n / 2;
        }
        let bin = self.fs / n as f64;
        let half = ((0.6 * self.baud / bin).round() as i64).max(1);
        let lim = (self.max_hz / bin).round() as i64;
        let at = |j: i64| psd[j.rem_euclid(n as i64) as usize];
        // sliding window sum over [c - half, c + half]
        let mut sum: f64 = (-lim - half..=-lim + half).map(at).sum();
        let (mut best, mut best_c) = (sum, -lim);
        for c in -lim + 1..=lim {
            sum += at(c + half) - at(c - half - 1);
            if sum > best {
                best = sum;
                best_c = c;
            }
        }
        best_c as f64 * bin
    }

    fn run_burst(&mut self, end: bool) {
        if self.burst.len() < self.pre_n * 2 {
            self.burst.clear();
            return;
        }
        self.bursts += 1;
        let late: Vec<usize> = self.strong.drain(..).filter(|&at| at as f64 > 0.005 * self.fs && at < self.burst.len()).collect();
        // frequency: the spectrum's estimate, then passes through the narrow filter, each
        // better centred
        let mut f = self.coarse();
        for _ in 0..PASSES {
            let m = self.demod(f, 0);
            f = (f + m).clamp(-self.max_hz, self.max_hz);
        }
        self.freq = f;
        let fsd = self.fs * self.up as f64;
        // demodulate at the estimate and either side of it (the estimate is a few hundred Hz
        // off on weak bursts); a frame is kept once
        for df in TRIES {
            self.demod(f + df * self.gate.step * self.baud, 0);
            let disc = std::mem::take(&mut self.disc);
            self.dec.process(&disc);
            // a gap of silence between pieces, so frames do not run into each other (and a
            // Viterbi decoder gives out the bits it holds back: 600 bits)
            self.disc = disc;
            self.disc.clear();
            self.disc.resize((0.005 * fsd).max(600.0 / self.baud * fsd) as usize, 0.0);
            let gap = std::mem::take(&mut self.disc);
            self.dec.process(&gap);
            self.disc = gap;
            for fr in self.dec.frames.drain(..) {
                if self.recent.contains(&fr.data) {
                    continue;
                }
                self.recent.push_back(fr.data.clone());
                if self.recent.len() > 32 {
                    self.recent.pop_front();
                }
                self.count += 1;
                self.frames.push_back(fr);
            }
        }
        // Geoscan packets: the sequence detector finds the weak ones the discriminator loses
        if self.dec.geo.is_some() {
            // (the detector looks for the preamble at the beginning: again from where packets seem
            // to start later on)
            let mut found = crate::geoscan::detect_9k6(&self.burst, self.fs, self.baud, f, self.max_hz);
            for &at in &late {
                found.extend(crate::geoscan::detect_9k6(&self.burst[at..], self.fs, self.baud, f, self.max_hz));
            }
            for g in found {
                if self.recent.contains(&g.data) {
                    continue;
                }
                self.recent.push_back(g.data.clone());
                if self.recent.len() > 32 {
                    self.recent.pop_front();
                }
                self.count += 1;
                self.frames.push_back(RawFrame { data: g.data, ax25: None, fixed: g.fixed.min(255) as u8 });
            }
        }
        // AX100 frames likewise
        if self.dec.is_asm() {
            let mut found = crate::gfsk::decode_ax100(&self.burst, self.fs, self.baud, f, self.max_hz);
            for &at in &late {
                if !found.is_empty() {
                    break;
                }
                found = crate::gfsk::decode_ax100(&self.burst[at..], self.fs, self.baud, f, self.max_hz);
            }
            for data in found {
                if self.recent.contains(&data) {
                    continue;
                }
                self.recent.push_back(data.clone());
                if self.recent.len() > 32 {
                    self.recent.pop_front();
                }
                self.count += 1;
                self.frames.push_back(RawFrame { data, ax25: None, fixed: 0 });
            }
        }
        while self.frames.len() > 100 {
            self.frames.pop_front();
        }
        if end {
            self.burst.clear();
        } else {
            // a long transmission: the next piece begins with the end of this one, as long as a
            // frame (`recent` drops those found twice)
            let n = ((2500.0 / self.baud).min(0.3) * self.fs) as usize;
            let keep = self.burst.split_off(self.burst.len() - n.clamp(self.pre_n, self.burst.len() / 2));
            self.burst = keep;
        }
    }
}

/// G3RUH line bits of a transmission (HDLC + NRZI from `afsk::hdlc_nrzi_bits`, then scrambled).
/// For tests and the lab's generator.
pub fn g3ruh_bits(frame: &[u8], pre_flags: usize, post_flags: usize) -> Vec<u8> {
    let nrzi = crate::afsk::hdlc_nrzi_bits(frame, pre_flags, post_flags);
    let mut reg: u32 = 0;
    nrzi.iter()
        .map(|&d| {
            let s = d ^ ((reg >> 11) & 1) as u8 ^ ((reg >> 16) & 1) as u8;
            reg = (reg << 1) | s as u32;
            s
        })
        .collect()
}

/// Baseband for line bits at `fs`: NRZ +-1, raised-cosine shaped (roll-off 0.5, as the G3RUH
/// modem's transmit filter), ready to frequency-modulate.
pub fn g3ruh_baseband(bits: &[u8], fs: f64, baud: f64) -> Vec<f32> {
    let sps = fs / baud;
    let n = (bits.len() as f64 * sps).ceil() as usize;
    let span = 4.0; // bits each side
    let beta = 0.5;
    let mut out = vec![0.0f32; n];
    for (k, &b) in bits.iter().enumerate() {
        let a = if b == 1 { 1.0 } else { -1.0 };
        let c = (k as f64 + 0.5) * sps;
        let lo = ((c - span * sps).floor().max(0.0)) as usize;
        let hi = ((c + span * sps).ceil() as usize).min(n);
        for (i, o) in out.iter_mut().enumerate().take(hi).skip(lo) {
            let t = (i as f64 - c) / sps;
            let sinc = if t.abs() < 1e-9 { 1.0 } else { (std::f64::consts::PI * t).sin() / (std::f64::consts::PI * t) };
            let den = 1.0 - (2.0 * beta * t).powi(2);
            let rc = if den.abs() < 1e-6 { std::f64::consts::PI / 4.0 } else { (std::f64::consts::PI * beta * t).cos() / den };
            *o += (a * sinc * rc) as f32;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Complex32;

    fn fm_disc(bb: &[f32], fs: f64, dev: f64, cn0: f64, foff: f64, seed: u64) -> Vec<f32> {
        let mut s = seed;
        let mut u = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            ((s >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        };
        let sigma = (10f64.powf(-cn0 / 10.0) * fs / 2.0).sqrt();
        let mut ph = 0.0f64;
        let mut last = Complex32::new(1.0, 0.0);
        bb.iter()
            .map(|&x| {
                ph += 2.0 * std::f64::consts::PI * (dev * x as f64 + foff) / fs;
                let (u1, u2) = (u(), u());
                let r = (-2.0 * u1.ln()).sqrt() * sigma;
                let v = Complex32::new((ph.cos() + r * (2.0 * std::f64::consts::PI * u2).cos()) as f32, (ph.sin() + r * (2.0 * std::f64::consts::PI * u2).sin()) as f32);
                let d = (v * last.conj()).arg();
                last = v;
                d
            })
            .collect()
    }

    fn packets(n: usize) -> (Vec<Vec<u8>>, Vec<u8>) {
        let mut bits = Vec::new();
        let mut frames = Vec::new();
        for k in 0..n {
            let f = Ax25Frame::ui("HG0SAT", "CQ", &[], format!("telemetry {k:03} {}", "x".repeat(60)).as_bytes());
            bits.extend(g3ruh_bits(&f, 30, 4));
            frames.push(f);
        }
        (frames, bits)
    }

    #[test]
    fn clean_frames_come_back() {
        let fs = 48_000.0;
        let (frames, bits) = packets(5);
        let d = fm_disc(&g3ruh_baseband(&bits, fs, BAUD), fs, 3000.0, 80.0, 0.0, 1);
        let mut dec = G3ruhDecoder::new(fs);
        for c in d.chunks(960) {
            dec.process(c);
        }
        let got: Vec<Vec<u8>> = dec.frames.iter().map(|f| f.data.clone()).collect();
        assert_eq!(got, frames);
        assert!(dec.frames[0].ax25.as_ref().unwrap().src == "HG0SAT");
    }

    #[test]
    fn noise_offset_and_inversion() {
        let fs = 48_000.0;
        let (frames, bits) = packets(10);
        let bb = g3ruh_baseband(&bits, fs, BAUD);
        // 1.5 kHz carrier offset, inverted deviation (some radios), C/N0 62 dB-Hz
        let d = fm_disc(&bb, fs, -3000.0, 62.0, 1500.0, 7);
        let mut dec = G3ruhDecoder::new(fs);
        for c in d.chunks(777) {
            dec.process(c);
        }
        assert!(dec.frames.len() >= 9, "{} of {} frames", dec.frames.len(), frames.len());
    }

    #[test]
    fn other_bit_rates() {
        // SatNOGS lists 1200 / 2400 / 4800 bd G(M)SK downlinks too; 1000 bd is TRISAT-R's
        let fs = 48_000.0;
        for baud in [1000.0, 1200.0, 2400.0, 4800.0, 19_200.0] {
            let (frames, bits) = packets(5);
            let d = fm_disc(&g3ruh_baseband(&bits, fs, baud), fs, 0.6 * baud, 75.0, 0.0, 3);
            let mut dec = G3ruhDecoder::with_rate(fs, baud);
            assert!((dec.baud() - baud).abs() < 1e-6);
            for c in d.chunks(960) {
                dec.process(c);
            }
            let got: Vec<Vec<u8>> = dec.frames.iter().map(|f| f.data.clone()).collect();
            assert_eq!(got, frames, "{baud} bd");
        }
    }
}

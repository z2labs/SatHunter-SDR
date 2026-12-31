//! Mobitex-NX downlink of the TU Berlin satellites on 435.950 MHz: TECHNOSAT (DP0TBA), TUBIN
//! (DP0TBN), NANOFF (DP0NFA / DP0NFB), BEESAT-9 (DP0BEM) ...: 4800 Bd GMSK (a CMX909B modem),
//! listed by SatNOGS as "TUBiX20" / "Mobitex-NX".
//!
//! Framing after gr-satellites (Copyright 2020 Daniel Estevez, 2025 Fabian P. Schmidt, GPL-3.0:
//! components/deframers/mobitex_deframer.py, mobitex_to_datablocks.py, mobitex_fec.py,
//! tubix20_reframer.py, telemetry/tubix20.py) and
//! destevez.net/2016/09/some-notes-on-beesat-and-mobitex-nx:
//!
//! * a 1 is the lower frequency; bytes go MSB first (an inverted spectrum is not looked for: a
//!   carrier half the bit rate off looks the same to the detector)
//! * a 16-bit sync word 0x0EF0
//! * the header, 11 bytes: 2 control bytes, their FEC (4 bits each), a 6-character callsign, its
//!   CRC-16 (poly 0x1021, init 0, big-endian)
//! * 1 to 32 data blocks (control byte 0, low 5 bits, + 1) of 240 bits: PN9-scrambled (running on
//!   through the frame), 12 x 20 interleaved, 20 codewords of a (12, 8) code = 18 data bytes and
//!   their CRC-16/X.25 (big-endian)
//! * acknowledge frames (message type 0) are a header alone (seen from TECHNOSAT)
//!
//! What counts: a data frame needs a matching header (a known callsign + CRC within
//! `HEADER_ERRORS` bits, or an unknown one whose CRC is exact) and at least one block whose CRC is
//! right; each block says whether its CRC was. A header alone counts only when it is an
//! acknowledge without a single bit error.
//!
//! The receiver, feed-forward as the bursts are short: a one-bit differential detector (as in
//! usp.rs) at five carrier offsets side by side; several times per bit the sync word and the callsign
//! are matched with the offset taken out, so neither an AFC nor a clock has to settle first. The
//! best instant gives the carrier and the clock phase; the frame is then demodulated from its
//! header on at that frequency, with a Gardner clock and decision-directed offset tracking. The
//! (12, 8) code is decoded with soft decisions (all 256 words).

use crate::{Complex32, Nco};
use std::collections::VecDeque;

/// Sync word
pub const SYNC: u16 = 0x0EF0;
/// Bit errors allowed in the sync word (the header is checked right after it)
pub const SYNC_ERRORS: u32 = 2;
/// Bit errors allowed in callsign + CRC (64 bits) against a known callsign (gr-satellites: 12)
pub const HEADER_ERRORS: u32 = 12;
/// Callsigns looked for with bit errors; any other is taken when its CRC is exact
pub const CALLSIGNS: [&str; 5] = ["DP0TBA", "DP0TBN", "DP0NFA", "DP0NFB", "DP0BEM"];

const SYNC_BITS: usize = 16;
const HEADER_BITS: usize = 88;
const BLOCK_BITS: usize = 240;
/// Data bytes in a block
pub const BLOCK_LEN: usize = 18;

/// Satellite of a callsign
pub fn satellite(callsign: &str) -> Option<&'static str> {
    Some(match callsign {
        "DP0TBA" => "TECHNOSAT",
        "DP0TBN" => "TUBIN",
        "DP0NFA" => "NANOFF-A",
        "DP0NFB" => "NANOFF-B",
        "DP0BEM" => "BEESAT-9",
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------------------
// Codes

/// CRC of the callsign: poly 0x1021, init 0
pub fn callsign_crc(cs: &[u8]) -> u16 {
    cs.iter().fold(0u16, |mut c, &b| {
        c ^= (b as u16) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 { (c << 1) ^ 0x1021 } else { c << 1 };
        }
        c
    })
}

/// CRC of a data block: CRC-16/X.25
pub fn block_crc(d: &[u8]) -> u16 {
    !d.iter().fold(0xffffu16, |mut c, &b| {
        c ^= b as u16;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0x8408 } else { c >> 1 };
        }
        c
    })
}

/// 12-bit codeword (data in the upper 8 bits) of a byte
pub fn fec_encode(b: u8) -> u16 {
    const ROWS: [u8; 4] = [0b1110_1100, 0b1101_0011, 0b1011_1010, 0b0111_0101];
    ROWS.iter().fold(b as u16, |w, r| w << 1 | ((b & r).count_ones() & 1) as u16)
}

/// Most likely byte of 12 soft bits (+ for a 1, first the MSB)
fn fec_decode(soft: &[f32; 12]) -> u8 {
    let mut best = (f32::NEG_INFINITY, 0u8);
    for b in 0..=255u8 {
        let w = fec_encode(b);
        let m: f32 = soft.iter().enumerate().map(|(i, &s)| if (w >> (11 - i)) & 1 == 1 { s } else { -s }).sum();
        if m > best.0 {
            best = (m, b);
        }
    }
    best.1
}

/// The scrambler's bits (GNU Radio additive_scrambler_bb mask 0x22, seed 0x1ff, length 9)
struct Pn(u16);

impl Pn {
    fn new() -> Self {
        Pn(0x1ff)
    }
    fn next(&mut self) -> bool {
        let out = self.0 & 1 == 1;
        let fb = (self.0 & 0x22).count_ones() as u16 & 1;
        self.0 = self.0 >> 1 | fb << 9;
        out
    }
}

fn hard(soft: &[f32; 12]) -> u16 {
    soft.iter().fold(0u16, |w, &s| w << 1 | (s > 0.0) as u16)
}

/// One data block
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    /// The 18 bytes as received; only to be believed when `crc_ok`
    pub data: [u8; BLOCK_LEN],
    pub crc_ok: bool,
    /// Received bits that differ from the decoded codewords
    pub bit_errors: u32,
}

fn decode_block(soft: &[f32], pn: &mut Pn) -> Block {
    let mut d = [0.0f32; BLOCK_BITS];
    for (o, &s) in d.iter_mut().zip(soft) {
        *o = if pn.next() { -s } else { s };
    }
    let mut bytes = [0u8; 20];
    let mut bit_errors = 0;
    for (k, b) in bytes.iter_mut().enumerate() {
        let mut cw = [0.0f32; 12];
        for (j, c) in cw.iter_mut().enumerate() {
            *c = d[j * 20 + k];
        }
        *b = fec_decode(&cw);
        bit_errors += (hard(&cw) ^ fec_encode(*b)).count_ones();
    }
    let mut data = [0u8; BLOCK_LEN];
    data.copy_from_slice(&bytes[..BLOCK_LEN]);
    let crc_ok = block_crc(&data) == u16::from_be_bytes([bytes[18], bytes[19]]);
    Block { data, crc_ok, bit_errors }
}

/// Line bits of one frame: sync, header, data blocks. For tests and the lab's generator.
pub fn frame_bits(control: [u8; 2], callsign: &[u8; 6], blocks: &[[u8; BLOCK_LEN]]) -> Vec<u8> {
    let mut head = SYNC.to_be_bytes().to_vec();
    head.extend(control);
    head.push((fec_encode(control[0]) as u8) << 4 | (fec_encode(control[1]) as u8 & 15));
    head.extend(callsign);
    head.extend(callsign_crc(callsign).to_be_bytes());
    let mut bits: Vec<u8> = head.iter().flat_map(|b| (0..8).rev().map(move |i| (b >> i) & 1)).collect();
    let mut pn = Pn::new();
    for b in blocks {
        let mut bytes = b.to_vec();
        bytes.extend(block_crc(b).to_be_bytes());
        for j in 0..12 {
            for &x in &bytes {
                bits.push(((fec_encode(x) >> (11 - j)) & 1) as u8 ^ pn.next() as u8);
            }
        }
    }
    bits
}

// ---------------------------------------------------------------------------------------------
// Frames

/// One decoded frame
#[derive(Debug, Clone, PartialEq)]
pub struct MobitexFrame {
    /// Control bytes, error-corrected
    pub control: [u8; 2],
    pub callsign: String,
    /// Bit errors in the received callsign + CRC
    pub callsign_errors: u32,
    /// Data blocks, bad ones included (none: an acknowledge)
    pub blocks: Vec<Block>,
    pub baud: f64,
    /// Carrier offset (Hz) from the input's centre
    pub offset_hz: f64,
    /// Input sample count at the frame's end (for the frame time)
    pub sample: u64,
}

impl MobitexFrame {
    /// Message type (gr-satellites tubix20.py: 0 acknowledge, 1 regular, 7 error correction)
    pub fn message_type(&self) -> u8 {
        self.control[0] >> 5
    }

    pub fn blocks_ok(&self) -> usize {
        self.blocks.iter().filter(|b| b.crc_ok).count()
    }

    /// Every block right
    pub fn complete(&self) -> bool {
        self.blocks.iter().all(|b| b.crc_ok)
    }

    /// Transfer frame header (gr-satellites tubix20.py): spacecraft id, version, counter;
    /// None when the first block is bad or absent
    pub fn transfer_header(&self) -> Option<(u16, u8, u16)> {
        let b = self.blocks.first().filter(|b| b.crc_ok)?;
        let d = b.data;
        Some(((d[0] as u16) << 4 | d[1] as u16 >> 4, d[1] & 15, u16::from_be_bytes([d[2], d[3]])))
    }

    /// The "master frame" as gr-satellites hands it on: control, callsign, its CRC, all blocks,
    /// 0xAA, a 32-bit little-endian mask of the bad blocks, 0xBB
    pub fn master_frame(&self) -> Vec<u8> {
        let mut v = self.control.to_vec();
        v.extend(self.callsign.bytes());
        v.extend(callsign_crc(self.callsign.as_bytes()).to_be_bytes());
        let mut bad = 0u32;
        for (k, b) in self.blocks.iter().enumerate() {
            v.extend(b.data);
            bad |= (!b.crc_ok as u32) << k;
        }
        v.push(0xaa);
        v.extend(bad.to_le_bytes());
        v.push(0xbb);
        v
    }

    /// The data in hex, bad blocks as dots
    pub fn hex(&self) -> String {
        let one = |b: &Block| if b.crc_ok { b.data.iter().map(|x| format!("{x:02x}")).collect() } else { "..".repeat(BLOCK_LEN) };
        self.blocks.iter().map(one).collect::<Vec<String>>().join(" ")
    }
}

struct Header {
    control: [u8; 2],
    control_errors: u32,
    callsign: String,
    errors: u32,
}

/// The callsign in 88 raw header symbols: the best known one within `HEADER_ERRORS`, or any whose
/// CRC is exact. Gives the offset and the amplitude fitted on it too.
struct Match {
    callsign: String,
    errors: u32,
    dc: f32,
    amp: f32,
    /// amplitude over the rms residual: how well this sampling instant fits
    quality: f32,
}

fn match_header(raw: &[f32], dc: f32) -> Option<Match> {
    let raw = &raw[24..HEADER_BITS];
    let word = |cs: &[u8]| -> u64 { cs.iter().fold(0u64, |w, &b| w << 8 | b as u64) << 16 | callsign_crc(cs) as u64 };
    let mut best: Option<(Fit, String)> = None;
    for cs in CALLSIGNS {
        let f = fit(raw, word(cs.as_bytes()));
        if f.errors <= HEADER_ERRORS && f.amp > 0.0 && best.as_ref().is_none_or(|b| f.errors < b.0.errors) {
            best = Some((f, cs.to_string()));
        }
    }
    if best.is_none() {
        let w = raw.iter().fold(0u64, |w, &s| w << 1 | (s < dc) as u64);
        let b = w.to_be_bytes();
        if callsign_crc(&b[..6]) == w as u16 && b[..6].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
            let f = fit(raw, w);
            if f.amp > 0.0 {
                best = Some((f, String::from_utf8_lossy(&b[..6]).into_owned()));
            }
        }
    }
    let (f, callsign) = best?;
    Some(Match { callsign, errors: f.errors, dc: f.dc, amp: f.amp, quality: f.amp / f.rms.max(1e-6) })
}

struct Fit {
    errors: u32,
    dc: f32,
    amp: f32,
    rms: f32,
}

/// Share of each neighbour in a symbol (GMSK through the detector)
const SMEAR: f32 = 0.25;

/// Fit symbols (a 1 is the lower frequency: negative) to the word `w` (its last bit = the last
/// symbol): offset and amplitude by least
/// squares, bit errors with that offset taken out
fn fit(s: &[f32], w: u64) -> Fit {
    let n = s.len();
    let bit = |i: usize| if (w >> (n - 1 - i)) & 1 == 1 { -1.0f32 } else { 1.0 };
    // the filters smear a symbol into its neighbours; without this a word with more zeros than
    // ones gives an offset about 100 Hz too high
    let level = |i: usize| (bit(i) + SMEAR * (bit(i.saturating_sub(1)) + bit((i + 1).min(n - 1)))) / (1.0 + SMEAR);
    let nf = n as f32;
    let mean = s.iter().sum::<f32>() / nf;
    let wm = (0..n).map(level).sum::<f32>() / nf;
    let (mut sxy, mut sxx) = (0.0f32, 0.0f32);
    for (i, x) in s.iter().enumerate() {
        let l = level(i) - wm;
        sxy += l * (x - mean);
        sxx += l * l;
    }
    let amp = sxy / sxx;
    let dc = mean - amp * wm;
    let (mut errors, mut r2) = (0, 0.0f32);
    for (i, x) in s.iter().enumerate() {
        errors += ((x - dc > 0.0) != (bit(i) > 0.0)) as u32;
        r2 += (x - dc - amp * level(i)).powi(2);
    }
    Fit { errors, dc, amp, rms: (r2 / nf).sqrt() }
}

// ---------------------------------------------------------------------------------------------
// Receiver

/// Moving sum of complex samples (summed afresh each turn: no f32 drift)
struct MovingSum {
    ring: Vec<Complex32>,
    i: usize,
    sum: Complex32,
}

impl MovingSum {
    fn new(n: usize) -> Self {
        MovingSum { ring: vec![Complex32::new(0.0, 0.0); n.max(1)], i: 0, sum: Complex32::new(0.0, 0.0) }
    }
    fn push(&mut self, z: Complex32) -> Complex32 {
        self.sum += z - self.ring[self.i];
        self.ring[self.i] = z;
        self.i += 1;
        if self.i == self.ring.len() {
            self.i = 0;
            self.sum = self.ring.iter().sum();
        }
        self.sum
    }
}

/// Mixer, moving-sum pre-filter, one-bit differential detector: the phase turned over the
/// last bit (+-pi/2 for h = 0.5)
struct Detector {
    nco: Nco,
    pre: MovingSum,
    zring: Vec<Complex32>,
    zi: usize,
}

impl Detector {
    fn new(fs: f64, baud: f64, hz: f64) -> Self {
        let n = ((fs / baud).round() as usize).max(2);
        Detector { nco: Nco::new(hz, fs), pre: MovingSum::new((PRE_BITS * fs / baud).round() as usize), zring: vec![Complex32::new(0.0, 0.0); n], zi: 0 }
    }
    fn push(&mut self, x: Complex32) -> f32 {
        let p = self.pre.push(x * self.nco.next());
        let old = std::mem::replace(&mut self.zring[self.zi], p);
        self.zi = (self.zi + 1) % self.zring.len();
        (p * old.conj()).arg()
    }
}

/// The last samples of a stream, by absolute index, a power of two of them
struct Ring<T> {
    v: Vec<T>,
    /// index of the next sample
    n: u64,
}

impl<T: Copy + Default> Ring<T> {
    fn new(len: usize) -> Self {
        Ring { v: vec![T::default(); len.next_power_of_two()], n: 0 }
    }
    fn push(&mut self, x: T) {
        let m = self.v.len() - 1;
        self.v[self.n as usize & m] = x;
        self.n += 1;
    }
    fn get(&self, i: u64) -> T {
        self.v[i as usize & (self.v.len() - 1)]
    }
}

impl Ring<f32> {
    /// Value at a fractional index
    fn at(&self, t: f64) -> f32 {
        let i = t as u64;
        let f = (t - i as f64) as f32;
        let a = self.get(i);
        if f == 0.0 { a } else { a + f * (self.get(i + 1) - a) }
    }
}

/// Carrier offsets the header is searched at (Hz); each covers about +-750 Hz
const SEARCH: [f64; 5] = [-2800.0, -1400.0, 0.0, 1400.0, 2800.0];

struct Search {
    hz: f64,
    det: Detector,
    raw: Ring<f32>,
}

/// A header found: the sample of its last symbol
struct Hit {
    at: u64,
    hz: f64,
    quality: f32,
}

const PLL_GAIN: f64 = 0.01;
/// Gain of the offset tracking inside a frame
const DC_GAIN: f32 = 0.005;
/// Pre-filter length in bits (fewest bit errors on the TECHNOSAT recording: 0.7 - 0.8)
const PRE_BITS: f64 = 0.8;

/// A frame being received, demodulated afresh (from its header on) at its own carrier frequency
struct Track {
    det: Detector,
    raw: Ring<f32>,
    hz: f64,
    /// time of the next symbol
    t: f64,
    sps: f64,
    dc: f32,
    amp: f32,
    last: f32,
    /// raw symbols of the header, then normalised ones (+ for a 1)
    soft: Vec<f32>,
    header: Option<Header>,
    need: usize,
}

enum State {
    Going,
    Done,
    Drop,
}

impl Track {
    /// `from`: absolute index of the first sample fed
    fn new(fs: f64, baud: f64, h: &Hit, from: u64) -> Self {
        let sps = fs / baud;
        let mut raw = Ring::new((2.5 * sps) as usize + 4);
        raw.n = from;
        Track {
            det: Detector::new(fs, baud, h.hz),
            raw,
            hz: h.hz,
            t: h.at as f64 - (HEADER_BITS - 1) as f64 * sps,
            sps,
            dc: 0.0,
            amp: std::f32::consts::FRAC_PI_2,
            last: 0.0,
            soft: Vec::with_capacity(HEADER_BITS),
            header: None,
            need: HEADER_BITS,
        }
    }

    fn push(&mut self, x: Complex32) -> State {
        let r = self.det.push(x);
        self.raw.push(r);
        // the sample after t is needed for the interpolation
        if self.t + 1.0 >= self.raw.n as f64 {
            return State::Going;
        }
        let s = self.raw.at(self.t);
        // Gardner timing on the edge half a bit back; late: the next symbol sooner
        let (mid, edge) = (s - self.dc, self.raw.at(self.t - self.sps / 2.0) - self.dc);
        let e = ((mid - self.last) * edge / (self.amp * self.amp)).clamp(-1.0, 1.0) as f64;
        self.last = mid;
        self.t += self.sps * (1.0 - PLL_GAIN * e);
        if self.header.is_none() {
            self.soft.push(s);
            if self.soft.len() == HEADER_BITS && !self.start_data() {
                return State::Drop;
            }
        } else {
            // decision-directed tracking of the offset and the level
            let v = self.dc - s;
            let e = v - v.signum() * self.amp;
            self.dc -= DC_GAIN * e;
            self.amp = (self.amp + 0.01 * (v.abs() - self.amp)).max(1e-3);
            self.soft.push((v / self.amp).clamp(-3.0, 3.0));
        }
        if self.soft.len() == self.need { State::Done } else { State::Going }
    }

    /// The header's symbols are in: its control bytes, how much data follows
    fn start_data(&mut self) -> bool {
        let Some(m) = match_header(&self.soft, self.dc) else { return false };
        self.dc = m.dc;
        self.amp = m.amp;
        for s in self.soft.iter_mut() {
            *s = (m.dc - *s) / m.amp;
        }
        let mut control = [0u8; 2];
        let mut control_errors = 0;
        for (k, c) in control.iter_mut().enumerate() {
            let mut cw = [0.0f32; 12];
            cw[..8].copy_from_slice(&self.soft[8 * k..8 * k + 8]);
            cw[8..].copy_from_slice(&self.soft[16 + 4 * k..20 + 4 * k]);
            *c = fec_decode(&cw);
            control_errors += (hard(&cw) ^ fec_encode(*c)).count_ones();
        }
        // an acknowledge has no data; its low bits are no block count
        let blocks = if control[0] >> 5 == 0 { 0 } else { (control[0] & 31) as usize + 1 };
        self.need = HEADER_BITS + blocks * BLOCK_BITS;
        self.soft.reserve(self.need - HEADER_BITS);
        self.header = Some(Header { control, control_errors, callsign: m.callsign, errors: m.errors });
        true
    }
}

struct RateChan {
    baud: f64,
    sps: f64,
    search: Vec<Search>,
    /// samples between searches (at least four instants per bit)
    every: u64,
    /// input samples, back to before the header
    iq: Ring<Complex32>,
    /// the best header hit so far, and when to take it
    hit: Option<(Hit, u64)>,
    tracks: Vec<Track>,
    syncs: u64,
}

impl RateChan {
    fn new(fs: f64, baud: f64) -> Self {
        let sps = fs / baud;
        let span = ((SYNC_BITS + HEADER_BITS + 8) as f64 * sps) as usize;
        RateChan {
            baud,
            sps,
            search: SEARCH.iter().map(|&hz| Search { hz, det: Detector::new(fs, baud, hz), raw: Ring::new(span) }).collect(),
            every: ((sps / 4.0) as u64).max(1),
            iq: Ring::new(span),
            hit: None,
            tracks: Vec::new(),
            syncs: 0,
        }
    }

    /// Frequency (Hz) of a phase turn per bit
    fn hz(&self, turn: f32) -> f64 {
        turn as f64 * self.baud / (2.0 * std::f64::consts::PI)
    }

    fn sample(&mut self, x: Complex32, fs: f64, out: &mut Vec<(f64, Track)>) {
        self.iq.push(x);
        let mut k = 0;
        while k < self.tracks.len() {
            match self.tracks[k].push(x) {
                State::Going => k += 1,
                State::Done => out.push((self.baud, self.tracks.swap_remove(k))),
                State::Drop => {
                    self.tracks.swap_remove(k);
                }
            }
        }
        let now = self.iq.n - 1;
        let full = now as f64 > (SYNC_BITS + HEADER_BITS) as f64 * self.sps;
        for k in 0..self.search.len() {
            let s = &mut self.search[k];
            let r = s.det.push(x);
            s.raw.push(r);
            let s = &self.search[k];
            if !full || !now.is_multiple_of(self.every) {
                continue;
            }
            // the sync word ending where a header would end now
            let t0 = now as f64 - (SYNC_BITS + HEADER_BITS - 1) as f64 * self.sps;
            let mut sync = [0.0f32; SYNC_BITS];
            for (i, v) in sync.iter_mut().enumerate() {
                *v = s.raw.at(t0 + i as f64 * self.sps);
            }
            let f = fit(&sync, SYNC as u64);
            if f.errors > SYNC_ERRORS || f.amp <= 0.0 {
                continue;
            }
            self.syncs += 1;
            let mut raw = [0.0f32; HEADER_BITS];
            for (i, v) in raw.iter_mut().enumerate() {
                *v = s.raw.at(t0 + (SYNC_BITS + i) as f64 * self.sps);
            }
            let Some(m) = match_header(&raw, f.dc) else { continue };
            if self.hit.as_ref().is_none_or(|h| m.quality > h.0.quality) {
                // take the best instant of the next two bits (a strong signal matches over more
                // than one)
                let due = self.hit.as_ref().map_or(now + (2.0 * self.sps) as u64, |h| h.1);
                self.hit = Some((Hit { at: now, hz: s.hz + self.hz(m.dc), quality: m.quality }, due));
            }
        }
        if self.hit.as_ref().is_some_and(|h| now >= h.1) {
            let (mut h, _) = self.hit.take().unwrap();
            // four bits before the header fill the filters
            let from = h.at - ((HEADER_BITS + 4) as f64 * self.sps) as u64;
            // the header once at the frequency found, for what is left of the offset (the search
            // filters may have cut one side off), then for good
            let mut t = Track::new(fs, self.baud, &h, from);
            for i in from..=now {
                t.push(self.iq.get(i));
                if t.header.is_some() {
                    h.hz += self.hz(t.dc);
                    break;
                }
            }
            let mut t = Track::new(fs, self.baud, &h, from);
            for i in from..=now {
                match t.push(self.iq.get(i)) {
                    State::Going => {}
                    State::Done => {
                        out.push((self.baud, t));
                        return;
                    }
                    State::Drop => return,
                }
            }
            self.tracks.push(t);
        }
    }
}

/// Mobitex-NX decoder on channel IQ
pub struct MobitexDecoder {
    fs: f64,
    chans: Vec<RateChan>,
    pub frames: VecDeque<MobitexFrame>,
    /// Good frames (at least one good block, or a clean acknowledge)
    pub count: u64,
    /// Headers that matched but gave nothing good
    pub bad: u64,
    samples: u64,
}

impl MobitexDecoder {
    /// `fs`: channel IQ rate (at least 4 samples per bit), 4800 Bd
    pub fn new(fs: f64) -> Self {
        Self::with_rates(fs, &[4800.0])
    }

    pub fn with_rates(fs: f64, rates: &[f64]) -> Self {
        MobitexDecoder {
            fs,
            chans: rates.iter().filter(|&&b| fs / b >= 4.0).map(|&b| RateChan::new(fs, b)).collect(),
            frames: VecDeque::new(),
            count: 0,
            bad: 0,
            samples: 0,
        }
    }

    pub fn rate(&self) -> f64 {
        self.fs
    }

    /// Sync word matches (several per bit; mostly false: 16 bits, the header sorts them out)
    pub fn syncs(&self) -> u64 {
        self.chans.iter().map(|c| c.syncs).sum()
    }

    /// Channel IQ (the carrier within about +-3 kHz of the centre)
    pub fn process(&mut self, iq: &[Complex32]) {
        let mut out = Vec::new();
        for ch in self.chans.iter_mut() {
            for (i, &x) in iq.iter().enumerate() {
                ch.sample(x, self.fs, &mut out);
                for (baud, t) in out.drain(..) {
                    match finish(baud, self.samples + i as u64 + 1, t) {
                        Some(f) => {
                            self.count += 1;
                            self.frames.push_back(f);
                        }
                        None => self.bad += 1,
                    }
                }
            }
        }
        self.samples += iq.len() as u64;
        while self.frames.len() > 100 {
            self.frames.pop_front();
        }
    }
}

fn finish(baud: f64, sample: u64, t: Track) -> Option<MobitexFrame> {
    let h = t.header?;
    let mut pn = Pn::new();
    let blocks: Vec<Block> = t.soft[HEADER_BITS..].chunks_exact(BLOCK_BITS).map(|b| decode_block(b, &mut pn)).collect();
    let good = if blocks.is_empty() {
        // header only: nothing but the callsign's CRC vouches for it, so no errors at all
        h.errors + h.control_errors == 0
    } else {
        blocks.iter().any(|b| b.crc_ok)
    };
    good.then_some(MobitexFrame {
        control: h.control,
        callsign: h.callsign,
        callsign_errors: h.errors,
        blocks,
        baud,
        offset_hz: t.hz,
        sample,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn noise(seed: u64) -> impl FnMut() -> Complex32 {
        let mut s = seed | 1;
        let mut u = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            ((s >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        };
        move || {
            let (r, a) = ((-2.0 * u().ln()).sqrt(), 2.0 * std::f64::consts::PI * u());
            Complex32::new((r * a.cos()) as f32, (r * a.sin()) as f32)
        }
    }

    /// IQ of `bits` after a 0101 preamble, noise around and on it, at Eb/N0 `ebn0` dB
    fn iq(bits: &[u8], fs: f64, f0: f64, ebn0: f64, seed: u64) -> Vec<Complex32> {
        let mut b: Vec<u8> = (0..200).map(|k| (k / 2 % 2) as u8).collect();
        b.extend(bits);
        // a 1 is the lower frequency; clock 50 ppm fast
        let sig = crate::smog::fsk_iq(&b, fs, 4800.24, -1200.0, f0);
        let sd = ((fs / 4800.0) / 10f64.powf(ebn0 / 10.0) / 2.0).sqrt() as f32;
        let pad = (fs * 0.2) as usize;
        let mut g = noise(seed);
        (0..sig.len() + 2 * pad)
            .map(|k| if k < pad { Complex32::new(0.0, 0.0) } else { sig.get(k - pad).copied().unwrap_or(Complex32::new(0.0, 0.0)) } + g() * sd)
            .collect()
    }

    fn blocks(n: usize) -> Vec<[u8; BLOCK_LEN]> {
        (0..n).map(|k| std::array::from_fn(|i| (k * 37 + i * 11 + 5) as u8)).collect()
    }

    /// gr-satellites qa_mobitex_deframer: the start of a real BEESAT-9 frame, as sent and decoded
    #[test]
    fn beesat9_vector() {
        let line = unhex("0ef03f02c644503042454d4df79f8b2937a32d434aefd7731ce1e59e0d4cd49890f90206e49fd1a2f14a098f5025391285eebd63c22274ae17169b8418bc6aac845aae562ba3e451cc6adc8d63ea05975a66289d806bcdd62dcfbfdf72484318da36c6c44db6aa");
        let data = unhex("1acffc1d0b20440e18000000eb2f007db783305f30f19189532e0f380e685a458dfe5402801500004287a28500877d0025859b799960");
        let bits: Vec<u8> = line.iter().flat_map(|b| (0..8).rev().map(move |i| (b >> i) & 1)).collect();
        let soft: Vec<f32> = bits.iter().map(|&b| b as f32 * 2.0 - 1.0).collect();
        let mut pn = Pn::new();
        let mut want = Vec::new();
        for (k, b) in soft[SYNC_BITS + HEADER_BITS..].chunks_exact(BLOCK_BITS).enumerate() {
            let d = decode_block(b, &mut pn);
            assert!(d.crc_ok);
            assert_eq!(d.data, data[k * 18..k * 18 + 18]);
            want.push(d.data);
        }
        assert_eq!(want.len(), 3);
        assert_eq!(frame_bits([0x3f, 0x02], b"DP0BEM", &want), bits);
    }

    #[test]
    fn code_corrects_one_bit() {
        for b in 0..=255u8 {
            let w = fec_encode(b);
            for e in 0..12 {
                let s: [f32; 12] = std::array::from_fn(|i| {
                    let v = if (w >> (11 - i)) & 1 == 1 { 1.0 } else { -1.0 };
                    if i == e { -0.5 * v } else { v }
                });
                assert_eq!(fec_decode(&s), b);
            }
        }
    }

    #[test]
    fn synthetic_frames_with_offset() {
        for (k, f0) in [-3000.0, -1500.0, 0.0, 2000.0, 3000.0].into_iter().enumerate() {
            let bl = blocks(10);
            let x = iq(&frame_bits([0x29, 0x0c], b"DP0TBA", &bl), 48_000.0, f0, 14.0, 7 + k as u64);
            let mut d = MobitexDecoder::new(48_000.0);
            for c in x.chunks(997) {
                d.process(c);
            }
            assert_eq!(d.frames.len(), 1, "{f0}");
            let f = &d.frames[0];
            assert_eq!((f.callsign.as_str(), f.control, f.message_type()), ("DP0TBA", [0x29, 0x0c], 1));
            assert!(f.complete(), "{f0}: {}", f.hex());
            assert!(f.blocks.iter().map(|b| b.data).eq(bl.iter().copied()));
            assert!((f.offset_hz - f0).abs() < 150.0, "{f0}: {}", f.offset_hz);
            let m = f.master_frame();
            assert_eq!(m.len(), 10 + 180 + 6);
            assert_eq!(m[190..], [0xaa, 0, 0, 0, 0, 0xbb]);
        }
    }

    #[test]
    fn unknown_callsign_and_acknowledge() {
        let x = iq(&frame_bits([0x21, 0x0c], b"DP0XYZ", &blocks(2)), 48_000.0, 500.0, 16.0, 3);
        let mut d = MobitexDecoder::new(48_000.0);
        d.process(&x);
        assert_eq!(d.count, 1);
        assert!(d.frames[0].complete());
        assert_eq!(d.frames[0].callsign, "DP0XYZ");
        let mut d = MobitexDecoder::new(48_000.0);
        d.process(&iq(&frame_bits([0x17, 0xaa], b"DP0TBA", &[]), 48_000.0, 500.0, 16.0, 4));
        assert_eq!(d.count, 1);
        assert!(d.frames[0].blocks.is_empty() && d.frames[0].transfer_header().is_none());
    }

    #[test]
    fn damaged_block_is_marked() {
        let mut bits = frame_bits([0x24, 0x0c], b"DP0TBA", &blocks(5));
        for b in bits[SYNC_BITS + HEADER_BITS + 2 * BLOCK_BITS..][..BLOCK_BITS].iter_mut().step_by(3) {
            *b ^= 1;
        }
        let mut d = MobitexDecoder::new(48_000.0);
        d.process(&iq(&bits, 48_000.0, 0.0, 16.0, 5));
        let f = &d.frames[0];
        assert_eq!(f.blocks.iter().map(|b| b.crc_ok).collect::<Vec<_>>(), [true, true, false, true, true]);
        assert_eq!(f.master_frame()[10 + 90..], [0xaa, 4, 0, 0, 0, 0xbb]);
    }

    #[test]
    fn noise_gives_nothing() {
        let mut g = noise(99);
        let mut d = MobitexDecoder::new(48_000.0);
        for _ in 0..60 {
            let x: Vec<Complex32> = (0..48_000).map(|_| g()).collect();
            d.process(&x);
        }
        assert!(d.syncs() > 100, "{}", d.syncs());
        assert_eq!((d.count, d.frames.len()), (0, 0));
    }
}

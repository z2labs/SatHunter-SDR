//! BME satellites' FSK downlink with the repeat-accumulate (RA) FEC: HUNITY and MRC-100
//! ("MRC-100 RA"), SMOG-1 ("SMOG-1 RA"), SMOG-P and ATL-1 ("SMOG-P RA").
//!
//! On air (gr-satellites satyaml and deframers, github.com/daniestevez/gr-satellites):
//! 2-FSK at 1250 / 2500 / 5000 / 12500 bd, deviation a quarter of the bit rate (h = 0.5,
//! listed as GMSK in SatNOGS); the satellite changes rate during a pass. A frame is a sync word,
//! then the RA codeword sent MSB first: 126 data bytes -> 252 coded bytes (MRC-100, HUNITY),
//! 128 -> 260 or 256 -> 514 (SMOG-P, ATL-1, SMOG-1). No scrambler.
//!   - MRC-100 sync 0xE31C9DAE (32 bits, up to 4 bit errors); CRC-16 CCITT-FALSE
//!     (poly 0x1021, init 0xFFFF) over byte 0 and bytes 3..126, stored little-endian in bytes 1-2
//!   - SMOG-1 sync 0x2DD4 63C5 3599 (48 bits, up to 6 errors); CRC-16 ARC over the frame, last 2
//!     bytes, little-endian
//!   - SMOG-P / ATL-1 sync 0x2DD4 (16 bits, exact); no CRC: the decoded data is re-encoded and
//!     compared with the received bits
//!
//! The RA code (rate 1/2: the data, then 3 punctured passes through LFSR interleavers) and its
//! min-sum decoder are a port of Miklos Maroti's radecoder (Copyright 2015-2019 Miklos Maroti,
//! reentrant version Copyright 2019 Daniel Estevez, GPL-3.0-or-later; via smogcli2,
//! gitlab.com/phorvath/smogcli2, and gr-satellites lib/radecoder).
//!
//! Receiver: the FM discriminator (as for G3RUH) -> per bit rate a one-bit moving sum (the
//! matched filter for NRZ FSK) -> bit clock from the zero crossings -> soft bits -> sync search
//! with a DC-free slicer (the mean over the sync word is taken out, so a carrier offset or a
//! tone preamble does not matter) -> carrier offset and amplitude fitted on the sync word and
//! tracked through the frame -> soft-decision RA decoding -> CRC. All four rates run side by
//! side (a moving sum and a clock loop each: cheap), so the rate changes are followed.

use crate::{Complex32, Nco};
use std::collections::VecDeque;

/// The four downlink rates of the family
pub const RATES: [f64; 4] = [1250.0, 2500.0, 5000.0, 12500.0];

/// Framing variant
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    /// HUNITY, MRC-100: 126-byte frames, 32-bit sync, CRC-16 CCITT-FALSE in bytes 1-2
    Mrc100,
    /// SMOG-1: 128 / 256-byte frames, 48-bit sync, CRC-16 ARC at the end
    Smog1,
    /// SMOG-P, ATL-1: 128 / 256-byte frames, 16-bit sync, no CRC
    SmogP,
}

impl Variant {
    pub fn name(self) -> &'static str {
        match self {
            Variant::Mrc100 => "MRC-100",
            Variant::Smog1 => "SMOG-1",
            Variant::SmogP => "SMOG-P",
        }
    }

    pub fn parse(s: &str) -> Option<Variant> {
        let u = s.to_uppercase().replace(['-', '_', ' '], "");
        match u.as_str() {
            "MRC100" | "HUNITY" => Some(Variant::Mrc100),
            "SMOG1" => Some(Variant::Smog1),
            "SMOGP" | "ATL1" => Some(Variant::SmogP),
            _ => None,
        }
    }

    /// Sync word, bits in the order sent
    pub fn sync(self) -> &'static str {
        match self {
            Variant::SmogP => "0010110111010100",
            Variant::Smog1 => "001011011101010001100011110001010011010110011001",
            Variant::Mrc100 => "11100011000111001001110110101110",
        }
    }

    /// Bit errors allowed in the sync word (gr-satellites' defaults)
    pub fn sync_errors(self) -> u32 {
        match self {
            Variant::SmogP => 0,
            Variant::Smog1 => 6,
            Variant::Mrc100 => 4,
        }
    }

    /// Frame sizes (data bytes)
    pub fn sizes(self) -> &'static [usize] {
        match self {
            Variant::Mrc100 => &[126],
            _ => &[128, 256],
        }
    }
}

/// Coded size in bytes of a `size`-byte frame (126 -> 252, 128 -> 260, 256 -> 514)
pub fn coded_size(size: usize) -> usize {
    Ra::new(size / 2).code_len * 2
}

// ---------------------------------------------------------------------------------------------
// RA code (port of radecoder: ra_config.c, ra_lfsr.c, ra_encoder.c, ra_decoder_gen.c)

const BITS: usize = 16;
const PUNCTURE: usize = 3;

/* masks selected from http://users.ece.cmu.edu/~koopman/lfsr/index.html (radecoder) */
const LFSR_MASKS: [[u16; 4]; 9] = [
    [0x12, 0x17, 0x1B, 0x1E],
    [0x21, 0x2D, 0x30, 0x39],
    [0x41, 0x53, 0x69, 0x7B],
    [0x8E, 0xAF, 0xC3, 0xE7],
    [0x108, 0x13B, 0x168, 0x1DC],
    [0x204, 0x2E3, 0x369, 0x3AA],
    [0x415, 0x4BF, 0x553, 0x62B],
    [0x83E, 0x939, 0xAF5, 0xD70],
    [0x1013, 0x109D, 0x117D, 0x1271],
];

/// RA code for `data_len` 16-bit words
#[derive(Debug, Clone)]
pub struct Ra {
    data_len: usize,
    chck_len: usize,
    code_len: usize,
    masks: [u16; 4],
    highbit: u32,
    // LFSR
    mask: u16,
    state: u16,
    offset: u16,
}

impl Ra {
    pub fn new(data_len: usize) -> Ra {
        assert!((4..=2048).contains(&data_len));
        let chck_len = data_len.div_ceil(PUNCTURE);
        let mut highbit = 4u32;
        let mut d = data_len;
        while d >= 32 {
            d /= 2;
            highbit += 1;
        }
        Ra {
            data_len,
            chck_len,
            code_len: data_len + chck_len * 3,
            masks: LFSR_MASKS[highbit as usize - 4],
            highbit,
            mask: 0,
            state: 0,
            offset: 0,
        }
    }

    pub fn code_len(&self) -> usize {
        self.code_len
    }

    /* last element returned will be seqno */
    fn lfsr_init(&mut self, seqno: usize) {
        self.mask = self.masks[seqno];
        self.offset = (self.data_len >> (1 + seqno)) as u16;
        self.state = 1 + seqno as u16 + self.offset;
    }

    fn lfsr_next(&mut self) -> usize {
        loop {
            let b = self.state & 1;
            self.state >>= 1;
            self.state ^= 0u16.wrapping_sub(b) & self.mask;
            if self.state as usize <= self.data_len {
                break;
            }
        }
        self.index()
    }

    fn lfsr_prev(&mut self) -> usize {
        loop {
            let b = self.state >> self.highbit;
            self.state <<= 1;
            self.state ^= 0u16.wrapping_sub(b) & (0x01 | self.mask << 1);
            if self.state as usize <= self.data_len {
                break;
            }
        }
        self.index()
    }

    fn index(&self) -> usize {
        let mut b = self.state as usize - 1;
        if b < self.offset as usize {
            b += self.data_len;
        }
        b - self.offset as usize
    }

    /// Code words of `packet` (`data_len` words)
    pub fn encode(&mut self, packet: &[u16]) -> Vec<u16> {
        assert_eq!(packet.len(), self.data_len);
        let mut out = Vec::with_capacity(self.code_len);
        let mut next = 0u16;
        let mut passno = 0usize;
        self.lfsr_init(0);
        for _ in 0..self.code_len {
            let mut word = next;
            let mut count = if passno == 0 { 1 } else { PUNCTURE };
            let ended = loop {
                word = word.rotate_right(1);
                let pos = self.lfsr_next();
                word ^= packet[pos];
                if pos == passno {
                    break true;
                }
                count -= 1;
                if count == 0 {
                    break false;
                }
            };
            if ended {
                next = 0;
                passno = (passno + 1) % 4;
                self.lfsr_init(passno);
            } else {
                next = word;
            }
            out.push(word);
        }
        out
    }

    /// Min-sum decoding. `soft`: `code_len` x 16 values, bit b of code word w at w * 16 + b,
    /// positive = 0, negative = 1 (any scale). Returns the data words.
    pub fn decode(&mut self, soft: &[f32], passes: usize) -> Vec<u16> {
        assert_eq!(soft.len(), self.code_len * BITS);
        let mut dataword = vec![0.0f32; self.data_len * BITS];
        let mut forward = vec![0.0f32; self.data_len * BITS];
        for count in 0..passes {
            let mut cw = 0usize;
            for seqno in 0..4 {
                self.lfsr_init(seqno);
                let punct = if seqno == 0 { 1 } else { PUNCTURE };
                self.improve(&mut dataword, &mut forward, soft, cw, punct, count > 0);
                cw += if seqno == 0 { self.data_len } else { self.chck_len } * BITS;
            }
            debug_assert_eq!(cw, self.code_len * BITS);
        }
        (0..self.data_len)
            .map(|i| (0..BITS).fold(0u16, |w, b| w | ((dataword[i * BITS + b] < 0.0) as u16) << b))
            .collect()
    }

    fn improve(&mut self, dataword: &mut [f32], forward: &mut [f32], codeword: &[f32], mut cw: usize, puncture: usize, half: bool) {
        let mut accu = [f32::MAX; BITS];
        let mut pos = 0usize;
        for index in 0..self.data_len {
            pos = self.lfsr_next();
            for bit in 0..BITS {
                let data = dataword[pos * BITS + bit];
                forward[index * BITS + bit] = accu[bit];
                accu[bit] = llr_min(accu[bit], data);
            }
            if (index + 1) % puncture == 0 {
                for a in accu.iter_mut() {
                    *a += codeword[cw];
                    cw += 1;
                }
            }
            accu.rotate_left(1);
        }
        if !self.data_len.is_multiple_of(puncture) {
            for bit in 0..BITS {
                let data = codeword[cw + (bit + 1) % BITS];
                accu[bit] = accu[bit] + data + data;
            }
        }
        for index in (0..self.data_len).rev() {
            accu.rotate_right(1);
            if (index + 1) % puncture == 0 {
                for bit in (0..BITS).rev() {
                    cw -= 1;
                    accu[bit] += codeword[cw];
                }
            }
            for bit in 0..BITS {
                let left = llr_min(forward[index * BITS + bit], accu[bit]);
                let mut data = dataword[pos * BITS + bit];
                accu[bit] = llr_min(accu[bit], data);
                if half {
                    data *= 0.5;
                }
                dataword[pos * BITS + bit] = left + data;
            }
            pos = self.lfsr_prev();
        }
    }
}

#[inline]
fn llr_min(a: f32, b: f32) -> f32 {
    let m = a.abs().min(b.abs());
    if (a * b) < 0.0 { -m } else { m }
}

/// Coded bytes of a frame (words little-endian, as gr-satellites / smogcli lay them out)
pub fn ra_encode_bytes(frame: &[u8]) -> Vec<u8> {
    assert!(frame.len().is_multiple_of(2));
    let words: Vec<u16> = frame.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Ra::new(words.len()).encode(&words).iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// Decode soft bits in the order sent (MSB first per coded byte; positive = 1). Returns the
/// frame and how many of the received hard bits disagree with the re-encoded frame.
pub fn ra_decode_soft(soft: &[f32], size: usize) -> (Vec<u8>, usize) {
    let mut ra = Ra::new(size / 2);
    let n = ra.code_len * BITS;
    assert_eq!(soft.len(), n);
    // byte k bit 7..0 in time order -> word k/2, bit (k%2)*8 + 7..0; flip the sign (positive = 0)
    let mut llr = vec![0.0f32; n];
    for i in (0..n).step_by(8) {
        for j in 0..8 {
            llr[i + j] = -soft[i + 7 - j];
        }
    }
    let words = ra.decode(&llr, 40);
    let recode = ra.encode(&words);
    let mut errors = 0;
    for (w, c) in recode.iter().enumerate() {
        for b in 0..BITS {
            let bit = (c >> b) & 1 == 1;
            if (llr[w * BITS + b] < 0.0) != bit {
                errors += 1;
            }
        }
    }
    (words.iter().flat_map(|w| w.to_le_bytes()).collect(), errors)
}

// ---------------------------------------------------------------------------------------------
// CRCs

fn crc16_ccitt_false(data: impl Iterator<Item = u8>) -> u16 {
    let mut crc = 0xFFFFu16;
    for b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

fn crc16_arc(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xA001 } else { crc >> 1 };
        }
    }
    crc
}

/// MRC-100 CRC of a 126-byte frame: over byte 0 and bytes 3.., to go in bytes 1-2 (little-endian)
pub fn mrc100_crc(frame: &[u8]) -> u16 {
    crc16_ccitt_false(std::iter::once(frame[0]).chain(frame[3..].iter().copied()))
}

/// Put the frame's CRC in (MRC-100: bytes 1-2; SMOG-1: the last two bytes)
pub fn set_crc(v: Variant, frame: &mut [u8]) {
    match v {
        Variant::Mrc100 => {
            let c = mrc100_crc(frame).to_le_bytes();
            frame[1] = c[0];
            frame[2] = c[1];
        }
        Variant::Smog1 => {
            let n = frame.len();
            let c = crc16_arc(&frame[..n - 2]).to_le_bytes();
            frame[n - 2] = c[0];
            frame[n - 1] = c[1];
        }
        Variant::SmogP => {}
    }
}

/// Whether the frame's CRC is right (SMOG-P: no CRC, None)
pub fn crc_ok(v: Variant, frame: &[u8]) -> Option<bool> {
    match v {
        Variant::Mrc100 => Some(frame.len() >= 3 && mrc100_crc(frame) == u16::from_le_bytes([frame[1], frame[2]])),
        Variant::Smog1 => {
            let n = frame.len();
            Some(n > 2 && crc16_arc(&frame[..n - 2]) == u16::from_le_bytes([frame[n - 2], frame[n - 1]]))
        }
        Variant::SmogP => None,
    }
}

/// Line bits of one frame (sync + RA codeword, MSB first), after `preamble` alternating bits.
/// For tests and the lab's generator.
pub fn frame_bits(v: Variant, frame: &[u8], preamble: usize) -> Vec<u8> {
    let mut bits: Vec<u8> = (0..preamble).map(|k| (k % 2) as u8).collect();
    bits.extend(v.sync().bytes().map(|c| c - b'0'));
    for b in ra_encode_bytes(frame) {
        bits.extend((0..8).rev().map(|i| (b >> i) & 1));
    }
    bits
}

/// Complex baseband of line bits: 2-FSK with deviation `dev` (Hz, + for a 1), the frequency
/// shaped with a 3-tap smoothing (about GFSK BT 0.5), unit amplitude. For tests and the lab.
pub fn fsk_iq(bits: &[u8], fs: f64, baud: f64, dev: f64, f0: f64) -> Vec<Complex32> {
    let sps = fs / baud;
    let n = (bits.len() as f64 * sps).ceil() as usize;
    let half = ((sps / 4.0).round() as usize).max(1);
    let raw: Vec<f64> = (0..n).map(|i| if bits[((i as f64 / sps) as usize).min(bits.len() - 1)] == 1 { 1.0 } else { -1.0 }).collect();
    let mut ph = 0.0f64;
    (0..n)
        .map(|i| {
            let lo = i.saturating_sub(half);
            let hi = (i + half + 1).min(n);
            let f = raw[lo..hi].iter().sum::<f64>() / (hi - lo) as f64;
            ph += 2.0 * std::f64::consts::PI * (dev * f + f0) / fs;
            Complex32::new(ph.cos() as f32, ph.sin() as f32)
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Receiver

/// One decoded frame
#[derive(Debug, Clone, PartialEq)]
pub struct SmogFrame {
    pub data: Vec<u8>,
    pub variant: Variant,
    /// Bit rate it came at
    pub baud: f64,
    /// CRC right (SMOG-P: no CRC, true when the re-encoded frame matches the received bits)
    pub crc_ok: bool,
    /// Received coded bits that the decoder corrected
    pub corrected: usize,
}

/// A frame being received after a sync word
struct Collect {
    /// a signalling packet (64 bytes, no FEC) instead of an RA frame
    signal: bool,
    pol: f32,
    dc: f32,
    amp: f32,
    soft: Vec<f32>,
    size_idx: usize,
}

struct RateChan {
    baud: f64,
    step: f64,
    pll_gain: f64,
    pll: f64,
    ring: Vec<f32>,
    ri: usize,
    sum: f32,
    dc: f32,
    dc_k: f32,
    prev: f32,
    prev_raw: f32,
    edge: f32,
    last_mid: f32,
    level: f32,
    corr: f64,
    // last symbols (soft, DC not removed) for the sync search
    hist: VecDeque<f32>,
    collect: Vec<Collect>,
    /// sync words seen (for status / tests)
    syncs: u64,
    // IQ input: carrier offset correction and the pre-discriminator moving sum
    afc: Nco,
    afc_hz: f64,
    afc_max: f64,
    afc_acc: f64,
    afc_n: usize,
    afc_every: usize,
    pre: Vec<Complex32>,
    pi: usize,
    psum: Complex32,
    plast: Complex32,
}

impl RateChan {
    fn new(fs: f64, baud: f64, nsync: usize) -> Self {
        let sps = fs / baud;
        let len = (sps.round() as usize).max(2);
        RateChan {
            baud,
            step: baud / fs,
            pll_gain: 0.02,
            pll: 0.0,
            ring: vec![0.0; len],
            ri: 0,
            sum: 0.0,
            dc: 0.0,
            dc_k: (1.0 / (32.0 * sps)) as f32,
            prev: 0.0,
            prev_raw: 0.0,
            edge: 0.0,
            last_mid: 0.0,
            level: 0.0,
            corr: 0.0,
            hist: VecDeque::with_capacity(nsync.max(SIGNAL_SYNC_BITS) + 1),
            collect: Vec::new(),
            syncs: 0,
            afc: Nco::new(0.0, fs),
            afc_hz: 0.0,
            // the pre-filter passes about +-baud around the carrier
            afc_max: 1.5 * baud,
            afc_acc: 0.0,
            afc_n: 0,
            // every 64 bits
            afc_every: (64.0 * sps) as usize,
            // first null at 2 x the bit rate (the signal is +-0.75 x the bit rate wide)
            pre: vec![Complex32::new(0.0, 0.0); ((fs / (2.0 * baud)).round() as usize).max(1)],
            pi: 0,
            psum: Complex32::new(0.0, 0.0),
            plast: Complex32::new(1.0, 0.0),
        }
    }
}

impl RateChan {
    fn disc_sample(&mut self, x: f32, sync: &[f32], sync_err: u32, max_coded: usize, variant: Variant, out: &mut Vec<(f64, Collect)>) {
        // one-bit moving sum (summed afresh each turn of the ring: no f32 drift)
        let ch = self;
        ch.sum += x - ch.ring[ch.ri];
        ch.ring[ch.ri] = x;
        ch.ri += 1;
        if ch.ri == ch.ring.len() {
            ch.ri = 0;
            ch.sum = ch.ring.iter().sum();
        }
        let raw = ch.sum / ch.ring.len() as f32;
        ch.dc += (raw - ch.dc) * ch.dc_k;
        let y = raw - ch.dc;
        // Gardner timing: samples in the bit's middle (pll = 0.5) and on its edge (pll = 0)
        let before = ch.pll;
        ch.pll += ch.step;
        if ch.pll >= 1.0 {
            ch.pll -= 1.0 - ch.corr;
            ch.corr = 0.0;
            let f = (ch.pll / ch.step).clamp(0.0, 1.0) as f32;
            ch.edge = y - f * (y - ch.prev);
        }
        if ch.pll >= 0.5 && before < 0.5 {
            // the bit's middle fell between the previous sample and this one
            let f = ((ch.pll - 0.5) / ch.step).clamp(0.0, 1.0) as f32;
            let mid = y - f * (y - ch.prev);
            let s = raw - f * (raw - ch.prev_raw);
            ch.level += 0.02 * (mid.abs() - ch.level);
            let l2 = (ch.level * ch.level).max(1e-12);
            let e = ((mid - ch.last_mid) * ch.edge / l2).clamp(-1.0, 1.0) as f64;
            ch.last_mid = mid;
            // late (the edge sample already past the transition): pull the clock forward; applied
            // at the next edge, so the middle cannot be strobed twice
            ch.corr = ch.pll_gain * e;
            symbol(ch, s, sync, sync_err, max_coded, variant, out);
        }
        ch.prev = y;
        ch.prev_raw = raw;
    }
}

/// HUNITY / MRC-100 / SMOG decoder on the FM discriminator, all four bit rates at once.
pub struct SmogDecoder {
    fs: f64,
    variant: Variant,
    sync: Vec<f32>,
    sync_err: u32,
    chans: Vec<RateChan>,
    pub frames: VecDeque<SmogFrame>,
    /// Good frames (unique)
    pub count: u64,
    /// Sync words whose frame did not decode (CRC wrong / too many errors)
    pub bad: u64,
    /// Bit rate of the last good frame
    pub last_baud: f64,
    /// Signalling packets (SMOG-P / SMOG-1 announce the next rate with them)
    pub signals: VecDeque<Signal>,
    pub signals_count: u64,
    seen: VecDeque<(u64, Vec<u8>)>,
    samples: u64,
}

impl SmogDecoder {
    /// `fs`: discriminator sample rate (at least ~3.5 samples per bit at 12.5 kbd: 48 kHz is fine)
    pub fn new(fs: f64, variant: Variant) -> Self {
        Self::with_rates(fs, variant, &RATES)
    }

    pub fn with_rates(fs: f64, variant: Variant, rates: &[f64]) -> Self {
        let sync: Vec<f32> = variant.sync().bytes().map(|c| if c == b'1' { 1.0 } else { -1.0 }).collect();
        let n = sync.len();
        SmogDecoder {
            fs,
            variant,
            sync,
            sync_err: variant.sync_errors(),
            // above ~fs / 3.5 the moving sum and the clock have too few samples per bit
            chans: rates.iter().filter(|&&b| fs / b >= 3.0).map(|&b| RateChan::new(fs, b, n)).collect(),
            frames: VecDeque::new(),
            count: 0,
            bad: 0,
            last_baud: 0.0,
            signals: VecDeque::new(),
            signals_count: 0,
            seen: VecDeque::new(),
            samples: 0,
        }
    }

    pub fn rate(&self) -> f64 {
        self.fs
    }

    pub fn variant(&self) -> Variant {
        self.variant
    }

    /// Bit rates being listened to
    pub fn rates(&self) -> Vec<f64> {
        self.chans.iter().map(|c| c.baud).collect()
    }

    /// Sync words seen per bit rate
    pub fn syncs(&self) -> Vec<(f64, u64)> {
        self.chans.iter().map(|c| (c.baud, c.syncs)).collect()
    }

    /// Discriminator samples (any scale, either polarity)
    pub fn process(&mut self, disc: &[f32]) {
        let mut out: Vec<(f64, Collect)> = Vec::new();
        let (sync, sync_err, variant) = (&self.sync, self.sync_err, self.variant);
        let max_coded = variant.sizes().iter().map(|&s| coded_size(s)).max().unwrap_or(0) * 8;
        for ch in self.chans.iter_mut() {
            for &x in disc {
                ch.disc_sample(x, sync, sync_err, max_coded, variant, &mut out);
            }
        }
        self.end(disc.len(), out);
    }

    /// Channel IQ (centred on the carrier, at the rate given to `new`). Better than `process`
    /// at the low bit rates: each rate gets its own narrow filter before its discriminator, so
    /// the noise of the wide channel does not push the discriminator below its threshold.
    pub fn process_iq(&mut self, iq: &[Complex32]) {
        let mut out: Vec<(f64, Collect)> = Vec::new();
        let (sync, sync_err, variant) = (&self.sync, self.sync_err, self.variant);
        let max_coded = variant.sizes().iter().map(|&s| coded_size(s)).max().unwrap_or(0) * 8;
        for ch in self.chans.iter_mut() {
            for &x in iq {
                // carrier offset correction (AFC from the discriminator's mean), then the
                // moving-sum pre-filter
                let z = x * ch.afc.next();
                let old = ch.pre[ch.pi];
                ch.pre[ch.pi] = z;
                ch.psum += z - old;
                ch.pi += 1;
                if ch.pi == ch.pre.len() {
                    ch.pi = 0;
                    ch.psum = ch.pre.iter().sum();
                }
                let d = (ch.psum * ch.plast.conj()).arg();
                ch.plast = ch.psum;
                ch.disc_sample(d, sync, sync_err, max_coded, variant, &mut out);
                // the discriminator mean is the remaining carrier offset (radians / sample)
                ch.afc_acc += d as f64;
                ch.afc_n += 1;
                if ch.afc_n == ch.afc_every {
                    let off = ch.afc_acc / ch.afc_n as f64 * self.fs / (2.0 * std::f64::consts::PI);
                    ch.afc_hz = (0.99 * ch.afc_hz + 0.5 * off).clamp(-ch.afc_max, ch.afc_max);
                    ch.afc.set(ch.afc_hz, self.fs);
                    ch.afc_acc = 0.0;
                    ch.afc_n = 0;
                }
            }
        }
        self.end(iq.len(), out);
    }

    fn end(&mut self, n: usize, out: Vec<(f64, Collect)>) {
        self.samples += n as u64;
        for (baud, c) in out {
            self.finish(baud, c);
        }
        let now = self.samples;
        let win = (4.0 * self.fs) as u64;
        while self.seen.front().is_some_and(|(t, _)| now.saturating_sub(*t) > win) {
            self.seen.pop_front();
        }
        while self.frames.len() > 100 {
            self.frames.pop_front();
        }
    }

    fn finish(&mut self, baud: f64, c: Collect) {
        if c.signal {
            let bytes: Vec<u8> = c.soft.chunks(8).map(|b| b.iter().fold(0u8, |a, &x| a << 1 | (x > 0.0) as u8)).collect();
            if let Some(sg) = parse_signal(&bytes, baud) {
                self.signals_count += 1;
                self.signals.push_back(sg);
                while self.signals.len() > 20 {
                    self.signals.pop_front();
                }
            }
            return;
        }
        let size = self.variant.sizes()[c.size_idx];
        let n = coded_size(size) * 8;
        let (data, errors) = ra_decode_soft(&c.soft[..n], size);
        let ok = match crc_ok(self.variant, &data) {
            Some(ok) => ok && errors * 100 < n * 35,
            // no CRC: gr-satellites lets 35 % through; random bits give ~50 %, a real frame
            // that decodes well under 20 %
            None => errors * 100 < n * 20,
        };
        if !ok {
            // a SMOG-P / SMOG-1 short-frame attempt failing is not yet bad: the long one follows
            if c.size_idx + 1 >= self.variant.sizes().len() {
                self.bad += 1;
            }
            return;
        }
        if self.seen.iter().any(|(_, d)| *d == data) {
            return;
        }
        self.seen.push_back((self.samples, data.clone()));
        self.count += 1;
        self.last_baud = baud;
        self.frames.push_back(SmogFrame { data, variant: self.variant, baud, crc_ok: true, corrected: errors });
    }
}

fn symbol(ch: &mut RateChan, s: f32, sync: &[f32], sync_err: u32, max_coded: usize, variant: Variant, out: &mut Vec<(f64, Collect)>) {
    // frames being received
    let sizes = variant.sizes();
    let mut k = 0;
    while k < ch.collect.len() {
        let c = &mut ch.collect[k];
        let v = (s - c.dc) * c.pol;
        // decision-directed tracking of the carrier offset and the level through the frame
        let d = if v >= 0.0 { 1.0 } else { -1.0 };
        let e = v - d * c.amp;
        c.dc += 0.02 * e * c.pol;
        c.amp += 0.01 * (v.abs() - c.amp);
        c.soft.push((v / c.amp.max(1e-9)).clamp(-3.0, 3.0));
        let need = if c.signal { SIGNAL_LEN * 8 } else { coded_size(sizes[c.size_idx]) * 8 };
        if c.soft.len() == need {
            let more = !c.signal && c.size_idx + 1 < sizes.len();
            let snap = Collect { signal: c.signal, pol: c.pol, dc: c.dc, amp: c.amp, soft: c.soft.clone(), size_idx: c.size_idx };
            out.push((ch.baud, snap));
            if more {
                c.size_idx += 1;
            } else {
                ch.collect.swap_remove(k);
                continue;
            }
        }
        debug_assert!(c.soft.len() <= max_coded);
        k += 1;
    }
    ch.hist.push_back(s);
    if ch.hist.len() > SIGNAL_SYNC_BITS {
        ch.hist.pop_front();
    }
    if ch.collect.len() >= 8 {
        return;
    }
    // signalling packets: 64-bit sync words (their first 16 bits are the SMOG-P RA sync word)
    if ch.hist.len() == SIGNAL_SYNC_BITS {
        for w in [SIGNAL_SYNC, SIGNAL_SYNC_TX] {
            let pat: Vec<f32> = (0..64).rev().map(|i| if (w >> i) & 1 == 1 { 1.0 } else { -1.0 }).collect();
            if let Some((pol, dc, amp)) = sync_fit(ch.hist.iter().copied(), &pat, 8) {
                // the RA frame "found" 48 bits ago on the first 16 bits is this packet
                ch.collect.retain(|c| c.signal || c.soft.len() != 48);
                ch.collect.push(Collect { signal: true, pol, dc, amp, soft: Vec::with_capacity(SIGNAL_LEN * 8), size_idx: 0 });
                ch.syncs += 1;
                return;
            }
        }
    }
    // RA frames: sync search on the last len(sync) symbols
    let n = sync.len();
    if ch.hist.len() < n {
        return;
    }
    let skip = ch.hist.len() - n;
    if let Some((pol, dc, amp)) = sync_fit(ch.hist.iter().skip(skip).copied(), sync, sync_err) {
        ch.syncs += 1;
        ch.collect.push(Collect { signal: false, pol, dc, amp, soft: Vec::with_capacity(max_coded), size_idx: 0 });
    }
}

/// Sync word match on soft symbols with their mean taken out (DC-free: a carrier offset or a
/// tone preamble does not matter): Some(polarity, dc, amplitude) when at most `max_err` bits
/// differ; dc and amplitude fitted by least squares (s = dc + pol * amp * w)
fn sync_fit(hist: impl Iterator<Item = f32> + Clone, sync: &[f32], max_err: u32) -> Option<(f32, f32, f32)> {
    let n = sync.len();
    let mean = hist.clone().sum::<f32>() / n as f32;
    let mut err = 0u32;
    for (h, w) in hist.clone().zip(sync) {
        if ((h - mean) > 0.0) != (*w > 0.0) {
            err += 1;
        }
    }
    let pol = if err <= max_err {
        1.0
    } else if n as u32 - err <= max_err {
        -1.0
    } else {
        return None;
    };
    let wm = sync.iter().sum::<f32>() / n as f32;
    let (mut sxy, mut sxx) = (0.0f32, 0.0f32);
    for (h, w) in hist.zip(sync) {
        sxy += (w - wm) * (h - mean);
        sxx += (w - wm) * (w - wm);
    }
    let amp = (sxy / sxx) * pol;
    if amp <= 0.0 {
        return None;
    }
    Some((pol, mean - pol * amp * wm, amp))
}

// ---------------------------------------------------------------------------------------------
// Signalling packets (SMOG-P / SMOG-1: announce the next downlink rate and coding). Layout from
// gr-satellites (deframers/smogp_signalling_deframer.py, telemetry/smogp.py): a 64-bit sync
// word, then 64 bytes: 58 bytes of a known PRBS (the RX or the TX one) and 6 flag bytes, each
// a repeated bit; flags 0-2 the downlink speed, 3-5 the coding.

const SIGNAL_SYNC_BITS: usize = 64;
const SIGNAL_LEN: usize = 64;
const SIGNAL_SYNC: u64 = 0x2DD4_97FD_D37B_0F1F;
const SIGNAL_SYNC_TX: u64 = 0x2DD4_A39E_1A55_6BCB;
const SIGNAL_PRBS: [u8; 64] = [
    0x97, 0xfd, 0xd3, 0x7b, 0x0f, 0x1f, 0x6d, 0x08, 0xf7, 0x83, 0x5d, 0x9e, 0x59, 0x82, 0xc0, 0xfd, 0x1d, 0xca, 0xad, 0x3b, 0x5b, 0xeb, 0xd4, 0x93, 0xe1, 0x4a, 0x04, 0xd2, 0x28, 0xdd, 0xf9, 0x01,
    0x53, 0xd2, 0xe6, 0x6c, 0x5b, 0x25, 0x65, 0x31, 0xc5, 0x7c, 0xe7, 0xf1, 0x38, 0x61, 0x2d, 0x5c, 0x03, 0x3a, 0xc6, 0x88, 0x90, 0xdb, 0x8c, 0x8c, 0x42, 0xf3, 0x51, 0x75, 0x43, 0xa0, 0x83, 0x93,
];
const SIGNAL_PRBS_TX: [u8; 64] = [
    0xA3, 0x9E, 0x1A, 0x55, 0x6B, 0xCB, 0x5C, 0x2F, 0x2A, 0x5C, 0xAD, 0xD5, 0x32, 0xFE, 0x85, 0x1D, 0xDC, 0xE8, 0xBC, 0xE5, 0x13, 0x7E, 0xBA, 0xBD, 0x9D, 0x44, 0x31, 0x51, 0x3C, 0x92, 0x26, 0x6C,
    0xF3, 0x68, 0x98, 0xDA, 0xA3, 0xBA, 0x7F, 0x84, 0x86, 0x32, 0x95, 0xAC, 0x8D, 0x4E, 0x66, 0x8B, 0x7F, 0x7B, 0xE0, 0x14, 0xE2, 0x3C, 0x49, 0x45, 0x32, 0xE4, 0x5C, 0x44, 0xF5, 0x6D, 0x2D, 0x0A,
];
const SIGNAL_SPEEDS: [f64; 5] = [500.0, 1250.0, 2500.0, 5000.0, 12500.0];
const SIGNAL_CODINGS: [&str; 5] = ["RX", "AO-40 short", "AO-40", "RA (260, 128)", "RA (514, 256)"];

/// A decoded signalling packet
#[derive(Debug, Clone, PartialEq)]
pub struct Signal {
    /// Bit rate it came at
    pub baud: f64,
    /// TX (the satellite's own) or RX (uplink window) packet
    pub tx: bool,
    /// Downlink rate announced
    pub next_baud: f64,
    /// Coding announced
    pub coding: &'static str,
    /// Bit errors in the PRBS part, fraction
    pub ber: f32,
}

impl Signal {
    pub fn text(&self) -> String {
        format!("signalling {}: next {} bd, {} (BER {:.3})", if self.tx { "TX" } else { "RX" }, self.next_baud, self.coding, self.ber)
    }
}

/// Parse a 64-byte signalling packet (after the sync word)
pub fn parse_signal(p: &[u8], baud: f64) -> Option<Signal> {
    if p.len() != SIGNAL_LEN {
        return None;
    }
    let ber = |prbs: &[u8; 64]| p[..58].iter().zip(&prbs[6..]).map(|(a, b)| (a ^ b).count_ones()).sum::<u32>() as f32 / (58.0 * 8.0);
    let (rx, tx) = (ber(&SIGNAL_PRBS), ber(&SIGNAL_PRBS_TX));
    let flags: Vec<usize> = p[58..].iter().map(|b| (b.count_ones() > 4) as usize).collect();
    let speed = flags[0] << 2 | flags[1] << 1 | flags[2];
    let coding = flags[3] << 2 | flags[4] << 1 | flags[5];
    if rx.min(tx) > 0.2 || speed >= SIGNAL_SPEEDS.len() || coding >= SIGNAL_CODINGS.len() {
        return None;
    }
    Some(Signal { baud, tx: tx < rx, next_baud: SIGNAL_SPEEDS[speed], coding: SIGNAL_CODINGS[coding], ber: rx.min(tx) })
}

/// Line bits of a signalling packet (for tests): sync, PRBS, flags
pub fn signal_bits(tx: bool, speed_idx: usize, coding_idx: usize) -> Vec<u8> {
    let (sync, prbs) = if tx { (SIGNAL_SYNC_TX, &SIGNAL_PRBS_TX) } else { (SIGNAL_SYNC, &SIGNAL_PRBS) };
    let mut bits: Vec<u8> = (0..64).rev().map(|i| ((sync >> i) & 1) as u8).collect();
    let mut p: Vec<u8> = prbs[6..].to_vec();
    for k in 0..6 {
        let v = if k < 3 { (speed_idx >> (2 - k)) & 1 } else { (coding_idx >> (5 - k)) & 1 };
        p.push(if v == 1 { 0xFF } else { 0x00 });
    }
    for b in p {
        bits.extend((0..8).rev().map(|i| (b >> i) & 1));
    }
    bits
}

/// Printable text in a frame (runs of 4+ ASCII characters), for a one-line summary
pub fn ascii_runs(data: &[u8]) -> String {
    let mut out = Vec::new();
    let mut run = String::new();
    for &b in data.iter().chain(std::iter::once(&0u8)) {
        if (0x20..0x7f).contains(&b) {
            run.push(b as char);
        } else {
            if run.trim().len() >= 4 {
                out.push(run.trim().to_string());
            }
            run.clear();
        }
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Complex32;

    fn rng(seed: u64) -> impl FnMut() -> f64 {
        let mut s = seed | 1;
        move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            ((s >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        }
    }

    /// FM-modulate NRZ bits (Gaussian-shaped, BT 0.5) at `baud * (1 + ppm)`, add noise at
    /// `cn0` dB-Hz: complex baseband
    fn iq(bits: &[u8], fs: f64, baud: f64, ppm: f64, dev: f64, cn0: f64, foff: f64, seed: u64) -> Vec<Complex32> {
        let sps = fs / (baud * (1.0 + ppm * 1e-6));
        let n = (bits.len() as f64 * sps).ceil() as usize + 200;
        // Gaussian pulse BT 0.5
        let bt = 0.5;
        let sigma = (2.0f64.ln()).sqrt() / (2.0 * std::f64::consts::PI * bt) * sps;
        let mut bb = vec![0.0f64; n];
        let span = (3.0 * sigma + sps) as isize;
        for (k, &b) in bits.iter().enumerate() {
            let a = if b == 1 { 1.0 } else { -1.0 };
            let c = (k as f64 + 0.5) * sps + 100.0;
            for i in (c as isize - span).max(0)..(c as isize + span).min(n as isize) {
                let t = i as f64 - c;
                // rectangle of one bit convolved with the Gaussian
                let q = |x: f64| 0.5 * erf(x / (sigma * 2f64.sqrt()));
                bb[i as usize] += a * (q(t + sps / 2.0) - q(t - sps / 2.0));
            }
        }
        let mut u = rng(seed);
        let sig = (10f64.powf(-cn0 / 10.0) * fs / 2.0).sqrt();
        let mut ph = 0.3f64;
        bb.iter()
            .map(|&x| {
                ph += 2.0 * std::f64::consts::PI * (dev * x + foff) / fs;
                let (u1, u2) = (u(), u());
                let r = (-2.0 * u1.ln()).sqrt() * sig;
                Complex32::new((ph.cos() + r * (2.0 * std::f64::consts::PI * u2).cos()) as f32, (ph.sin() + r * (2.0 * std::f64::consts::PI * u2).sin()) as f32)
            })
            .collect()
    }

    fn discriminate(x: &[Complex32]) -> Vec<f32> {
        let mut last = Complex32::new(1.0, 0.0);
        x.iter()
            .map(|&v| {
                let d = (v * last.conj()).arg();
                last = v;
                d
            })
            .collect()
    }

    fn erf(x: f64) -> f64 {
        // Abramowitz-Stegun 7.1.26
        let t = 1.0 / (1.0 + 0.3275911 * x.abs());
        let y = 1.0 - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496735) * t + 0.254829592) * t * (-x * x).exp();
        if x >= 0.0 { y } else { -y }
    }

    fn frame(v: Variant, size: usize, k: u8) -> Vec<u8> {
        let mut u = rng(1000 + 2 * k as u64);
        let mut f: Vec<u8> = (0..size).map(|_| (u() * 256.0) as u8).collect();
        f[0] = k;
        let txt = b"HG1NMHH HUNITY test";
        f[3..3 + txt.len()].copy_from_slice(txt);
        set_crc(v, &mut f);
        f
    }

    #[test]
    fn ra_roundtrip_and_corrections() {
        for size in [126usize, 128, 256] {
            let f: Vec<u8> = (0..size).map(|i| (i * 37 + 11) as u8).collect();
            let coded = ra_encode_bytes(&f);
            assert_eq!(coded.len(), coded_size(size));
            let mut soft: Vec<f32> = coded.iter().flat_map(|b| (0..8).rev().map(move |i| if (b >> i) & 1 == 1 { 1.0 } else { -1.0 })).collect();
            // 6 % of the coded bits flipped
            let mut u = rng(size as u64);
            let mut flips = 0;
            for s in soft.iter_mut() {
                if u() < 0.06 {
                    *s = -*s * 0.5;
                    flips += 1;
                }
            }
            let (got, errors) = ra_decode_soft(&soft, size);
            assert_eq!(got, f, "{size}");
            assert_eq!(errors, flips);
        }
        assert_eq!(coded_size(126), 252);
        assert_eq!(coded_size(128), 260);
        assert_eq!(coded_size(256), 514);
    }

    #[test]
    fn crcs() {
        // CRC-16/CCITT-FALSE and CRC-16/ARC check values
        assert_eq!(crc16_ccitt_false(b"123456789".iter().copied()), 0x29B1);
        assert_eq!(crc16_arc(b"123456789"), 0xBB3D);
        let f = frame(Variant::Mrc100, 126, 1);
        assert_eq!(crc_ok(Variant::Mrc100, &f), Some(true));
        let mut g = f.clone();
        g[50] ^= 4;
        assert_eq!(crc_ok(Variant::Mrc100, &g), Some(false));
    }

    fn signal(v: Variant, baud: f64, size: usize, n: usize, ppm: f64, cn0: f64, foff: f64, inv: bool, seed: u64) -> (Vec<Complex32>, Vec<Vec<u8>>) {
        signal_from(0, v, baud, size, n, ppm, cn0, foff, inv, seed)
    }

    fn signal_from(k0: usize, v: Variant, baud: f64, size: usize, n: usize, ppm: f64, cn0: f64, foff: f64, inv: bool, seed: u64) -> (Vec<Complex32>, Vec<Vec<u8>>) {
        let mut bits = Vec::new();
        let mut want = Vec::new();
        for k in k0..k0 + n {
            let f = frame(v, size, k as u8);
            bits.extend(frame_bits(v, &f, 48));
            want.push(f);
        }
        bits.extend((0..64).map(|k| (k % 2) as u8));
        let dev = if inv { -baud / 4.0 } else { baud / 4.0 };
        (iq(&bits, 48_000.0, baud, ppm, dev, cn0, foff, seed), want)
    }

    fn run(v: Variant, baud: f64, size: usize, n: usize, ppm: f64, cn0: f64, foff: f64, inv: bool, seed: u64) -> (SmogDecoder, Vec<Vec<u8>>) {
        let (x, want) = signal(v, baud, size, n, ppm, cn0, foff, inv, seed);
        let mut dec = SmogDecoder::new(48_000.0, v);
        for c in x.chunks(1000) {
            dec.process_iq(c);
        }
        (dec, want)
    }

    #[test]
    #[ignore]
    fn ra_awgn() {
        let f: Vec<u8> = (0..126).map(|i| (i * 37 + 11) as u8).collect();
        let coded = ra_encode_bytes(&f);
        let mut u = rng(3);
        for ebn0 in [0.0f64, 1.0, 2.0, 3.0, 4.0, 6.0] {
            let sigma = (1.0 / (2.0 * 0.5 * 10f64.powf(ebn0 / 10.0))).sqrt();
            let mut good = 0;
            let mut raw = 0;
            for _ in 0..50 {
                let soft: Vec<f32> = coded.iter().flat_map(|b| (0..8).rev().map(move |i| if (b >> i) & 1 == 1 { 1.0f64 } else { -1.0 })).map(|x| {
                    let (u1, u2) = (u(), u());
                    (x + sigma * (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()) as f32
                }).collect();
                let (got, e) = ra_decode_soft(&soft, 126);
                raw += e;
                good += (got == f) as usize;
            }
            println!("Eb/N0 {ebn0}: {good}/50 raw BER {:.3}", raw as f64 / (50.0 * 2016.0));
        }
    }

    /// Frames decoded vs Eb/N0 (`cargo test --release -p sh-dsp smog::tests::sweep -- --ignored --nocapture`).
    /// 2026-12-25: all four rates 10 / 10 at 8 dB (1250 bd: 5 / 10), 0 at 6 dB; a carrier offset of
    /// 20 % of the bit rate changes nothing.
    #[test]
    #[ignore]
    fn sweep() {
        for baud in RATES {
            for eb in [4.0, 6.0, 8.0, 10.0] {
                for foff in [0.0, 0.2 * baud] {
                    let (dec, want) = run(Variant::Mrc100, baud, 126, 10, 0.0, 10.0 * baud.log10() + eb, foff, false, 5);
                    let ok = dec.frames.iter().filter(|f| want.contains(&f.data)).count();
                    println!("{baud} bd Eb/N0 {eb} foff {foff}: {ok}/10 bad {} syncs {:?}", dec.bad, dec.syncs());
                }
            }
        }
    }

    #[test]
    fn discriminator_input() {
        // the audio path (SatNOGS / a radio's discriminator): every rate at a good SNR
        for baud in RATES {
            let (x, want) = signal(Variant::Mrc100, baud, 126, 4, 100.0, 10.0 * baud.log10() + 30.0, 200.0, false, 21);
            let mut dec = SmogDecoder::new(48_000.0, Variant::Mrc100);
            for c in discriminate(&x).chunks(960) {
                dec.process(c);
            }
            let got: Vec<Vec<u8>> = dec.frames.iter().map(|f| f.data.clone()).collect();
            assert_eq!(got, want, "{baud} bd");
        }
    }

    #[test]
    fn hunity_all_rates_clean() {
        for baud in RATES {
            let (dec, want) = run(Variant::Mrc100, baud, 126, 4, 0.0, 90.0, 0.0, false, 3);
            let got: Vec<Vec<u8>> = dec.frames.iter().map(|f| f.data.clone()).collect();
            assert_eq!(got, want, "{baud} bd");
            assert!(dec.frames.iter().all(|f| f.baud == baud), "{baud} bd");
            assert_eq!(dec.last_baud, baud);
        }
    }

    #[test]
    fn hunity_noise_offset_drift_inverted() {
        // C/N0 for Eb/N0 ~ 12 dB at each rate (FM discriminator: no coherent gain), a carrier
        // offset of 40 % of the deviation's span, the bit clock 300 ppm off, inverted spectrum
        for (i, baud) in RATES.into_iter().enumerate() {
            let cn0 = 10.0 * baud.log10() + 12.0;
            let foff = 0.4 * baud / 2.0;
            let (dec, want) = run(Variant::Mrc100, baud, 126, 8, 300.0, cn0, foff, i % 2 == 1, 11 + i as u64);
            let ok = dec.frames.iter().filter(|f| want.contains(&f.data)).count();
            assert!(ok >= 7, "{baud} bd: {ok} of 8 (bad {}, syncs {:?})", dec.bad, dec.syncs());
            assert!(dec.frames.iter().all(|f| want.contains(&f.data)), "{baud} bd: a wrong frame passed");
        }
    }

    #[test]
    fn fec_corrects_bit_errors() {
        // noisy enough that the raw bits have errors the RA code corrects
        let baud = 2500.0;
        let (dec, want) = run(Variant::Mrc100, baud, 126, 8, 0.0, 10.0 * baud.log10() + 9.0, 0.0, false, 5);
        let ok = dec.frames.iter().filter(|f| want.contains(&f.data)).count();
        let corrected: usize = dec.frames.iter().map(|f| f.corrected).sum();
        assert!(ok >= 6, "{ok} of 8 (bad {})", dec.bad);
        assert!(corrected > 0, "no bit errors to correct: the test is too easy");
    }

    #[test]
    fn smog1_and_smogp_framings() {
        for (v, size) in [(Variant::Smog1, 128), (Variant::Smog1, 256), (Variant::SmogP, 128), (Variant::SmogP, 256)] {
            let (dec, want) = run(v, 5000.0, size, 3, 100.0, 80.0, 300.0, false, 9);
            let got: Vec<Vec<u8>> = dec.frames.iter().map(|f| f.data.clone()).collect();
            assert_eq!(got, want, "{v:?} {size}");
        }
    }

    #[test]
    fn rate_changes_mid_pass() {
        // a signalling packet, then 2500 bd frames, then 12500 bd: each at its own rate
        let fs = 48_000.0;
        let mut x = Vec::new();
        let mut sig = signal_bits(true, 2, 4);
        sig.splice(0..0, (0..48).map(|k| (k % 2) as u8));
        x.extend(iq(&sig, fs, 1250.0, 0.0, 312.5, 70.0, 100.0, 1));
        let (a, wa) = signal(Variant::Mrc100, 2500.0, 126, 3, 50.0, 70.0, 100.0, false, 2);
        let (b, wb) = signal_from(3, Variant::Mrc100, 12500.0, 126, 3, 50.0, 80.0, 100.0, false, 3);
        x.extend(a);
        x.extend(b);
        let mut dec = SmogDecoder::new(fs, Variant::Mrc100);
        for c in x.chunks(4096) {
            dec.process_iq(c);
        }
        let got: Vec<(f64, Vec<u8>)> = dec.frames.iter().map(|f| (f.baud, f.data.clone())).collect();
        let want: Vec<(f64, Vec<u8>)> = wa.into_iter().map(|f| (2500.0, f)).chain(wb.into_iter().map(|f| (12500.0, f))).collect();
        assert_eq!(got, want);
        assert_eq!(dec.last_baud, 12500.0);
        assert_eq!(dec.signals.len(), 1);
        let s = &dec.signals[0];
        assert_eq!((s.tx, s.next_baud, s.coding), (true, 2500.0, "RA (514, 256)"));
        assert!(s.text().contains("next 2500 bd"));
    }

    /// CPU cost (`cargo test --release -p sh-dsp smog::tests::bench -- --ignored --nocapture`)
    #[test]
    #[ignore]
    fn bench() {
        let fs = 48_000.0;
        let (x, _) = signal(Variant::Mrc100, 5000.0, 126, 40, 0.0, 60.0, 0.0, false, 1);
        let secs = x.len() as f64 / fs;
        let mut dec = SmogDecoder::new(fs, Variant::Mrc100);
        let t = std::time::Instant::now();
        for c in x.chunks(4096) {
            dec.process_iq(c);
        }
        let iq = t.elapsed().as_secs_f64();
        let d = discriminate(&x);
        let mut dec2 = SmogDecoder::new(fs, Variant::Mrc100);
        let t = std::time::Instant::now();
        for c in d.chunks(4096) {
            dec2.process(c);
        }
        let disc = t.elapsed().as_secs_f64();
        println!("{secs:.1} s of signal: IQ {:.1} ms ({:.2} % of real time), discriminator {:.1} ms; {} frames", iq * 1e3, 100.0 * iq / secs, disc * 1e3, dec.frames.len());
    }

    #[test]
    fn noise_alone_gives_nothing() {
        let fs = 48_000.0;
        let mut u = rng(77);
        let x: Vec<Complex32> = (0..(fs as usize * 20)).map(|_| Complex32::new((u() * 2.0 - 1.0) as f32, (u() * 2.0 - 1.0) as f32)).collect();
        let d = discriminate(&x);
        for v in [Variant::Mrc100, Variant::Smog1, Variant::SmogP] {
            let mut dec = SmogDecoder::new(fs, v);
            for c in d.chunks(960) {
                dec.process(c);
            }
            assert_eq!(dec.frames.len(), 0, "{v:?}");
            let mut dec = SmogDecoder::new(fs, v);
            for c in x.chunks(960) {
                dec.process_iq(c);
            }
            assert_eq!(dec.frames.len(), 0, "{v:?}");
        }
    }

    #[test]
    fn variant_names() {
        assert_eq!(Variant::parse("hunity"), Some(Variant::Mrc100));
        assert_eq!(Variant::parse("SMOG-1"), Some(Variant::Smog1));
        assert_eq!(Variant::parse("atl-1"), Some(Variant::SmogP));
        assert_eq!(ascii_runs(b"\x01\x02HG1NMHH\x00ab\x00HUNITY sat"), "HG1NMHH HUNITY sat");
    }
}

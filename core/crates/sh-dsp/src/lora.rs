//! LoRa (Semtech chirp spread spectrum) receiver, for the amateur LoRa cubesats (NORBY, NORBY-2,
//! MULE-4T, TRISAT ...: BW 250 kHz, SF10, CR 4/5, sync word 0x12, explicit header with CRC).
//!
//! Input: complex baseband IQ centred on the signal at any rate of at least the LoRa bandwidth.
//! Front end: /2 decimation stages down to 2-4x the bandwidth; the symbol windows are then
//! taken at exactly one sample per chip by a windowed-sinc polyphase interpolator, at any
//! fractional position and chip rate (timing offset, clock offset / Doppler of the chip rate).
//!
//! Synchronisation (one sample per chip, N = 2^SF samples per symbol):
//! - search: consecutive N-sample windows are dechirped and FFT'd; a preamble is a run of windows
//!   whose peak stays in the same bin. Then the SFD (2.25 down-chirps) is looked for with the
//!   up-chirp as reference.
//! - the up-chirp peak sits at CFO + STO, the down-chirp peak at CFO - STO (in bins): their sum
//!   and difference give the integer CFO and the symbol timing (the smaller CFO of the two
//!   candidates N/2 apart is taken).
//! - fine estimates: the fractional CFO from the phase advance between symbols, then the
//!   preamble (and the down-chirp) spectra are added coherently and their peaks interpolated:
//!   half their difference is the fractional timing offset, which is removed by moving the
//!   windows (at one sample per chip a fractional timing error splits every symbol at its
//!   frequency wrap into two parts of different phase and costs several dB).
//! - payload symbols: dechirp, rotate by the remaining offset, FFT, argmax. Decision-directed
//!   loops follow the carrier (peak position) and the timing (phase step at the wrap) through
//!   the frame: Doppler residue, clock offset.
//!
//! The coding chain (symbol mapping, Gray code, diagonal interleaver, Hamming 4/5 .. 4/8,
//! whitening, explicit header and its checksum, payload CRC-16, low data rate optimisation) is a
//! port of gr-lora_sdr by Joachim Tapparel et al., EPFL Telecommunication Circuits Laboratory
//! (https://github.com/tapparelj/gr-lora_sdr, GPL-3.0), which interoperates with Semtech SX12xx
//! chips. The same chain in reverse is the modulator (`modulate`), used by the tests and by the
//! lab signal generator.

use crate::filter::{dot_c, lowpass, FirDecim};
use crate::Complex32;
use rustfft::{Fft, FftPlanner};
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::sync::Arc;

/// LoRa modem settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoraParams {
    /// Bandwidth = chip rate (Hz): 7.8 kHz .. 500 kHz
    pub bw: f64,
    /// Spreading factor 7..12
    pub sf: u8,
    /// Coding rate 1..4 = 4/5 .. 4/8 (the explicit header carries the real one; this is the
    /// transmit setting and the default shown before a frame is heard)
    pub cr: u8,
    /// Sync word (0x12 private networks and the amateur satellites, 0x34 LoRaWAN). None: any.
    pub sync_word: Option<u8>,
    /// Low data rate optimisation; None: on when a symbol lasts more than 16 ms (the rule of
    /// the Semtech chips' automatic setting)
    pub ldro: Option<bool>,
    /// Preamble length in symbols (transmit side; the receiver takes any length of 5 or more)
    pub preamble: usize,
}

impl Default for LoraParams {
    /// NORBY / NORBY-2 / MULE-4T / TRISAT: BW 250 kHz, SF10, CR 4/5, sync word 0x12
    fn default() -> Self {
        LoraParams { bw: 250_000.0, sf: 10, cr: 1, sync_word: Some(0x12), ldro: None, preamble: 8 }
    }
}

impl LoraParams {
    pub fn n(&self) -> usize {
        1 << self.sf
    }
    /// Symbol time, seconds
    pub fn symbol_s(&self) -> f64 {
        self.n() as f64 / self.bw
    }
    pub fn ldro_on(&self) -> bool {
        self.ldro.unwrap_or(self.symbol_s() > 0.016)
    }
    /// "SF10/250k" style label
    pub fn label(&self) -> String {
        let k = self.bw / 1000.0;
        let k = if (k - k.round()).abs() < 0.01 { format!("{}", k.round()) } else { format!("{k:.1}") };
        format!("SF{}/{}k", self.sf, k)
    }
}

/// One received LoRa frame (explicit header decoded).
#[derive(Debug, Clone, PartialEq)]
pub struct LoraFrame {
    pub payload: Vec<u8>,
    pub has_crc: bool,
    /// true when the payload CRC is right (or the frame has no CRC)
    pub crc_ok: bool,
    /// Coding rate from the header, 1..4 = 4/5 .. 4/8
    pub cr: u8,
    pub sf: u8,
    pub bw: f64,
    /// Average signal-to-noise ratio over the frame, in the LoRa bandwidth
    pub snr_db: f32,
    /// Carrier offset found on the preamble
    pub cfo_hz: f32,
}

// ---------------------------------------------------------------------------------------------
// Coding chain (gr-lora_sdr)

/// The whitening sequence (LFSR x^8 + x^6 + x^5 + x^4 + 1, seed 0xFF), as gr-lora_sdr's table.
fn whitening_seq() -> [u8; 255] {
    let mut s = [0u8; 255];
    let mut r: u8 = 0xFF;
    for v in s.iter_mut() {
        *v = r;
        let fb = ((r & 0xB8).count_ones() & 1) as u8;
        r = (r << 1) | fb;
    }
    s
}

/// CRC-16 as the LoRa payload CRC (CCITT polynomial, init 0)
fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        let mut x = b;
        for _ in 0..8 {
            if ((crc & 0x8000) >> 8) as u8 ^ (x & 0x80) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
            x <<= 1;
        }
    }
    crc
}

/// The LoRa payload CRC: CRC-16 of all but the last two bytes, XOR the last two.
fn payload_crc(p: &[u8]) -> u16 {
    if p.len() < 2 {
        return 0;
    }
    let n = p.len();
    crc16(&p[..n - 2]) ^ p[n - 1] as u16 ^ ((p[n - 2] as u16) << 8)
}

/// Explicit header checksum (5 bits) of the three header nibbles
fn header_checksum(h: &[u8]) -> u8 {
    let b = |n: usize, bit: u8| (h[n] >> bit) & 1;
    let c4 = b(0, 3) ^ b(0, 2) ^ b(0, 1) ^ b(0, 0);
    let c3 = b(0, 3) ^ b(1, 3) ^ b(1, 2) ^ b(1, 1) ^ b(2, 0);
    let c2 = b(0, 2) ^ b(1, 3) ^ b(1, 0) ^ b(2, 3) ^ b(2, 1);
    let c1 = b(0, 1) ^ b(1, 2) ^ b(1, 0) ^ b(2, 2) ^ b(2, 1) ^ b(2, 0);
    let c0 = b(0, 0) ^ b(1, 1) ^ b(2, 3) ^ b(2, 2) ^ b(2, 1) ^ b(2, 0);
    (c4 << 4) | (c3 << 3) | (c2 << 2) | (c1 << 1) | c0
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Header {
    len: usize,
    cr: u8,
    has_crc: bool,
}

fn parse_header(n: &[u8]) -> Option<Header> {
    let len = ((n[0] as usize) << 4) | n[1] as usize;
    let has_crc = n[2] & 1 == 1;
    let cr = n[2] >> 1;
    let chk = ((n[3] & 1) << 4) | n[4];
    if chk != header_checksum(n) || len == 0 || !(1..=4).contains(&cr) {
        return None;
    }
    Some(Header { len, cr, has_crc })
}

/// Hamming decoding of one codeword (`cr` 1..4, cw_len = cr + 4 bits, MSB first)
fn hamming_dec(cw: u8, cr: u8) -> u8 {
    let len = cr as u32 + 4;
    let mut c = [false; 8];
    for (i, v) in c.iter_mut().enumerate().take(len as usize) {
        *v = (cw >> (len - 1 - i as u32)) & 1 == 1;
    }
    let correct = match cr {
        4 => cw.count_ones() % 2 == 1, // even parity over all 8: 0 or 2 errors, leave it
        3 => true,
        _ => false, // 4/5, 4/6: detection only
    };
    if correct {
        let s0 = c[0] ^ c[1] ^ c[2] ^ c[4];
        let s1 = c[1] ^ c[2] ^ c[3] ^ c[5];
        let s2 = c[0] ^ c[1] ^ c[3] ^ c[6];
        match s0 as u8 | (s1 as u8) << 1 | (s2 as u8) << 2 {
            5 => c[0] = !c[0],
            7 => c[1] = !c[1],
            3 => c[2] = !c[2],
            6 => c[3] = !c[3],
            _ => {}
        }
    }
    (c[3] as u8) << 3 | (c[2] as u8) << 2 | (c[1] as u8) << 1 | c[0] as u8
}

fn hamming_enc(nib: u8, cr: u8) -> u8 {
    // gr-lora_sdr's data_bin (MSB first): d[0] = bit 3 ... d[3] = bit 0
    let d = [(nib >> 3) & 1, (nib >> 2) & 1, (nib >> 1) & 1, nib & 1];
    if cr == 1 {
        let p4 = d[0] ^ d[1] ^ d[2] ^ d[3];
        return d[3] << 4 | d[2] << 3 | d[1] << 2 | d[0] << 1 | p4;
    }
    let p0 = d[3] ^ d[2] ^ d[1];
    let p1 = d[2] ^ d[1] ^ d[0];
    let p2 = d[3] ^ d[2] ^ d[0];
    let p3 = d[3] ^ d[1] ^ d[0];
    (d[3] << 7 | d[2] << 6 | d[1] << 5 | d[0] << 4 | p0 << 3 | p1 << 2 | p2 << 1 | p3) >> (4 - cr)
}

/// One interleaver block of demodulated symbols (argmax values) -> `sf_app` nibbles.
/// `reduced`: header block or LDRO (sf - 2 bits per symbol).
fn decode_block(raw: &[u16], sf: usize, reduced: bool, cr: u8) -> Vec<u8> {
    let n = 1i64 << sf;
    let sf_app = if reduced { sf - 2 } else { sf };
    let cw_len = raw.len();
    let mut deint = vec![0u8; sf_app];
    for (i, &r) in raw.iter().enumerate() {
        let mut v = ((r as i64 - 1).rem_euclid(n)) as u32;
        if reduced {
            v /= 4;
        }
        let g = v ^ (v >> 1);
        for j in 0..sf_app {
            let bit = ((g >> (sf_app - 1 - j)) & 1) as u8;
            let row = (i as i64 - j as i64 - 1).rem_euclid(sf_app as i64) as usize;
            deint[row] |= bit << (cw_len - 1 - i);
        }
    }
    deint.iter().map(|&cw| hamming_dec(cw, cr)).collect()
}

/// The inverse of `decode_block`: `sf_app` codeword nibbles -> cw_len chirp values.
fn encode_block(nibs: &[u8], sf: usize, reduced: bool, cr: u8) -> Vec<u16> {
    let n = 1u32 << sf;
    let sf_app = if reduced { sf - 2 } else { sf };
    let cw_len = cr as usize + 4;
    let cws: Vec<u8> = (0..sf_app).map(|i| hamming_enc(*nibs.get(i).unwrap_or(&0), cr)).collect();
    let mut out = Vec::with_capacity(cw_len);
    for i in 0..cw_len {
        let mut row = vec![0u8; sf];
        for j in 0..sf_app {
            let cw = cws[(i as i64 - j as i64 - 1).rem_euclid(sf_app as i64) as usize];
            row[j] = (cw >> (cw_len - 1 - i)) & 1;
        }
        if reduced {
            row[sf_app] = row[..sf_app].iter().sum::<u8>() & 1;
        }
        let v = row.iter().fold(0u32, |a, &b| (a << 1) | b as u32);
        // Gray decoding, then the shift of 1
        let mut g = v;
        for j in 1..sf {
            g ^= v >> j;
        }
        out.push(((g + 1) % n) as u16);
    }
    out
}

/// Payload chirp values (after the SFD) for `payload` with an explicit header.
pub fn encode(p: &LoraParams, payload: &[u8], has_crc: bool) -> Vec<u16> {
    assert!(!payload.is_empty() && payload.len() < 256);
    let sf = p.sf as usize;
    let cr = p.cr.clamp(1, 4);
    let ws = whitening_seq();
    let len = payload.len();
    let mut nibs = vec![(len >> 4) as u8, (len & 15) as u8, (cr << 1) | has_crc as u8];
    let chk = header_checksum(&nibs);
    nibs.push(chk >> 4);
    nibs.push(chk & 15);
    for (i, &b) in payload.iter().enumerate() {
        let w = b ^ ws[i];
        nibs.push(w & 15);
        nibs.push(w >> 4);
    }
    if has_crc {
        let c = payload_crc(payload);
        for k in 0..4 {
            nibs.push(((c >> (4 * k)) & 15) as u8);
        }
    }
    let ldro = p.ldro_on();
    let mut syms = encode_block(&nibs[..(sf - 2).min(nibs.len())], sf, true, 4);
    let mut rest = &nibs[(sf - 2).min(nibs.len())..];
    let sf_app = if ldro { sf - 2 } else { sf };
    while !rest.is_empty() {
        let k = sf_app.min(rest.len());
        syms.extend(encode_block(&rest[..k], sf, ldro, cr));
        rest = &rest[k..];
    }
    syms
}

/// One chirp's phase at chip time `u` (0..N): an up-chirp carrying `id`, or the plain down-chirp.
fn chirp_phase(u: f64, n: f64, id: Option<f64>) -> f64 {
    match id {
        Some(id) => {
            let fold = if u >= n - id { u } else { 0.0 };
            2.0 * PI * (u * u / (2.0 * n) + (id / n - 0.5) * u - fold)
        }
        None => -2.0 * PI * (u * u / (2.0 * n) - 0.5 * u),
    }
}

/// A complete LoRa packet (preamble, sync word, SFD, payload) sampled at `fs` (>= bw; an
/// integer multiple is cleanest). `clock_ppm` makes the chip rate that much faster (a
/// transmitter clock offset or the satellite's Doppler). Unit amplitude, no carrier offset.
pub fn modulate(p: &LoraParams, payload: &[u8], has_crc: bool, fs: f64, clock_ppm: f64) -> Vec<Complex32> {
    let n = p.n() as f64;
    let sw = p.sync_word.unwrap_or(0x12);
    // (start chip, length, id) segments; id None = down-chirp
    let mut seg: Vec<(f64, f64, Option<f64>)> = Vec::new();
    let mut t = 0.0;
    for _ in 0..p.preamble {
        seg.push((t, n, Some(0.0)));
        t += n;
    }
    for v in [((sw >> 4) as f64) * 8.0, ((sw & 15) as f64) * 8.0] {
        seg.push((t, n, Some(v)));
        t += n;
    }
    seg.push((t, n, None));
    seg.push((t + n, n, None));
    seg.push((t + 2.0 * n, n / 4.0, None));
    t += 2.25 * n;
    for s in encode(p, payload, has_crc) {
        seg.push((t, n, Some(s as f64)));
        t += n;
    }
    let chips_per_sample = p.bw * (1.0 + clock_ppm * 1e-6) / fs;
    let total = (t / chips_per_sample).floor() as usize;
    let mut out = Vec::with_capacity(total);
    let mut k = 0;
    for m in 0..total {
        let c = m as f64 * chips_per_sample;
        while k + 1 < seg.len() && c >= seg[k + 1].0 {
            k += 1;
        }
        let (st, _, id) = seg[k];
        let ph = chirp_phase(c - st, n, id);
        out.push(Complex32::new(ph.cos() as f32, ph.sin() as f32));
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Front end: /2 decimation to 2-4x the bandwidth, then interpolation at the chip instants

const PHASES: usize = 256;

/// Windowed-sinc interpolator (polyphase table): a sample at any fractional position, low-pass
/// filtered to the LoRa bandwidth (so that one sample per chip does not alias).
struct Interp {
    l: usize,
    table: Vec<f32>,
}

impl Interp {
    fn new(fs: f64, cutoff: f64, transition: f64) -> Self {
        let l = (((5.5 * fs / transition).ceil() as usize).clamp(8, 256) + 1) & !1;
        let fc = cutoff / fs;
        let half = l as f64 / 2.0;
        let mut table = Vec::with_capacity((PHASES + 1) * l);
        for p in 0..=PHASES {
            let frac = p as f64 / PHASES as f64;
            let row: Vec<f64> = (0..l)
                .map(|j| {
                    let x = frac + half - 1.0 - j as f64;
                    let sinc = if x.abs() < 1e-9 { 2.0 * fc } else { (2.0 * PI * fc * x).sin() / (PI * x) };
                    let w = if x.abs() >= half { 0.0 } else { 0.42 + 0.5 * (PI * x / half).cos() + 0.08 * (2.0 * PI * x / half).cos() };
                    sinc * w
                })
                .collect();
            let s: f64 = row.iter().sum();
            table.extend(row.iter().map(|v| (v / s) as f32));
        }
        Interp { l, table }
    }
}

// ---------------------------------------------------------------------------------------------
// Receiver

/// Windows in a row with the same peak bin that make a preamble
const MIN_RUN: usize = 4;
/// Peak over the average bin power for a chirp to count (about 10 dB)
const PEAK_RATIO: f32 = 10.0;
/// Windows after the last preamble window in which the SFD must show up
const HUNT_WINDOWS: usize = 7;
/// Look-ahead (symbols) before a search window is examined
const LOOKAHEAD: f64 = 5.0;

struct Hunt {
    k_up: usize,
    left: usize,
    /// best down-chirp window: (position, bin, power)
    best: Option<(f64, usize, f32)>,
}

struct FrameRx {
    /// first payload symbol (input sample position) and samples per chip in this frame
    start: f64,
    r: f64,
    /// timing correction (chips) and its rate (chips per symbol)
    tau: f64,
    tvel: f64,
    /// spectrum offset (bins) and its rate
    delta: f64,
    vel: f64,
    raw: Vec<u16>,
    nsym: usize,
    hdr: Option<Header>,
    nibbles: Vec<u8>,
    snr_acc: f64,
    cfo_hz: f32,
}

impl FrameRx {
    fn at(&self, i: usize, n: usize) -> f64 {
        self.start + (i as f64 * n as f64 + self.tau) * self.r
    }
}

pub struct LoraDecoder {
    p: LoraParams,
    n: usize,
    stages: Vec<FirDecim>,
    interp: Interp,
    /// rate after the /2 stages; samples per chip there (with the clock offset)
    fr: f64,
    r: f64,
    clock_ppm: f64,
    carrier_hz: f64,
    a: Vec<Complex32>,
    b: Vec<Complex32>,
    /// decimated input; buf[0] is sample number `base`
    buf: Vec<Complex32>,
    base: u64,
    /// next search window (sample position)
    pos: f64,
    fft: Arc<dyn Fft<f32>>,
    scratch: Vec<Complex32>,
    work: Vec<Complex32>,
    pre: Vec<Complex32>,
    pw: Vec<f32>,
    up: Vec<Complex32>,
    down: Vec<Complex32>,
    run: usize,
    run_bin: usize,
    hunt: Option<Hunt>,
    frame: Option<FrameRx>,
    ws: [u8; 255],
    pub frames: VecDeque<LoraFrame>,
    /// frames with a good CRC (or without one)
    pub count: u64,
    pub bad_crc: u64,
    /// preambles + SFD found whose header checksum failed
    pub bad_header: u64,
    /// SFDs found with another sync word (another network on the channel)
    pub other_sync: u64,
    pub last_snr: Option<f32>,
    pub last_cfo: Option<f32>,
}

fn circ(a: usize, b: usize, n: usize) -> usize {
    let d = (a + n - b) % n;
    d.min(n - d)
}

/// x mod n into (-n/2, n/2]
fn signed(x: f64, n: f64) -> f64 {
    let r = x.rem_euclid(n);
    if r > n / 2.0 {
        r - n
    } else {
        r
    }
}

fn wrap1(x: f64) -> f64 {
    x - x.round()
}

/// Interpolated peak position from the magnitudes around the largest of `m[1..len-1]` (exact for
/// a tone in a rectangular window): (index, fraction -0.5..0.5)
fn peak_frac(m: &[f64]) -> (usize, f64) {
    let c = (1..m.len() - 1).fold(1, |b, i| if m[i] > m[b] { i } else { b });
    let f = if m[c] <= 0.0 {
        0.0
    } else if m[c + 1] > m[c - 1] {
        m[c + 1] / (m[c] + m[c + 1])
    } else {
        -m[c - 1] / (m[c] + m[c - 1])
    };
    (c, f)
}

impl LoraDecoder {
    /// `fs`: rate of the IQ given to `process` (at least `p.bw`).
    pub fn new(fs: f64, p: LoraParams) -> Self {
        let n = p.n();
        let bw = p.bw;
        let fft = FftPlanner::<f32>::new().plan_fft_forward(n);
        let up: Vec<Complex32> = (0..n)
            .map(|i| {
                let ph = chirp_phase(i as f64, n as f64, Some(0.0));
                Complex32::new(ph.cos() as f32, ph.sin() as f32)
            })
            .collect();
        let down: Vec<Complex32> = up.iter().map(|c| c.conj()).collect();
        let mut f = fs;
        let mut stages = Vec::new();
        // /2 stages while the rate stays at 2x the bandwidth or more; each keeps +-0.6 bw clean
        while f / 2.0 >= 2.0 * bw {
            let pass = 0.6 * bw;
            let stop = f / 2.0 - pass;
            stages.push(FirDecim::new(lowpass((pass + stop) / 2.0, stop - pass, f), 2));
            f /= 2.0;
        }
        let transition = (0.2 * bw).min((f - bw).max(0.1 * bw));
        LoraDecoder {
            p,
            n,
            stages,
            interp: Interp::new(f, 0.5 * bw, transition),
            fr: f,
            r: f / bw,
            clock_ppm: 0.0,
            carrier_hz: 0.0,
            a: Vec::new(),
            b: Vec::new(),
            buf: Vec::new(),
            base: 0,
            pos: 0.0,
            scratch: vec![Complex32::new(0.0, 0.0); fft.get_inplace_scratch_len()],
            fft,
            work: vec![Complex32::new(0.0, 0.0); n],
            pre: vec![Complex32::new(0.0, 0.0); n],
            pw: vec![0.0; n],
            up,
            down,
            run: 0,
            run_bin: 0,
            hunt: None,
            frame: None,
            ws: whitening_seq(),
            frames: VecDeque::new(),
            count: 0,
            bad_crc: 0,
            bad_header: 0,
            other_sync: 0,
            last_snr: None,
            last_cfo: None,
        }
    }

    pub fn params(&self) -> LoraParams {
        self.p
    }

    /// Clock offset of the transmitter (ppm, + = faster chips), e.g. the satellite's Doppler
    /// over the carrier frequency, which the tracker removes from the carrier but not from the
    /// chip rate.
    pub fn set_clock_ppm(&mut self, ppm: f64) {
        self.clock_ppm = ppm;
        self.r = self.fr / (self.p.bw * (1.0 + ppm * 1e-6));
    }

    /// Carrier frequency (Hz) and the Doppler shift the tracker already removed: the chip rate
    /// is scaled by the same ratio, and each frame adds its own carrier offset to it (the
    /// transmitter's and the receiver's crystal move the carrier and the clock together).
    pub fn set_rf(&mut self, carrier_hz: f64, doppler_hz: f64) {
        self.carrier_hz = carrier_hz;
        if carrier_hz > 0.0 {
            self.set_clock_ppm(doppler_hz / carrier_hz * 1e6);
        }
    }

    /// A frame is being received (sync found)
    pub fn busy(&self) -> bool {
        self.frame.is_some()
    }

    pub fn process(&mut self, x: &[Complex32]) {
        if self.stages.is_empty() {
            self.buf.extend_from_slice(x);
        } else {
            self.a.clear();
            self.a.extend_from_slice(x);
            for st in self.stages.iter_mut() {
                self.b.clear();
                st.process(&self.a, &mut self.b);
                std::mem::swap(&mut self.a, &mut self.b);
            }
            self.buf.extend_from_slice(&self.a);
        }
        let n = self.n as f64;
        let h = self.interp.l as f64;
        loop {
            let end = (self.base + self.buf.len() as u64) as f64;
            if let Some(mut fr) = self.frame.take() {
                // a little extra for the timing loop
                if fr.at(fr.raw.len() + 1, self.n) + 2.0 * fr.r + h > end {
                    self.frame = Some(fr);
                    break;
                }
                if self.frame_symbol(&mut fr) {
                    self.frame = Some(fr);
                }
                continue;
            }
            if self.pos + LOOKAHEAD * n * self.r + h > end {
                break;
            }
            self.search_window();
        }
        // keep the history a re-alignment can reach back to
        let keep = (self.p.preamble.max(8) as f64 + 12.0) * n * self.r + h;
        let from = match &self.frame {
            Some(fr) => fr.start.min(self.pos) - keep,
            None => self.pos - keep,
        };
        if from > self.base as f64 {
            let d = ((from as u64 - self.base) as usize).min(self.buf.len());
            self.buf.drain(..d);
            self.base += d as u64;
        }
    }

    fn avail(&self, at: f64, r: f64) -> bool {
        let h = (self.interp.l / 2) as f64;
        at - h >= self.base as f64 && at + (self.n as f64 + 1.0) * r + h < (self.base + self.buf.len() as u64) as f64
    }

    /// N chip-spaced samples from `at` (r samples per chip), dechirped (up-chirp detection
    /// with the down-chirp, or the reverse) and rotated by `delta` bins, then the FFT. The
    /// dechirped samples stay in `pre`, the bin powers in `pw`; returns (argmax, peak, total).
    fn fft_at(&mut self, at: f64, r: f64, detect_down: bool, delta: f64) -> (usize, f32, f32) {
        let n = self.n;
        let l = self.interp.l;
        let h = (l / 2) as i64;
        let refc = if detect_down { &self.up } else { &self.down };
        let w = -2.0 * PI * delta / n as f64;
        let (s, c) = w.sin_cos();
        let (mut re, mut im) = (1.0f64, 0.0f64);
        for k in 0..n {
            let t = at + k as f64 * r;
            let fl = t.floor();
            let p = ((t - fl) * PHASES as f64).round() as usize;
            let i0 = (fl as i64 - self.base as i64 - h + 1) as usize;
            let v = dot_c(&self.buf[i0..i0 + l], &self.interp.table[p * l..(p + 1) * l]) * refc[k];
            let v = if delta == 0.0 { v } else { v * Complex32::new(re as f32, im as f32) };
            self.pre[k] = v;
            self.work[k] = v;
            let nre = re * c - im * s;
            im = re * s + im * c;
            re = nre;
        }
        self.fft.process_with_scratch(&mut self.work, &mut self.scratch);
        let (mut k, mut pk, mut tot) = (0, 0.0f32, 0.0f32);
        for (i, v) in self.work.iter().enumerate() {
            let p = v.norm_sqr();
            self.pw[i] = p;
            tot += p;
            if p > pk {
                pk = p;
                k = i;
            }
        }
        (k, pk, tot)
    }

    fn search_window(&mut self) {
        let n = self.n;
        let w = self.pos;
        let r = self.r;
        self.pos += n as f64 * r;
        if !self.avail(w, r) {
            return;
        }
        let (k, pk, tot) = self.fft_at(w, r, false, 0.0);
        let nb = (tot - pk) / (n - 1) as f32;
        let valid = pk > PEAK_RATIO * nb;
        if valid && self.run > 0 && circ(k, self.run_bin, n) <= 2 {
            self.run += 1;
        } else if valid {
            self.run = 1;
        } else {
            self.run = 0;
        }
        self.run_bin = k;
        if self.run >= MIN_RUN {
            match self.hunt.as_mut() {
                Some(h) => {
                    h.k_up = k;
                    h.left = HUNT_WINDOWS;
                    h.best = None;
                }
                None => self.hunt = Some(Hunt { k_up: k, left: HUNT_WINDOWS, best: None }),
            }
            return;
        }
        let Some(mut h) = self.hunt.take() else { return };
        let (kd, pd, totd) = self.fft_at(w, r, true, 0.0);
        let nbd = (totd - pd) / (n - 1) as f32;
        let is_down = pd > PEAK_RATIO * nbd && pd > 2.0 * pk;
        if is_down {
            if h.best.map_or(true, |b| pd > b.2) {
                h.best = Some((w, kd, pd));
            }
        } else if let Some(b) = h.best {
            // the down-chirps are over: the best window was the most inside them
            self.try_sync(h.k_up, b.0, b.1);
            return;
        }
        h.left -= 1;
        if h.left > 0 {
            self.hunt = Some(h);
        } else if let Some(b) = h.best {
            self.try_sync(h.k_up, b.0, b.1);
        }
    }

    /// Coherent sum of the five bins around `k0` over the windows at `wins` (oldest first),
    /// derotated by the per-symbol phase advance `frac` (bins): interpolated peak (bins, signed)
    fn coherent_peak(&mut self, wins: &[f64], r: f64, down: bool, k0: usize, frac: f64) -> f64 {
        let n = self.n;
        let mut sum = [Complex32::new(0.0, 0.0); 5];
        for (j, &at) in wins.iter().enumerate() {
            self.fft_at(at, r, down, 0.0);
            let rot = -2.0 * PI * frac * j as f64;
            let ph = Complex32::new(rot.cos() as f32, rot.sin() as f32);
            for (b, s) in sum.iter_mut().enumerate() {
                *s += self.work[(k0 + n - 2 + b) % n] * ph;
            }
        }
        let mag: Vec<f64> = sum.iter().map(|c| c.norm() as f64).collect();
        let (c, f) = peak_frac(&mag);
        signed((k0 + n - 2 + c) as f64 + f, n as f64)
    }

    /// Phase advance per symbol (bins, -0.5..0.5) at bins k0-1..k0+1 over `wins` (oldest first)
    fn phase_advance(&mut self, wins: &[f64], r: f64, down: bool, k0: usize) -> Complex32 {
        let n = self.n;
        let mut prev: Option<[Complex32; 3]> = None;
        let mut acc = Complex32::new(0.0, 0.0);
        for &at in wins {
            self.fft_at(at, r, down, 0.0);
            let cur = [self.work[(k0 + n - 1) % n], self.work[k0], self.work[(k0 + 1) % n]];
            if let Some(p) = prev {
                for b in 0..3 {
                    acc += cur[b] * p[b].conj();
                }
            }
            prev = Some(cur);
        }
        acc
    }

    /// Non-coherent peak bin over `wins`
    fn sum_peak(&mut self, wins: &[f64], r: f64, down: bool) -> usize {
        let mut acc = vec![0.0f32; self.n];
        for &at in wins {
            self.fft_at(at, r, down, 0.0);
            for (a, p) in acc.iter_mut().zip(self.pw.iter()) {
                *a += p;
            }
        }
        acc.iter().enumerate().fold((0, 0.0f32), |b, (i, &v)| if v > b.1 { (i, v) } else { b }).0
    }

    fn try_sync(&mut self, k_up: usize, wd: f64, kd: usize) {
        let n = self.n;
        let nf = n as f64;
        let mut r = self.r;
        self.run = 0;
        // CFO = (k_up + k_down) / 2 (mod N/2: take the smaller), STO = k_up - CFO
        let s = (k_up + kd) as f64 / 2.0;
        let (f1, f2) = (signed(s, nf), signed(s + nf / 2.0, nf));
        let f = if f1.abs() <= f2.abs() { f1 } else { f2 };
        let d = (k_up as f64 - f).rem_euclid(nf);
        let a = wd - d * r;
        let sym = nf * r;
        // first full down-chirp: the pair of aligned windows with the most down-chirp energy
        let kdown = (f.round().rem_euclid(nf) as usize) % n;
        let mut best: Option<(f64, f32)> = None;
        for c in [a - 2.0 * sym, a - sym, a, a + sym] {
            if !self.avail(c, r) || !self.avail(c + sym, r) {
                continue;
            }
            let mut sc = 0.0;
            for at in [c, c + sym] {
                self.fft_at(at, r, true, 0.0);
                sc += (0..3).map(|j| self.pw[(kdown + n - 1 + j) % n]).fold(0.0, f32::max);
            }
            if best.map_or(true, |b| sc > b.1) {
                best = Some((c, sc));
            }
        }
        let Some((mut x, _)) = best else { return };
        // preamble windows before the sync word (oldest first), at least two
        let m_max = self.p.preamble.max(5).saturating_sub(2).min(6);
        let pre_wins = |x: f64, sym: f64| -> Vec<f64> { (0..m_max).rev().map(|j| x - (3 + j) as f64 * sym).collect() };
        let mut wins: Vec<f64> = pre_wins(x, sym).into_iter().filter(|&w| self.avail(w, r)).collect();
        if wins.len() < 2 {
            return;
        }
        // fine CFO and timing: the up-chirp peak is CFO + STO, the down-chirp peak CFO - STO;
        // the phase advance per symbol is the CFO alone
        let k0 = self.sum_peak(&wins, r, false);
        let adv = self.phase_advance(&wins, r, false, k0) + self.phase_advance(&[x, x + sym], r, true, kdown);
        let frac = adv.im.atan2(adv.re) as f64 / (2.0 * PI);
        let d_up = self.coherent_peak(&wins, r, false, k0, frac);
        let kd2 = self.sum_peak(&[x, x + sym], r, true);
        let d_down = self.coherent_peak(&[x, x + sym], r, true, kd2, frac);
        let sto = signed(d_up - d_down, nf) / 2.0;
        let cfo_bins = {
            let c = d_up - sto;
            c + wrap1(frac - c)
        };
        let cfo_hz = cfo_bins * self.p.bw / nf;
        // the chip rate follows the carrier: Doppler (set_rf) plus this frame's offset
        if self.carrier_hz > 0.0 {
            r = self.fr / (self.p.bw * (1.0 + self.clock_ppm * 1e-6 + cfo_hz / self.carrier_hz));
        }
        let sym = nf * r;
        // window late by `sto` chips: move the grid back
        x -= sto * r;
        wins = pre_wins(x, sym).into_iter().filter(|&w| self.avail(w, r)).collect();
        if wins.len() < 2 || !self.avail(x - 2.0 * sym, r) {
            return;
        }
        let k0 = self.sum_peak(&wins, r, false);
        let delta = self.coherent_peak(&wins, r, false, k0, frac);
        // sync word (+-2 bins, as gr-lora_sdr)
        let s1 = self.fft_at(x - 2.0 * sym, r, false, delta).0;
        let s2 = self.fft_at(x - sym, r, false, delta).0;
        if let Some(sw) = self.p.sync_word {
            let e1 = ((sw >> 4) as usize * 8) % n;
            let e2 = ((sw & 15) as usize * 8) % n;
            if circ(s1, e1, n) > 2 || circ(s2, e2, n) > 2 {
                // a preamble but another network, or a false SFD: go on searching after it
                self.other_sync += 1;
                self.pos = self.pos.max(x + 2.0 * sym);
                return;
            }
        }
        let start = x + 2.25 * sym;
        self.frame = Some(FrameRx {
            start,
            r,
            tau: 0.0,
            tvel: 0.0,
            delta,
            vel: 0.0,
            raw: Vec::new(),
            nsym: 8,
            hdr: None,
            nibbles: Vec::new(),
            snr_acc: 0.0,
            cfo_hz: cfo_hz as f32,
        });
        self.pos = start;
    }

    /// Demodulate the frame's next symbol; false when the frame is over (or abandoned).
    fn frame_symbol(&mut self, fr: &mut FrameRx) -> bool {
        let n = self.n;
        let nf = n as f64;
        let sf = self.p.sf as usize;
        let at = fr.at(fr.raw.len(), n);
        let (k, pk, tot) = self.fft_at(at, fr.r, false, fr.delta);
        let nb = ((tot - pk) / (n - 1) as f32).max(1e-30);
        fr.snr_acc += (((pk - nb) / (nb * n as f32)).max(0.0)) as f64;
        if pk > 4.0 * PEAK_RATIO * nb {
            // decision-directed tracking. Timing: the two parts of the symbol on either side of
            // its frequency wrap differ in phase by 2 pi x the timing error (chips)
            let fold = (n - k) % n;
            if fold > n / 8 && fold < n - n / 8 {
                let w = -2.0 * PI * k as f64 / nf;
                let (mut a1, mut a2) = (Complex32::new(0.0, 0.0), Complex32::new(0.0, 0.0));
                let (s, c) = w.sin_cos();
                let (mut re, mut im) = (1.0f64, 0.0f64);
                for (j, v) in self.pre.iter().enumerate() {
                    let t = *v * Complex32::new(re as f32, im as f32);
                    if j < fold {
                        a1 += t;
                    } else {
                        a2 += t;
                    }
                    let nre = re * c - im * s;
                    im = re * s + im * c;
                    re = nre;
                }
                let e = -((a2 * a1.conj()).arg() as f64) / (2.0 * PI);
                // weight: the information is in the shorter part
                let wgt = 2.0 * fold.min(n - fold) as f64 / nf;
                let dt = -(0.25 * wgt * e + fr.tvel);
                fr.tvel += 0.01 * wgt * e;
                // moving the window moves the up-chirp's tone the same number of bins
                fr.tau += dt;
                fr.delta += dt;
            }
            // carrier: residual offset of the peak
            let e = {
                let a0 = self.pw[k].sqrt() as f64;
                let ap = self.pw[(k + 1) % n].sqrt() as f64;
                let am = self.pw[(k + n - 1) % n].sqrt() as f64;
                peak_frac(&[am, a0, ap]).1
            };
            fr.vel += 0.002 * e;
            fr.delta += 0.08 * e + fr.vel;
        }
        fr.raw.push(k as u16);
        let i = fr.raw.len();
        if i == 8 {
            let nib = decode_block(&fr.raw[..8], sf, true, 4);
            match parse_header(&nib) {
                Some(h) => {
                    let ldro = self.p.ldro_on();
                    let sf_app = if ldro { sf - 2 } else { sf };
                    let total = 2 * h.len + 5 + if h.has_crc { 4 } else { 0 };
                    let rest = total.saturating_sub(sf - 2);
                    fr.nsym = 8 + rest.div_ceil(sf_app) * (4 + h.cr as usize);
                    fr.nibbles = nib[5..].to_vec();
                    fr.hdr = Some(h);
                }
                None => {
                    self.bad_header += 1;
                    self.pos = fr.start;
                    return false;
                }
            }
        } else if let Some(h) = fr.hdr {
            let cw_len = 4 + h.cr as usize;
            if i > 8 && (i - 8) % cw_len == 0 {
                let ldro = self.p.ldro_on();
                fr.nibbles.extend(decode_block(&fr.raw[i - cw_len..i], sf, ldro, h.cr));
            }
        }
        if i < fr.nsym {
            return true;
        }
        let h = fr.hdr.expect("header");
        let mut payload = Vec::with_capacity(h.len);
        for j in 0..h.len {
            let lo = *fr.nibbles.get(2 * j).unwrap_or(&0);
            let hi = *fr.nibbles.get(2 * j + 1).unwrap_or(&0);
            payload.push(((hi << 4) | lo) ^ self.ws[j % 255]);
        }
        let crc_ok = if h.has_crc {
            let g = |q: usize| *fr.nibbles.get(2 * h.len + q).unwrap_or(&0) as u16;
            let rx = g(0) | g(1) << 4 | g(2) << 8 | g(3) << 12;
            rx == payload_crc(&payload)
        } else {
            true
        };
        let snr = (10.0 * (fr.snr_acc / i as f64).max(1e-6).log10()) as f32;
        if crc_ok {
            self.count += 1;
        } else {
            self.bad_crc += 1;
        }
        self.last_snr = Some(snr);
        self.last_cfo = Some(fr.cfo_hz);
        self.frames.push_back(LoraFrame { payload, has_crc: h.has_crc, crc_ok, cr: h.cr, sf: self.p.sf, bw: self.p.bw, snr_db: snr, cfo_hz: fr.cfo_hz });
        while self.frames.len() > 64 {
            self.frames.pop_front();
        }
        self.pos = fr.at(i, n);
        false
    }
}

/// LoRa settings from a SatNOGS transmitter: the description often has them ("Mode U - LoRa
/// (SF:10 CR:5 BW:250)", "LoRa SF10 BW125 CR4/5"), the baud field often holds the bandwidth.
/// Missing values: NORBY's BW 250 kHz, SF10, CR 4/5, sync word 0x12.
pub fn params_from_satnogs(mode: &str, description: &str, baud: f64) -> LoraParams {
    let mut p = LoraParams::default();
    let text = format!("{mode} {description}").to_uppercase();
    let num_after = |key: &str| -> Option<f64> {
        let mut from = 0;
        while let Some(i) = text[from..].find(key) {
            let rest = &text[from + i + key.len()..];
            let rest = rest.trim_start_matches([':', '=', ' ', '-']);
            let num: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '/').collect();
            let num = num.split('/').next_back().unwrap_or("").to_string();
            if let Ok(v) = num.trim_end_matches('.').parse::<f64>() {
                return Some(v);
            }
            from += i + key.len();
        }
        None
    };
    let bw_ok = |hz: f64| [7_800.0, 10_400.0, 15_600.0, 20_800.0, 31_250.0, 41_700.0, 62_500.0, 125_000.0, 250_000.0, 500_000.0].iter().any(|b| (b - hz).abs() < 0.03 * b);
    if let Some(sf) = num_after("SF") {
        if (6.0..=12.0).contains(&sf) {
            p.sf = sf as u8;
        }
    }
    if let Some(cr) = num_after("CR") {
        // "CR:5" / "CR 4/5" = 4/5 (5..8), "CR1" = 4/5 (1..4)
        let cr = cr as u8;
        p.cr = match cr {
            5..=8 => cr - 4,
            1..=4 => cr,
            _ => p.cr,
        };
    }
    let mut bw_set = false;
    if let Some(bw) = num_after("BW") {
        // kHz or Hz
        let hz = if bw < 1000.0 { bw * 1000.0 } else { bw };
        if bw_ok(hz) {
            p.bw = if (hz - 62_500.0).abs() < 2000.0 { 62_500.0 } else { hz };
            bw_set = true;
        }
    }
    if !bw_set && bw_ok(baud) {
        p.bw = baud;
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    /// xorshift + Box-Muller: deterministic noise without a dependency
    struct Rng(u64);
    impl Rng {
        fn u(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
        fn gauss(&mut self) -> f64 {
            let u1 = self.u().max(1e-12);
            let u2 = self.u();
            (-2.0 * u1.ln()).sqrt() * (2.0 * PI * u2).cos()
        }
    }

    struct Channel {
        fs: f64,
        cfo_hz: f64,
        drift_hz_s: f64,
        snr_db: f64,
        lead_s: f64,
    }

    /// Packets at `fs` with carrier offset, linear drift, noise (SNR in the LoRa bandwidth) and
    /// noise before / between / after them.
    fn channel(p: &LoraParams, packets: &[Vec<Complex32>], ch: &Channel, seed: u64) -> Vec<Complex32> {
        let mut rng = Rng(seed);
        let gap = (ch.lead_s * ch.fs) as usize;
        let mut x = vec![Complex32::new(0.0, 0.0); gap];
        for pk in packets {
            x.extend_from_slice(pk);
            x.extend(std::iter::repeat(Complex32::new(0.0, 0.0)).take(gap));
        }
        let sigma = ((ch.fs / p.bw) / 10f64.powf(ch.snr_db / 10.0) / 2.0).sqrt();
        let mut ph = rng.u() * 2.0 * PI;
        for (m, v) in x.iter_mut().enumerate() {
            let t = m as f64 / ch.fs;
            let f = ch.cfo_hz + ch.drift_hz_s * t;
            ph += 2.0 * PI * f / ch.fs;
            let rot = Complex32::new(ph.cos() as f32, ph.sin() as f32);
            *v = *v * rot + Complex32::new((sigma * rng.gauss()) as f32, (sigma * rng.gauss()) as f32);
        }
        x
    }

    fn payload(i: usize, len: usize) -> Vec<u8> {
        (0..len).map(|j| ((j * 37 + i * 101 + 7) % 251) as u8).collect()
    }

    fn run(p: LoraParams, fs: f64, ch: &Channel, packets: usize, len: usize, seed: u64, chunk: usize) -> (LoraDecoder, Vec<Vec<u8>>) {
        let sent: Vec<Vec<u8>> = (0..packets).map(|i| payload(i + seed as usize, len)).collect();
        let pk: Vec<Vec<Complex32>> = sent.iter().map(|d| modulate(&p, d, true, fs, 0.0)).collect();
        let x = channel(&p, &pk, ch, seed);
        let mut d = LoraDecoder::new(fs, p);
        let mut rng = Rng(seed ^ 0x5555);
        let mut i = 0;
        while i < x.len() {
            let k = if chunk == 0 { 1 + (rng.u() * 20000.0) as usize } else { chunk };
            let e = (i + k).min(x.len());
            d.process(&x[i..e]);
            i = e;
        }
        (d, sent)
    }

    fn good(d: &LoraDecoder, sent: &[Vec<u8>]) -> usize {
        sent.iter().filter(|s| d.frames.iter().any(|f| f.crc_ok && &f.payload == *s)).count()
    }

    #[test]
    fn whitening_matches_gr_lora_sdr_table() {
        let w = whitening_seq();
        assert_eq!(&w[..16], &[0xFF, 0xFE, 0xFC, 0xF8, 0xF0, 0xE1, 0xC2, 0x85, 0x0B, 0x17, 0x2F, 0x5E, 0xBC, 0x78, 0xF1, 0xE3]);
        assert_eq!(&w[248..], &[0x09, 0x13, 0x27, 0x4F, 0x9F, 0x3F, 0x7F]);
    }

    #[test]
    fn hamming_round_trip_and_correction() {
        for cr in 1..=4u8 {
            for nib in 0..16u8 {
                let cw = hamming_enc(nib, cr);
                assert_eq!(hamming_dec(cw, cr), nib, "cr {cr} nib {nib}");
                if cr >= 3 {
                    for bit in 0..(cr + 4) {
                        assert_eq!(hamming_dec(cw ^ (1 << bit), cr), nib, "cr {cr} nib {nib} bit {bit}");
                    }
                }
            }
        }
    }

    #[test]
    fn blocks_round_trip() {
        for sf in 7..=12usize {
            for cr in 1..=4u8 {
                for reduced in [false, true] {
                    let k = if reduced { sf - 2 } else { sf };
                    let nibs: Vec<u8> = (0..k).map(|i| ((i * 7 + sf + cr as usize) % 16) as u8).collect();
                    let syms = encode_block(&nibs, sf, reduced, cr);
                    assert_eq!(syms.len(), cr as usize + 4);
                    assert_eq!(decode_block(&syms, sf, reduced, cr), nibs, "sf {sf} cr {cr} reduced {reduced}");
                }
            }
        }
    }

    #[test]
    fn header_checksum_and_parse() {
        let n = [0x1, 0x0, (1 << 1) | 1];
        let c = header_checksum(&n);
        let h = parse_header(&[n[0], n[1], n[2], c >> 4, c & 15]).unwrap();
        assert_eq!(h, Header { len: 16, cr: 1, has_crc: true });
        assert!(parse_header(&[n[0], n[1] ^ 1, n[2], c >> 4, c & 15]).is_none());
    }

    #[test]
    fn crc_is_ccitt_xmodem_on_all_but_two_bytes() {
        // CRC-16/XMODEM("123456789") = 0x31C3
        assert_eq!(crc16(b"123456789"), 0x31C3);
    }

    #[test]
    fn clean_packets_all_sfs() {
        for sf in 7..=12u8 {
            for bw in [125_000.0, 250_000.0] {
                let p = LoraParams { sf, bw, ..Default::default() };
                let fs = 4.0 * bw;
                let ch = Channel { fs, cfo_hz: 1234.0 * bw / 250_000.0, drift_hz_s: 0.0, snr_db: 20.0, lead_s: 0.3 * p.symbol_s() * 10.0 };
                let (d, sent) = run(p, fs, &ch, 2, 23, sf as u64, 0);
                assert_eq!(good(&d, &sent), 2, "sf {sf} bw {bw}: {:?} hdr {} crc {}", d.frames, d.bad_header, d.bad_crc);
            }
        }
    }

    #[test]
    fn ldro_sf12_bw125() {
        let p = LoraParams { sf: 12, bw: 125_000.0, cr: 4, ..Default::default() };
        assert!(p.ldro_on());
        let fs = 500_000.0;
        let ch = Channel { fs, cfo_hz: -800.0, drift_hz_s: 0.0, snr_db: 0.0, lead_s: 0.2 };
        let (d, sent) = run(p, fs, &ch, 2, 40, 3, 0);
        assert_eq!(good(&d, &sent), 2, "{:?}", d.frames);
    }

    #[test]
    fn all_coding_rates_and_lengths() {
        for cr in 1..=4u8 {
            for len in [1usize, 2, 7, 64, 255] {
                let p = LoraParams { cr, ..Default::default() };
                let fs = 1_000_000.0;
                let ch = Channel { fs, cfo_hz: 3000.0, drift_hz_s: 0.0, snr_db: 10.0, lead_s: 0.05 };
                let (d, sent) = run(p, fs, &ch, 1, len, cr as u64 * 1000 + len as u64, 0);
                assert_eq!(good(&d, &sent), 1, "cr {cr} len {len}");
                assert_eq!(d.frames[0].cr, cr);
            }
        }
    }

    /// NORBY-2 settings at the receiver's usual rates: RTL-SDR 2.4 MS/s, HackRF 8 MS/s (and a
    /// rate that is no multiple of the bandwidth), CFO +-10 kHz, Doppler-like drift, random
    /// block sizes (frames cross the blocks)
    #[test]
    fn norby2_cfo_drift_rates() {
        let p = LoraParams::default();
        for (fs, cfo, drift) in [(2_400_000.0, 10_000.0, 100.0), (2_400_000.0, -10_000.0, -100.0), (8_000_000.0, 7_000.0, 100.0), (1_024_000.0, -4_321.0, -100.0)] {
            let ch = Channel { fs, cfo_hz: cfo, drift_hz_s: drift, snr_db: -5.0, lead_s: 0.137 };
            let (d, sent) = run(p, fs, &ch, 4, 48, (fs + cfo) as u64, 0);
            assert_eq!(good(&d, &sent), 4, "fs {fs} cfo {cfo}: {} frames, hdr {} crc {}", d.frames.len(), d.bad_header, d.bad_crc);
            let f = &d.frames[0];
            assert!((f.cfo_hz - cfo as f32).abs() < 300.0, "cfo {} vs {cfo}", f.cfo_hz);
        }
    }

    /// Sensitivity: frame success rate against SNR (SF10 / 250 kHz)
    #[test]
    fn norby2_sensitivity() {
        let p = LoraParams::default();
        let fs = 1_000_000.0;
        let mut rates = Vec::new();
        for snr in [-8.0, -10.0, -12.0, -14.0, -15.0, -16.0] {
            let ch = Channel { fs, cfo_hz: 2500.0, drift_hz_s: 50.0, snr_db: snr, lead_s: 0.05 };
            let (d, sent) = run(p, fs, &ch, 20, 32, (100.0 - snr) as u64, 0);
            let ok = good(&d, &sent);
            eprintln!("SF10/250k SNR {snr} dB: {ok}/20 frames, snr est {:?}, hdr fail {}, crc fail {}", d.last_snr, d.bad_header, d.bad_crc);
            rates.push(ok);
        }
        assert!(rates[0] >= 19, "{rates:?}");
        assert!(rates[2] >= 18, "-12 dB: {rates:?}");
        assert!(rates[3] >= 16, "-14 dB: {rates:?}");
    }

    /// Clock offset, long frames. Without a hint the timing loop follows about +-20 ppm; with
    /// the carrier and the Doppler the tracker removed (set_rf) the chip rate is set from them:
    /// 10 kHz Doppler at 436.65 MHz (23 ppm) plus a 5 ppm transmitter crystal, whose carrier
    /// offset (2.2 kHz) is left for the decoder to measure.
    #[test]
    fn clock_offset_long_frames() {
        let p = LoraParams::default();
        let fs = 1_000_000.0;
        let fc = 436.65e6;
        for (ppm, cfo, rf) in [(-20.0, -6000.0, None), (20.0, 3000.0, None), (23.0 + 5.0, 5e-6 * fc, Some(10_000.0)), (-23.0 - 5.0, -5e-6 * fc, Some(-10_000.0))] {
            let sent = vec![payload(1, 255), payload(2, 200)];
            let pk: Vec<Vec<Complex32>> = sent.iter().map(|d| modulate(&p, d, true, fs, ppm)).collect();
            let ch = Channel { fs, cfo_hz: cfo, drift_hz_s: 80.0, snr_db: -8.0, lead_s: 0.1 };
            let x = channel(&p, &pk, &ch, 77);
            let mut d = LoraDecoder::new(fs, p);
            if let Some(dop) = rf {
                d.set_rf(fc, dop);
            }
            for c in x.chunks(65536) {
                d.process(c);
            }
            assert_eq!(good(&d, &sent), 2, "ppm {ppm}: {} frames hdr {} crc {} other {}", d.frames.len(), d.bad_header, d.bad_crc, d.other_sync);
        }
    }

    #[test]
    fn noise_and_other_sync_word_give_nothing() {
        let p = LoraParams::default();
        let fs = 1_000_000.0;
        let ch = Channel { fs, cfo_hz: 0.0, drift_hz_s: 0.0, snr_db: 0.0, lead_s: 2.0 };
        let x = channel(&p, &[], &ch, 9);
        let mut d = LoraDecoder::new(fs, p);
        d.process(&x);
        assert!(d.frames.is_empty() && d.bad_header == 0);
        // LoRaWAN sync word 0x34: preamble seen, not decoded
        let q = LoraParams { sync_word: Some(0x34), ..p };
        let pk = vec![modulate(&q, b"lorawan", true, fs, 0.0)];
        let ch = Channel { fs, cfo_hz: 1000.0, drift_hz_s: 0.0, snr_db: 10.0, lead_s: 0.05 };
        let x = channel(&p, &pk, &ch, 10);
        let mut d = LoraDecoder::new(fs, p);
        d.process(&x);
        assert!(d.frames.is_empty());
        assert_eq!(d.other_sync, 1);
        // ... and with any sync word accepted it decodes
        let mut d = LoraDecoder::new(fs, LoraParams { sync_word: None, ..p });
        d.process(&x);
        assert_eq!(d.frames.len(), 1);
        assert_eq!(d.frames[0].payload, b"lorawan");
    }

    #[test]
    fn satnogs_parameters() {
        let p = params_from_satnogs("LoRa", "Mode U - LoRa (SF:10 CR:5 BW:250)", 250000.0);
        assert_eq!((p.sf, p.cr, p.bw), (10, 1, 250_000.0));
        let p = params_from_satnogs("LoRa", "LoRa SF12 BW125 CR4/8", 0.0);
        assert_eq!((p.sf, p.cr, p.bw), (12, 4, 125_000.0));
        let p = params_from_satnogs("LoRa", "Telemetry", 62500.0);
        assert_eq!((p.sf, p.cr, p.bw), (10, 1, 62_500.0));
        let p = params_from_satnogs("LoRa", "", 0.0);
        assert_eq!(p, LoraParams::default());
        let p = params_from_satnogs("LoRa", "SF 9, BW 62.5 kHz", 0.0);
        assert_eq!((p.sf, p.bw), (9, 62_500.0));
        assert_eq!(LoraParams::default().label(), "SF10/250k");
        assert_eq!(LoraParams { bw: 62_500.0, sf: 9, ..Default::default() }.label(), "SF9/62.5k");
    }
}

//! USP (Unified SPUTNIX Protocol) downlink: the GMSK / FSK telemetry of many Russian cubesats
//! built on SPUTNIX or Geoscan buses (UmKA-1, CubeSX-HSE, VIZARD, Monitor, Geoscan, SiriusSat
//! ...), listed by SatNOGS as "GMSK USP" / "USP FEC".
//!
//! Framing (after gr-satellites, Daniel Estevez, GPL-3.0: components/deframers/usp_deframer.py,
//! usp/usp_pls_crop.py, usp/usp_ax25_crop.py, qa_usp_deframer.py; the protocol is the SPUTNIX
//! "USP protocol description v1.04"), CCSDS concatenated coding with a DVB-S2 style header:
//!
//! * a 64-bit sync word `0x5072F64B2D90B1F5`
//! * the PLS: 64 bits, a 7-bit code in a (64, 7) block code, scrambled with a fixed sequence.
//!   PLS code 0: 48 data bytes, code 1: 223 data bytes (the document has them the other way
//!   round; the real signal agrees with gr-satellites)
//! * the payload: (data + 32) RS bytes, convolutionally coded (r = 1/2, k = 7, CCSDS polynomials
//!   171 / 133 octal, the second output inverted, no tail): 1280 or 4080 channel bits
//! * after Viterbi: the CCSDS PN descrambler (x^8 + x^7 + x^5 + x^3 + 1, seed 0xFF), then
//!   Reed-Solomon (255, 223) CCSDS (dual basis), shortened for the 48-byte frames
//! * the data: 2 header bytes (0x08 0xFF in every frame seen), a little-endian 16-bit length,
//!   then that many bytes of AX.25 (no CRC), zero padding
//!
//! The receiver: one demodulator per bit rate (1200, 2400, 4800, 9600 Bd at once, as these
//! satellites switch rate), each a narrow pre-filter, FM discriminator with AFC, a one-bit
//! moving sum and a Gardner-type clock; soft symbols into the sync search; frames through soft
//! Viterbi, descrambler and RS.

use crate::afsk::Ax25Frame;
use crate::{Complex32, Nco};
use std::collections::VecDeque;

/// The bit rates the satellites use (SatNOGS lists all four for most of them)
pub const RATES: [f64; 4] = [1200.0, 2400.0, 4800.0, 9600.0];

/// Sync word (gr-satellites usp_deframer.py `_syncword`)
pub const SYNC: u64 = 0x5072_F64B_2D90_B1F5;
/// Bit errors allowed in the sync word (gr-satellites: 13)
pub const SYNC_ERRORS: u32 = 12;

// ---------------------------------------------------------------------------------------------
// PLS (physical layer signalling) header

/// The (64, 7) generator, as rows of 64 bits (gr-satellites usp_pls_crop.py `G`)
const PLS_G: [&str; 7] = [
    "0011001100110011001100110011001100110011001100110011001100110011",
    "0000111100001111000011110000111100001111000011110000111100001111",
    "0000000011111111000000001111111100000000111111110000000011111111",
    "0000000000000000111111111111111100000000000000001111111111111111",
    "0000000000000000000000000000000011111111111111111111111111111111",
    "1111111111111111111111111111111111111111111111111111111111111111",
    "0101010101010101010101010101010101010101010101010101010101010101",
];
const PLS_SCRAMBLE: &str = "0111000110011101100000111100100101010011010000100010110111111010";

/// Scrambled PLS codeword (64 bits, first sent bit in the MSB) of a 7-bit code
pub fn pls_word(code: u8) -> u64 {
    let mut w = 0u64;
    for (j, row) in PLS_G.iter().enumerate() {
        // code bit j: MSB first of the 7 bits
        if (code >> (6 - j)) & 1 == 1 {
            w ^= u64::from_str_radix(row, 2).unwrap();
        }
    }
    w ^ u64::from_str_radix(PLS_SCRAMBLE, 2).unwrap()
}

/// Data bytes of a PLS code (gr-satellites: code 0 -> 48, code 1 -> 223)
pub fn pls_data_len(code: u8) -> usize {
    if code == 0 { 48 } else { 223 }
}

/// Channel bits after the PLS for `data` bytes: (data + 32 RS) * 2 (r = 1/2) * 8
pub fn coded_bits(data: usize) -> usize {
    (data + 32) * 16
}

/// The PLS code from 64 soft symbols (+ for a 1): the best correlating of the two in use, and
/// its margin over the other (0 = a tie)
fn pls_decide(soft: &[f32]) -> (u8, f32) {
    let corr = |code: u8| -> f32 {
        let w = pls_word(code);
        soft.iter().enumerate().map(|(i, &s)| if (w >> (63 - i)) & 1 == 1 { s } else { -s }).sum()
    };
    let (c0, c1) = (corr(0), corr(1));
    if c0 >= c1 { (0, c0 - c1) } else { (1, c1 - c0) }
}

// ---------------------------------------------------------------------------------------------
// Convolutional code r = 1/2, k = 7, CCSDS (GNU Radio cc_encoder / cc_decoder polys [79, -109]:
// the shift register holds the newest bit in its LSB, the second output is inverted)

const POLY_A: u32 = 79;
const POLY_B: u32 = 109;

fn conv_out(sr: u32) -> (u8, u8) {
    (((sr & POLY_A).count_ones() & 1) as u8, (((sr & POLY_B).count_ones() & 1) ^ 1) as u8)
}

/// Encode bits (0/1) from state 0, no tail: two channel bits per bit
pub fn conv_encode(bits: &[u8]) -> Vec<u8> {
    let mut st = 0u32;
    let mut out = Vec::with_capacity(bits.len() * 2);
    for &b in bits {
        let sr = ((st << 1) | (b as u32 & 1)) & 0x7f;
        let (a, c) = conv_out(sr);
        out.push(a);
        out.push(c);
        st = sr & 0x3f;
    }
    out
}

/// Soft Viterbi (soft symbols: + for a 1, any scale), start state 0, truncated end (best state).
pub fn viterbi(soft: &[f32]) -> Vec<u8> {
    let n = soft.len() / 2;
    // expected symbols (+-1) per 7-bit register value
    let mut exp = [(0.0f32, 0.0f32); 128];
    for (sr, e) in exp.iter_mut().enumerate() {
        let (a, b) = conv_out(sr as u32);
        *e = (if a == 1 { 1.0 } else { -1.0 }, if b == 1 { 1.0 } else { -1.0 });
    }
    let mut pm = [f32::NEG_INFINITY; 64];
    pm[0] = 0.0;
    let mut dec = vec![0u64; n];
    let mut next = [0.0f32; 64];
    for t in 0..n {
        let (x, y) = (soft[2 * t], soft[2 * t + 1]);
        let mut d = 0u64;
        for ns in 0..64usize {
            // predecessors: (ns >> 1) with the oldest bit 0 or 1; register = (ps << 1 | bit)
            let p0 = ns >> 1;
            let p1 = p0 | 32;
            let r0 = (p0 << 1 | (ns & 1)) & 0x7f;
            let r1 = (p1 << 1 | (ns & 1)) & 0x7f;
            let m0 = pm[p0] + x * exp[r0].0 + y * exp[r0].1;
            let m1 = pm[p1] + x * exp[r1].0 + y * exp[r1].1;
            if m1 > m0 {
                next[ns] = m1;
                d |= 1 << ns;
            } else {
                next[ns] = m0;
            }
        }
        dec[t] = d;
        // keep the metrics bounded
        let mx = next.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
        for (p, v) in pm.iter_mut().zip(next.iter()) {
            *p = v - mx;
        }
    }
    let mut st = (0..64).max_by(|&a, &b| pm[a].partial_cmp(&pm[b]).unwrap()).unwrap_or(0);
    let mut out = vec![0u8; n];
    for t in (0..n).rev() {
        out[t] = (st & 1) as u8;
        let h = (dec[t] >> st) & 1;
        st = (st >> 1) | ((h as usize) << 5);
    }
    out
}

// ---------------------------------------------------------------------------------------------
// CCSDS PN (gr-satellites ccsds_descrambler: additive scrambler mask 0xA9, seed 0xFF, length 7)

/// XOR the CCSDS pseudo-random sequence (0xFF 0x48 0x0E 0xC0 ...) into `data`
pub fn ccsds_pn(data: &mut [u8]) {
    let mut sr: u8 = 0xff;
    for b in data.iter_mut() {
        let mut pn = 0u8;
        for _ in 0..8 {
            let bit = sr >> 7;
            pn = pn << 1 | bit;
            // x^8 + x^7 + x^5 + x^3 + 1, Fibonacci form
            let fb = (sr >> 7) ^ (sr >> 4) ^ (sr >> 2) ^ sr;
            sr = sr << 1 | (fb & 1);
        }
        *b ^= pn;
    }
}

// ---------------------------------------------------------------------------------------------
// Reed-Solomon (255, 223) CCSDS: GF(2^8) with x^8 + x^7 + x^2 + x + 1, first consecutive root
// 112, primitive element 11, 32 parity bytes, symbols in the dual (Berlekamp) basis.
// The arithmetic follows Phil Karn's libfec (decode_rs.h, ccsds_tab.c).

struct Gf {
    exp: [u8; 512],
    log: [u16; 256],
    /// conventional -> dual basis
    tal: [u8; 256],
    /// dual -> conventional
    tal1: [u8; 256],
}

fn gf() -> &'static Gf {
    use std::sync::OnceLock;
    static G: OnceLock<Gf> = OnceLock::new();
    G.get_or_init(|| {
        let mut g = Gf { exp: [0; 512], log: [0; 256], tal: [0; 256], tal1: [0; 256] };
        let mut x: u16 = 1;
        for i in 0..255 {
            g.exp[i] = x as u8;
            g.exp[i + 255] = x as u8;
            g.log[x as usize] = i as u16;
            x <<= 1;
            if x & 0x100 != 0 {
                x ^= 0x187;
            }
        }
        g.exp[510] = g.exp[0];
        g.exp[511] = g.exp[1];
        // libfec gen_ccsds.c
        const TAL: [u8; 8] = [0x8d, 0xef, 0xec, 0x86, 0xfa, 0x99, 0xaf, 0x7b];
        for i in 0..256usize {
            let mut t = 0u8;
            for j in 0..8 {
                for k in 0..8 {
                    if i & (1 << k) != 0 {
                        t ^= TAL[7 - k] & (1 << j);
                    }
                }
            }
            g.tal[i] = t;
            g.tal1[t as usize] = i as u8;
        }
        g
    })
}

impl Gf {
    fn mul(&self, a: u8, b: u8) -> u8 {
        if a == 0 || b == 0 { 0 } else { self.exp[(self.log[a as usize] + self.log[b as usize]) as usize] }
    }
    fn div(&self, a: u8, b: u8) -> u8 {
        if a == 0 { 0 } else { self.exp[(self.log[a as usize] + 255 - self.log[b as usize]) as usize % 255] }
    }
    /// alpha^e
    fn pow(&self, e: i64) -> u8 {
        self.exp[e.rem_euclid(255) as usize]
    }
}

const RS_FCR: i64 = 112;
const RS_PRIM: i64 = 11;
const RS_NROOTS: usize = 32;

fn rs_generator() -> Vec<u8> {
    let g = gf();
    // g(x) = prod (x - alpha^(prim (fcr + i))), coefficients highest degree first
    let mut p = vec![1u8];
    for i in 0..RS_NROOTS as i64 {
        let r = g.pow(RS_PRIM * (RS_FCR + i));
        let mut q = vec![0u8; p.len() + 1];
        for (k, &c) in p.iter().enumerate() {
            q[k] ^= c;
            q[k + 1] ^= g.mul(c, r);
        }
        p = q;
    }
    p
}

/// RS-encode `data` (at most 223 bytes, dual basis): returns data + 32 parity bytes
pub fn rs_encode(data: &[u8]) -> Vec<u8> {
    let g = gf();
    let gen = rs_generator();
    let conv: Vec<u8> = data.iter().map(|&b| g.tal1[b as usize]).collect();
    let mut rem = vec![0u8; RS_NROOTS];
    for &d in &conv {
        let fb = d ^ rem[0];
        rem.rotate_left(1);
        rem[RS_NROOTS - 1] = 0;
        if fb != 0 {
            for k in 0..RS_NROOTS {
                rem[k] ^= g.mul(fb, gen[k + 1]);
            }
        }
    }
    let mut out = data.to_vec();
    out.extend(rem.iter().map(|&b| g.tal[b as usize]));
    out
}

/// RS-decode a (shortened) codeword in place (dual basis, `cw.len()` = data + 32). Returns the
/// number of corrected bytes, None when uncorrectable.
pub fn rs_decode(cw: &mut [u8]) -> Option<usize> {
    let g = gf();
    let n = cw.len();
    if !(RS_NROOTS + 1..=255).contains(&n) {
        return None;
    }
    let r: Vec<u8> = cw.iter().map(|&b| g.tal1[b as usize]).collect();
    // syndromes S_i = r(alpha^(prim (fcr + i))); byte j has degree n - 1 - j
    let mut s = [0u8; RS_NROOTS];
    let mut any = false;
    for (i, si) in s.iter_mut().enumerate() {
        let x = g.pow(RS_PRIM * (RS_FCR + i as i64));
        let mut acc = 0u8;
        for &b in &r {
            acc = g.mul(acc, x) ^ b;
        }
        *si = acc;
        any |= acc != 0;
    }
    if !any {
        return Some(0);
    }
    // Berlekamp-Massey: error locator lambda(x) (lowest degree first)
    let mut lambda = vec![0u8; RS_NROOTS + 1];
    lambda[0] = 1;
    let mut b = lambda.clone();
    let mut l = 0usize;
    let mut m = 1usize;
    let mut bb = 1u8;
    for k in 0..RS_NROOTS {
        let mut d = s[k];
        for i in 1..=l {
            d ^= g.mul(lambda[i], s[k - i]);
        }
        if d == 0 {
            m += 1;
        } else if 2 * l <= k {
            let t = lambda.clone();
            let coef = g.div(d, bb);
            for i in m..=RS_NROOTS {
                lambda[i] ^= g.mul(coef, b[i - m]);
            }
            l = k + 1 - l;
            b = t;
            bb = d;
            m = 1;
        } else {
            let coef = g.div(d, bb);
            for i in m..=RS_NROOTS {
                lambda[i] ^= g.mul(coef, b[i - m]);
            }
            m += 1;
        }
    }
    let deg = lambda.iter().rposition(|&c| c != 0).unwrap_or(0);
    if deg != l || l == 0 || l > RS_NROOTS / 2 {
        return None;
    }
    // omega(x) = S(x) lambda(x) mod x^32
    let mut omega = [0u8; RS_NROOTS];
    for i in 0..RS_NROOTS {
        let mut acc = 0u8;
        for j in 0..=i.min(deg) {
            acc ^= g.mul(lambda[j], s[i - j]);
        }
        omega[i] = acc;
    }
    // Chien search over the n positions; X = alpha^(prim * degree)
    let mut fixes = Vec::with_capacity(l);
    for j in 0..n {
        let d = (n - 1 - j) as i64;
        let xinv = g.pow(-RS_PRIM * d);
        let mut v = 0u8;
        let mut xp = 1u8;
        for &c in lambda.iter().take(deg + 1) {
            v ^= g.mul(c, xp);
            xp = g.mul(xp, xinv);
        }
        if v != 0 {
            continue;
        }
        // Forney: e = X^(1 - fcr) omega(X^-1) / lambda'(X^-1)
        let mut num = 0u8;
        let mut xp = 1u8;
        for &c in omega.iter() {
            num ^= g.mul(c, xp);
            xp = g.mul(xp, xinv);
        }
        let mut den = 0u8;
        let mut xp = 1u8;
        // lambda'(x) = sum over odd i of lambda_i x^(i-1)
        for i in 1..=deg {
            if i & 1 == 1 {
                den ^= g.mul(lambda[i], xp);
            }
            xp = g.mul(xp, xinv);
        }
                if den == 0 {
            return None;
        }
        let e = g.mul(g.pow(RS_PRIM * d * (1 - RS_FCR)), g.div(num, den));
        fixes.push((j, e));
    }
    if fixes.len() != l {
        return None;
    }
    let mut r = r;
    for (j, e) in fixes {
        r[j] ^= e;
    }
    for (o, &c) in cw.iter_mut().zip(r.iter()) {
        *o = g.tal[c as usize];
    }
    Some(l)
}

// ---------------------------------------------------------------------------------------------
// Frame building (tests, lab) and decoding of the coded part

/// Line bits of one USP frame carrying `ax25` (at most 219 bytes; short frames up to 44):
/// sync, PLS, coded payload
pub fn frame_bits(ax25: &[u8]) -> Vec<u8> {
    assert!(ax25.len() <= 219);
    let (code, len) = if ax25.len() + 4 <= 48 { (0u8, 48) } else { (1u8, 223) };
    let mut data = vec![0u8; len];
    data[0] = 0x08;
    data[1] = 0xff;
    data[2..4].copy_from_slice(&(ax25.len() as u16).to_le_bytes());
    data[4..4 + ax25.len()].copy_from_slice(ax25);
    let mut cw = rs_encode(&data);
    ccsds_pn(&mut cw);
    let bits: Vec<u8> = cw.iter().flat_map(|b| (0..8).rev().map(move |i| (b >> i) & 1)).collect();
    let coded = conv_encode(&bits);
    let mut out: Vec<u8> = (0..64).rev().map(|i| ((SYNC >> i) & 1) as u8).collect();
    let pls = pls_word(code);
    out.extend((0..64).rev().map(|i| ((pls >> i) & 1) as u8));
    out.extend(coded);
    out
}

/// Result of decoding the coded part of a frame
#[derive(Debug, Clone, PartialEq)]
pub struct Decoded {
    /// RS data (48 or 223 bytes)
    pub data: Vec<u8>,
    /// the AX.25 frame inside (length from the first two bytes), when the length is sane
    pub payload: Vec<u8>,
    /// channel bits the Viterbi decoder corrected
    pub bit_errors: usize,
    /// bytes RS corrected
    pub rs_errors: usize,
}

/// Viterbi, descrambler, RS on the soft symbols after the PLS (+ for a 1)
pub fn decode_payload(soft: &[f32], data_len: usize) -> Option<Decoded> {
    let n = coded_bits(data_len);
    if soft.len() < n {
        return None;
    }
    let bits = viterbi(&soft[..n]);
    let re = conv_encode(&bits);
    let bit_errors = re.iter().zip(&soft[..n]).filter(|(&b, &s)| (b == 1) != (s > 0.0)).count();
    let mut cw: Vec<u8> = bits.chunks(8).map(|c| c.iter().fold(0u8, |a, &b| a << 1 | b)).collect();
    ccsds_pn(&mut cw);
    let rs_errors = rs_decode(&mut cw)?;
    let data = cw[..data_len].to_vec();
    let len = u16::from_le_bytes([data[2], data[3]]) as usize;
    let payload = data[4..(4 + len).min(data_len)].to_vec();
    Some(Decoded { data, payload, bit_errors, rs_errors })
}

/// Printable summary of a USP payload: TNC2 when it parses as AX.25, else hex
pub fn payload_text(p: &[u8]) -> (Option<Ax25Frame>, String) {
    let hex: String = p.iter().map(|b| format!("{b:02x}")).collect();
    match Ax25Frame::parse(p) {
        Some(f) => {
            let info = crate::smog::ascii_runs(&f.info);
            let s = format!("{}>{}{}: {}{}", f.src, f.dst, f.path.iter().map(|p| format!(",{p}")).collect::<String>(), if info.is_empty() { String::new() } else { format!("{info} | ") }, f.info.iter().map(|b| format!("{b:02x}")).collect::<String>());
            (Some(f), s)
        }
        None => (None, hex),
    }
}

// ---------------------------------------------------------------------------------------------
// Receiver

/// One decoded frame
#[derive(Debug, Clone, PartialEq)]
pub struct UspFrame {
    /// The AX.25 frame (without CRC)
    pub payload: Vec<u8>,
    /// RS data bytes (48 or 223)
    pub data_len: usize,
    pub baud: f64,
    pub bit_errors: usize,
    pub rs_errors: usize,
    /// Symbol SNR (dB) from the soft symbols of the frame (mean^2 / variance)
    pub snr_db: f32,
    /// Input sample count at the frame's end (for the frame time)
    pub sample: u64,
    /// Signal polarity found (+1 / -1)
    pub inverted: bool,
}

impl UspFrame {
    /// Source and destination callsigns, when the payload is AX.25
    pub fn ax25(&self) -> Option<Ax25Frame> {
        Ax25Frame::parse(&self.payload)
    }
    pub fn text(&self) -> String {
        payload_text(&self.payload).1
    }
}

/// "USP 4k8", "USP 1k2"
pub fn label(baud: f64) -> String {
    let k = baud / 1000.0;
    if (k - k.round()).abs() < 1e-9 { format!("USP {}k", k as u64) } else { format!("USP {}", format!("{k}").replacen('.', "k", 1)) }
}

/// A frame being received after a sync word
struct Collect {
    pol: f32,
    dc: f32,
    amp: f32,
    soft: Vec<f32>,
    /// raw (un-normalised) symbol statistics for the SNR
    s1: f64,
    s2: f64,
    data_len: usize,
}

struct RateChan {
    baud: f64,
    step: f64,
    pll_gain: f64,
    pll: f64,
    dc: f32,
    dc_k: f32,
    prev: f32,
    prev_raw: f32,
    edge: f32,
    last_mid: f32,
    level: f32,
    corr: f64,
    hist: VecDeque<f32>,
    collect: Vec<Collect>,
    syncs: u64,
    afc: Nco,
    afc_hz: f64,
    afc_max: f64,
    afc_acc: f64,
    afc_n: usize,
    afc_every: usize,
    pre: Vec<Complex32>,
    pi: usize,
    psum: Complex32,
    zring: Vec<Complex32>,
    zi: usize,
    // wide pre-filter for the AFC's discriminator
    wpre: Vec<Complex32>,
    wi: usize,
    wsum: Complex32,
    wlast: Complex32,
}

impl RateChan {
    fn new(fs: f64, baud: f64) -> Self {
        let sps = fs / baud;
        let len = (sps.round() as usize).max(2);
        RateChan {
            baud,
            step: baud / fs,
            pll_gain: 0.02,
            pll: 0.0,
            dc: 0.0,
            dc_k: (1.0 / (32.0 * sps)) as f32,
            prev: 0.0,
            prev_raw: 0.0,
            edge: 0.0,
            last_mid: 0.0,
            level: 0.0,
            corr: 0.0,
            hist: VecDeque::with_capacity(65),
            collect: Vec::new(),
            syncs: 0,
            afc: Nco::new(0.0, fs),
            afc_hz: 0.0,
            afc_max: (1.5 * baud).max(2500.0),
            afc_acc: 0.0,
            afc_n: 0,
            // AFC update every 16 bits: settles within the preamble (every 64 bits missed
            // weak bursts that started 600 Hz off)
            afc_every: (16.0 * sps) as usize,
            // moving-sum pre-filter one bit long (first null at the bit rate; GMSK h = 0.5 is
            // about +-0.75 x the bit rate wide): best in the simulation, 1.5 / 2.5 x lost 2-4 dB
            pre: vec![Complex32::new(0.0, 0.0); ((fs / baud).round() as usize).max(1)],
            pi: 0,
            psum: Complex32::new(0.0, 0.0),
            zring: vec![Complex32::new(0.0, 0.0); len],
            zi: 0,
            wpre: vec![Complex32::new(0.0, 0.0); ((fs / (3.0 * baud)).round() as usize).max(1)],
            wi: 0,
            wsum: Complex32::new(0.0, 0.0),
            wlast: Complex32::new(1.0, 0.0),
        }
    }

    /// `raw`: the phase turned over the last bit (radians per sample)
    fn bit_sample(&mut self, raw: f32, sync: &[f32; 64], out: &mut Vec<(f64, Collect)>) {
        let ch = self;
        ch.dc += (raw - ch.dc) * ch.dc_k;
        let y = raw - ch.dc;
        let before = ch.pll;
        ch.pll += ch.step;
        if ch.pll >= 1.0 {
            ch.pll -= 1.0 - ch.corr;
            ch.corr = 0.0;
            let f = (ch.pll / ch.step).clamp(0.0, 1.0) as f32;
            ch.edge = y - f * (y - ch.prev);
        }
        if ch.pll >= 0.5 && before < 0.5 {
            let f = ((ch.pll - 0.5) / ch.step).clamp(0.0, 1.0) as f32;
            let mid = y - f * (y - ch.prev);
            let s = raw - f * (raw - ch.prev_raw);
            ch.level += 0.02 * (mid.abs() - ch.level);
            let l2 = (ch.level * ch.level).max(1e-12);
            let e = ((mid - ch.last_mid) * ch.edge / l2).clamp(-1.0, 1.0) as f64;
            ch.last_mid = mid;
            ch.corr = ch.pll_gain * e;
            ch.symbol(s, sync, out);
        }
        ch.prev = y;
        ch.prev_raw = raw;
    }

    fn symbol(&mut self, s: f32, sync: &[f32; 64], out: &mut Vec<(f64, Collect)>) {
        let mut k = 0;
        while k < self.collect.len() {
            let c = &mut self.collect[k];
            let v = (s - c.dc) * c.pol;
            let d = if v >= 0.0 { 1.0 } else { -1.0 };
            let e = v - d * c.amp;
            c.dc += 0.02 * e * c.pol;
            c.amp += 0.01 * (v.abs() - c.amp);
            let a = (v / c.amp.max(1e-9)) as f64;
            c.s1 += a.abs();
            c.s2 += a * a;
            c.soft.push((v / c.amp.max(1e-9)).clamp(-3.0, 3.0));
            if c.soft.len() == 64 {
                c.data_len = pls_data_len(pls_decide(&c.soft).0);
            }
            if c.soft.len() > 64 && c.soft.len() == 64 + coded_bits(c.data_len) {
                let c = self.collect.swap_remove(k);
                out.push((self.baud, c));
                continue;
            }
            k += 1;
        }
        self.hist.push_back(s);
        if self.hist.len() > 64 {
            self.hist.pop_front();
        }
        if self.hist.len() < 64 || self.collect.len() >= 6 {
            return;
        }
        if let Some((pol, dc, amp)) = sync_fit(self.hist.iter().copied(), sync, SYNC_ERRORS) {
            self.syncs += 1;
            self.collect.push(Collect { pol, dc, amp, soft: Vec::with_capacity(64 + coded_bits(223)), s1: 0.0, s2: 0.0, data_len: 223 });
        }
    }
}

/// Sync word match on soft symbols with their mean taken out: Some(polarity, dc, amplitude)
/// when at most `max_err` bits differ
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

/// USP decoder on channel IQ, all four bit rates at once
pub struct UspDecoder {
    fs: f64,
    sync: [f32; 64],
    chans: Vec<RateChan>,
    pub frames: VecDeque<UspFrame>,
    /// Good frames (unique)
    pub count: u64,
    /// Sync words whose frame did not decode (RS failed)
    pub bad: u64,
    /// Bit rate of the last good frame
    pub last_baud: f64,
    seen: VecDeque<(u64, Vec<u8>)>,
    samples: u64,
}

impl UspDecoder {
    /// `fs`: channel IQ rate (at least 3 samples per bit at the highest rate)
    pub fn new(fs: f64) -> Self {
        Self::with_rates(fs, &RATES)
    }

    pub fn with_rates(fs: f64, rates: &[f64]) -> Self {
        let mut sync = [0.0f32; 64];
        for (i, s) in sync.iter_mut().enumerate() {
            *s = if (SYNC >> (63 - i)) & 1 == 1 { 1.0 } else { -1.0 };
        }
        UspDecoder {
            fs,
            sync,
            chans: rates.iter().filter(|&&b| fs / b >= 3.0).map(|&b| RateChan::new(fs, b)).collect(),
            frames: VecDeque::new(),
            count: 0,
            bad: 0,
            last_baud: 0.0,
            seen: VecDeque::new(),
            samples: 0,
        }
    }

    pub fn rate(&self) -> f64 {
        self.fs
    }

    pub fn rates(&self) -> Vec<f64> {
        self.chans.iter().map(|c| c.baud).collect()
    }

    /// Sync words seen per bit rate
    pub fn syncs(&self) -> Vec<(f64, u64)> {
        self.chans.iter().map(|c| (c.baud, c.syncs)).collect()
    }

    /// Symbols collected so far by the frames being received (per rate)
    pub fn pending(&self) -> Vec<(f64, Vec<usize>)> {
        self.chans.iter().map(|c| (c.baud, c.collect.iter().map(|k| k.soft.len()).collect())).collect()
    }

    /// Input samples so far
    pub fn samples(&self) -> u64 {
        self.samples
    }

    /// Channel IQ (centred on the carrier, at the rate given to `new`)
    pub fn process_iq(&mut self, iq: &[Complex32]) {
        let mut out: Vec<(f64, Collect)> = Vec::new();
        let sync = self.sync;
        for ch in self.chans.iter_mut() {
            for &x in iq {
                let z = x * ch.afc.next();
                let old = ch.pre[ch.pi];
                ch.pre[ch.pi] = z;
                ch.psum += z - old;
                ch.pi += 1;
                if ch.pi == ch.pre.len() {
                    ch.pi = 0;
                    ch.psum = ch.pre.iter().sum();
                }
                // one-bit differential detector: the phase turned over a bit (+-pi/2 for
                // h = 0.5), modulo 2 pi, so the discriminator's clicks do not add up (4 dB
                // better than summing an FM discriminator over the bit in the simulation)
                let old = ch.zring[ch.zi];
                ch.zring[ch.zi] = ch.psum;
                ch.zi += 1;
                if ch.zi == ch.zring.len() {
                    ch.zi = 0;
                }
                let dp = (ch.psum * old.conj()).arg() / ch.zring.len() as f32;
                ch.bit_sample(dp, &sync, &mut out);
                // AFC: the mean of an FM discriminator behind a wider (3 x the bit rate)
                // pre-filter, so a signal far off still pulls the loop in
                let da = {
                    let old = ch.wpre[ch.wi];
                    ch.wpre[ch.wi] = z;
                    ch.wsum += z - old;
                    ch.wi += 1;
                    if ch.wi == ch.wpre.len() {
                        ch.wi = 0;
                        ch.wsum = ch.wpre.iter().sum();
                    }
                    let a = (ch.wsum * ch.wlast.conj()).arg();
                    ch.wlast = ch.wsum;
                    a
                };
                ch.afc_acc += da as f64;
                ch.afc_n += 1;
                if ch.afc_n == ch.afc_every {
                    let off = ch.afc_acc / ch.afc_n as f64 * self.fs / (2.0 * std::f64::consts::PI);
                    // acquisition: fast, leaking back to the centre in noise; inside a frame:
                    // slow, no leak (the frame's soft symbols track what is left)
                    ch.afc_hz = if ch.collect.is_empty() { 0.99 * ch.afc_hz + 0.5 * off } else { ch.afc_hz + 0.1 * off };
                    ch.afc_hz = ch.afc_hz.clamp(-ch.afc_max, ch.afc_max);
                    ch.afc.set(ch.afc_hz, self.fs);
                    ch.afc_acc = 0.0;
                    ch.afc_n = 0;
                }
            }
        }
        self.samples += iq.len() as u64;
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
        let Some(d) = decode_payload(&c.soft[64..], c.data_len) else {
            self.bad += 1;
            return;
        };
        if self.seen.iter().any(|(_, x)| *x == d.data) {
            return;
        }
        self.seen.push_back((self.samples, d.data.clone()));
        let n = c.soft.len() as f64;
        let m = c.s1 / n;
        let var = (c.s2 / n - m * m).max(1e-9);
        let snr_db = (10.0 * (m * m / var).log10()) as f32;
        self.count += 1;
        self.last_baud = baud;
        self.frames.push_back(UspFrame {
            payload: d.payload,
            data_len: c.data_len,
            baud,
            bit_errors: d.bit_errors,
            rs_errors: d.rs_errors,
            snr_db,
            sample: self.samples,
            inverted: c.pol < 0.0,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn pn_starts_like_ccsds() {
        let mut x = [0u8; 4];
        ccsds_pn(&mut x);
        assert_eq!(x, [0xff, 0x48, 0x0e, 0xc0]);
    }

    #[test]
    fn rs_roundtrip_and_corrections() {
        for len in [48usize, 223] {
            let data: Vec<u8> = (0..len).map(|i| (i * 31 + 7) as u8).collect();
            let cw = rs_encode(&data);
            let mut c = cw.clone();
            assert_eq!(rs_decode(&mut c), Some(0));
            for k in 0..16 {
                let n = c.len();
                c[(k * 13 + 3) % n] ^= (k as u8).wrapping_mul(37) | 1;
            }
            assert_eq!(rs_decode(&mut c), Some(16), "{len}");
            assert_eq!(c, cw);
            for k in 0..17 {
                let n = c.len();
                c[(k * 4 + 1) % n] ^= 0x5a;
            }
            let r = rs_decode(&mut c);
            assert!(r.is_none() || c != cw, "{r:?}");
        }
    }

    #[test]
    fn viterbi_corrects() {
        let bits: Vec<u8> = (0..2040).map(|i| ((i * 7 + i / 3) % 5 == 0) as u8).collect();
        let coded = conv_encode(&bits);
        let mut soft: Vec<f32> = coded.iter().map(|&b| if b == 1 { 1.0 } else { -1.0 }).collect();
        for i in (0..soft.len()).step_by(17) {
            soft[i] = -soft[i] * 0.5;
        }
        assert_eq!(viterbi(&soft), bits);
    }

    // gr-satellites qa_usp_deframer.py: two real frames (PLS + coded payload after the sync word)
    // and the AX.25 frames in them
    const QA_LONG: &str = "24 c8 d6 9c 06 17 78 af 8c f5 8d 82 57 a5 36 8e 58 c2 fa 4f ec bd 1a 64 95 5b 91 77 97 ce a8 09 f5 26 3e 74 a1 21 96 4c 8a 08 11 ec cf 08 8f bc 30 9f 88 7f 77 d3 8f b2 cf 77 07 59 c7 09 47 16 a5 ce 36 59 e8 ee 9a c7 80 69 23 35 26 3e ad 3a e4 53 21 08 12 bc 1f 43 46 4d c6 c2 8b e2 27 7c 4f fb f6 09 50 5e de 51 1c 3c 90 0e 66 e1 58 aa 0c 5b d5 da 18 75 f9 cb 3d d2 ec a7 f3 02 db 5a 97 38 d9 67 a3 ba 6b 1e 01 a4 8c d4 98 fa b4 eb 91 4c 84 20 4a f0 7d 0d 19 37 1b 0a 2c d6 bf 1f c7 10 cb 95 08 ae 91 05 be 3b fb 93 50 49 ad 3a 06 d8 62 5e 78 7a 9d b5 9c 48 0e ef c2 c1 6a 6a 85 75 d6 f6 f2 54 ce c0 c9 8a 95 cb e4 4a a3 74 5a f1 3c 68 6f 25 79 38 49 c8 8f b1 9f 92 77 c4 ff bf 60 95 05 ed e5 11 c3 c9 00 e6 6e 15 8a a0 c5 bd 5d a1 87 5f 9c b3 dd 2e ca 7f 30 2d b5 a9 73 8d 96 7a 3b a6 b1 e0 1a 48 cd 49 8f ab 4e b9 14 c8 42 04 af 07 d0 d1 93 71 b0 a2 f8 89 df 13 fe fd 82 54 17 b7 94 47 0f 24 03 99 b8 56 2a 83 16 f5 76 86 1d 7e 72 cf 74 bb 29 fc c0 b6 d6 a5 ce 36 59 e8 ee 9a c7 80 69 23 35 26 3e ad 3a e4 53 21 08 12 bc 1f 43 46 4d c6 c2 8b e2 27 7c 4f fb f6 09 50 5e de 51 1c 3c 90 0e 66 e1 58 aa 0c 5b d5 da 18 75 f9 cb 3d d2 ec a7 f3 02 db 5a 97 38 d9 67 a3 ba 6b 1e 01 a4 8c d4 98 fa b4 eb 91 4c 84 20 4a f0 7d 0d 19 37 1b 0a 2f 88 9d f1 3f ef d8 25 41 7b 79 44 70 f2 40 39 9b 85 62 a8 31 6f 57 68 61 d7 e7 2c f7 4b b2 9f cc 0b 6d 6a 5c e3 65 9e 8e e9 ac 75 48 a5 8a 95 f3 a4 12 87 01 0f 08 58 d8 fc 00 a1 9e 32 26 33 e3 00 c4 10 a0 df b5 3a b4 07 09 49 0b 27 d9 37 cf e9 59 8d 8c 93 65 49 05 01 70 b8 c5 d8 07 d0 ea b5 a4 06 46 eb 3a c8 05 f9 f3";
    const QA_SHORT: &str = "71 9d 83 c9 53 42 2d fa 8c f5 8d 82 6c 61 8a fe 58 c2 fa 4f ec bd 1a 64 95 5b 91 77 97 ce a8 09 f5 26 3e 74 a1 21 96 4c 8a 08 11 ec cf 08 8f bc e9 3f 50 49 a0 a3 8f b2 cf 77 07 59 fc cd fb 66 a5 ce 38 9d 1e 1b a1 9d 6f 57 8a 30 b3 04 b8 42 0a 8a c5 48 7f 98 18 3f a8 1d d8 8d 4f da 01 cc 4f fb f6 09 50 5e de 51 cb ba 35 b5 15 53 35 10 56 42 4d 4c bc b4 1e 52 4f 8a 5b f4 f7 2e 07 c9 5d 1e 20 5e d0 4c 7f 1f 13 1c 76 15 d9 46 b6 2d 75 51 c5 7e f8 50 72 67 42 5a 04 1e 6a e0 1a 7e 9d d0 29 f1 57 2c 20 fb 9e 20 1e fe ff ff f9 12 a0 d6 2d 46 76 1f 8d ee de f8 63 67 20 8c 8c bb 05 a7 95 0a d9 8b 4c 14 19 7b 07 29 46 99 5e 3c e5 e2 da ab 03 7c b5 25 53 14 ad e7 2b 61 ff 37 9e c8 d1 b3 8e db f8 6d 2c db f7 8e ed 31 b6 ab 5f 34 27 6e a5 1f 7b 31 b5 eb 6e 74 23 dc 5a bf 45 41 53 64 ad d5 9d 59 f2 2e e5 39 d6 e8 de b5 6b da 8b 84 3d b1 56 9f 51 4a c9 9d c6 34 7a aa 07 e4 bc 43 43 3d c5 9b 5b f1 8b 58 54 53 bb 59 c6 72 57 31 e3 83 af 4d d4 c5 68 4e 6e 7a 15 36 9e 3a 46 d0 4b c8 ae 7d 1b c4 f4 eb 65 87 49 ba 6f 9a 51 90 22 9e 12 95 ec b4 42 4a 85 76 5e 4f 49 50 83 4f 26 ea 29 5d a9 56 d3 24 b2 5c cd 1b ba 9e db d2 3b 72 1d 16 5b d1 57 72 ec 21 e6 7d 91 57 56 8a 0a dd 9a c2 a2 b7 b5 3d bb 11 bc 82 e9 9a 83 8d 8f 90 14 1b da c4 56 ca 2b b3 aa 9a 7b d2 49 2e cd 46 78 aa 6b f0 66 0f 64 cb 16 60 07 e6 55 12 67 2d 18 6a 17 12 92 db 25 97 69 45 b5 43 16 93 56 94 75 a1 fa a2 67 4e e8 d8 42 87 3b 2b e0 6b 5b 17 06 17 54 e4 c4 d6 d6 4b 7d 22 4f 33 2f b2 d2 59 45 49 ca b4 a5 53 c2 96 21 29 ec 88 a9 37 c3 0b 5e 58 c5 26 9c c2 ae a4 c4 4a 7a cc c0 74 1d 09";
    const QA_LONG_OUT: &str = "a464829c8c4060a4a66060a6406f00f01642020001004200000000 000000000000000000000000000000000000000000000000000000 000000000000000000000000000000001b1bff671f20250eaab140 60f43c01002400f01c";
    const QA_SHORT_OUT: &str = "a464829c8c4060a4a66060a6406f00f0e1ff020001000300002606";

    fn qa(frame: &str, out: &str, data_len: usize) {
        let b = hex(frame);
        let soft: Vec<f32> = b.iter().flat_map(|x| (0..8).rev().map(move |i| if (x >> i) & 1 == 1 { 1.0 } else { -1.0 })).collect();
        let (code, _) = pls_decide(&soft[..64]);
        assert_eq!(pls_data_len(code), data_len);
        let d = decode_payload(&soft[64..], data_len).expect("RS");
        assert_eq!(d.payload, hex(out));
        let f = Ax25Frame::parse(&d.payload).unwrap();
        assert_eq!((f.src.as_str(), f.dst.as_str()), ("RS00S-7", "R2ANF"));
        assert_eq!((d.bit_errors, d.rs_errors, d.data[0], d.data[1]), (0, 0, 0x08, 0xff));
    }

    #[test]
    fn gr_satellites_qa_frames() {
        qa(QA_LONG, QA_LONG_OUT, 223);
        qa(QA_SHORT, QA_SHORT_OUT, 48);
    }

    fn rng(seed: u64) -> impl FnMut() -> f64 {
        let mut s = seed | 1;
        move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            ((s >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        }
    }

    /// GMSK-ish IQ (h = 0.5) of `bits` at `baud * (1 + ppm)`, carrier at `cfo`, complex noise for
    /// `ebn0` dB, noise before and after
    fn gmsk_iq(bits: &[u8], fs: f64, baud: f64, ppm: f64, cfo: f64, ebn0: f64, seed: u64) -> Vec<Complex32> {
        let b = baud * (1.0 + ppm * 1e-6);
        let sig = crate::smog::fsk_iq(bits, fs, b, baud / 4.0, cfo);
        let pad = (0.3 * fs) as usize;
        let mut u = rng(seed);
        // Eb/N0 -> noise variance per complex sample: N0 = Eb / ebn0, Eb = fs / baud (|s| = 1)
        let n0 = (fs / baud) / 10f64.powf(ebn0 / 10.0);
        let sd = (n0 / 2.0).sqrt();
        let mut out = Vec::with_capacity(sig.len() + 2 * pad);
        for k in 0..sig.len() + 2 * pad {
            let s = if k >= pad && k < pad + sig.len() { sig[k - pad] } else { Complex32::new(0.0, 0.0) };
            let (u1, u2) = (u(), u());
            let r = (-2.0 * u1.ln()).sqrt() * sd;
            let a = 2.0 * std::f64::consts::PI * u2;
            out.push(s + Complex32::new((r * a.cos()) as f32, (r * a.sin()) as f32));
        }
        out
    }

    #[test]
    fn iq_roundtrip_all_rates() {
        let fs = 48_000.0;
        for (k, &baud) in RATES.iter().enumerate() {
            let mut iq = Vec::new();
            let mut sent = Vec::new();
            for j in 0..3u8 {
                let info: Vec<u8> = if j == 1 { b"short".to_vec() } else { (0..90).map(|i| (i as u8).wrapping_mul(j + 3)).collect() };
                let ax = Ax25Frame::ui("RS42S-1", "R2ANF", &[], &info);
                sent.push(ax.clone());
                // preamble: 64 bits 0101..., then the frame
                let mut bits: Vec<u8> = (0..64).map(|i| (i & 1) as u8).collect();
                bits.extend(frame_bits(&ax));
                // carrier 0.25 x the bit rate off, the clock 150 ppm fast, Eb/N0 9 dB
                iq.extend(gmsk_iq(&bits, fs, baud, 150.0, 0.25 * baud * if j == 2 { -1.0 } else { 1.0 }, 9.0, 7 + k as u64 * 3 + j as u64));
            }
            let mut d = UspDecoder::new(fs);
            for c in iq.chunks(1000) {
                d.process_iq(c);
            }
            let got: Vec<UspFrame> = d.frames.drain(..).collect();
            assert_eq!(got.len(), 3, "{baud}: {:?}", d.syncs());
            for (f, s) in got.iter().zip(&sent) {
                assert_eq!(&f.payload, s);
                assert_eq!(f.baud, baud);
                assert_eq!(f.ax25().unwrap().src, "RS42S-1");
            }
            assert_eq!(got[1].data_len, 48);
            assert_eq!(got[0].data_len, 223);
        }
    }

    /// Sensitivity: every frame at Eb/N0 6 dB (channel bits), each rate on its own
    #[test]
    fn decodes_at_6_db() {
        let fs = 48_000.0;
        for &baud in &RATES {
            for ebn0 in [6.0] {
                let mut d = UspDecoder::with_rates(fs, &[baud]);
                let mut n = 0;
                for j in 0..6u64 {
                    let ax = Ax25Frame::ui("RS42S-1", "R2ANF", &[], &[j as u8; 90]);
                    let mut bits: Vec<u8> = (0..64).map(|i| (i & 1) as u8).collect();
                    bits.extend(frame_bits(&ax));
                    let iq = gmsk_iq(&bits, fs, baud, 0.0, 0.0, ebn0, 100 + j);
                    d.process_iq(&iq);
                    n += d.frames.drain(..).count();
                }
                assert_eq!(n, 6, "{baud} Bd at {ebn0} dB: {n}/6, {} RS failures", d.bad);
            }
        }
    }

    #[test]
    fn inverted_signal_decodes() {
        let fs = 48_000.0;
        let ax = Ax25Frame::ui("RS40S-1", "R3DDF", &[], b"UmKA-1 test");
        let mut bits: Vec<u8> = (0..64).map(|i| (i & 1) as u8).collect();
        bits.extend(frame_bits(&ax).iter().map(|b| b ^ 1));
        let iq = gmsk_iq(&bits, fs, 9600.0, -100.0, -500.0, 12.0, 99);
        let mut d = UspDecoder::new(fs);
        d.process_iq(&iq);
        assert_eq!(d.frames.len(), 1);
        assert!(d.frames[0].inverted);
        assert_eq!(d.frames[0].text(), "RS40S-1>R3DDF: UmKA-1 test | 556d4b412d312074657374");
    }

    #[test]
    fn noise_gives_nothing() {
        let iq = gmsk_iq(&[], 48_000.0, 9600.0, 0.0, 0.0, 0.0, 5);
        let mut d = UspDecoder::new(48_000.0);
        for _ in 0..20 {
            d.process_iq(&iq);
        }
        assert_eq!(d.frames.len(), 0);
        assert_eq!(label(4800.0), "USP 4k8");
        assert_eq!(label(9600.0), "USP 9k6");
        assert_eq!(label(1200.0), "USP 1k2");
    }
}

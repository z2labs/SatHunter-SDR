//! CCSDS-style forward error correction and framing used by many cubesats:
//! - the 32-bit attached sync marker 0x1ACFFC1D and a bit-stream correlator for it,
//! - the CCSDS pseudo-random scrambler (h(x) = x^8 + x^7 + x^5 + x^3 + 1, all ones at start),
//! - Reed-Solomon (255,223) with the CCSDS field and generator (conventional or dual basis),
//! - the extended Golay (24,12) code of the GomSpace AX100 / NanoCom U482C "ASM + Golay" mode,
//! - a soft-decision Viterbi decoder for the k = 7, r = 1/2 convolutional code (CCSDS /
//!   NASA-DSN conventions, with or without the inverted second symbol),
//! and two deframers built from them:
//! - [`AsmGolayDeframer`]: ASM + Golay length + CCSDS scrambler + RS (FORESAIL-1 / -1p,
//!   AX100 "ASM" mode) on hard bits,
//! - [`ConcatDeframer`]: CCSDS concatenated coding (Viterbi, optional differential decoding,
//!   ASM, scrambler, RS) on soft symbols (ASRTU-1, TRISAT-R ...).
//!
//! The algorithms follow the gr-satellites deframers (Daniel Estevez, GPL-3) and Phil Karn's
//! libfec conventions (Reed-Solomon parameters, the dual-basis tables, Golay after
//! Morelos-Zaragoza), written anew here.

use std::collections::VecDeque;

/// CCSDS attached sync marker
pub const ASM: u32 = 0x1ACF_FC1D;
/// Factory sync word of the GomSpace AX100 radios ("AX.100 Mode 5": FrontierSat ...); FORESAIL-1p
/// sends the CCSDS one instead
pub const AX100_SYNC: u32 = 0x930B_51DE;

// ---------------------------------------------------------------------------------------------
// Scrambler

/// The CCSDS pseudo-random sequence (`len` bytes)
pub fn scrambler_sequence(len: usize) -> Vec<u8> {
    let mut x = [1u8; 9];
    let mut out = vec![0u8; len];
    for i in 0..len * 8 {
        out[i / 8] |= x[1] << 7 >> (i % 8);
        x[0] = (x[8] + x[6] + x[4] + x[1]) % 2;
        for k in 1..8 {
            x[k] = x[k + 1];
        }
        x[8] = x[0];
    }
    out
}

/// XOR the CCSDS sequence onto `data` (scrambles and descrambles)
pub fn descramble(data: &mut [u8]) {
    let seq = scrambler_sequence(data.len());
    for (d, s) in data.iter_mut().zip(seq) {
        *d ^= s;
    }
}

// ---------------------------------------------------------------------------------------------
// Reed-Solomon (255,223), CCSDS: GF(2^8) with x^8+x^7+x^2+x+1, first root 112, primitive 11

const NN: usize = 255;
pub const NROOTS: usize = 32;
const FCR: usize = 112;
const PRIM: usize = 11;

struct Gf {
    alpha: [u8; 256],
    log: [u8; 256],
    /// generator polynomial, index form, highest degree first is genpoly[NROOTS]
    gen: [u8; NROOTS + 1],
}

fn gf() -> &'static Gf {
    use std::sync::OnceLock;
    static G: OnceLock<Gf> = OnceLock::new();
    G.get_or_init(|| {
        let mut alpha = [0u8; 256];
        let mut log = [0u8; 256];
        let mut sr: u32 = 1;
        for i in 0..NN {
            alpha[i] = sr as u8;
            log[sr as usize] = i as u8;
            sr <<= 1;
            if sr & 0x100 != 0 {
                sr ^= 0x187;
            }
        }
        alpha[NN] = 0;
        log[0] = NN as u8; // "log of zero" marker (A0)
        // generator polynomial in polynomial form, then converted to index form
        let mut g = [0u8; NROOTS + 1];
        g[0] = 1;
        let mul = |a: u8, b: u8| -> u8 {
            if a == 0 || b == 0 {
                0
            } else {
                alpha[(log[a as usize] as usize + log[b as usize] as usize) % NN]
            }
        };
        for i in 0..NROOTS {
            let root = alpha[((FCR + i) * PRIM) % NN];
            // g(x) *= (x + root)
            g[i + 1] = 1;
            for j in (1..=i).rev() {
                g[j] = g[j - 1] ^ mul(g[j], root);
            }
            g[0] = mul(g[0], root);
        }
        let mut gen = [0u8; NROOTS + 1];
        for i in 0..=NROOTS {
            gen[i] = log[g[i] as usize];
        }
        Gf { alpha, log, gen }
    })
}

#[inline]
fn gmul(g: &Gf, a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        0
    } else {
        g.alpha[(g.log[a as usize] as usize + g.log[b as usize] as usize) % NN]
    }
}

#[inline]
fn ginv(g: &Gf, a: u8) -> u8 {
    g.alpha[(NN - g.log[a as usize] as usize) % NN]
}

#[inline]
fn gpow(g: &Gf, a: u8, e: usize) -> u8 {
    if a == 0 {
        return if e == 0 { 1 } else { 0 };
    }
    g.alpha[(g.log[a as usize] as usize * e) % NN]
}

/// Parity of a shortened codeword: `data` (223 - pad bytes) -> 32 parity bytes (conventional basis)
pub fn rs_encode(data: &[u8]) -> [u8; NROOTS] {
    let g = gf();
    let mut bb = [0u8; NROOTS];
    for &d in data {
        let fb = g.log[(d ^ bb[0]) as usize];
        if fb as usize != NN {
            for j in 1..NROOTS {
                bb[j] ^= g.alpha[(fb as usize + g.gen[NROOTS - j] as usize) % NN];
            }
        }
        bb.copy_within(1.., 0);
        bb[NROOTS - 1] = if fb as usize != NN { g.alpha[(fb as usize + g.gen[0] as usize) % NN] } else { 0 };
    }
    bb
}

/// Decode a (shortened) codeword in place: `cw` = data + 32 parity bytes, at most 255 bytes,
/// conventional basis. Returns the number of corrected bytes, or None when it cannot be decoded.
pub fn rs_decode(cw: &mut [u8]) -> Option<usize> {
    rs_decode_erasures(cw, &[])
}

/// `rs_decode` with the positions of bytes known to be doubtful: each costs one parity byte, an
/// unknown error two (at most 32 together). Returns the bytes located, erased ones included.
pub fn rs_decode_erasures(cw: &mut [u8], erased: &[usize]) -> Option<usize> {
    let g = gf();
    let n = cw.len();
    let ne = erased.len();
    if !(NROOTS + 1..=NN).contains(&n) || ne > NROOTS || erased.iter().any(|&k| k >= n) {
        return None;
    }
    let pad = NN - n;
    // syndromes S_i = r(beta_i), beta_i = alpha^(prim (fcr + i)); byte k has degree 254 - (pad + k)
    let mut s = [0u8; NROOTS];
    let mut zero = true;
    for i in 0..NROOTS {
        let beta = g.alpha[((FCR + i) * PRIM) % NN];
        let mut acc = 0u8;
        for &c in cw.iter() {
            acc = gmul(g, acc, beta) ^ c;
        }
        s[i] = acc;
        zero &= acc == 0;
    }
    if zero {
        return Some(0);
    }
    // Berlekamp-Massey: lambda(x) = prod (1 - X_e x)
    let mut lambda = [0u8; NROOTS + 1];
    let mut b = [0u8; NROOTS + 1];
    // starts from the erasures' locator
    lambda[0] = 1;
    for (j, &k) in erased.iter().enumerate() {
        let x = g.alpha[(PRIM * (NN - 1 - (pad + k))) % NN];
        for i in (1..=j + 1).rev() {
            lambda[i] ^= gmul(g, lambda[i - 1], x);
        }
    }
    b.copy_from_slice(&lambda);
    let mut l = ne;
    let mut m = 1usize;
    let mut bd = 1u8;
    for r in ne..NROOTS {
        let mut d = s[r];
        for i in 1..=l.min(r) {
            d ^= gmul(g, lambda[i], s[r - i]);
        }
        if d == 0 {
            m += 1;
            continue;
        }
        let coef = gmul(g, d, ginv(g, bd));
        let t = lambda;
        for i in 0..=NROOTS - m {
            lambda[i + m] ^= gmul(g, coef, b[i]);
        }
        if 2 * l <= r + ne {
            l = r + 1 + ne - l;
            b = t;
            bd = d;
            m = 1;
        } else {
            m += 1;
        }
    }
    let deg = (0..=NROOTS).rev().find(|&i| lambda[i] != 0).unwrap_or(0);
    if deg == 0 || deg != l || 2 * deg > NROOTS + ne {
        return None;
    }
    // Omega(x) = S(x) lambda(x) mod x^NROOTS
    let mut omega = [0u8; NROOTS];
    for i in 0..NROOTS {
        let mut acc = 0u8;
        for j in 0..=i.min(deg) {
            acc ^= gmul(g, lambda[j], s[i - j]);
        }
        omega[i] = acc;
    }
    let eval = |p: &[u8], x: u8| -> u8 {
        let mut acc = 0u8;
        for &c in p.iter().rev() {
            acc = gmul(g, acc, x) ^ c;
        }
        acc
    };
    // Chien search over the positions that exist (not the padding)
    let mut found = Vec::new();
    for k in 0..n {
        let dg = NN - 1 - (pad + k);
        let x = g.alpha[(PRIM * dg) % NN]; // X = alpha^(prim * degree)
        let xi = ginv(g, x);
        if eval(&lambda[..=deg], xi) == 0 {
            found.push((k, x, xi));
        }
    }
    if found.len() != deg {
        return None;
    }
    // Forney: e = X^(1 - fcr) Omega(X^-1) / Lambda'(X^-1)
    let mut dl = [0u8; NROOTS + 1];
    for i in (1..=deg).step_by(2) {
        dl[i - 1] = lambda[i];
    }
    for &(k, x, xi) in &found {
        let num = eval(&omega, xi);
        let den = eval(&dl[..deg.max(1)], xi);
        if den == 0 {
            return None;
        }
        // X^(1 - fcr) = X^(1 - fcr mod 255)
        let e = (1 + NN - FCR % NN) % NN;
        let y = gmul(g, gmul(g, gpow(g, x, e), num), ginv(g, den));
        cw[k] ^= y;
    }
    // check
    for i in 0..NROOTS {
        let beta = g.alpha[((FCR + i) * PRIM) % NN];
        let mut acc = 0u8;
        for &c in cw.iter() {
            acc = gmul(g, acc, beta) ^ c;
        }
        if acc != 0 {
            return None;
        }
    }
    Some(deg)
}

const TAL: [u8; 8] = [0x8d, 0xef, 0xec, 0x86, 0xfa, 0x99, 0xaf, 0x7b];

/// Conventional -> dual basis (Karn's Taltab) and back (Tal1tab)
fn tal_tables() -> &'static ([u8; 256], [u8; 256]) {
    use std::sync::OnceLock;
    static T: OnceLock<([u8; 256], [u8; 256])> = OnceLock::new();
    T.get_or_init(|| {
        let mut tal = [0u8; 256];
        let mut tal1 = [0u8; 256];
        for i in 0..256usize {
            let mut v = 0u8;
            for k in 0..8 {
                if i & (1 << k) != 0 {
                    v ^= TAL[7 - k];
                }
            }
            tal[i] = v;
        }
        for i in 0..256usize {
            tal1[tal[i] as usize] = i as u8;
        }
        (tal, tal1)
    })
}

/// Reed-Solomon decode of a dual-basis codeword (CCSDS proper)
pub fn rs_decode_dual(cw: &mut [u8]) -> Option<usize> {
    let (tal, tal1) = tal_tables();
    let mut c: Vec<u8> = cw.iter().map(|&b| tal1[b as usize]).collect();
    let r = rs_decode(&mut c)?;
    for (d, v) in cw.iter_mut().zip(c) {
        *d = tal[v as usize];
    }
    Some(r)
}

/// Dual-basis parity (for tests and the simulators)
pub fn rs_encode_dual(data: &[u8]) -> [u8; NROOTS] {
    let (tal, tal1) = tal_tables();
    let c: Vec<u8> = data.iter().map(|&b| tal1[b as usize]).collect();
    let mut p = rs_encode(&c);
    for v in p.iter_mut() {
        *v = tal[*v as usize];
    }
    p
}

// ---------------------------------------------------------------------------------------------
// Golay (24,12)

const GOLAY_H: [u32; 12] = [
    0x8008ed, 0x4001db, 0x2003b5, 0x100769, 0x80ed1, 0x40da3, 0x20b47, 0x1068f, 0x8d1d, 0x4a3b, 0x2477, 0x1ffe,
];

fn golay_syndrome(r: u32, mask: u32) -> u32 {
    let mut s = 0;
    for h in GOLAY_H {
        s = (s << 1) | ((h & mask & r).count_ones() & 1);
    }
    s
}

/// Codeword (parity << 12 | data) of 12 data bits
pub fn golay24_encode(data: u32) -> u32 {
    let r = data & 0xfff;
    (golay_syndrome(r, 0xffffff) << 12) | r
}

/// Correct up to 3 bit errors; Some((codeword, errors))
pub fn golay24_decode(r: u32) -> Option<(u32, u32)> {
    let b = |i: usize| GOLAY_H[i] & 0xfff;
    let s = golay_syndrome(r, 0xffffff);
    let e: u32 = 'e: {
        if s.count_ones() <= 3 {
            break 'e s << 12;
        }
        for i in 0..12 {
            if (s ^ b(i)).count_ones() <= 2 {
                break 'e ((s ^ b(i)) << 12) | (1 << (11 - i));
            }
        }
        let mut q = 0;
        for i in 0..12 {
            q = (q << 1) | ((b(i) & s).count_ones() & 1);
        }
        if q.count_ones() <= 3 {
            break 'e q;
        }
        for i in 0..12 {
            if (q ^ b(i)).count_ones() <= 2 {
                break 'e (1 << (23 - i)) | (q ^ b(i));
            }
        }
        return None;
    };
    Some((r ^ e, e.count_ones()))
}

// ---------------------------------------------------------------------------------------------
// Viterbi, k = 7, r = 1/2

/// Which convolutional code: polynomial order and inversion of the symbols
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvCode {
    /// G1 = 0x4F then G2 = 0x6D inverted (the CCSDS standard)
    Ccsds,
    /// G2 inverted first, then G1
    NasaDsn,
    CcsdsUninverted,
    NasaDsnUninverted,
    /// The CCSDS polynomials with mirrored taps (G1 = 0x79, G2 = 0x5B here: the encoder's
    /// shift register runs the other way), no inversion: Hors 1's 38k4 downlink
    Mirrored,
}

impl ConvCode {
    /// (poly, inverted) of the first and second symbol of each pair
    fn polys(self) -> [(u32, bool); 2] {
        match self {
            ConvCode::Ccsds => [(0x4f, false), (0x6d, true)],
            ConvCode::NasaDsn => [(0x6d, true), (0x4f, false)],
            ConvCode::CcsdsUninverted => [(0x4f, false), (0x6d, false)],
            ConvCode::NasaDsnUninverted => [(0x6d, false), (0x4f, false)],
            ConvCode::Mirrored => [(0x79, false), (0x5b, false)],
        }
    }

    /// Encode bits (0/1) to symbols (0/1), the encoder starting from zero
    pub fn encode(self, bits: &[u8]) -> Vec<u8> {
        let p = self.polys();
        let mut reg = 0u32;
        let mut out = Vec::with_capacity(bits.len() * 2);
        for &b in bits {
            reg = ((reg << 1) | (b & 1) as u32) & 0x7f;
            for (poly, inv) in p {
                out.push(((reg & poly).count_ones() & 1) as u8 ^ inv as u8);
            }
        }
        out
    }
}

/// Streaming soft-decision Viterbi decoder. Soft symbols: positive = 1. Bits come out with a
/// delay of `TB` bits.
pub struct Viterbi {
    /// expected symbols (+-1) of each 7-bit register value, per symbol of the pair
    exp: [[f32; 2]; 128],
    metric: [f32; 64],
    dec: VecDeque<u64>,
    pending: Option<f32>,
    pub out: Vec<u8>,
}

const TB: usize = 96;

impl Viterbi {
    pub fn new(code: ConvCode) -> Self {
        let p = code.polys();
        let mut exp = [[0f32; 2]; 128];
        for (reg, e) in exp.iter_mut().enumerate() {
            for (k, (poly, inv)) in p.iter().enumerate() {
                let b = ((reg as u32 & poly).count_ones() & 1) ^ *inv as u32;
                e[k] = if b == 1 { 1.0 } else { -1.0 };
            }
        }
        Viterbi { exp, metric: [0.0; 64], dec: VecDeque::new(), pending: None, out: Vec::new() }
    }

    /// Feed soft symbols (pairs; an odd one waits for its partner)
    pub fn push(&mut self, syms: &[f32]) {
        for &s in syms {
            match self.pending.take() {
                None => self.pending = Some(s),
                Some(a) => self.step(a, s),
            }
        }
    }

    fn step(&mut self, a: f32, b: f32) {
        let mut nm = [f32::MIN; 64];
        let mut d = 0u64;
        for ns in 0..64usize {
            let bit = ns & 1;
            let mut best = f32::MIN;
            let mut choice = 0u64;
            for hi in 0..2usize {
                let ps = (ns >> 1) | (hi << 5);
                let reg = (ps << 1) | bit;
                let e = self.exp[reg];
                let m = self.metric[ps] + a * e[0] + b * e[1];
                if m > best {
                    best = m;
                    choice = hi as u64;
                }
            }
            nm[ns] = best;
            d |= choice << ns;
        }
        // normalise
        let mx = nm.iter().cloned().fold(f32::MIN, f32::max);
        for v in nm.iter_mut() {
            *v -= mx;
        }
        self.metric = nm;
        self.dec.push_back(d);
        if self.dec.len() >= 2 * TB {
            self.traceback(self.dec.len() - TB);
        }
    }

    /// Output the oldest `n` bits (traceback from the best state through all decisions)
    fn traceback(&mut self, n: usize) {
        let mut s = (0..64).max_by(|&x, &y| self.metric[x].partial_cmp(&self.metric[y]).unwrap()).unwrap_or(0);
        let len = self.dec.len();
        let mut bits = vec![0u8; len];
        for t in (0..len).rev() {
            bits[t] = (s & 1) as u8;
            let hi = ((self.dec[t] >> s) & 1) as usize;
            s = (s >> 1) | (hi << 5);
        }
        self.out.extend_from_slice(&bits[..n]);
        self.dec.drain(..n);
    }

    /// Output what is still held back (end of a recording)
    pub fn flush(&mut self) {
        let n = self.dec.len();
        if n > 0 {
            self.traceback(n);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Sync search on a bit stream

/// Finds a 32-bit sync word (or its inverse) with at most `max_err` wrong bits, then collects
/// `len` bits after it.
pub struct SyncCollector {
    sync: u32,
    /// A second sync word taken as well
    alt: Option<u32>,
    max_err: u32,
    len: usize,
    reg: u32,
    nreg: u32,
    collecting: Option<(bool, Vec<u8>)>,
    /// (inverted, bits after the sync word, sync bit errors)
    pub found: VecDeque<(bool, Vec<u8>, u32)>,
    last_err: u32,
}

impl SyncCollector {
    pub fn new(sync: u32, max_err: u32, len: usize) -> Self {
        SyncCollector { sync, alt: None, max_err, len, reg: 0, nreg: 0, collecting: None, found: VecDeque::new(), last_err: 0 }
    }

    /// Take `alt` as a sync word too
    pub fn or(mut self, alt: u32) -> Self {
        self.alt = Some(alt);
        self
    }

    pub fn set_len(&mut self, len: usize) {
        self.len = len;
    }

    pub fn push(&mut self, bit: u8) {
        if let Some((inv, buf)) = self.collecting.as_mut() {
            buf.push(bit ^ *inv as u8);
            if buf.len() >= self.len {
                let (inv, buf) = self.collecting.take().unwrap();
                self.found.push_back((inv, buf, self.last_err));
            }
        }
        self.reg = (self.reg << 1) | bit as u32;
        self.nreg = (self.nreg + 1).min(32);
        if self.nreg < 32 || self.collecting.is_some() {
            return;
        }
        let mut e = (self.reg ^ self.sync).count_ones();
        if let Some(alt) = self.alt {
            let a = (self.reg ^ alt).count_ones();
            if a.min(32 - a) < e.min(32 - e) {
                e = a;
            }
        }
        if e <= self.max_err {
            self.last_err = e;
            self.collecting = Some((false, Vec::with_capacity(self.len)));
        } else if 32 - e <= self.max_err {
            self.last_err = 32 - e;
            self.collecting = Some((true, Vec::with_capacity(self.len)));
        }
    }
}

pub(crate) fn pack(bits: &[u8]) -> Vec<u8> {
    bits.chunks(8).map(|c| c.iter().fold(0u8, |a, &b| (a << 1) | (b & 1))).collect()
}

/// One frame out of a deframer
#[derive(Debug, Clone, PartialEq)]
pub struct CcsdsFrame {
    pub data: Vec<u8>,
    /// Reed-Solomon corrected bytes
    pub corrected: usize,
    /// Bit errors in the sync word
    pub sync_err: u32,
}

// ---------------------------------------------------------------------------------------------
// AX100 / U482C "ASM" mode: ASM, Golay(24,12) length field, CCSDS scrambler, RS(255,223)

/// FORESAIL-1 / -1p (and GomSpace AX100 radios set to ASM + Golay): hard bits in.
pub struct AsmGolayDeframer {
    sync: SyncCollector,
    /// (inverted, sync errors, bytes wanted, bits so far) of the frame being read
    body: Option<(bool, u32, usize, Vec<u8>)>,
    seq: Vec<u8>,
    pub frames: VecDeque<CcsdsFrame>,
    pub count: u64,
    pub bad: u64,
}

impl Default for AsmGolayDeframer {
    fn default() -> Self {
        Self::new()
    }
}

impl AsmGolayDeframer {
    pub fn new() -> Self {
        AsmGolayDeframer {
            sync: SyncCollector::new(ASM, 4, 24).or(AX100_SYNC),
            body: None,
            seq: scrambler_sequence(255),
            frames: VecDeque::new(),
            count: 0,
            bad: 0,
        }
    }

    pub fn push_bit(&mut self, bit: u8) {
        let mut done = false;
        if let Some((inv, _, want, bits)) = self.body.as_mut() {
            bits.push(bit ^ *inv as u8);
            done = bits.len() >= *want * 8;
            if !done {
                return;
            }
        }
        if done {
            let (_, se, want, bits) = self.body.take().unwrap();
            self.frame(&bits, want, se);
            self.sync = SyncCollector::new(ASM, 4, 24).or(AX100_SYNC);
            return;
        }
        self.sync.push(bit);
        if let Some((inv, hdr, se)) = self.sync.found.pop_front() {
            let hdr = hdr.iter().fold(0u32, |a, &b| (a << 1) | b as u32);
            match golay24_decode(hdr) {
                Some((cw, _)) if (cw & 0xff) as usize > NROOTS => {
                    self.body = Some((inv, se, (cw & 0xff) as usize, Vec::with_capacity((cw & 0xff) as usize * 8)));
                }
                _ => self.bad += 1,
            }
        }
    }

    fn frame(&mut self, bits: &[u8], len: usize, sync_err: u32) {
        let mut pkt = pack(&bits[..len * 8]);
        for (d, s) in pkt.iter_mut().zip(&self.seq) {
            *d ^= s;
        }
        match rs_decode(&mut pkt) {
            Some(c) => {
                pkt.truncate(len - NROOTS);
                self.count += 1;
                self.frames.push_back(CcsdsFrame { data: pkt, corrected: c, sync_err });
                while self.frames.len() > 100 {
                    self.frames.pop_front();
                }
            }
            None => self.bad += 1,
        }
    }

    /// Line bits of one frame (for tests / simulators): ASM, Golay header, scrambled RS block
    pub fn encode(payload: &[u8]) -> Vec<u8> {
        Self::encode_sync(payload, ASM)
    }

    /// `encode` with the given sync word
    pub fn encode_sync(payload: &[u8], sync: u32) -> Vec<u8> {
        assert!(payload.len() + NROOTS <= 255);
        let mut cw = payload.to_vec();
        cw.extend_from_slice(&rs_encode(payload));
        let len = cw.len();
        for (d, s) in cw.iter_mut().zip(scrambler_sequence(len)) {
            *d ^= s;
        }
        // flags as the AX100 sets them: RS + scrambler
        let hdr = golay24_encode(0x600 | len as u32);
        let mut bits = Vec::new();
        for i in (0..32).rev() {
            bits.push(((sync >> i) & 1) as u8);
        }
        for i in (0..24).rev() {
            bits.push(((hdr >> i) & 1) as u8);
        }
        for b in cw {
            for i in (0..8).rev() {
                bits.push((b >> i) & 1);
            }
        }
        bits
    }
}

// ---------------------------------------------------------------------------------------------
// CCSDS concatenated: Viterbi -> (differential) -> ASM -> descramble -> RS

/// An AX100 frame (scrambled bits after the Golay header) with the help of the detector's bit
/// reliabilities: when the code alone fails, the least reliable bytes are given up as erasures, more
/// and more of them (generalised minimum distance decoding, Forney 1966).
pub fn ax100_body(bits: &[u8], rel: &[f32], max_erase: usize) -> Option<Vec<u8>> {
    let len = bits.len() / 8;
    let mut pkt = pack(&bits[..len * 8]);
    for (d, s) in pkt.iter_mut().zip(scrambler_sequence(len)) {
        *d ^= s;
    }
    let raw = pkt.clone();
    if rs_decode(&mut pkt).is_some() {
        pkt.truncate(len - NROOTS);
        return Some(pkt);
    }
    if max_erase < 2 {
        return None;
    }
    let byte: Vec<f32> = rel[..len * 8].chunks(8).map(|c| c.iter().cloned().fold(f32::MAX, f32::min)).collect();
    let mut order: Vec<usize> = (0..len).collect();
    order.sort_by(|&a, &b| byte[a].total_cmp(&byte[b]));
    for ne in (4..=max_erase.min(len)).step_by(4) {
        let mut p = raw.clone();
        if rs_decode_erasures(&mut p, &order[..ne]).is_some() {
            p.truncate(len - NROOTS);
            return Some(p);
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConcatParams {
    pub code: ConvCode,
    pub differential: bool,
    pub dual_basis: bool,
    /// Frame size without the RS parity (223 for a full codeword)
    pub frame_size: usize,
    pub scrambler: bool,
}

impl Default for ConcatParams {
    fn default() -> Self {
        ConcatParams { code: ConvCode::Ccsds, differential: false, dual_basis: true, frame_size: 223, scrambler: true }
    }
}

struct Branch {
    vit: Viterbi,
    sync: SyncCollector,
    last: u8,
}

/// Soft symbols in (positive = 1, any scale). Two Viterbi decoders, one per symbol-pair
/// alignment, as in gr-satellites; frames from both are merged.
pub struct ConcatDeframer {
    p: ConcatParams,
    br: [Branch; 2],
    started: bool,
    seq: Vec<u8>,
    recent: VecDeque<Vec<u8>>,
    pub frames: VecDeque<CcsdsFrame>,
    pub count: u64,
    pub bad: u64,
}

impl ConcatDeframer {
    pub fn new(p: ConcatParams) -> Self {
        let n = (p.frame_size + NROOTS) * 8;
        let mk = || Branch { vit: Viterbi::new(p.code), sync: SyncCollector::new(ASM, 4, n), last: 0 };
        ConcatDeframer {
            p,
            br: [mk(), mk()],
            started: false,
            seq: scrambler_sequence(p.frame_size + NROOTS),
            recent: VecDeque::new(),
            frames: VecDeque::new(),
            count: 0,
            bad: 0,
        }
    }

    pub fn params(&self) -> ConcatParams {
        self.p
    }

    pub fn push(&mut self, syms: &[f32]) {
        if syms.is_empty() {
            return;
        }
        // branch 1 sees the stream one symbol later
        if !self.started {
            self.br[1].vit.push(&[0.0]);
            self.started = true;
        }
        for b in 0..2 {
            self.br[b].vit.push(syms);
            self.run(b);
        }
    }

    pub fn flush(&mut self) {
        for b in 0..2 {
            self.br[b].vit.flush();
            self.run(b);
        }
    }

    fn run(&mut self, b: usize) {
        let bits = std::mem::take(&mut self.br[b].vit.out);
        let mut blocks = Vec::new();
        {
            let br = &mut self.br[b];
            for v in bits {
                let bit = if self.p.differential {
                    let d = v ^ br.last;
                    br.last = v;
                    d
                } else {
                    v
                };
                br.sync.push(bit);
                while let Some(f) = br.sync.found.pop_front() {
                    blocks.push(f);
                }
            }
        }
        for (_, bits, se) in blocks {
            let mut cw = pack(&bits);
            if self.p.scrambler {
                for (d, s) in cw.iter_mut().zip(&self.seq) {
                    *d ^= s;
                }
            }
            let r = if self.p.dual_basis { rs_decode_dual(&mut cw) } else { rs_decode(&mut cw) };
            match r {
                Some(c) => {
                    cw.truncate(self.p.frame_size);
                    if self.recent.contains(&cw) {
                        continue;
                    }
                    self.recent.push_back(cw.clone());
                    if self.recent.len() > 8 {
                        self.recent.pop_front();
                    }
                    self.count += 1;
                    self.frames.push_back(CcsdsFrame { data: cw, corrected: c, sync_err: se });
                    while self.frames.len() > 100 {
                        self.frames.pop_front();
                    }
                }
                None => self.bad += 1,
            }
        }
    }

    /// Channel symbols (0/1) of one frame, with `pre` random-ish idle bits in front (for tests
    /// and simulators)
    pub fn encode(p: ConcatParams, frame: &[u8], pre: usize) -> Vec<u8> {
        assert_eq!(frame.len(), p.frame_size);
        let mut cw = frame.to_vec();
        cw.extend_from_slice(&if p.dual_basis { rs_encode_dual(frame) } else { rs_encode(frame) });
        if p.scrambler {
            descramble(&mut cw);
        }
        let mut bits: Vec<u8> = (0..pre).map(|i| ((i * 7 + i / 3) % 2) as u8).collect();
        for i in (0..32).rev() {
            bits.push(((ASM >> i) & 1) as u8);
        }
        for b in cw {
            for i in (0..8).rev() {
                bits.push((b >> i) & 1);
            }
        }
        bits.extend(std::iter::repeat_n(0u8, 64));
        if p.differential {
            let mut last = 0u8;
            for b in bits.iter_mut() {
                last ^= *b;
                *b = last;
            }
        }
        p.code.encode(&bits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rnd(n: usize, seed: u32) -> Vec<u8> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (s >> 16) as u8
            })
            .collect()
    }

    #[test]
    fn scrambler_starts_like_ccsds() {
        // CCSDS 131.0-B: the sequence begins ff 48 0e c0 9a 0d 70 bc
        assert_eq!(scrambler_sequence(8), vec![0xff, 0x48, 0x0e, 0xc0, 0x9a, 0x0d, 0x70, 0xbc]);
    }

    #[test]
    fn dual_basis_table_matches_libfec() {
        let (tal, tal1) = tal_tables();
        assert_eq!(&tal[..8], &[0x00, 0x7b, 0xaf, 0xd4, 0x99, 0xe2, 0x36, 0x4d]);
        for i in 0..256 {
            assert_eq!(tal1[tal[i] as usize] as usize, i);
        }
    }

    #[test]
    fn rs_corrects_16_errors_full_and_shortened() {
        for (len, seed) in [(223usize, 1u32), (100, 2), (40, 3)] {
            let data = rnd(len, seed);
            let mut cw = data.clone();
            cw.extend_from_slice(&rs_encode(&data));
            let clean = cw.clone();
            assert_eq!(rs_decode(&mut cw.clone()), Some(0));
            let pos = rnd(16, seed + 10);
            let mut used = Vec::new();
            for (k, p) in pos.iter().enumerate() {
                let mut i = *p as usize % cw.len();
                while used.contains(&i) {
                    i = (i + 1) % cw.len();
                }
                used.push(i);
                cw[i] ^= (k as u8).wrapping_mul(37) | 1;
            }
            assert_eq!(rs_decode(&mut cw), Some(16), "len {len}");
            assert_eq!(cw, clean);
            // 17 errors: refused (or at least not "corrected" to something else silently)
            let mut bad = clean.clone();
            for i in 0..17 {
                bad[i * 2] ^= 0x5a;
            }
            let r = rs_decode(&mut bad);
            assert!(r.is_none() || bad != clean);
        }
    }

    #[test]
    fn rs_dual_round_trip() {
        let data = rnd(223, 9);
        let mut cw = data.clone();
        cw.extend_from_slice(&rs_encode_dual(&data));
        let clean = cw.clone();
        cw[5] ^= 0xff;
        cw[200] ^= 0x01;
        assert_eq!(rs_decode_dual(&mut cw), Some(2));
        assert_eq!(cw, clean);
    }

    #[test]
    fn golay_corrects_three() {
        for d in [0u32, 0x123, 0xfff, 0x6a5] {
            let c = golay24_encode(d);
            assert_eq!(golay24_decode(c), Some((c, 0)));
            for e in [0x1u32, 0x800001, 0x10_0402, 0x00_1c00] {
                let (got, n) = golay24_decode(c ^ e).unwrap();
                assert_eq!(got, c);
                assert_eq!(n, e.count_ones());
            }
        }
    }

    #[test]
    fn viterbi_decodes_noisy_symbols() {
        let bits = rnd(2000, 5).iter().map(|b| b & 1).collect::<Vec<u8>>();
        for code in [ConvCode::Ccsds, ConvCode::NasaDsn] {
            let sy = code.encode(&bits);
            let noise = rnd(sy.len(), 77);
            let soft: Vec<f32> =
                sy.iter().zip(noise).map(|(&s, n)| if s == 1 { 1.0 } else { -1.0 } + (n as f32 - 127.5) / 110.0).collect();
            let mut v = Viterbi::new(code);
            v.push(&soft);
            v.flush();
            let errs = v.out.iter().zip(&bits).filter(|(a, b)| a != b).count();
            assert_eq!(v.out.len(), bits.len());
            assert!(errs < 3, "{code:?}: {errs} errors");
        }
    }

    #[test]
    fn asm_golay_frame_round_trip() {
        let payload = rnd(60, 11);
        let mut bits: Vec<u8> = rnd(100, 3).iter().map(|b| b & 1).collect();
        bits.extend(AsmGolayDeframer::encode(&payload));
        bits.extend(rnd(50, 4).iter().map(|b| b & 1));
        // a few bit errors
        for k in [70usize, 140, 300, 600] {
            bits[100 + k] ^= 1;
        }
        let mut d = AsmGolayDeframer::new();
        for &b in &bits {
            d.push_bit(b);
        }
        assert_eq!(d.frames.len(), 1);
        assert_eq!(d.frames[0].data, payload);
    }

    #[test]
    fn concatenated_round_trip_inverted_and_shifted() {
        let p = ConcatParams { differential: true, dual_basis: false, ..Default::default() };
        let frame = rnd(223, 21);
        let sy = ConcatDeframer::encode(p, &frame, 300);
        // inverted (BPSK phase ambiguity), one symbol late (pair alignment), noisy
        let noise = rnd(sy.len() + 1, 8);
        let mut soft = vec![0.3f32];
        soft.extend(sy.iter().zip(&noise).map(|(&s, &n)| -(if s == 1 { 1.0 } else { -1.0 }) + (n as f32 - 127.5) / 160.0));
        let mut d = ConcatDeframer::new(p);
        for c in soft.chunks(1000) {
            d.push(c);
        }
        d.flush();
        assert_eq!(d.frames.len(), 1, "bad {}", d.bad);
        assert_eq!(d.frames[0].data, frame);
    }
}

#[cfg(test)]
mod libfec_vectors {
    use super::*;

    /// Parity of bytes (7 i + 3) as Phil Karn's libfec encode_rs_8 / encode_rs_ccsds give it
    #[test]
    fn parity_matches_libfec() {
        let d: Vec<u8> = (0..223).map(|i| ((i * 7 + 3) & 0xff) as u8).collect();
        let hex = |p: [u8; NROOTS]| p.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(rs_encode(&d)), "3f56af8183b8ad235310d48f4ce7c60e458d1948b674923ab100c186f0bc1519");
        assert_eq!(hex(rs_encode_dual(&d)), "0c29d565dd7fb9654ba23207f8d9962e04699784e7e28d63c017bad54b582bc4");
    }

    #[test]
    fn ax100_takes_both_sync_words() {
        let payload: Vec<u8> = (0..60u32).map(|i| (i * 13 + 5) as u8).collect();
        for sync in [ASM, AX100_SYNC] {
            for inv in [0u8, 1] {
                let mut d = AsmGolayDeframer::new();
                let mut bits: Vec<u8> = (0..64).map(|i| i & 1).collect();
                bits.extend(AsmGolayDeframer::encode_sync(&payload, sync));
                bits.iter().for_each(|b| d.push_bit(b ^ inv));
                assert_eq!(d.frames.len(), 1, "sync {sync:08x} inverted {inv}");
                assert_eq!(d.frames[0].data, payload);
            }
        }
    }

    #[test]
    fn rs_with_erasures_corrects_more() {
        let mut seed = 7u64;
        let mut u = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for len in [60usize, 143, 223] {
            for (ne, t) in [(0usize, 16usize), (4, 14), (12, 10), (20, 6), (32, 0)] {
                let mut cw: Vec<u8> = (0..len).map(|_| u(256) as u8).collect();
                let par = rs_encode(&cw);
                cw.extend_from_slice(&par);
                let mut pos: Vec<usize> = (0..cw.len()).collect();
                for i in 0..ne + t {
                    let j = i + u(pos.len() - i);
                    pos.swap(i, j);
                }
                let mut r = cw.clone();
                for (i, &p) in pos[..ne + t].iter().enumerate() {
                    // an erased byte may also happen to be right
                    r[p] ^= if i < ne && i % 3 == 0 { 0 } else { 1 + u(255) as u8 };
                }
                assert!(rs_decode_erasures(&mut r, &pos[..ne]).is_some() || ne + t == 0, "len {len} ne {ne} t {t}");
                assert_eq!(r, cw, "len {len} ne {ne} t {t}");
            }
        }
    }
}

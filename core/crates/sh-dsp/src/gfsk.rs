//! Sequence detector for short 2-FSK / GFSK packets with a known sync word, a few dB more
//! sensitive than the discriminator.
//!
//! Made for the Geoscan family (CC1125 packets, 9k6, modulation index 1): in the recordings of
//! Geoscan-6 and InnoSat16 (2026-12-26, hand-made antenna left on the ground, Eb/N0 around 8 dB)
//! the discriminator leaves 4 - 6 wrong bits in each 592-bit frame, this 0 - 1.
//!
//! - The burst's centre comes from the 0101 preamble: three lines, half the bit rate apart.
//! - A 4-state Viterbi detector over the phase of the signal, each survivor carrying its own
//!   phase reference (slowly forgetting, so a frequency error of ~1 % of the bit rate is fine).
//!   Each bit gets a reliability (soft-output Viterbi).
//! - The symbol clock is not tracked: all eight phases are tried (packets are < 0.1 s).
//! - Up to two of the ten least reliable bits may be corrected by the CRC, and only behind a sync
//!   word with at most two wrong bits, so noise does not turn into frames.

use crate::Complex32;
use rustfft::FftPlanner;
use std::f64::consts::PI;

/// Samples per symbol the detector works at
const N: usize = 8;
/// Bits the CRC may correct are looked for among this many least reliable ones
const WEAK: usize = 10;

/// How a packet looks on the air
pub struct Packet<'a> {
    pub sync: u32,
    /// allowed frame sizes (bytes, with the CRC)
    pub sizes: &'a [usize],
    /// whitening sequence (at least the largest size)
    pub white: &'a [u8],
    /// CRC over the frame without its last two bytes (which hold it, high byte first)
    pub crc: fn(&[u8]) -> u16,
}

/// A decoded packet: data without the CRC, bits the CRC corrected
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub data: Vec<u8>,
    pub fixed: usize,
}

struct Templates {
    /// conjugated waveform of the middle symbol for (previous, this, next) bit
    t: [[Complex32; N]; 8],
    /// phase step over the symbol, rad
    step: [f32; 8],
}

impl Templates {
    fn new(h: f64, bt: f64) -> Self {
        // Gaussian-filtered rectangular frequency pulse over three symbols
        let s = 2f64.ln().sqrt() / (2.0 * PI * bt);
        let q = |x: f64| 0.5 * (1.0 + erf(x / (std::f64::consts::SQRT_2 * s)));
        let mut g = [0f64; 3 * N];
        for (i, v) in g.iter_mut().enumerate() {
            let t = (i as f64 + 0.5) / N as f64 - 1.5;
            *v = q(t + 0.5) - q(t - 0.5);
        }
        let sum: f64 = g.iter().sum();
        let mut out = Templates { t: [[Complex32::new(0.0, 0.0); N]; 8], step: [0.0; 8] };
        for c in 0..8 {
            let b = |k: usize| if c >> k & 1 == 1 { 1.0 } else { -1.0 };
            let mut ph = 0f64;
            for i in 0..N {
                let f = (b(2) * g[2 * N + i] + b(1) * g[N + i] + b(0) * g[i]) / sum;
                let mid = PI * h * (ph + 0.5 * f);
                out.t[c][i] = Complex32::new(mid.cos() as f32, -mid.sin() as f32);
                ph += f;
            }
            out.step[c] = (PI * h * ph) as f32;
        }
        out
    }
}

/// Error function (Abramowitz & Stegun 7.1.26, good to 1.5e-7)
fn erf(x: f64) -> f64 {
    let t = 1.0 / (1.0 + 0.3275911 * x.abs());
    let y = 1.0 - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t * (-x * x).exp();
    y.copysign(x)
}

/// Burst mixed down from `hz`, low-passed at `cut` and resampled to N samples per symbol
fn resample(x: &[Complex32], fs: f64, baud: f64, hz: f64, cut: f64) -> Vec<Complex32> {
    let mut z = x.to_vec();
    crate::Nco::new(hz, fs).mix(&mut z);
    // windowed-sinc kernel sampled at 1/PH of an input sample
    const PH: usize = 32;
    let half = ((2.2 * fs / cut).ceil() as usize).max(4);
    let kern: Vec<f32> = (0..=2 * half * PH)
        .map(|i| {
            let t = i as f64 / PH as f64 - half as f64;
            let a = 2.0 * PI * cut * t / fs;
            let sinc = if a.abs() < 1e-9 { 1.0 } else { a.sin() / a };
            (2.0 * cut / fs * sinc * (0.54 + 0.46 * (PI * t / half as f64).cos())) as f32
        })
        .collect();
    let step = fs / (N as f64 * baud);
    let n = (z.len() as f64 / step) as usize;
    (0..n)
        .map(|k| {
            let t = k as f64 * step;
            let c = t.floor() as i64;
            let fr = t - c as f64;
            let mut s = Complex32::new(0.0, 0.0);
            for j in c - half as i64 + 1..=c + half as i64 {
                if j < 0 || j as usize >= z.len() {
                    continue;
                }
                let i = ((c - j) as f64 + fr + half as f64) * PH as f64;
                s += z[j as usize] * kern[(i.round() as usize).min(kern.len() - 1)];
            }
            s
        })
        .collect()
}

/// Bits and their reliabilities for one symbol phase
fn viterbi(x: &[Complex32], t: &Templates, keep: f32, rot: f32) -> (Vec<u8>, Vec<f32>) {
    let nb = x.len() / N;
    let mut m = [0f32; 4];
    let mut r = [Complex32::new(0.0, 0.0); 4];
    let mut p = [Complex32::new(1.0, 0.0); 4];
    let steps: Vec<Complex32> = t.step.iter().map(|s| Complex32::new(s.cos(), -s.sin())).collect();
    let turn = Complex32::new(rot.cos(), -rot.sin());
    // chosen predecessor and the margin over the other one
    let mut hist = vec![[0u8; 4]; nb];
    let mut marg = vec![[0f32; 4]; nb];
    for k in 0..nb {
        let s = &x[k * N..(k + 1) * N];
        let mut c = [Complex32::new(0.0, 0.0); 8];
        for (cc, tt) in c.iter_mut().zip(&t.t) {
            for i in 0..N {
                *cc += s[i] * tt[i];
            }
        }
        let (mut nm, mut nr, mut np) = ([f32::MIN; 4], r, p);
        for s in 0..4 {
            for nx in 0..2 {
                let b = s << 1 | nx;
                let v = c[b] * p[s];
                let q = m[s] + (r[s] + v).norm() - r[s].norm();
                let ns = b & 3;
                if q > nm[ns] {
                    marg[k][ns] = if nm[ns] == f32::MIN { f32::MAX } else { q - nm[ns] };
                    nm[ns] = q;
                    nr[ns] = r[s] * keep + v;
                    np[ns] = p[s] * steps[b] * turn;
                    hist[k][ns] = s as u8;
                } else {
                    marg[k][ns] = nm[ns] - q;
                }
            }
        }
        let top = nm.iter().cloned().fold(f32::MIN, f32::max);
        for s in 0..4 {
            m[s] = nm[s] - top;
            p[s] = np[s] / np[s].norm().max(1e-9);
        }
        r = nr;
    }
    // trace back; at each step the losing path is followed a few bits to see which bits it
    // would have changed
    let mut st = (0..4).max_by(|&a, &b| m[a].total_cmp(&m[b])).unwrap_or(0);
    let mut path = vec![0usize; nb + 1];
    path[nb] = st;
    for k in (0..nb).rev() {
        st = hist[k][st] as usize;
        path[k] = st;
    }
    let bits: Vec<u8> = (0..nb).map(|k| (path[k] & 1) as u8).collect();
    let mut rel = vec![f32::MAX; nb];
    for k in 0..nb {
        let d = marg[k][path[k + 1]];
        // the other predecessor differs in the older bit
        let mut o = path[k] ^ 2;
        let mut j = k;
        while j > 0 && k - j < 10 {
            j -= 1;
            o = hist[j][o] as usize;
            if (o & 1) as u8 != bits[j] {
                rel[j] = rel[j].min(d);
            }
            if o == path[j] {
                break;
            }
        }
    }
    (bits, rel)
}

/// Centre of a 0101 preamble: the frequency with lines half a bit rate either side (Hz)
fn preamble_centre(x: &[Complex32], fs: f64, baud: f64, max_hz: f64) -> f64 {
    // the preamble is in the first part of the burst (with up to 10 ms of noise before it)
    let len = x.len().min((0.03 * fs) as usize + (96.0 * fs / baud) as usize);
    let n = (4 * len).next_power_of_two();
    let mut b = vec![Complex32::new(0.0, 0.0); n];
    b[..len].copy_from_slice(&x[..len]);
    FftPlanner::<f32>::new().plan_fft_forward(n).process(&mut b);
    let bin = fs / n as f64;
    let at = |f: f64| b[((f / bin).round() as i64).rem_euclid(n as i64) as usize].norm_sqr();
    let k = (max_hz / bin) as i64;
    let mut best = (0.0, 0.0);
    for i in -k..=k {
        let f = i as f64 * bin;
        let v = at(f - 0.5 * baud).min(at(f + 0.5 * baud));
        if v > best.0 {
            best = (v, f);
        }
    }
    best.1
}

/// Change of the check (computed CRC xor received CRC) caused by each single bit of a frame
fn syndromes(size: usize, crc: fn(&[u8]) -> u16) -> Vec<u16> {
    let mut z = vec![0u8; size - 2];
    let c0 = crc(&z);
    (0..size * 8)
        .map(|k| {
            if k >= (size - 2) * 8 {
                return 0x8000 >> (k - (size - 2) * 8);
            }
            z[k / 8] ^= 0x80 >> (k % 8);
            let c = crc(&z) ^ c0;
            z[k / 8] ^= 0x80 >> (k % 8);
            c
        })
        .collect()
}

/// Packets in a burst of channel IQ. `hint`: another estimate of its centre (Hz).
pub fn decode(x: &[Complex32], fs: f64, baud: f64, hint: f64, max_hz: f64, pk: &Packet) -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    if x.len() < (40.0 * fs / baud) as usize || fs < 2.0 * baud {
        return out;
    }
    let syn: Vec<Vec<u16>> = pk.sizes.iter().map(|&s| syndromes(s, pk.crc)).collect();
    let f0 = preamble_centre(x, fs, baud, max_hz);
    let t = Templates::new(1.0, 1.0);
    for f in [f0, hint] {
        if f == hint && (hint - f0).abs() < 0.015 * baud {
            continue;
        }
        let y = resample(x, fs, baud, f, 0.73 * baud);
        // (bit position, data, wrong bits corrected, votes)
        let mut cand: Vec<(usize, Vec<u8>, usize, usize)> = Vec::new();
        for (turn, df) in [0.0, -0.004, 0.004, -0.008, 0.008].into_iter().enumerate() {
            let mut seen = false;
            for keep in [0.9f32, 0.8] {
                for ph in 0..N.min(y.len()) {
                    let (bits, rel) = viterbi(&y[ph..], &t, keep, (2.0 * PI * df) as f32);
                    seen |= deframe(&bits, &rel, pk, &syn, &mut cand);
                }
                if !seen {
                    break;
                }
            }
            // no sync word near the estimate either side: not a packet
            if !seen && turn == 2 {
                break;
            }
            if cand.iter().any(|c| c.2 == 0) {
                break;
            }
        }
        // the best reading at each place
        cand.sort_by_key(|c| (c.2, std::cmp::Reverse(c.3)));
        let mut taken: Vec<usize> = Vec::new();
        for (at, data, fixed, _) in cand {
            if taken.iter().any(|&a| a.abs_diff(at) < 64) {
                continue;
            }
            taken.push(at);
            out.push(Found { data, fixed });
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

/// AX100 "ASM + Golay" frames (GomSpace AX100 Mode 5) in a burst of channel IQ, for the bursts the
/// discriminator loses: same detector, the check is the frame's own Reed-Solomon code. Radios are
/// set to different deviations, so a few modulation indices are tried (InnoCube: 0.67).
pub fn decode_ax100(x: &[Complex32], fs: f64, baud: f64, hint: f64, max_hz: f64) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    if x.len() < (40.0 * fs / baud) as usize || fs < 2.0 * baud {
        return out;
    }
    let f0 = preamble_centre(x, fs, baud, max_hz);
    for f in [f0, hint] {
        if f == hint && (hint - f0).abs() < 0.015 * baud {
            continue;
        }
        let y = resample(x, fs, baud, f, 0.73 * baud);
        for h in [0.667, 0.5] {
            let t = Templates::new(h, 0.5);
            for (turn, df) in [0.0, -0.005, 0.005, -0.01, 0.01].into_iter().enumerate() {
                let mut seen = false;
                for ph in 0..N.min(y.len()) {
                    let (bits, _) = viterbi(&y[ph..], &t, 0.9, (2.0 * PI * df) as f32);
                    let mut d = crate::ccsds::AsmGolayDeframer::new();
                    bits.iter().for_each(|&b| d.push_bit(b));
                    seen |= d.bad > 0 || d.count > 0;
                    for fr in d.frames.drain(..) {
                        if !out.contains(&fr.data) {
                            out.push(fr.data);
                        }
                    }
                }
                if !out.is_empty() {
                    return out;
                }
                // no sync word near the estimate either side: not a packet
                if !seen && turn == 2 {
                    break;
                }
            }
        }
    }
    out
}

/// AX.25 frames (G3RUH scrambler, NRZI, HDLC) in a piece of channel IQ centred on `hint` to
/// within a few percent of the bit rate, for the frames the discriminator loses. The check is the
/// frame's CRC-16; each frame comes once. (With 36 tries per piece a noise frame passes the CRC now
/// and then: the caller should want a known header or a second check.)
/// `h`: modulation index.
pub fn decode_g3ruh(x: &[Complex32], fs: f64, baud: f64, hint: f64, h: f64) -> Vec<crate::fsk9600::RawFrame> {
    let mut out: Vec<crate::fsk9600::RawFrame> = Vec::new();
    if x.len() < (150.0 * fs / baud) as usize || fs < 2.0 * baud {
        return out;
    }
    let t = Templates::new(h, 0.5);
    let y = resample(x, fs, baud, hint, 0.73 * baud);
    for df in DF {
        for ph in (0..N.min(y.len())).step_by(2) {
            let (bits, _) = viterbi(&y[ph..], &t, 0.9, (2.0 * PI * df) as f32);
            let mut d = crate::fsk9600::G3ruhDecoder::with_rate(fs.max(2.0 * baud), baud);
            bits.iter().for_each(|&b| d.push_line_bit(b));
            for fr in d.frames.drain(..) {
                if !out.iter().any(|o| o.data == fr.data) {
                    out.push(fr);
                }
            }
        }
    }
    out
}
const DF: [f64; 9] = [0.0, -0.005, 0.005, -0.01, 0.01, -0.015, 0.015, -0.02, 0.02];

/// Look for sync words and frames in detected bits; true if a sync word was there
fn deframe(bits: &[u8], rel: &[f32], pk: &Packet, syn: &[Vec<u16>], cand: &mut Vec<(usize, Vec<u8>, usize, usize)>) -> bool {
    let mut reg = 0u32;
    let mut seen = false;
    for k in 0..bits.len() {
        reg = reg << 1 | bits[k] as u32;
        if k < 31 || (reg ^ pk.sync).count_ones() > 2 {
            continue;
        }
        seen = true;
        let a = k + 1;
        for (&size, syn) in pk.sizes.iter().zip(syn) {
            if a + size * 8 > bits.len() {
                continue;
            }
            let mut f: Vec<u8> = bits[a..a + size * 8].chunks(8).map(|c| c.iter().fold(0, |v, b| v << 1 | b)).collect();
            for (d, w) in f.iter_mut().zip(pk.white) {
                *d ^= w;
            }
            let s = (pk.crc)(&f[..size - 2]) ^ u16::from_be_bytes([f[size - 2], f[size - 1]]);
            let mut flip: Option<Vec<usize>> = (s == 0).then(Vec::new);
            if s != 0 {
                let mut w: Vec<usize> = (0..size * 8).collect();
                w.select_nth_unstable_by(WEAK, |&i, &j| rel[a + i].total_cmp(&rel[a + j]));
                w.truncate(WEAK);
                'o: for (n, &i) in w.iter().enumerate() {
                    if syn[i] == s {
                        flip = Some(vec![i]);
                        break;
                    }
                    for &j in &w[..n] {
                        if syn[i] ^ syn[j] == s {
                            flip = Some(vec![i, j]);
                            break 'o;
                        }
                    }
                }
            }
            let Some(flip) = flip else { continue };
            for &i in &flip {
                f[i / 8] ^= 0x80 >> (i % 8);
            }
            f.truncate(size - 2);
            match cand.iter_mut().find(|c| c.0.abs_diff(a) < 3 && c.1 == f) {
                Some(c) => {
                    c.2 = c.2.min(flip.len());
                    c.3 += 1;
                }
                None => cand.push((a, f, flip.len(), 1)),
            }
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One AX100 burst as InnoCube sends it (deviation 3.1 kHz), 1.4 kHz off, at Eb/N0 6 dB
    #[test]
    fn ax100_burst_near_the_noise() {
        let payload: Vec<u8> = (0..143).map(|i| (i * 37 + 5) as u8).collect();
        let mut bits: Vec<u8> = (0..320).map(|i| (i & 1) as u8).collect();
        bits.extend(crate::ccsds::AsmGolayDeframer::encode(&payload));
        let (fs, baud) = (48_000.0, 9600.0);
        let mut seed = 12345u64;
        let mut uni = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) as f64 + 0.5) / (1u64 << 31) as f64
        };
        let sigma = (fs / baud / 10f64.powf(0.6) / 2.0).sqrt();
        let mut ph = 0f64;
        let mut x = Vec::new();
        for i in 0..bits.len() * 5 + 800 {
            let on = i >= 400 && i < 400 + bits.len() * 5;
            let mut v = (0.0, 0.0);
            if on {
                ph += 2.0 * PI * (1400.0 + if bits[(i - 400) / 5] == 1 { 3100.0 } else { -3100.0 }) / fs;
                v = (ph.cos(), ph.sin());
            }
            let (r, a) = ((-2.0 * uni().ln()).sqrt() * sigma, 2.0 * PI * uni());
            x.push(Complex32::new((v.0 + r * a.cos()) as f32, (v.1 + r * a.sin()) as f32));
        }
        assert_eq!(decode_ax100(&x, fs, baud, 1400.0, 5000.0), vec![payload]);
    }
}

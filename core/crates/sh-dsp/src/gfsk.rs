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

use crate::tune::tune;
use crate::Complex32;
use rustfft::FftPlanner;
use std::f64::consts::PI;

/// Samples per symbol the detector works at
const N: usize = 8;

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
    let (b, r, _) = viterbi_events(x, t, keep, rot);
    (b, r)
}

/// A path that nearly won: how much it lost by, and the bits it would have changed: bit i of the
/// mask is for the decided bit `end` - 1 - i. In GMSK that is mostly two neighbours together, so
/// these are what an error looks like, not single bits.
#[derive(Clone, Copy, Debug)]
struct Event {
    margin: f32,
    end: usize,
    mask: u16,
}

impl Event {
    fn bits(self) -> impl Iterator<Item = usize> {
        (0..16).filter(move |i| self.mask >> i & 1 == 1).map(move |i| self.end - 1 - i)
    }
}

/// `viterbi` with the runner-up at every step (for list decoding: Hagenauer & Hoeher 1989, the
/// soft-output Viterbi; Kanaan et al. 2025, a list of paths with the CRC for AIS from satellites)
fn viterbi_events(x: &[Complex32], t: &Templates, keep: f32, rot: f32) -> (Vec<u8>, Vec<f32>, Vec<Event>) {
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
    let mut events = Vec::with_capacity(nb);
    for k in 0..nb {
        let mut mask = 0u16;
        let d = marg[k][path[k + 1]];
        // the other predecessor differs in the older bit
        let mut o = path[k] ^ 2;
        let mut j = k;
        while j > 0 && k - j < 10 {
            j -= 1;
            o = hist[j][o] as usize;
            if (o & 1) as u8 != bits[j] {
                rel[j] = rel[j].min(d);
                mask |= 1 << (k - 1 - j);
            }
            if o == path[j] {
                if mask != 0 {
                    events.push(Event { margin: d, end: k, mask });
                }
                break;
            }
        }
    }
    (bits, rel, events)
}

/// The samples turned back by the phase the detected bits leave over (decision-directed phase
/// estimate, smoothed over `win` symbols either side): the second detection of a packet can then
/// lean on a longer phase memory. `x`, `bits` as given to and got from `viterbi`.
fn rephase(x: &[Complex32], bits: &[u8], t: &Templates, win: usize) -> Vec<Complex32> {
    let nb = bits.len();
    let mut p = Complex32::new(1.0, 0.0);
    let mut z = Vec::with_capacity(nb + 1);
    z.push(Complex32::new(0.0, 0.0)); // running sum
    for k in 0..nb {
        let b = |i: usize| bits.get(i).copied().unwrap_or(0) as usize;
        let c = if k > 0 { b(k - 1) << 2 } else { 0 } | b(k) << 1 | b(k + 1);
        let v: Complex32 = (0..N).map(|i| x[k * N + i] * t.t[c][i]).sum::<Complex32>() * p;
        z.push(z[k] + v);
        p *= Complex32::new(t.step[c].cos(), -t.step[c].sin());
        p /= p.norm().max(1e-9);
    }
    let mut out = Vec::with_capacity(nb * N);
    for k in 0..nb {
        let v = z[(k + win + 1).min(nb)] - z[k.saturating_sub(win)];
        let r = if v.norm() > 0.0 { v.conj() / v.norm() } else { Complex32::new(1.0, 0.0) };
        out.extend(x[k * N..(k + 1) * N].iter().map(|s| s * r));
    }
    out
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
    // the narrow pulse gets more frames on the whole, the wide one some weak packets the other loses
    let shapes = [tune!("c_bt", 0.503), tune!("c_bt2", 1.0)].map(|bt| Templates::new(tune!("c_h", 1.0), bt));
    for f in [f0, hint] {
        if f == hint && (hint - f0).abs() < 0.015 * baud {
            continue;
        }
        let y = resample(x, fs, baud, f, tune!("c_cut", 0.88) * baud);
        for t in &shapes {
            // (bit position, data, wrong bits corrected, votes)
            let mut any = false;
            let mut cand: Vec<(usize, Vec<u8>, usize, usize)> = Vec::new();
            for (turn, df) in [0.0, -0.004, 0.004, -0.008, 0.008].into_iter().map(|d| d * tune!("c_df", 1.367)).enumerate() {
                let mut seen = false;
                for keep in [tune!("c_keep1", 0.9) as f32, tune!("c_keep2", 0.78) as f32] {
                    for ph in 0..N.min(y.len()) {
                        let (mut bits, mut rel, mut ev) = viterbi_events(&y[ph..], t, keep, (2.0 * PI * df) as f32);
                        let n = cand.len();
                        let sync = deframe(&bits, &rel, &ev, pk, &syn, &mut cand);
                        seen |= sync;
                        if sync && cand.len() == n && tune!("c_iter", 0.0) >= 1.0 {
                            let rot = -2.0 * PI * df / N as f64;
                            let mut z: Vec<Complex32> = y[ph..].iter().enumerate().map(|(i, v)| v * Complex32::from_polar(1.0, (rot * i as f64) as f32)).collect();
                            for _ in 0..tune!("c_iter", 0.0) as usize {
                                z = rephase(&z, &bits, t, tune!("c_win", 16.0) as usize);
                                (bits, rel, ev) = viterbi_events(&z, t, tune!("c_keep3", 0.96) as f32, 0.0);
                                deframe(&bits, &rel, &ev, pk, &syn, &mut cand);
                            }
                        }
                    }
                    if !seen {
                        break;
                    }
                }
                any |= seen;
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
                return out;
            }
            if !any {
                break;
            }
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
        let y = resample(x, fs, baud, f, tune!("a_cut", 0.74) * baud);
        for h in [tune!("a_h1", 0.67), tune!("a_h2", 0.5)] {
            let t = Templates::new(h, tune!("a_bt", 0.74));
            for (turn, df) in [0.0, -0.005, 0.005, -0.01, 0.01].into_iter().map(|d| d * tune!("a_df", 1.32)).enumerate() {
                let mut seen = false;
                for ph in 0..N.min(y.len()) {
                    let mut rot = (2.0 * PI * df) as f32;
                    let mut keep = tune!("a_keep", 0.84) as f32;
                    let mut z = std::borrow::Cow::Borrowed(&y[ph..]);
                    for again in 0..=tune!("a_iter", 1.0) as usize {
                        let (bits, rel) = viterbi(&z, &t, keep, rot);
                        let (sync, failed, frames) = ax100_frames(&bits, &rel);
                        seen |= sync;
                        for f in frames {
                            if !out.contains(&f) {
                                out.push(f);
                            }
                        }
                        if !failed || again == tune!("a_iter", 1.0) as usize {
                            break;
                        }
                        // (the turn of `rot` per symbol first, then what is left)
                        if again == 0 {
                            let mut w = z.to_vec();
                            w.iter_mut().enumerate().for_each(|(i, v)| *v *= Complex32::from_polar(1.0, -rot * i as f32 / N as f32));
                            z = w.into();
                            rot = 0.0;
                        }
                        z = rephase(&z, &bits, &t, tune!("a_win", 15.0) as usize).into();
                        keep = tune!("a_keep2", 0.985) as f32;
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

/// AX100 frames in detected bits: (a sync word was there, one of them gave no frame, frames)
fn ax100_frames(bits: &[u8], rel: &[f32]) -> (bool, bool, Vec<Vec<u8>>) {
    use crate::ccsds::{ax100_body, golay24_decode, ASM, AX100_SYNC};
    let (mut seen, mut failed, mut out) = (false, false, Vec::new());
    let max = tune!("a_sync", 4.0) as u32;
    let mut reg = 0u32;
    let mut k = 0;
    while k < bits.len() {
        reg = reg << 1 | bits[k] as u32;
        k += 1;
        if k < 32 {
            continue;
        }
        let e = (reg ^ ASM).count_ones();
        let a = (reg ^ AX100_SYNC).count_ones();
        let inv = if e <= max || a <= max { 0 } else if 32 - e <= max || 32 - a <= max { 1 } else { continue };
        if k + 24 > bits.len() {
            break;
        }
        seen = true;
        let hdr = bits[k..k + 24].iter().fold(0u32, |r, &b| r << 1 | (b ^ inv) as u32);
        let Some((cw, _)) = golay24_decode(hdr) else { continue };
        let len = (cw & 0xff) as usize;
        if len <= 32 || k + 24 + len * 8 > bits.len() {
            continue;
        }
        let r = k + 24..k + 24 + len * 8;
        let body: Vec<u8> = bits[r.clone()].iter().map(|b| b ^ inv).collect();
        match ax100_body(&body, &rel[r.clone()], tune!("a_erase", 7.0) as usize) {
            Some(f) => {
                out.push(f);
                k = r.end;
                reg = 0;
            }
            None => failed = true,
        }
    }
    (seen, failed, out)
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
    let t = Templates::new(h, tune!("g_bt", 0.5));
    let y = resample(x, fs, baud, hint, tune!("g_cut", 0.73) * baud);
    let add = |out: &mut Vec<crate::fsk9600::RawFrame>, fr: crate::fsk9600::RawFrame| {
        if !out.iter().any(|o| o.data == fr.data) {
            out.push(fr);
        }
    };
    let frames = |bits: &[u8]| {
        let mut d = crate::fsk9600::G3ruhDecoder::with_rate(fs.max(2.0 * baud), baud);
        bits.iter().for_each(|&b| d.push_line_bit(b));
        d.frames
    };
    let (iter, weak) = (tune!("g_iter", 1.0) as usize, tune!("g_weak", 11.0) as usize);
    // the readings with the clearest bits, for a second look
    let mut best: Vec<(f32, f64, usize, Vec<u8>, Vec<Event>)> = Vec::new();
    for df in DF.map(|d| d * tune!("g_df", 1.0)) {
        for ph in (0..N.min(y.len())).step_by(2) {
            let (bits, rel, ev) = viterbi_events(&y[ph..], &t, tune!("g_keep", 0.9) as f32, (2.0 * PI * df) as f32);
            frames(&bits).into_iter().for_each(|f| add(&mut out, f));
            if iter > 0 || weak > 0 {
                let mut r = rel.clone();
                let m = r.len() / 2;
                let q = *r.select_nth_unstable_by(m, f32::total_cmp).1;
                best.push((q, df, ph, bits, by_bit(ev, &rel)));
                best.sort_by(|a, b| b.0.total_cmp(&a.0));
                best.truncate(tune!("g_best", 3.0) as usize);
            }
        }
    }
    for (_, df, ph, bits, ev) in best {
        if weak > 0 {
            g3ruh_repair(&bits, &ev, weak).into_iter().for_each(|f| add(&mut out, f));
        }
        let mut b = bits;
        let rot = -2.0 * PI * df / N as f64;
        let mut z: Vec<Complex32> = y[ph..].iter().enumerate().map(|(i, v)| v * Complex32::from_polar(1.0, (rot * i as f64) as f32)).collect();
        for _ in 0..iter {
            z = rephase(&z, &b, &t, tune!("g_win", 23.0) as usize);
            let (n, rel, ev) = viterbi_events(&z, &t, tune!("g_keep2", 0.968) as f32, 0.0);
            frames(&n).into_iter().for_each(|f| add(&mut out, f));
            if weak > 0 {
                g3ruh_repair(&n, &by_bit(ev, &rel), weak).into_iter().for_each(|f| add(&mut out, f));
            }
            b = n;
        }
    }
    out
}

/// The runner-up paths, or (g_ev = 0) single bits with their reliabilities
fn by_bit(ev: Vec<Event>, rel: &[f32]) -> Vec<Event> {
    if tune!("g_ev", 1.0) >= 1.0 {
        return ev;
    }
    rel.iter().enumerate().map(|(k, &m)| Event { margin: m, end: k + 1, mask: 1 }).collect()
}

/// AX.25 frames one, two or three errors away: the runner-up paths between two flags are put in
/// until the CRC is right (the CRC as a correction, as done for AIS from satellites: Prevost et al.
/// 2011, 2012). A repaired frame must have an AX.25 header, since with this many tries a wrong one
/// passes the CRC now and then.
fn g3ruh_repair(line: &[u8], ev: &[Event], weak: usize) -> Vec<crate::fsk9600::RawFrame> {
    let n = line.len();
    let mut out = Vec::new();
    if n < 200 {
        return out;
    }
    let at = |v: &[u8], k: usize, d: usize| if k >= d { v[k - d] } else { 0 };
    let ds: Vec<u8> = (0..n).map(|k| line[k] ^ at(line, k, 12) ^ at(line, k, 17)).collect();
    let nz: Vec<u8> = (0..n).map(|k| (ds[k] == at(&ds, k, 1)) as u8).collect();
    let mut flags = Vec::new();
    let mut reg = 0u8;
    for (k, &b) in nz.iter().enumerate() {
        reg = reg << 1 | b;
        if reg == 0x7e {
            flags.push(k + 1);
        }
    }
    let read = |v: &[u8]| -> Option<Vec<u8>> {
        let (mut ones, mut f, mut cur, mut nb) = (0, Vec::with_capacity(v.len() / 8), 0u8, 0);
        for &b in v {
            if ones == 5 {
                if b == 1 {
                    return None;
                }
                ones = 0;
                continue;
            }
            ones = if b == 1 { ones + 1 } else { 0 };
            cur = cur >> 1 | b << 7;
            nb += 1;
            if nb == 8 {
                f.push(cur);
                nb = 0;
            }
        }
        (nb == 0 && f.len() >= 18).then_some(f)
    };
    let good = |f: &[u8]| crate::afsk::crc16(&f[..f.len() - 2]) == u16::from_le_bytes([f[f.len() - 2], f[f.len() - 1]]);
    for w in flags.windows(2) {
        let (a, b) = (w[0], w[1] - 8);
        if b < a + 144 || b > a + 2700 {
            continue;
        }
        if read(&nz[a..b]).is_some_and(|f| good(&f)) {
            continue; // found already
        }
        // a wrong line bit reaches the frame's bits 0, 1, 12, 13, 17 and 18 later
        let lo = a.saturating_sub(18);
        let i0 = ev.partition_point(|e| e.end <= lo);
        let i1 = ev.partition_point(|e| e.end <= b);
        let mut c: Vec<Event> = ev[i0..i1].to_vec();
        c.sort_unstable_by(|p, q| p.margin.total_cmp(&q.margin));
        c.truncate(weak);
        let flip = |v: &mut [u8], e: &Event| {
            for k in e.bits() {
                for d in [0, 1, 12, 13, 17, 18] {
                    if (a..b).contains(&(k + d)) {
                        v[k + d - a] ^= 1;
                    }
                }
            }
        };
        let mut v = nz[a..b].to_vec();
        let try_it = |v: &[u8], n: u8| {
            let f = read(v).filter(|f| good(f))?;
            let data = f[..f.len() - 2].to_vec();
            let x = crate::afsk::Ax25Frame::parse(&data)?;
            Some(crate::fsk9600::RawFrame { data, ax25: Some(x), fixed: n })
        };
        let deep = tune!("g_deep", 8.0) as usize; // three at once only among the weakest
        'o: for i in 0..c.len() {
            flip(&mut v, &c[i]);
            if let Some(f) = try_it(&v, 1) {
                out.push(f);
                break;
            }
            for j in 0..i {
                flip(&mut v, &c[j]);
                if let Some(f) = try_it(&v, 2) {
                    out.push(f);
                    break 'o;
                }
                if i < deep {
                    for e in &c[..j] {
                        flip(&mut v, e);
                        if let Some(f) = try_it(&v, 3) {
                            out.push(f);
                            break 'o;
                        }
                        flip(&mut v, e);
                    }
                }
                flip(&mut v, &c[j]);
            }
            flip(&mut v, &c[i]);
        }
    }
    out
}

const DF: [f64; 9] = [0.0, -0.005, 0.005, -0.01, 0.01, -0.015, 0.015, -0.02, 0.02];

/// Look for sync words and frames in detected bits; true if a sync word was there
fn deframe(bits: &[u8], rel: &[f32], ev: &[Event], pk: &Packet, syn: &[Vec<u16>], cand: &mut Vec<(usize, Vec<u8>, usize, usize)>) -> bool {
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
                // bits the CRC may correct: the least reliable ones
                let weak = tune!("c_weak", 9.0) as usize;
                w.select_nth_unstable_by(weak, |&i, &j| rel[a + i].total_cmp(&rel[a + j]));
                w.truncate(weak);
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
            let nev = tune!("c_ev", 0.0) as usize;
            if flip.is_none() && nev > 0 {
                // then the runner-up paths, one or two of them
                let i0 = ev.partition_point(|e| e.end < a + 16);
                let i1 = ev.partition_point(|e| e.end <= a + size * 8);
                let mut c: Vec<Event> = ev[i0..i1].to_vec();
                c.sort_unstable_by(|p, q| p.margin.total_cmp(&q.margin));
                c.truncate(nev);
                let sy: Vec<u16> = c.iter().map(|e| e.bits().fold(0, |x, k| x ^ syn[k - a])).collect();
                'e: for i in 0..c.len() {
                    if sy[i] == s {
                        flip = Some(c[i].bits().map(|k| k - a).collect());
                        break;
                    }
                    for j in 0..i {
                        if sy[i] ^ sy[j] == s {
                            let mut f: Vec<usize> = c[i].bits().map(|k| k - a).collect();
                            for k in c[j].bits().map(|k| k - a) {
                                match f.iter().position(|&x| x == k) {
                                    Some(p) => drop(f.remove(p)),
                                    None => f.push(k),
                                }
                            }
                            flip = Some(f);
                            break 'e;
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

    #[test]
    fn g3ruh_frame_with_two_wrong_bits() {
        let f = crate::afsk::Ax25Frame::ui("HG0SAT", "CQ", &[], b"telemetry 123, two bits of this were lost");
        let mut b = crate::fsk9600::g3ruh_bits(&f, 20, 4);
        let mut ev: Vec<Event> = (2..b.len()).map(|k| Event { margin: 1.0, end: k, mask: 3 }).collect();
        for k in [262, 395] {
            b[k] ^= 1; // two neighbours each: what a GMSK error looks like
            b[k + 1] ^= 1;
            ev[k].margin = 0.1;
        }
        ev[300].margin = 0.05; // and one that is weak but right
        let got = g3ruh_repair(&b, &ev, 6);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].data.clone(), got[0].fixed), (f, 2));
        ev.iter_mut().for_each(|e| e.margin = 1.0);
        assert!(g3ruh_repair(&b, &ev, 4).is_empty());
    }
}

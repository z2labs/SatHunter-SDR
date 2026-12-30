//! Every signal in the receiver's whole span, besides the one it is tuned to.
//!
//! A cheap spectrum of the span (one FFT after the other, 10 kHz x 34 ms patches) is compared with
//! its surroundings; where a patch stands out, a channel is opened with all decoders and gets the
//! samples from half a second before. Tested on 1110 recordings of December 2026: the energy of
//! such a patch shows every frame the decoders can read, and 5 % of the span has to be decoded.
//! See `examples/whole_band.rs`.
use crate::bpsk::{BpskDecoder, BpskFraming};
use crate::channel::Channel;
use crate::fsk9600::{FskIqDecoder, G3ruhDecoder};
use crate::usp::{RATES, UspDecoder};
use crate::Complex32;
use crate::afsk::Ax25Frame;
use rustfft::{Fft, FftPlanner};
use std::collections::VecDeque;
use std::sync::Arc;

/// Grid of the channels
const STEP: f64 = 5_000.0;
/// A patch counts from this much over the floor (dB)
const OVER_DB: f32 = 1.9;
/// What a new channel gets from the past
const PRE_S: f64 = 0.5;
/// A channel closes after this long without a patch over the floor
const QUIET_S: f64 = 0.5;
/// A place that was decoded for this long without a frame is left alone for a while: interference,
/// or a satellite no decoder can read. A short burst costs about a second.
const GIVE_UP_S: f64 = 8.0;
/// Channels at a time
const MAX_OPEN: usize = 4;
/// Steps of the processing
const CHUNK_S: f64 = 0.1;

#[derive(Debug, Clone)]
pub struct Found {
    /// Channel, relative to the centre (within some kHz of the signal)
    pub offset_hz: f64,
    /// Decoder: "g3ruh", "geoscan", "ax100", "bpsk", "asrtu", "usp"
    pub kind: &'static str,
    pub baud: f64,
    pub data: Vec<u8>,
    pub ax25: Option<Ax25Frame>,
}

enum Dec {
    Burst(FskIqDecoder),
    Fm(G3ruhDecoder, Option<crate::g3seq::Cutter>, Complex32),
    Bpsk(BpskDecoder),
    Usp(UspDecoder),
}

/// Channels out of one FFT that all of them share (overlap-save, half overlapped): with a
/// 2.4 MS/s stream a mixer and a filter for each channel would cost more than its decoders.
struct Bank {
    n: usize,
    rate: f64,
    fwd: Arc<dyn Fft<f32>>,
}

/// One channel of it
struct Tap {
    /// bins cut out, their inverse FFT, the filter over them
    m: usize,
    inv: Arc<dyn Fft<f32>>,
    shape: Vec<f32>,
    /// centre bin; the phase turns by this much from block to block
    bin: i64,
    nco: crate::Nco,
}

impl Bank {
    fn new(rate: f64) -> Self {
        // about 60 Hz bins
        let n = ((rate / 60.0) as usize).next_power_of_two();
        Bank { n, rate, fwd: FftPlanner::new().plan_fft_forward(n) }
    }

    /// Spectra of the blocks in `x` (the first half block is the past)
    fn spectra(&self, x: &[Complex32]) -> Vec<Vec<Complex32>> {
        let h = self.n / 2;
        (0..(x.len() / h).saturating_sub(1))
            .map(|k| {
                let mut b = x[k * h..k * h + self.n].to_vec();
                self.fwd.process(&mut b);
                b
            })
            .collect()
    }

    fn tap(&self, offset: f64, bw: f64) -> Tap {
        // the output rate: a power of two of bins, over 76.8 kHz
        let bin_hz = self.rate / self.n as f64;
        let m = ((76_800.0 / bin_hz).ceil() as usize).next_power_of_two().min(self.n);
        let rate = m as f64 * bin_hz;
        let bin = (offset / bin_hz).round() as i64;
        let edge = (bw / 2.0).min(0.42 * rate);
        let shape = (0..m)
            .map(|k| {
                let f = if k < m / 2 { k as f64 } else { k as f64 - m as f64 } * bin_hz;
                let t = ((f.abs() - edge) / (0.15 * edge)).clamp(0.0, 1.0);
                ((0.5 + 0.5 * (std::f64::consts::PI * t).cos()) / self.n as f64) as f32
            })
            .collect();
        Tap { m, inv: FftPlanner::new().plan_fft_inverse(m), shape, bin, nco: crate::Nco::new(offset - bin as f64 * bin_hz, rate) }
    }

    fn tap_rate(&self) -> f64 {
        let bin_hz = self.rate / self.n as f64;
        ((76_800.0 / bin_hz).ceil() as usize).next_power_of_two().min(self.n) as f64 * bin_hz
    }
}

impl Tap {
    /// `first`: number of the first block since the start of the stream (for the phase)
    fn take(&mut self, spectra: &[Vec<Complex32>], first: u64, out: &mut Vec<Complex32>) {
        let mut b = vec![Complex32::new(0.0, 0.0); self.m];
        for (k, s) in spectra.iter().enumerate() {
            let n = s.len() as i64;
            for (j, v) in b.iter_mut().enumerate() {
                let q = if j < self.m / 2 { j as i64 } else { j as i64 - self.m as i64 };
                *v = s[(self.bin + q).rem_euclid(n) as usize] * self.shape[j];
            }
            self.inv.process(&mut b);
            // a hop of half a block turns the odd bins by half a turn
            let sign = if self.bin.rem_euclid(2) == 1 && (first + k as u64) % 2 == 1 { -1.0 } else { 1.0 };
            for v in &b[self.m / 4..self.m * 3 / 4] {
                out.push(v * sign * self.nco.next());
            }
        }
    }
}

struct Open {
    offset: f64,
    tap: Tap,
    narrow: Channel,
    decs: Vec<(&'static str, bool, Dec)>,
    /// Seconds: opened, last patch over the floor, last frame
    since: f64,
    seen: f64,
    frame: f64,
}

impl Open {
    fn new(bank: &Bank, offset: f64, now: f64) -> Self {
        let rw = bank.tap_rate();
        let narrow = Channel::new(rw, 0.0, 25_000.0, 48_000.0);
        let r = narrow.rate();
        let bpsk = |rate: f64, baud: f64, f: &str| BpskFraming::parse(f).map(|f| Dec::Bpsk(BpskDecoder::new(rate, baud, f)));
        let mut decs = vec![
            ("g3ruh", false, Dec::Fm(G3ruhDecoder::with_rate(r, 9600.0), crate::g3seq::Cutter::new(r, 9600.0), Complex32::new(1.0, 0.0))),
            ("geoscan", false, Dec::Burst(FskIqDecoder::build(r, 9600.0, G3ruhDecoder::geoscan))),
            ("ax100", false, Dec::Burst(FskIqDecoder::build(r, 9600.0, G3ruhDecoder::ax100_asm))),
            ("usp", false, Dec::Usp(UspDecoder::with_rates(r, &RATES))),
        ];
        decs.extend(bpsk(r, 2400.0, "G3RUH").map(|d| ("bpsk", false, d)));
        decs.extend(bpsk(rw, 9600.0, "ASRTU").map(|d| ("asrtu", true, d)));
        Open { offset, tap: bank.tap(offset, 30_000.0), narrow, decs, since: now, seen: now, frame: f64::MIN }
    }

    /// Frames of the next samples. Only what cannot be noise: a good CRC and a callsign, or a
    /// checksum over the whole packet with a known header; nothing that needed bits repaired.
    fn process(&mut self, x: &[Vec<Complex32>], first: u64) -> Vec<Found> {
        let (mut tmp, mut n, mut w) = (Vec::new(), Vec::new(), Vec::new());
        self.tap.take(x, first, &mut w);
        self.narrow.process(&w, &mut tmp, &mut n);
        let mut out = Vec::new();
        for (kind, is_wide, d) in self.decs.iter_mut() {
            let kind = *kind;
            let y = if *is_wide { &w } else { &n };
            let mut put = |baud: f64, data: Vec<u8>, ax25: Option<Ax25Frame>| out.push(Found { offset_hz: self.offset, kind, baud, data, ax25 });
            match d {
                Dec::Burst(d) => {
                    d.process_iq(y);
                    for f in d.frames.drain(..) {
                        if if kind == "geoscan" { crate::geoscan_tm::plausible(&f.data) } else { f.fixed == 0 } {
                            put(9600.0, f.data, None);
                        }
                    }
                }
                Dec::Fm(d, cut, last) => {
                    let disc: Vec<f32> = y
                        .iter()
                        .map(|v| {
                            let a = (v * last.conj()).arg();
                            *last = *v;
                            a
                        })
                        .collect();
                    d.process(&disc);
                    let mut fr: Vec<_> = d.frames.drain(..).collect();
                    if let Some(p) = cut.as_mut().and_then(|c| c.push(y)) {
                        fr.extend(crate::g3seq::decode(&p));
                    }
                    for f in fr {
                        if f.fixed == 0 && f.ax25.is_some() {
                            put(9600.0, f.data, f.ax25);
                        }
                    }
                }
                Dec::Bpsk(d) => {
                    let baud = d.baud();
                    d.process_iq(y);
                    for f in d.frames.drain(..) {
                        if kind == "asrtu" || f.ax25.is_some() {
                            put(baud, f.data, f.ax25);
                        }
                    }
                }
                Dec::Usp(d) => {
                    d.process_iq(y);
                    for f in d.frames.drain(..) {
                        let ax = f.ax25();
                        put(f.baud, f.payload, ax);
                    }
                }
            }
        }
        out
    }
}

/// A place where decoding brought nothing
struct Dull {
    offset: f64,
    /// Seconds decoded in vain
    spent: f64,
    last: f64,
    /// Left alone until, and for how long
    until: f64,
    rest: f64,
}

pub struct WholeBand {
    rate: f64,
    /// Samples in a step: a whole number of the bank's half blocks, about CHUNK_S
    chunk: usize,
    fft: Arc<dyn Fft<f32>>,
    win: Vec<f32>,
    /// Samples not processed yet, and the last PRE_S before them
    buf: Vec<Complex32>,
    hist: Vec<Complex32>,
    bank: Bank,
    /// Half blocks of the bank before `hist`
    blocks: u64,
    /// Seconds processed
    now: f64,
    floor: Vec<f32>,
    open: Vec<Open>,
    /// Places without a frame so far
    dull: Vec<Dull>,
    /// Decoding time of the last seconds, as a share of real time; no new channel over `limit`
    load: f64,
    pub limit: f64,
    recent: VecDeque<(f64, Vec<u8>)>,
    /// Share of time each statistic: channel seconds decoded
    pub decoded_s: f64,
    pub opened: u64,
}

impl WholeBand {
    pub fn new(rate: f64) -> Self {
        let n = ((rate / 1200.0) as usize).next_power_of_two().clamp(64, 8192);
        let win = (0..n).map(|k| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * k as f32 / n as f32).cos()).collect();
        let bank = Bank::new(rate);
        let chunk = (CHUNK_S * rate / (bank.n / 2) as f64).round().max(1.0) as usize * (bank.n / 2);
        WholeBand {
            rate,
            chunk,
            bank,
            blocks: 0,
            fft: FftPlanner::new().plan_fft_forward(n),
            win,
            buf: Vec::new(),
            hist: Vec::new(),
            now: 0.0,
            floor: Vec::new(),
            open: Vec::new(),
            dull: Vec::new(),
            load: 0.0,
            limit: f64::MAX,
            recent: VecDeque::new(),
            decoded_s: 0.0,
            opened: 0,
        }
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    pub fn seconds(&self) -> f64 {
        self.now
    }

    /// Decoding time of the last seconds as a share of real time (1 = one core)
    pub fn load(&self) -> f64 {
        self.load
    }

    /// Channels open now (offsets from the centre)
    pub fn channels(&self) -> Vec<f64> {
        self.open.iter().map(|o| o.offset).collect()
    }

    /// The receiver was retuned: nothing of before is where it was
    pub fn reset(&mut self) {
        self.buf.clear();
        self.hist.clear();
        self.blocks = 0;
        self.floor.clear();
        self.open.clear();
        self.dull.clear();
    }

    /// `skip`: the tuned channel (offset, half width): the user's own decoders listen there
    pub fn process(&mut self, x: &[Complex32], skip: Option<(f64, f64)>) -> Vec<Found> {
        self.buf.extend_from_slice(x);
        let n = self.chunk;
        let mut out = Vec::new();
        while self.buf.len() >= n {
            let c: Vec<Complex32> = self.buf.drain(..n).collect();
            self.chunk(c, skip, &mut out);
        }
        out
    }

    /// (strongest patch of the chunk over the floor in dB) for each grid place
    fn patches(&mut self, c: &[Complex32]) -> Vec<f32> {
        let n = self.win.len();
        let bin = self.rate / n as f64;
        let half = (0.45 * self.rate / STEP).floor() as i64;
        let cells = (2 * half + 1) as usize;
        let frames = c.len() / n;
        let per = (frames / 3).max(1);
        let w = ((5_000.0 / bin).round() as i64).max(1);
        let mut best = vec![-20.0f32; cells];
        let mut b = vec![Complex32::new(0.0, 0.0); n];
        let mut s = vec![0.0f32; n];
        for part in 0..3 {
            s.fill(0.0);
            for f in 0..per {
                let at = (part * per + f) * n;
                let Some(x) = c.get(at..at + n) else { break };
                for ((o, v), w) in b.iter_mut().zip(x).zip(&self.win) {
                    *o = v * w;
                }
                self.fft.process(&mut b);
                for (p, v) in s.iter_mut().zip(&b) {
                    *p += v.norm_sqr();
                }
            }
            // sums over 10 kHz; the receiver's own line at the centre stays out
            let p: Vec<f32> = (-half..=half)
                .map(|k| {
                    let m = (k as f64 * STEP / bin).round() as i64;
                    let (mut a, mut c) = (0.0f32, 0);
                    for q in m - w..=m + w {
                        if q.abs() > 1 {
                            a += s[q.rem_euclid(n as i64) as usize];
                            c += 1;
                        }
                    }
                    a / c.max(1) as f32
                })
                .collect();
            // floor: median of +-150 kHz, slowly following
            let r = 30usize;
            let first = self.floor.len() != cells;
            if first {
                self.floor = vec![0.0; cells];
            }
            let mut v: Vec<f32> = Vec::with_capacity(2 * r + 1);
            for k in 0..cells {
                v.clear();
                v.extend_from_slice(&p[k.saturating_sub(r)..(k + r + 1).min(cells)]);
                let m = v.len() / 2;
                let med = *v.select_nth_unstable_by(m, |a, b| a.total_cmp(b)).1;
                self.floor[k] = if first { med } else { self.floor[k] + 0.15 * (med - self.floor[k]) };
                let db = 10.0 * (p[k] / self.floor[k].max(1e-20)).max(1e-3).log10();
                best[k] = best[k].max(db);
            }
        }
        best
    }

    fn chunk(&mut self, c: Vec<Complex32>, skip: Option<(f64, f64)>, out: &mut Vec<Found>) {
        let db = self.patches(&c);
        let half = (db.len() / 2) as i64;
        let now = self.now;
        let dt = self.chunk as f64 / self.rate;
        self.now += dt;
        let h = self.bank.n / 2;
        let place = |k: usize| (k as i64 - half) as f64 * STEP;
        let near = |a: f64, b: f64, d: f64| (a - b).abs() <= d;
        // open channels: still something there?
        for o in self.open.iter_mut() {
            if db.iter().enumerate().any(|(k, d)| *d > OVER_DB && near(place(k), o.offset, 7_500.0)) {
                o.seen = now;
            }
        }
        // new ones, the strongest first
        self.dull.retain(|d| d.until.max(d.last) + 120.0 > now);
        let mut hot: Vec<(f32, f64)> = db.iter().enumerate().filter(|(_, d)| **d > OVER_DB).map(|(k, d)| (*d, place(k))).collect();
        hot.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut fresh = Vec::new();
        for (_, f) in hot {
            if self.open.len() >= MAX_OPEN || self.load > self.limit {
                break;
            }
            if skip.is_some_and(|(s, w)| near(f, s, w)) || self.open.iter().any(|o| near(f, o.offset, 15_000.0)) || self.dull.iter().any(|d| d.until > now && near(f, d.offset, 10_000.0)) {
                continue;
            }
            self.open.push(Open::new(&self.bank, f, now));
            self.opened += 1;
            fresh.push(f);
        }
        // the past, all of it when a channel is new, and this chunk
        let past = self.hist.len();
        self.hist.extend_from_slice(&c);
        let from = if fresh.is_empty() { past.saturating_sub(h) } else { 0 };
        let spectra = if self.open.is_empty() { Vec::new() } else { self.bank.spectra(&self.hist[from..]) };
        let first = self.blocks + (from / h) as u64;
        // spectra that belong to this chunk alone
        let new = (c.len() / h).min(spectra.len());
        let run = |o: &mut Open| {
            let t = std::time::Instant::now();
            let f = if o.since == now && fresh.contains(&o.offset) {
                o.process(&spectra, first)
            } else {
                o.process(&spectra[spectra.len() - new..], first + (spectra.len() - new) as u64)
            };
            (f, t.elapsed().as_secs_f64())
        };
        let mut found: Vec<(Vec<Found>, f64)> = Vec::new();
        if self.open.len() == 1 {
            found.push(run(&mut self.open[0]));
        } else if self.open.len() > 1 {
            std::thread::scope(|s| {
                let t: Vec<_> = self.open.iter_mut().map(|o| s.spawn(|| run(o))).collect();
                found.extend(t.into_iter().map(|t| t.join().unwrap_or_default()));
            });
        }
        // over about 10 s
        self.load += (found.iter().map(|f| f.1).sum::<f64>() / dt - self.load) * (dt / 10.0);
        self.decoded_s += self.open.len() as f64 * dt;
        self.recent.retain(|r| r.0 + 2.0 > now);
        for (o, (f, _)) in self.open.iter_mut().zip(found) {
            for f in f {
                o.frame = now;
                // a neighbouring channel had it too
                if self.recent.iter().any(|r| r.1 == f.data) {
                    continue;
                }
                self.recent.push_back((now, f.data.clone()));
                out.push(f);
            }
        }
        // close: quiet, or nothing readable here for long
        let dull = &mut self.dull;
        self.open.retain(|o| {
            let k = dull.iter().position(|d| near(d.offset, o.offset, 7_500.0));
            if o.frame == now {
                if let Some(k) = k {
                    dull.remove(k);
                }
            } else {
                let k = k.unwrap_or_else(|| {
                    dull.push(Dull { offset: o.offset, spent: 0.0, last: now, until: 0.0, rest: 15.0 });
                    dull.len() - 1
                });
                let d = &mut dull[k];
                d.spent += dt;
                d.last = now;
                if d.spent > GIVE_UP_S {
                    d.rest = (d.rest * 2.0).min(240.0);
                    d.until = now + d.rest;
                    d.spent = GIVE_UP_S / 2.0;
                    return false;
                }
            }
            now - o.seen < QUIET_S
        });
        let keep = ((PRE_S * self.rate) as usize).div_ceil(h) * h;
        if self.hist.len() > keep {
            let cut = self.hist.len() - keep;
            self.hist.drain(..cut);
            self.blocks += (cut / h) as u64;
        }
    }

    /// End of a recording
    pub fn flush(&mut self) -> Vec<Found> {
        let mut out = Vec::new();
        let z = vec![Complex32::new(0.0, 0.0); self.chunk];
        for _ in 0..3 {
            for o in self.open.iter_mut() {
                o.seen = self.now + 1.0;
            }
            self.chunk(z.clone(), Some((0.0, f64::MAX)), &mut out);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2.4 MS/s of noise with AX100 packets at two places
    fn band(fs: f64, at: &[(f64, f64, Vec<u8>)], secs: f64) -> Vec<Complex32> {
        let mut r = 0x9e37_79b9_7f4a_7c15u64;
        let mut u = || {
            r ^= r << 13;
            r ^= r >> 7;
            r ^= r << 17;
            ((r >> 40) as f32 / 16_777_216.0) - 0.5
        };
        let mut x: Vec<Complex32> = (0..(secs * fs) as usize).map(|_| Complex32::new(u() + u() + u(), u() + u() + u()) * 0.05).collect();
        for (t, f, data) in at {
            let mut bits: Vec<u8> = (0..200).map(|k| (k % 2) as u8).collect();
            bits.extend(crate::ccsds::AsmGolayDeframer::encode(data));
            for (o, v) in x[(t * fs) as usize..].iter_mut().zip(crate::smog::fsk_iq(&bits, fs, 9600.0, 2400.0, *f)) {
                *o += v * 0.02;
            }
        }
        x
    }

    #[test]
    fn packets_beside_the_tuned_channel() {
        let fs = 2_400_000.0;
        let (a, b) = ((0..90).collect::<Vec<u8>>(), (20..120).collect::<Vec<u8>>());
        let x = band(fs, &[(1.0, 312_300.0, a.clone()), (1.05, -701_000.0, b.clone())], 2.5);
        let run = |skip: Option<(f64, f64)>| {
            let mut w = WholeBand::new(fs);
            let mut f: Vec<Found> = x.chunks(16_384).flat_map(|c| w.process(c, skip)).collect();
            f.extend(w.flush());
            (f, w.decoded_s)
        };
        let (f, s) = run(None);
        assert_eq!(f.len(), 2, "{f:?}");
        let g = |d: &[u8]| f.iter().find(|f| f.data == d).unwrap_or_else(|| panic!("lost")).offset_hz;
        assert!((g(&a) - 312_300.0).abs() < 6_000.0 && (g(&b) + 701_000.0).abs() < 6_000.0);
        // only the two places were decoded
        assert!(s < 4.0, "{s} channel seconds");
        // the tuned channel is left to the user's own decoders
        let (f, _) = run(Some((312_000.0, 15_000.0)));
        assert_eq!(f.iter().map(|f| f.data.clone()).collect::<Vec<_>>(), vec![b]);
    }

    #[test]
    fn a_carrier_is_given_up() {
        let fs = 256_000.0;
        let mut x = band(fs, &[], 20.0);
        for (k, v) in x.iter_mut().enumerate() {
            *v += Complex32::from_polar(0.05, (2.0 * std::f64::consts::PI * (40_000.0 * k as f64 / fs % 1.0)) as f32);
        }
        let mut w = WholeBand::new(fs);
        assert!(x.chunks(8_192).flat_map(|c| w.process(c, None)).next().is_none());
        assert!(w.opened > 0 && w.decoded_s < 10.0, "{} opened, {} s", w.opened, w.decoded_s);
    }
}

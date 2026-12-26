//! Interference suppression on the wideband IQ, before the channel filter:
//!
//! * [`NoiseBlanker`]: short impulses (sparks, switching transients) that rise well above the
//!   running average power are zeroed, with a short guard on both sides. Runs that last longer
//!   than an impulse can (a packet, a key-down, a LoRa chirp) are left alone: the blanker looks
//!   ahead through a delay line of `max_len + guard` samples and only blanks a run once it has
//!   ended short.
//! * [`CarrierNotcher`]: narrow strong carriers that stay at a fixed absolute RF frequency (a
//!   terrestrial transmitter, a local oscillator, a switching supply harmonic) get a narrow notch
//!   while the satellite's signal drifts with Doppler. A protected zone around the satellite's
//!   predicted frequency is never notched automatically. Manual notches (absolute Hz) too.

use crate::Complex32;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;

// ---------------------------------------------------------------------------------------------
// Noise blanker

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlankerConfig {
    /// A sample is an impulse candidate above this many dB over the running average power
    pub threshold_db: f32,
    /// Longest run that still counts as an impulse (longer = a signal, not blanked), seconds
    pub max_len_s: f64,
    /// Samples blanked on each side of an impulse, seconds (the IF / decimation filters
    /// smear an impulse over a few samples)
    pub guard_s: f64,
    /// Time constant of the average power, seconds
    pub tau_s: f64,
}

impl Default for BlankerConfig {
    fn default() -> Self {
        BlankerConfig { threshold_db: 12.0, max_len_s: 100e-6, guard_s: 4e-6, tau_s: 5e-3 }
    }
}

pub struct NoiseBlanker {
    thr: f32,
    max_len: usize,
    guard: usize,
    alpha: f32,
    avg: f32,
    warm: usize,
    ring: Vec<Complex32>,
    mark: Vec<bool>,
    pos: usize,
    run: usize,
    run_sum: f32,
    ahead: usize,
    /// Samples zeroed so far
    pub blanked: u64,
    /// Samples processed so far
    pub total: u64,
    /// Impulses blanked so far
    pub events: u64,
}

impl NoiseBlanker {
    pub fn new(rate: f64, cfg: BlankerConfig) -> Self {
        let max_len = ((cfg.max_len_s * rate).round() as usize).max(1);
        let guard = (cfg.guard_s * rate).round() as usize;
        let d = max_len + 2 * guard + 2;
        let tau = (cfg.tau_s * rate).max(16.0);
        NoiseBlanker {
            thr: 10f32.powf(cfg.threshold_db / 10.0),
            max_len,
            guard,
            alpha: (1.0 / tau) as f32,
            avg: 0.0,
            warm: tau as usize * 3,
            ring: vec![Complex32::new(0.0, 0.0); d],
            mark: vec![false; d],
            pos: 0,
            run: 0,
            run_sum: 0.0,
            ahead: 0,
            blanked: 0,
            total: 0,
            events: 0,
        }
    }

    pub fn set_threshold_db(&mut self, db: f32) {
        self.thr = 10f32.powf(db / 10.0);
    }

    /// Delay the blanker adds, samples
    pub fn delay(&self) -> usize {
        self.ring.len()
    }

    /// Blank in place (the output is delayed by [`delay`](Self::delay) samples).
    pub fn process(&mut self, x: &mut [Complex32]) {
        let d = self.ring.len();
        for v in x.iter_mut() {
            let input = *v;
            // out: the sample that entered d samples ago
            let old = self.ring[self.pos];
            let blank = self.mark[self.pos];
            *v = if blank { Complex32::new(0.0, 0.0) } else { old };
            if blank {
                self.blanked += 1;
            }
            self.total += 1;
            self.ring[self.pos] = input;
            self.mark[self.pos] = self.ahead > 0;
            if self.ahead > 0 {
                self.ahead -= 1;
            }
            let p = input.norm_sqr();
            if self.warm > 0 {
                // start-up: learn the level (fast at first)
                self.warm -= 1;
                let a = self.alpha.max(1.0 / (1.0 + self.total as f32));
                self.avg += a * (p - self.avg);
            } else if p > self.thr * self.avg {
                self.run += 1;
                self.run_sum += p;
                if self.run > self.max_len {
                    // too long for an impulse: a signal came on. The average jumps to its level
                    // (no blanking on its noise peaks while a slow average catches up)
                    self.avg = self.run_sum / self.run as f32;
                    self.run = 0;
                    self.run_sum = 0.0;
                }
            } else {
                if self.run > 0 && self.run <= self.max_len {
                    // a short run ended at the previous sample: blank it with the guards
                    let back = (self.run + self.guard).min(d - 1);
                    for k in 1..=back {
                        let j = (self.pos + d - k) % d;
                        self.mark[j] = true;
                    }
                    if self.guard > 0 {
                        self.mark[self.pos] = true;
                    }
                    self.ahead = self.guard.saturating_sub(1);
                    self.events += 1;
                } else {
                    self.avg += self.alpha * (p - self.avg);
                }
                self.run = 0;
                self.run_sum = 0.0;
            }
            self.pos += 1;
            if self.pos == d {
                self.pos = 0;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Stationary carrier notcher

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NotchConfig {
    /// Automatic notches on stationary carriers near the channel
    pub auto: bool,
    /// A carrier must stand this many dB above the median floor around it
    pub threshold_db: f32,
    /// Notch width (-3 dB), Hz
    pub width_hz: f64,
    /// At most this many automatic notches
    pub max_auto: usize,
    /// A carrier is stationary if it stayed within this many Hz ...
    pub stationary_hz: f64,
    /// ... for at least this long, seconds
    pub min_age_s: f64,
}

impl Default for NotchConfig {
    fn default() -> Self {
        NotchConfig { auto: true, threshold_db: 15.0, width_hz: 250.0, max_auto: 4, stationary_hz: 30.0, min_age_s: 3.0 }
    }
}

/// A carrier the detector follows (absolute RF frequency)
#[derive(Debug, Clone, PartialEq)]
pub struct Carrier {
    pub hz: f64,
    pub min_hz: f64,
    pub max_hz: f64,
    pub first_t: f64,
    pub last_t: f64,
    /// Height over the floor, dB (last seen)
    pub db: f32,
    pub misses: u32,
    /// Frequency the satellite's predicted downlink moved while this carrier was watched, Hz
    /// (Doppler): a carrier that stood still while this grew is surely not the satellite
    pub doppler_moved_hz: f64,
}

impl Carrier {
    pub fn age(&self) -> f64 {
        self.last_t - self.first_t
    }
    pub fn drift(&self) -> f64 {
        self.max_hz - self.min_hz
    }
}

/// An active notch
#[derive(Debug, Clone, PartialEq)]
pub struct Notch {
    /// Absolute RF frequency, Hz
    pub hz: f64,
    pub manual: bool,
    /// Carrier height over the floor, dB (0 for manual notches)
    pub db: f32,
    state_x: Complex32,
    state_y: C64,
    z0: C64,
}

use rustfft::num_complex::Complex64 as C64;

impl Notch {
    fn new(hz: f64, manual: bool, db: f32) -> Notch {
        Notch { hz, manual, db, state_x: Complex32::new(0.0, 0.0), state_y: C64::new(0.0, 0.0), z0: C64::new(1.0, 0.0) }
    }
}

/// Where the notcher may act and what it must leave alone (absolute Hz)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NotchZones {
    /// Automatic notches only between these (the channel and a margin around it)
    pub region: (f64, f64),
    /// Never an automatic notch between these (the satellite's predicted frequency ± its signal)
    pub protect: (f64, f64),
    /// The predicted frequency's rate of change (Doppler), Hz/s; 0 when not tracking
    pub doppler_rate: f64,
}

pub struct CarrierNotcher {
    pub cfg: NotchConfig,
    rate: f64,
    n: usize,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    buf: Vec<Complex32>,
    scratch: Vec<Complex32>,
    fill: usize,
    /// samples to skip between detector FFTs
    skip: usize,
    skipped: usize,
    acc: Vec<f32>,
    nacc: usize,
    acc_center: f64,
    t: f64,
    tracks: Vec<Carrier>,
    manual: Vec<f64>,
    notches: Vec<Notch>,
    r: f64,
    gain: f32,
    center: f64,
    zones: Option<NotchZones>,
}

impl CarrierNotcher {
    pub fn new(rate: f64, cfg: NotchConfig) -> Self {
        // detector resolution about 75 Hz (or 16384 bins at most), 8 FFTs a second
        let mut n = 256usize;
        while (rate / n as f64) > 75.0 && n < 16384 {
            n *= 2;
        }
        let fft = FftPlanner::new().plan_fft_forward(n);
        let window = (0..n).map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos()) as f32).collect();
        let scratch = vec![Complex32::new(0.0, 0.0); fft.get_inplace_scratch_len()];
        let skip = ((rate / 8.0) as usize).saturating_sub(n);
        let mut c = CarrierNotcher {
            cfg,
            rate,
            n,
            fft,
            window,
            buf: vec![Complex32::new(0.0, 0.0); n],
            scratch,
            fill: 0,
            skip,
            skipped: 0,
            acc: vec![0.0; n],
            nacc: 0,
            acc_center: f64::NAN,
            t: 0.0,
            tracks: Vec::new(),
            manual: Vec::new(),
            notches: Vec::new(),
            r: 0.0,
            gain: 1.0,
            center: f64::NAN,
            zones: None,
        };
        c.set_width(cfg.width_hz);
        c
    }

    fn set_width(&mut self, w: f64) {
        self.r = 1.0 - std::f64::consts::PI * w.max(10.0) / self.rate;
        self.gain = ((1.0 + self.r) / 2.0) as f32;
    }

    pub fn bin_hz(&self) -> f64 {
        self.rate / self.n as f64
    }

    pub fn set_manual(&mut self, hz: &[f64]) {
        self.manual = hz.to_vec();
        self.rebuild();
    }

    pub fn notches(&self) -> &[Notch] {
        &self.notches
    }

    /// Carriers being watched (strong and narrow; not all of them stationary or near the channel)
    pub fn carriers(&self) -> &[Carrier] {
        &self.tracks
    }

    /// Is this carrier terrestrial by the rules (strong, narrow, stood still long enough)?
    pub fn stationary(&self, c: &Carrier) -> bool {
        c.misses == 0 && c.age() >= self.cfg.min_age_s && c.drift() <= self.cfg.stationary_hz
    }

    /// Process a block in place; `center` = the block's RF centre frequency (Hz).
    pub fn process(&mut self, x: &mut [Complex32], center: f64, zones: NotchZones) {
        self.zones = Some(zones);
        if center != self.center {
            self.center = center;
            self.retune();
        }
        // detector on the input (a carrier under a notch stays visible to it)
        let mut rest: &[Complex32] = x;
        while !rest.is_empty() {
            if self.skipped < self.skip {
                let k = (self.skip - self.skipped).min(rest.len());
                self.skipped += k;
                rest = &rest[k..];
                continue;
            }
            let k = (self.n - self.fill).min(rest.len());
            self.buf[self.fill..self.fill + k].copy_from_slice(&rest[..k]);
            self.fill += k;
            rest = &rest[k..];
            if self.fill == self.n {
                self.fill = 0;
                self.skipped = 0;
                self.accumulate(center);
            }
        }
        self.t += x.len() as f64 / self.rate;
        if self.notches.is_empty() {
            return;
        }
        for nt in self.notches.iter_mut() {
            // y[n] = g (x[n] - z0 x[n-1]) + r z0 y[n-1]
            let (z0, r, g) = (nt.z0, self.r, self.gain as f64);
            let (mut xp, mut yp) = (nt.state_x, nt.state_y);
            for v in x.iter_mut() {
                let xr = v.re as f64;
                let xi = v.im as f64;
                let pr = xp.re as f64 * z0.re - xp.im as f64 * z0.im;
                let pi = xp.re as f64 * z0.im + xp.im as f64 * z0.re;
                let fr = yp.re * z0.re - yp.im * z0.im;
                let fi = yp.re * z0.im + yp.im * z0.re;
                let yr = g * (xr - pr) + r * fr;
                let yi = g * (xi - pi) + r * fi;
                xp = *v;
                yp = C64::new(yr, yi);
                *v = Complex32::new(yr as f32, yi as f32);
            }
            nt.state_x = xp;
            nt.state_y = yp;
        }
    }

    fn accumulate(&mut self, center: f64) {
        if self.nacc > 0 && (center - self.acc_center).abs() > 0.25 * self.bin_hz() {
            // retuned (Doppler with centre tuning): look at what we have first
            self.analyse();
        }
        if self.nacc == 0 {
            self.acc_center = center;
            self.acc.iter_mut().for_each(|a| *a = 0.0);
        }
        for (b, w) in self.buf.iter_mut().zip(&self.window) {
            *b *= *w;
        }
        self.fft.process_with_scratch(&mut self.buf, &mut self.scratch);
        for (a, b) in self.acc.iter_mut().zip(&self.buf) {
            *a += b.norm_sqr();
        }
        self.nacc += 1;
        if self.nacc >= 4 {
            self.analyse();
        }
    }

    /// Bin index (0..n, FFT order) to offset Hz
    fn off(&self, k: f64) -> f64 {
        let n = self.n as f64;
        let k = if k >= n / 2.0 { k - n } else { k };
        k * self.rate / n
    }

    fn analyse(&mut self) {
        let nacc = self.nacc;
        self.nacc = 0;
        if nacc == 0 {
            return;
        }
        let z = match self.zones {
            Some(z) => z,
            None => return,
        };
        let n = self.n;
        let bin = self.bin_hz();
        let c = self.acc_center;
        // look a bit beyond the region (a track keeps its identity when it wanders), but stay
        // off the band edges (anti-alias roll-off)
        let lo = ((z.region.0 - c) / bin).floor().max(-(0.45 * n as f64)) as i64 - 8;
        let hi = ((z.region.1 - c) / bin).ceil().min(0.45 * n as f64) as i64 + 8;
        let (lo, hi) = (lo.max(-(0.45 * n as f64) as i64), hi.min((0.45 * n as f64) as i64));
        if hi - lo < 8 {
            self.age_tracks(&[]);
            return;
        }
        let idx = |k: i64| -> usize { k.rem_euclid(n as i64) as usize };
        // floor: median of a window at least 128 bins wide
        let (flo, fhi) = {
            let w = (hi - lo).max(128);
            let mid = (lo + hi) / 2;
            ((mid - w / 2).max(-(0.45 * n as f64) as i64), (mid + w / 2).min((0.45 * n as f64) as i64))
        };
        let mut v: Vec<f32> = (flo..fhi).map(|k| self.acc[idx(k)]).collect();
        let m = v.len() / 2;
        v.select_nth_unstable_by(m, |a, b| a.partial_cmp(b).unwrap());
        let floor = v[m].max(1e-30);
        let thr = floor * 10f32.powf(self.cfg.threshold_db / 10.0);
        let mut found: Vec<(f64, f32)> = Vec::new();
        for k in (lo + 4)..(hi - 4) {
            let p = self.acc[idx(k)];
            if p < thr {
                continue;
            }
            // local maximum, narrow: 10 dB down within ±4 bins on both sides
            if (1..=2).any(|d| self.acc[idx(k - d)] > p || self.acc[idx(k + d)] >= p) {
                continue;
            }
            if self.acc[idx(k - 4)] > p * 0.1 || self.acc[idx(k + 4)] > p * 0.1 {
                continue;
            }
            // parabolic interpolation on dB
            let (a, b, cc) = (self.acc[idx(k - 1)].max(1e-30).ln(), p.ln(), self.acc[idx(k + 1)].max(1e-30).ln());
            let den = a - 2.0 * b + cc;
            let d = if den.abs() > 1e-12 { (0.5 * (a - cc) / den).clamp(-0.5, 0.5) } else { 0.0 };
            let hz = c + self.off(idx(k) as f64 + d as f64);
            found.push((hz, 10.0 * (p / floor).log10()));
        }
        self.age_tracks(&found);
    }

    fn age_tracks(&mut self, found: &[(f64, f32)]) {
        let t = self.t;
        let tol = 1.5 * self.bin_hz();
        let dr = self.zones.map(|z| z.doppler_rate).unwrap_or(0.0);
        let mut used = vec![false; found.len()];
        for tr in self.tracks.iter_mut() {
            let best = found
                .iter()
                .enumerate()
                .filter(|(j, (hz, _))| !used[*j] && (hz - tr.hz).abs() < tol)
                .min_by(|a, b| (a.1 .0 - tr.hz).abs().partial_cmp(&(b.1 .0 - tr.hz).abs()).unwrap());
            if let Some((j, &(hz, db))) = best {
                used[j] = true;
                tr.doppler_moved_hz += dr.abs() * (t - tr.last_t);
                tr.hz = hz;
                tr.min_hz = tr.min_hz.min(hz);
                tr.max_hz = tr.max_hz.max(hz);
                tr.last_t = t;
                tr.db = db;
                tr.misses = 0;
            } else {
                tr.misses += 1;
            }
        }
        self.tracks.retain(|tr| tr.misses <= 3);
        for (j, &(hz, db)) in found.iter().enumerate() {
            if !used[j] && self.tracks.len() < 64 {
                self.tracks.push(Carrier { hz, min_hz: hz, max_hz: hz, first_t: t, last_t: t, db, misses: 0, doppler_moved_hz: 0.0 });
            }
        }
        self.rebuild();
    }

    /// Choose the notches: the manual ones, then the strongest stationary carriers in the region
    /// and outside the protected zone.
    fn rebuild(&mut self) {
        let mut want: Vec<(f64, bool, f32)> = self.manual.iter().map(|&h| (h, true, 0.0)).collect();
        if self.cfg.auto {
            if let Some(z) = self.zones {
                let half = self.cfg.width_hz;
                let mut auto: Vec<&Carrier> = self
                    .tracks
                    .iter()
                    .filter(|c| self.stationary(c))
                    .filter(|c| c.hz > z.region.0 && c.hz < z.region.1)
                    // the notch skirt must stay out of the protected zone too
                    .filter(|c| c.hz + half < z.protect.0 || c.hz - half > z.protect.1)
                    .collect();
                auto.sort_by(|a, b| b.db.partial_cmp(&a.db).unwrap());
                for c in auto.into_iter().take(self.cfg.max_auto) {
                    if !want.iter().any(|w| (w.0 - c.hz).abs() < self.cfg.width_hz) {
                        want.push((c.hz, false, c.db));
                    }
                }
            }
        }
        // keep the filter state of notches that stay (no transient), follow small moves
        let mut next: Vec<Notch> = Vec::with_capacity(want.len());
        for (hz, manual, db) in want {
            let mut nt = match self.notches.iter().position(|o| o.manual == manual && (o.hz - hz).abs() < self.cfg.width_hz) {
                Some(p) => self.notches.swap_remove(p),
                None => Notch::new(hz, manual, db),
            };
            nt.hz = hz;
            nt.db = db;
            next.push(nt);
        }
        self.notches = next;
        self.retune();
    }

    fn retune(&mut self) {
        let (rate, center) = (self.rate, self.center);
        for nt in self.notches.iter_mut() {
            let w = 2.0 * std::f64::consts::PI * (nt.hz - center) / rate;
            nt.z0 = C64::new(w.cos(), w.sin());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, sigma: f32, seed: &mut u64) -> Vec<Complex32> {
        (0..n)
            .map(|_| {
                let mut g = || {
                    // Box-Muller from a xorshift
                    *seed ^= *seed << 13;
                    *seed ^= *seed >> 7;
                    *seed ^= *seed << 17;
                    ((*seed >> 11) as f64 / (1u64 << 53) as f64).max(1e-12)
                };
                let (u, v) = (g(), g());
                let r = (-2.0 * u.ln()).sqrt() * sigma as f64 / std::f64::consts::SQRT_2;
                let a = 2.0 * std::f64::consts::PI * v;
                Complex32::new((r * a.cos()) as f32, (r * a.sin()) as f32)
            })
            .collect()
    }

    #[test]
    fn blanker_removes_impulses_and_keeps_noise() {
        let fs = 600_000.0;
        let mut s = 1u64;
        let mut x = noise(600_000, 0.01, &mut s);
        // 50 impulses, 3 samples long, 30 dB above the noise
        for k in 0..50 {
            for j in 0..3 {
                x[20_000 + k * 11_000 + j] += Complex32::new(0.3, -0.2);
            }
        }
        let mut nb = NoiseBlanker::new(fs, BlankerConfig::default());
        let mut y = x.clone();
        nb.process(&mut y);
        let d = nb.delay();
        assert_eq!(nb.events, 50, "impulses found {}", nb.events);
        for k in 0..50 {
            for j in 0..3 {
                assert_eq!(y[20_000 + k * 11_000 + j + d].norm(), 0.0);
            }
        }
        // guard 4 µs at 600 kS/s = 2 samples each side: 7 samples per impulse
        let pct = nb.blanked as f64 / nb.total as f64 * 100.0;
        assert!(nb.blanked <= 50 * 8 + 10, "blanked {} ({pct:.3} %)", nb.blanked);
    }

    #[test]
    fn blanker_leaves_bursts_and_constant_envelope_alone() {
        let fs = 600_000.0;
        let mut s = 7u64;
        let mut x = noise(300_000, 0.01, &mut s);
        // a strong FSK-like burst (constant envelope, 20 ms) and a CW key-down (5 ms)
        let mut ph = 0.0f64;
        for (n, v) in x[100_000..112_000].iter_mut().enumerate() {
            ph += 2.0 * std::f64::consts::PI * if (n / 48) % 2 == 0 { 6250.0 } else { -6250.0 } / fs;
            *v += Complex32::new(0.5 * ph.cos() as f32, 0.5 * ph.sin() as f32);
        }
        for v in x[200_000..203_000].iter_mut() {
            *v += Complex32::new(0.4, 0.0);
        }
        let mut nb = NoiseBlanker::new(fs, BlankerConfig::default());
        let mut y = x.clone();
        nb.process(&mut y);
        let d = nb.delay();
        let z: Vec<usize> = (d..y.len()).filter(|&k| y[k].norm() == 0.0).map(|k| k - d).take(20).collect();
        assert_eq!(nb.blanked, 0, "events {} at {:?}", nb.events, z);
        assert_eq!(&y[d..], &x[..x.len() - d]);
    }

    #[test]
    fn notcher_finds_a_stationary_carrier_and_spares_the_drifting_one() {
        let fs = 300_000.0;
        let center = 437_000_000.0;
        let mut s = 3u64;
        let n = (fs * 8.0) as usize;
        let mut x = noise(n, 0.01, &mut s);
        // terrestrial carrier at +20 kHz (30 dB over the floor per bin), satellite CW drifting
        // from -5 kHz at 150 Hz/s
        let (mut p1, mut p2) = (0.0f64, 0.0f64);
        for (k, v) in x.iter_mut().enumerate() {
            let t = k as f64 / fs;
            p1 += 2.0 * std::f64::consts::PI * 20_000.0 / fs;
            p2 += 2.0 * std::f64::consts::PI * (-5_000.0 + 150.0 * t) / fs;
            *v += Complex32::new(0.01 * p1.cos() as f32, 0.01 * p1.sin() as f32);
            *v += Complex32::new(0.01 * p2.cos() as f32, 0.01 * p2.sin() as f32);
        }
        let mut nt = CarrierNotcher::new(fs, NotchConfig::default());
        let zones = NotchZones { region: (center - 40_000.0, center + 40_000.0), protect: (center - 1_000.0, center + 1_000.0), doppler_rate: 150.0 };
        let mut y = x.clone();
        for c in y.chunks_mut(16384) {
            nt.process(c, center, zones);
        }
        assert_eq!(nt.notches().len(), 1, "{:?} / {:?}", nt.notches(), nt.carriers());
        assert!((nt.notches()[0].hz - (center + 20_000.0)).abs() < 20.0);
        // the drifting one is watched but not stationary
        assert!(nt.carriers().iter().all(|c| (c.hz - center - 20_000.0).abs() < 50.0 || !nt.stationary(c)));
        // the carrier is gone from the last second
        let tone = |v: &[Complex32], f: f64| -> f64 {
            let mut acc = (0.0f64, 0.0f64);
            for (k, z) in v.iter().enumerate() {
                let w = -2.0 * std::f64::consts::PI * f * k as f64 / fs;
                acc.0 += z.re as f64 * w.cos() - z.im as f64 * w.sin();
                acc.1 += z.re as f64 * w.sin() + z.im as f64 * w.cos();
            }
            (acc.0.powi(2) + acc.1.powi(2)).sqrt() / v.len() as f64
        };
        let tail = n - fs as usize..n;
        let before = tone(&x[tail.clone()], 20_000.0);
        let after = tone(&y[tail], 20_000.0);
        assert!(after < before * 0.05, "carrier {before} -> {after}");
    }

    #[test]
    fn notcher_never_notches_the_protected_zone() {
        let fs = 300_000.0;
        let center = 437_000_000.0;
        let mut s = 5u64;
        let mut x = noise((fs * 6.0) as usize, 0.01, &mut s);
        let mut p = 0.0f64;
        for v in x.iter_mut() {
            p += 2.0 * std::f64::consts::PI * 3_000.0 / fs;
            *v += Complex32::new(0.02 * p.cos() as f32, 0.02 * p.sin() as f32);
        }
        let mut nt = CarrierNotcher::new(fs, NotchConfig::default());
        let zones = NotchZones { region: (center - 40_000.0, center + 40_000.0), protect: (center - 5_000.0, center + 5_000.0), doppler_rate: 0.0 };
        for c in x.chunks_mut(8192) {
            nt.process(c, center, zones);
        }
        assert!(nt.notches().is_empty());
        assert!(nt.carriers().iter().any(|c| nt.stationary(c)));
        // a manual notch goes where it is told
        nt.set_manual(&[center + 3_000.0]);
        assert_eq!(nt.notches().len(), 1);
        assert!(nt.notches()[0].manual);
    }
}

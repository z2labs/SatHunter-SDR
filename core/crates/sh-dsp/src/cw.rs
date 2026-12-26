//! Morse (CW) decoder for demodulated audio: finds the beat tone and follows it as it drifts
//! (Doppler left over after tracking, or uncorrected Doppler up to a few hundred Hz/s), measures the keying envelope with an adaptive
//! threshold, learns the speed from the marks and turns the timing into text.
//! Also reports what it saw (tone, drift, speed, signal-to-noise), so a recording doubles as a
//! measurement of the receiving chain.

use crate::Complex32;
use rustfft::FftPlanner;

const FRAME_N: usize = 2048; // FFT size (~43 ms at 48 kHz, ~23 Hz bins)
const HOP_S: f64 = 0.005; // envelope resolution
/// Fastest tone drift the tracker looks for, Hz/s (uncorrected Doppler on 70 cm reaches ~170 Hz/s)
const MAX_RATE: f64 = 400.0;
/// A block may hold a tone when its bin stands this far (dB) over the bins around it (noise
/// alone reaches 7 - 12 dB as the best of ~130 bins x 35 drift lines: a neighbour has to agree)
const PROM_DB: f64 = 8.0;

#[derive(Debug, Clone, Default)]
pub struct CwReport {
    pub text: String,
    /// (time s, tone Hz) about every 0.5 s while keyed
    pub tone: Vec<(f64, f64)>,
    /// Tone drift, Hz/s (least squares over the keyed part)
    pub drift_hz_s: f64,
    pub wpm: f64,
    pub dot_ms: f64,
    /// Mark level over the noise in one analysis bin, dB; and the same as C/N0, dB-Hz
    pub snr_db: f64,
    pub cn0_dbhz: f64,
    /// Share of the time the key was down
    pub duty: f64,
    /// Seconds with a usable signal
    pub heard_s: f64,
}

const MORSE: [(&str, char); 54] = [
    (".-", 'A'), ("-...", 'B'), ("-.-.", 'C'), ("-..", 'D'), (".", 'E'), ("..-.", 'F'), ("--.", 'G'), ("....", 'H'),
    ("..", 'I'), (".---", 'J'), ("-.-", 'K'), (".-..", 'L'), ("--", 'M'), ("-.", 'N'), ("---", 'O'), (".--.", 'P'),
    ("--.-", 'Q'), (".-.", 'R'), ("...", 'S'), ("-", 'T'), ("..-", 'U'), ("...-", 'V'), (".--", 'W'), ("-..-", 'X'),
    ("-.--", 'Y'), ("--..", 'Z'), ("-----", '0'), (".----", '1'), ("..---", '2'), ("...--", '3'), ("....-", '4'),
    (".....", '5'), ("-....", '6'), ("--...", '7'), ("---..", '8'), ("----.", '9'), (".-.-.-", '.'), ("--..--", ','),
    ("..--..", '?'), ("-..-.", '/'), ("-...-", '='), (".-.-.", '+'), ("-....-", '-'), ("---...", ':'), (".----.", '\''),
    ("-.--.", '('), ("-.--.-", ')'), (".-..-.", '"'), (".--.-.", '@'), ("-.-.--", '!'), ("...-.-", '*'), ("-.-.-.", ';'),
    ("..--.-", '_'), ("...---...", '#'),
];

fn morse(code: &str) -> Option<char> {
    MORSE.iter().find(|(c, _)| *c == code).map(|(_, ch)| *ch)
}

fn code_of(c: char) -> Option<&'static str> {
    let c = c.to_ascii_uppercase();
    MORSE.iter().find(|(_, ch)| *ch == c).map(|(code, _)| *code)
}

/// Encode text as Morse key states, `dot` seconds per unit (for tests and the demo).
pub fn key_pattern(text: &str) -> Vec<bool> {
    let mut out = Vec::new();
    for (wi, word) in text.split_whitespace().enumerate() {
        if wi > 0 {
            out.extend([false; 7]); // word gap: 7 units
        }
        for (ci, ch) in word.chars().enumerate() {
            if ci > 0 {
                out.extend([false; 3]); // letter gap: 3 units
            }
            let code = code_of(ch);
            let Some(code) = code else { continue };
            for (ei, e) in code.chars().enumerate() {
                if ei > 0 {
                    out.push(false);
                }
                out.extend(std::iter::repeat(true).take(if e == '.' { 1 } else { 3 }));
            }
        }
    }
    out
}

fn percentile(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f64 * p).round() as usize]
}

/// Two cluster centres (low, high) of 1-D values.
fn kmeans2(v: &[f64]) -> (f64, f64) {
    if v.is_empty() {
        return (0.0, 0.0);
    }
    let mut w = v.to_vec();
    let (mut c1, mut c2) = (percentile(&mut w, 0.1), percentile(&mut w, 0.9));
    for _ in 0..30 {
        let (mut s1, mut n1, mut s2, mut n2) = (0.0, 0, 0.0, 0);
        for x in v {
            if (x - c1).abs() <= (x - c2).abs() {
                s1 += x;
                n1 += 1;
            } else {
                s2 += x;
                n2 += 1;
            }
        }
        if n1 > 0 {
            c1 = s1 / n1 as f64;
        }
        if n2 > 0 {
            c2 = s2 / n2 as f64;
        }
    }
    (c1.min(c2), c1.max(c2))
}

/// The bin whose power stands out most against its neighbourhood (4 - 12 bins away on both
/// sides), and that ratio
fn narrowest(acc: &[f64]) -> (usize, f64) {
    let n = acc.len();
    let mut c = vec![0.0f64; n + 1];
    for (k, v) in acc.iter().enumerate() {
        c[k + 1] = c[k] + v;
    }
    let sum = |a: usize, b: usize| c[b.min(n)] - c[a.min(n)];
    let mut best = (0usize, 0.0f64);
    for k in 0..n {
        let (l0, l1) = (k.saturating_sub(12), k.saturating_sub(3));
        let (r0, r1) = (k + 4, k + 13);
        let cnt = (l1 - l0) + (r1.min(n) - r0.min(n));
        if cnt < 4 {
            continue;
        }
        let side = (sum(l0, l1) + sum(r0, r1)) / cnt as f64;
        let r = acc[k] / side.max(1e-30);
        if r > best.1 {
            best = (k, r);
        }
    }
    best
}

/// Decode `audio` (mono, `fs` Hz); the tone is looked for in `band` (Hz).
pub fn decode(audio: &[f32], fs: f64, band: (f64, f64)) -> CwReport {
    let hop = (fs * HOP_S).round() as usize;
    if audio.len() < FRAME_N + hop {
        return CwReport::default();
    }
    let bin_hz = fs / FRAME_N as f64;
    let b0 = (band.0 / bin_hz).floor().max(1.0) as usize;
    let b1 = ((band.1 / bin_hz).ceil() as usize).min(FRAME_N / 2 - 1);
    // Short-time spectrum of the band
    let fft = FftPlanner::<f32>::new().plan_fft_forward(FRAME_N);
    let win: Vec<f32> = (0..FRAME_N).map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / FRAME_N as f64).cos()) as f32).collect();
    let mut frames: Vec<Vec<f32>> = Vec::new();
    let mut buf = vec![Complex32::new(0.0, 0.0); FRAME_N];
    let mut i = 0;
    while i + FRAME_N <= audio.len() {
        for k in 0..FRAME_N {
            buf[k] = Complex32::new(audio[i + k] * win[k], 0.0);
        }
        fft.process(&mut buf);
        frames.push((b0..=b1).map(|k| buf[k].norm_sqr()).collect());
        i += hop;
    }
    analyse(&frames, bin_hz, b0 as f64 * bin_hz, FRAME_N as f64 / 2.0 / fs)
}

/// Decode a CW carrier in complex baseband `iq` (`fs` S/s), looked for within +-`span` Hz of
/// 0 Hz. Unlike the audio of a CW receiver, the carrier keeps its sign: one drifting through
/// zero beat (uncorrected Doppler, 70 cm: up to ~-80 Hz/s near the pass's middle) is not folded
/// back on itself, and the whole +-span is searched without a receiver filter in the way.
pub fn decode_iq(iq: &[Complex32], fs: f64, span: f64) -> CwReport {
    let hop = (fs * HOP_S).round() as usize;
    // the same bin width as the audio decoder (its thresholds are in bins)
    let n = ((fs * FRAME_N as f64 / 48_000.0).round() as usize).max(64);
    if iq.len() < n + hop {
        return CwReport::default();
    }
    let bin_hz = fs / n as f64;
    let half = ((span / bin_hz).ceil() as usize).min(n / 2 - 1);
    let fft = FftPlanner::<f32>::new().plan_fft_forward(n);
    let win: Vec<f32> = (0..n).map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos()) as f32).collect();
    let mut frames: Vec<Vec<f32>> = Vec::new();
    let mut buf = vec![Complex32::new(0.0, 0.0); n];
    let mut i = 0;
    while i + n <= iq.len() {
        for k in 0..n {
            buf[k] = iq[i + k] * win[k];
        }
        fft.process(&mut buf);
        // bins -half ..= +half (negative frequencies at the top of the FFT)
        frames.push((0..=2 * half).map(|j| buf[(j + n - half) % n].norm_sqr()).collect());
        i += hop;
    }
    analyse(&frames, bin_hz, -(half as f64) * bin_hz, n as f64 / 2.0 / fs)
}

/// The decoder proper on short-time power spectra (`frames`, one per HOP_S, bins `bin_hz`
/// apart, the first at `f0` Hz; `t0`: time of frame 0's centre)
fn analyse(frames: &[Vec<f32>], bin_hz: f64, f0: f64, t0: f64) -> CwReport {
    let nf = frames.len();
    if nf == 0 {
        return CwReport::default();
    }
    let nb = frames[0].len();
    let t_of = |f: usize| t0 + f as f64 * HOP_S;

    // Tone: strongest bin of each 0.5 s block, kept where it stands out, smoothed, then
    // interpolated to every frame
    // Each block is summed along a few straight lines in time-frequency (drift hypotheses up to
    // +-MAX_RATE Hz/s), so a tone that moves several bins within the block (uncorrected Doppler)
    // still adds up in one bin instead of smearing; the best line wins.
    let blk = (0.5 / HOP_S) as usize;
    // Each bin's level most of the time (30th percentile over the recording): a steady
    // whistle or carrier (a phone's or receiver's own tone, an unkeyed spur) is mostly taken
    // out of the tone search, a keyed tone (off about half the time, or drifting through the
    // bin) is not (ITUPSAT-1 on a phone microphone: a steady 3.4 kHz tone beat the 1.27 kHz
    // beacon)
    let steady: Vec<f64> = (0..nb)
        .map(|k| {
            let mut v: Vec<f64> = frames.iter().step_by(4).map(|f| f[k] as f64).collect();
            percentile(&mut v, 0.3)
        })
        .collect();
    let rate_step = 0.5 * bin_hz / 0.5; // half a bin of error over a block
    let n_rates = (MAX_RATE / rate_step).ceil() as i64;
    let mut tones: Vec<(usize, f64, f64, f64)> = Vec::new(); // (frame, bin (fractional), prominence dB, slope bins/frame)
    let mut acc = vec![0.0f64; nb];
    for s in (0..nf).step_by(blk) {
        let e = (s + blk).min(nf);
        let mid = (s + e) as f64 / 2.0;
        let mut best: (f64, Vec<f64>, f64) = (-1.0, Vec::new(), 0.0);
        for ri in -n_rates..=n_rates {
            let bins_per_frame = ri as f64 * rate_step * HOP_S / bin_hz;
            acc.iter_mut().for_each(|a| *a = 0.0);
            for (fi, f) in frames[s..e].iter().enumerate() {
                let sh = (bins_per_frame * (s as f64 + fi as f64 - mid)).round() as i64;
                // acc[k] collects the bin where a tone at k (at the block centre) is in this frame
                let (k0, k1) = ((-sh).max(0) as usize, ((nb as i64 - sh).min(nb as i64)).max(0) as usize);
                for k in k0..k1 {
                    let j = (k as i64 + sh) as usize;
                    acc[k] += (f[j] as f64 - steady[j]).max(0.0) + 0.05 * steady[j];
                }
            }
            // a narrow tone, not the top of a broad noise hump (NFM audio: the FM noise rises
            // towards the top of the band and moves with the signal level): each bin against
            // the bins 4 - 12 away on both sides
            let (_, sc) = narrowest(&acc);
            if sc > best.0 {
                best = (sc, acc.clone(), bins_per_frame);
            }
        }
        let (acc, slope) = (best.1, best.2);
        let (k, _) = narrowest(&acc);
        // prominence: against the bins around it (a noise hump's top is not a tone)
        let (_, contrast) = narrowest(&acc[k.saturating_sub(13)..(k + 14).min(nb)]);
        let prom = 10.0 * contrast.max(1e-30).log10();
        // parabolic peak interpolation
        let frac = if k > 0 && k + 1 < nb {
            let (a, b, c) = (acc[k - 1].max(1e-30).ln(), acc[k].max(1e-30).ln(), acc[k + 1].max(1e-30).ln());
            let d = a - 2.0 * b + c;
            if d.abs() > 1e-12 { 0.5 * (a - c) / d } else { 0.0 }
        } else {
            0.0
        };
        tones.push(((s + e) / 2, k as f64 + frac, prom, slope));
    }
    if std::env::var("CW_DEBUG").is_ok() {
        eprintln!("tones: {:?}", tones.iter().map(|t| format!("{:.1}s {:.0}Hz {:.1}dB", t0 + t.0 as f64 * HOP_S, f0 + t.1 * bin_hz, t.2)).collect::<Vec<_>>());
    }
    // Keep blocks with a clear tone that a neighbouring block confirms (its reading within 2
    // bins of where this block's drift line puts it): a noise peak (7 - 12 dB as the best of
    // all bins and drift lines) lands somewhere else each block, a tone does not
    let track: Vec<(usize, f64, f64)> = (0..tones.len())
        .filter(|&j| {
            let t = tones[j];
            t.2 > PROM_DB
                && [j.wrapping_sub(1), j + 1].iter().any(|&i| {
                    tones.get(i).is_some_and(|u| u.2 > PROM_DB - 3.0 && (u.1 - (t.1 + t.3 * (u.0 as f64 - t.0 as f64))).abs() <= 2.0)
                })
        })
        .map(|j| (tones[j].0, tones[j].1, tones[j].3))
        .collect();
    let mut rep = CwReport::default();
    if track.is_empty() {
        return rep;
    }
    // Tone at any frame: each reading carries its block's best drift line, so between two readings
    // the two local lines are blended (a chord between block centres would cut the corner where the
    // drift turns, or across a word gap at a few hundred Hz/s).
    let line = |t: (usize, f64, f64), f: usize| t.1 + t.2 * (f as f64 - t.0 as f64);
    let chord = |a: usize, b: usize, f: usize| -> f64 {
        let (p, q) = (track[a], track[b]);
        if p.0 == q.0 {
            return line(p, f);
        }
        p.1 + (q.1 - p.1) * (f as f64 - p.0 as f64) / (q.0 as f64 - p.0 as f64)
    };
    // Where a jump between two readings happened: the frame that splits the stretch so that
    // the power on the first line before it plus on the second after it is largest
    let near = |f: usize, x: f64| -> f64 {
        let c = x.round() as i64;
        (c - 1..=c + 1).filter(|k| *k >= 0 && (*k as usize) < nb).map(|k| frames[f][k as usize] as f64).sum()
    };
    let switch: Vec<usize> = (0..track.len())
        .map(|p| {
            if p == 0 {
                return 0;
            }
            let (a, b) = (track[p - 1], track[p]);
            let gain: Vec<f64> = (a.0..b.0).map(|f| near(f, line(b, f)) - near(f, line(a, f))).collect();
            // split at s: sum of gain[s..] largest
            let (mut best, mut at, mut acc) = (0.0, b.0, 0.0);
            for (k, g) in gain.iter().enumerate().rev() {
                acc += g;
                if acc > best {
                    best = acc;
                    at = a.0 + k;
                }
            }
            at
        })
        .collect();
    let tone_at = |f: usize| -> f64 {
        match track.iter().position(|t| t.0 >= f) {
            // past the ends: the chord of the two outer readings (one block's own line is noisy there)
            Some(0) => chord(0, 1.min(track.len() - 1), f),
            None => chord(track.len() - 1, track.len().saturating_sub(2), f),
            Some(p) => {
                let (a, b) = (track[p - 1], track[p]);
                let (la, lb) = (line(a, f), line(b, f));
                if (la - lb).abs() > 4.0 && b.0 - a.0 <= 2 * blk {
                    // a jump between neighbouring readings (the tuner stepped: Doppler correction in
                    // steps, a retune): one line up to the step, the other after it, not a
                    // blend that would sit between the two for half a block
                    if f < switch[p] { la } else { lb }
                } else {
                    let w = (f - a.0) as f64 / (b.0 - a.0).max(1) as f64;
                    (1.0 - w) * la + w * lb
                }
            }
        }
        .clamp(0.0, (nb - 1) as f64)
    };
    rep.tone = track.iter().map(|t| (t_of(t.0), f0 + t.1 * bin_hz)).collect();
    if rep.tone.len() >= 2 {
        let n = rep.tone.len() as f64;
        let (mt, mf) = (rep.tone.iter().map(|t| t.0).sum::<f64>() / n, rep.tone.iter().map(|t| t.1).sum::<f64>() / n);
        let sxy: f64 = rep.tone.iter().map(|t| (t.0 - mt) * (t.1 - mf)).sum();
        let sxx: f64 = rep.tone.iter().map(|t| (t.0 - mt).powi(2)).sum();
        rep.drift_hz_s = if sxx > 0.0 { sxy / sxx } else { 0.0 };
    }

    // Envelope on the tone (±1 bin) and the noise beside it (bins 6..20 away)
    let mut env = vec![0.0f64; nf];
    let mut noise = vec![0.0f64; nf];
    for (f, fr) in frames.iter().enumerate() {
        let c = tone_at(f).round() as i64;
        let get = |k: i64| if k >= 0 && (k as usize) < nb { fr[k as usize] as f64 } else { 0.0 };
        env[f] = (get(c - 1) + get(c) + get(c + 1)).max(1e-30);
        let mut nz: Vec<f64> = (6..20).flat_map(|d| [get(c - d), get(c + d)]).filter(|v| *v > 0.0).collect();
        noise[f] = 3.0 * percentile(&mut nz, 0.5).max(1e-30);
    }
    // Short moving average (20 ms) against noise spikes; the noise reference over 1 s
    let ma = |v: &[f64], half: usize| -> Vec<f64> {
        let mut c = vec![0.0; v.len() + 1];
        for (k, x) in v.iter().enumerate() {
            c[k + 1] = c[k] + x;
        }
        (0..v.len()).map(|k| {
            let (a, b) = (k.saturating_sub(half), (k + half + 1).min(v.len()));
            (c[b] - c[a]) / (b - a) as f64
        }).collect()
    };
    let env = ma(&env, 2);
    let noise = ma(&noise, 100);
    let db: Vec<f64> = env.iter().zip(&noise).map(|(e, n)| 10.0 * (e / n).log10()).collect();
    // Adaptive threshold over a 3 s window: half way between the noise and the marks
    let w = (3.0 / HOP_S) as usize;
    let mut key = vec![false; nf];
    let mut active = vec![false; nf]; // a keyed signal is present around this frame
    let mut state = false;
    for f in 0..nf {
        let lo = f.saturating_sub(w / 2);
        let hi = (f + w / 2).min(nf);
        let mut win: Vec<f64> = db[lo..hi].to_vec();
        let floor = percentile(&mut win, 0.25);
        let top = percentile(&mut win, 0.92);
        // keyed signal: a clear tone reading within 1.5 s, and marks well over the gaps
        let near_track = track.iter().any(|t| (t.0 as i64 - f as i64).abs() as f64 * HOP_S <= 1.5);
        if top - floor < 6.0 || !near_track {
            state = false; // nothing keyed here
            continue;
        }
        active[f] = true;
        let thr = floor + 0.5 * (top - floor);
        let hyst = 0.08 * (top - floor);
        state = if state { db[f] > thr - hyst } else { db[f] > thr + hyst };
        key[f] = state;
    }
    // Remove one-frame glitches
    for f in 1..nf.saturating_sub(1) {
        if key[f - 1] == key[f + 1] && key[f] != key[f - 1] {
            key[f] = key[f - 1];
        }
    }
    rep.duty = key.iter().filter(|k| **k).count() as f64 / nf as f64;
    // Signal to noise at the tone itself: power on the tone with the key down against the
    // same bins with the key up (away from the edges, where the keying clicks are); the
    // neighbouring bins would count the clicks as noise
    let settled = |f: usize, v: bool| f >= 10 && f + 10 < nf && active[f] && (f - 10..=f + 10).all(|g| key[g] == v);
    let mut on_p: Vec<f64> = (0..nf).filter(|f| settled(*f, true)).map(|f| env[f]).collect();
    let mut off_p: Vec<f64> = (0..nf).filter(|f| settled(*f, false)).map(|f| env[f]).collect();
    if on_p.len() > 10 && off_p.len() > 10 {
        let (s, n) = (percentile(&mut on_p, 0.5), percentile(&mut off_p, 0.5));
        // env sums 3 bins of a Hann-windowed FFT: noise bandwidth 3 x 1.5 bins
        let nbw = 4.5 * bin_hz;
        rep.snr_db = 10.0 * ((s - n).max(1e-30) / n).log10();
        rep.cn0_dbhz = rep.snr_db + 10.0 * nbw.log10();
    }

    // Runs
    let mut runs: Vec<(bool, f64)> = Vec::new();
    let mut f = 0;
    while f < nf {
        let s = f;
        while f < nf && key[f] == key[s] {
            f += 1;
        }
        runs.push((key[s], (f - s) as f64 * HOP_S));
    }
    if std::env::var("CW_DEBUG").is_ok() {
        eprintln!("runs: {:?}", runs.iter().take(400).map(|r| format!("{}{:.0}", if r.0 { "+" } else { "-" }, r.1 * 1e3)).collect::<Vec<_>>());
    }
    // Marks too short to be a dot (fading, noise spikes) are dropped and the gaps joined
    let mut marks: Vec<f64> = runs.iter().filter(|r| r.0 && r.1 >= 0.04).map(|r| r.1).collect();
    if marks.len() < 3 {
        return rep;
    }
    let rough = percentile(&mut marks, 0.2);
    let mut clean: Vec<(bool, f64)> = Vec::new();
    for (on, d) in runs {
        let on = on && d >= 0.4 * rough;
        match clean.last_mut() {
            Some(l) if l.0 == on => l.1 += d,
            _ => clean.push((on, d)),
        }
    }
    let runs = clean;
    let marks: Vec<f64> = runs.iter().filter(|r| r.0).map(|r| r.1).collect();
    // Marks: two clusters (dots, dashes). The analysis window lengthens the marks and
    // shortens the gaps by about the same amount, so the gaps get their own clusters and
    // every decision is taken half way between the clusters it separates.
    // (longer than ~5 units: a steady carrier, not a dash; left out of the speed estimate)
    let normal: Vec<f64> = marks.iter().copied().filter(|m| *m < 5.0 * rough).collect();
    let (c1, c2) = kmeans2(&normal);
    // (the smearing shrinks the 3:1 dash / dot ratio, to ~2:1 at 20 WPM: 1.5 still tells them apart)
    let (dot_m, mark_thr) = if c2 > 1.5 * c1 { ((c1 + c2 / 3.0) / 2.0, (c1 + c2) / 2.0) } else { (c1.min(c2), 2.0 * c1.min(c2)) };
    // Element gaps (one unit, shortened by the same amount the dots are lengthened): the
    // unit is the mean of the two, then letter gaps are 3 units, word gaps 7
    let mut short_gaps: Vec<f64> = runs.iter().filter(|r| !r.0 && r.1 < 2.0 * dot_m).map(|r| r.1).collect();
    let dot = if short_gaps.len() >= 3 { (dot_m + percentile(&mut short_gaps, 0.5)) / 2.0 } else { dot_m };
    let (letter_thr, word_thr) = (2.0 * dot, 5.0 * dot);
    rep.dot_ms = dot * 1e3;
    rep.wpm = 1.2 / dot;
    rep.heard_s = runs.iter().map(|r| r.1).sum::<f64>() * if rep.duty > 0.0 { 1.0 } else { 0.0 };

    // Timing to text
    let mut text = String::new();
    let mut sym = String::new();
    let flush = |sym: &mut String, text: &mut String| {
        if !sym.is_empty() {
            text.push(morse(sym).unwrap_or('~'));
            sym.clear();
        }
    };
    for (on, d) in runs {
        if on && d > 6.0 * dot {
            // a steady carrier between messages: a separator, not a character
            flush(&mut sym, &mut text);
            if !text.is_empty() && !text.ends_with(' ') {
                text.push(' ');
            }
        } else if on {
            sym.push(if d < mark_thr { '.' } else { '-' });
        } else if d >= word_thr {
            flush(&mut sym, &mut text);
            if !text.is_empty() && !text.ends_with(' ') {
                text.push(' ');
            }
        } else if d >= letter_thr {
            flush(&mut sym, &mut text);
        }
    }
    flush(&mut sym, &mut text);
    rep.text = text.trim().to_string();
    rep
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keyed tone with drift and Gaussian noise; `snr_db` in 100 Hz.
    fn synth(text: &str, wpm: f64, tone: f64, drift: f64, snr_db: f64, fs: f64) -> Vec<f32> {
        synth_f(text, wpm, |t| tone + drift * t, snr_db, fs)
    }

    /// Keyed tone whose frequency follows `freq(t)`.
    fn synth_f(text: &str, wpm: f64, freq: impl Fn(f64) -> f64, snr_db: f64, fs: f64) -> Vec<f32> {
        let dot = 1.2 / wpm;
        let mut pat = vec![false; 10];
        pat.extend(key_pattern(text));
        pat.extend([false; 10]);
        let n = (pat.len() as f64 * dot * fs) as usize;
        let noise_sigma = (0.5f64 / 10f64.powf(snr_db / 10.0) * (fs / 2.0) / 100.0).sqrt();
        let mut seed = 99u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            ((seed >> 11) as f64 / (1u64 << 53) as f64 - 0.5) * 12f64.sqrt()
        };
        let mut ph = 0.0f64;
        let mut env = 0.0f64;
        (0..n)
            .map(|i| {
                let t = i as f64 / fs;
                let on = pat[((t / dot) as usize).min(pat.len() - 1)];
                env += ((if on { 1.0 } else { 0.0 }) - env) * 0.01; // soft keying
                ph += 2.0 * std::f64::consts::PI * freq(t) / fs;
                (env * ph.sin() + noise_sigma * rnd()) as f32
            })
            .collect()
    }

    #[test]
    fn decodes_a_drifting_beacon_in_noise() {
        let fs = 48_000.0;
        let x = synth("CQ CQ DE ITUPSAT1 ITUPSAT1 K", 20.0, 2300.0, -4.0, 8.0, fs);
        let r = decode(&x, fs, (300.0, 3500.0));
        assert_eq!(r.text, "CQ CQ DE ITUPSAT1 ITUPSAT1 K", "{r:?}");
        assert!((r.wpm - 20.0).abs() < 2.0, "{} wpm", r.wpm);
        assert!((r.drift_hz_s + 4.0).abs() < 1.0, "drift {} {:?}", r.drift_hz_s, r.tone);
        assert!((r.tone[0].1 - 2300.0).abs() < 20.0, "{:?}", r.tone[0]);
    }

    #[test]
    fn follows_uncorrected_doppler() {
        // 70 cm without TLE tracking: the beat tone moves up to ~170 Hz/s near TCA. The tone moves
        // several FFT bins per 0.5 s analysis block; summing along drift lines keeps it together.
        let fs = 48_000.0;
        for (rate, snr) in [(150.0, 8.0), (-150.0, 8.0), (200.0, 10.0), (-200.0, 10.0)] {
            let x = synth("VVV DE HG0LAB TEST", 15.0, 1900.0 - rate * 7.0, rate, snr, fs);
            let r = decode(&x, fs, (300.0, 3500.0));
            assert!(r.text.ends_with("VVV DE HG0LAB TEST"), "{rate} Hz/s, {snr} dB: {r:?}");
            assert!((r.drift_hz_s - rate).abs() < 3.0, "{rate} Hz/s: drift {}", r.drift_hz_s);
        }
    }

    #[test]
    fn follows_a_turning_drift() {
        // The tone ramps up 200 Hz/s through the first copy and down through the second (the lab's
        // looped chirp): the turn must not cost the letters around it
        let fs = 48_000.0;
        let text = "VVV DE HG0LAB TEST VVV DE HG0LAB TEST";
        let half = (10 + crate::cw::key_pattern("VVV DE HG0LAB TEST").len() + 4) as f64 * 1.2 / 15.0;
        let x = synth_f(text, 15.0, |t| 1900.0 + 200.0 * (half - (t - half).abs()) - 200.0 * half / 2.0, 12.0, fs);
        let r = decode(&x, fs, (300.0, 3500.0));
        assert_eq!(r.text, text, "{r:?}");
    }

    #[test]
    fn other_speeds() {
        let fs = 48_000.0;
        for wpm in [12.0, 25.0] {
            let x = synth("VVV DE HG0DEMO 73", wpm, 800.0, 0.0, 15.0, fs);
            let r = decode(&x, fs, (300.0, 3500.0));
            assert_eq!(r.text, "VVV DE HG0DEMO 73", "{wpm} wpm: {r:?}");
        }
    }

    /// Keyed carrier in complex baseband at `freq(t)` Hz, `snr_db` in 100 Hz
    fn synth_iq(text: &str, wpm: f64, freq: impl Fn(f64) -> f64, snr_db: f64, fs: f64) -> Vec<Complex32> {
        let dot = 1.2 / wpm;
        let mut pat = vec![false; 10];
        pat.extend(key_pattern(text));
        pat.extend([false; 10]);
        let n = (pat.len() as f64 * dot * fs) as usize;
        let sigma = (1.0f64 / 10f64.powf(snr_db / 10.0) * fs / 100.0 / 2.0).sqrt();
        let mut seed = 7u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            ((seed >> 11) as f64 / (1u64 << 53) as f64 - 0.5) * 12f64.sqrt()
        };
        let (mut ph, mut env) = (0.0f64, 0.0f64);
        (0..n)
            .map(|i| {
                let t = i as f64 / fs;
                let on = pat[((t / dot) as usize).min(pat.len() - 1)];
                env += ((if on { 1.0 } else { 0.0 }) - env) * 0.02;
                ph += 2.0 * std::f64::consts::PI * freq(t) / fs;
                Complex32::new((env * ph.cos() + sigma * rnd()) as f32, (env * ph.sin() + sigma * rnd()) as f32)
            })
            .collect()
    }

    #[test]
    fn iq_follows_a_carrier_through_zero_beat_and_a_retune() {
        // KKS-1, 2026-11-01: the carrier drifts -65 Hz/s through 0 Hz (the CW receiver's audio
        // folds it back there) and jumps +1.7 kHz where the tuner was stepped
        let fs = 12_000.0;
        let text = "VVV DE JQ1YYY 1234567890 TEST";
        let x = synth_iq(text, 14.0, |t| 1200.0 - 65.0 * t + if t > 12.0 { 1700.0 } else { 0.0 } - if t > 24.0 { 1700.0 } else { 0.0 }, 12.0, fs);
        let r = decode_iq(&x, fs, 5000.0);
        assert_eq!(r.text, text, "{r:?}");
        assert!(r.tone.iter().any(|t| t.1 < -200.0), "{:?}", r.tone);
    }

    #[test]
    fn silence_and_noise_give_nothing() {
        let fs = 48_000.0;
        let r = decode(&vec![0.0; 96_000], fs, (300.0, 3500.0));
        assert!(r.text.is_empty());
        let x = synth("E", 20.0, 1000.0, 0.0, -40.0, fs);
        assert!(decode(&x, fs, (300.0, 3500.0)).text.len() <= 1);
    }
}

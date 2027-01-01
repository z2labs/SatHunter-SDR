//! 9k6 G3RUH frames the FM discriminator loses: the channel IQ is cut into overlapping pieces, and
//! those with a signal in them go through the sequence detector of `gfsk`.
//!
//! The detector takes about 60 ms of a fast core for half a second of 9k6, so the cutting
//! ([`Cutter`], in the DSP thread) and the decoding ([`decode`], on a thread of its own) are apart.
use crate::fsk9600::RawFrame;
use crate::tune::tune;
use crate::Complex32;
use rustfft::FftPlanner;

/// Longest frame looked for, bits on the air (300 bytes with bit stuffing)
const FRAME_BITS: f64 = 2500.0;

/// Cuts the channel IQ into pieces of two frame lengths, every frame length
pub struct Cutter {
    fs: f64,
    baud: f64,
    buf: Vec<Complex32>,
}

/// Channel IQ to decode
pub struct Piece {
    pub fs: f64,
    pub baud: f64,
    pub iq: Vec<Complex32>,
}

impl Cutter {
    /// None when the channel is too narrow for the bit rate
    pub fn new(fs: f64, baud: f64) -> Option<Self> {
        (fs >= 2.0 * baud).then(|| Cutter { fs, baud, buf: Vec::new() })
    }

    pub fn is_for(&self, fs: f64, baud: f64) -> bool {
        (self.fs - fs).abs() < 1.0 && (self.baud - baud).abs() < 0.5
    }

    /// Seconds from one piece to the next
    pub fn step_s(baud: f64) -> f64 {
        FRAME_BITS / baud
    }

    /// Add samples; the piece that became complete, if any
    pub fn push(&mut self, iq: &[Complex32]) -> Option<Piece> {
        self.buf.extend_from_slice(iq);
        let step = (Self::step_s(self.baud) * self.fs) as usize;
        if self.buf.len() < 2 * step {
            return None;
        }
        // a caller that hands over more than one step at a time loses nothing: it all goes along
        let piece = Piece { fs: self.fs, baud: self.baud, iq: self.buf.clone() };
        self.buf.drain(..self.buf.len() - step);
        Some(piece)
    }
}

/// Centre of the signal in the piece (Hz) and its strength over the noise, or None when there is only noise
fn centre(p: &Piece) -> Option<(f64, f32)> {
    const N: usize = 1024;
    if p.iq.len() < N {
        return None;
    }
    let fft = FftPlanner::<f32>::new().plan_fft_forward(N);
    let mut psd = vec![0f32; N];
    for c in p.iq.chunks_exact(N) {
        let mut b = c.to_vec();
        fft.process(&mut b);
        psd.iter_mut().zip(&b).for_each(|(s, v)| *s += v.norm_sqr());
    }
    let hz = |k: usize| (if k < N / 2 { k as f64 } else { k as f64 - N as f64 }) * p.fs / N as f64;
    // Noise: a low percentile of the bins the channel filter passes (its slopes left out)
    let mut all = psd.clone();
    all.sort_by(f32::total_cmp);
    // the plateau: at least a third of the bins are in it, signal or not
    let level = all[N * 2 / 3];
    let pass = &all[all.partition_point(|&v| v < 0.4 * level)..];
    let noise = pass[pass.len() / 5];
    // A steady carrier beside the signal is a line of a few bins: it must not pull the centre to
    // itself (CANVAS, 2027-01-01). No bin counts for more than twice the middle of its surroundings.
    let side = ((tune!("g_line", 0.06) * p.baud / p.fs * N as f64) as usize).max(4);
    let flat: Vec<f32> = (0..N)
        .map(|k| {
            let mut v: Vec<f32> = (0..=2 * side).map(|j| psd[(k + N + j - side) % N]).collect();
            let (_, m, _) = v.select_nth_unstable_by(side, f32::total_cmp);
            psd[k].min(2.0 * *m)
        })
        .collect();
    let psd = flat;
    let reach = 0.95 * p.baud;
    // strongest stretch of one bit rate's width
    let w = ((p.baud / p.fs * N as f64) as usize).clamp(8, N);
    let mut best = 0f32;
    for c in 0..N {
        if hz(c).abs() < reach {
            let s: f32 = (0..w).map(|j| psd[(c + N + j - w / 2) % N]).sum();
            best = best.max(s / w as f32);
        }
    }
    if best < tune!("g_sig", 1.45) as f32 * noise {
        return None;
    }
    let mut over: Vec<(f64, f64)> = (0..N).filter(|&k| hz(k).abs() < reach).map(|k| (hz(k), (psd[k] - noise).max(0.0) as f64)).collect();
    let m = over.iter().map(|o| o.1).fold(0.0, f64::max);
    over.retain(|o| o.1 > m / 8.0);
    let sum: f64 = over.iter().map(|o| o.1).sum();
    (sum > 0.0).then(|| (over.iter().map(|o| o.0 * o.1).sum::<f64>() / sum, best / noise))
}

/// The piece without steady carriers, or None when there is none in it
fn without_lines(p: &Piece) -> Option<Piece> {
    let n = p.iq.len();
    let bin = p.fs / n as f64;
    let mut f = p.iq.clone();
    let mut plan = FftPlanner::<f32>::new();
    plan.plan_fft_forward(n).process(&mut f);
    // power in steps of about 25 Hz, each against the middle of the 1.2 kHz around it
    let w = ((25.0 / bin) as usize).max(1);
    let steps: Vec<f32> = f.chunks(w).map(|c| c.iter().map(|v| v.norm_sqr()).sum::<f32>() / c.len() as f32).collect();
    let (m, side) = (steps.len(), 24);
    let reach = (tune!("g_line_hz", 0.7) * p.baud / bin) as usize;
    let mut any = false;
    for k in (0..m).filter(|k| (k * w).min(n - k * w) < reach) {
        let mut v: Vec<f32> = (0..=2 * side).map(|j| steps[(k + m + j - side) % m]).collect();
        let (_, mid, _) = v.select_nth_unstable_by(side, f32::total_cmp);
        if steps[k] > tune!("g_line_over", 8.0) as f32 * *mid {
            any = true;
            // and the steps beside it: the line drifts
            let (a, b) = (k.saturating_sub(1) * w, ((k + 2) * w).min(n));
            f[a..b].fill(Complex32::new(0.0, 0.0));
        }
    }
    if !any {
        return None;
    }
    plan.plan_fft_inverse(n).process(&mut f);
    f.iter_mut().for_each(|v| *v = *v / n as f32);
    Some(Piece { fs: p.fs, baud: p.baud, iq: f })
}

/// Frames with a good CRC in the piece, each once. About one piece of noise in 170 gives a false
/// one: frames that are not AX.25 need a second sign (see `confirm_raw` in the engine).
pub fn decode(p: &Piece) -> Vec<RawFrame> {
    let out = decode_once(p);
    if !out.is_empty() || !has_signal(p) {
        return out;
    }
    // a carrier inside the signal's own width (object 66657, 2027-01-01): once more without it
    without_lines(p).map_or(out, |q| decode_once(&q))
}

fn decode_once(p: &Piece) -> Vec<RawFrame> {
    let Some((f, over)) = centre(p) else { return Vec::new() };
    // a clear signal that gives nothing: a radio with more deviation (CroCube: about 3 kHz at 9k6)
    let wide = (over > tune!("g_sig3", 2.0) as f32).then(|| tune!("g_h3", 0.63));
    for h in [tune!("g_h1", 0.5), tune!("g_h2", 0.527)].into_iter().chain(wide) {
        let out = crate::gfsk::decode_g3ruh(&p.iq, p.fs, p.baud, f, h);
        if out.iter().any(|f| f.data.len() >= 16) {
            return out;
        }
    }
    Vec::new()
}

/// Is there a signal in the piece worth decoding?
pub fn has_signal(p: &Piece) -> bool {
    centre(p).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsk9600::{g3ruh_bits, G3ruhDecoder};

    /// Channel IQ of eight packets (h = 0.5, 700 Hz off) with noise at `ebn0` dB
    fn signal(ebn0: f64) -> (Vec<Vec<u8>>, Vec<Complex32>) {
        let (fs, baud) = (48_000.0, 9600.0);
        let mut s = 99u64;
        let mut u = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            ((s >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        };
        let (mut frames, mut iq) = (Vec::new(), Vec::new());
        for k in 0..8 {
            let f = crate::afsk::Ax25Frame::ui("HG0SAT", "CQ", &[], format!("telemetry {k:03} {}", "x".repeat(120)).as_bytes());
            iq.extend(vec![Complex32::new(0.0, 0.0); 9600]);
            iq.extend(crate::smog::fsk_iq(&g3ruh_bits(&f, 30, 4), fs, baud, baud / 4.0, 700.0));
            frames.push(f);
        }
        iq.extend(vec![Complex32::new(0.0, 0.0); 48_000]);
        let sigma = (fs / baud / 10f64.powf(ebn0 / 10.0) / 2.0).sqrt();
        for v in &mut iq {
            let (r, a) = ((-2.0 * u().ln()).sqrt() * sigma, 2.0 * std::f64::consts::PI * u());
            *v += Complex32::new((r * a.cos()) as f32, (r * a.sin()) as f32);
        }
        (frames, iq)
    }

    #[test]
    fn weak_frames_the_discriminator_loses() {
        let (frames, iq) = signal(9.0);
        let mut cut = Cutter::new(48_000.0, 9600.0).unwrap();
        let mut got: Vec<Vec<u8>> = Vec::new();
        for c in iq.chunks(960) {
            if let Some(p) = cut.push(c) {
                for f in decode(&p).into_iter().filter(|f| f.ax25.is_some()) {
                    if !got.contains(&f.data) {
                        got.push(f.data);
                    }
                }
            }
        }
        assert!(got.iter().all(|g| frames.contains(g)));
        assert!(got.len() >= 7, "{} of 8", got.len());
        // the discriminator alone, on the same samples
        let mut last = Complex32::new(1.0, 0.0);
        let disc: Vec<f32> = iq.iter().map(|v| { let d = (v * last.conj()).arg(); last = *v; d }).collect();
        let mut d = G3ruhDecoder::new(48_000.0);
        d.process(&disc);
        assert!(d.frames.iter().filter(|f| f.ax25.is_some()).count() < got.len());
    }

    #[test]
    fn more_deviation_and_off_tune() {
        // as CroCube, 2026-12-31: modulation index 0.63, 2 kHz off, short packets with long pauses
        let (fs, baud) = (57_600.0, 9600.0);
        let f = crate::afsk::Ax25Frame::ui("HG0SAT", "CQ", &[], b"BC,41,4,745,3639,822,1393,4370");
        let mut iq = vec![Complex32::new(0.0, 0.0); 20_000];
        iq.extend(crate::smog::fsk_iq(&g3ruh_bits(&f, 40, 4), fs, baud, 0.63 * baud / 2.0, 2000.0));
        iq.extend(vec![Complex32::new(0.0, 0.0); 60_000]);
        let mut s = 7u64;
        for v in &mut iq {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            *v += Complex32::new(((s >> 40) as f32 / 8388608.0 - 1.0) * 0.4, ((s >> 16 & 0xff_ffff) as f32 / 8388608.0 - 1.0) * 0.4);
        }
        let mut cut = Cutter::new(fs, baud).unwrap();
        assert!(iq.chunks(960).filter_map(|c| cut.push(c)).any(|p| decode(&p).iter().any(|g| g.data == f)));
    }

    /// Packets decoded with a carrier as strong as they are, there all the time, `hz` away
    fn with_carrier(hz: f64) -> usize {
        let (frames, mut iq) = signal(12.0);
        for (k, v) in iq.iter_mut().enumerate() {
            *v += Complex32::from_polar(1.0, (k as f64 * hz / 48_000.0 % 1.0 * std::f64::consts::TAU) as f32);
        }
        let mut cut = Cutter::new(48_000.0, 9600.0).unwrap();
        let got: Vec<Vec<u8>> = iq.chunks(960).filter_map(|c| cut.push(c)).flat_map(|p| decode(&p)).map(|f| f.data).collect();
        frames.iter().filter(|f| got.contains(f)).count()
    }

    #[test]
    fn steady_carrier_beside_the_signal() {
        // as CANVAS, 2027-01-01
        assert!(with_carrier(7500.0) >= 7);
    }

    #[test]
    fn steady_carrier_inside_the_signal() {
        // as object 66657, 2027-01-01
        assert!(with_carrier(-2300.0) >= 7);
    }

    #[test]
    fn noise_is_not_worth_decoding() {
        let (_, iq) = signal(-30.0);
        let mut cut = Cutter::new(48_000.0, 9600.0).unwrap();
        let busy = iq.chunks(960).filter_map(|c| cut.push(c)).filter(has_signal).count();
        assert_eq!(busy, 0);
    }
}

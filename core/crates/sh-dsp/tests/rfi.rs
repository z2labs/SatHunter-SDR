//! The interference suppression in front of the decoders: with the noise blanker and the
//! automatic notches on, clean signals must decode exactly as without them; impulses and a
//! terrestrial carrier in the channel must be removed. Run in release (`cargo test --release`).

use sh_dsp::demod::{Demodulator, Mode};
use sh_dsp::lora::{modulate, LoraDecoder, LoraParams};
use sh_dsp::rfi::{BlankerConfig, CarrierNotcher, NoiseBlanker, NotchConfig, NotchZones};
use sh_dsp::smog::{frame_bits, fsk_iq, set_crc, SmogDecoder, Variant};
use sh_dsp::Complex32;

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
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

/// Noise with `sigma` per component, impulses (`imp` per second, 2 samples, amplitude `ia`)
/// and a carrier (`carrier` = (offset Hz, amplitude))
fn impair(x: &mut [Complex32], fs: f64, sigma: f64, imp: f64, ia: f32, carrier: Option<(f64, f32)>, seed: u64) {
    let mut r = Rng(seed);
    let mut ph = 0.0f64;
    let p_imp = imp / fs;
    let mut k = 0;
    while k < x.len() {
        x[k] += Complex32::new((sigma * r.gauss()) as f32, (sigma * r.gauss()) as f32);
        if let Some((f, a)) = carrier {
            ph += 2.0 * std::f64::consts::PI * f / fs;
            x[k] += Complex32::new(a * ph.cos() as f32, a * ph.sin() as f32);
        }
        if r.u() < p_imp && k + 2 < x.len() {
            let a = (r.u() * 2.0 * std::f64::consts::PI) as f32;
            for j in 0..2 {
                x[k + j] += Complex32::new(ia * a.cos(), ia * a.sin());
            }
        }
        k += 1;
    }
}

/// Blanker + notcher as the engine runs them (protected zone around `sig` ± `half`)
fn clean(x: &mut [Complex32], fs: f64, sig: f64, half: f64, region: f64) -> (u64, usize) {
    let mut nb = NoiseBlanker::new(fs, BlankerConfig::default());
    let mut nt = CarrierNotcher::new(fs, NotchConfig::default());
    let z = NotchZones { region: (sig - region, sig + region), protect: (sig - half, sig + half), doppler_rate: 0.0 };
    let mut most = 0;
    for c in x.chunks_mut(8192) {
        nb.process(c);
        nt.process(c, 0.0, z);
        most = most.max(nt.notches().len());
    }
    (nb.blanked, most)
}

fn hunity_iq(fs: f64, baud: f64, k: usize) -> (Vec<u8>, Vec<Complex32>) {
    let mut f: Vec<u8> = (0..126).map(|j| (j * 7 + k * 31) as u8).collect();
    f[3..10].copy_from_slice(b"HG1NMHH");
    set_crc(Variant::Mrc100, &mut f);
    // 4.5 s of nothing first (the notcher needs 3 s to call a carrier stationary)
    let mut bits = vec![0u8; (4.5 * baud) as usize];
    let lead = bits.len();
    bits.extend(frame_bits(Variant::Mrc100, &f, 64));
    bits.extend(frame_bits(Variant::Mrc100, &f, 64));
    let mut iq = fsk_iq(&bits, fs, baud, baud / 4.0, 40_000.0 + 0.1 * baud);
    let n = (lead as f64 * fs / baud) as usize;
    iq[..n].iter_mut().for_each(|v| *v = Complex32::new(0.0, 0.0));
    (f, iq)
}

fn smog_decode(iq: &[Complex32], fs: f64) -> SmogDecoder {
    let mut dm = Demodulator::new(Mode::Nfm, fs, 40_000.0, 31_000.0);
    let mut dec: Option<SmogDecoder> = None;
    let mut audio = Vec::new();
    for c in iq.chunks(8192) {
        audio.clear();
        dm.process(c, &mut audio);
        let d = dec.get_or_insert_with(|| SmogDecoder::new(dm.channel_rate(), Variant::Mrc100));
        d.process_iq(dm.channel_iq());
    }
    dec.unwrap()
}

/// HUNITY at every bit rate with moderate noise: blanker + notcher on change nothing
#[test]
fn hunity_decodes_the_same_with_the_cleaners_on() {
    let fs = 300_000.0;
    for (k, baud) in sh_dsp::smog::RATES.into_iter().enumerate() {
        let (f, mut iq) = hunity_iq(fs, baud, k);
        impair(&mut iq, fs, 0.05, 0.0, 0.0, None, 11 + k as u64);
        let raw = smog_decode(&iq, fs);
        let (blanked, notches) = clean(&mut iq, fs, 40_000.0, 12_400.0, 23_000.0);
        let d = smog_decode(&iq, fs);
        assert_eq!(d.frames.len(), raw.frames.len(), "{baud} bd");
        assert!(!d.frames.is_empty(), "{baud} bd");
        assert!(d.frames.iter().all(|x| x.data == f));
        assert_eq!(notches, 0, "{baud} bd: a notch on noise / the signal");
        assert!(blanked < 20, "{baud} bd: {blanked} samples blanked");
    }
}

/// HUNITY 12.5 kbd with strong impulses (300 a second, 30 dB over the signal) and a terrestrial
/// carrier 14 kHz above it in the channel: lost without the cleaners, decoded with them
#[test]
fn hunity_through_impulses_and_a_carrier() {
    let fs = 300_000.0;
    let (f, mut iq) = hunity_iq(fs, 12_500.0, 3);
    impair(&mut iq, fs, 0.05, 1000.0, 30.0, Some((54_000.0, 2.0)), 77);
    let raw = smog_decode(&iq, fs);
    assert_eq!(raw.frames.len(), 0, "the test is too easy");
    eprintln!("raw syncs {:?}", raw.syncs());
    let (blanked, notches) = clean(&mut iq, fs, 40_000.0, 12_400.0, 23_000.0);
    let d = smog_decode(&iq, fs);
    eprintln!("blanked {blanked}, notches {notches}, frames {}, syncs {:?}", d.frames.len(), d.syncs());
    assert!(blanked > 0 && notches == 1, "blanked {blanked}, notches {notches}");
    assert!(!d.frames.is_empty());
    assert!(d.frames.iter().all(|x| x.data == f));
}

/// LoRa SF10 / 250 kHz at -10 dB SNR (bursts, chirps): the same frames with the cleaners on
#[test]
fn lora_decodes_the_same_with_the_cleaners_on() {
    let p = LoraParams::default();
    let fs = 1_000_000.0;
    let gap = vec![Complex32::new(0.0, 0.0); 3_200_000];
    let mut x = gap.clone();
    let sent: Vec<Vec<u8>> = (0..6).map(|i| (0..32).map(|j| ((j * 37 + i * 101 + 7) % 251) as u8).collect()).collect();
    for s in &sent {
        x.extend(modulate(&p, s, true, fs, 0.0));
        x.extend_from_slice(&gap[..50_000]);
    }
    let sigma = ((fs / p.bw) / 10f64.powf(-10.0 / 10.0) / 2.0).sqrt();
    impair(&mut x, fs, sigma, 0.0, 0.0, None, 5);
    let run = |x: &[Complex32]| {
        let mut d = LoraDecoder::new(fs, p);
        for c in x.chunks(20_000) {
            d.process(c);
        }
        sent.iter().filter(|s| d.frames.iter().any(|f| f.crc_ok && &f.payload == *s)).count()
    };
    let raw = run(&x);
    let (blanked, notches) = clean(&mut x, fs, 0.0, 125_000.0, 200_000.0);
    let after = run(&x);
    assert_eq!(raw, 6);
    assert_eq!(after, raw, "blanked {blanked}, notches {notches}");
    assert_eq!(notches, 0);
}

/// A strong LoRa packet out of silence (the worst case for a blanker: a sudden rise) is not cut
#[test]
fn strong_burst_out_of_silence_is_not_blanked() {
    let p = LoraParams::default();
    let fs = 1_000_000.0;
    let mut x = vec![Complex32::new(0.0, 0.0); 200_000];
    x.extend(modulate(&p, b"loud", true, fs, 0.0));
    x.extend(vec![Complex32::new(0.0, 0.0); 100_000]);
    impair(&mut x, fs, 0.001, 0.0, 0.0, None, 9);
    let mut nb = NoiseBlanker::new(fs, BlankerConfig::default());
    let mut y = x.clone();
    nb.process(&mut y);
    assert_eq!(nb.blanked, 0);
}

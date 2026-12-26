//! Decode USP (SPUTNIX / Geoscan GMSK telemetry) frames from a SatHunterSDR IQ recording
//! (2 x 16-bit WAV), all four bit rates at once.
//!     cargo run --release --example usp_iq -- rec.wav OFFSET_HZ [BAUD]
//! OFFSET_HZ: where the signal sits relative to the recording's centre (Doppler included).
//! BAUD: listen to that rate only (default: 1200, 2400, 4800 and 9600).
use sh_dsp::Complex32;
use sh_dsp::usp::{UspDecoder, RATES};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 3 {
        eprintln!("usage: usp_iq rec.wav OFFSET_HZ [BAUD]");
        std::process::exit(2);
    }
    let off: f64 = a[2].parse().unwrap();
    let rates: Vec<f64> = match a.get(3) {
        Some(b) => vec![b.parse().unwrap()],
        None => RATES.to_vec(),
    };
    let b = std::fs::read(&a[1]).unwrap();
    let (mut i, mut fs, mut data) = (12usize, 48_000u32, &b[0..0]);
    while i + 8 <= b.len() {
        let n = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        if &b[i..i + 4] == b"fmt " {
            fs = u32::from_le_bytes(b[i + 12..i + 16].try_into().unwrap());
        } else if &b[i..i + 4] == b"data" {
            data = &b[i + 8..(i + 8 + n).min(b.len())];
            break;
        }
        i += 8 + n + (n & 1);
    }
    let dec = (fs as f64 / 50_000.0).round().max(1.0) as usize;
    let fo = fs as f64 / dec as f64;
    // windowed-sinc low-pass, cut-off 15 kHz
    let nt = 8 * dec + 1;
    let fc = 15_000.0 / fs as f64;
    let h: Vec<f32> = (0..nt)
        .map(|k| {
            let t = k as f64 - (nt / 2) as f64;
            let s = if t == 0.0 { 2.0 * fc } else { (2.0 * std::f64::consts::PI * fc * t).sin() / (std::f64::consts::PI * t) };
            (s * (0.54 - 0.46 * (2.0 * std::f64::consts::PI * k as f64 / (nt - 1) as f64).cos())) as f32
        })
        .collect();
    let mut d = UspDecoder::with_rates(fo, &rates);
    let mut hist = vec![Complex32::new(0.0, 0.0); nt];
    let mut hi = 0usize;
    let mut nco = sh_dsp::Nco::new(off, fs as f64);
    let mut out = Vec::with_capacity(4096);
    let mut n = 0usize;
    let mut frames = 0;
    let mut report = |d: &mut UspDecoder| {
        for f in d.frames.drain(..) {
            frames += 1;
            let t = f.sample as f64 / fo;
            println!(
                "t={t:6.2}s {} bd {} B ({} RS data), Viterbi fixed {} bits, RS fixed {} bytes, SNR {:.1} dB{}: {}",
                f.baud,
                f.payload.len(),
                f.data_len,
                f.bit_errors,
                f.rs_errors,
                f.snr_db,
                if f.inverted { ", inverted" } else { "" },
                f.text()
            );
        }
    };
    for c in data.chunks_exact(4) {
        let x = Complex32::new(i16::from_le_bytes([c[0], c[1]]) as f32, i16::from_le_bytes([c[2], c[3]]) as f32) / 32768.0;
        hist[hi] = x * nco.next();
        hi = (hi + 1) % nt;
        n += 1;
        if n % dec == 0 {
            let mut acc = Complex32::new(0.0, 0.0);
            for (k, &hk) in h.iter().enumerate() {
                acc += hist[(hi + k) % nt] * hk;
            }
            out.push(acc);
            if out.len() >= 4096 {
                d.process_iq(&out);
                out.clear();
                report(&mut d);
            }
        }
    }
    d.process_iq(&out);
    report(&mut d);
    println!("frames {frames}; syncs per rate {:?}; RS failures {}; pending {:?}", d.syncs(), d.bad, d.pending());
}

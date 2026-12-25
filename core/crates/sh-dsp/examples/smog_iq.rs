//! Decode HUNITY / SMOG frames from a SatHunterSDR IQ recording (2 x 16-bit WAV).
//!     cargo run --release --example smog_iq -- rec.wav OFFSET_HZ [variant]
//! OFFSET_HZ: where the signal sits relative to the recording's centre (Doppler included).
use sh_dsp::Complex32;
use sh_dsp::smog::{SmogDecoder, Variant};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let off: f64 = a[2].parse().unwrap();
    let v = a.get(3).and_then(|s| Variant::parse(s)).unwrap_or(Variant::Mrc100);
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
    // windowed-sinc low-pass, cut-off 20 kHz
    let nt = 8 * dec + 1;
    let fc = 20_000.0 / fs as f64;
    let h: Vec<f32> = (0..nt)
        .map(|k| {
            let t = k as f64 - (nt / 2) as f64;
            let s = if t == 0.0 { 2.0 * fc } else { (2.0 * std::f64::consts::PI * fc * t).sin() / (std::f64::consts::PI * t) };
            (s * (0.54 - 0.46 * (2.0 * std::f64::consts::PI * k as f64 / (nt - 1) as f64).cos())) as f32
        })
        .collect();
    let mut d = SmogDecoder::new(fo, v);
    let mut hist = vec![Complex32::new(0.0, 0.0); nt];
    let (mut ph, dph) = (0.0f64, -2.0 * std::f64::consts::PI * off / fs as f64);
    let mut out = Vec::with_capacity(4096);
    let mut n = 0usize;
    let mut frames = 0;
    for c in data.chunks_exact(4) {
        let x = Complex32::new(i16::from_le_bytes([c[0], c[1]]) as f32, i16::from_le_bytes([c[2], c[3]]) as f32) / 32768.0;
        let m = x * Complex32::new(ph.cos() as f32, ph.sin() as f32);
        ph = (ph + dph) % (2.0 * std::f64::consts::PI);
        hist.rotate_left(1);
        hist[nt - 1] = m;
        n += 1;
        if n % dec == 0 {
            out.push(hist.iter().zip(&h).map(|(a, b)| a * b).sum());
            if out.len() >= 4096 {
                d.process_iq(&out);
                out.clear();
                for f in d.frames.drain(..) {
                    frames += 1;
                    let t = n as f64 / fs as f64;
                    println!("t={t:6.1}s {} bd {} bytes, {} bits corrected: {}", f.baud, f.data.len(), f.corrected, f.data.iter().map(|b| format!("{b:02x}")).collect::<String>());
                }
            }
        }
    }
    println!("frames {frames}; syncs per rate {:?}; signalling {}", d.syncs(), d.signals.len());
}

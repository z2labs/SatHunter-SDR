//! Decode HADES-SA (SpinnyONE) frames from raw I/Q (little-endian int16 I, Q).
//!     cargo run --release --example hades_iq -- rec.cs16 RATE [voice.c2]
//! The signal within +-3 kHz of the middle. With a third argument the voice goes into a CODEC2 file
//! (700C, for c2dec).
use sh_dsp::Complex32;
use sh_dsp::hades::{Check, HadesDecoder};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let b = std::fs::read(&a[1]).unwrap();
    let fs: f64 = a[2].parse().unwrap();
    let x: Vec<Complex32> = b
        .chunks_exact(4)
        .map(|c| Complex32::new(i16::from_le_bytes([c[0], c[1]]) as f32, i16::from_le_bytes([c[2], c[3]]) as f32) / 32768.0)
        .collect();
    let mut d = HadesDecoder::new(fs);
    let t = std::time::Instant::now();
    for c in x.chunks(4096) {
        d.process(c);
    }
    d.flush();
    let el = t.elapsed().as_secs_f64();
    let mut voice = vec![0xC0, 0xDE, 0xC2, 0x01, 0x02, 0x08, 0x00];
    for f in &d.frames {
        println!("t={:.2}s {} bd {:+.0} Hz type {} {:?}: {}", f.time_s, f.baud, f.offset_hz, f.kind, f.check, f.data.iter().map(|b| format!("{b:02x}")).collect::<String>());
        println!("    {}", f.values().iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("; "));
        voice.extend(f.codec2().iter().flatten());
    }
    if let Some(p) = a.get(3) {
        std::fs::write(p, voice).unwrap();
    }
    let n = |g: fn(&Check) -> bool| d.frames.iter().filter(|f| g(&f.check)).count();
    println!(
        "frames: {} with CRC-16, {} with Reed-Solomon + CRC-32, {} voice (no checksum); {:.1} s of signal in {el:.1} s",
        n(|c| *c == Check::Crc16),
        n(|c| matches!(c, Check::Rs(_))),
        n(|c| *c == Check::Sequence),
        x.len() as f64 / fs
    );
}

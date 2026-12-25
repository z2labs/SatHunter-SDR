//! Decode HUNITY / MRC-100 / SMOG-1 / SMOG-P / ATL-1 RA frames from a WAV of FM-discriminator
//! audio (SatNOGS observation audio, gr-satellites' satellite-recordings):
//!     cargo run --release --example smog_wav -- file.wav [MRC-100|SMOG-1|SMOG-P]
//! DUMP=1 prints the frames as hex on stderr.
use sh_dsp::smog::{ascii_runs, SmogDecoder, Variant};

fn main() {
    let path = std::env::args().nth(1).expect("wav file");
    let v = std::env::args().nth(2).and_then(|s| Variant::parse(&s)).unwrap_or(Variant::Mrc100);
    let b = std::fs::read(&path).unwrap();
    // minimal PCM16 mono parser
    let mut i = 12;
    let (mut fs, mut data) = (48_000u32, &b[0..0]);
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let n = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        if id == b"fmt " {
            fs = u32::from_le_bytes(b[i + 12..i + 16].try_into().unwrap());
        } else if id == b"data" {
            data = &b[i + 8..(i + 8 + n).min(b.len())];
        }
        i += 8 + n + (n & 1);
    }
    let x: Vec<f32> = data.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect();
    let mut d = SmogDecoder::new(fs as f64, v);
    let mut all = Vec::new();
    for c in x.chunks(960) {
        d.process(c);
        all.extend(d.frames.drain(..));
    }
    for f in &all {
        println!("{} bd, {} bytes, type {}, {} bits corrected: {}", f.baud, f.data.len(), f.data[0], f.corrected, ascii_runs(&f.data));
        if std::env::var("DUMP").is_ok() {
            eprintln!("{}", f.data.iter().map(|b| format!("{b:02x}")).collect::<String>());
        }
    }
    for s in &d.signals {
        println!("{}", s.text());
    }
    println!("{} fs {fs}, {:.0} s: {} frames, bad {}, syncs {:?}", v.name(), x.len() as f64 / fs as f64, all.len(), d.bad, d.syncs());
}

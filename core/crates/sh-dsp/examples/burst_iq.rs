//! Decode FSK bursts from a SatHunterSDR IQ recording (2 x 16-bit WAV) with the app's burst
//! receiver (FskIqDecoder), through a channel at the VFO as wide as the app makes it.
//!     cargo run --release --example burst_iq -- rec.wav OFFSET_HZ [hors|geoscan|ax100] [BAUD]
//! hors: Hors 1's 38k4 framing (default); geoscan: the 9k6 CC1125 framing; ax100: AX100 ASM +
//! Golay (FORESAIL-1p). BW=.. overrides the channel width.
use sh_dsp::fsk9600::{FskIqDecoder, G3ruhDecoder};
use sh_dsp::Complex32;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let off: f64 = a[2].parse().unwrap();
    let kind = a.get(3).map(|s| s.as_str()).unwrap_or("hors");
    let baud: f64 = a.get(4).map(|s| s.parse().unwrap()).unwrap_or(if kind == "hors" { 38_400.0 } else { 9600.0 });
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
    let fs = fs as f64;
    let bw = std::env::var("BW").map(|v| v.parse().unwrap()).unwrap_or(FskIqDecoder::channel_bw(baud));
    let mut ch = sh_dsp::channel::Channel::new(fs, off, bw, 48_000.0);
    let rate = ch.rate();
    let mk: fn(f64, f64) -> G3ruhDecoder = match kind {
        "geoscan" => G3ruhDecoder::geoscan,
        "ax100" => G3ruhDecoder::ax100_asm,
        _ => G3ruhDecoder::hors38k4,
    };
    let mut d = FskIqDecoder::build(rate, baud, mk);
    eprintln!("fs {fs}, channel {bw:.0} Hz at {rate} S/s, detector at {} S/s, {}", FskIqDecoder::dec_rate(rate, baud), d.dec.framing());
    let (mut tmp, mut out) = (Vec::new(), Vec::new());
    let mut n = 0usize;
    let mut frames = 0;
    let mut feed = |d: &mut FskIqDecoder, x: &[Complex32], n: usize| {
        d.process_iq(x);
        let f0 = d.offset_hz();
        for f in d.frames.drain(..) {
            frames += 1;
            let hex: String = f.data.iter().map(|b| format!("{b:02x}")).collect();
            println!("t={:7.3}s f={:+6.0} Hz {} B: {hex}", n as f64 / fs, f0, f.data.len());
            if kind == "geoscan" {
                // on stderr: what the frame says, and whether bits were repaired
                use sh_dsp::geoscan_tm::{parse, plausible, sender};
                let from = sender(&f.data).map(|s| s.1).unwrap_or("?");
                eprintln!("  {} {from}: {}{}", if f.fixed > 0 { "repaired" } else { "good" }, parse(&f.data).map(|p| p.text()).unwrap_or_else(|| "-".into()), if plausible(&f.data) { "" } else { " (unknown head)" });
            }
        }
    };
    for blk in data.chunks(4 * 16384) {
        let x: Vec<Complex32> = blk
            .chunks_exact(4)
            .map(|c| Complex32::new(i16::from_le_bytes([c[0], c[1]]) as f32, i16::from_le_bytes([c[2], c[3]]) as f32) / 32768.0)
            .collect();
        n += x.len();
        out.clear();
        ch.process(&x, &mut tmp, &mut out);
        feed(&mut d, &out, n);
    }
    let tail = vec![Complex32::new(0.0, 0.0); (0.05 * rate) as usize];
    feed(&mut d, &tail, n);
    println!("frames {frames}, bursts {}, bad {}", d.bursts, d.dec.bad_crc);
}

//! Decode FSK / GMSK frames from a SatHunterSDR IQ recording (2 x 16-bit WAV) through the
//! app's own NFM demodulator and its discriminator output, as the receiver does.
//!     cargo run --release --example fsk_iq -- rec.wav OFFSET_HZ BAUD [g3ruh|ax100] [BW_HZ]
//! g3ruh: AX.25 G3RUH (9k6 FSK cubesats, CUBEBEL-2); ax100: AX100 ASM + Golay (FORESAIL-1p).
use sh_dsp::demod::{Demodulator, Mode};
use sh_dsp::fsk9600::G3ruhDecoder;
use sh_dsp::Complex32;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let off: f64 = a[2].parse().unwrap();
    let baud: f64 = a[3].parse().unwrap();
    let ax100 = a.get(4).map(|s| s == "ax100").unwrap_or(false);
    let bw: f64 = a.get(5).map(|s| s.parse().unwrap()).unwrap_or(25_200.0);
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
    let mut dm = Demodulator::new(Mode::Nfm, fs as f64, off, bw);
    let rate = dm.channel_rate();
    let mut d = if ax100 { G3ruhDecoder::ax100_asm(rate, baud) } else { G3ruhDecoder::with_rate(rate, baud) };
    // LP=.. PG=..: one detector with these settings instead of the default pair
    if let (Ok(lp), Ok(pg)) = (std::env::var("LP"), std::env::var("PG")) {
        d = G3ruhDecoder::with_params(rate, baud, lp.parse().unwrap(), pg.parse().unwrap());
        if ax100 {
            d = d.into_ax100();
        }
    }
    eprintln!("fs {fs}, discriminator {rate} S/s, {}", if ax100 { "AX100 ASM+Golay" } else { "AX.25 G3RUH" });
    // AFC=1: the burst receiver with its own frequency loop on the NFM channel's IQ
    let mut afc = std::env::var("AFC").ok().map(|_| {
        sh_dsp::fsk9600::FskIqDecoder::new(rate, baud, if ax100 { G3ruhDecoder::ax100_asm(rate, baud) } else { G3ruhDecoder::with_rate(rate, baud) })
    });
    let mut audio = Vec::new();
    let mut n = 0usize;
    let mut frames = 0;
    for blk in data.chunks(4 * 16384) {
        let x: Vec<Complex32> = blk
            .chunks_exact(4)
            .map(|c| Complex32::new(i16::from_le_bytes([c[0], c[1]]) as f32, i16::from_le_bytes([c[2], c[3]]) as f32) / 32768.0)
            .collect();
        n += x.len();
        audio.clear();
        dm.process(&x, &mut audio);
        if let Some(a) = afc.as_mut() {
            let f0 = a.offset_hz();
            a.process_iq(dm.channel_iq());
            if (a.offset_hz() - f0).abs() > 1.0 && std::env::var("VERBOSE").is_ok() {
                eprintln!("t={:.2}s filter at {:+.0} Hz", n as f64 / fs as f64, a.offset_hz());
            }
            d.frames.extend(a.frames.drain(..));
            d.bad_crc = a.dec.bad_crc;
        } else {
            d.process(dm.fm_raw());
        }
        let t = n as f64 / fs as f64;
        for f in d.frames.drain(..) {
            frames += 1;
            let hex: String = f.data.iter().map(|b| format!("{b:02x}")).collect();
            match &f.ax25 {
                Some(x) => println!("t={t:6.2}s {} B AX.25 {}>{}: {hex}", f.data.len(), x.src, x.dst),
                None => println!("t={t:6.2}s {} B: {hex}", f.data.len()),
            }
        }
    }
    println!("frames {frames}, bad {}", d.bad_crc);
}

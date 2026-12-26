//! Decode BPSK frames from a SatHunterSDR IQ recording (2 x 16-bit WAV).
//!     cargo run --release --example bpsk_iq -- rec.wav OFFSET_HZ BAUD [g3ruh|asrtu|ccsds-dual] [BW_HZ]
//! OFFSET_HZ: where the signal sits relative to the recording's centre (Doppler included).
//! g3ruh: AX.25 / HDLC, G3RUH scrambled (CRIMSON-1); asrtu: CCSDS concatenated, differential,
//! conventional basis (ASRTU-1); ccsds-dual: CCSDS concatenated, dual basis.
use sh_dsp::bpsk::{BpskDecoder, BpskFraming};
use sh_dsp::ccsds::{ConcatParams, ConvCode};
use sh_dsp::channel::Channel;
use sh_dsp::Complex32;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let off: f64 = a[2].parse().unwrap();
    let baud: f64 = a[3].parse().unwrap();
    let framing = match a.get(4).map(|s| s.as_str()).unwrap_or("g3ruh") {
        "asrtu" => BpskFraming::Concat(ConcatParams { code: ConvCode::Ccsds, differential: true, dual_basis: false, ..Default::default() }),
        "ccsds-dual" => BpskFraming::Concat(ConcatParams::default()),
        _ => BpskFraming::G3ruhHdlc,
    };
    let bw: f64 = a.get(5).map(|s| s.parse().unwrap()).unwrap_or(baud * 2.0 + 6000.0);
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
    let mut ch = Channel::new(fs as f64, off, bw, (baud * 8.0).max(48_000.0));
    let mut d = BpskDecoder::new(ch.rate(), baud, framing);
    if let (Ok(c), Ok(t)) = (std::env::var("COSTAS_BW"), std::env::var("TIMING_GAIN")) {
        d.demod.set_loops(c.parse().unwrap(), t.parse().unwrap());
    }
    eprintln!("fs {fs}, channel {} S/s, {}", ch.rate(), framing.name());
    let (mut tmp, mut out) = (Vec::new(), Vec::new());
    let mut n = 0usize;
    let mut frames = 0;
    let mut last_db = -1.0f32;
    let mut dump = std::env::var("DUMP_IQ").ok().map(|p| std::fs::File::create(p).unwrap());
    for blk in data.chunks(4 * 65536) {
        let x: Vec<Complex32> = blk
            .chunks_exact(4)
            .map(|c| Complex32::new(i16::from_le_bytes([c[0], c[1]]) as f32, i16::from_le_bytes([c[2], c[3]]) as f32) / 32768.0)
            .collect();
        n += x.len();
        out.clear();
        ch.process(&x, &mut tmp, &mut out);
        if let Some(f) = dump.as_mut() {
            use std::io::Write;
            // channel IQ, f32 pairs
            for v in &out {
                f.write_all(&v.re.to_le_bytes()).unwrap();
                f.write_all(&v.im.to_le_bytes()).unwrap();
            }
        }
        d.process_iq(&out);
        let t = n as f64 / fs as f64;
        if d.demod.since_seen == 0 && last_db < 0.0 {
            eprintln!("t={t:6.1}s carrier at {:+.0} Hz ({:.0} dB line)", d.demod.carrier_hz, d.demod.acq_db);
        }
        last_db = if d.demod.since_seen == 0 { d.demod.acq_db } else { -1.0 };
        for f in d.frames.drain(..) {
            frames += 1;
            let hex: String = f.data.iter().map(|b| format!("{b:02x}")).collect();
            match &f.ax25 {
                Some(x) => println!("t={t:6.1}s {} B AX.25 {}>{}: {hex}", f.data.len(), x.src, x.dst),
                None => println!("t={t:6.1}s {} B, RS fixed {}: {hex}", f.data.len(), f.corrected),
            }
        }
    }
    d.flush();
    for f in d.frames.drain(..) {
        frames += 1;
        println!("end {} B, RS fixed {}: {}", f.data.len(), f.corrected, f.data.iter().map(|b| format!("{b:02x}")).collect::<String>());
    }
    println!("frames {frames}, bad {}", d.bad);
}

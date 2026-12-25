//! Decode LoRa frames from an IQ file, and time the decoder:
//!   cargo run --release --example lora_decode -- <file> <rate> [offset Hz] [sf] [bw Hz] [sync]
//! <file>: .cf32 / .fc32 (complex float32), .cs8 (HackRF, signed 8-bit), .cu8 (rtl_sdr,
//! unsigned 8-bit). `offset`: where the signal sits relative to the file's centre.
//! Defaults: NORBY / NORBY-2 (SF10, 250 kHz, sync word 0x12).
use sh_dsp::lora::{LoraDecoder, LoraParams};
use sh_dsp::{Complex32, Nco};
use std::time::Instant;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 3 {
        eprintln!("usage: lora_decode <file.cf32|cs8|cu8> <rate> [offset Hz] [sf] [bw Hz] [sync]");
        std::process::exit(2);
    }
    let path = &a[1];
    let fs: f64 = a[2].parse().expect("rate");
    let offset: f64 = a.get(3).map(|s| s.parse().expect("offset")).unwrap_or(0.0);
    let mut p = LoraParams::default();
    if let Some(s) = a.get(4) {
        p.sf = s.parse().expect("sf");
    }
    if let Some(s) = a.get(5) {
        p.bw = s.parse().expect("bw");
    }
    if let Some(s) = a.get(6) {
        let v = s.trim_start_matches("0x");
        p.sync_word = if v == "any" { None } else { Some(u8::from_str_radix(v, 16).expect("sync word (hex)")) };
    }
    let raw = std::fs::read(path).expect("read");
    let mut x: Vec<Complex32> = if path.ends_with(".cf32") || path.ends_with(".fc32") {
        raw.chunks_exact(8).map(|c| Complex32::new(f32::from_le_bytes([c[0], c[1], c[2], c[3]]), f32::from_le_bytes([c[4], c[5], c[6], c[7]]))).collect()
    } else if path.ends_with(".cu8") {
        raw.chunks_exact(2).map(|c| Complex32::new((c[0] as f32 - 127.5) / 128.0, (c[1] as f32 - 127.5) / 128.0)).collect()
    } else {
        raw.chunks_exact(2).map(|c| Complex32::new(c[0] as i8 as f32 / 128.0, c[1] as i8 as f32 / 128.0)).collect()
    };
    let t0 = Instant::now();
    if offset != 0.0 {
        Nco::new(offset, fs).mix(&mut x);
    }
    let mut d = LoraDecoder::new(fs, p);
    for c in x.chunks(65_536) {
        d.process(c);
        for f in d.frames.drain(..) {
            let ascii: String = f.payload.iter().map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '.' }).collect();
            let hex: String = f.payload.iter().map(|b| format!("{b:02x}")).collect();
            println!("{} {:3} bytes SNR {:5.1} dB CFO {:7.0} Hz CR 4/{} | {ascii} | {hex}", if f.crc_ok { "OK " } else { "CRC" }, f.payload.len(), f.snr_db, f.cfo_hz, f.cr + 4);
        }
    }
    let dt = t0.elapsed().as_secs_f64();
    let dur = x.len() as f64 / fs;
    println!(
        "{} good, {} bad CRC, {} bad header, {} other sync word; {:.1} s of IQ in {:.2} s ({:.1}x real time)",
        d.count, d.bad_crc, d.bad_header, d.other_sync, dur, dt, dur / dt
    );
}

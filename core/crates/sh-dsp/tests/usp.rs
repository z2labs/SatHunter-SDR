//! Real USP bursts (testdata/recordings, see its README): clips of SatHunterSDR IQ recordings
//! of 2026-12-25 (RTL-SDR + Moxon, Budapest), mixed to the carrier and decimated.
//! Run in release (`cargo test --release`).

use sh_dsp::Complex32;
use sh_dsp::usp::UspDecoder;
use std::path::PathBuf;

fn iq_wav(name: &str) -> (f64, Vec<Complex32>) {
    let b = std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/recordings").join(name)).unwrap();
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
    let x = data
        .chunks_exact(4)
        .map(|c| Complex32::new(i16::from_le_bytes([c[0], c[1]]) as f32, i16::from_le_bytes([c[2], c[3]]) as f32) / 32768.0)
        .collect();
    (fs as f64, x)
}

fn decode(name: &str) -> UspDecoder {
    let (fs, x) = iq_wav(name);
    let mut d = UspDecoder::new(fs);
    for c in x.chunks(1024) {
        d.process_iq(c);
    }
    d
}

fn check(name: &str, baud: f64, src: &str, dst: &str, len: usize) -> sh_dsp::usp::UspFrame {
    let d = decode(name);
    assert_eq!(d.frames.len(), 1, "{name}: syncs {:?}, RS failures {}", d.syncs(), d.bad);
    let f = d.frames[0].clone();
    assert_eq!(f.baud, baud);
    assert_eq!(f.data_len, 223);
    assert_eq!(f.payload.len(), len);
    let ax = f.ax25().unwrap();
    assert_eq!((ax.src.as_str(), ax.dst.as_str()), (src, dst));
    assert_eq!(f.rs_errors, 0);
    f
}

#[test]
fn cubesx_hse3_2k4() {
    // SatNOGS lists the downlink as 4k8; it sent 2k4
    let f = check("usp_cubesx_hse3_2k4.wav", 2400.0, "RS42S-1", "R2ANF", 103);
    assert!(f.bit_errors < 30, "{}", f.bit_errors);
}

#[test]
fn umka1_9k6() {
    let f = check("usp_umka1_9k6.wav", 9600.0, "RS40S-1", "R3DDF", 103);
    assert!(f.bit_errors < 30, "{}", f.bit_errors);
}

#[test]
fn vizard_meteo_9k6_weak() {
    // SatNOGS lists it as 2k4; it sent 9k6. A weak burst: the Viterbi decoder corrects ~100 bits
    let f = check("usp_vizard_meteo_9k6.wav", 9600.0, "RS38S-1", "R4UAB", 105);
    assert!(f.bit_errors > 20, "{}", f.bit_errors);
}

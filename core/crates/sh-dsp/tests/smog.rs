//! Real recordings of the BME satellites' RA-coded FSK downlink (testdata/recordings, see its README):
//! ATL-1's SMOG-P RA frames and the signalling packets. Run in release (`cargo test --release`).

use sh_dsp::smog::{SmogDecoder, Variant};
use std::path::PathBuf;

fn wav(name: &str) -> (f64, Vec<f32>) {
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
    (fs as f64, data.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect())
}

fn decode(name: &str, v: Variant) -> SmogDecoder {
    let (fs, x) = wav(name);
    let mut d = SmogDecoder::new(fs, v);
    for c in x.chunks(960) {
        d.process(c);
    }
    d
}

#[test]
fn atl1_ra_frames() {
    let d = decode("atl_1.wav", Variant::SmogP);
    let types: Vec<u8> = d.frames.iter().map(|f| f.data[0]).collect();
    assert_eq!(types, vec![2, 3, 129, 130, 131, 4], "{:?}", d.syncs());
    assert!(d.frames.iter().all(|f| f.baud == 1250.0 && f.data.len() == 128));
    // the beacon: timestamp, then an 80-character message
    let beacon = &d.frames[5].data;
    assert!(String::from_utf8_lossy(&beacon[5..85]).starts_with("Hello World! ATL-1 is alive!"));
    assert_eq!(d.last_baud, 1250.0);
    assert_eq!(d.signals.len(), 1);
    assert_eq!(d.signals[0].next_baud, 1250.0);
}

#[test]
fn smogp_signalling_announces_5k() {
    let d = decode("smog_p_5k.wav", Variant::SmogP);
    assert_eq!(d.signals.len(), 1);
    let s = &d.signals[0];
    assert_eq!((s.next_baud, s.tx), (5000.0, false));
    assert!(s.ber < 0.01);
    // the 5k frames that follow are AO-40 FEC: nothing may come out of the RA decoder
    assert_eq!(d.frames.len(), 0);
}

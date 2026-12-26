//! Real satellites from SatHunterSDR's own IQ recordings (RTL-SDR + Moxon, Budapest,
//! 2026-12-25; testdata/recordings, see its README): channel IQ clips, 2 x 16-bit WAV, the
//! signal near 0 Hz. Run in release (`cargo test --release`).

use sh_dsp::bpsk::{BpskDecoder, BpskFraming};
use sh_dsp::fsk9600::{FskIqDecoder, G3ruhDecoder};
use sh_dsp::Complex32;
use std::path::PathBuf;

fn iq(name: &str) -> (f64, Vec<Complex32>) {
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

#[test]
fn crimson1_bpsk_ax25() {
    // one 3.5 s burst: five AX.25 UI frames 9V1CRM>CQ (174, 179, 214, 124, 210 bytes)
    let (fs, x) = iq("crimson1_bpsk_2k4.wav");
    let mut d = BpskDecoder::new(fs, 2400.0, BpskFraming::G3ruhHdlc);
    for c in x.chunks(2048) {
        d.process_iq(c);
    }
    let lens: Vec<usize> = d.frames.iter().map(|f| f.data.len()).collect();
    assert!(lens.len() >= 4, "{lens:?}");
    for f in &d.frames {
        let a = f.ax25.as_ref().unwrap();
        assert_eq!((a.src.as_str(), a.dst.as_str()), ("9V1CRM", "CQ"));
    }
}

#[test]
fn asrtu1_bpsk_ccsds() {
    // CCSDS TM frames (short header: spacecraft 50, virtual channel 2), RS(255,223)
    let (fs, x) = iq("asrtu1_bpsk_9k6.wav");
    let mut d = BpskDecoder::new(fs, 9600.0, BpskFraming::parse("CCSDS-DIFF").unwrap());
    for c in x.chunks(4096) {
        d.process_iq(c);
    }
    d.flush();
    assert!(d.frames.len() >= 3, "{} frames, {} failed", d.frames.len(), d.bad);
    for f in &d.frames {
        assert_eq!(f.data.len(), 223);
        assert_eq!(&f.data[..2], &[0x03, 0x24]);
    }
}

#[test]
fn foresail1p_ax100_bursts() {
    // three bursts (four frames) 3 kHz below where the Doppler prediction put the VFO, through
    // the channel the app opens for the AX100 receiver (FskIqDecoder::channel_bw)
    let (fs, x) = iq("foresail1p_ax100_9k6.wav");
    let mut ch = sh_dsp::channel::Channel::new(fs, 0.0, FskIqDecoder::channel_bw(9600.0), fs);
    let mut d = FskIqDecoder::build(ch.rate(), 9600.0, G3ruhDecoder::ax100_asm);
    let (mut tmp, mut out) = (Vec::new(), Vec::new());
    for c in x.chunks(4096) {
        out.clear();
        ch.process(c, &mut tmp, &mut out);
        d.process_iq(&out);
    }
    // the last burst ends with the clip: a quiet tail lets the receiver close it
    d.process_iq(&vec![Complex32::new(0.0, 0.0); (0.05 * fs) as usize]);
    // the bursts are near the noise floor (examples/burst_iq.rs on the full recording: 4 of 4);
    // the power gate may open once more on noise
    assert!((3..=4).contains(&d.bursts), "{} bursts", d.bursts);
    // (2 of the 4 frames from this clip, as before; the full recording: 4 of 4 at the VFO)
    assert!(d.frames.len() >= 2, "{} frames in {} bursts", d.frames.len(), d.bursts);
    for f in &d.frames {
        // the frames start with the satellite's callsign
        assert_eq!(&f.data[1..7], b"OH2F1S");
    }
}

#[test]
fn hors1_38k4_frames() {
    // 0.9 s of Hors 1's 38k4 downlink, ~8.5 kHz below the VFO: back-to-back coded frames of
    // 97 bytes, CRC-16/ARC (sh_dsp::geoscan), in a 100 kS/s channel (2.6 samples per bit, the
    // receiver interpolates)
    let (fs, x) = iq("hors1_38k4.wav");
    let mut d = FskIqDecoder::build(fs, 38_400.0, G3ruhDecoder::hors38k4);
    for c in x.chunks(4096) {
        d.process_iq(c);
    }
    d.process_iq(&vec![Complex32::new(0.0, 0.0); (0.05 * fs) as usize]);
    assert!(d.frames.len() >= 6, "{} frames in {} bursts, {} bad", d.frames.len(), d.bursts, d.dec.bad_crc);
    for f in &d.frames {
        assert_eq!(f.data.len(), 97);
        // header 0x02 0x11 (several sub-packets: 0x04 / 0x06 ...), then 0x72 0x2F 0x54 0x72
        assert_eq!(&f.data[5..9], &[0x72, 0x2f, 0x54, 0x72]);
    }
    assert!((-10_000.0..-7_000.0).contains(&d.offset_hz()), "{}", d.offset_hz());
}

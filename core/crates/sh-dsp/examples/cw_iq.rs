//! Decode a CW beacon from a SatHunterSDR IQ recording (2 x 16-bit WAV): the channel at the VFO
//! (OFFSET_HZ from the recording's centre), +-SPAN_HZ searched for the carrier (default 6 kHz),
//! decoded on the complex baseband (sh_dsp::cw::decode_iq: no zero-beat folding).
//!     cargo run --release -p sh-dsp --example cw_iq -- rec.wav OFFSET_HZ [SPAN_HZ]
//! TONE_CSV=file writes the tracked carrier (time s, Hz from the VFO).
use sh_dsp::Complex32;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let off: f64 = a[2].parse().unwrap();
    let span: f64 = a.get(3).map(|s| s.parse().unwrap()).unwrap_or(6000.0);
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
    let mut ch = sh_dsp::channel::Channel::new(fs as f64, off, 2.0 * span + 1000.0, 2.0 * span + 1000.0);
    let (mut tmp, mut out, mut iq) = (Vec::new(), Vec::new(), Vec::new());
    for blk in data.chunks(4 * 16384) {
        let x: Vec<Complex32> = blk
            .chunks_exact(4)
            .map(|c| Complex32::new(i16::from_le_bytes([c[0], c[1]]) as f32, i16::from_le_bytes([c[2], c[3]]) as f32) / 32768.0)
            .collect();
        out.clear();
        ch.process(&x, &mut tmp, &mut out);
        iq.extend_from_slice(&out);
    }
    let r = sh_dsp::cw::decode_iq(&iq, ch.rate(), span);
    println!("text      : {}", r.text);
    println!("speed     : {:.1} WPM (dot {:.0} ms)", r.wpm, r.dot_ms);
    println!("signal    : {:.1} dB over the noise, C/N0 {:.1} dB-Hz", r.snr_db, r.cn0_dbhz);
    if let (Some(a), Some(b)) = (r.tone.first(), r.tone.last()) {
        println!("carrier   : {:+.1} Hz at {:.1} s -> {:+.1} Hz at {:.1} s, drift {:+.2} Hz/s", a.1, a.0, b.1, b.0, r.drift_hz_s);
    }
    if let Ok(p) = std::env::var("TONE_CSV") {
        let s: String = r.tone.iter().map(|(t, f)| format!("{t:.3},{f:.1}\n")).collect();
        std::fs::write(p, s).unwrap();
    }
}

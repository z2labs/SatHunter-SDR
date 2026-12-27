//! Sequence-detected G3RUH frames in an IQ WAV (2 x int16):
//!   g3seq_iq FILE.wav OFFSET_HZ [BAUD]
//! OFFSET_HZ: the signal's place in the recording. Prints the frames, then "frames N".
use sh_dsp::{g3seq, Complex32};
use std::collections::VecDeque;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let b = std::fs::read(&a[1]).expect("file");
    let (off, baud) = (a[2].parse::<f64>().unwrap(), a.get(3).map_or(9600.0, |v| v.parse().unwrap()));
    let rate = u32::from_le_bytes(b[24..28].try_into().unwrap()) as f64;
    let n = u32::from_le_bytes(b[40..44].try_into().unwrap()) as usize;
    let data = &b[44..b.len().min(44 + n)];
    // to about 48 kS/s: moving average twice, good enough next to a 9k6 signal
    let d = ((rate / 48_000.0).round() as usize).max(1);
    let fs = rate / d as f64;
    let mut nco = sh_dsp::Nco::new(off, rate);
    let mut iq: Vec<Complex32> = data.chunks_exact(4).map(|s| Complex32::new(i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0, i16::from_le_bytes([s[2], s[3]]) as f32 / 32768.0)).collect();
    nco.mix(&mut iq);
    let iq: Vec<Complex32> = iq.windows(2 * d.max(2) - 1).step_by(d).map(|w| if d == 1 { w[0] } else { let m = w.len() / 2; w.iter().enumerate().map(|(k, v)| *v * (1.0 - (k as f32 - m as f32).abs() / (m + 1) as f32)).sum::<Complex32>() / (m + 1) as f32 }).collect();
    let mut cut = g3seq::Cutter::new(fs, baud).expect("rate");
    let mut seen: VecDeque<Vec<u8>> = VecDeque::new();
    let (mut frames, mut other, mut pieces) = (0, 0, 0);
    let t = std::time::Instant::now();
    for c in iq.chunks((fs * 0.02) as usize) {
        let Some(p) = cut.push(c) else { continue };
        pieces += g3seq::has_signal(&p) as usize;
        for f in g3seq::decode(&p) {
            if seen.contains(&f.data) {
                continue;
            }
            seen.push_back(f.data.clone());
            let hex: String = f.data.iter().map(|b| format!("{b:02x}")).collect();
            match &f.ax25 {
                Some(x) => { frames += 1; println!("{}", x.tnc2()) }
                None => { other += 1; println!("[{} B] {hex}", f.data.len()) }
            }
        }
    }
    eprintln!("{pieces} pieces with a signal, {:.0} ms each", t.elapsed().as_secs_f64() * 1000.0 / pieces.max(1) as f64);
    println!("frames {frames} other {other}");
}

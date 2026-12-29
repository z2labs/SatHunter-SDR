//! Every decoder on every channel of a wide recording: what is there besides the tuned satellite?
//!     band_scan rec.wav [STEP_HZ]
//! Output: `CHANNEL_HZ KIND SECOND AX25(0/1) HEX`, CHANNEL_HZ relative to the recording's centre,
//! frames without repaired bits only (Geoscan: also repaired ones that begin like a real packet). `tools/ml/band_test.py` compares them with the signal detectors.
use sh_dsp::Complex32;
use sh_dsp::bpsk::{BpskDecoder, BpskFraming};
use sh_dsp::channel::Channel;
use sh_dsp::fsk9600::{FskIqDecoder, G3ruhDecoder};
use sh_dsp::usp::{RATES, UspDecoder};

enum Dec {
    Burst(FskIqDecoder),
    Fm(G3ruhDecoder, Option<sh_dsp::g3seq::Cutter>, Complex32),
    Bpsk(BpskDecoder),
    Usp(UspDecoder),
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let step: f64 = a.get(2).map_or(10_000.0, |s| s.parse().unwrap());
    let b = std::fs::read(&a[1]).unwrap();
    let (mut i, mut fs, mut data) = (12usize, 0f64, &b[0..0]);
    while i + 8 <= b.len() {
        let n = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        if &b[i..i + 4] == b"fmt " {
            fs = u32::from_le_bytes(b[i + 12..i + 16].try_into().unwrap()) as f64;
        } else if &b[i..i + 4] == b"data" {
            data = &b[i + 8..(i + 8 + n).min(b.len())];
            break;
        }
        i += 8 + n + (n & 1);
    }
    let x: Vec<Complex32> = data.chunks_exact(4).map(|c| Complex32::new(i16::from_le_bytes([c[0], c[1]]) as f32, i16::from_le_bytes([c[2], c[3]]) as f32) / 32768.0).collect();
    let edge = (0.42 * fs / step).floor() as i64;
    let bpsk = |rate: f64, baud: f64, f: &str| Dec::Bpsk(BpskDecoder::new(rate, baud, BpskFraming::parse(f).unwrap()));
    let block = (0.1 * fs) as usize;
    for k in -edge..=edge {
        let off = k as f64 * step;
        // one cut for the narrow ones, a wider one for coded 9k6 BPSK
        let mut ch = Channel::new(fs, off, 25_000.0, 48_000.0);
        let mut wide = Channel::new(fs, off, 30_000.0, 76_800.0);
        let (r, rw) = (ch.rate(), wide.rate());
        let mut decs = vec![
            ("g3ruh", false, Dec::Fm(G3ruhDecoder::with_rate(r, 9600.0), sh_dsp::g3seq::Cutter::new(r, 9600.0), Complex32::new(1.0, 0.0))),
            ("geoscan", false, Dec::Burst(FskIqDecoder::build(r, 9600.0, G3ruhDecoder::geoscan))),
            ("ax100", false, Dec::Burst(FskIqDecoder::build(r, 9600.0, G3ruhDecoder::ax100_asm))),
            ("bpsk2k4", false, bpsk(r, 2400.0, "G3RUH")),
            ("asrtu", true, bpsk(rw, 9600.0, "ASRTU")),
            ("usp", false, Dec::Usp(UspDecoder::with_rates(r, &RATES))),
        ];
        let (mut t1, mut t2, mut n, mut w) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let quiet = vec![Complex32::new(0.0, 0.0); block];
        for (j, c) in x.chunks(block).chain(std::iter::once(&quiet[..])).enumerate() {
            n.clear();
            w.clear();
            ch.process(c, &mut t1, &mut n);
            wide.process(c, &mut t2, &mut w);
            let t = j as f64 * block as f64 / fs;
            for (name, is_wide, d) in decs.iter_mut() {
                let y = if *is_wide { &w } else { &n };
                let mut put = |ax: bool, d: &[u8]| println!("{off:.0} {name} {t:.1} {} {}", ax as u8, hex(d));
                match d {
                    Dec::Burst(d) => {
                        d.process_iq(y);
                        for f in d.frames.drain(..).filter(|f| if *name == "geoscan" { sh_dsp::geoscan_tm::plausible(&f.data) } else { f.fixed == 0 }) {
                            put(f.ax25.is_some(), &f.data);
                        }
                    }
                    Dec::Fm(d, cut, last) => {
                        let disc: Vec<f32> = y
                            .iter()
                            .map(|v| {
                                let a = (v * last.conj()).arg();
                                *last = *v;
                                a
                            })
                            .collect();
                        d.process(&disc);
                        let mut fr: Vec<_> = d.frames.drain(..).collect();
                        if let Some(p) = cut.as_mut().and_then(|c| c.push(y)) {
                            fr.extend(sh_dsp::g3seq::decode(&p));
                        }
                        for f in fr.iter().filter(|f| f.fixed == 0 && f.data.len() >= 16) {
                            put(f.ax25.is_some(), &f.data);
                        }
                    }
                    Dec::Bpsk(d) => {
                        d.process_iq(y);
                        for f in d.frames.drain(..) {
                            put(f.ax25.is_some(), &f.data);
                        }
                    }
                    Dec::Usp(d) => {
                        d.process_iq(y);
                        for f in d.frames.drain(..) {
                            put(false, &f.payload);
                        }
                    }
                }
            }
        }
    }
}

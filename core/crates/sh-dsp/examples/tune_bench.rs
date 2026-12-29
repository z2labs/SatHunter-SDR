//! Decodes a list of channel cuts, each with added noise, and prints what came out: the measuring
//! half of `tools/lab/evolve.py`. Decoder parameters come from SH_TUNE (feature `tune`).
//!     tune_bench JOBS
//! JOBS: a text file, one job a line: `ID FILE RATE N0 KIND BAUD DB,DB,.. SEED`
//! FILE: int16 I/Q pairs around the signal; N0: its noise power per Hz (int16 units); DB: how many
//! dB the noise is raised; KIND: ax100, geoscan, hors, g3ruh, bpsk (G3RUH framing), asrtu.
//! Output, a line per job and level: `ID DB CPU_S HASH HASH ..` (one hash per different frame)
use sh_dsp::fsk9600::{FskIqDecoder, G3ruhDecoder};
use sh_dsp::Complex32;
use std::collections::BTreeSet;
use std::hash::{Hash, Hasher};

struct Rng(u64);
impl Rng {
    fn u(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }
    fn gauss(&mut self) -> Complex32 {
        let (r, a) = ((-2.0 * self.u().ln()).sqrt(), 2.0 * std::f64::consts::PI * self.u());
        Complex32::new((r * a.cos()) as f32, (r * a.sin()) as f32)
    }
}

/// Frames of `x` with the app's receiver for this kind of signal
fn decode(kind: &str, x: &[Complex32], fs: f64, baud: f64) -> BTreeSet<Vec<u8>> {
    let mut got = BTreeSet::new();
    let (mut tmp, mut out) = (Vec::new(), Vec::new());
    let blocks = x.chunks(4096);
    match kind {
        "ax100" | "geoscan" | "hors" => {
            let mk: fn(f64, f64) -> G3ruhDecoder = match kind {
                "geoscan" => G3ruhDecoder::geoscan,
                "ax100" => G3ruhDecoder::ax100_asm,
                _ => G3ruhDecoder::hors38k4,
            };
            // as the app: a packet with repaired bits counts only when it begins like a real one
            let real = |f: &sh_dsp::fsk9600::RawFrame| kind != "geoscan" || f.fixed == 0 || sh_dsp::geoscan_tm::plausible(&f.data);
            let mut ch = sh_dsp::channel::Channel::new(fs, 0.0, FskIqDecoder::channel_bw(baud), 48_000.0);
            let mut d = FskIqDecoder::build(ch.rate(), baud, mk);
            for b in blocks {
                out.clear();
                ch.process(b, &mut tmp, &mut out);
                d.process_iq(&out);
                got.extend(d.frames.drain(..).filter(real).map(|f| f.data));
            }
            d.process_iq(&vec![Complex32::new(0.0, 0.0); (0.05 * ch.rate()) as usize]);
            got.extend(d.frames.drain(..).filter(real).map(|f| f.data));
        }
        "g3ruh" => {
            // the FM discriminator's decoder and the sequence detector beside it
            let mut ch = sh_dsp::channel::Channel::new(fs, 0.0, 25_000.0f64.max(2.6 * baud), 48_000.0);
            let mut d = G3ruhDecoder::with_rate(ch.rate(), baud);
            let mut cut = sh_dsp::g3seq::Cutter::new(ch.rate(), baud);
            let mut last = Complex32::new(1.0, 0.0);
            for b in blocks {
                out.clear();
                ch.process(b, &mut tmp, &mut out);
                let disc: Vec<f32> = out
                    .iter()
                    .map(|v| {
                        let a = (v * last.conj()).arg();
                        last = *v;
                        a
                    })
                    .collect();
                d.process(&disc);
                got.extend(d.frames.drain(..).filter(|f| f.data.len() >= 16).map(|f| f.data));
                if let Some(p) = cut.as_mut().and_then(|c| c.push(&out)) {
                    got.extend(sh_dsp::g3seq::decode(&p).into_iter().filter(|f| f.data.len() >= 16).map(|f| f.data));
                }
            }
        }
        _ => {
            use sh_dsp::bpsk::{BpskDecoder, BpskFraming};
            let mut ch = sh_dsp::channel::Channel::new(fs, 0.0, (2.0 * baud + 6_000.0).max(10_000.0), 8.0 * baud);
            let mut d = BpskDecoder::new(ch.rate(), baud, BpskFraming::parse(if kind == "asrtu" { "ASRTU" } else { "G3RUH" }).unwrap());
            for b in blocks {
                out.clear();
                ch.process(b, &mut tmp, &mut out);
                d.process_iq(&out);
                got.extend(d.frames.drain(..).map(|f| f.data));
            }
            d.flush();
            got.extend(d.frames.drain(..).map(|f| f.data));
        }
    }
    got
}

fn cpu() -> f64 {
    // utime + stime of this process (100 Hz ticks)
    let s = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let f: Vec<&str> = s.rsplit(')').next().unwrap_or("").split_whitespace().collect();
    f.get(11..13).map_or(0.0, |v| v.iter().filter_map(|x| x.parse::<f64>().ok()).sum::<f64>() / 100.0)
}

fn main() {
    let jobs = std::fs::read_to_string(std::env::args().nth(1).expect("JOBS")).expect("jobs file");
    for line in jobs.lines() {
        let a: Vec<&str> = line.split_whitespace().collect();
        let [id, file, rate, n0, kind, baud, levels, seed] = a[..] else { continue };
        let (rate, n0, baud, seed): (f64, f64, f64, u64) = (rate.parse().unwrap(), n0.parse().unwrap(), baud.parse().unwrap(), seed.parse().unwrap());
        let Ok(b) = std::fs::read(file) else { continue };
        let x: Vec<Complex32> = b.chunks_exact(4).map(|c| Complex32::new(i16::from_le_bytes([c[0], c[1]]) as f32, i16::from_le_bytes([c[2], c[3]]) as f32)).collect();
        for db in levels.split(',') {
            let d: f64 = db.parse().unwrap();
            let sigma = (n0 * rate * (10f64.powf(d / 10.0) - 1.0) / 2.0).max(0.0).sqrt() as f32;
            let mut rng = Rng(0x9e3779b97f4a7c15u64 ^ seed.wrapping_mul(0x2545f4914f6cdd1d) ^ (d * 10.0) as u64);
            let y: Vec<Complex32> = x.iter().map(|v| if sigma > 0.0 { (v + rng.gauss() * sigma) / 32768.0 } else { v / 32768.0 }).collect();
            let t = cpu();
            let got = decode(kind, &y, rate, baud);
            let h: Vec<String> = got
                .iter()
                .map(|f| {
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    f.hash(&mut h);
                    format!("{:016x}", h.finish())
                })
                .collect();
            println!("{id} {db} {:.2} {}", cpu() - t, h.join(" "));
        }
    }
}

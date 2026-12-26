//! Interference suppression on a SatHunterSDR IQ recording (2 x 16-bit WAV): noise blanker
//! and stationary-carrier notches, with an optional HUNITY / SMOG decode of the result.
//!
//!     cargo run --release --example rfi_iq -- rec.wav [options]
//!       --nb DB            noise blanker on, threshold DB over the average power
//!       --notch            automatic notches (channel BW around --vfo)
//!       --vfo HZ           channel centre, offset from the recording's centre (default 0)
//!       --bw HZ            channel bandwidth (default 31000)
//!       --survey           report every stationary carrier in the whole span
//!       --inject HZ:DBFS   add a stationary carrier at offset HZ, level DBFS (test)
//!       --smog             decode HUNITY / MRC-100 frames at --vfo
//!       --out FILE         write the cleaned IQ (2 x 16-bit WAV)
use sh_dsp::rfi::{BlankerConfig, CarrierNotcher, NoiseBlanker, NotchConfig, NotchZones};
use sh_dsp::smog::{SmogDecoder, Variant};
use sh_dsp::Complex32;
use std::io::Write;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let arg = |k: &str| a.iter().position(|x| x == k).and_then(|p| a.get(p + 1)).cloned();
    let has = |k: &str| a.iter().any(|x| x == k);
    let nb_db: Option<f32> = arg("--nb").map(|s| s.parse().unwrap());
    let vfo: f64 = arg("--vfo").map(|s| s.parse().unwrap()).unwrap_or(0.0);
    let bw: f64 = arg("--bw").map(|s| s.parse().unwrap()).unwrap_or(31_000.0);
    let inject: Option<(f64, f64)> = arg("--inject").map(|s| {
        let (f, d) = s.split_once(':').unwrap();
        (f.parse().unwrap(), d.parse().unwrap())
    });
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
    let rate = fs as f64;
    let center = 0.0; // offsets only: the recording's centre is 0 Hz here
    let mut nb = nb_db.map(|d| NoiseBlanker::new(rate, BlankerConfig { threshold_db: d, ..Default::default() }));
    let survey = has("--survey");
    let auto = has("--notch") || survey;
    let thr: f32 = arg("--thr").map(|s| s.parse().unwrap()).unwrap_or(15.0);
    let min_age: f64 = arg("--age").map(|s| s.parse().unwrap()).unwrap_or(3.0);
    let mut notch = CarrierNotcher::new(rate, NotchConfig { auto: has("--notch"), threshold_db: thr, min_age_s: min_age, ..Default::default() });
    let zones = if survey {
        NotchZones { region: (-0.45 * rate, 0.45 * rate), protect: (vfo - 0.35 * bw, vfo + 0.35 * bw), doppler_rate: 0.0 }
    } else {
        let p = (0.35 * bw).max(2_000.0);
        let m = (bw / 4.0).max(5_000.0);
        NotchZones { region: (vfo - bw / 2.0 - m, vfo + bw / 2.0 + m), protect: (vfo - p, vfo + p), doppler_rate: 0.0 }
    };
    // decoder chain as in smog_iq: mix to the VFO, low-pass 20 kHz, decimate to ~50 kS/s
    let dec = (rate / 50_000.0).round().max(1.0) as usize;
    let nt = 8 * dec + 1;
    let fc = 20_000.0 / rate;
    let h: Vec<f32> = (0..nt)
        .map(|k| {
            let t = k as f64 - (nt / 2) as f64;
            let s = if t == 0.0 { 2.0 * fc } else { (2.0 * std::f64::consts::PI * fc * t).sin() / (std::f64::consts::PI * t) };
            (s * (0.54 - 0.46 * (2.0 * std::f64::consts::PI * k as f64 / (nt - 1) as f64).cos())) as f32
        })
        .collect();
    let mut smog = has("--smog").then(|| SmogDecoder::new(rate / dec as f64, Variant::Mrc100));
    let mut hist = vec![Complex32::new(0.0, 0.0); nt];
    let (mut ph, dph) = (0.0f64, -2.0 * std::f64::consts::PI * vfo / rate);
    let mut out_iq = Vec::with_capacity(4096);
    let mut out_file = arg("--out").map(|p| {
        let mut f = std::io::BufWriter::new(std::fs::File::create(p).unwrap());
        let n = data.len() as u32;
        let mut h = Vec::new();
        h.extend_from_slice(b"RIFF");
        h.extend_from_slice(&(36 + n).to_le_bytes());
        h.extend_from_slice(b"WAVEfmt ");
        h.extend_from_slice(&16u32.to_le_bytes());
        h.extend_from_slice(&1u16.to_le_bytes());
        h.extend_from_slice(&2u16.to_le_bytes());
        h.extend_from_slice(&fs.to_le_bytes());
        h.extend_from_slice(&(fs * 4).to_le_bytes());
        h.extend_from_slice(&4u16.to_le_bytes());
        h.extend_from_slice(&16u16.to_le_bytes());
        h.extend_from_slice(b"data");
        h.extend_from_slice(&n.to_le_bytes());
        f.write_all(&h).unwrap();
        f
    });
    let mut frames = 0;
    let mut n = 0usize;
    let mut injph = 0.0f64;
    let block = 16384usize;
    // --shift K: start K samples later (decoder alignment)
    let mut drop_nb = if nb_db.is_some() { usize::MAX } else { 0 };
    let mut skip_in: usize = arg("--shift").map(|s| s.parse().unwrap()).unwrap_or(0);
    let mut blk: Vec<Complex32> = Vec::with_capacity(block);
    let mut max_notches = 0usize;
    let mut seen = Vec::<(f64, f32)>::new();
    let mut last_report = 0.0;
    for chunk in data.chunks(block * 4) {
        blk.clear();
        blk.extend(chunk.chunks_exact(4).map(|c| {
            Complex32::new(i16::from_le_bytes([c[0], c[1]]) as f32, i16::from_le_bytes([c[2], c[3]]) as f32) / 32768.0
        }));
        if skip_in > 0 {
            let k = skip_in.min(blk.len());
            blk.drain(..k);
            skip_in -= k;
        }
        if let Some((f, db)) = inject {
            // carrier level in dBFS
            let amp = 10f64.powf(db / 20.0) as f32;
            for v in blk.iter_mut() {
                injph = (injph + 2.0 * std::f64::consts::PI * f / rate) % (2.0 * std::f64::consts::PI);
                *v += Complex32::new(amp * injph.cos() as f32, amp * injph.sin() as f32);
            }
        }
        if let Some(nb) = nb.as_mut() {
            nb.process(&mut blk);
            // drop the blanker's delay so the decoder sees the same sample alignment as without
            if drop_nb == usize::MAX {
                drop_nb = nb.delay();
            }
        }
        if drop_nb > 0 && drop_nb != usize::MAX {
            let k = drop_nb.min(blk.len());
            blk.drain(..k);
            drop_nb -= k;
        }
        if auto || has("--notch") {
            notch.process(&mut blk, center, zones);
            max_notches = max_notches.max(notch.notches().len());
            let t = n as f64 / rate;
            if survey && t - last_report >= 1.0 {
                last_report = t;
                for c in notch.carriers().iter().filter(|c| notch.stationary(c)) {
                    match seen.iter_mut().find(|s| (s.0 - c.hz).abs() < 200.0) {
                        Some(s) => s.1 = s.1.max(c.db),
                        None => seen.push((c.hz, c.db)),
                    }
                }
            }
        }
        if let Some(f) = out_file.as_mut() {
            for v in &blk {
                f.write_all(&((v.re.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()).unwrap();
                f.write_all(&((v.im.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()).unwrap();
            }
        }
        if let Some(d) = smog.as_mut() {
            for &x in &blk {
                let m = x * Complex32::new(ph.cos() as f32, ph.sin() as f32);
                ph = (ph + dph) % (2.0 * std::f64::consts::PI);
                hist.rotate_left(1);
                hist[nt - 1] = m;
                n += 1;
                if n % dec == 0 {
                    out_iq.push(hist.iter().zip(&h).map(|(a, b)| a * b).sum());
                    if out_iq.len() >= 4096 {
                        d.process_iq(&out_iq);
                        out_iq.clear();
                        for f in d.frames.drain(..) {
                            frames += 1;
                            println!("t={:6.1}s frame {} bd {} bytes, {} bits corrected", n as f64 / rate, f.baud, f.data.len(), f.corrected);
                        }
                    }
                }
            }
        } else {
            n += blk.len();
        }
    }
    if let Some(nb) = nb.as_ref() {
        println!(
            "blanker: {} impulses, {} samples blanked ({:.4} %)",
            nb.events,
            nb.blanked,
            nb.blanked as f64 / nb.total.max(1) as f64 * 100.0
        );
    }
    if has("--notch") {
        println!("notches at the end: {:?} (most at once {max_notches})", notch.notches().iter().map(|x| (x.hz.round(), x.db.round())).collect::<Vec<_>>());
    }
    if has("--debug") {
        for c in notch.carriers() {
            println!("track {:+9.0} Hz db {:.1} age {:.1} drift {:.1} misses {}", c.hz, c.db, c.age(), c.drift(), c.misses);
        }
    }
    if survey {
        seen.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        for (hz, db) in &seen {
            println!("stationary carrier at {:+9.0} Hz, up to {:.1} dB over the floor", hz, db);
        }
    }
    if let Some(d) = smog.as_ref() {
        println!("frames {frames}; syncs per rate {:?}", d.syncs());
    }
}

//! Hors 1 telemetry from decoded frames (the output of the burst_iq example):
//!
//!     cargo run --release --example hors_telemetry -- testdata/hors1_frames.txt [START_UNIX]
use sh_dsp::hors::{utc, Block, HorsTelemetry, Item};

fn show(start: Option<f64>, t: f64, i: &Item) {
    let at = start.map(|s| format!(", received {}", utc((s + t).round() as i64))).unwrap_or_default();
    println!("t = {t:7.2} s{at}\n  {}", i.text().replace(" | ", "\n    ").replace(": sat", ":\n    sat"));
    if let Item::Block(b) = i {
        println!("    CRC-32 {}", if b.verified().is_some() { "ok" } else { "not checked (parts missing)" });
        dump(b);
    }
    println!();
}

fn dump(b: &Block) {
    for (k, row) in b.bytes.chunks(16).enumerate() {
        println!("    {:02x}: {}", 16 * k, row.iter().map(|x| x.map_or("..".into(), |x| format!("{x:02x}"))).collect::<Vec<_>>().join(" "));
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let start = a.get(2).map(|s| s.parse().expect("START_UNIX"));
    let mut h = HorsTelemetry::new();
    let mut last = 0.0;
    for l in std::fs::read_to_string(&a[1]).expect("frames file").lines() {
        let Some((head, hex)) = l.split_once(" 97 B: ") else { continue };
        last = head.split("t=").nth(1).and_then(|s| s.split('s').next()).and_then(|s| s.trim().parse().ok()).unwrap_or(last);
        let f: Vec<u8> = (0..hex.len() / 2).filter_map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).ok()).collect();
        for i in h.push(last, &f) {
            show(start, if let Item::Block(b) = &i { b.time } else { last }, &i);
        }
    }
    for i in h.flush() {
        show(start, if let Item::Block(b) = &i { b.time } else { last }, &i);
    }
}

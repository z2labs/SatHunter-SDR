//! Decode Mobitex-NX (TU Berlin satellites: TECHNOSAT, TUBIN, NANOFF, BEESAT-9) from raw IQ:
//! little-endian 16-bit I, Q, the carrier within about 3 kHz of the centre.
//!     cargo run --release --example mobitex_iq -- FILE RATE [OFFSET_HZ]
//! Bad blocks are printed as dots. NOISE=SECONDS instead of a file's signal: that much white
//! noise at RATE (FILE is ignored), to count false frames.
use sh_dsp::mobitex::{satellite, MobitexDecoder};
use sh_dsp::{Complex32, Nco};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 3 {
        eprintln!("usage: mobitex_iq FILE RATE [OFFSET_HZ]");
        std::process::exit(2);
    }
    let fs: f64 = a[2].parse().expect("RATE");
    let mut nco = Nco::new(a.get(3).map_or(0.0, |s| s.parse().expect("OFFSET_HZ")), fs);
    let mut d = MobitexDecoder::new(fs);
    let (mut acks, mut good, mut blocks) = (0, 0, 0);
    let mut show = |d: &mut MobitexDecoder| {
        for f in d.frames.drain(..) {
            let t = f.sample as f64 / fs;
            print!("t={t:8.3}s f={:+6.0} Hz {} ({}) ctl {:02x}{:02x} type {}", f.offset_hz, f.callsign, satellite(&f.callsign).unwrap_or("?"), f.control[0], f.control[1], f.message_type());
            if f.blocks.is_empty() {
                acks += 1;
                println!(" header only");
                continue;
            }
            good += f.blocks_ok();
            blocks += f.blocks.len();
            let e: u32 = f.blocks.iter().map(|b| b.bit_errors).sum();
            print!(" blocks {}/{} bit errors {e}", f.blocks_ok(), f.blocks.len());
            if let Some((id, v, n)) = f.transfer_header() {
                print!(" scid {id:03x} v{v} #{n}");
            }
            println!("\n  {}", f.hex());
        }
    };
    if let Ok(s) = std::env::var("NOISE") {
        let mut r = 0x1234_5678_9abc_def1u64;
        let mut u = || {
            r ^= r << 13;
            r ^= r >> 7;
            r ^= r << 17;
            ((r >> 11) as f32 + 0.5) / (1u64 << 53) as f32
        };
        let n = (s.parse::<f64>().expect("NOISE") * fs) as usize;
        for _ in 0..n.div_ceil(4096) {
            let x: Vec<Complex32> = (0..4096).map(|_| Complex32::from_polar((-2.0 * u().ln()).sqrt(), std::f32::consts::TAU * u())).collect();
            d.process(&x);
            show(&mut d);
        }
    } else {
        let b = std::fs::read(&a[1]).expect("FILE");
        for c in b.chunks(4 * 4096) {
            let mut x: Vec<Complex32> = c.chunks_exact(4).map(|s| Complex32::new(i16::from_le_bytes([s[0], s[1]]) as f32, i16::from_le_bytes([s[2], s[3]]) as f32)).collect();
            nco.mix(&mut x);
            d.process(&x);
            show(&mut d);
        }
    }
    eprintln!("{} frames ({acks} header only), {good} of {blocks} data blocks good; {} headers without anything good, {} sync matches", d.count, d.bad, d.syncs());
}

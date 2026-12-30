//! The app's whole-band receiver on recordings: `whole_band rec.wav ..`
//! Lines like band_scan's (`CHANNEL_HZ KIND SECOND AX25 HEX`), then a line `# file seconds cpu_s channel_s opened`.
use sh_dsp::Complex32;
use sh_dsp::wideband::WholeBand;

fn cpu() -> f64 {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let f: Vec<&str> = s.rsplit(')').next().unwrap_or("").split_whitespace().collect();
    f.get(11..13).map_or(0.0, |v| v.iter().filter_map(|x| x.parse::<f64>().ok()).sum::<f64>() / 100.0)
}

fn main() {
    for p in std::env::args().skip(1) {
        let b = std::fs::read(&p).unwrap();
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
        let mut w = WholeBand::new(fs);
        let t = cpu();
        let hex = |d: &[u8]| d.iter().map(|x| format!("{x:02x}")).collect::<String>();
        for c in x.chunks(16384) {
            for f in w.process(c, None) {
                println!("{:.0} {} {:.1} {} {}", f.offset_hz, f.kind, w.seconds(), f.ax25.is_some() as u8, hex(&f.data));
            }
        }
        for f in w.flush() {
            println!("{:.0} {} {:.1} {} {}", f.offset_hz, f.kind, w.seconds(), f.ax25.is_some() as u8, hex(&f.data));
        }
        println!("# {p} {:.1} {:.2} {:.1} {}", w.seconds(), cpu() - t, w.decoded_s, w.opened);
    }
}

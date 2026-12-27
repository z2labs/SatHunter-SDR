//! Geoscan-built satellites (St. Petersburg) and Hors 1 (Bauman MSTU, Moscow): two downlink
//! framings.
//!
//! - [`GeoscanDeframer`], 9k6 FSK: the "GEOSCAN" framing of gr-satellites (Daniel Estevez,
//!   GPL-3; satyaml GEOSCAN-EDELVEIS, Geoscan-1 .. -6, STRATOSAT-TK1, TUSUR-GO, VIZARD-ION,
//!   RTU-MIREA1, COLIBRI-S, HORIZON, InnoSat-3 / -16, 239Alferov): a TI CC1125 packet, sync
//!   word 0x930B51DE, a fixed frame of 66 or 74 bytes, PN9-whitened (x^9 + x^5 + 1, all ones
//!   at the start), CRC-16 (poly 0x8005, init 0xFFFF, not reflected) in the last two bytes.
//! - [`Hors38k4Deframer`], 38k4 FSK: Hors 1's fast downlink (NORAD 57188, SatNOGS "FSK 38400
//!   bd", no public description). Worked out on SatHunterSDR's recording of 2026-12-25 (20:08
//!   UTC+1, Budapest): 2-FSK at 38 400 bd (clock line at 38.40 kHz, +-10 kHz deviation), each
//!   frame a short 0101 preamble then a k = 7, r = 1/2 convolutional code with the CCSDS
//!   polynomials mirrored ([`ConvCode::Mirrored`]: 0x79 / 0x5B, no inversion) over: the CCSDS
//!   ASM 0x1ACFFC1D, 97 data bytes and a CRC-16/ARC (poly 0x8005 reflected, init 0, low byte
//!   first), the 99 bytes CCSDS-scrambled (x^8 + x^7 + x^5 + x^3 + 1). Frames come back to
//!   back in 0.15 - 0.25 s bursts; the data is a count and CAN messages with 0xAA filler, see
//!   [`crate::hors`].

use crate::ccsds::{pack, scrambler_sequence, ConvCode, SyncCollector, Viterbi, ASM};
use crate::fsk9600::RawFrame;
use std::collections::VecDeque;

/// CC1125 sync word of the 9k6 Geoscan framing
pub const GEOSCAN_SYNC: u32 = 0x930B_51DE;

/// The two frame sizes in gr-satellites (66: GEOSCAN-EDELVEIS, STRATOSAT-TK1; 74: the rest)
pub const GEOSCAN_SIZES: [usize; 2] = [66, 74];

/// Hors 1 38k4: data bytes per frame (without the CRC)
pub const HORS_DATA: usize = 97;

/// TI's PN9 whitening sequence (CC11xx / CC112x data whitening, x^9 + x^5 + 1, seed 0x1FF):
/// FF E1 1D 9A ED 85 33 24 ...
pub fn pn9_sequence(len: usize) -> Vec<u8> {
    let mut st: u16 = 0x1ff;
    (0..len)
        .map(|_| {
            let b = (st & 0xff) as u8;
            for _ in 0..8 {
                let bit = ((st >> 5) ^ st) & 1;
                st = (st >> 1) | (bit << 8);
            }
            b
        })
        .collect()
}

/// CRC-16 of the CC11xx radios: poly 0x8005, init 0xFFFF, MSB first, no final XOR
pub fn crc16_cc11xx(data: &[u8]) -> u16 {
    let mut c: u16 = 0xffff;
    for &b in data {
        c ^= (b as u16) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 { (c << 1) ^ 0x8005 } else { c << 1 };
        }
    }
    c
}

/// CRC-16/ARC: poly 0x8005 reflected (0xA001), init 0, no final XOR
pub fn crc16_arc(data: &[u8]) -> u16 {
    let mut c: u16 = 0;
    for &b in data {
        c ^= b as u16;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xa001 } else { c >> 1 };
        }
    }
    c
}

/// Keep a frame once (the same bytes again within the last few = a repeat from another
/// detector branch)
fn once(recent: &mut VecDeque<Vec<u8>>, data: &[u8]) -> bool {
    if recent.iter().any(|r| r == data) {
        return false;
    }
    recent.push_back(data.to_vec());
    if recent.len() > 16 {
        recent.pop_front();
    }
    true
}

/// 9k6 Geoscan (CC1125) framing on hard bits
pub struct GeoscanDeframer {
    /// one collector per frame size (a 66-byte frame's successor can start within the
    /// bytes a 74-byte collector would still be reading)
    sync: [SyncCollector; 2],
    pn: Vec<u8>,
    recent: VecDeque<Vec<u8>>,
    pub frames: VecDeque<RawFrame>,
    pub count: u64,
    pub bad: u64,
}

impl Default for GeoscanDeframer {
    fn default() -> Self {
        Self::new()
    }
}

impl GeoscanDeframer {
    pub fn new() -> Self {
        let max = GEOSCAN_SIZES[1];
        GeoscanDeframer {
            // gr-satellites allows 4 wrong bits in the sync word
            sync: GEOSCAN_SIZES.map(|n| SyncCollector::new(GEOSCAN_SYNC, 4, n * 8)),
            pn: pn9_sequence(max),
            recent: VecDeque::new(),
            frames: VecDeque::new(),
            count: 0,
            bad: 0,
        }
    }

    pub fn push_bit(&mut self, bit: u8) {
        for k in 0..2 {
            self.sync[k].push(bit);
            while let Some((_, bits, _)) = self.sync[k].found.pop_front() {
                let mut f = pack(&bits);
                for (d, s) in f.iter_mut().zip(&self.pn) {
                    *d ^= s;
                }
                // the CRC sits in the frame's last two bytes (big-endian)
                let n = f.len();
                let got = (f[n - 2] as u16) << 8 | f[n - 1] as u16;
                if crc16_cc11xx(&f[..n - 2]) != got {
                    // counted once per frame: by the collector of the larger size
                    if k == 1 {
                        self.bad += 1;
                    }
                    continue;
                }
                f.truncate(n - 2);
                if once(&mut self.recent, &f) {
                    self.count += 1;
                    self.frames.push_back(RawFrame { data: f, ax25: None, fixed: 0 });
                    while self.frames.len() > 100 {
                        self.frames.pop_front();
                    }
                }
            }
        }
    }

    /// Line bits of one frame (tests, simulators): 0x55 preamble, sync word, whitened frame
    /// of `size` bytes with the CRC
    pub fn encode(data: &[u8], size: usize) -> Vec<u8> {
        assert_eq!(data.len() + 2, size);
        let mut f = data.to_vec();
        let c = crc16_cc11xx(data);
        f.push((c >> 8) as u8);
        f.push(c as u8);
        for (d, s) in f.iter_mut().zip(pn9_sequence(size)) {
            *d ^= s;
        }
        let mut bits = Vec::new();
        for _ in 0..4 {
            bits.extend([0, 1, 0, 1, 0, 1, 0, 1]);
        }
        for i in (0..32).rev() {
            bits.push(((GEOSCAN_SYNC >> i) & 1) as u8);
        }
        for b in f {
            bits.extend((0..8).rev().map(|i| (b >> i) & 1));
        }
        bits
    }
}

/// Geoscan packets in a burst of channel IQ, with the sequence detector (`gfsk`)
pub fn detect_9k6(x: &[crate::Complex32], fs: f64, baud: f64, hint: f64, max_hz: f64) -> Vec<crate::gfsk::Found> {
    let white = pn9_sequence(GEOSCAN_SIZES[1]);
    crate::gfsk::decode(x, fs, baud, hint, max_hz, &crate::gfsk::Packet { sync: GEOSCAN_SYNC, sizes: &GEOSCAN_SIZES, white: &white, crc: crc16_cc11xx })
}

struct Branch {
    vit: Viterbi,
    sync: SyncCollector,
}

/// Hors 1 38k4: soft symbols in (positive = 1, any scale), two Viterbi decoders (one per
/// symbol-pair alignment), ASM, CCSDS descrambler, CRC-16/ARC
pub struct Hors38k4Deframer {
    br: [Branch; 2],
    started: bool,
    seq: Vec<u8>,
    recent: VecDeque<Vec<u8>>,
    pub frames: VecDeque<RawFrame>,
    pub count: u64,
    pub bad: u64,
}

impl Default for Hors38k4Deframer {
    fn default() -> Self {
        Self::new()
    }
}

impl Hors38k4Deframer {
    pub fn new() -> Self {
        let mk = || Branch { vit: Viterbi::new(ConvCode::Mirrored), sync: SyncCollector::new(ASM, 4, (HORS_DATA + 2) * 8) };
        Hors38k4Deframer {
            br: [mk(), mk()],
            started: false,
            seq: scrambler_sequence(HORS_DATA + 2),
            recent: VecDeque::new(),
            frames: VecDeque::new(),
            count: 0,
            bad: 0,
        }
    }

    pub fn push(&mut self, syms: &[f32]) {
        if syms.is_empty() {
            return;
        }
        if !self.started {
            self.br[1].vit.push(&[0.0]);
            self.started = true;
        }
        for b in 0..2 {
            self.br[b].vit.push(syms);
            self.run(b);
        }
    }

    pub fn flush(&mut self) {
        for b in 0..2 {
            self.br[b].vit.flush();
            self.run(b);
        }
    }

    fn run(&mut self, b: usize) {
        let bits = std::mem::take(&mut self.br[b].vit.out);
        let mut blocks = Vec::new();
        for v in bits {
            let br = &mut self.br[b];
            br.sync.push(v);
            while let Some(f) = br.sync.found.pop_front() {
                blocks.push(f);
            }
        }
        for (_, bits, _) in blocks {
            let mut f = pack(&bits);
            for (d, s) in f.iter_mut().zip(&self.seq) {
                *d ^= s;
            }
            let got = f[HORS_DATA] as u16 | (f[HORS_DATA + 1] as u16) << 8;
            if crc16_arc(&f[..HORS_DATA]) != got {
                self.bad += 1;
                continue;
            }
            f.truncate(HORS_DATA);
            if once(&mut self.recent, &f) {
                self.count += 1;
                self.frames.push_back(RawFrame { data: f, ax25: None, fixed: 0 });
                while self.frames.len() > 100 {
                    self.frames.pop_front();
                }
            }
        }
    }

    /// Channel bits of one frame (tests, simulators): preamble, then the coded ASM, data,
    /// CRC and 6 zero tail bits
    pub fn encode(data: &[u8]) -> Vec<u8> {
        assert_eq!(data.len(), HORS_DATA);
        let mut f = data.to_vec();
        let c = crc16_arc(data);
        f.push(c as u8);
        f.push((c >> 8) as u8);
        for (d, s) in f.iter_mut().zip(scrambler_sequence(HORS_DATA + 2)) {
            *d ^= s;
        }
        let mut info: Vec<u8> = (0..32).rev().map(|i| ((ASM >> i) & 1) as u8).collect();
        for b in f {
            info.extend((0..8).rev().map(|i| (b >> i) & 1));
        }
        info.extend([0u8; 6]);
        let mut bits: Vec<u8> = (0..32).map(|i| (i % 2) as u8).collect();
        bits.extend(ConvCode::Mirrored.encode(&info));
        bits
    }
}

/// The satellite uses the Geoscan 9k6 framing (gr-satellites' satyaml list, by NORAD id)
pub fn is_geoscan_9k6(norad: u64) -> bool {
    matches!(
        norad,
        53385 // GEOSCAN-EDELVEIS
            | 57167 // STRATOSAT-TK1
            | 57188 // Hors 1 (its 9k6 mode, SatNOGS "Mode U - FSK 9K6")
            | 61746 // COLIBRI-S
            | 61749 // VIZARD-ION
            | 61757 // HORIZON
            | 61782 // TUSUR-GO
            | 61785 // RTU-MIREA1
            | 64878 // InnoSat16
            | 64879 // Geoscan-6
            | 64880 // Geoscan-1
            | 64881 // 239Alferov
            | 64890 // Geoscan-2
            | 64891 // Geoscan-5
            | 64892 // Geoscan-4
            | 64893 // Geoscan-3
            | 64894 // InnoSat3
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pn9_and_crcs() {
        assert_eq!(pn9_sequence(8), [0xff, 0xe1, 0x1d, 0x9a, 0xed, 0x85, 0x33, 0x24]);
        // check values of the catalogue: CRC-16/ARC and CRC-16/CMS (= the CC11xx CRC)
        assert_eq!(crc16_arc(b"123456789"), 0xbb3d);
        assert_eq!(crc16_cc11xx(b"123456789"), 0xaee7);
    }

    /// Geoscan cubesats send up to 3 s at a time, 39 packets: all of them count, not only those of
    /// the first half second
    #[test]
    fn long_transmissions_are_decoded_to_the_end() {
        use crate::Complex32;
        let (fs, baud, n) = (50_000.0, 9600.0, 36usize);
        let data: Vec<Vec<u8>> = (0..n).map(|k| (0..64).map(|j| (j * 7 + k * 31) as u8).collect()).collect();
        let bits: Vec<u8> = data.iter().flat_map(|d| GeoscanDeframer::encode(d, 66)).collect();
        // noise, xorshift: 9 dB below the signal in the channel
        let mut seed = 1u64;
        let mut noise = || {
            let mut s = 0.0f32;
            for _ in 0..12 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                s += (seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5;
            }
            s * 0.25
        };
        let mut d = crate::fsk9600::FskIqDecoder::build(fs, baud, crate::fsk9600::G3ruhDecoder::geoscan);
        let quiet = (0.5 * fs) as usize;
        let len = (bits.len() as f64 * fs / baud) as usize;
        let mut ph = 0.0f64;
        let x: Vec<Complex32> = (0..2 * quiet + len)
            .map(|i| {
                let s = if i >= quiet && i < quiet + len {
                    let b = bits[(((i - quiet) as f64 * baud / fs) as usize).min(bits.len() - 1)];
                    ph += 2.0 * std::f64::consts::PI * (500.0 + if b == 1 { 2400.0 } else { -2400.0 }) / fs;
                    Complex32::new(ph.cos() as f32, ph.sin() as f32)
                } else {
                    Complex32::new(0.0, 0.0)
                };
                s + Complex32::new(noise(), noise())
            })
            .collect();
        for c in x.chunks(2048) {
            d.process_iq(c);
        }
        let got = data.iter().filter(|f| d.frames.iter().any(|g| g.data.starts_with(f))).count();
        assert!(got >= n - 1, "{got} of {n}");
        assert!(d.frames.len() <= n + 1, "each once: {}", d.frames.len());
    }

    #[test]
    fn geoscan_frames_both_sizes() {
        let mut d = GeoscanDeframer::new();
        let mut want = Vec::new();
        for (k, size) in [66usize, 74, 74, 66].into_iter().enumerate() {
            let data: Vec<u8> = (0..size - 2).map(|i| (i * 7 + k * 13) as u8).collect();
            let mut bits = GeoscanDeframer::encode(&data, size);
            // a wrong bit in the sync word, noise between frames
            bits[34] ^= 1;
            bits.extend((0..50).map(|i| ((i * 5 + 1) % 3 == 0) as u8));
            for b in bits {
                d.push_bit(b);
            }
            want.push(data);
        }
        let got: Vec<Vec<u8>> = d.frames.iter().map(|f| f.data.clone()).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn hors_frames_soft() {
        let mut d = Hors38k4Deframer::new();
        let mut want = Vec::new();
        let mut s = 7u32;
        for k in 0..3u8 {
            let mut data = vec![0xaa; HORS_DATA];
            data[..6].copy_from_slice(&[0x02, 0x11, 0x3f, k, 0x72, 0x2f]);
            let bits = Hors38k4Deframer::encode(&data);
            // soft symbols with noise and a few wrong ones
            let syms: Vec<f32> = bits
                .iter()
                .map(|&b| {
                    s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    let n = ((s >> 16) & 0x7fff) as f32 / 32768.0 - 0.5;
                    (if b == 1 { 1.0 } else { -1.0 }) + 1.2 * n
                })
                .collect();
            d.push(&syms);
            want.push(data);
        }
        d.push(&[0.0; 400]);
        d.flush();
        let got: Vec<Vec<u8>> = d.frames.iter().map(|f| f.data.clone()).collect();
        assert_eq!(got, want);
    }
}

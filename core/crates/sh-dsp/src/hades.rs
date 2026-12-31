//! AMSAT-EA HADES-SA (SpinnyONE, SO-127): the "GENESIS FSK" downlink with a size field.
//!
//! On air (AMSAT-EA "HADES-SA / SpinnyONE Transmissions Description" and the decoder source
//! github.com/AMSAT-EA/HADES-SA_SpinnyONE, CC BY 4.0; checked against a recording):
//! 2-FSK, the lower tone is a 1. 200 bd with the tones 1125 Hz apart or 800 bd with 1600 Hz; the
//! satellite is switched between the two from month to month. Bytes go MSB first:
//!   training (alternating bits) | 0xBF35 | size | type << 4 | address | data ...
//! `size` counts from the type byte to the end; the address is 3. By type:
//!   - telemetry (1-5, 8, 9, 12, 14, 15): the last two bytes are a CRC-16 CCITT-FALSE, big-endian,
//!     from the type byte on, over the scrambled bytes. The data (neither the type byte nor the
//!     CRC) goes through a self-synchronising scrambler, x^17 + x^12 + 1, which leaves out the
//!     lowest bit of every byte (a slip in AMSAT-EA's code, and so part of the format).
//!   - 10, picture: an SSDV packet, 0x55 0x66, where the sync word, the size and the type byte take
//!     the place of the four call sign bytes. Not scrambled. It carries SSDV's own checks, CRC-32
//!     and Reed-Solomon (255,223) from the 0x66 on. On the air (December 2026) they cover the bytes
//!     as sent; in AMSAT-EA's published packet they were made while the call sign was still zero.
//!     Both are taken.
//!   - 11, CODEC2 700C voice: a frame number and 280 bits (ten voice frames, 0.4 s) XORed with a
//!     fixed table. There is NO checksum. The frames of a message follow each other without a gap,
//!     so one is taken only if the header right before or right after it fits, number included;
//!     its contents may still have wrong bits.
//! Type 13 (PN9 link test, no checksum, always the same bytes) is left out.
//!
//! HADES-R, UNNE-1, MARIA-G and HADES-ICM have no size field and other lengths: not handled here.
//!
//! Receiver: decimation to about 12 kS/s -> per bit rate a one-bit spectrum every quarter bit ->
//! for each carrier offset in +-3.5 kHz the stronger tone is the bit -> search for the 32 header
//! bits -> time and offset refined on the header -> the frame is demodulated again from the stored
//! samples, following time and offset -> check. The tones are detected without their phase, which
//! costs little at these wide shifts (h = 5.6 and 2).

use std::sync::Arc;

use rustfft::{Fft, FftPlanner};

use crate::Complex32;
use crate::ccsds::{rs_decode_erasures, rs_encode};

/// Sync word
pub const SYNC: u16 = 0xBF35;
/// The satellite's address (low half of the type byte)
pub const ADDRESS: u8 = 3;

/// (bit rate, distance of the two tones in Hz)
pub const MODES: [(f64, f64); 2] = [(200.0, 1125.0), (800.0, 1600.0)];

/// Offsets searched, +- Hz
const RANGE: f64 = 3500.0;
/// Header steps per bit
const OS: usize = 4;
/// Length of the voice frame's bits (from its sync word)
const VOICE_BITS: usize = 320;

/// (type, size field) of the frames taken
const TYPES: [(u8, u8); 12] = [(1, 31), (2, 17), (3, 41), (4, 35), (5, 27), (8, 31), (9, 123), (10, 251), (11, 37), (12, 64), (14, 38), (15, 73)];

/// XORed onto the 35 bytes of a voice frame (AMSAT-EA decoder source)
const VOICE_XOR: [u8; 35] = [
    0xed, 0x15, 0xd5, 0x3b, 0x34, 0x70, 0xe0, 0xfd, 0xed, 0x83, 0x90, 0xdb, 0xaa, 0x2e, 0x25, 0xd6, 0x5e, 0x81, 0x41, 0x86, 0xbd, 0x67, 0x79, 0x5d, 0x70, 0xa1,
    0x13, 0xce, 0x50, 0x0c, 0x19, 0xca, 0xfb, 0x44, 0x0d,
];

/// What an SSDV packet's checks see in place of the call sign
const SSDV_CALL: [[u8; 4]; 2] = [[0xBF, 0x35, 251, 0xA0 | ADDRESS], [0; 4]];

/// CRC-32 of an SSDV packet, without its first byte (0x55)
fn ssdv_crc_ok(p: &[u8]) -> bool {
    crc32(&p[..219]).to_be_bytes() == p[219..223]
}

fn header(t: (u8, u8)) -> u32 {
    (SYNC as u32) << 16 | (t.1 as u32) << 8 | (t.0 << 4 | ADDRESS) as u32
}

/// Header bit errors allowed: the voice needs a neighbour too, the picture has the strongest check
fn header_errors(kind: u8) -> u32 {
    match kind {
        10 | 11 => 3,
        _ => 2,
    }
}

pub fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0xFFFF, |crc, &b| {
        (0..8).fold(crc ^ (b as u16) << 8, |c, _| if c & 0x8000 != 0 { c << 1 ^ 0x1021 } else { c << 1 })
    })
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |crc, &b| (0..8).fold(crc ^ b as u32, |c, _| if c & 1 != 0 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 }))
}

/// The scrambler on `frame` (type byte ... CRC): `on` scrambles, otherwise descrambles
fn scramble(frame: &mut [u8], on: bool) {
    let mut s: u32 = 1 << 16; // 0x2C350000 cut to the 17 bits in use
    let n = frame.len();
    for b in &mut frame[1..n - 2] {
        for k in (1..8).rev() {
            let i = (*b >> k & 1) as u32;
            let o = (i ^ s >> 16 ^ s >> 11) & 1;
            *b = *b & !(1 << k) | (o as u8) << k;
            s = s << 1 | if on { o } else { i };
        }
    }
}

/// Which check a frame passed
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Crc16,
    /// SSDV's Reed-Solomon code (bytes corrected) and its CRC-32
    Rs(usize),
    /// Voice: no checksum, only the header and its neighbour's
    Sequence,
}

/// One decoded frame
#[derive(Debug, Clone)]
pub struct HadesFrame {
    pub kind: u8,
    pub baud: f64,
    /// From the type byte on, `size` bytes, descrambled; the CRC as received. As AMSAT-EA's
    /// "bytes" decoder and UZ7HO's modem have it (a voice frame keeps its XOR table there too).
    pub data: Vec<u8>,
    pub check: Check,
    /// Start of the sync word, seconds from the first sample
    pub time_s: f64,
    /// Middle of the two tones, Hz
    pub offset_hz: f64,
}

impl HadesFrame {
    /// The whole 256-byte SSDV packet of a picture frame, for an SSDV decoder: with the call sign
    /// bytes its checks were made for
    pub fn ssdv(&self) -> Option<Vec<u8>> {
        let packet = |c: &[u8; 4]| [&[0x55, 0x66], &c[..], &self.data[1..]].concat();
        (self.kind == 10).then(|| SSDV_CALL.iter().map(packet).find(|p| ssdv_crc_ok(&p[1..])).unwrap_or_else(|| packet(&SSDV_CALL[0])))
    }

    /// Ten CODEC2 700C frames of a voice frame, each 28 bits and 4 zero bits (what c2dec reads)
    pub fn codec2(&self) -> Option<[u8; 40]> {
        if self.kind != 11 {
            return None;
        }
        let bit = |i: usize| (self.data[2 + i / 8] ^ VOICE_XOR[i / 8]) >> (7 - i % 8) & 1;
        let mut out = [0u8; 40];
        for i in 0..280 {
            let o = i / 28 * 32 + i % 28;
            out[o / 8] |= bit(i) << (7 - o % 8);
        }
        Some(out)
    }

    /// The values in the frame, name and text
    pub fn values(&self) -> Vec<(String, String)> {
        values(&self.data)
    }
}

fn c_half(b: u8) -> String {
    if b == 255 { "-".into() } else { format!("{:.1} C", b as f32 / 2.0 - 40.0) }
}

/// Telemetry values of a descrambled frame (type byte first), after AMSAT-EA's decoder source
pub fn values(d: &[u8]) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = Vec::new();
    let kind = d.first().map_or(0, |b| b >> 4);
    if !TYPES.iter().any(|t| t.0 == kind && t.1 as usize == d.len()) {
        return v;
    }
    let mut p = |k: &str, s: String| v.push((k.to_string(), s));
    let u16l = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]);
    let i16l = |i: usize| i16::from_le_bytes([d[i], d[i + 1]]);
    let u16b = |i: usize| u16::from_be_bytes([d[i], d[i + 1]]);
    let u32l = |i: usize| u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
    let u32b = |i: usize| u32::from_be_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
    let clock = |s: u32| format!("{s} s ({} d {:02}:{:02}:{:02})", s / 86400, s % 86400 / 3600, s % 3600 / 60, s % 60);
    let adc = |x: u16| format!("{} mV", x as u32 * 1400 / 1000);
    let vcpu = |x: u16| if x == 0 { "-".to_string() } else { format!("{} mV", 1210 * 4096 / x as u32) };
    let s12 = |x: u16| if x & 0x800 != 0 { (x | 0xF000) as i16 } else { x as i16 };
    match kind {
        1 => {
            p("sclock", clock(u32l(1)));
            for (k, n) in ["spa", "spb", "spc", "spd"].iter().enumerate() {
                p(n, format!("{} mW", (d[5 + k] as u32) << 1));
            }
            p("spi", format!("{} mW", (u16l(9) as u32) << 1));
            let w: Vec<u16> = (0..8).map(|k| u16l(11 + 2 * k)).collect();
            p("vbus1", adc(w[0] >> 4));
            p("vbus2", format!("{} mV", (w[2] & 0xFFF) * 4));
            p("vbus3", format!("{} mV", (w[3] >> 4) * 4));
            p("vbat1", adc((w[0] & 15) << 8 | w[1] >> 8));
            p("vbat2", format!("{} mV", ((w[3] & 15) << 8 | w[4] >> 8) * 4));
            p("vcpu", vcpu((w[1] & 0xFF) << 4 | w[2] >> 12));
            p("ibat", format!("{} mA", s12(w[4] << 8 | w[5] >> 8)));
            // the sensor is mounted the other way round; AMSAT-EA turns the sign of negative values only
            p("icpu", format!("{} mA", s12((w[5] & 0xFF) << 4 | w[6] >> 12).abs()));
            p("ipl", format!("{} mA", s12(w[6] & 0xFFF)));
            for (k, n) in ["peaksignal", "modasignal", "lastcmdsignal", "lastcmdnoise"].iter().enumerate() {
                p(n, format!("{} dB", d[25 + k]));
            }
        }
        2 | 5 => {
            p("sclock", clock(u32l(1)));
            const T: [&str; 10] = ["tpa", "tpb", "tpc", "tpd", "tpe", "teps", "ttx", "ttx2", "trx", "tcpu"];
            for (k, n) in T.iter().enumerate() {
                if kind == 2 {
                    p(n, c_half(d[5 + k]));
                } else {
                    p(n, format!("{} ... {}", c_half(d[5 + k]), c_half(d[15 + k])));
                }
            }
        }
        3 => {
            p("sclock", clock(u32l(1)));
            p("uptime", clock(u32l(5)));
            p("nrun", u16l(9).to_string());
            for (i, n) in [(11, "npayload"), (12, "nwire"), (13, "ntransponder")] {
                p(n, d[i].to_string());
            }
            p("payload fails", (d[14] >> 4).to_string());
            const R: [&str; 8] = ["unknown", "low power", "window watchdog", "independent watchdog", "software", "power on", "external pin", "brownout"];
            p("last reset", R.get((d[14] & 15) as usize).unwrap_or(&"?").to_string());
            p("battery state", (d[15] >> 4).to_string());
            p("transponder mode", (d[15] & 15).to_string());
            p("subsystems", format!("{:#04x}", d[16]));
            const N: [&str; 5] = ["tasks not executed", "antenna (0 = deployed)", "eeprom errors", "failed task", "niot"];
            for (k, n) in N.iter().enumerate() {
                p(n, d[17 + k].to_string());
            }
            p("strfwd", format!("{} {} {} {}", d[22], u16l(23), u16l(25), d[27]));
            const P: [&str; 8] = ["rx", "telemetry", "transponder", "ptt high power", "ptt low power", "ple", "bwe", "vbat > vbus"];
            for (k, n) in P.iter().enumerate() {
                p(n, format!("{} %", d[28 + k]));
            }
            for (k, n) in ["payload frames", "payload params", "payload image"].iter().enumerate() {
                p(n, d[36 + k].to_string());
            }
        }
        4 => {
            p("sclock", clock(u32l(1)));
            for (o, m) in [(5, "min"), (16, "max")] {
                let (a, b) = (u16l(o), u16l(o + 2));
                p(&format!("{m} vbus1"), adc(a >> 4));
                p(&format!("{m} vbat1"), adc((a & 15) << 8 | b >> 8));
                p(&format!("{m} vcpu"), vcpu((b & 0xFF) << 4 | (d[o + 4] >> 4) as u16));
                for (k, n) in ["vbus2", "vbus3", "vbat2"].iter().enumerate() {
                    p(&format!("{m} {n}"), format!("{} mV", d[o + 5 + k] as u32 * 64));
                }
                let sign = if m == "min" { -1 } else { 1 };
                p(&format!("{m} ibat"), format!("{} mA", d[o + 8] as i32 * sign));
                p(&format!("{m} icpu"), format!("{} mA", d[o + 9] as i8));
                p(&format!("{m} ipl"), format!("{} mA", (d[o + 10] as u32) << if m == "min" { 0 } else { 2 }));
            }
            const I: [&str; 3] = ["tx off", "tx low power", "tx high power"];
            for (k, n) in I.iter().enumerate() {
                p(&format!("ibat {n}"), format!("charging {} mA, discharging {} mA", d[27 + 2 * k], d[28 + 2 * k]));
            }
        }
        8 => {
            for (k, n) in ["Voc", "deltaV"].iter().enumerate() {
                p(n, format!("{} mV", u16l(1 + 2 * k)));
            }
            p("burn current", format!("{} mA, peak {} mA", u16l(5), u16l(7)));
            p("Rbat", format!("{} mohm", u16l(9)));
            p("burn time", format!("{} s", u16l(21)));
            p("switch before/after/now", format!("{}/{}/{}", d[23], d[24], d[25]));
        }
        9 => {
            for n in 0..10 {
                let w: Vec<i16> = (0..6).map(|k| i16l(1 + 12 * n + 2 * k)).collect();
                p(&format!("ina{n}"), format!("{} mV {} mA {} mW, peak {} mV {} mA {} mW", w[0], w[1], w[2], w[3], w[4], w[5]));
            }
        }
        10 => {
            p("image", d[1].to_string());
            p("packet", u16b(2).to_string());
            p("size", format!("{} x {}", d[4] as u32 * 16, d[5] as u32 * 16));
            p("flags", format!("{:#04x}", d[6]));
            p("last packet", if d[6] & 4 != 0 { "yes" } else { "no" }.to_string());
            p("mcu", format!("{} (offset {})", u16b(8), d[7]));
        }
        11 => p("voice frame", d[1].to_string()),
        12 => {
            // big-endian, unlike the others
            p("utc", format!("{} s", u32b(1)));
            p("adr", u16b(5).to_string());
            p("uplink", u32b(7).to_string());
            p("downlink", u32b(11).to_string());
            p("tle epoch", format!("{} s", u32b(15)));
            const E: [&str; 9] = ["xndt2o", "xndd6o", "bstar", "xincl", "xnodeo", "eo", "omegao", "xmo", "xno"];
            for (k, n) in E.iter().enumerate() {
                p(n, f32::from_bits(u32b(19 + 4 * k)).to_string());
            }
            p("lat", format!("{} deg", u16b(55) as i16));
            p("lon", format!("{} deg", u16b(57) as i16));
            p("alt", format!("{} km", u16b(59)));
        }
        14 => {
            p("sclock", clock(u32l(1)));
            const S: [&str; 6] = ["signal peak dB", "noise dB", "vbat1 mV", "tcpu", "tpb", "mean of tpa-tpd"];
            p("variable", S.get(d[5] as usize).unwrap_or(&"?").to_string());
            let s: Vec<String> = d[6..36]
                .iter()
                .map(|&b| match d[5] {
                    2 => (b as u32 * 16 * 1400 / 1000).to_string(),
                    3..=5 => c_half(b),
                    _ => b.to_string(),
                })
                .collect();
            p("every 3 min", s.join(", "));
        }
        15 => {
            let txt = |b: &[u8]| b.iter().map(|&c| if (32..127).contains(&c) { c as char } else { '.' }).collect::<String>();
            for k in 0..5 {
                p(&format!("bbs{k}"), format!("{} | {} | {} voice frames", txt(&d[1 + 6 * k..7 + 6 * k]), txt(&d[31 + 7 * k..38 + 7 * k]), d[66 + k]));
            }
        }
        _ => {}
    }
    v
}

/// Bytes on air of a frame, after the training bits, from `data` as in [`HadesFrame::data`]
/// without its last two bytes (telemetry) or 36 bytes (picture): the checks are added here. For
/// tests and the lab's generator.
pub fn encode(data: &[u8]) -> Vec<u8> {
    let mut f = data.to_vec();
    match data[0] >> 4 {
        10 => {
            let mut p = [&[0x66], &SSDV_CALL[0][..], &data[1..]].concat();
            p.extend(crc32(&p).to_be_bytes());
            p.extend(rs_encode(&p));
            return p[1..].to_vec();
        }
        11 => {}
        _ => {
            f.extend([0, 0]);
            scramble(&mut f, true);
            let n = f.len();
            let c = crc16(&f[..n - 2]);
            f[n - 2..].copy_from_slice(&c.to_be_bytes());
        }
    }
    [&[0xBF, 0x35, f.len() as u8], &f[..]].concat()
}

/// Header search of one bit rate
struct Search {
    baud: f64,
    sep: f64,
    /// One-bit window, samples
    len: usize,
    fft: Arc<dyn Fft<f32>>,
    buf: Vec<Complex32>,
    scratch: Vec<Complex32>,
    pow: Vec<f32>,
    /// Bins of the lower / upper tone per offset, and the offset
    hyp: Vec<(usize, usize, f64)>,
    /// Last 32 bits per phase and offset
    reg: Vec<u32>,
    /// Steps done
    k: u64,
    /// Best header of the current group: (errors, -power, type index, start sample, offset)
    best: Option<Hit>,
    /// Step at which the group is closed
    close: u64,
    /// Samples up to here belong to a frame already taken
    done: f64,
    /// Headers waiting for the rest of their frame
    wait: Vec<Hit>,
    /// Last voice frame taken: start sample, number
    voice: Option<(f64, u8)>,
}

#[derive(Debug, Clone, Copy)]
struct Hit {
    errs: u32,
    pow: f32,
    ty: usize,
    start: f64,
    f0: f64,
}

impl Search {
    fn new(fs: f64, baud: f64, sep: f64, planner: &mut FftPlanner<f32>) -> Self {
        let len = (fs / baud).round() as usize;
        let n = (len * 8).next_power_of_two();
        let fft = planner.plan_fft_forward(n);
        let bin = |f: f64| (f * n as f64 / fs).round().rem_euclid(n as f64) as usize;
        let m = (RANGE * n as f64 / fs).floor() as i64;
        let hyp: Vec<_> = (-m..=m)
            .map(|i| {
                let f = i as f64 * fs / n as f64;
                (bin(f - sep / 2.0), bin(f + sep / 2.0), f)
            })
            .collect();
        Search {
            baud,
            sep,
            len,
            scratch: vec![Complex32::default(); fft.get_inplace_scratch_len()],
            fft,
            buf: vec![Complex32::default(); n],
            pow: vec![0.0; n],
            reg: vec![0; hyp.len() * OS],
            hyp,
            k: 0,
            best: None,
            close: 0,
            done: 0.0,
            wait: Vec::new(),
            voice: None,
        }
    }

    /// Powers of the two tones over the bit that starts at sample `t` (absolute)
    fn tones(&self, x: &Ring, t: f64, f0: f64) -> (f32, f32) {
        let s = x.slice(t.round() as i64, self.len);
        let pw = |f: f64| {
            let (mut c, w) = (Complex32::new(1.0, 0.0), Complex32::from_polar(1.0, (-2.0 * std::f64::consts::PI * f / x.fs) as f32));
            let mut a = Complex32::default();
            for v in s {
                a += v * c;
                c *= w;
            }
            a.norm_sqr()
        };
        (pw(f0 - self.sep / 2.0), pw(f0 + self.sep / 2.0))
    }

    /// Power in the tones of the known `bits`
    fn fit(&self, x: &Ring, t: f64, f0: f64, bits: &[bool]) -> f32 {
        let tb = x.fs / self.baud;
        bits.iter()
            .enumerate()
            .map(|(i, &b)| {
                let (one, zero) = self.tones(x, t + i as f64 * tb, f0);
                if b { one } else { zero }
            })
            .sum()
    }

    /// Soft bits (positive = 1) from sample `t` on, following time and offset; returns the offset
    /// in the middle too
    fn demod(&self, x: &Ring, mut t: f64, mut f0: f64, n: usize) -> (Vec<f32>, f64) {
        let tb = x.fs / self.baud;
        let (dt, df) = (tb / 8.0, self.baud / 8.0);
        let mut soft = Vec::with_capacity(n);
        let mut mid = f0;
        while soft.len() < n {
            let m = (n - soft.len()).min(32);
            let first = soft.len();
            for i in 0..m {
                let (a, b) = self.tones(x, t + i as f64 * tb, f0);
                soft.push(a.sqrt() - b.sqrt());
            }
            let bits: Vec<bool> = soft[first..].iter().map(|s| *s > 0.0).collect();
            // vertex of the parabola through three points, half of it taken
            let c = self.fit(x, t, f0, &bits);
            let step = |l: f32, r: f32| {
                let d = 2.0 * c - l - r;
                if d > 0.0 { (0.25 * (r - l) / d).clamp(-0.5, 0.5) as f64 } else { 0.0 }
            };
            let sf = step(self.fit(x, t, f0 - df, &bits), self.fit(x, t, f0 + df, &bits));
            let st = step(self.fit(x, t - dt, f0, &bits), self.fit(x, t + dt, f0, &bits));
            f0 += sf * df;
            t += st * dt + m as f64 * tb;
            if first <= n / 2 {
                mid = f0;
            }
        }
        (soft, mid)
    }

    /// Time and offset of a header, refined
    fn refine(&self, x: &Ring, h: Hit) -> Hit {
        let w = header(TYPES[h.ty]);
        let bits: Vec<bool> = (0..32).map(|i| w >> (31 - i) & 1 == 1).collect();
        let tb = x.fs / self.baud;
        let mut best = Hit { pow: -1.0, ..h };
        for i in -4..=4 {
            for j in -4..=4 {
                let (t, f) = (h.start + i as f64 * tb / 8.0, h.f0 + j as f64 * self.baud / 16.0);
                let p = self.fit(x, t, f, &bits);
                if p > best.pow {
                    best = Hit { pow: p, start: t, f0: f, ..h };
                }
            }
        }
        best
    }

    fn run(&mut self, x: &Ring, frames: &mut Vec<HadesFrame>) {
        let tb = x.fs / self.baud;
        loop {
            let at = self.k as f64 * tb / OS as f64;
            if at.round() as i64 + self.len as i64 > x.end() {
                break;
            }
            self.buf.fill(Complex32::default());
            self.buf[..self.len].copy_from_slice(x.slice(at.round() as i64, self.len));
            self.fft.process_with_scratch(&mut self.buf, &mut self.scratch);
            for (p, v) in self.pow.iter_mut().zip(&self.buf) {
                *p = v.norm_sqr();
            }
            let phase = (self.k % OS as u64) as usize * self.hyp.len();
            for (r, &(lo, hi, f0)) in self.reg[phase..].iter_mut().zip(&self.hyp) {
                *r = *r << 1 | (self.pow[lo] > self.pow[hi]) as u32;
                if (*r >> 16 ^ SYNC as u32).count_ones() > 3 {
                    continue;
                }
                for (ty, &t) in TYPES.iter().enumerate() {
                    let errs = (*r ^ header(t)).count_ones();
                    let start = at - 31.0 * tb;
                    if errs > header_errors(t.0) || start < self.done {
                        continue;
                    }
                    let pow = self.pow[lo] + self.pow[hi];
                    if self.best.is_none() {
                        self.close = self.k + 2 * OS as u64;
                    }
                    if self.best.is_none_or(|b| errs < b.errs || errs == b.errs && pow > b.pow) {
                        self.best = Some(Hit { errs, pow, ty, start, f0 });
                    }
                }
            }
            self.k += 1;
            if self.k >= self.close {
                if let Some(h) = self.best.take() {
                    self.wait.push(self.refine(x, h));
                }
            }
            // every frame whose samples are there; the voice looks at the next header too
            let now = x.end() as f64;
            let mut i = 0;
            while i < self.wait.len() {
                let h = self.wait[i];
                let (kind, size) = TYPES[h.ty];
                let n = 24 + 8 * size as usize + if kind == 11 { 33 } else { 1 };
                if h.start + n as f64 * tb + self.len as f64 > now {
                    i += 1;
                    continue;
                }
                self.wait.remove(i);
                if h.start < self.done {
                    continue;
                }
                if let Some(f) = self.take(x, h) {
                    self.done = h.start + (24 + 8 * size as usize) as f64 * tb - 0.5 * tb;
                    frames.push(f);
                }
            }
        }
    }

    fn take(&mut self, x: &Ring, h: Hit) -> Option<HadesFrame> {
        let (kind, size) = TYPES[h.ty];
        let size = size as usize;
        let n = 24 + 8 * size + if kind == 11 { 32 } else { 0 };
        let (soft, mid) = self.demod(x, h.start, h.f0, n);
        let bytes: Vec<u8> = soft.chunks(8).map(|c| c.iter().fold(0, |a, s| a << 1 | (*s > 0.0) as u8)).collect();
        let mut data = bytes[3..3 + size].to_vec();
        // the header is known
        data[0] = kind << 4 | ADDRESS;
        let check = match kind {
            10 => {
                let packet = |c: &[u8; 4]| [&[0x66], &c[..], &data[1..]].concat();
                // least reliable bytes first, given up as erasures in growing numbers
                let mut order: Vec<usize> = (5..255).collect();
                let rel: Vec<f32> = soft.chunks(8).map(|c| c.iter().fold(f32::MAX, |a, s| a.min(s.abs()))).collect();
                order.sort_by(|a, b| rel[a - 1].total_cmp(&rel[b - 1]));
                let fixed = (0..=24).step_by(4).find_map(|e| {
                    SSDV_CALL.iter().find_map(|call| {
                        let mut c = packet(call);
                        rs_decode_erasures(&mut c, &order[..e])?;
                        // a correction in the known bytes is a wrong one
                        (c[0] == 0x66 && c[1..5] == call[..] && ssdv_crc_ok(&c)).then_some(c)
                    })
                })?;
                let wrong = data[1..].iter().zip(&fixed[5..]).filter(|(a, b)| a != b).count();
                data[1..].copy_from_slice(&fixed[5..]);
                Check::Rs(wrong)
            }
            11 => {
                let tb = x.fs / self.baud;
                let no = data[1];
                let before = self.voice.is_some_and(|(t, k)| k.wrapping_add(1) == no && (h.start - t - VOICE_BITS as f64 * tb).abs() < 2.0 * tb);
                let next = u32::from_be_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]);
                if !before {
                    // the number after the next header takes 8 more bits
                    let (s, _) = self.demod(x, h.start + VOICE_BITS as f64 * tb, mid, 40);
                    let nn = s[32..].iter().fold(0u8, |a, v| a << 1 | (*v > 0.0) as u8);
                    if (next ^ header((11, 37))).count_ones() > 2 || nn != no.wrapping_add(1) {
                        return None;
                    }
                }
                self.voice = Some((h.start, no));
                Check::Sequence
            }
            _ => {
                if crc16(&data) != 0 {
                    return None;
                }
                scramble(&mut data, false);
                Check::Crc16
            }
        };
        Some(HadesFrame { kind, baud: self.baud, data, check, time_s: h.start / x.fs, offset_hz: mid })
    }
}

/// The decimated samples kept, with absolute numbering; outside of them there are zeros
struct Ring {
    fs: f64,
    x: Vec<Complex32>,
    base: i64,
}

impl Ring {
    fn end(&self) -> i64 {
        self.base + self.x.len() as i64
    }
    fn slice(&self, from: i64, n: usize) -> &[Complex32] {
        const Z: [Complex32; 512] = [Complex32::new(0.0, 0.0); 512];
        let i = from - self.base;
        if i < 0 || i as usize + n > self.x.len() { &Z[..n] } else { &self.x[i as usize..i as usize + n] }
    }
}

/// HADES-SA decoder: complex baseband in, frames of both bit rates out
pub struct HadesDecoder {
    dec: usize,
    taps: Vec<f32>,
    hist: Vec<Complex32>,
    /// Index in `hist` of the next output's first sample
    pos: usize,
    ring: Ring,
    keep: usize,
    modes: Vec<Search>,
    pub frames: Vec<HadesFrame>,
}

impl HadesDecoder {
    /// `fs` at least 10 kS/s; the signal within +-3 kHz of the middle
    pub fn new(fs: f64) -> Self {
        Self::with_modes(fs, &MODES)
    }

    pub fn with_modes(fs: f64, modes: &[(f64, f64)]) -> Self {
        let dec = (fs / 12_000.0).floor().max(1.0) as usize;
        let fd = fs / dec as f64;
        let nt = if dec == 1 { 1 } else { 10 * dec + 1 };
        let fc = 0.5 / dec as f64;
        let mut taps: Vec<f32> = (0..nt)
            .map(|k| {
                let t = k as f64 - (nt / 2) as f64;
                let pi = std::f64::consts::PI;
                let s = if t == 0.0 { 2.0 * fc } else { (2.0 * pi * fc * t).sin() / (pi * t) };
                (s * if nt == 1 { 1.0 } else { 0.54 - 0.46 * (2.0 * pi * k as f64 / (nt - 1) as f64).cos() }) as f32
            })
            .collect();
        let g: f32 = taps.iter().sum();
        taps.iter_mut().for_each(|t| *t /= g);
        let mut pl = FftPlanner::new();
        let modes: Vec<Search> = modes.iter().map(|&(b, s)| Search::new(fd, b, s, &mut pl)).collect();
        let slow = modes.iter().map(|m| m.baud).fold(f64::MAX, f64::min);
        HadesDecoder {
            dec,
            hist: vec![Complex32::default(); nt / 2],
            taps,
            pos: 0,
            ring: Ring { fs: fd, x: Vec::new(), base: 0 },
            // the longest frame, a voice header and some room
            keep: (2150.0 / slow * fd) as usize,
            modes,
            frames: Vec::new(),
        }
    }

    pub fn process(&mut self, x: &[Complex32]) {
        self.hist.extend_from_slice(x);
        let n = self.taps.len();
        while self.pos + n <= self.hist.len() {
            let y = self.hist[self.pos..self.pos + n].iter().zip(&self.taps).map(|(a, b)| a * b).sum();
            self.ring.x.push(y);
            self.pos += self.dec;
        }
        let cut = self.pos.min(self.hist.len());
        self.hist.drain(..cut);
        self.pos -= cut;
        for m in &mut self.modes {
            m.run(&self.ring, &mut self.frames);
        }
        if self.ring.x.len() > 2 * self.keep {
            let cut = self.ring.x.len() - self.keep;
            self.ring.x.drain(..cut);
            self.ring.base += cut as i64;
        }
    }

    /// End of the signal: decides about the frames still waiting for the samples after them
    pub fn flush(&mut self) {
        let n = (50.0 / 200.0 * self.ring.fs) as usize * self.dec;
        self.process(&vec![Complex32::default(); n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::smog::fsk_iq;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
    }

    fn rng(mut s: u64) -> impl FnMut() -> f32 {
        move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 40) as f32 / (1u64 << 24) as f32 - 0.5
        }
    }

    /// Training bits and the frames, with noise of the given amplitude around
    fn signal(fs: f64, mode: (f64, f64), f0: f64, frames: &[u8], noise: f32) -> Vec<Complex32> {
        let mut bits: Vec<u8> = (0..128).map(|i| 1 - i % 2).collect();
        bits.extend(frames.iter().flat_map(|b| (0..8).rev().map(move |k| b >> k & 1)));
        // the lower tone is a 1
        let s = fsk_iq(&bits, fs, mode.0, -mode.1 / 2.0, f0);
        let gap = (0.3 * fs) as usize;
        let mut x = vec![Complex32::default(); gap];
        x.extend(s);
        x.extend(vec![Complex32::default(); gap]);
        let mut u = rng(4242);
        x.iter_mut().for_each(|v| *v += Complex32::new(u() + u() + u(), u() + u() + u()) * noise);
        x
    }

    fn decode(fs: f64, x: &[Complex32]) -> Vec<HadesFrame> {
        let mut d = HadesDecoder::new(fs);
        for c in x.chunks(4096) {
            d.process(c);
        }
        d.flush();
        d.frames
    }

    /// Descrambled, without the CRC; made-up values
    fn temp() -> Vec<u8> {
        hex("23 78563412 50 51 52 53 ff 5a 5b 5c 5d 5e")
    }

    #[test]
    fn telemetry_at_both_rates_and_offsets() {
        for mode in MODES {
            for f0 in [-3000.0, 137.0, 3000.0] {
                let fr = decode(48_000.0, &signal(48_000.0, mode, f0, &encode(&temp()), 0.5));
                assert_eq!(fr.len(), 1, "{mode:?} {f0}");
                assert_eq!(fr[0].data[..15], temp()[..]);
                assert_eq!((fr[0].kind, fr[0].check, fr[0].baud), (2, Check::Crc16, mode.0));
                assert!((fr[0].offset_hz - f0).abs() < mode.0 / 8.0, "{} {f0}", fr[0].offset_hz);
                assert!((fr[0].time_s - 0.3 - 128.0 / mode.0).abs() < 0.3 / mode.0, "{}", fr[0].time_s);
            }
        }
    }

    #[test]
    fn a_wrong_bit_is_refused() {
        let mut f = encode(&temp());
        f[9] ^= 0x10;
        assert!(decode(48_000.0, &signal(48_000.0, MODES[0], 0.0, &f, 0.1)).is_empty());
    }

    #[test]
    fn another_sample_rate_and_a_drift() {
        let fs = 57_600.0;
        let mut x = signal(fs, MODES[0], 500.0, &encode(&[&[0xF3u8][..], &[0x41; 70][..]].concat()), 0.5);
        // 40 Hz/s
        for (i, v) in x.iter_mut().enumerate() {
            let t = i as f64 / fs;
            *v *= Complex32::from_polar(1.0, (std::f64::consts::PI * 40.0 * t * t) as f32);
        }
        assert_eq!(decode(fs, &x).len(), 1);
    }

    /// The SSDV packet published with AMSAT-EA's decoder
    const SSDV: &str = "A3 00 00 29 14 0F 30 16 00 CC BF DA 35 0C F3 3C 44 C7 CE 47 3C D4 42 46 94 92 F2 11 F4 19 A4 07 C5 9A 09 77 1F 94 FC BC 74 C5 2C 5F 26 40 19 FA D4 90 99 19 94 46 E8 C7 B2 B7 4F CE A3 60 C6 46 79 24 04 A9 E4 2F F2 CD 20 24 97 61 50 36 AA 8E BD 2A 3D E1 94 2B 36 F4 1F 98 A7 10 5A 3C E1 4E 3B 31 EB 49 18 E3 E7 8D 42 9F 7A 00 54 00 0C A0 0C 9D 0E 38 34 8E C6 15 F9 77 00 7F 87 39 A5 79 23 86 30 50 61 FD 31 F9 D4 42 47 9D F3 20 DC 7B B7 7A 60 11 AB 3B 64 2A E4 7A 9A 95 42 A8 0B 94 04 F5 20 92 29 C0 79 51 80 89 86 3F C4 C3 24 52 31 58 57 64 92 93 9E 4A 8A 00 92 28 6D CE E5 12 70 7D F3 FE 1E D5 1B 2A 6C 2B E7 12 17 F8 76 F4 FF 0A 81 B6 05 0C 83 09 69 32 DC C7 7A 67 11 FB 31 9F C2 10 3F B8 F3 4C F2 85 BE 9A F2 E7 71 60 54 1B 49 5D 10 73 2D A7 B2 1E 3A";

    #[test]
    fn published_ssdv_packet() {
        let p = hex(SSDV);
        let mut air = [&[0xBF, 0x35, 251], &p[..]].concat();
        for k in 0..12 {
            air[20 + 13 * k] ^= 0x5A;
        }
        let fr = decode(48_000.0, &signal(48_000.0, MODES[1], -900.0, &air, 0.3));
        assert_eq!(fr.len(), 1);
        assert_eq!(fr[0].data, p);
        assert_eq!(fr[0].check, Check::Rs(12));
        assert_eq!(fr[0].ssdv().unwrap()[..6], [0x55, 0x66, 0, 0, 0, 0]);
        assert!(fr[0].values().contains(&("packet".into(), "41".into())));
        // the same with the checks over the bytes as sent
        let mut air = encode(&p[..215]);
        assert_eq!(air.len(), 254);
        let good = air[3..].to_vec();
        for k in 0..16 {
            air[10 + 14 * k] ^= 0xFF;
        }
        let fr = decode(48_000.0, &signal(48_000.0, MODES[0], 1200.0, &air, 0.3));
        assert_eq!(fr.len(), 1);
        assert_eq!((&fr[0].data, fr[0].check), (&good, Check::Rs(16)));
        assert_eq!(fr[0].ssdv().unwrap()[2..6], [0xBF, 0x35, 251, 0xA3]);
    }

    #[test]
    fn voice_needs_its_neighbour() {
        let v = |n: u8| encode(&[&[0xB3, n][..], &VOICE_XOR[..]].concat());
        let one = decode(48_000.0, &signal(48_000.0, MODES[0], 0.0, &v(7), 0.3));
        assert!(one.is_empty());
        let three = decode(48_000.0, &signal(48_000.0, MODES[0], 0.0, &[v(7), v(8), v(9)].concat(), 0.3));
        assert_eq!(three.iter().map(|f| f.data[1]).collect::<Vec<_>>(), [7, 8, 9]);
        assert!(three.iter().all(|f| f.check == Check::Sequence && f.codec2() == Some([0; 40])));
    }

    #[test]
    fn published_telemetry_values() {
        // sample_type_01.txt of AMSAT-EA's decoder
        let v = values(&hex("13 D3 26 00 00 00 00 00 00 00 00 E0 B2 6D 0B 00 30 30 3E 00 00 01 00 00 20 00 00 00 00 0C 40"));
        let get = |k: &str| v.iter().find(|x| x.0 == k).unwrap().1.clone();
        assert_eq!(get("sclock"), "9939 s (0 d 02:45:39)");
        assert_eq!(get("vbus1"), "4006 mV");
        assert_eq!(get("vbus3"), "3980 mV");
        assert!(values(&[0x13, 0]).is_empty());
        // sample_type_04.txt
        let v = values(&hex("43 27 0A 00 00 90 B2 6D 07 70 00 3E 00 00 10 00 20 B3 6C 10 F0 00 3E 00 00 15 00 00 00 00 00 00 00 A7 5C"));
        let get = |k: &str| v.iter().find(|x| x.0 == k).unwrap().1.clone();
        assert_eq!((get("min vbus1"), get("max vbus1")), ("3999 mV".into(), "4012 mV".into()));
        assert_eq!((get("min vbus3"), get("max vbus3")), ("3968 mV".into(), "3968 mV".into()));
    }

    #[test]
    fn noise_alone_gives_nothing() {
        let mut u = rng(77);
        let x: Vec<Complex32> = (0..48_000 * 60).map(|_| Complex32::new(u(), u())).collect();
        assert!(decode(48_000.0, &x).is_empty());
    }
}

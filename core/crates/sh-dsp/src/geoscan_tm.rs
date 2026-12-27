//! What the 9k6 Geoscan packets say ([`crate::geoscan`]): the AX.25 beacon and the navigation packet
//! (layouts as in `geoscan.ksy` of satnogs-decoders), parts of a picture ([`crate::geoscan_pic`]),
//! and which satellite sent them. Checked on packets received on 2026-12-26 and -27.

/// First bytes of the beacon: AX.25 to BEACON
const BEACON: [u8; 6] = [0x84, 0x8a, 0x82, 0x86, 0x9e, 0x9c];
/// After the satellite's id byte: a part of a picture, a data packet
const PICTURE: [u8; 8] = [0x98, 0x43, 0x1c, 0xee, 0x31, 0x6f, 0x6b, 0x6f];
const DATA: [u8; 3] = [0x98, 0x46, 0x05];

/// A Geoscan-built satellite: NORAD id, name, id byte of its packets. The callsigns are RS92S0
/// (InnoSat3) to RS92S7; `true` = the id byte was seen on the air together with the satellite
pub const SATS: [(u64, &str, u8, bool); 9] = [
    (64894, "InnoSat3", 0x0a, true),
    (64880, "Geoscan-1", 0x0b, true),
    (64890, "Geoscan-2", 0x0c, true),
    (64893, "Geoscan-3", 0x0d, false),
    (64892, "Geoscan-4", 0x0e, false),
    (64891, "Geoscan-5", 0x0f, true),
    (64879, "Geoscan-6", 0x10, false),
    (64878, "InnoSat16", 0x11, false),
    (64881, "239Alferov", 0x09, true),
];

#[derive(Clone, Debug, PartialEq)]
pub enum Packet {
    Beacon(Beacon),
    /// Unix time, height (km), latitude, longitude (deg) from the satellite's own navigation; none = no fix
    Position(Option<(f64, f64, f64, f64)>),
    /// Picture number (2 bytes as sent), offset in the JPEG file, bytes
    Picture { file: u16, offset: u32, data: [u8; 54] },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Beacon {
    pub callsign: String,
    pub time: u32,
    /// mA: taken by the satellite, given by the solar cells
    pub used_ma: u16,
    pub solar_ma: u16,
    pub battery_v: f64,
    pub battery_c: [i8; 2],
    pub board_c: [i8; 4],
    pub eps_boots: u16,
    pub photos: u8,
    pub radio_c: i8,
    pub sent: u8,
}

fn call(b: &[u8]) -> String {
    b[..6].iter().map(|c| (c >> 1) as char).collect::<String>().trim().to_string()
}

/// Greenwich mean sidereal time, rad
fn gmst(unix: f64) -> f64 {
    let d = (unix - 946_728_000.0) / 86_400.0;
    (280.460_618_37 + 360.985_647_366_29 * d).rem_euclid(360.0).to_radians()
}

pub fn parse(f: &[u8]) -> Option<Packet> {
    if f.len() < 64 {
        return None;
    }
    let u16_ = |k: usize| u16::from_le_bytes([f[k], f[k + 1]]);
    let u32_ = |k: usize| u32::from_le_bytes([f[k], f[k + 1], f[k + 2], f[k + 3]]);
    if f[..6] == BEACON && f[14..16] == [0x03, 0xf0] {
        // the longer 16U beacon has another layout under the same header
        if f.len() < 72 {
            return None;
        }
        return Some(Packet::Beacon(Beacon {
            callsign: call(&f[7..13]),
            time: u32_(17),
            used_ma: u16_(23),
            solar_ma: u16_(25),
            battery_v: u16_(29) as f64 / 1000.0,
            battery_c: [f[33] as i8, f[34] as i8],
            board_c: [f[43] as i8, f[44] as i8, f[45] as i8, f[46] as i8],
            eps_boots: u16_(35),
            photos: f[50],
            sent: f[65],
            radio_c: f[68] as i8,
        }));
    }
    if f[1..9] == PICTURE && f.len() >= 69 {
        let mut data = [0; 54];
        data.copy_from_slice(&f[15..69]);
        return Some(Packet::Picture { file: u16::from_be_bytes([f[13], f[14]]), offset: u32_(9), data });
    }
    if f[1..4] == DATA {
        // 0x42BD: 64-bit time in ms; 0x43BD: 32-bit time. Then x, y, z in metres, inertial axes
        let (t, k) = match u16_(4) {
            0x42bd => (u64::from_le_bytes(f[6..14].try_into().unwrap()) as f64 / 1000.0, 14),
            0x43bd => (u32_(6) as f64, 10),
            _ => return None,
        };
        let p = |n: usize| f32::from_bits(u32_(k + 4 * n)) as f64;
        let (x, y, z) = (p(0), p(1), p(2));
        let r = (x * x + y * y + z * z).sqrt();
        if !(6.5e6..8.5e6).contains(&r) || t < 1.6e9 {
            return Some(Packet::Position(None));
        }
        let lat = (z / r).asin();
        let lon = (y.atan2(x) - gmst(t) + 3.0 * std::f64::consts::PI).rem_euclid(2.0 * std::f64::consts::PI) - std::f64::consts::PI;
        // height over the ellipsoid, near enough
        let earth = 6_378_137.0 * (1.0 - lat.sin().powi(2) / 298.257);
        let geodetic = ((z / (x.hypot(y))) * 1.006_74).atan();
        return Some(Packet::Position(Some((t, (r - earth) / 1000.0, geodetic.to_degrees(), lon.to_degrees()))));
    }
    None
}

/// Repairing bits with the help of a 16-bit CRC now and then makes a packet of noise: such a one
/// counts only when it begins like a real one
pub fn plausible(f: &[u8]) -> bool {
    f.len() >= 9 && (f[..6] == BEACON || f[1..4] == DATA || (f[1..9] == PICTURE && f.iter().skip(69).all(|b| *b == 0)))
}

/// The satellite that sent the packet: NORAD id and name. By callsign, or by id bytes seen before
pub fn sender(f: &[u8]) -> Option<(u64, &'static str)> {
    if f.len() < 14 {
        return None;
    }
    let s = if f[..6] == BEACON {
        let c = call(&f[7..13]);
        let k = c.strip_prefix("RS92S")?.parse::<usize>().ok().filter(|k| *k < 8)?;
        &SATS[k]
    } else if f[1..4] == DATA || f[1..9] == PICTURE {
        SATS.iter().find(|s| s.2 == f[0] && s.3)?
    } else {
        return None;
    };
    Some((s.0, s.1))
}

impl Beacon {
    pub fn text(&self) -> String {
        let t = |v: i8| if v == -128 { "-".to_string() } else { v.to_string() };
        format!(
            "{} battery {:.2} V, {} / {} °C, uses {} mA, solar {} mA; board {} °C; radio {} °C; {} photos; {} restarts",
            self.callsign, self.battery_v, t(self.battery_c[0]), t(self.battery_c[1]), self.used_ma, self.solar_ma,
            self.board_c.map(t).join(" / "), t(self.radio_c), self.photos, self.eps_boots
        )
    }
}

impl Packet {
    pub fn text(&self) -> String {
        match self {
            Packet::Beacon(b) => b.text(),
            Packet::Position(None) => "position: no fix".into(),
            Packet::Position(Some((_, h, lat, lon))) => {
                format!("position: {h:.0} km over {:.1}° {}, {:.1}° {}", lat.abs(), if *lat < 0.0 { 'S' } else { 'N' }, lon.abs(), if *lon < 0.0 { 'W' } else { 'E' })
            }
            Packet::Picture { file, offset, .. } => format!("picture {file:04x}, bytes {offset} - {}", offset + 53),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len() / 2).map(|k| u8::from_str_radix(&s[2 * k..2 * k + 2], 16).unwrap()).collect()
    }

    #[test]
    fn real_packets() {
        // Geoscan-1, 2026-12-27 13:52 UTC
        let b = hex(BEACON_1);
        assert_eq!(sender(&b), Some((64880, "Geoscan-1")));
        let Some(Packet::Beacon(t)) = parse(&b) else { panic!() };
        assert_eq!((t.callsign.as_str(), t.time, t.used_ma, t.solar_ma), ("RS92S1", 1_798_379_501, 88, 88));
        assert_eq!((t.battery_v, t.battery_c, t.eps_boots, t.sent), (8.3, [12, 12], 165, 157));
        let p = hex(POSITION_1);
        assert_eq!(sender(&p).unwrap().1, "Geoscan-1");
        let Some(Packet::Position(Some((t, h, lat, lon)))) = parse(&p) else { panic!() };
        assert!((1_798_379_000.0..1_798_380_000.0).contains(&t), "{t}");
        assert!((450.0..500.0).contains(&h) && (38.0..56.0).contains(&lat) && (5.0..35.0).contains(&lon), "{h} {lat} {lon}");
        // noise that passed the repaired CRC
        assert!(!plausible(&hex("0c9a4b2cee316f6b6f000000")) && plausible(&b) && plausible(&p));
        assert_eq!(parse(&[0; 72]), None);
    }

    const BEACON_1: &str = "848a82869e9c60a4a67264a662e103f001ed17316b030e580058003e106c2005000c0ca5000000008900fc2602200900000000000000000003ca20e500357f00059d01000b000000";
    const POSITION_1: &str = "0b984605bd425089c5b7a2010000d5d5804adfe131ca67138a4a1f9897c57866d9444cf3af4580e63b3f0d18763e303af93c336e22bf00000000000042573bbaab2218bb6abd043b";
}

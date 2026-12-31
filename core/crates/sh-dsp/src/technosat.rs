//! Telemetry of TECHNOSAT (TU Berlin, TUBiX20 bus) inside its Mobitex-NX frames.
//!
//! After TU Berlin's public description "TechnoSat_Telemetry_Format.ods": the data blocks of a
//! master frame joined are a transfer frame (4 bytes: spacecraft 0x050, version, counter) with source
//! packets, each with its own CRC-16 (CCITT, start 0xFFFF): length (2), channel and tenths of a
//! second (1), seconds since 2000 (4), node (1), kind (1), data, CRC (2). Kinds not in the
//! description are listed with their number only.
use crate::mobitex::{Block, MobitexFrame};

struct Field {
    name: &'static str,
    unit: &'static str,
    bits: usize,
    signed: bool,
    scale: f64,
    /// raw value that means "invalid"
    invalid: i64,
    words: &'static [(i64, &'static str)],
}

const fn f(name: &'static str, unit: &'static str, bits: usize, signed: bool, scale: f64, invalid: i64, words: &'static [(i64, &'static str)]) -> Field {
    Field { name, unit, bits, signed, scale, invalid, words }
}

const NODES: [&str; 14] = ["EPS 0", "EPS 1", "COM 0", "COM 1", "OBC 0", "OBC 1", "AOCS 0", "AOCS 1", "FOR 0", "FOR 1", "PDH 0", "PDH 1", "SOLID 0", "SOLID 1"];

const KINDS: &[(u8, &str, &[Field])] = &[
    (13, "StdTmEPS", STD_EPS),
    (14, "StdTmFOR", STD_FOR),
    (40, "StdTmCOM", STD_COM),
    (60, "StdTmAOCS", STD_AOCS),
    (103, "ObcTemperatures", OBC_TEMPERATURES),
    (104, "HistoryBufferInfo", HISTORY_BUFFER_INFO),
    (117, "I2CStatus", I2C_STATUS),
    (118, "NodeInfos", NODE_INFOS),
    (161, "TmForTemperatures", TM_FOR_TEMPERATURES),
    (171, "TmEpsCtrlBatteryPowerTemp", TM_EPS_CTRL_BATTERY_POWER_TEMP),
    (172, "TmEpsCtrlPcuPower", TM_EPS_CTRL_PCU_POWER),
    (173, "TmNodeCtrlNodePower", TM_NODE_CTRL_NODE_POWER),
];

/// A source packet with a good CRC
#[derive(Clone, Debug)]
pub struct Packet {
    /// 0 live, 1 - 3 history, 4 picture
    pub channel: u8,
    /// seconds since 2000-01-01 (UTC of the satellite's clock)
    pub time: f64,
    pub node: u8,
    pub kind: u8,
    pub data: Vec<u8>,
}

impl Packet {
    pub fn unix(&self) -> f64 {
        self.time + 946_684_800.0
    }

    pub fn node_name(&self) -> &'static str {
        NODES.get(self.node as usize).copied().unwrap_or("?")
    }

    pub fn name(&self) -> Option<&'static str> {
        KINDS.iter().find(|k| k.0 == self.kind).map(|k| k.1)
    }

    /// Names and values, when the kind is known and has the length of the description
    pub fn values(&self) -> Vec<(String, String)> {
        let Some((_, _, fields)) = KINDS.iter().find(|k| k.0 == self.kind) else { return Vec::new() };
        if fields.iter().map(|f| f.bits).sum::<usize>() != 8 * self.data.len() {
            return Vec::new();
        }
        let mut at = 0;
        let mut out = Vec::new();
        for f in *fields {
            let mut v = (at..at + f.bits).fold(0i64, |v, b| v << 1 | (self.data[b / 8] >> (7 - b % 8) & 1) as i64);
            at += f.bits;
            if f.signed && v >> (f.bits - 1) & 1 == 1 {
                v -= 1 << f.bits;
            }
            if f.name.is_empty() {
                continue;
            }
            let s = if v == f.invalid {
                "-".into()
            } else if let Some(w) = f.words.iter().find(|w| w.0 == v) {
                w.1.to_string()
            } else {
                let digits = (0..6).find(|d| f.scale * 10f64.powi(*d) > 0.9).unwrap_or(6) as usize;
                format!("{:.digits$} {}", v as f64 * f.scale, f.unit).trim().to_string()
            };
            out.push((f.name.to_string(), s));
        }
        out
    }
}

fn crc(d: &[u8]) -> u16 {
    d.iter().fold(0xFFFF, |c, &b| (0..8).fold(c ^ (b as u16) << 8, |c, _| if c & 0x8000 != 0 { c << 1 ^ 0x1021 } else { c << 1 }))
}

/// The source packets of a frame. Where a block is bad the search starts again behind it, so that
/// every packet whose bytes and CRC are right is found.
pub fn packets(f: &MobitexFrame) -> Vec<Packet> {
    from_blocks(&f.blocks)
}

fn from_blocks(blocks: &[Block]) -> Vec<Packet> {
    let mut out = Vec::new();
    for run in blocks.split(|b| !b.crc_ok) {
        let d: Vec<u8> = run.iter().flat_map(|b| b.data).collect();
        let first = blocks.first().is_some_and(|b| b.crc_ok) && std::ptr::eq(run.as_ptr(), blocks.as_ptr());
        let mut i = if first { 4 } else { 0 };
        while i + 11 <= d.len() {
            let n = u16::from_be_bytes([d[i], d[i + 1]]) as usize;
            let e = i + n + 11;
            // the CRC alone would let a chance hit through now and then: channel and node must exist too
            if n <= 561 && e <= d.len() && d[i + 2] >> 4 <= 4 && d[i + 2] & 15 < 10 && d[i + 7] < 24 && crc(&d[i..e - 2]) == u16::from_be_bytes([d[e - 2], d[e - 1]]) {
                out.push(Packet {
                    channel: d[i + 2] >> 4,
                    time: u32::from_be_bytes(d[i + 3..i + 7].try_into().unwrap()) as f64 + (d[i + 2] & 15) as f64 / 10.0,
                    node: d[i + 7],
                    kind: d[i + 8],
                    data: d[i + 9..e - 2].to_vec(),
                });
                i = e;
            } else {
                i += 1;
            }
        }
    }
    out
}

const STD_EPS: &[Field] = &[
    f("Node No.", "", 1, false, 1.0, i64::MAX, &[]),
    f("WTD Reset Enabled", "", 1, false, 1.0, i64::MAX, &[(0, "False"), (1, "True")]),
    f("Boot Slot", "", 3, false, 1.0, i64::MAX, &[(0, "0"), (1, "1"), (2, "2"), (3, "3"), (7, "BOOT")]),
    f("PPS Synchronisation", "", 1, false, 1.0, i64::MAX, &[]),
    f("UTC Distribution", "", 1, false, 1.0, i64::MAX, &[]),
    f("DUL Flash Busy", "", 1, false, 1.0, i64::MAX, &[(0, "Idle"), (1, "Busy")]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("Active CAN bus", "", 1, false, 1.0, i64::MAX, &[(0, "CAN0"), (1, "CAN1")]),
    f("AOCS 0", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("AOCS 1", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("FOR 0", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("FOR 1", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("OBC 0", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("OBC 1", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("PDH 0", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("PDH 1", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("SOLID 0", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("SOLID 1", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("FDA 0", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("FDA 1", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("STELLA 0", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("STELLA 1", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("COM 0", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("COM 1", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("RW0 0", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("RW1 0", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("RW2 0", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("RW3 0", "", 1, false, 1.0, i64::MAX, &[(0, "Off"), (1, "On")]),
    f("Solarring 0 status", "", 1, false, 1.0, i64::MAX, &[(0, "OK"), (1, "NOK")]),
    f("Solarring 1 status", "", 1, false, 1.0, i64::MAX, &[(0, "OK"), (1, "NOK")]),
    f("Reg Pwr 0 status", "", 1, false, 1.0, i64::MAX, &[(0, "OK"), (1, "NOK")]),
    f("Reg Pwr 1 status", "", 1, false, 1.0, i64::MAX, &[(0, "OK"), (1, "NOK")]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("Pwr Input via Solarpanels", "W", 16, true, 1.0, i64::MAX, &[]),
    f("Pwr into/from the Batteries", "W", 16, true, 1.0, 32767, &[]),
    f("Energy left in Batteries", "mAh", 16, false, 1.0, 65535, &[]),
    f("Pwr into the system", "W", 16, false, 1.0, i64::MAX, &[]),
    f("PCU A sum point voltage", "V", 8, false, 0.098039216, i64::MAX, &[]),
    f("PCU B sum point voltage", "V", 8, false, 0.098039216, i64::MAX, &[]),
];

const STD_FOR: &[Field] = &[
    f("Node No.", "", 1, false, 1.0, i64::MAX, &[]),
    f("WTD Reset Enabled", "", 1, false, 1.0, i64::MAX, &[(0, "False"), (1, "True")]),
    f("Boot Slot", "", 3, false, 1.0, i64::MAX, &[(0, "0"), (1, "1"), (2, "2"), (3, "3"), (7, "BOOT")]),
    f("PPS Synchronisation", "", 1, false, 1.0, i64::MAX, &[]),
    f("UTC Distribution", "", 1, false, 1.0, i64::MAX, &[]),
    f("DUL Flash Busy", "", 1, false, 1.0, i64::MAX, &[(0, "Idle"), (1, "Busy")]),
    f("Selected mode", "", 8, true, 1.0, i64::MAX, &[(0, "TEST"), (1, "PUBLISH_TO_AOCS"), (2, "HISTORY_ONLY")]),
];

const STD_COM: &[Field] = &[
    f("Node No.", "", 1, false, 1.0, i64::MAX, &[]),
    f("WTD Reset Enabled", "", 1, false, 1.0, i64::MAX, &[(0, "False"), (1, "True")]),
    f("Boot Slot", "", 3, false, 1.0, i64::MAX, &[(0, "0"), (1, "1"), (2, "2"), (3, "3"), (7, "BOOT")]),
    f("PPS Synchronisation", "", 1, false, 1.0, i64::MAX, &[]),
    f("UTC Distribution", "", 1, false, 1.0, i64::MAX, &[]),
    f("DUL Flash Busy", "", 1, false, 1.0, i64::MAX, &[(0, "Idle"), (1, "Busy")]),
    f("COM PA temperature", "°C", 16, true, 0.1, i64::MAX, &[]),
    f("COM RSSI TRX0", "dBm", 8, false, -1.0, -255, &[]),
    f("COM RSSI TRX1", "dBm", 8, false, -1.0, -255, &[]),
];

const STD_AOCS: &[Field] = &[
    f("Node No.", "", 1, false, 1.0, i64::MAX, &[]),
    f("WTD Reset Enabled", "", 1, false, 1.0, i64::MAX, &[(0, "False"), (1, "True")]),
    f("Boot Slot", "", 3, false, 1.0, i64::MAX, &[(0, "0"), (1, "1"), (2, "2"), (3, "3"), (7, "BOOT")]),
    f("PPS Synchronisation", "", 1, false, 1.0, i64::MAX, &[]),
    f("UTC Distribution", "", 1, false, 1.0, i64::MAX, &[]),
    f("DUL Flash Busy", "", 1, false, 1.0, i64::MAX, &[(0, "Idle"), (1, "Busy")]),
    f("current AOCS mode", "", 5, false, 1.0, i64::MAX, &[(0, "DIAGNOSIS"), (1, "MANUAL"), (2, "SUSPEND"), (3, "DAMPING_BDOT"), (4, "DAMPING_CROSS"), (5, "NADIR_COARSE"), (6, "NADIR_FINE"), (7, "INERTIAL_COARSE"), (8, "INERTIAL_FINE"), (9, "RATE_CONTROL")]),
    f("MFS Measurement Received", "", 1, false, 1.0, i64::MAX, &[(0, "NO"), (1, "YES")]),
    f("SSS Measurement Received", "", 1, false, 1.0, i64::MAX, &[(0, "NO"), (1, "YES")]),
    f("GYR Measurement Received", "", 1, false, 1.0, i64::MAX, &[(0, "NO"), (1, "YES")]),
    f("FOR Measurement Received", "", 1, false, 1.0, i64::MAX, &[(0, "NO"), (1, "YES")]),
    f("STR Measurement Received", "", 1, false, 1.0, i64::MAX, &[(0, "NO"), (1, "YES")]),
    f("", "", 1, false, 1.0, i64::MAX, &[]),
    f("MTS Status Received", "", 1, false, 1.0, i64::MAX, &[(0, "NO"), (1, "YES")]),
    f("RW0 Status Received", "", 1, false, 1.0, i64::MAX, &[(0, "NO"), (1, "YES")]),
    f("RW1 Status Received", "", 1, false, 1.0, i64::MAX, &[(0, "NO"), (1, "YES")]),
    f("RW2 Status Received", "", 1, false, 1.0, i64::MAX, &[(0, "NO"), (1, "YES")]),
    f("RW3 Status Received", "", 1, false, 1.0, i64::MAX, &[(0, "NO"), (1, "YES")]),
    f("Attitude (TOD<-SAT) S", "", 16, true, 0.0001, 32767, &[]),
    f("Attitude (TOD<-SAT) X", "", 16, true, 0.0001, 32767, &[]),
    f("Attitude (TOD<-SAT) Y", "", 16, true, 0.0001, 32767, &[]),
    f("Attitude (TOD<-SAT) Z", "", 16, true, 0.0001, 32767, &[]),
    f("Angular Rate (SAT) X", "°/s", 8, true, 0.2, 127, &[]),
    f("Angular Rate (SAT) Y", "°/s", 8, true, 0.2, 127, &[]),
    f("Angular Rate (SAT) Z", "°/s", 8, true, 0.2, 127, &[]),
    f("Position (WGS84) X", "km", 8, true, 100.0, 127, &[]),
    f("Position (WGS84) Y", "km", 8, true, 100.0, 127, &[]),
    f("Position (WGS84) Z", "km", 8, true, 100.0, 127, &[]),
];

const OBC_TEMPERATURES: &[Field] = &[
    f("Temp Sensor Set", "", 2, false, 1.0, i64::MAX, &[(0, "SET 0"), (1, "SET 1"), (2, "SET 2"), (3, "NONE")]),
    f("", "", 6, false, 1.0, i64::MAX, &[]),
    f("Deck A Temp 1", "°C", 8, true, 0.787401575, -128, &[]),
    f("Deck B Temp 1", "°C", 8, true, 0.787401575, -128, &[]),
    f("Deck B Temp 2", "°C", 8, true, 0.787401575, -128, &[]),
    f("Deck B Temp 3", "°C", 8, true, 0.787401575, -128, &[]),
    f("Deck C Temp 1", "°C", 8, true, 0.787401575, -128, &[]),
    f("Deck C Temp 2", "°C", 8, true, 0.787401575, -128, &[]),
    f("Deck C Temp 3", "°C", 8, true, 0.787401575, -128, &[]),
    f("Deck C Temp 4", "°C", 8, true, 0.787401575, -128, &[]),
];

const HISTORY_BUFFER_INFO: &[Field] = &[
    f("HISTORY DWNLNK", "", 2, false, 1.0, i64::MAX, &[(0, "BUS"), (1, "PLD"), (2, "DIAG"), (3, "none")]),
    f("HISTORY HGHSPD", "", 2, false, 1.0, i64::MAX, &[(0, "BUS"), (1, "PLD"), (2, "DIAG"), (3, "none")]),
    f("HGHSPD STATE", "", 2, false, 1.0, i64::MAX, &[(0, "OFF"), (1, "start"), (2, "sending"), (3, "pending")]),
    f("", "", 2, false, 1.0, i64::MAX, &[]),
    f("TMM BUS Used Pages", "", 16, false, 1.0, i64::MAX, &[]),
    f("TMM PLD Used Pages", "", 16, false, 1.0, i64::MAX, &[]),
    f("TMM DIA Used Pages", "", 16, false, 1.0, i64::MAX, &[]),
    f("TMM BUS SP Count", "", 16, false, 1.0, i64::MAX, &[]),
    f("TMM PLD SP Count", "", 16, false, 1.0, i64::MAX, &[]),
    f("TMM DIA SP Count", "", 16, false, 1.0, i64::MAX, &[]),
    f("TMM BUS CRC Errors", "", 16, false, 1.0, i64::MAX, &[]),
    f("TMM PLD CRC Errors", "", 16, false, 1.0, i64::MAX, &[]),
    f("TMM DIA CRC Errors", "", 16, false, 1.0, i64::MAX, &[]),
    f("TMM BUS Fill Level", "%", 8, false, 1.0, i64::MAX, &[]),
    f("TMM PLD Fill Level", "%", 8, false, 1.0, i64::MAX, &[]),
    f("TMM DIA Fill Level", "%", 8, false, 1.0, i64::MAX, &[]),
    f("TMM BUS Lost SP", "", 16, false, 1.0, i64::MAX, &[]),
    f("TMM PLD Lost SP", "", 16, false, 1.0, i64::MAX, &[]),
    f("TMM DIA Lost SP", "", 16, false, 1.0, i64::MAX, &[]),
    f("TMM StdTM Lost SP", "", 16, false, 1.0, i64::MAX, &[]),
    f("TMM RealTime Lost SP", "", 16, false, 1.0, i64::MAX, &[]),
    f("TMM BUS DataVolume", "kiB", 16, false, 1.0, i64::MAX, &[]),
    f("TMM PLD DataVolume", "kiB", 16, false, 1.0, i64::MAX, &[]),
    f("TMM DIA DataVolume", "kiB", 16, false, 1.0, i64::MAX, &[]),
];

const I2C_STATUS: &[Field] = &[
    f("I2C 0 Current", "mA", 16, true, 0.030518509475997, i64::MAX, &[]),
    f("I2C 1 Current", "mA", 16, true, 0.030518509475997, i64::MAX, &[]),
    f("I2C 2 Current", "mA", 16, true, 0.030518509475997, i64::MAX, &[]),
    f("I2C 0 Enabled", "", 1, false, 1.0, i64::MAX, &[(0, "DISABLED"), (1, "ENABLED")]),
    f("I2C 1 Enabled", "", 1, false, 1.0, i64::MAX, &[(0, "DISABLED"), (1, "ENABLED")]),
    f("I2C 2 Enabled", "", 1, false, 1.0, i64::MAX, &[(0, "DISABLED"), (1, "ENABLED")]),
    f("I2C 0 Locked", "", 1, false, 1.0, i64::MAX, &[(0, "UNLOCKED"), (1, "LOCKED")]),
    f("I2C 1 Locked", "", 1, false, 1.0, i64::MAX, &[(0, "UNLOCKED"), (1, "LOCKED")]),
    f("I2C 2 Locked", "", 1, false, 1.0, i64::MAX, &[(0, "UNLOCKED"), (1, "LOCKED")]),
    f("", "", 2, false, 1.0, i64::MAX, &[]),
];

const NODE_INFOS: &[Field] = &[
    f("Cmd Count: immediate", "", 8, false, 1.0, i64::MAX, &[]),
    f("Cmd Count: time tagged", "", 8, false, 1.0, i64::MAX, &[]),
    f("Cmd Count: internal", "", 8, false, 1.0, i64::MAX, &[]),
    f("Cmd Count: executed", "", 8, false, 1.0, i64::MAX, &[]),
    f("Cmd Count: rejected", "", 8, false, 1.0, i64::MAX, &[]),
    f("last Command Id", "", 8, false, 1.0, i64::MAX, &[]),
    f("MCU Current", "mA", 16, false, 0.1, i64::MAX, &[]),
    f("Reset Status", "", 32, false, 1.0, i64::MAX, &[]),
    f("Boot Count", "", 16, false, 1.0, i64::MAX, &[]),
    f("Uptime [local]", "s", 32, false, 1.0, i64::MAX, &[]),
    f("MCU Temperature", "°C", 8, true, 1.0, i64::MAX, &[]),
];

const TM_FOR_TEMPERATURES: &[Field] = &[
    f("temp FOR 0", "°C", 16, true, 0.1, 32767, &[]),
    f("temp FOR 1", "°C", 16, true, 0.1, 32767, &[]),
    f("temp FOR 2", "°C", 16, true, 0.1, 32767, &[]),
];

const TM_EPS_CTRL_BATTERY_POWER_TEMP: &[Field] = &[
    f("I2C current solar & battery", "mA", 16, true, 1.0, 32767, &[]),
    f("BAT A VOLTAGE", "V", 16, false, 0.001, 65535, &[]),
    f("BAT A CURRENT", "mA", 16, true, 1.0, 32767, &[]),
    f("BAT A CAPACITY", "mAh", 16, false, 1.0, 65535, &[]),
    f("BAT A VOLT-ADC", "V", 16, false, 0.001, i64::MAX, &[]),
    f("BAT B VOLTAGE", "V", 16, false, 0.001, 65535, &[]),
    f("BAT B CURRENT", "mA", 16, true, 1.0, 32767, &[]),
    f("BAT B CAPACITY", "mAh", 16, false, 1.0, 65535, &[]),
    f("BAT B VOLT-ADC", "V", 16, false, 0.001, i64::MAX, &[]),
    f("BAT A TEMPERATURE", "°C", 8, true, 1.0, i64::MAX, &[]),
    f("BAT B TEMPERATURE", "°C", 8, true, 1.0, i64::MAX, &[]),
];

const TM_EPS_CTRL_PCU_POWER: &[Field] = &[
    f("SOLAR ring VOLT A", "V", 16, false, 0.001, i64::MAX, &[]),
    f("Solar panel ring B voltage", "V", 16, false, 0.001, i64::MAX, &[]),
    f("Sum point voltage ADC", "V", 16, false, 0.001, i64::MAX, &[]),
    f("Sum point current ADC", "mA", 16, true, 1.0, i64::MAX, &[]),
    f("Sum point voltage ADC", "V", 16, false, 0.001, i64::MAX, &[]),
    f("Sum point current ADC", "mA", 16, true, 1.0, i64::MAX, &[]),
    f("BAT A VOLT-ADC", "V", 16, false, 0.001, i64::MAX, &[]),
    f("BAT B VOLT-ADC", "V", 16, false, 0.001, i64::MAX, &[]),
    f("Voltage 12V", "V", 8, false, 0.055, 167, &[]),
    f("Voltage 12V", "V", 8, false, 0.055, 167, &[]),
    f("Voltage 5V", "V", 8, false, 0.022, 162, &[]),
    f("Voltage 5V", "V", 8, false, 0.022, 162, &[]),
    f("Voltage 3V3", "V", 8, false, 0.022, 162, &[]),
    f("Voltage 3V3", "V", 8, false, 0.022, 162, &[]),
    f("Sum of current 12V", "mA", 8, false, 5.0, 51, &[]),
    f("Sum of current 12V", "mA", 8, false, 5.0, 51, &[]),
    f("Sum of current 5V", "mA", 8, false, 25.0, 61, &[]),
    f("Sum of current 5V", "mA", 8, false, 25.0, 61, &[]),
    f("Sum of current 3V3", "mA", 8, false, 25.0, 61, &[]),
    f("Sum of current 3V3", "mA", 8, false, 25.0, 61, &[]),
    f("Voltage RWS", "V", 8, false, 0.4, 164, &[]),
    f("Voltage RWS", "V", 8, false, 0.4, 164, &[]),
    f("Sum of current RWS", "mA", 8, false, 50.0, 1311, &[]),
    f("Sum of current RWS", "mA", 8, false, 15.0, 4369, &[]),
    f("Temperature PCU A", "°C", 8, true, 0.986251968504, i64::MAX, &[]),
    f("Temperature PCU B", "°C", 8, true, 0.986251968504, i64::MAX, &[]),
];

const TM_NODE_CTRL_NODE_POWER: &[Field] = &[
    f("AOCS 0 5V", "V", 8, false, 0.022, 162, &[]),
    f("AOCS 1 5V", "V", 8, false, 0.022, 162, &[]),
    f("FOR 0 5V", "V", 8, false, 0.022, 162, &[]),
    f("FOR 1 5V", "V", 8, false, 0.022, 162, &[]),
    f("OBC 0 5V", "V", 8, false, 0.022, 162, &[]),
    f("OBC 1 5V", "V", 8, false, 0.022, 162, &[]),
    f("PDH 0 5V", "V", 8, false, 0.022, 162, &[]),
    f("PDH 1 5V", "V", 8, false, 0.022, 162, &[]),
    f("SOLID 0 5V", "V", 8, false, 0.022, 162, &[]),
    f("SOLID 1 5V", "V", 8, false, 0.022, 162, &[]),
    f("FDA 0 5V", "V", 8, false, 0.022, 162, &[]),
    f("FDA 1 5V", "V", 8, false, 0.022, 162, &[]),
    f("STELLA 0 5V", "V", 8, false, 0.022, 162, &[]),
    f("STELLA 1 5V", "V", 8, false, 0.022, 162, &[]),
    f("COM 0 5V", "V", 8, false, 0.022, 162, &[]),
    f("COM 1 5V", "V", 8, false, 0.022, 162, &[]),
    f("AOCS 0 3V3", "V", 8, false, 0.022, 162, &[]),
    f("AOCS 1 3V3", "V", 8, false, 0.022, 162, &[]),
    f("FOR 0 3V3", "V", 8, false, 0.022, 162, &[]),
    f("FOR 1 3V3", "V", 8, false, 0.022, 162, &[]),
    f("OBC 0 3V3", "V", 8, false, 0.022, 162, &[]),
    f("OBC 1 3V3", "V", 8, false, 0.022, 162, &[]),
    f("PDH 0 3V3", "V", 8, false, 0.022, 162, &[]),
    f("PDH 1 3V3", "V", 8, false, 0.022, 162, &[]),
    f("SOLID 0 3V3", "V", 8, false, 0.022, 162, &[]),
    f("SOLID 1 3V3", "V", 8, false, 0.022, 162, &[]),
    f("FDA 0 3V3", "V", 8, false, 0.022, 162, &[]),
    f("FDA 1 3V3", "V", 8, false, 0.022, 162, &[]),
    f("STELLA 0 3V3", "V", 8, false, 0.022, 162, &[]),
    f("STELLA 1 3V3", "V", 8, false, 0.022, 162, &[]),
    f("COM 0 3V3", "V", 8, false, 0.022, 162, &[]),
    f("COM 1 3V3", "V", 8, false, 0.022, 162, &[]),
    f("AOCS 0 5V", "mA", 8, false, 6.25, 245, &[]),
    f("AOCS 1 5V", "mA", 8, false, 6.25, 245, &[]),
    f("FOR 0 5V", "mA", 8, false, 6.25, 245, &[]),
    f("FOR 1 5V", "mA", 8, false, 6.25, 245, &[]),
    f("OBC 0 5V", "mA", 8, false, 6.25, 245, &[]),
    f("OBC 1 5V", "mA", 8, false, 6.25, 245, &[]),
    f("PDH 0 5V", "mA", 8, false, 20.0, 204, &[]),
    f("PDH 1 5V", "mA", 8, false, 20.0, 204, &[]),
    f("SOLID 0 5V", "mA", 8, false, 6.25, 245, &[]),
    f("SOLID 1 5V", "mA", 8, false, 6.25, 245, &[]),
    f("FDA0_5V", "mA", 8, false, 6.25, 245, &[]),
    f("FDA1_5V", "mA", 8, false, 6.25, 245, &[]),
    f("FDA 0 5V", "mA", 8, false, 6.25, 245, &[]),
    f("FDA 1 5V", "mA", 8, false, 6.25, 245, &[]),
    f("COM 0 5V", "mA", 8, false, 6.25, 245, &[]),
    f("COM 1 5V", "mA", 8, false, 6.25, 245, &[]),
    f("AOCS 0 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("AOCS 1 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("FOR 0 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("FOR 1 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("OBC 0 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("OBC 1 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("PDH 0 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("PDH 1 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("SOLID 0 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("SOLID 1 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("FDA 0 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("FDA 1 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("STELLA 0 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("STELLA 1 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("COM 0 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("COM 1 3V3", "mA", 8, false, 6.25, 245, &[]),
    f("RWS00 Unreg", "V", 8, false, 0.4, 164, &[]),
    f("RWS10 Unreg", "V", 8, false, 0.4, 164, &[]),
    f("RWS20 Unreg", "V", 8, false, 0.4, 164, &[]),
    f("RWS30 Unreg", "V", 8, false, 0.4, 164, &[]),
    f("RWS00 Unreg", "mA", 8, false, 12.0, 5461, &[]),
    f("RWS10 Unreg", "mA", 8, false, 12.0, 5461, &[]),
    f("RWS20 Unreg", "mA", 8, false, 12.0, 5461, &[]),
    f("RWS30 Unreg", "mA", 8, false, 12.0, 5461, &[]),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Block data of frame #22 as received on 2026-12-31 by SatNOGS station 3282 
    fn real() -> Vec<Block> {
        let h = "0501001600100832c9269a04144cc300a0c8f6004c32c9263d02090903186600100832c9269a000d5c00015505e0000f00000000000da9aa8d7200050832c9269a02284c010e62667c9200470332c9269a068f500007f51ffffbb90f000871240008f0fd05f2006e01c0ffb00026001a001bffc90059fffa000000000000ffb10020001c08b7f65207780d280b67ea20214fffc9000000000000e84c00010832c9269a0a0c4cbb9dffffffffffffffffffffffff";
        h.as_bytes().chunks(36).map(|c| Block { data: std::array::from_fn(|i| u8::from_str_radix(std::str::from_utf8(&c[2 * i..2 * i + 2]).unwrap(), 16).unwrap()), crc_ok: true, bit_errors: 0 }).collect()
    }

    #[test]
    fn a_frame_from_the_air() {
        let p = from_blocks(&real());
        let eps = p.iter().find(|p| p.kind == 13).expect("EPS packet");
        assert_eq!(eps.node_name(), "EPS 0");
        let v = eps.values();
        let get = |n: &str| v.iter().find(|v| v.0 == n).unwrap_or_else(|| panic!("{n}: {v:?}")).1.clone();
        assert_eq!(get("PCU A sum point voltage"), "16.6 V");
        assert_eq!(get("Pwr into the system"), "13 W");
        assert_eq!(eps.unix() as u64 / 86_400, 20_818); // 2026-12-31
        // a bad block costs its packets only
        let mut b = real();
        b[1].crc_ok = false;
        assert!(!from_blocks(&b).is_empty() && from_blocks(&b).len() < p.len());
    }
}

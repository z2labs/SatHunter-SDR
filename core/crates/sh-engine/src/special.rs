//! Decoders that belong to one family of satellites, chosen by the satellite: HADES-SA (AMSAT-EA)
//! and Mobitex-NX (TECHNOSAT and other satellites of TU Berlin).
use crate::*;
use sh_dsp::{hades, mobitex, technosat};

pub enum Decoder {
    Hades(Box<hades::HadesDecoder>),
    Mobitex(Box<mobitex::MobitexDecoder>),
}

pub struct Special {
    rate: f64,
    count: u64,
    d: Decoder,
}

/// Room for 4k8 with the dongle's offset
const BW: f64 = 16_000.0;

pub fn label(name: &str) -> Option<&'static str> {
    match name {
        "hades" => Some("HADES 200 / 800"),
        "mobitex" => Some("Mobitex-NX 4k8"),
        _ => None,
    }
}

/// The decoder a downlink needs. SatNOGS gives no usable mode for them ("GENESIS FSK", "GMSK").
pub fn name_for(t: &sh_sat::Transmitter) -> Option<&'static str> {
    let m = t.mode.to_uppercase();
    if !(m.contains("FSK") || m.contains("MSK") || m.contains("MOBITEX")) {
        return None;
    }
    match t.norad {
        68446 => Some("hades"),
        // TECHNOSAT, TUBIN, BEESAT-9
        42829 | 48900 | 44412 => Some("mobitex"),
        _ => None,
    }
}

pub fn set(i: &Inner, name: &str) {
    let widen = {
        let mut c = lock(&i.cfg);
        c.special = name.into();
        !name.is_empty() && c.mode == "NFM" && c.bw < BW
    };
    if widen {
        lock(&i.cfg).bw = BW;
        i.bump_params(|p| p.bw = BW);
    }
    *lock(&i.special) = None;
}

pub fn feed(i: &Inner, iq: &[sh_dsp::Complex32], rate: f64, vfo_hz: f64) {
    let name = lock(&i.cfg).special.clone();
    if iq.is_empty() || label(&name).is_none() {
        return;
    }
    let mut g = lock(&i.special);
    if g.as_ref().is_none_or(|s| (s.rate - rate).abs() > 1.0) {
        let d = if name == "hades" { Decoder::Hades(Box::new(hades::HadesDecoder::new(rate))) } else { Decoder::Mobitex(Box::new(mobitex::MobitexDecoder::new(rate))) };
        *g = Some(Special { rate, count: 0, d });
    }
    let Some(s) = g.as_mut() else { return };
    let frames = decode(&mut s.d, iq);
    s.count += frames.len() as u64;
    drop(g);
    if frames.is_empty() {
        return;
    }
    let mut q = lock(&i.aprs_frames);
    for mut f in frames {
        q.0 += 1;
        f["n"] = q.0.into();
        f["time"] = now_unix().into();
        f["freq_hz"] = vfo_hz.into();
        // not for the SatNOGS DB until it is known in what form it wants them
        f["local"] = true.into();
        q.1.push_back(f);
    }
    while q.1.len() > 200 {
        q.1.pop_front();
    }
}

/// Frames as the decoder list wants them, without number and time
fn decode(d: &mut Decoder, iq: &[sh_dsp::Complex32]) -> Vec<Value> {
    let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let join = |v: Vec<(String, String)>| v.iter().filter(|v| v.1 != "-").map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("; ");
    match d {
        Decoder::Hades(d) => {
            d.process(iq);
            // voice frames have no checksum: not in the list
            d.frames
                .drain(..)
                .filter(|f| !matches!(f.check, hades::Check::Sequence))
                .map(|f| {
                    let info = join(f.values());
                    json!({ "modem": "hades", "baud": f.baud, "src": "HADES-SA", "dst": "", "raw": hex(&f.data), "info": info,
                        "tnc2": format!("[HADES {} Bd, type {}, {} B] {info}", f.baud, f.kind, f.data.len()) })
                })
                .collect()
        }
        Decoder::Mobitex(d) => {
            d.process(iq);
            d.frames
                .drain(..)
                .map(|f| {
                    let sat = mobitex::satellite(&f.callsign).unwrap_or("?");
                    let p = if f.callsign == "DP0TBA" { technosat::packets(&f) } else { Vec::new() };
                    let info = p.iter().filter(|p| !p.values().is_empty()).map(|p| format!("{} ({}): {}", p.name().unwrap_or("?"), p.node_name(), join(p.values()))).collect::<Vec<_>>().join(" | ");
                    json!({ "modem": "mobitex", "baud": f.baud, "src": f.callsign, "dst": "", "raw": f.hex().replace(' ', ""), "info": info,
                        "tnc2": format!("[{sat} {} of {} blocks good, {} packets] {info}", f.blocks_ok(), f.blocks.len(), p.len()) })
                })
                .collect()
        }
    }
}

pub fn status(i: &Inner, name: &str) -> Value {
    json!({ "on": !name.is_empty(), "name": name, "label": label(name).unwrap_or(""), "count": lock(&i.special).as_ref().map(|s| s.count).unwrap_or(0) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chosen_by_the_satellite() {
        let t = |norad, mode: &str| serde_json::from_value::<sh_sat::Transmitter>(json!({
            "uuid": "", "description": "", "kind": "", "mode": mode, "service": "", "status": "active", "down_low": 435.95e6, "down_high": 0.0,
            "baud": 4800.0, "alive": true, "invert": false, "norad": norad })).unwrap();
        assert_eq!(name_for(&t(68446, "GENESIS FSK")), Some("hades"));
        assert_eq!(name_for(&t(42829, "GMSK")), Some("mobitex"));
        assert_eq!(name_for(&t(42829, "CW")), None);
        assert_eq!(name_for(&t(40974, "FSK")), None);
        assert!(satnogs::sendable(&json!({ "raw": "00112233445566778899", "local": true })).is_none());
    }
}

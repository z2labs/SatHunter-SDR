//! Settings kept between runs (JSON in the app's data folder).

use serde::{Deserialize, Serialize};
use sh_sat::{Filter, Station};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub source: String,
    pub center_hz: f64,
    pub vfo_hz: f64,
    pub mode: String,
    pub bw: f64,
    pub rate: f64,
    pub gain: Option<f32>,
    pub fft_size: usize,
    pub fps: f64,
    pub squelch: Option<f32>,
    pub station: Station,
    pub follow_gps: bool,
    pub filter: Filter,
    pub favourites: BTreeSet<u64>,
    /// Refresh the satellite data when older than this (days, 0 = never)
    pub update_days: f64,
    pub step_hz: f64,
    pub auto_demod: bool,
    pub selected: Option<u64>,
    pub selected_tx: Option<String>,
    /// Kept for old config files; the demo source no longer starts by itself
    pub demo_when_no_device: bool,
    /// Switch to an SDR when one is plugged in
    pub usb_autostart: bool,
    /// VFO stays in the middle of the span, tuning moves the hardware
    pub center_tuning: bool,
    /// Power an LNA / active antenna through the RTL-SDR input (4.5 V)
    pub bias_tee: bool,
    /// Receiver crystal error, ppm (RTL-SDR); read it off a known signal, e.g. a beacon
    pub ppm: f64,
    /// Decimation of the receiver stream: 1 (off), 2, 4, 8
    pub decimation: usize,
    /// Debug mode: the lab link (measurements over the LAN) is on
    pub debug_mode: bool,
    /// Lab link PIN (4-8 digits); empty = a new random PIN every time
    pub lab_pin: String,
    /// APRS / AX.25 decoder (AFSK 1200) on the demodulated audio
    pub aprs: bool,
    /// Decoder plugins (Luau) get the decoded frames
    pub plugins: bool,
    /// SSTV decoder (Robot 36, PD120) on the demodulated audio
    pub sstv: bool,
    /// 9600 bd G3RUH FSK decoder on the FM discriminator (needs NFM 15-25 kHz)
    pub fsk9k6: bool,
    /// Its bit rate (9600 by default; set from the satellite's SatNOGS downlink when auto demod is on)
    pub fsk_baud: f64,
    /// LoRa decoder (its own channel around the VFO, as wide as the LoRa bandwidth)
    pub lora: bool,
    /// Its settings (from the satellite's SatNOGS downlink when auto demod is on): spreading
    /// factor 7-12, bandwidth Hz, coding rate 1-4 (= 4/5 .. 4/8), sync word
    pub lora_sf: u8,
    pub lora_bw: f64,
    pub lora_cr: u8,
    pub lora_sync: u8,
    /// HUNITY / MRC-100 / SMOG RA FEC decoder (all four bit rates at once) on the channel IQ
    pub smog: bool,
    /// Its framing: "MRC-100" (HUNITY, MRC-100), "SMOG-1", "SMOG-P" (SMOG-P, ATL-1)
    pub smog_variant: String,
    /// BPSK decoder (Costas loop, Gardner clock) on the channel IQ
    pub bpsk: bool,
    /// Its symbol rate
    pub bpsk_baud: f64,
    /// Its framing: "G3RUH" (AX.25 G3RUH: CRIMSON-1), "CCSDS-DIFF" (CCSDS concatenated,
    /// differential, conventional RS: ASRTU-1), "CCSDS" (CCSDS concatenated, dual-basis RS)
    pub bpsk_framing: String,
    /// GomSpace AX100 "ASM + Golay" burst decoder (FORESAIL-1p) on the channel IQ
    pub ax100: bool,
    /// Its bit rate
    pub ax100_baud: f64,
    /// USP decoder (SPUTNIX / Geoscan GMSK telemetry, all four bit rates at once) on the channel IQ
    pub usp: bool,
    /// Decoder of one family of satellites on the channel IQ: "hades" (HADES-SA), "mobitex"
    /// (TECHNOSAT and the other TU Berlin satellites) or none
    pub special: String,
    /// Geoscan burst decoder on the channel IQ: 9k6 CC1125 framing (GEOSCAN-EDELVEIS,
    /// Geoscan-1 .. -6 ...) or, at 38k4, Hors 1's convolutionally coded frames
    pub geoscan: bool,
    /// Its bit rate (38 400: the Hors 1 framing)
    pub geoscan_baud: f64,
    /// Look for signals in the whole span and decode them beside the tuned satellite
    pub whole_band: bool,
    /// Send the decoded frames to SatNOGS DB (off unless the user switches it on)
    pub satnogs: bool,
    /// The callsign or station name they are sent under
    pub satnogs_source: String,
    /// Satellites (NORAD ids) whose frames are not sent
    pub satnogs_skip: Vec<u64>,
    /// Another server (tests); empty = SatNOGS DB
    pub satnogs_url: String,
    /// Terrestrial APRS mode: fixed frequency, no Doppler tracking, the generic APRS plugins
    /// (for testing the decoder and the map on the local APRS network)
    pub ground_aprs: bool,
    /// Its frequency: 144.800 MHz (Europe), 144.390 (North America), 145.175 (Australia) ...
    pub ground_aprs_hz: f64,
    /// Noise blanker on the wideband IQ (impulses well over the average power are zeroed)
    pub nb: bool,
    /// Its threshold, dB over the running average power
    pub nb_threshold_db: f32,
    /// Automatic notches on stationary (terrestrial) carriers in and near the channel, never on
    /// the satellite's predicted frequency
    pub auto_notch: bool,
    /// Manual notches, absolute Hz
    pub notches: Vec<f64>,
    /// Last VFO frequency per source ("demo", "rtl", "esp", "s31", "hackrf")
    pub freqs: std::collections::BTreeMap<String, f64>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            source: "demo".into(),
            center_hz: 100.0e6,
            vfo_hz: 100.0e6,
            mode: "WFM".into(),
            bw: 180_000.0,
            rate: 2_400_000.0,
            gain: None,
            fft_size: 8192,
            fps: 30.0,
            squelch: None,
            station: Station::default(),
            follow_gps: true,
            filter: Filter::default(),
            favourites: BTreeSet::new(),
            update_days: 1.0,
            step_hz: 10.0,
            auto_demod: true,
            selected: None,
            selected_tx: None,
            demo_when_no_device: false,
            usb_autostart: true,
            center_tuning: false,
            bias_tee: false,
            ppm: 0.0,
            decimation: 1,
            debug_mode: false,
            lab_pin: "1027".into(),
            aprs: false,
            plugins: true,
            sstv: false,
            fsk9k6: false,
            fsk_baud: 9600.0,
            lora: false,
            lora_sf: 10,
            lora_bw: 250_000.0,
            lora_cr: 1,
            lora_sync: 0x12,
            smog: false,
            smog_variant: "MRC-100".into(),
            bpsk: false,
            bpsk_baud: 2400.0,
            bpsk_framing: "G3RUH".into(),
            ax100: false,
            ax100_baud: 9600.0,
            usp: false,
            special: String::new(),
            geoscan: false,
            geoscan_baud: 9600.0,
            whole_band: false,
            satnogs: false,
            satnogs_source: String::new(),
            satnogs_skip: Vec::new(),
            satnogs_url: String::new(),
            ground_aprs: false,
            ground_aprs_hz: 144.800e6,
            nb: true,
            nb_threshold_db: 12.0,
            auto_notch: true,
            notches: Vec::new(),
            freqs: Default::default(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Config {
        std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Ok(t) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.part");
            if std::fs::write(&tmp, t).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            }
        }
    }
}

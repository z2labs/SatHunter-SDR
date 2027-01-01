//! SatHunterSDR engine: owns the source, the DSP thread, the satellite tracker and the settings.
//! The UI (Android today, desktop later) talks to it with JSON commands and pulls spectrum rows
//! and audio. Nothing in here panics on bad input; errors come back as {"ok": false, "error"}.

#![recursion_limit = "256"]

pub mod config;
mod geoscan;
mod field;
mod lab;
mod load;
mod sysstats;
mod whole;
mod satnogs;
mod special;
mod plugins;
pub mod record;
pub mod sat;

use config::Config;
use sat::{Other, SatState};
use serde::Deserialize;
use serde_json::{json, Value};
use sh_dsp::demod::{Demodulator, Mode};
use sh_dsp::spectrum::Spectrum;
use sh_sat::orbit::Station;
use sh_sat::tracker::{demod_for, waiting_for_aos};
use sh_sat::{locator, Filter};
use sh_sources::demo::{sat_slot, DemoSource};
use sh_sources::{SatSignal, SharedSatSignal, SignalKind, Sink, Source};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const AUDIO_MAX: usize = 48_000; // 1 s
const ROWS_MAX: usize = 64;

pub fn now_unix() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Lock that survives a panic in another thread (the data is still usable for a receiver).
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the DSP thread should do; `version` changes on every edit.
#[derive(Debug, Clone)]
struct DspParams {
    version: u64,
    mode: Mode,
    bw: f64,
    vfo_hz: f64,
    /// Doppler tracking: the VFO moves on at this rate (Hz/s) from `vfo_at`, so the tone glides
    /// between the control ticks instead of stepping (lab 2026-11-04: 24-35 Hz steps every 200 ms
    /// at the closest point of a LEO pass broke the CW decoding)
    vfo_rate: f64,
    vfo_at: Instant,
    fft_size: usize,
    fps: f64,
    squelch: Option<f32>,
    /// Interference suppression (see sh_dsp::rfi)
    nb: bool,
    nb_threshold_db: f32,
    auto_notch: bool,
    notches: Vec<f64>,
}

/// What the interference suppression is doing (for the status)
#[derive(Debug, Default, Clone)]
struct RfiOut {
    /// share of the samples blanked over the last second, %
    blanked_pct: f64,
    blanked: u64,
    impulses: u64,
    /// active notches: (absolute Hz, manual, dB over the floor)
    notches: Vec<(f64, bool, f32)>,
    /// stationary carriers seen near the channel (notched or protected)
    carriers: Vec<(f64, f32)>,
}

#[derive(Debug, Default)]
struct DspOut {
    level_db: f32,
    bins: usize,
    center_hz: f64,
    rate: f64,
    /// the source sends separate snapshots (ESP32 bursts): spectrum only, no audio
    gapped: bool,
    rfi: RfiOut,
}

#[derive(Debug, Clone, serde::Serialize)]
struct FlashState {
    stage: String,
    progress: f32,
    error: Option<String>,
    done: bool,
}

enum Work {
    Download,
    Recalc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
struct UsbDev {
    kind: &'static str,
    vid: u16,
    pid: u16,
    fd: Option<i32>,
    blog_v4: bool,
}

struct Inner {
    devices: Mutex<Vec<UsbDev>>,
    /// what the ESP-SDR board on the Serial/JTAG port is (asked when it is plugged in)
    esp_profile: Mutex<Option<sh_sources::esp::EspProfile>>,
    /// firmware install in progress / last result
    esp_flash: Mutex<Option<FlashState>>,
    flashing: AtomicBool,
    /// an ESP32 is plugged in but no ESP-SDR firmware answers (offer an install)
    esp_unknown: AtomicBool,
    /// counts ESP32 plug-in events (the flasher waits for the board to come back)
    esp_gen: AtomicU64,
    /// Recent ESP plug-in times: a board that keeps reconnecting (power) is left alone
    esp_attaches: Mutex<VecDeque<Instant>>,
    esp_unstable: AtomicBool,
    /// A probe thread has the board open (a firmware install waits for it)
    esp_probing: AtomicBool,
    dir: PathBuf,
    cfg: Mutex<Config>,
    source: Mutex<Option<Box<dyn Source>>>,
    params: Mutex<DspParams>,
    out: Mutex<DspOut>,
    /// FFT rows with the centre frequency and sample rate they were taken at
    rows: Mutex<VecDeque<(f64, f64, Vec<f32>)>>,
    audio: Mutex<VecDeque<f32>>,
    sat: Mutex<SatState>,
    sat_signal: SharedSatSignal,
    dsp_thread: Mutex<Option<JoinHandle<()>>>,
    dropped: Mutex<Option<Arc<AtomicU64>>>,
    running: AtomicBool,
    /// Decimation the running source applies (1 = none): the span is rate / decim
    decim: std::sync::atomic::AtomicUsize,
    /// Update requests (lab link / UI): the app reacts when the counter changes
    update_req: Mutex<(u64, bool)>,
    /// Lab link screenshots: the app grabs its window when `screenshot_req` grows and writes it
    /// to `<dir>/lab_screen.jpg`, then reports `screenshot_done`
    pub(crate) screenshot_req: AtomicU64,
    battery: Mutex<Option<Value>>,
    /// Version and build of the app around this core (the core has a version number of its own)
    app: Mutex<Option<(String, String)>>,
    pub(crate) screenshot_done: AtomicU64,
    /// APRS: the decoder (when on) and the frames decoded so far (total count, last ones)
    aprs: Mutex<Option<sh_dsp::afsk::AfskDecoder>>,
    aprs_frames: Mutex<(u64, VecDeque<Value>)>,
    /// Decoder plugins, loaded on first use (lock after aprs / aprs_frames, never before)
    plugins: Mutex<Option<plugins::Host>>,
    /// SSTV: the decoder (when on) and the finished pictures (total count, the last few)
    sstv: Mutex<Option<sh_dsp::sstv::SstvDecoder>>,
    /// 9600 bd G3RUH decoder (its frames join the AX.25 list and the plugins)
    fsk: Mutex<Option<sh_dsp::fsk9600::G3ruhDecoder>>,
    /// Non-AX.25 frames waiting for a second one of their kind (confirm_raw)
    fsk_unsure: Mutex<VecDeque<sh_dsp::fsk9600::RawFrame>>,
    /// Second try at the same signal with the sequence detector, on a thread of its own
    fsk_seq: Mutex<Option<FskSeq>>,
    seq_load: Arc<load::SeqLoad>,
    load: Mutex<load::Load>,
    /// Network and storage from the app, and when it came (sysstats)
    device: Mutex<(f64, Value)>,
    sys: Mutex<sysstats::SysStats>,
    satnogs: Mutex<satnogs::Satnogs>,
    /// Frames given out in the last seconds: the two detectors find mostly the same ones
    fsk_recent: Mutex<VecDeque<(f64, Vec<u8>)>>,
    /// LoRa decoder with its own mixer (frames join the same list)
    lora: Mutex<Option<LoraRx>>,
    /// the receiver's rate is below the LoRa bandwidth (ESP boards): the decoder cannot run
    lora_low: AtomicBool,
    /// (carrier Hz, Doppler Hz the tracker removes) for the LoRa decoder's chip-rate correction
    lora_rf: Mutex<(f64, f64)>,
    /// HUNITY / MRC-100 / SMOG RA decoder (its frames join the same list)
    smog: Mutex<Option<sh_dsp::smog::SmogDecoder>>,
    /// BPSK decoder (frames join the same list)
    bpsk: Mutex<Option<sh_dsp::bpsk::BpskDecoder>>,
    /// AX100 ASM + Golay burst decoder (FORESAIL-1p; frames join the same list)
    ax100: Mutex<Option<sh_dsp::fsk9600::FskIqDecoder>>,
    /// USP decoder (SPUTNIX / Geoscan GMSK, its frames join the same list)
    usp: Mutex<Option<sh_dsp::usp::UspDecoder>>,
    whole: Mutex<Option<whole::Whole>>,
    /// Geoscan burst decoder: 9k6 CC1125 framing or Hors 1's 38k4 (frames join the same list)
    geoscan: Mutex<Option<sh_dsp::fsk9600::FskIqDecoder>>,
    /// Hors 1's telemetry out of the 38k4 frames, and when its last whole block came (unix time)
    hors: Mutex<(f64, sh_dsp::hors::HorsTelemetry)>,
    /// Telemetry and pictures out of the Geoscan 9k6 frames
    geoscan_out: Mutex<geoscan::Geoscan>,
    /// HADES-SA or Mobitex-NX decoder (frames join the same list)
    special: Mutex<Option<special::Special>>,
    /// bit rate SatNOGS lists for the USP downlink (the panel's label until a frame comes)
    usp_tx_baud: Mutex<f64>,
    sstv_pics: Mutex<(u64, VecDeque<sh_dsp::sstv::SstvImage>)>,
    quit: AtomicBool,
    time_shift: Mutex<(f64, f64)>, // (seconds added to the clock, LOS of the simulated pass)
    work: Mutex<Sender<Work>>,
    messages: Mutex<VecDeque<String>>,
    /// IQ recording in progress
    recorder: Mutex<Option<record::Recorder>>,
    field: Mutex<Option<field::FieldTest>>,
    /// Lab link (debug mode): server state, and what the DSP hands it
    lab: Mutex<Option<lab::Lab>>,
    tap: Mutex<lab::Tap>,
    lab_on: AtomicBool,
}

impl Inner {
    fn sim_now(&self) -> f64 {
        now_unix() + lock(&self.time_shift).0
    }

    fn note(&self, s: impl Into<String>) {
        let s = s.into();
        log::info!("{s}");
        let mut m = lock(&self.messages);
        m.push_back(s);
        while m.len() > 200 {
            m.pop_front();
        }
    }

    fn save(&self) {
        let c = lock(&self.cfg).clone();
        c.save(&self.dir.join("config.json"));
    }

    fn bump_params(&self, f: impl FnOnce(&mut DspParams)) {
        let mut p = lock(&self.params);
        f(&mut p);
        p.version += 1;
    }
}

pub struct Engine {
    inner: Arc<Inner>,
    threads: Vec<JoinHandle<()>>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum Cmd {
    Start,
    Stop,
    /// Tune the VFO (absolute Hz); the hardware follows when needed
    Tune { hz: f64 },
    /// Hardware centre frequency
    Center { hz: f64 },
    Mode { mode: String, bw: Option<f64> },
    Bandwidth { hz: f64 },
    Gain { db: Option<f32> },
    /// 4.5 V on the antenna input for an LNA (RTL-SDR)
    BiasTee { on: bool },
    /// Receiver frequency correction, ppm
    Ppm { ppm: f64 },
    /// Decimate the receiver stream by 1, 2, 4 or 8 (restarts the source)
    Decimation { factor: usize },
    Rate { hz: f64 },
    Fft { size: usize },
    Squelch { db: Option<f32> },
    Station { lat: f64, lon: f64, alt_m: Option<f64> },
    Locator { loc: String },
    Gps { lat: f64, lon: f64, alt_m: f64 },
    FollowGps { on: bool },
    Filter { filter: Filter },
    Favourite { norad: u64, on: bool },
    SatUpdate,
    SatSelect { norad: u64, tx: Option<String> },
    SatTrack { on: bool },
    SatResetOffset,
    Simulate,
    RealTime,
    StepHz { hz: f64 },
    AutoDemod { on: bool },
    /// Keep the VFO in the middle: tuning moves the hardware (like SDR++ "Center Tuning")
    CenterTuning { on: bool },
    SatList,
    SatDetail,
    Status,
    Messages,
    Config,
    /// Android: a USB SDR was plugged in and permitted (fd from UsbDeviceConnection)
    UsbAttach { fd: Option<i32>, vid: u16, pid: u16, product: Option<String> },
    UsbDetach { vid: u16, pid: u16 },
    /// Choose the source: demo, rtl, esp
    Source { id: String },
    /// Install the bundled ESP-SDR firmware (<app dir>/espfw/<profile>/) on the ESP32 on the
    /// Serial/JTAG port; progress in status.esp.flash
    EspFlash,
    /// The file name a recording started now would get
    RecordName,
    /// Start recording IQ: into `dir` (a folder), or into `fd` (Android: an opened Downloads
    /// entry, the engine takes it over); `name` as given by record_name
    RecordStart { dir: Option<String>, fd: Option<i32>, name: Option<String> },
    /// Stop recording; returns the metadata written into the file
    RecordStop,
    /// Debug mode on / off: the lab link on the LAN (remembered)
    DebugMode { on: bool },
    /// Lab link without changing the setting (tests)
    LabStart { port: Option<u16> },
    /// Fixed lab PIN (4-8 digits), empty = random each time
    LabPin { pin: String },
    /// The device's offset from UTC in minutes (local time in the lab log)
    UtcOffset { minutes: i32 },
    /// The app has written `<dir>/lab_screen.jpg` for screenshot request `n`
    ScreenshotDone { n: u64 },
    /// The phone's battery, from the app every 10 s: in the status, the field test log and the lab log
    /// (`thermal`: Android's 0 none ... 3 severe, the phone slows down ... 6 shutdown)
    Battery { pct: f64, volts: f64, temp_c: f64, charging: bool, thermal: Option<i64> },
    /// The phone's network and free storage, from the app every 10 s: `net` = {wifi, rssi_dbm, channel,
    /// link_down_mbps, link_up_mbps (the radio link's rate), down_kbps, up_kbps (this app's traffic),
    /// ping_ms, loss_pct (to the router)}
    Device { net: Value, storage_free_mb: Option<f64> },
    /// Decoded frames to SatNOGS DB: on / off, the callsign or station name, satellites left out
    Satnogs { on: Option<bool>, source: Option<String>, skip: Option<Vec<u64>>, url: Option<String> },
    /// System statistics of the last `hours` in at most `points` steps
    SysStats { hours: f64, points: Option<usize> },
    /// Which app this is, from the app at its start: in the status, the recordings and the lab log
    App { version: String, rev: String },
    LabStop,
    /// APRS / AX.25 decoder (AFSK 1200 on the FM audio) on / off (remembered)
    Aprs { on: bool },
    /// Forget the decoded APRS frames
    AprsClear,
    /// Terrestrial APRS mode: on = Doppler tracking off, NFM 12.5 kHz on `hz` (default the last
    /// one, 144.800 MHz), the APRS decoder on; off = back to the satellites (tracking on)
    GroundAprs { on: bool, hz: Option<f64> },
    /// Decoder plugins on / off
    Plugins { on: bool },
    /// Plugin output after number `since` (text lines, values, map pins)
    PluginOut { since: Option<u64> },
    /// SSTV decoder on / off
    Sstv { on: bool },
    /// G3RUH FSK decoder on / off, optionally at another bit rate (default 9600)
    Fsk9k6 { on: bool, baud: Option<f64> },
    /// LoRa decoder on / off; optional settings: spreading factor 7-12, bandwidth (Hz), coding
    /// rate 1-4 (4/5 .. 4/8) or 5-8, sync word (0x12 amateur satellites, 0x34 LoRaWAN, 0 any)
    Lora { on: bool, sf: Option<u8>, bw: Option<f64>, cr: Option<u8>, sync_word: Option<u8> },
    /// HUNITY / MRC-100 / SMOG decoder on / off, optionally another framing ("MRC-100",
    /// "SMOG-1", "SMOG-P")
    Smog { on: bool, variant: Option<String> },
    /// BPSK decoder on / off, optionally another symbol rate and framing ("G3RUH",
    /// "CCSDS-DIFF", "CCSDS")
    Bpsk { on: bool, baud: Option<f64>, framing: Option<String> },
    /// AX100 "ASM + Golay" burst decoder (FORESAIL-1p) on / off, optionally another bit rate
    Ax100 { on: bool, baud: Option<f64> },
    /// USP decoder (SPUTNIX / Geoscan GMSK telemetry: UmKA-1, CubeSX-HSE, VIZARD ...) on / off
    Usp { on: bool },
    /// Decoder of one family of satellites: "hades" (HADES-SA), "mobitex" (TECHNOSAT, TUBIN ...), "" off
    Special { name: String },
    /// Decode what else is in the span, beside the tuned satellite
    WholeBand { on: bool },
    /// Geoscan burst decoder on / off, optionally another bit rate (9600: CC1125 framing of
    /// GEOSCAN-EDELVEIS, Geoscan-1 .. -6 ...; 38400: Hors 1)
    Geoscan { on: bool, baud: Option<f64> },
    /// Field test: log, channel IQ and screenshots of a live pass into `<dir>/<name>/`
    FieldStart { dir: String, name: Option<String> },
    FieldStop,
    /// Where the app should put the next field-test screenshot (null when no field test runs)
    FieldScreen,
    /// A picture as base64 RGB: the one being received (`current`) or the last finished one
    SstvImage { current: Option<bool> },
    /// The Geoscan picture being received, or the selected satellite's last one
    GeoscanImage,
    /// Interference suppression: noise blanker on / off and its threshold (dB over the average
    /// power), automatic notches on stationary carriers on / off (remembered)
    Rfi { nb: Option<bool>, nb_threshold_db: Option<f32>, auto_notch: Option<bool> },
    /// A manual notch at this absolute frequency (Hz)
    NotchAdd { hz: f64 },
    /// Remove the manual notch nearest to `hz` (within 2 kHz)
    NotchRemove { hz: f64 },
    /// Remove all manual notches
    NotchClear,
    /// Ask the app to look for a newer release on GitHub and offer it (the app shows the
    /// system install dialog; Android does not allow a silent install)
    Update { prerelease: Option<bool> },
}

impl Engine {
    pub fn new(dir: &Path) -> Engine {
        let _ = std::fs::create_dir_all(dir);
        let cfg = Config::load(&dir.join("config.json"));
        let mode = Mode::parse(&cfg.mode).unwrap_or(Mode::Wfm);
        let (wtx, wrx) = channel();
        let inner = Arc::new(Inner {
            dir: dir.to_path_buf(),
            params: Mutex::new(DspParams {
                version: 1,
                mode,
                bw: cfg.bw,
                vfo_hz: cfg.vfo_hz,
                vfo_rate: 0.0,
                vfo_at: Instant::now(),
                fft_size: cfg.fft_size,
                fps: cfg.fps,
                squelch: cfg.squelch,
                nb: cfg.nb,
                nb_threshold_db: cfg.nb_threshold_db,
                auto_notch: cfg.auto_notch,
                notches: cfg.notches.clone(),
            }),
            out: Mutex::new(DspOut::default()),
            rows: Mutex::new(VecDeque::new()),
            audio: Mutex::new(VecDeque::new()),
            sat: Mutex::new(SatState::default()),
            sat_signal: sat_slot(),
            source: Mutex::new(None),
            dsp_thread: Mutex::new(None),
            dropped: Mutex::new(None),
            running: AtomicBool::new(false),
            decim: std::sync::atomic::AtomicUsize::new(1),
            update_req: Mutex::new((0, true)),
            screenshot_req: AtomicU64::new(0),
            battery: Mutex::new(None),
            app: Mutex::new(None),
            screenshot_done: AtomicU64::new(0),
            aprs: Mutex::new(None),
            aprs_frames: Mutex::new((0, VecDeque::new())),
            plugins: Mutex::new(None),
            sstv: Mutex::new(None),
            fsk: Mutex::new(None),
            fsk_unsure: Mutex::new(VecDeque::new()),
            fsk_seq: Mutex::new(None),
            seq_load: Arc::default(),
            load: Mutex::default(),
            device: Mutex::new((0.0, Value::Null)),
            sys: Mutex::new(sysstats::SysStats::open(dir, now_unix())),
            satnogs: Mutex::new(satnogs::Satnogs::open(dir)),
            fsk_recent: Mutex::new(VecDeque::new()),
            lora: Mutex::new(None),
            lora_low: AtomicBool::new(false),
            lora_rf: Mutex::new((0.0, 0.0)),
            smog: Mutex::new(None),
            bpsk: Mutex::new(None),
            ax100: Mutex::new(None),
            usp: Mutex::new(None),
            special: Mutex::new(None),
            whole: Mutex::new(None),
            geoscan: Mutex::new(None),
            hors: Mutex::new(Default::default()),
            geoscan_out: Mutex::new(geoscan::Geoscan::new(dir)),
            usp_tx_baud: Mutex::new(0.0),
            sstv_pics: Mutex::new((0, VecDeque::new())),
            quit: AtomicBool::new(false),
            time_shift: Mutex::new((0.0, 0.0)),
            work: Mutex::new(wtx),
            messages: Mutex::new(VecDeque::new()),
            recorder: Mutex::new(None),
            field: Mutex::new(None),
            lab: Mutex::new(None),
            tap: Mutex::new(lab::Tap::default()),
            lab_on: AtomicBool::new(false),
            devices: Mutex::new(Vec::new()),
            esp_profile: Mutex::new(None),
            esp_flash: Mutex::new(None),
            flashing: AtomicBool::new(false),
            esp_unknown: AtomicBool::new(false),
            esp_gen: AtomicU64::new(0),
            esp_attaches: Mutex::new(VecDeque::new()),
            esp_unstable: AtomicBool::new(false),
            esp_probing: AtomicBool::new(false),
            cfg: Mutex::new(cfg),
        });
        {
            let c = lock(&inner.cfg);
            let mut s = lock(&inner.sat);
            s.tracker.step_hz = c.step_hz;
        }
        let mut threads = Vec::new();
        let i1 = inner.clone();
        if let Ok(t) = std::thread::Builder::new().name("sat-worker".into()).spawn(move || sat_worker(i1, wrx)) {
            threads.push(t);
        }
        let i2 = inner.clone();
        if let Ok(t) = std::thread::Builder::new().name("control".into()).spawn(move || control(i2)) {
            threads.push(t);
        }
        if lock(&inner.cfg).debug_mode {
            if let Err(e) = lab::start(&inner, None) {
                inner.note(e);
            }
        }
        Engine { inner, threads }
    }

    /// Run a JSON command; always returns JSON.
    pub fn command(&self, json: &str) -> String {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match serde_json::from_str::<Cmd>(json) {
            Ok(c) => self.run(c),
            Err(e) => Err(format!("bad command: {e}")),
        }));
        let v = match r {
            Ok(Ok(v)) => {
                let mut v = if v.is_object() { v } else { json!({ "value": v }) };
                v["ok"] = json!(true);
                v
            }
            Ok(Err(e)) => json!({ "ok": false, "error": e }),
            Err(_) => json!({ "ok": false, "error": "internal error" }),
        };
        v.to_string()
    }

    /// Copy new spectrum rows (oldest first) into `out`, and each row's centre frequency and
    /// sample rate into `meta` (2 values per row, when it has room). Returns (rows, bins per row).
    pub fn spectrum_rows(&self, out: &mut [f32], meta: &mut [f64]) -> (usize, usize) {
        let mut q = lock(&self.inner.rows);
        let Some(bins) = q.front().map(|r| r.2.len()) else { return (0, 0) };
        let mut n = 0;
        while let Some((c, rate, r)) = q.front() {
            if r.len() != bins || (n + 1) * bins > out.len() || (!meta.is_empty() && 2 * n + 2 > meta.len()) {
                break;
            }
            out[n * bins..(n + 1) * bins].copy_from_slice(r);
            if !meta.is_empty() {
                meta[2 * n] = *c;
                meta[2 * n + 1] = *rate;
            }
            q.pop_front();
            n += 1;
        }
        if n == 0 && bins > out.len() {
            q.pop_front(); // row larger than the caller's buffer: drop it
        }
        (n, bins)
    }

    /// Pull up to out.len() audio samples (48 kHz mono). Returns samples written.
    pub fn audio(&self, out: &mut [f32]) -> usize {
        let mut q = lock(&self.inner.audio);
        let n = out.len().min(q.len());
        for (o, s) in out.iter_mut().zip(q.drain(..n)) {
            *o = s;
        }
        n
    }

    fn run(&self, c: Cmd) -> Result<Value, String> {
        run_cmd(&self.inner, c)
    }
}

/// Run one command (the JSON API: the app, the lab link).
fn run_cmd(i: &Arc<Inner>, c: Cmd) -> Result<Value, String> {
    match c {
        Cmd::Start => {
            start(i)?;
            Ok(json!({}))
        }
        Cmd::Stop => {
            stop(i);
            Ok(json!({}))
        }
        Cmd::Tune { hz } => {
            tune(i, hz)?;
            Ok(json!({ "vfo_hz": lock(&i.cfg).vfo_hz }))
        }
        Cmd::Center { hz } => {
            let (min, max) = lock(&i.source).as_ref().map(|s| (s.info().min_hz, s.info().max_hz)).unwrap_or((0.0, f64::MAX));
            let c = set_center(i, hz.clamp(min, max))?;
            if lock(&i.cfg).center_tuning {
                // Centre tuning: the VFO rides in the middle of the span
                lock(&i.cfg).vfo_hz = c;
                i.bump_params(|p| p.vfo_hz = c);
                return Ok(json!({ "center_hz": c, "vfo_hz": c }));
            }
            // The VFO stays where it is unless it would leave the received span: then it is
            // pushed along at the edge
            let (rate, bw, vfo) = {
                let cfg = lock(&i.cfg);
                (cfg.rate, cfg.bw, cfg.vfo_hz)
            };
            let edge = (rate * 0.45 - bw / 2.0).max(rate * 0.05);
            let v = vfo.clamp(c - edge, c + edge);
            if v != vfo {
                lock(&i.cfg).vfo_hz = v;
                i.bump_params(|p| p.vfo_hz = v);
            }
            Ok(json!({ "center_hz": c, "vfo_hz": v }))
        }
        Cmd::Mode { mode, bw } => {
            let m = Mode::parse(&mode).ok_or("unknown mode")?;
            let bw = bw.unwrap_or(m.default_bw());
            {
                let mut c = lock(&i.cfg);
                c.mode = m.name().into();
                c.bw = bw;
            }
            i.bump_params(|p| {
                p.mode = m;
                p.bw = bw;
            });
            i.save();
            Ok(json!({}))
        }
        Cmd::Bandwidth { hz } => {
            let hz = hz.clamp(100.0, 250_000.0);
            lock(&i.cfg).bw = hz;
            i.bump_params(|p| p.bw = hz);
            i.save();
            Ok(json!({}))
        }
        Cmd::BiasTee { on } => {
            lock(&i.cfg).bias_tee = on;
            if let Some(s) = lock(&i.source).as_mut() {
                if s.has_bias_tee() {
                    s.set_bias_tee(on).map_err(|e| e.to_string())?;
                }
            }
            i.save();
            Ok(json!({}))
        }
        Cmd::Ppm { ppm } => {
            let ppm = ppm.clamp(-200.0, 200.0);
            lock(&i.cfg).ppm = ppm;
            if let Some(s) = lock(&i.source).as_mut() {
                s.set_ppm(ppm).map_err(|e| e.to_string())?;
            }
            i.save();
            Ok(json!({}))
        }
        Cmd::Gain { db } => {
            lock(&i.cfg).gain = db;
            if let Some(s) = lock(&i.source).as_mut() {
                s.set_gain(db).map_err(|e| e.to_string())?;
            }
            i.save();
            Ok(json!({}))
        }
        Cmd::Decimation { factor } => {
            let f = match factor {
                0 | 1 => 1,
                2 | 3 => 2,
                4..=7 => 4,
                _ => 8,
            };
            let was = i.running.load(Ordering::SeqCst);
            if was {
                stop(i);
            }
            lock(&i.cfg).decimation = f;
            i.save();
            if was {
                start(i)?;
            }
            Ok(json!({ "factor": f }))
        }
        Cmd::Rate { hz } => {
            let was = i.running.load(Ordering::SeqCst);
            if was {
                stop(i);
            }
            lock(&i.cfg).rate = hz;
            i.save();
            if was {
                start(i)?;
            }
            Ok(json!({}))
        }
        Cmd::Fft { size } => {
            let size = size.clamp(256, 16384).next_power_of_two().min(16384);
            lock(&i.cfg).fft_size = size;
            i.bump_params(|p| p.fft_size = size);
            i.save();
            Ok(json!({}))
        }
        Cmd::Squelch { db } => {
            lock(&i.cfg).squelch = db;
            i.bump_params(|p| p.squelch = db);
            i.save();
            Ok(json!({}))
        }
        Cmd::Station { lat, lon, alt_m } => {
            set_station(i, lat, lon, alt_m);
            Ok(json!({}))
        }
        Cmd::Locator { loc } => {
            let (lat, lon) = locator::to_lat_lon(&loc).ok_or("bad locator")?;
            set_station(i, lat, lon, None);
            Ok(json!({ "lat": lat, "lon": lon }))
        }
        Cmd::Gps { lat, lon, alt_m } => {
            let (follow, st) = {
                let c = lock(&i.cfg);
                (c.follow_gps, c.station)
            };
            // Recalculate only for a real move (200 m, 50 m height)
            let dlat = (lat - st.lat) * 111.0;
            let dlon = (lon - st.lon) * 111.0 * lat.to_radians().cos();
            if follow && ((dlat * dlat + dlon * dlon).sqrt() > 0.2 || (alt_m - st.alt_m).abs() > 50.0) {
                set_station(i, lat, lon, Some(alt_m));
            }
            Ok(json!({}))
        }
        Cmd::FollowGps { on } => {
            lock(&i.cfg).follow_gps = on;
            i.save();
            Ok(json!({}))
        }
        Cmd::Filter { filter } => {
            lock(&i.cfg).filter = filter;
            i.save();
            let _ = lock(&i.work).send(Work::Recalc);
            Ok(json!({}))
        }
        Cmd::Favourite { norad, on } => {
            {
                let mut c = lock(&i.cfg);
                if on {
                    c.favourites.insert(norad);
                } else {
                    c.favourites.remove(&norad);
                }
            }
            i.save();
            let _ = lock(&i.work).send(Work::Recalc);
            Ok(json!({}))
        }
        Cmd::SatUpdate => {
            let _ = lock(&i.work).send(Work::Download);
            Ok(json!({}))
        }
        Cmd::SatSelect { norad, tx } => {
            select(i, norad, tx);
            Ok(json!({}))
        }
        Cmd::SatTrack { on } => {
            set_tracking(i, on);
            Ok(json!({}))
        }
        Cmd::SatResetOffset => {
            lock(&i.sat).tracker.reset();
            Ok(json!({}))
        }
        Cmd::Simulate => {
            simulate(i);
            Ok(json!({}))
        }
        Cmd::RealTime => {
            *lock(&i.time_shift) = (0.0, 0.0);
            lock(&i.sat).tracker.reset();
            let _ = lock(&i.work).send(Work::Recalc);
            Ok(json!({}))
        }
        Cmd::StepHz { hz } => {
            let hz = hz.clamp(1.0, 1000.0);
            lock(&i.cfg).step_hz = hz;
            lock(&i.sat).tracker.step_hz = hz;
            i.save();
            Ok(json!({}))
        }
        Cmd::CenterTuning { on } => {
            lock(&i.cfg).center_tuning = on;
            if on {
                let v = lock(&i.cfg).vfo_hz;
                tune(i, v)?;
            }
            i.save();
            Ok(json!({}))
        }
        Cmd::AutoDemod { on } => {
            let (was, norad, tx) = {
                let mut c = lock(&i.cfg);
                (std::mem::replace(&mut c.auto_demod, on), c.selected, c.selected_tx.clone())
            };
            // back on: mode and decoder of the satellite selected now
            if let Some(n) = norad.filter(|_| on && !was) {
                select(i, n, tx);
            }
            i.save();
            Ok(json!({}))
        }
        Cmd::RecordName => Ok(json!({ "name": record_name(i) })),
        Cmd::RecordStart { dir, fd, name } => record_start(i, dir, fd, name),
        Cmd::RecordStop => record_stop(i, "stopped"),
        Cmd::DebugMode { on } => {
            lock(&i.cfg).debug_mode = on;
            i.save();
            if on {
                lab::start(i, None)
            } else {
                lab::stop(i);
                Ok(json!({ "on": false }))
            }
        }
        Cmd::LabStart { port } => lab::start(i, port),
        Cmd::ScreenshotDone { n } => {
            i.screenshot_done.fetch_max(n, Ordering::SeqCst);
            Ok(json!({}))
        }
        Cmd::Battery { pct, volts, temp_c, charging, thermal } => {
            let old = lock(&i.battery).replace(json!({ "pct": pct, "volts": volts, "temp_c": temp_c, "charging": charging, "thermal": thermal }));
            // The lab log gets a line for each percent and when the charger comes or goes
            let changed = old.as_ref().is_none_or(|o| o["pct"].as_f64() != Some(pct) || o["charging"].as_bool() != Some(charging));
            if changed {
                lab::log(i, format!("battery {pct:.0} %, {volts:.2} V, {temp_c:.0} C{}", if charging { ", charging" } else { "" }));
            }
            Ok(json!({}))
        }
        Cmd::Device { net, storage_free_mb } => {
            *lock(&i.device) = (now_unix(), json!({ "net": net, "storage_free_mb": storage_free_mb }));
            Ok(json!({}))
        }
        Cmd::Satnogs { on, source, skip, url } => {
            {
                let mut c = lock(&i.cfg);
                if let Some(s) = source {
                    c.satnogs_source = satnogs::clean_source(&s);
                }
                if let Some(s) = skip {
                    lock(&i.satnogs).skip(&s);
                    c.satnogs_skip = s;
                }
                if let Some(u) = url {
                    c.satnogs_url = u;
                }
                let on = on.unwrap_or(c.satnogs);
                if on && c.satnogs_source.is_empty() {
                    c.satnogs = false;
                    return Err("give your callsign or station name first".into());
                }
                c.satnogs = on;
                if !on {
                    lock(&i.satnogs).clear();
                }
            }
            i.save();
            Ok(json!({}))
        }
        Cmd::SysStats { hours, points } => Ok(sys_stats(i, hours, points.unwrap_or(300))),
        Cmd::App { version, rev } => {
            lab::log(i, format!("SatHunterSDR {version} ({rev})"));
            *lock(&i.app) = Some((version, rev));
            Ok(json!({}))
        }
        Cmd::UtcOffset { minutes } => {
            lab::UTC_OFFSET_S.store(minutes.clamp(-14 * 60, 14 * 60) as i64 * 60, std::sync::atomic::Ordering::Relaxed);
            Ok(json!({}))
        }
        Cmd::LabPin { pin } => {
            let pin = pin.trim().to_string();
            if !pin.is_empty() && !lab::valid_pin(&pin) {
                return Err("the PIN is 4 to 8 digits (empty: a random one each time)".into());
            }
            lock(&i.cfg).lab_pin = pin.clone();
            i.save();
            lab::set_pin(i, &pin);
            Ok(lab::status(i))
        }
        Cmd::Aprs { on } => {
            lock(&i.cfg).aprs = on;
            i.save();
            *lock(&i.aprs) = if on { Some(sh_dsp::afsk::AfskDecoder::new(sh_dsp::demod::AUDIO_RATE)) } else { None };
            Ok(json!({ "aprs": on }))
        }
        Cmd::GroundAprs { on, hz } => {
            ground_aprs(i, on, hz)?;
            Ok(json!({ "ground_aprs": on, "hz": lock(&i.cfg).ground_aprs_hz }))
        }
        Cmd::AprsClear => {
            *lock(&i.aprs_frames) = (0, VecDeque::new());
            if let Some(h) = lock(&i.plugins).as_mut() {
                h.out = (0, VecDeque::new());
            }
            Ok(json!({}))
        }
        Cmd::Plugins { on } => {
            lock(&i.cfg).plugins = on;
            i.save();
            Ok(json!({ "plugins": on }))
        }
        Cmd::PluginOut { since } => Ok(plugin_out(i, since.unwrap_or(0))),
        Cmd::Sstv { on } => {
            lock(&i.cfg).sstv = on;
            i.save();
            *lock(&i.sstv) = if on { Some(sh_dsp::sstv::SstvDecoder::new(sh_dsp::demod::AUDIO_RATE)) } else { None };
            Ok(json!({ "sstv": on }))
        }
        Cmd::FieldStart { dir, name } => field_start(i, &dir, name),
        Cmd::FieldStop => Ok(field_stop(i, "stopped")),
        Cmd::FieldScreen => Ok(json!({ "path": lock(&i.field).as_mut().map(|f| f.screen_path()) })),
        Cmd::Fsk9k6 { on, baud } => {
            let baud = set_fsk(i, on, baud);
            i.save();
            Ok(json!({ "fsk9k6": on, "baud": baud }))
        }
        Cmd::Lora { on, sf, bw, cr, sync_word } => {
            let p = set_lora(i, on, sf, bw, cr, sync_word);
            i.save();
            Ok(json!({ "lora": on, "sf": p.sf, "bw": p.bw, "cr": p.cr, "sync_word": p.sync_word, "label": p.label() }))
        }
        Cmd::Smog { on, variant } => {
            if let Some(v) = variant.as_deref() {
                if sh_dsp::smog::Variant::parse(v).is_none() {
                    return Err(format!("unknown framing {v}: MRC-100, SMOG-1 or SMOG-P"));
                }
            }
            let v = set_smog(i, on, variant.as_deref().and_then(sh_dsp::smog::Variant::parse));
            i.save();
            Ok(json!({ "smog": on, "variant": v.name() }))
        }
        Cmd::Bpsk { on, baud, framing } => {
            if let Some(f) = framing.as_deref() {
                if sh_dsp::bpsk::BpskFraming::parse(f).is_none() {
                    return Err(format!("unknown framing {f}: G3RUH, CCSDS-DIFF or CCSDS"));
                }
            }
            let (b, f) = set_bpsk(i, on, baud, framing.as_deref().and_then(sh_dsp::bpsk::BpskFraming::parse));
            i.save();
            Ok(json!({ "bpsk": on, "baud": b, "framing": f.key() }))
        }
        Cmd::Ax100 { on, baud } => {
            let b = set_ax100(i, on, baud);
            i.save();
            Ok(json!({ "ax100": on, "baud": b }))
        }
        Cmd::Usp { on } => {
            set_usp(i, on);
            i.save();
            Ok(json!({ "usp": on }))
        }
        Cmd::Special { name } => {
            if !name.is_empty() && special::label(&name).is_none() {
                return Err(format!("unknown decoder {name}: hades or mobitex"));
            }
            special::set(i, &name);
            i.save();
            Ok(json!({ "special": name }))
        }
        Cmd::WholeBand { on } => {
            lock(&i.cfg).whole_band = on;
            i.save();
            Ok(json!({ "whole_band": on }))
        }
        Cmd::Geoscan { on, baud } => {
            let b = set_geoscan(i, on, baud);
            i.save();
            Ok(json!({ "geoscan": on, "baud": b }))
        }
        Cmd::Rfi { nb, nb_threshold_db, auto_notch } => {
            {
                let mut c = lock(&i.cfg);
                if let Some(v) = nb {
                    c.nb = v;
                }
                if let Some(v) = nb_threshold_db {
                    c.nb_threshold_db = v.clamp(6.0, 30.0);
                }
                if let Some(v) = auto_notch {
                    c.auto_notch = v;
                }
            }
            push_rfi(i);
            Ok(rfi_status(i))
        }
        Cmd::NotchAdd { hz } => {
            {
                let mut c = lock(&i.cfg);
                if !c.notches.iter().any(|n| (n - hz).abs() < 100.0) {
                    c.notches.push(hz);
                    // a handful at most: each one costs a filter on the full-rate stream
                    while c.notches.len() > 8 {
                        c.notches.remove(0);
                    }
                }
            }
            push_rfi(i);
            Ok(rfi_status(i))
        }
        Cmd::NotchRemove { hz } => {
            {
                let mut c = lock(&i.cfg);
                if let Some(k) = c.notches.iter().enumerate().filter(|(_, n)| (*n - hz).abs() < 2_000.0).min_by(|a, b| (a.1 - hz).abs().partial_cmp(&(b.1 - hz).abs()).unwrap()).map(|(k, _)| k) {
                    c.notches.remove(k);
                }
            }
            push_rfi(i);
            Ok(rfi_status(i))
        }
        Cmd::NotchClear => {
            lock(&i.cfg).notches.clear();
            push_rfi(i);
            Ok(rfi_status(i))
        }
        Cmd::SstvImage { current } => sstv_image(i, current.unwrap_or(false)).map(|(img, n)| {
            json!({ "n": n, "mode": img.mode.name(), "width": img.width, "height": img.height, "rows": img.rows, "rgb": base64(&img.rgb) })
        }).ok_or_else(|| "no picture yet".to_string()),
        Cmd::GeoscanImage => geoscan_image(i)
            .map(|(name, d)| json!({ "sat": name, "width": sh_dsp::geoscan_pic::W, "height": sh_dsp::geoscan_pic::H, "area": d.area, "rgb": base64(&d.rgb) }))
            .ok_or_else(|| "no picture yet".to_string()),
        Cmd::Update { prerelease } => {
            let mut u = lock(&i.update_req);
            u.0 += 1;
            u.1 = prerelease.unwrap_or(true);
            Ok(json!({ "update_req": u.0 }))
        }
        Cmd::LabStop => {
            lab::stop(i);
            Ok(json!({}))
        }
        Cmd::SatList => Ok(sat_list(i)),
        Cmd::SatDetail => Ok(sat_detail(i)),
        Cmd::Status => Ok(status(i)),
        Cmd::Messages => Ok(json!({ "messages": lock(&i.messages).iter().cloned().collect::<Vec<_>>() })),
        Cmd::Config => serde_json::to_value(lock(&i.cfg).clone()).map_err(|e| e.to_string()),
        Cmd::UsbAttach { fd, vid, pid, product } => {
            let blog_v4 = product.as_deref().map(|p| p.contains("Blog V4")).unwrap_or(false);
            let kind = if (vid, pid) == sh_sources::usb::ESP32S3_JTAG {
                "esp"
            } else if (vid, pid) == sh_sources::esp_s31::USB_ID {
                "s31"
            } else if sh_sources::usb::is_rtl(vid, pid) {
                "rtl"
            } else if sh_sources::hackrf::is_hackrf(vid, pid) {
                "hackrf"
            } else {
                return Err(format!("unknown USB device {vid:04x}:{pid:04x}"));
            };
            {
                let mut d = lock(&i.devices);
                d.retain(|x| x.kind != kind);
                d.push(UsbDev { kind, vid, pid, fd, blog_v4 });
            }
            i.note(format!("USB: {kind} {vid:04x}:{pid:04x} {} plugged in", product.unwrap_or_default()));
            let mut gen = 0;
            let mut unstable = false;
            if kind == "esp" {
                gen = i.esp_gen.fetch_add(1, Ordering::SeqCst) + 1;
                let mut a = lock(&i.esp_attaches);
                let now = Instant::now();
                a.push_back(now);
                while a.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60)) {
                    a.pop_front();
                }
                unstable = a.len() >= 4;
                if unstable && !i.esp_unstable.swap(true, Ordering::SeqCst) {
                    i.note(format!("ESP-SDR: the board reconnected {} times within a minute; check its power (hub, cable, phone OTG). Waiting until it stays.", a.len()));
                }
            }
            if kind == "esp" && i.flashing.load(Ordering::SeqCst) {
                // the board coming back during a firmware install: the installer takes it
            } else if kind == "esp" {
                // Which ESP32 is it? Asking takes up to a few seconds: not on the caller's thread
                *lock(&i.esp_profile) = None;
                if lock(&i.cfg).source == "esp" {
                    stop(i);
                }
                let i2 = i.clone();
                std::thread::spawn(move || {
                    // Let the board settle; a newer plug-in event takes over from this one.
                    // A board that keeps reconnecting gets 15 s of quiet first.
                    let settle = Duration::from_millis(if unstable { 15_000 } else { 1_500 });
                    let t0 = Instant::now();
                    while t0.elapsed() < settle {
                        std::thread::sleep(Duration::from_millis(100));
                        if i2.esp_gen.load(Ordering::SeqCst) != gen {
                            return;
                        }
                    }
                    i2.esp_unstable.store(false, Ordering::SeqCst);
                    let id = usb_id(&i2, "esp");
                    i2.esp_probing.store(true, Ordering::SeqCst);
                    let mut r = sh_sources::esp::probe(&id);
                    if r.is_err() && i2.esp_gen.load(Ordering::SeqCst) == gen {
                        // still booting: one more try
                        std::thread::sleep(Duration::from_millis(1_500));
                        r = sh_sources::esp::probe(&id);
                    }
                    i2.esp_probing.store(false, Ordering::SeqCst);
                    if i2.esp_gen.load(Ordering::SeqCst) != gen {
                        return;
                    }
                    let found = r.is_ok();
                    match r {
                        Ok(p) => {
                            i2.note(format!(
                                "ESP-SDR: ESP32-{} {}{}",
                                p.chip,
                                p.firmware,
                                if p.stream { "" } else { " (snapshots: spectrum and waterfall only, no audio)" }
                            ));
                            *lock(&i2.esp_profile) = Some(p);
                            i2.esp_unknown.store(false, Ordering::SeqCst);
                        }
                        Err(e) => {
                            i2.note(format!("ESP-SDR: {e}"));
                            i2.esp_unknown.store(true, Ordering::SeqCst);
                        }
                    }
                    // Start only a board that answered: guessing its profile (S3) on a board that
                    // is still booting or has no ESP-SDR sent it the wrong commands (2026-12-22)
                    if found && (lock(&i2.cfg).usb_autostart || lock(&i2.cfg).source == "esp") {
                        if let Err(e) = switch_source(&i2, "esp") {
                            i2.note(format!("ESP-SDR: {e}"));
                        }
                    }
                });
            } else if lock(&i.cfg).usb_autostart {
                switch_source(i, kind)?;
            }
            Ok(json!({ "source": kind }))
        }
        Cmd::UsbDetach { vid, pid } => {
            let gone: Vec<UsbDev> = {
                let mut d = lock(&i.devices);
                let g = d.iter().filter(|x| x.vid == vid && x.pid == pid).cloned().collect();
                d.retain(|x| !(x.vid == vid && x.pid == pid));
                g
            };
            if gone.iter().any(|g| g.kind == "esp") {
                *lock(&i.esp_profile) = None;
                i.esp_unknown.store(false, Ordering::SeqCst);
            }
            let cur = lock(&i.cfg).source.clone();
            if i.flashing.load(Ordering::SeqCst) && gone.iter().any(|g| g.kind == "esp") {
                return Ok(json!({}));
            }
            if gone.iter().any(|g| g.kind == cur) {
                i.note(format!("USB: {cur} unplugged"));
                // Stop and stay quiet: no switch to the demo source (2026-12-22: unplugging the
                // ESP after leaving the app started the demo's audio in the background)
                stop(i);
            }
            Ok(json!({}))
        }
        Cmd::Source { id } => {
            switch_source(i, &id)?;
            Ok(json!({}))
        }
        Cmd::EspFlash => esp_flash(i),
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        lab::stop(&self.inner);
        stop(&self.inner);
        self.inner.quit.store(true, Ordering::SeqCst);
        // Wake the worker: a closed channel ends its loop
        let (dead, _) = channel();
        *lock(&self.inner.work) = dead;
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Source and tuning

fn usb_id(i: &Inner, kind: &str) -> sh_sources::usb::UsbId {
    let d = lock(&i.devices).iter().find(|d| d.kind == kind).copied();
    match (d, kind) {
        (Some(d), _) => sh_sources::usb::UsbId { vid: d.vid, pid: d.pid, fd: d.fd, blog_v4: d.blog_v4 },
        // Desktop: found by vendor / product ID
        (None, "esp") => sh_sources::usb::UsbId { vid: 0x303a, pid: 0x1001, fd: None, blog_v4: false },
        (None, "s31") => sh_sources::usb::UsbId { vid: 0x303a, pid: 0x4531, fd: None, blog_v4: false },
        (None, "hackrf") => sh_sources::usb::UsbId { vid: 0x1d50, pid: 0x6089, fd: None, blog_v4: false },
        (None, _) => sh_sources::usb::UsbId { vid: 0x0bda, pid: 0x2838, fd: None, blog_v4: false },
    }
}

fn make_source(i: &Inner, id: &str) -> Result<Box<dyn Source>, String> {
    match id {
        "demo" => Ok(Box::new(DemoSource::new(i.sat_signal.clone()))),
        "rtl" => Ok(Box::new(sh_sources::rtl::RtlSource::new(usb_id(i, "rtl")))),
        "esp" => {
            let id = usb_id(i, "esp");
            let known = lock(&i.esp_profile).clone();
            let prof = match known {
                Some(p) => p,
                // Desktop (no plug-in event): ask the board now
                None if id.fd.is_none() => match sh_sources::esp::probe(&id) {
                    Ok(p) => {
                        *lock(&i.esp_profile) = Some(p.clone());
                        p
                    }
                    Err(_) => sh_sources::esp::EspProfile::s3_default(),
                },
                None => sh_sources::esp::EspProfile::s3_default(),
            };
            Ok(Box::new(sh_sources::esp::EspSource::with_profile(id, prof)))
        }
        "s31" => Ok(Box::new(sh_sources::esp_s31::S31Source::new(usb_id(i, "s31")))),
        "hackrf" => Ok(Box::new(sh_sources::hackrf::HackRfSource::new(usb_id(i, "hackrf")))),
        other => Err(format!("unknown source {other}")),
    }
}

/// Change the source, keeping each source's own last frequency (the ESP-SDR only covers
/// 2204-2804 MHz), and start it.
fn switch_source(i: &Arc<Inner>, id: &str) -> Result<(), String> {
    let info = make_source(i, id)?.info();
    stop(i);
    {
        let mut c = lock(&i.cfg);
        let old = c.source.clone();
        let v = c.vfo_hz;
        c.freqs.insert(old.clone(), v);
        let def = if id == "esp" || id == "s31" { 2_450_000_000.0 } else { 100_000_000.0 };
        let mut f = c.freqs.get(id).copied().unwrap_or(def);
        if !(info.min_hz..=info.max_hz).contains(&f) {
            f = def;
        }
        if old != id {
            // Antenna power never carries over to another receiver: the RTL's LNA setting
            // powered a HackRF's port on 2026-12-24 (into a generator chain)
            c.bias_tee = false;
        }
        c.source = id.to_string();
        c.vfo_hz = f;
        c.center_hz = f - 0.2 * if info.sample_rates.contains(&c.rate) { c.rate } else { info.sample_rates[0] };
        c.center_hz = c.center_hz.clamp(info.min_hz, info.max_hz);
        if !info.sample_rates.contains(&c.rate) {
            c.rate = info.sample_rates[0];
        }
    }
    let vfo = lock(&i.cfg).vfo_hz;
    i.bump_params(|p| p.vfo_hz = vfo);
    i.save();
    let r = start(i);
    // The satellite list follows what this receiver can tune
    let _ = lock(&i.work).send(Work::Recalc);
    r
}

fn start(i: &Arc<Inner>) -> Result<(), String> {
    if i.running.load(Ordering::SeqCst) {
        return Ok(());
    }
    let c = lock(&i.cfg).clone();
    let mut src = make_source(i, &c.source)?;
    let info = src.info();
    let rate = if info.sample_rates.contains(&c.rate) { c.rate } else { info.sample_rates[0] };
    src.set_sample_rate(rate).map_err(|e| e.to_string())?;
    let center = c.center_hz.clamp(info.min_hz, info.max_hz);
    src.set_frequency(center).map_err(|e| e.to_string())?;
    src.set_gain(c.gain).map_err(|e| e.to_string())?;
    src.set_ppm(c.ppm).map_err(|e| e.to_string())?;
    let decim = src.set_decimation(c.decimation).map_err(|e| e.to_string())?.max(1);
    i.decim.store(decim, Ordering::SeqCst);
    if src.has_bias_tee() {
        src.set_bias_tee(c.bias_tee).map_err(|e| e.to_string())?;
    }
    let (sink, rx, dropped) = Sink::new(32);
    src.start(sink).map_err(|e| e.to_string())?;
    {
        let mut cc = lock(&i.cfg);
        cc.rate = rate;
        cc.center_hz = center;
    }
    *lock(&i.source) = Some(src);
    *lock(&i.dropped) = Some(dropped);
    i.running.store(true, Ordering::SeqCst);
    let ii = i.clone();
    let t = std::thread::Builder::new().name("dsp".into()).spawn(move || dsp(ii, rx)).map_err(|e| e.to_string())?;
    *lock(&i.dsp_thread) = Some(t);
    // The VFO must be inside the new span
    let vfo = lock(&i.cfg).vfo_hz;
    tune(i, vfo)?;
    let d = if decim > 1 { format!(", decimation {decim} ({:.0} kS/s)", rate / decim as f64 / 1e3) } else { String::new() };
    i.note(format!("started {} at {:.3} MHz, {:.3} MS/s{d}", info.name, center / 1e6, rate / 1e6));
    Ok(())
}

fn stop(i: &Inner) {
    let _ = record_stop(i, "receiver stopped");
    i.running.store(false, Ordering::SeqCst);
    if let Some(mut s) = lock(&i.source).take() {
        s.stop();
    }
    if let Some(t) = lock(&i.dsp_thread).take() {
        let _ = t.join();
    }
    lock(&i.audio).clear();
}

fn set_center(i: &Inner, hz: f64) -> Result<f64, String> {
    let actual = match lock(&i.source).as_mut() {
        Some(s) => s.set_frequency(hz).map_err(|e| e.to_string())?,
        None => hz,
    };
    lock(&i.cfg).center_hz = actual;
    Ok(actual)
}

/// Tune the VFO. If it would leave the usable span, move the hardware so the signal sits a
/// little away from the DC spike.
fn tune(i: &Inner, hz: f64) -> Result<(), String> {
    let (center, rate, bw, centered) = {
        let c = lock(&i.cfg);
        // the span the DSP sees: the hardware rate over the decimation
        (c.center_hz, c.rate / i.decim.load(Ordering::SeqCst).max(1) as f64, c.bw, c.center_tuning)
    };
    if centered {
        let c = set_center(i, hz)?;
        lock(&i.cfg).vfo_hz = c;
        i.bump_params(|p| p.vfo_hz = c);
        return Ok(());
    }
    let edge = rate * 0.45 - bw / 2.0;
    if (hz - center).abs() > edge.max(rate * 0.05) {
        set_center(i, hz - 0.2 * rate)?;
    }
    lock(&i.cfg).vfo_hz = hz;
    i.bump_params(|p| {
        p.vfo_hz = hz;
        p.vfo_rate = 0.0;
        p.vfo_at = Instant::now();
    });
    Ok(())
}

/// Doppler tracking, every control tick: the DSP's VFO goes to the exact target and glides on at
/// `rate` Hz/s until the next tick. (The configured VFO, which the UI shows and which tells the
/// tracker that the user moved it, still steps by the tracker's step.)
fn set_glide(i: &Inner, hz: f64, rate: f64) {
    i.bump_params(|p| {
        p.vfo_hz = hz;
        p.vfo_rate = rate;
        p.vfo_at = Instant::now();
    });
}

fn dsp(i: Arc<Inner>, rx: Receiver<sh_sources::Block>) {
    let mut ver = 0;
    let mut p = lock(&i.params).clone();
    let mut spec: Option<(Spectrum, f64, usize)> = None;
    let mut demod: Option<(Demodulator, f64, Mode, f64)> = None;
    // The data decoders' own FM channel while the user listens in another mode (USB, CW ...)
    let mut data: Option<(Demodulator, f64, f64)> = None;
    let mut data_audio: Vec<f32> = Vec::new();
    let mut audio = Vec::with_capacity(4096);
    let mut voice = sh_dsp::demod::VoiceTone::default();
    // interference suppression: blanker, notcher, the rate they were made for; the cleaned block
    let mut rfi: Option<(sh_dsp::rfi::NoiseBlanker, sh_dsp::rfi::CarrierNotcher, f64)> = None;
    let mut manual: Vec<f64> = Vec::new();
    let mut clean: Vec<sh_dsp::Complex32> = Vec::new();
    let mut rfi_mark = (Instant::now(), 0u64, 0u64);
    while i.running.load(Ordering::SeqCst) {
        let b = match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(b) => b,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        {
            let lp = lock(&i.params);
            if lp.version != ver {
                ver = lp.version;
                p = lp.clone();
            }
        }
        // Snapshots: one waterfall row per snapshot (the rate between them is unknown); a stream:
        // rows at the frame rate. The key's rate is negative for snapshots.
        let key_rate = if b.gapped { -b.rate } else { b.rate };
        if !matches!(&spec, Some((_, r, n)) if *r == key_rate && *n == p.fft_size) {
            let fs = if b.gapped { (b.samples.len().max(p.fft_size)) as f64 * p.fps.max(1.0) } else { b.rate };
            spec = Some((Spectrum::new(p.fft_size, fs, p.fps, 0.4), key_rate, p.fft_size));
        }
        if b.gapped {
            // Snapshots: the waterfall only (no recording, demodulation or decoding)
            if let Some((s, _, _)) = spec.as_mut() {
                let mut new_rows = Vec::new();
                s.push(&b.samples, |f| new_rows.push(f.to_vec()));
                let mut q = lock(&i.rows);
                for r in new_rows {
                    q.push_back((b.center_hz, b.rate, r));
                }
                while q.len() > ROWS_MAX {
                    q.pop_front();
                }
            }
            demod = None;
            let mut o = lock(&i.out);
            o.level_db = -200.0;
            o.bins = p.fft_size;
            o.center_hz = b.center_hz;
            o.rate = b.rate;
            o.gapped = true;
            continue;
        }
        lock(&i.out).gapped = false;
        {
            let mut rec = lock(&i.recorder);
            let changed = matches!(rec.as_ref(), Some(r) if r.rate != b.rate);
            if changed {
                // a new sample rate / decimation cannot go on in the same file
                if let Some(r) = rec.take() {
                    let name = r.name.clone();
                    let _ = r.finish(json!({ "end": "sample rate changed" }));
                    i.note(format!("recording {name} closed: the sample rate changed"));
                }
            } else if let Some(r) = rec.as_mut() {
                let sat = {
                    let sel = lock(&i.cfg).selected;
                    sel.and_then(|n| lock(&i.sat).sats.iter().find(|s| s.norad == n).map(|s| (n, s.name.clone())))
                };
                r.push(&b.samples, b.center_hz, p.vfo_hz, sat);
            }
        }
        let glide = if p.vfo_rate != 0.0 { p.vfo_rate * p.vfo_at.elapsed().as_secs_f64().min(1.0) } else { 0.0 };
        let offset = p.vfo_hz + glide - b.center_hz;
        let fm = matches!(p.mode, Mode::Nfm | Mode::Wfm);
        // Listening and decoding are separate: outside FM the decoders keep their own channel
        let (data_bw, beat) = {
            let c = lock(&i.cfg);
            (if fm { None } else { data_channel_bw(&c) }, bpsk_beat(&c, p.mode))
        };
        let listen = offset - beat;
        if !matches!(&demod, Some((_, r, m, bw)) if *r == b.rate && *m == p.mode && *bw == p.bw) {
            demod = Some((Demodulator::new(p.mode, b.rate, listen, p.bw), b.rate, p.mode, p.bw));
        }
        match data_bw {
            None => data = None,
            Some(bw) => {
                if !matches!(&data, Some((_, r, w)) if *r == b.rate && *w == bw) {
                    data = Some((Demodulator::new(Mode::Nfm, b.rate, offset, bw), b.rate, bw));
                }
            }
        }
        let mut new_rows = Vec::new();
        if let Some((s, _, _)) = spec.as_mut() {
            s.push(&b.samples, |f| new_rows.push(f.to_vec()));
            if i.lab_on.load(Ordering::Relaxed) && !new_rows.is_empty() {
                lab::feed(&i, b.center_hz, b.rate, &new_rows, &[]);
            }
            if !new_rows.is_empty() {
                let mut q = lock(&i.rows);
                for r in new_rows {
                    q.push_back((b.center_hz, b.rate, r));
                }
                while q.len() > ROWS_MAX {
                    q.pop_front();
                }
            }
        }
        // Interference suppression on the wideband IQ: after the recorder (recordings stay raw)
        // and the spectrum, before the channel filter and the decoders
        let use_rfi = p.nb || p.auto_notch || !p.notches.is_empty();
        if !use_rfi {
            rfi = None;
        }
        let x: &[sh_dsp::Complex32] = if use_rfi {
            use sh_dsp::rfi::{BlankerConfig, CarrierNotcher, NoiseBlanker, NotchConfig};
            if !matches!(&rfi, Some((_, _, r)) if *r == b.rate) {
                let nb = NoiseBlanker::new(b.rate, BlankerConfig { threshold_db: p.nb_threshold_db, ..Default::default() });
                rfi = Some((nb, CarrierNotcher::new(b.rate, NotchConfig::default()), b.rate));
                manual.clear();
                rfi_mark = (Instant::now(), 0, 0);
            }
            let (nb, nt, _) = rfi.as_mut().unwrap();
            nb.set_threshold_db(p.nb_threshold_db);
            nt.cfg.auto = p.auto_notch;
            if manual != p.notches {
                nt.set_manual(&p.notches);
                manual = p.notches.clone();
            }
            clean.clear();
            clean.extend_from_slice(&b.samples);
            if p.nb {
                nb.process(&mut clean);
            }
            let lora_bw = {
                let c = lock(&i.cfg);
                c.lora.then_some(c.lora_bw)
            };
            let zones = notch_zones(p.vfo_hz + glide, data_bw.unwrap_or(0.0).max(p.bw), lora_bw, p.vfo_rate);
            nt.process(&mut clean, b.center_hz, zones);
            let dt = rfi_mark.0.elapsed().as_secs_f64();
            if dt >= 0.5 {
                let (db, dn) = (nb.blanked - rfi_mark.1, nb.total - rfi_mark.2);
                let r = RfiOut {
                    blanked_pct: if p.nb && dn > 0 { db as f64 / dn as f64 * 100.0 } else { 0.0 },
                    blanked: nb.blanked,
                    impulses: nb.events,
                    notches: nt.notches().iter().map(|n| (n.hz, n.manual, n.db)).collect(),
                    carriers: nt
                        .carriers()
                        .iter()
                        .filter(|c| nt.stationary(c) && c.hz > zones.region.0 && c.hz < zones.region.1)
                        .map(|c| (c.hz, c.db))
                        .collect(),
                };
                rfi_mark = (Instant::now(), nb.blanked, nb.total);
                lock(&i.out).rfi = r;
            }
            &clean
        } else {
            lock(&i.out).rfi = RfiOut::default();
            &b.samples
        };
        whole::feed(&i, x, b.center_hz, b.rate, (offset, data_bw.unwrap_or(0.0).max(p.bw) / 2.0 + 5_000.0));
        if let Some((d, _, _, _)) = demod.as_mut() {
            if (d.offset() - listen).abs() > 0.5 {
                d.set_offset(listen);
            }
            d.squelch_db = p.squelch;
            audio.clear();
            d.process(x, &mut audio);
            if i.lab_on.load(Ordering::Relaxed) {
                lab::feed(&i, b.center_hz, b.rate, &[], &audio);
                lab::feed_fm(&i, d.fm_raw(), d.channel_rate());
            }
            // The channel the decoders read: their own FM one, or the one being listened to
            let own = data.is_some();
            if let Some((dd, _, _)) = data.as_mut() {
                if (dd.offset() - offset).abs() > 0.5 {
                    dd.set_offset(offset);
                }
                data_audio.clear();
                dd.process(x, &mut data_audio);
            }
            aprs_feed(&i, if own { &data_audio } else { &audio }, p.vfo_hz);
            sstv_feed(&i, &audio);
            let heard_db = d.level_db();
            let d = match data.as_ref() {
                Some((dd, _, _)) => dd,
                None => &*d,
            };
            fsk_feed(&i, d.fm_raw(), d.channel_iq(), d.channel_rate(), p.vfo_hz);
            lora_feed(&i, x, b.rate, offset, p.vfo_hz);
            if !d.fm_raw().is_empty() {
                smog_feed(&i, d.channel_iq(), d.channel_rate(), p.vfo_hz);
                bpsk_feed(&i, d.channel_iq(), d.channel_rate(), p.vfo_hz);
                ax100_feed(&i, d.channel_iq(), d.channel_rate(), p.vfo_hz);
                geoscan_feed(&i, d.channel_iq(), d.channel_rate(), p.vfo_hz);
                usp_feed(&i, d.channel_iq(), d.channel_rate(), p.vfo_hz);
                special::feed(&i, d.channel_iq(), d.channel_rate(), p.vfo_hz);
            }
            stamp_frames(&i);
            if let Some(f) = lock(&i.field).as_mut() {
                f.push(d.channel_iq(), d.channel_rate(), p.vfo_hz, now_unix());
            }
            // the decoders have had the flat audio: now the tone for the ear
            if p.mode == Mode::Nfm {
                voice.process(&mut audio);
            }
            let mut q = lock(&i.audio);
            q.extend(audio.iter());
            while q.len() > AUDIO_MAX {
                q.pop_front();
            }
            let mut o = lock(&i.out);
            o.level_db = heard_db;
            o.bins = p.fft_size;
            o.center_hz = b.center_hz;
            o.rate = b.rate;
        }
    }
}


// ---------------------------------------------------------------------------------------------
// ESP-SDR firmware

/// The bundled firmware for an ESP-IDF target: (flash size, images, revision, build date)
fn esp_bundle(i: &Inner, target: &str) -> Result<(u32, Vec<sh_sources::esp_flash::Image>, String, String), String> {
    let dir = i.dir.join("espfw").join(target);
    let args = std::fs::read_to_string(dir.join("flash_args")).map_err(|_| format!("no bundled firmware for {target}"))?;
    let (size, parts) = sh_sources::esp_flash::parse_flash_args(&args);
    let mut images = Vec::new();
    for (off, name) in parts {
        let data = std::fs::read(dir.join(&name)).map_err(|e| format!("{name}: {e}"))?;
        images.push(sh_sources::esp_flash::Image { offset: off, name: name.rsplit('/').next().unwrap_or(&name).to_string(), data });
    }
    if images.is_empty() {
        return Err(format!("the bundled firmware for {target} has no images"));
    }
    let (mut rev, mut date) = (String::new(), String::new());
    if let Ok(m) = std::fs::read_to_string(dir.join("manifest.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&m) {
            let var = &v["variants"][target];
            rev = var["git_revision"].as_str().or(var["version"].as_str()).unwrap_or_default().to_string();
            date = var["build_date"].as_str().unwrap_or_default().to_string();
        }
    }
    Ok((size, images, rev, date))
}

fn esp_target(chip: &str) -> String {
    format!("esp32{}", chip.to_lowercase())
}

fn esp_status(i: &Inner) -> Value {
    let prof = lock(&i.esp_profile).clone();
    let flash = lock(&i.esp_flash).clone();
    let Some(p) = prof else {
        // A board without ESP-SDR: any bundled firmware may fit, the ROM tells which
        let have = i.dir.join("espfw").is_dir();
        let unstable = i.esp_unstable.load(Ordering::SeqCst);
        let unknown = i.esp_unknown.load(Ordering::SeqCst) && have && !unstable;
        return json!({ "flash": flash, "unknown": unknown, "unstable": unstable, "offer": if unknown { Value::from("install") } else { Value::Null } });
    };
    let target = esp_target(&p.chip);
    let bundled = esp_bundle(i, &target).ok().map(|(_, _, rev, date)| {
        let short: String = rev.chars().take(7).collect();
        // same commit, same build date, and both stock or both patched ("+" on the board)
        let current = !short.is_empty()
            && p.firmware.contains(&short)
            && (date.is_empty() || p.firmware.contains(&date))
            && rev.contains("-dirty") == p.firmware.contains(&format!("{short}+"));
        json!({ "revision": short, "build_date": date, "current": current })
    });
    // Offer the bundled firmware when it is not the one on the board and not older than it
    let offer = bundled.as_ref().and_then(|b| {
        let date = b["build_date"].as_str().unwrap_or_default();
        let on_board = p.firmware.split_whitespace().next().unwrap_or_default();
        (!b["current"].as_bool().unwrap_or(true) && (on_board.is_empty() || date >= on_board)).then(|| Value::from("update"))
    });
    json!({
        "chip": p.chip,
        "firmware": p.firmware,
        "stream": p.stream,
        "bundled": bundled,
        "flash": flash,
        "unstable": i.esp_unstable.load(Ordering::SeqCst),
        "offer": offer,
    })
}

fn esp_flash(i: &Arc<Inner>) -> Result<Value, String> {
    if i.flashing.load(Ordering::SeqCst) {
        return Err("a firmware install is already running".into());
    }
    if !lock(&i.devices).iter().any(|d| d.kind == "esp") && cfg!(target_os = "android") {
        return Err("no ESP32 plugged in".into());
    }
    // Known chip: check its bundle now. A board without ESP-SDR: the ROM tells the chip.
    let target = lock(&i.esp_profile).as_ref().map(|p| esp_target(&p.chip));
    let rev = match &target {
        Some(t) => esp_bundle(i, t)?.2,
        None => String::new(),
    };
    let chip = target.as_deref().map(|t| t.trim_start_matches("esp32").to_uppercase()).unwrap_or_else(|| "board".into());
    let id = usb_id(i, "esp");
    i.flashing.store(true, Ordering::SeqCst);
    if lock(&i.cfg).source == "esp" {
        stop(i);
    }
    // a probe still holding the board: wait for it (else "interface is busy")
    let t0 = Instant::now();
    while i.esp_probing.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(8) {
        std::thread::sleep(Duration::from_millis(100));
    }
    *lock(&i.esp_flash) = Some(FlashState { stage: "Starting".into(), progress: 0.0, error: None, done: false });
    i.note(format!("ESP-SDR: installing firmware {} on the ESP32-{chip}", rev.chars().take(7).collect::<String>()));
    i.esp_unknown.store(false, Ordering::SeqCst);
    let i2 = i.clone();
    let tgt = target.clone();
    std::thread::spawn(move || {
        let target = tgt;
        let i3 = i2.clone();
        let load = move |t: &str| esp_bundle(&i3, t).map(|(size, images, _, _)| (size, images));
        let set = |stage: &str, frac: f32| {
            *lock(&i2.esp_flash) = Some(FlashState { stage: stage.into(), progress: frac, error: None, done: false });
        };
        let mut seen = i2.esp_gen.load(Ordering::SeqCst);
        let mut reopen = |t: Duration| -> Option<sh_sources::usb::UsbId> {
            let end = Instant::now() + t;
            while Instant::now() < end && i2.esp_gen.load(Ordering::SeqCst) == seen {
                std::thread::sleep(Duration::from_millis(50));
            }
            seen = i2.esp_gen.load(Ordering::SeqCst);
            if lock(&i2.devices).iter().any(|d| d.kind == "esp") || cfg!(not(target_os = "android")) {
                Some(usb_id(&i2, "esp"))
            } else {
                None
            }
        };
        let r = sh_sources::esp_flash::flash(id, target.as_deref(), &load, &mut reopen, &mut |s, f| set(s, f));
        let ok = r.is_ok();
        *lock(&i2.esp_flash) = Some(FlashState {
            stage: if ok { "Firmware installed".into() } else { "Failed".into() },
            progress: if ok { 1.0 } else { 0.0 },
            error: r.as_ref().err().cloned(),
            done: true,
        });
        match &r {
            Ok(()) => i2.note(format!("ESP-SDR: firmware installed on the ESP32-{chip}")),
            Err(e) => i2.note(format!("ESP-SDR: firmware install failed: {e}")),
        }
        *lock(&i2.esp_profile) = None;
        i2.flashing.store(false, Ordering::SeqCst);
        // The board restarts with the new firmware and comes back as a new device; on the desktop
        // (no plug-in events) identify it here
        std::thread::sleep(Duration::from_secs(2));
        if cfg!(not(target_os = "android")) || lock(&i2.esp_profile).is_none() {
            let id = usb_id(&i2, "esp");
            if let Ok(p) = sh_sources::esp::probe(&id) {
                *lock(&i2.esp_profile) = Some(p);
                if lock(&i2.cfg).source == "esp" {
                    let _ = switch_source(&i2, "esp");
                }
            }
        }
    });
    Ok(json!({ "target": target }))
}

// ---------------------------------------------------------------------------------------------
// IQ recording

fn record_name(i: &Inner) -> String {
    let c = {
        let o = lock(&i.out);
        if o.center_hz > 0.0 { o.center_hz } else { lock(&i.cfg).center_hz }
    };
    record::file_name(c, now_unix())
}

fn record_start(i: &Inner, dir: Option<String>, fd: Option<i32>, name: Option<String>) -> Result<Value, String> {
    // Take the descriptor over first, so it is closed on any error below
    #[cfg(unix)]
    let fd_file = fd.map(|fd| {
        use std::os::fd::FromRawFd;
        // SAFETY: the app detached this descriptor for us; we own and close it
        unsafe { std::fs::File::from_raw_fd(fd) }
    });
    #[cfg(not(unix))]
    let fd_file: Option<std::fs::File> = fd.and(None);
    if lock(&i.recorder).is_some() {
        return Err("already recording".into());
    }
    let (center, rate) = {
        let o = lock(&i.out);
        (o.center_hz, o.rate)
    };
    if !i.running.load(Ordering::SeqCst) || rate <= 0.0 {
        return Err("start the receiver first".into());
    }
    let name = name.unwrap_or_else(|| record::file_name(center, now_unix()));
    let file: std::fs::File = match (fd_file, dir) {
        (Some(f), _) => f,
        (_, Some(d)) => {
            std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
            std::fs::File::create(Path::new(&d).join(&name)).map_err(|e| e.to_string())?
        }
        _ => return Err("no place to write the recording".into()),
    };
    let c = lock(&i.cfg).clone();
    let sat = {
        let st = lock(&i.sat);
        c.selected.and_then(|n| st.sats.iter().find(|s| s.norad == n).map(|s| json!({ "norad": n, "name": s.name })))
    };
    let tx = selected_tx(i).map(|t| json!({ "description": t.description, "mode": t.mode, "downlink_low": t.down_low, "downlink_high": t.down_high }));
    let meta = json!({
        "app": app_name(i),
        "start_unix": now_unix(),
        "sample_rate": rate,
        "center_hz": center,
        "format": "IQ, 2 x 16-bit PCM, I left, Q right",
        "source": c.source,
        "source_status": lock(&i.source).as_ref().map(|s| s.status()).unwrap_or_default(),
        "hardware_rate": c.rate,
        "decimation": c.decimation,
        "gain_db": c.gain,
        "ppm": c.ppm,
        "bias_tee": c.bias_tee,
        "vfo_hz": c.vfo_hz,
        "mode": c.mode,
        "bandwidth_hz": c.bw,
        "station": c.station,
        "satellite": sat,
        "transmitter": tx,
        "tracking": lock(&i.sat).tracking,
    });
    let r = record::Recorder::start(file, name.clone(), rate, center, now_unix(), meta).map_err(|e| e.to_string())?;
    *lock(&i.recorder) = Some(r);
    i.note(format!("recording IQ to {name}"));
    Ok(json!({ "name": name }))
}

fn field_start(i: &Inner, dir: &str, name: Option<String>) -> Result<Value, String> {
    if lock(&i.field).is_some() {
        return Err("a field test is already running".into());
    }
    if !i.running.load(Ordering::SeqCst) {
        return Err("start the receiver first".into());
    }
    let c = lock(&i.cfg).clone();
    let sat = {
        let st = lock(&i.sat);
        c.selected.and_then(|n| st.sats.iter().find(|s| s.norad == n).map(|s| (n, s.name.clone())))
    };
    let name = name.unwrap_or_else(|| {
        let t = chrono_like(now_unix());
        match &sat {
            Some((n, s)) => format!("field_{t}_{}_{n}", s.replace(|ch: char| !ch.is_ascii_alphanumeric(), "-")),
            None => format!("field_{t}"),
        }
    });
    let tx = selected_tx(i).map(|t| json!({ "description": t.description, "mode": t.mode, "baud": t.baud, "downlink_low": t.down_low, "downlink_high": t.down_high, "good": t.good, "total": t.total }));
    let meta = json!({
        "app": app_name(i),
        "start_unix": now_unix(),
        "source": c.source,
        "source_status": lock(&i.source).as_ref().map(|s| s.status()).unwrap_or_default(),
        "rate": c.rate, "decimation": c.decimation, "gain_db": c.gain, "ppm": c.ppm, "bias_tee": c.bias_tee,
        "vfo_hz": c.vfo_hz, "mode": c.mode, "bandwidth_hz": c.bw, "auto_demod": c.auto_demod,
        "decoders": { "aprs": c.aprs, "fsk": c.fsk9k6, "fsk_baud": c.fsk_baud, "sstv": c.sstv, "lora": c.lora, "lora_params": lora_params(&c).label(), "smog": c.smog, "smog_variant": c.smog_variant,
            "bpsk": c.bpsk, "bpsk_baud": c.bpsk_baud, "bpsk_framing": c.bpsk_framing, "ax100": c.ax100, "ax100_baud": c.ax100_baud, "usp": c.usp, "special": c.special,
            "geoscan": c.geoscan, "geoscan_baud": c.geoscan_baud },
        "station": c.station,
        "satellite": sat.as_ref().map(|(n, s)| json!({ "norad": n, "name": s })),
        "transmitter": tx,
        "tracking": lock(&i.sat).tracking,
    });
    let frames_n = lock(&i.aprs_frames).0;
    let f = field::FieldTest::start(Path::new(dir), &name, now_unix(), meta, frames_n).map_err(|e| e.to_string())?;
    let st = f.status(now_unix());
    *lock(&i.field) = Some(f);
    i.note(format!("field test {name} started"));
    Ok(st)
}

/// "SatHunterSDR 0.2.0-beta19 (4238414)"; the core's own version when the app has not said
fn app_name(i: &Inner) -> String {
    match &*lock(&i.app) {
        Some((v, rev)) => format!("SatHunterSDR {v} ({rev})"),
        None => concat!("SatHunterSDR ", env!("CARGO_PKG_VERSION")).to_string(),
    }
}

fn field_stop(i: &Inner, why: &str) -> Value {
    let Some(f) = lock(&i.field).take() else { return json!({ "field": false }) };
    let r = f.finish(now_unix(), why);
    i.note(format!("field test saved: {}", r["summary"]["name"].as_str().unwrap_or("")));
    r
}

/// The system statistics, once a second
fn sys_tick(i: &Inner) {
    let load = lock(&i.load).status(&i.seq_load);
    let battery = lock(&i.battery).clone().unwrap_or(Value::Null);
    let (device_t, device) = lock(&i.device).clone();
    let dropped = lock(&i.dropped).as_ref().map(|d| d.load(Ordering::Relaxed)).unwrap_or(0);
    let lines = lock(&i.sys).tick(sysstats::Now { t: now_unix(), load: &load, battery: &battery, device: &device, device_t, dropped });
    for l in lines {
        lab::log(i, l);
    }
}

/// The frames that came since the last look and belong to the tracked satellite `sel`
/// (`stamp_frames` has mostly written their satellite into them by now)
fn satnogs_new(i: &Inner, sel: Option<u64>) -> Vec<Value> {
    let last = lock(&i.satnogs).last_n;
    let (n, new) = {
        let q = lock(&i.aprs_frames);
        let of_sel = |f: &Value| f.get("sat").is_none_or(|s| s.as_u64() == sel);
        (q.0, q.1.iter().filter(|f| f["n"].as_u64().unwrap_or(0) > last && of_sel(f) && f.get("band").is_none()).cloned().collect())
    };
    lock(&i.satnogs).last_n = n;
    new
}

/// The satellite a frame says it is from (another one than the tracked can be on the same frequency)
fn frame_sender(f: &Value) -> Option<u64> {
    f["from"].as_u64().or_else(|| geoscan::by_callsign(f["src"].as_str()?))
}

/// New decoded frames into the SatNOGS queue, and the queue to the server, once a second
fn satnogs_tick(i: &Arc<Inner>) {
    let c = lock(&i.cfg).clone();
    let new = satnogs_new(i, c.selected);
    let same = {
        let mut s = lock(&i.satnogs);
        std::mem::replace(&mut s.last_norad, c.selected) == c.selected
    };
    if !c.satnogs || c.satnogs_source.is_empty() {
        return;
    }
    // Only what was really received now, from the satellite that is tracked and up
    let live = i.running.load(Ordering::SeqCst) && c.source != "demo" && !c.ground_aprs && lock(&i.time_shift).0 == 0.0 && lock(&i.sat).tracking;
    if let Some(sel) = c.selected.filter(|_| !new.is_empty() && same && live) {
        if sat_detail(i)["look"]["el"].as_f64().is_some_and(|e| e > 0.0) {
            let (lat, lon) = satnogs::square(c.station.lat, c.station.lon);
            let f = new
                .iter()
                .map(|f| (frame_sender(f).unwrap_or(sel), f))
                .filter(|(n, _)| !c.satnogs_skip.contains(n))
                .filter_map(|(norad, f)| Some(satnogs::Frame { norad, time: f["time"].as_f64()?, hex: satnogs::sendable(f)?.into(), source: c.satnogs_source.clone(), lat, lon }))
                .collect();
            lock(&i.satnogs).add(f);
        }
    }
    let batch = lock(&i.satnogs).take(now_unix());
    if batch.is_empty() {
        return;
    }
    let (i2, url) = (i.clone(), if c.satnogs_url.is_empty() { satnogs::URL.to_string() } else { c.satnogs_url });
    let t = std::thread::Builder::new().name("satnogs".into()).spawn(move || {
        let mut r = Vec::new();
        for f in batch {
            // switched off meanwhile: stop at once
            if !lock(&i2.cfg).satnogs || i2.quit.load(Ordering::SeqCst) {
                break;
            }
            let s = satnogs::send(&url, &f);
            let stop = matches!(s, satnogs::Sent::Later(_));
            r.push((f, s));
            if stop {
                break;
            }
        }
        lock(&i2.satnogs).done(now_unix(), r);
    });
    if t.is_err() {
        lock(&i.satnogs).busy = false;
    }
}

fn satnogs_status(i: &Inner, c: &Config) -> Value {
    let mut v = lock(&i.satnogs).status();
    v["on"] = json!(c.satnogs);
    v["source"] = json!(c.satnogs_source);
    v["skip"] = json!(c.satnogs_skip);
    v
}

fn sys_stats(i: &Inner, hours: f64, points: usize) -> Value {
    lock(&i.sys).query(now_unix(), hours, points)
}

/// Once a second while a field test runs: the receiver and the satellite, new decoded frames
fn field_tick(i: &Inner) {
    if lock(&i.field).is_none() {
        return;
    }
    let st = status(i);
    let det = sat_detail(i);
    let new_frames: Vec<Value> = {
        let last = lock(&i.field).as_ref().map(|f| f.last_frame_n).unwrap_or(0);
        let q = lock(&i.aprs_frames);
        q.1.iter().filter(|f| f["n"].as_u64().unwrap_or(0) > last).cloned().collect()
    };
    let (offset, tracking) = {
        let s = lock(&i.sat);
        (s.tracker.user_offset, s.tracking)
    };
    let snap = json!({
        "t": now_unix(),
        "vfo_hz": st["vfo_hz"], "center_hz": st["center_hz"], "mode": st["mode"], "bw": st["bw"], "gain": st["gain"],
        "level_db": st["level_db"], "dropped": st["dropped"], "battery": st["battery"], "load": st["load"], "device": st["device"], "source_status": st["source_status"],
        "tracking": tracking, "user_offset_hz": offset,
        "look": det.get("look").cloned().unwrap_or(Value::Null),
        "aprs": { "count": st["aprs"]["count"], "bad_crc": st["aprs"]["bad_crc"] },
        "fsk": st["fsk9k6"],
        "lora": st["lora"],
        "smog": st["smog"],
        "bpsk": st["bpsk"],
        "ax100": st["ax100"],
        "usp": st["usp"],
        "special": st["special"],
        "geoscan": st["geoscan"],
    });
    let mut g = lock(&i.field);
    let Some(f) = g.as_mut() else { return };
    for fr in &new_frames {
        f.last_frame_n = f.last_frame_n.max(fr["n"].as_u64().unwrap_or(0));
        f.frame(fr);
    }
    f.tick(snap);
}

/// "20261224-2215" (UTC) without a date crate
fn chrono_like(t: f64) -> String {
    let s = t as i64;
    let (days, rem) = (s.div_euclid(86_400), s.rem_euclid(86_400));
    // civil from days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}", rem / 3600, rem % 3600 / 60)
}

fn record_stop(i: &Inner, why: &str) -> Result<Value, String> {
    let Some(r) = lock(&i.recorder).take() else { return Ok(json!({ "recording": false })) };
    let name = r.name.clone();
    let (vfo, mode, offset) = {
        let c = lock(&i.cfg);
        (c.vfo_hz, c.mode.clone(), lock(&i.sat).tracker.user_offset)
    };
    let meta = r.finish(json!({ "end_unix": now_unix(), "end": why, "vfo_hz_at_end": vfo, "mode_at_end": mode, "tracker_offset_hz": offset }))?;
    i.note(format!("recording {name} saved, {:.1} s", meta["duration_s"].as_f64().unwrap_or(0.0)));
    Ok(json!({ "name": name, "meta": meta }))
}

// ---------------------------------------------------------------------------------------------
// Satellites

fn set_station(i: &Inner, lat: f64, lon: f64, alt_m: Option<f64>) {
    {
        let mut c = lock(&i.cfg);
        c.station.lat = lat.clamp(-90.0, 90.0);
        c.station.lon = lon.clamp(-180.0, 180.0);
        if let Some(a) = alt_m {
            c.station.alt_m = a;
        }
    }
    i.save();
    let _ = lock(&i.work).send(Work::Recalc);
}

fn select(i: &Inner, norad: u64, tx: Option<String>) {
    let sats = lock(&i.sat).sats.clone();
    let filter = effective_filter(i);
    let Some(s) = sats.iter().find(|s| s.norad == norad) else { return };
    let tx = tx.or_else(|| s.tx.iter().find(|t| filter.tx_matches(t)).or(s.tx.first()).map(|t| t.uuid.clone()));
    {
        let mut c = lock(&i.cfg);
        c.selected = Some(norad);
        c.selected_tx = tx;
    }
    {
        let mut st = lock(&i.sat);
        st.sel_pass = None;
        st.track = None;
        st.tracker.reset();
    }
    i.save();
    let _ = lock(&i.work).send(Work::Recalc);
    set_tracking(i, true);
}

fn ground_aprs(i: &Inner, on: bool, hz: Option<f64>) -> Result<(), String> {
    {
        let mut c = lock(&i.cfg);
        c.ground_aprs = on;
        if let Some(h) = hz.filter(|h| (50e6..1.3e9).contains(h)) {
            c.ground_aprs_hz = h;
        }
        if on {
            c.aprs = true;
        }
    }
    if on {
        set_tracking(i, false);
        let hz = lock(&i.cfg).ground_aprs_hz;
        let bw = 12_500.0;
        {
            let mut c = lock(&i.cfg);
            c.mode = Mode::Nfm.name().into();
            c.bw = bw;
        }
        i.bump_params(|p| {
            p.mode = Mode::Nfm;
            p.bw = bw;
        });
        if lock(&i.aprs).is_none() {
            *lock(&i.aprs) = Some(sh_dsp::afsk::AfskDecoder::new(sh_dsp::demod::AUDIO_RATE));
        }
        tune(i, hz)?;
    } else if lock(&i.cfg).selected.is_some() {
        set_tracking(i, true);
    }
    i.save();
    Ok(())
}

fn set_tracking(i: &Inner, on: bool) {
    if on {
        // a satellite again: the terrestrial APRS mode ends
        lock(&i.cfg).ground_aprs = false;
    }
    let auto = lock(&i.cfg).auto_demod;
    {
        let mut st = lock(&i.sat);
        st.tracking = on;
        st.tracker.reset();
    }
    if on && auto {
        if let Some(t) = selected_tx(i) {
            let (d, bw) = demod_for(&t);
            let m = match d {
                sh_sat::tracker::Demod::Nfm => Mode::Nfm,
                sh_sat::tracker::Demod::Wfm => Mode::Wfm,
                sh_sat::tracker::Demod::Am => Mode::Am,
                sh_sat::tracker::Demod::Usb => Mode::Usb,
                sh_sat::tracker::Demod::Lsb => Mode::Lsb,
                sh_sat::tracker::Demod::Cw => Mode::Cw,
            };
            {
                let mut c = lock(&i.cfg);
                c.mode = m.name().into();
                c.bw = bw;
            }
            i.bump_params(|p| {
                p.mode = m;
                p.bw = bw;
            });
            apply_auto_decoder(i, &t);
        }
    }
}

/// Switch the data decoders to what the selected downlink sends (auto demod only)
fn apply_auto_decoder(i: &Inner, t: &sh_sat::Transmitter) {
    let d = match smog_for(t) {
        Some(v) => AutoDecoder::Smog(v),
        None if usp_for(t) => AutoDecoder::Usp,
        None if special::name_for(t).is_some() => AutoDecoder::Special(special::name_for(t).unwrap_or("")),
        None => special_decoder(t).unwrap_or_else(|| auto_decoder(&t.mode, t.baud)),
    };
    if !matches!(d, AutoDecoder::Smog(_)) {
        set_smog(i, false, None);
    }
    if !matches!(d, AutoDecoder::Usp) {
        set_usp(i, false);
    }
    if !matches!(d, AutoDecoder::Special(_)) {
        special::set(i, "");
    }
    if !matches!(d, AutoDecoder::Bpsk(..)) {
        set_bpsk(i, false, None, None);
    }
    if !matches!(d, AutoDecoder::Ax100(_)) {
        set_ax100(i, false, None);
    }
    if !matches!(d, AutoDecoder::Geoscan(_)) {
        set_geoscan(i, false, None);
    }
    match d {
        AutoDecoder::Usp => {
            set_fsk(i, false, None);
            set_lora(i, false, None, None, None, None);
            lock(&i.cfg).aprs = false;
            *lock(&i.aprs) = None;
            *lock(&i.usp_tx_baud) = t.baud;
            set_usp(i, true);
        }
        AutoDecoder::Special(name) => {
            set_fsk(i, false, None);
            set_lora(i, false, None, None, None, None);
            lock(&i.cfg).aprs = false;
            *lock(&i.aprs) = None;
            special::set(i, name);
        }
        AutoDecoder::Bpsk(baud, framing) => {
            set_fsk(i, false, None);
            set_lora(i, false, None, None, None, None);
            lock(&i.cfg).aprs = false;
            *lock(&i.aprs) = None;
            set_bpsk(i, true, Some(baud), Some(framing));
            // Up to 2k4 the signal fits an SSB channel: listen in USB (a tone instead of FM noise);
            // the decoder has its own channel
            if baud <= 2400.0 {
                {
                    let mut c = lock(&i.cfg);
                    c.mode = "USB".into();
                    c.bw = 2800.0;
                }
                i.bump_params(|p| {
                    p.mode = Mode::Usb;
                    p.bw = 2800.0;
                });
            }
        }
        AutoDecoder::Ax100(baud) => {
            set_fsk(i, false, None);
            set_lora(i, false, None, None, None, None);
            lock(&i.cfg).aprs = false;
            *lock(&i.aprs) = None;
            set_ax100(i, true, Some(baud));
        }
        AutoDecoder::Geoscan(baud) => {
            set_fsk(i, false, None);
            set_lora(i, false, None, None, None, None);
            lock(&i.cfg).aprs = false;
            *lock(&i.aprs) = None;
            set_geoscan(i, true, Some(baud));
        }
        AutoDecoder::Smog(v) => {
            set_fsk(i, false, None);
            set_lora(i, false, None, None, None, None);
            lock(&i.cfg).aprs = false;
            *lock(&i.aprs) = None;
            set_smog(i, true, Some(v));
        }
        AutoDecoder::Afsk => {
            set_fsk(i, false, None);
            set_lora(i, false, None, None, None, None);
            lock(&i.cfg).aprs = true;
            let mut a = lock(&i.aprs);
            if a.is_none() {
                *a = Some(sh_dsp::afsk::AfskDecoder::new(sh_dsp::demod::AUDIO_RATE));
            }
        }
        AutoDecoder::Fsk(b) => {
            set_fsk(i, true, Some(b));
            set_lora(i, false, None, None, None, None);
            lock(&i.cfg).aprs = false;
            *lock(&i.aprs) = None;
        }
        AutoDecoder::Lora => {
            set_fsk(i, false, None);
            lock(&i.cfg).aprs = false;
            *lock(&i.aprs) = None;
            let p = sh_dsp::lora::params_from_satnogs(&t.mode, &t.description, t.baud);
            set_lora(i, true, Some(p.sf), Some(p.bw), Some(p.cr), Some(0x12));
            if i.lora_low.load(Ordering::Relaxed) {
                i.note(format!("LoRa {}: the receiver's sample rate is too low (an RTL-SDR or HackRF is needed)", p.label()));
            }
        }
        AutoDecoder::None => {
            set_fsk(i, false, None);
            set_lora(i, false, None, None, None, None);
        }
        AutoDecoder::Unsupported => {
            set_fsk(i, false, None);
            set_lora(i, false, None, None, None, None);
            i.note(format!("no decoder for {} yet: listening only", t.mode));
        }
    }
    i.save();
}

fn selected_tx(i: &Inner) -> Option<sh_sat::Transmitter> {
    let (sel, tx) = {
        let c = lock(&i.cfg);
        (c.selected?, c.selected_tx.clone())
    };
    let sats = lock(&i.sat).sats.clone();
    let s = sats.iter().find(|s| s.norad == sel)?;
    match tx {
        Some(u) => s.tx.iter().find(|t| t.uuid == u).cloned(),
        None => s.tx.first().cloned(),
    }
}

fn simulate(i: &Inner) {
    let pass = lock(&i.sat).sel_pass;
    let Some(p) = pass else { return };
    if p.always {
        return;
    }
    let now = i.sim_now();
    if p.aos <= now {
        return;
    }
    {
        let mut ts = lock(&i.time_shift);
        ts.0 += p.aos - 10.0 - now;
        ts.1 = p.los;
    }
    lock(&i.sat).tracker.reset();
    let _ = lock(&i.work).send(Work::Recalc);
}

fn load_cache(i: &Inner) -> usize {
    let raw = sat::read_cache(&i.dir);
    match sh_sat::db::load(&raw) {
        Ok((sats, stats)) => {
            let n = sats.len();
            let mut s = lock(&i.sat);
            s.sats = Arc::new(sats);
            s.stats = stats;
            s.status.clear();
            n
        }
        Err(e) => {
            lock(&i.sat).status = e.to_string();
            0
        }
    }
}

fn sat_worker(i: Arc<Inner>, rx: Receiver<Work>) {
    load_cache(&i);
    let mut tried: Option<Instant> = None;
    let mut pending_download = false;
    let mut pending_calc = true;
    while !i.quit.load(Ordering::SeqCst) {
        // checked every minute, not only at the start: the app may run for days
        let days = lock(&i.cfg).update_days;
        pending_download |= sat::update_due(sat::cache_age_hours(&i.dir), days, tried.map(|t| t.elapsed().as_secs_f64() / 3600.0));
        if pending_download {
            pending_download = false;
            tried = Some(Instant::now());
            lock(&i.sat).busy = true;
            let ii = i.clone();
            let err = sat::download(&i.dir, |f| lock(&ii.sat).status = format!("Downloading {f} ..."));
            let n = load_cache(&i);
            {
                let mut s = lock(&i.sat);
                s.busy = false;
                if !err.is_empty() {
                    s.status = format!("Update failed: {err}{}", if n > 0 { " (using the old data)" } else { "" });
                }
            }
            i.note(format!("satellite data: {n} satellites{}", if err.is_empty() { String::new() } else { format!(", {err}") }));
            pending_calc = true;
        }
        if pending_calc {
            pending_calc = false;
            recalc(&i);
        }
        match rx.recv_timeout(Duration::from_secs(60)) {
            Ok(Work::Download) => pending_download = true,
            Ok(Work::Recalc) => pending_calc = true,
            Err(RecvTimeoutError::Timeout) => pending_calc = true, // passes move on: refresh every minute
            Err(RecvTimeoutError::Disconnected) => break,
        }
        // Merge queued requests
        while let Ok(w) = rx.try_recv() {
            match w {
                Work::Download => pending_download = true,
                Work::Recalc => pending_calc = true,
            }
        }
    }
}

/// The satellite filter as the list uses it: with "only what the receiver can tune", the
/// current source's range (a little margin for Doppler)
fn effective_filter(i: &Inner) -> Filter {
    let mut f = lock(&i.cfg).filter.clone();
    f.have_stats = lock(&i.sat).sats.iter().any(|s| s.tx.iter().any(|t| t.total > 0));
    if f.receiver_only {
        f.tune_range = lock(&i.source).as_ref().map(|s| {
            let inf = s.info();
            (inf.min_hz - 100e3, inf.max_hz + 100e3)
        });
    }
    f
}

fn recalc(i: &Arc<Inner>) {
    let (favs, st, sel) = {
        let c = lock(&i.cfg);
        (c.favourites.clone(), c.station, c.selected)
    };
    let filter = effective_filter(i);
    let sats = lock(&i.sat).sats.clone();
    let now = i.sim_now();
    let cand = sat::candidates(&sats, &filter, &favs);
    {
        let mut s = lock(&i.sat);
        s.calc_total = cand.len();
        s.calc_done = 0;
    }
    let mut rows = Vec::new();
    let mut last_pub = std::time::Instant::now();
    for (k, (idx, mut r)) in cand.into_iter().enumerate() {
        if i.quit.load(Ordering::SeqCst) {
            return;
        }
        let min_el = if r.fav { 0.0 } else { filter.min_el };
        if let Some(p) = sat::compute_pass(&sats[idx], &st, now, min_el) {
            r.pass = p;
            rows.push(r);
        }
        if last_pub.elapsed() > Duration::from_millis(500) {
            let mut snap = rows.clone();
            sat::sort_rows(&mut snap, now, filter.sort);
            let mut s = lock(&i.sat);
            s.rows = Arc::new(snap);
            s.calc_done = k + 1;
            last_pub = std::time::Instant::now();
        }
    }
    sat::sort_rows(&mut rows, now, filter.sort);
    // Selected satellite: its next pass (any elevation) and the radar track
    let (mut sel_pass, mut trk) = (None, None);
    if let Some(n) = sel {
        if let Some(s) = sats.iter().find(|s| s.norad == n) {
            sel_pass = sat::compute_pass(s, &st, now, 0.0);
            trk = sel_pass.as_ref().map(|p| sat::make_track(s, &st, p));
        }
    }
    let mut s = lock(&i.sat);
    s.rows = Arc::new(rows);
    s.calc_done = s.calc_total;
    s.calc_total = 0;
    s.sel_pass = sel_pass;
    s.track = trk;
    s.last_calc = now;
}

/// 5 Hz: Doppler tracking, the demo source's satellite signal, satellites overhead.
fn control(i: Arc<Inner>) {
    let mut tick = 0u64;
    while !i.quit.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(200));
        tick += 1;
        let now = i.sim_now();
        // Back to real time after a simulated pass
        let sim_los = lock(&i.time_shift).1;
        if sim_los > 0.0 && now > sim_los + 30.0 {
            *lock(&i.time_shift) = (0.0, 0.0);
            let _ = lock(&i.work).send(Work::Recalc);
            i.note("simulated pass over, back to real time");
            continue;
        }
        let (sel, st, vfo) = {
            let c = lock(&i.cfg);
            (c.selected, c.station, c.vfo_hz)
        };
        // tracking off (or no satellite): no glide, the DSP back on the configured VFO
        if !lock(&i.sat).tracking && lock(&i.params).vfo_rate != 0.0 {
            i.bump_params(|p| {
                p.vfo_rate = 0.0;
                p.vfo_hz = vfo;
            });
        }
        let sats = lock(&i.sat).sats.clone();
        let sat = sel.and_then(|n| sats.iter().find(|s| s.norad == n));
        let tx = selected_tx(&i);
        let mut signal = None;
        if let (Some(s), Some(t)) = (sat, tx.as_ref()) {
            if let Ok(look) = s.orbit.look(&st, now) {
                let pass = lock(&i.sat).sel_pass;
                let aos_look = if waiting_for_aos(look.el, pass.as_ref(), now) {
                    pass.and_then(|p| s.orbit.look(&st, p.aos).ok())
                } else {
                    None
                };
                let (retune, rate) = {
                    let mut sst = lock(&i.sat);
                    if sst.tracking {
                        // Doppler rate from the look one second on (0 while waiting for AOS)
                        let rate = if aos_look.is_none() {
                            s.orbit.look(&st, now + 1.0).ok().map(|l1| sst.tracker.target(t.centre(), &l1, None) - sst.tracker.target(t.centre(), &look, None)).unwrap_or(0.0)
                        } else {
                            0.0
                        };
                        let step = sst.tracker.step(t.centre(), &look, aos_look.as_ref(), vfo);
                        (step, aos_look.is_none().then(|| (sst.tracker.target(t.centre(), &look, None), rate)))
                    } else {
                        (None, None)
                    }
                };
                if let Some(f) = retune {
                    if let Err(e) = tune(&i, f) {
                        i.note(format!("tracking: {e}"));
                        lock(&i.sat).tracking = false;
                    }
                }
                if let Some((f, r)) = rate {
                    set_glide(&i, f, r);
                }
                let kind = {
                    let m = t.mode.to_uppercase();
                    if (t.is_linear() && !sh_sat::tracker::is_data_mode(&m)) || m == "USB" || m == "LSB" || m == "SSB" {
                        SignalKind::Linear
                    } else if m == "CW" {
                        SignalKind::Cw
                    } else if m == "FM" || m == "FMN" {
                        SignalKind::Fm
                    } else {
                        SignalKind::Data
                    }
                };
                {
                    let tracking = lock(&i.sat).tracking;
                    let dop = if tracking && aos_look.is_none() { sh_sat::doppler(t.centre(), look.range_rate_kms) - t.centre() } else { 0.0 };
                    *lock(&i.lora_rf) = (t.centre(), dop);
                }
                signal = Some(SatSignal {
                    freq: sh_sat::doppler(t.centre(), look.range_rate_kms),
                    width: if t.is_linear() { t.down_high - t.down_low } else { 0.0 },
                    baud: t.baud,
                    elevation: look.el,
                    range_km: look.range_km,
                    kind,
                });
            }
        }
        *lock(&i.sat_signal) = signal;
        // Satellites overhead now (for the radar), once a second
        if tick % 5 == 0 {
            lock(&i.load).sample(&i.seq_load);
            sys_tick(&i);
            satnogs_tick(&i);
            field_tick(&i);
            let rows = lock(&i.sat).rows.clone();
            let mut others = Vec::new();
            for r in rows.iter() {
                if others.len() >= 12 {
                    break;
                }
                if Some(r.norad) == sel || r.pass.aos > now || (r.pass.los < now && !r.pass.always) {
                    continue;
                }
                if let Some(s) = sats.iter().find(|s| s.norad == r.norad) {
                    if let Ok(l) = s.orbit.look(&st, now) {
                        if l.el > 0.0 {
                            others.push(Other { name: r.name.chars().take(10).collect(), az: l.az, el: l.el });
                        }
                    }
                }
            }
            lock(&i.sat).others = others;
            // Downlinks in the span the spectrum shows, for the labels on it
            let (c, r) = {
                let o = lock(&i.out);
                (o.center_hz, o.rate)
            };
            let mut cache = std::mem::take(&mut lock(&i.sat).marker_passes);
            let m = if r > 0.0 && i.running.load(Ordering::SeqCst) {
                sat::markers(&sats, &st, now, c - r / 2.0, c + r / 2.0, sel, 40, &effective_filter(&i), &mut cache)
            } else {
                Vec::new()
            };
            let mut s = lock(&i.sat);
            s.markers = m;
            s.marker_passes = cache;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Reports for the UI

/// Settings -> DSP thread, and remember them
fn push_rfi(i: &Inner) {
    let c = lock(&i.cfg).clone();
    i.bump_params(|p| {
        p.nb = c.nb;
        p.nb_threshold_db = c.nb_threshold_db;
        p.auto_notch = c.auto_notch;
        p.notches = c.notches.clone();
    });
    i.save();
}

fn rfi_status(i: &Inner) -> Value {
    let c = lock(&i.cfg).clone();
    let r = lock(&i.out).rfi.clone();
    json!({
        "nb": c.nb,
        "nb_threshold_db": c.nb_threshold_db,
        "blanked_pct": r.blanked_pct,
        "blanked": r.blanked,
        "impulses": r.impulses,
        "auto_notch": c.auto_notch,
        "manual": c.notches,
        "notches": r.notches.iter().map(|(hz, m, db)| json!({ "hz": hz, "manual": m, "db": db })).collect::<Vec<_>>(),
        "carriers": r.carriers.iter().map(|(hz, db)| json!({ "hz": hz, "db": db })).collect::<Vec<_>>(),
    })
}

/// Where the notcher may act: the channel and a margin around it (the LoRa channel too when
/// that decoder runs). Never automatically on the satellite's signal: the VFO (Doppler-corrected
/// prediction while tracking) ± its signal, taken as 40 % of the channel bandwidth (at least
/// 2.5 kHz, the LoRa bandwidth when LoRa is on).
fn notch_zones(vfo: f64, bw: f64, lora_bw: Option<f64>, rate: f64) -> sh_dsp::rfi::NotchZones {
    let mut half = (0.4 * bw).max(2_500.0);
    let mut reach = bw / 2.0 + (bw / 4.0).max(5_000.0);
    if let Some(l) = lora_bw {
        half = half.max(l / 2.0);
        reach = reach.max(l / 2.0 + 5_000.0);
    }
    sh_dsp::rfi::NotchZones { region: (vfo - reach, vfo + reach), protect: (vfo - half, vfo + half), doppler_rate: rate }
}

fn status(i: &Inner) -> Value {
    let rfi = rfi_status(i);
    let c = lock(&i.cfg).clone();
    let o = lock(&i.out);
    let dropped = lock(&i.dropped).as_ref().map(|d| d.load(Ordering::Relaxed)).unwrap_or(0);
    let (shift, _) = *lock(&i.time_shift);
    let sat_data = {
        let age = sat::cache_age_hours(&i.dir);
        let s = lock(&i.sat);
        json!({ "age_hours": age, "busy": s.busy, "status": s.status })
    };
    json!({
        "running": i.running.load(Ordering::SeqCst),
        "source": c.source,
        "center_hz": c.center_hz,
        "vfo_hz": c.vfo_hz,
        "center_tuning": c.center_tuning,
        "bias_tee": c.bias_tee,
        "ppm": c.ppm,
        "decimation": c.decimation,
        "has_bias_tee": c.source == "rtl" || c.source == "hackrf",
        "rate": c.rate,
        "mode": c.mode,
        "bw": c.bw,
        "gain": c.gain,
        "squelch": c.squelch,
        "level_db": o.level_db,
        "bins": if o.bins > 0 { o.bins } else { c.fft_size },
        "spectrum_center_hz": o.center_hz,
        "spectrum_rate": o.rate,
        "spectrum_only": o.gapped,
        "esp": esp_status(i),
        "dropped": dropped,
        "battery": lock(&i.battery).clone(),
        "app": app_name(i),
        "load": lock(&i.load).status(&i.seq_load),
        "device": lock(&i.device).1.clone(),
        "issues": lock(&i.sys).open_issues(),
        "satnogs": satnogs_status(i, &c),
        "sat_data": sat_data,
        "auto_demod": c.auto_demod,
        "source_status": lock(&i.source).as_ref().map(|s| s.status()).unwrap_or_default(),
        "source_name": lock(&i.source).as_ref().map(|s| s.info().name).unwrap_or_default(),
        "devices": lock(&i.devices).iter().map(|d| d.kind).collect::<Vec<_>>(),
        "source_rates": lock(&i.source).as_ref().map(|s| s.info().sample_rates).unwrap_or_default(),
        "source_gains": lock(&i.source).as_ref().map(|s| s.info().gains).unwrap_or_default(),
        "time_shift": shift,
        "station": c.station,
        "locator": locator::from_lat_lon(c.station.lat, c.station.lon),
        "follow_gps": c.follow_gps,
        "markers": lock(&i.sat).markers.clone(),
        "lab": lab::status(i),
        "debug_mode": c.debug_mode,
        "lab_pin": c.lab_pin,
        "update_req": lock(&i.update_req).0,
        "screenshot_req": i.screenshot_req.load(Ordering::SeqCst),
        "aprs": aprs_status(i, c.aprs, 20),
        "ground_aprs": json!({ "on": c.ground_aprs, "hz": c.ground_aprs_hz }),
        "plugins": plugin_status(i, c.plugins, 20),
        "sstv": sstv_status(i, c.sstv),
        "fsk9k6": fsk_status(i, c.fsk9k6),
        "lora": lora_status(i, c.lora, lora_params(&c)),
        "smog": smog_status(i, c.smog),
        "bpsk": bpsk_status(i, &c),
        "ax100": ax100_status(i, &c),
        "usp": usp_status(i, c.usp),
        "special": special::status(i, &c.special),
        "whole_band": whole::status(i),
        "geoscan": geoscan_status(i, &c),
        "rfi": rfi,
        "update_prerelease": lock(&i.update_req).1,
        "field": lock(&i.field).as_ref().map(|f| f.status(now_unix())),
        "recording": lock(&i.recorder).as_ref().map(|r| json!({ "name": r.name, "secs": r.seconds(), "bytes": r.bytes(), "dropped": r.dropped })),
    })
}

/// Run the APRS decoder on new audio; good frames go to the list with their time and frequency.
fn aprs_feed(i: &Inner, audio: &[f32], vfo_hz: f64) {
    let want = lock(&i.cfg).aprs;
    let mut g = lock(&i.aprs);
    if g.is_none() && want {
        *g = Some(sh_dsp::afsk::AfskDecoder::new(sh_dsp::demod::AUDIO_RATE)); // switched on in an earlier run
    }
    let Some(d) = g.as_mut() else { return };
    d.process(audio);
    if d.frames.is_empty() {
        return;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs_f64()).unwrap_or(0.0);
    let frames: Vec<sh_dsp::afsk::Ax25Frame> = d.frames.drain(..).collect();
    drop(g);
    {
        let mut q = lock(&i.aprs_frames);
        for f in &frames {
            q.0 += 1;
            let n = q.0;
            let info = String::from_utf8_lossy(&f.info);
            let pos = sh_dsp::afsk::aprs_position(&info).or_else(|| sh_dsp::afsk::mic_e_position(&f.dst, &info));
            q.1.push_back(json!({
                "n": n, "time": now, "freq_hz": vfo_hz, "tnc2": f.tnc2(), "src": f.src, "dst": f.dst, "path": f.path,
                "info": String::from_utf8_lossy(&f.info), "lat": pos.map(|p| p.0), "lon": pos.map(|p| p.1),
                "raw": f.raw.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            }));
            while q.1.len() > 200 {
                q.1.pop_front();
            }
        }
    }
    let (on, norad) = {
        let c = lock(&i.cfg);
        // terrestrial APRS: the generic plugins, whatever satellite is selected
        (c.plugins, if c.ground_aprs { None } else { c.selected })
    };
    if on {
        let mut h = lock(&i.plugins);
        let host = h.get_or_insert_with(plugins::Host::load);
        for f in &frames {
            host.ax25(f, norad, vfo_hz, now);
        }
    }
}

/// Noise passes the 16-bit CRC now and then (twice in 6 minutes at 19k2 on 2026-12-26), so a frame
/// that is not AX.25 only counts once a second one starts with the same two bytes (its protocol's
/// header); then both are given out. AX.25 frames have callsigns to check and pass at once.
fn confirm_raw(unsure: &mut VecDeque<sh_dsp::fsk9600::RawFrame>, frames: Vec<sh_dsp::fsk9600::RawFrame>) -> Vec<sh_dsp::fsk9600::RawFrame> {
    let mut out = Vec::new();
    for f in frames {
        if f.ax25.is_some() {
            out.push(f);
            continue;
        }
        if f.data.len() < 4 {
            continue;
        }
        if let Some(k) = unsure.iter().position(|u| u.data[..2] == f.data[..2]) {
            // The earlier one stays as the pattern, emptied of its body once it was given out
            if unsure[k].data.len() > 2 {
                let first = unsure[k].clone();
                unsure[k].data.truncate(2);
                out.push(first);
            }
            out.push(f);
        } else {
            unsure.push_back(f);
            if unsure.len() > 32 {
                unsure.pop_front();
            }
        }
    }
    out
}

/// The sequence detector's thread and what goes to it
struct FskSeq {
    cut: sh_dsp::g3seq::Cutter,
    /// satellite the pieces are from
    norad: Option<u64>,
    to: std::sync::mpsc::SyncSender<sh_dsp::g3seq::Piece>,
    out: Arc<Mutex<Vec<sh_dsp::fsk9600::RawFrame>>>,
}

impl FskSeq {
    fn new(rate: f64, baud: f64, norad: Option<u64>, load: Arc<load::SeqLoad>) -> Option<Self> {
        let cut = sh_dsp::g3seq::Cutter::new(rate, baud)?;
        let (to, from) = std::sync::mpsc::sync_channel::<sh_dsp::g3seq::Piece>(2);
        let out = Arc::new(Mutex::new(Vec::new()));
        let o = out.clone();
        // It ends when the sender is dropped
        std::thread::Builder::new()
            .name("g3ruh-seq".into())
            .spawn(move || {
                for p in from {
                    let t = Instant::now();
                    let f = sh_dsp::g3seq::decode(&p);
                    load.busy_us.fetch_add(t.elapsed().as_micros() as u64, Ordering::Relaxed);
                    load.done.fetch_add(1, Ordering::Relaxed);
                    if !f.is_empty() {
                        lock(&o).extend(f);
                    }
                }
            })
            .ok()?;
        Some(FskSeq { cut, norad, to, out })
    }
}

/// Give the channel IQ to the sequence detector and take the frames it has found since. Up to
/// 9k6: its work grows with the bit rate. A phone too slow for it loses pieces, nothing else.
fn fsk_seq_feed(i: &Inner, iq: &[sh_dsp::Complex32], rate: f64, baud: f64) -> Vec<sh_dsp::fsk9600::RawFrame> {
    let norad = lock(&i.cfg).selected;
    let mut g = lock(&i.fsk_seq);
    if baud > 9600.5 || iq.is_empty() {
        *g = None;
        return Vec::new();
    }
    if !g.as_ref().is_some_and(|s| s.cut.is_for(rate, baud) && s.norad == norad) {
        *g = FskSeq::new(rate, baud, norad, i.seq_load.clone());
    }
    let Some(s) = g.as_mut() else { return Vec::new() };
    if let Some(p) = s.cut.push(iq) {
        if s.to.try_send(p).is_err() {
            i.seq_load.skipped.fetch_add(1, Ordering::Relaxed);
        }
    }
    let found = std::mem::take(&mut *lock(&s.out));
    found
}

/// Leave out what the sequence detector (the frames from `direct` on) found again: its pieces
/// overlap, and the discriminator gets the strong frames too. `keep_s`: how long a frame is
/// remembered. A beacon that repeats itself is counted each time the discriminator decodes it.
fn fsk_once(recent: &mut VecDeque<(f64, Vec<u8>)>, frames: Vec<sh_dsp::fsk9600::RawFrame>, direct: usize, now: f64, keep_s: f64) -> Vec<sh_dsp::fsk9600::RawFrame> {
    recent.retain(|r| (now - r.0).abs() < keep_s);
    let mut out = Vec::new();
    for (k, f) in frames.into_iter().enumerate() {
        if k >= direct && recent.iter().any(|r| r.1 == f.data) {
            continue;
        }
        recent.push_back((now, f.data.clone()));
        out.push(f);
    }
    out
}

/// Run the 9600 bd G3RUH decoder on the FM discriminator, and the sequence detector on the
/// channel IQ for the frames that one loses. AX.25 frames join the APRS / AX.25
/// list (and the plugins) like the AFSK ones; other frames with a good CRC (AX.100, CSP) are
/// listed raw, as hex.
fn fsk_feed(i: &Inner, disc: &[f32], iq: &[sh_dsp::Complex32], rate: f64, vfo_hz: f64) {
    if disc.is_empty() || !lock(&i.cfg).fsk9k6 {
        return;
    }
    let baud = lock(&i.cfg).fsk_baud;
    let mut g = lock(&i.fsk);
    if g.as_ref().map(|d| (d.rate() - rate).abs() > 1.0 || (d.baud() - baud).abs() > 0.5).unwrap_or(true) {
        *g = Some(sh_dsp::fsk9600::G3ruhDecoder::with_rate(rate, baud));
        lock(&i.fsk_unsure).clear();
    }
    let Some(d) = g.as_mut() else { return };
    d.process(disc);
    let mut frames: Vec<sh_dsp::fsk9600::RawFrame> = d.frames.drain(..).collect();
    drop(g);
    let direct = frames.len();
    frames.extend(fsk_seq_feed(i, iq, rate, baud));
    if frames.is_empty() {
        return;
    }
    let frames = fsk_once(&mut lock(&i.fsk_recent), frames, direct, now_unix(), 2.5 * sh_dsp::g3seq::Cutter::step_s(baud));
    let frames = confirm_raw(&mut lock(&i.fsk_unsure), frames);
    if frames.is_empty() {
        return;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs_f64()).unwrap_or(0.0);
    {
        let mut q = lock(&i.aprs_frames);
        for f in &frames {
            q.0 += 1;
            let n = q.0;
            let hex: String = f.data.iter().map(|b| format!("{b:02x}")).collect();
            q.1.push_back(match &f.ax25 {
                Some(a) => {
                    let info = String::from_utf8_lossy(&a.info);
                    let pos = sh_dsp::afsk::aprs_position(&info).or_else(|| sh_dsp::afsk::mic_e_position(&a.dst, &info));
                    json!({
                        "n": n, "time": now, "freq_hz": vfo_hz, "tnc2": a.tnc2(), "src": a.src, "dst": a.dst, "path": a.path,
                        "info": info, "lat": pos.map(|p| p.0), "lon": pos.map(|p| p.1), "modem": "9k6", "raw": hex,
                    })
                }
                None => json!({ "n": n, "time": now, "freq_hz": vfo_hz, "tnc2": format!("[9k6 {} bytes] {hex}", f.data.len()), "src": "", "modem": "9k6", "raw": hex }),
            });
            while q.1.len() > 200 {
                q.1.pop_front();
            }
        }
    }
    let (on, norad) = {
        let c = lock(&i.cfg);
        (c.plugins, if c.ground_aprs { None } else { c.selected })
    };
    if on {
        let mut h = lock(&i.plugins);
        let host = h.get_or_insert_with(plugins::Host::load);
        for f in &frames {
            host.fsk9600(f, norad, vfo_hz, now);
        }
    }
}

/// Switch the G3RUH FSK decoder; `baud` (300 bd - 76.8 kbd) changes its bit rate. In NFM the
/// channel is widened to fit the bit rate (2 x baud + 2 kHz, at least 20 kHz for 9k6 as before).
/// Returns the bit rate in use.
fn set_fsk(i: &Inner, on: bool, baud: Option<f64>) -> f64 {
    let b = {
        let mut c = lock(&i.cfg);
        c.fsk9k6 = on;
        if let Some(b) = baud.filter(|b| (300.0..=76_800.0).contains(b)) {
            c.fsk_baud = b;
        }
        c.fsk_baud
    };
    let need = if b >= 9600.0 { 20_000.0 } else { 2.0 * b + 2000.0 };
    let widen = on && {
        let c = lock(&i.cfg);
        c.mode == "NFM" && c.bw < need
    };
    if widen {
        lock(&i.cfg).bw = need;
        i.bump_params(|p| p.bw = need);
    }
    if !on {
        *lock(&i.fsk) = None;
        *lock(&i.fsk_seq) = None;
    }
    b
}

/// The decoder a downlink's SatNOGS mode and bit rate call for
#[derive(Debug, Clone, Copy, PartialEq)]
enum AutoDecoder {
    /// AFSK 1200 (APRS / AX.25)
    Afsk,
    /// FSK / GFSK / GMSK at this bit rate, G3RUH-scrambled HDLC
    Fsk(f64),
    /// LoRa (settings from the transmitter's description)
    Lora,
    /// The BME satellites' RA-coded FSK (HUNITY, MRC-100, SMOG-1, SMOG-P, ATL-1)
    Smog(sh_dsp::smog::Variant),
    /// BPSK at this symbol rate with this framing
    Bpsk(f64, sh_dsp::bpsk::BpskFraming),
    /// GomSpace AX100 ASM + Golay FSK / GMSK bursts at this bit rate (FORESAIL-1p)
    Ax100(f64),
    /// Geoscan bursts: 9k6 CC1125 framing, or Hors 1's 38k4 coded frames
    Geoscan(f64),
    /// USP (SPUTNIX / Geoscan): CCSDS-coded GMSK, all four bit rates at once
    Usp,
    /// HADES-SA or the TU Berlin satellites (see special.rs)
    Special(&'static str),
    /// Voice, CW, linear: no data decoder
    None,
    /// A data mode we cannot decode yet (BPSK, LoRa ...)
    Unsupported,
}

fn auto_decoder(mode: &str, baud: f64) -> AutoDecoder {
    let m = mode.to_uppercase();
    let m = m.trim();
    if m.contains("AFSK") || m == "APRS" {
        return AutoDecoder::Afsk;
    }
    if m.contains("LORA") {
        return AutoDecoder::Lora;
    }
    // "MSK AX.100 Mode 5", "FSK AX.100 Mode 5" (InnoCube, SNIPE, InnoSat-2 ...): ASM + Golay, no AX.25
    if (m.contains("AX.100") || m.contains("AX100")) && m.contains("MODE 5") {
        return AutoDecoder::Ax100(if baud > 0.0 { baud } else { 9600.0 });
    }
    if m.contains("FSK") || m.contains("MSK") {
        // SatNOGS: FSK, GFSK, GMSK, "FSK AX.25 G3RUH", "GFSK/BPSK" ...; no bit rate = 9k6
        return AutoDecoder::Fsk(if baud > 0.0 { baud } else { 9600.0 });
    }
    if m.contains("BPSK") {
        // most amateur BPSK downlinks with AX.25 are G3RUH-scrambled; no bit rate = 1k2
        return AutoDecoder::Bpsk(if baud > 0.0 { baud } else { 1200.0 }, sh_dsp::bpsk::BpskFraming::G3ruhHdlc);
    }
    match m {
        "" | "FM" | "FMN" | "CW" | "USB" | "LSB" | "SSB" | "AM" | "WFM" | "FM VOICE" => AutoDecoder::None,
        _ => AutoDecoder::Unsupported,
    }
}

/// The RA-coded FSK framing of a downlink, when it is one of the BME satellites (HUNITY,
/// MRC-100, SMOG-1, SMOG-P, ATL-1): by NORAD id, or by name in the SatNOGS description. SatNOGS
/// lists them as GMSK at one of the rates (HUNITY: "12k5 GMSK TLM"); they change rate in a pass.
fn smog_for(t: &sh_sat::Transmitter) -> Option<sh_dsp::smog::Variant> {
    use sh_dsp::smog::Variant;
    let v = match t.norad {
        // HUNITY (98537 was its temporary id), MRC-100
        66670 | 98537 | 56993 => Some(Variant::Mrc100),
        47964 => Some(Variant::Smog1),
        // SMOG-P, ATL-1
        44832 | 44830 => Some(Variant::SmogP),
        _ => None,
    };
    if v.is_some() {
        // CW / voice / S-band entries of these satellites are not the RA downlink
        let m = t.mode.to_uppercase();
        return if m.contains("FSK") || m.contains("MSK") { v } else { None };
    }
    let d = t.description.to_uppercase();
    if d.contains("HUNITY") || d.contains("MRC-100") || d.contains("MRC100") {
        Some(Variant::Mrc100)
    } else if d.contains("SMOG-1") {
        Some(Variant::Smog1)
    } else if d.contains("SMOG-P") || d.contains("ATL-1") {
        Some(Variant::SmogP)
    } else {
        None
    }
}

/// Satellites whose framing the SatNOGS mode does not tell (gr-satellites' satyaml files say
/// it): by NORAD id, or by a word in the description
fn special_decoder(t: &sh_sat::Transmitter) -> Option<AutoDecoder> {
    use sh_dsp::bpsk::BpskFraming;
    let m = t.mode.to_uppercase();
    let d = t.description.to_uppercase();
    match t.norad {
        // CRIMSON-1: 2k4 BPSK, AX.25 G3RUH (SatNOGS: "Mode U - Transmitter", BPSK)
        100892 if m.contains("BPSK") => return Some(AutoDecoder::Bpsk(2400.0, BpskFraming::G3ruhHdlc)),
        // ASRTU-1: 9k6 BPSK, CCSDS concatenated, differential, conventional RS
        61781 if m.contains("BPSK") || d.contains("BPSK") => {
            return Some(AutoDecoder::Bpsk(9600.0, BpskFraming::parse("CCSDS-DIFF").unwrap()))
        }
        // Hors 1 (Bauman MSTU): the 38k4 transmitter (SatNOGS "FSK 38400 bd", framing worked
        // out on SatHunterSDR's recording of 2026-12-25), the 9k6 one taken as the Geoscan
        // CC1125 framing of its sister satellites (not confirmed on a recording)
        57188 if m.contains("FSK") || m.contains("MSK") => {
            return Some(AutoDecoder::Geoscan(if t.baud > 20_000.0 { HORS_BAUD } else { 9600.0 }))
        }
        n if sh_dsp::geoscan::is_geoscan_9k6(n) && (m.contains("FSK") || m.contains("MSK")) && (t.baud == 0.0 || t.baud == 9600.0) => {
            return Some(AutoDecoder::Geoscan(9600.0))
        }
        // FORESAIL-1p: 9k6 GMSK, AX100 ASM + Golay ("Skylink")
        66778 if m.contains("MSK") || m.contains("FSK") => return Some(AutoDecoder::Ax100(if t.baud > 0.0 { t.baud } else { 9600.0 })),
        _ => {}
    }
    if d.contains("SKYLINK") && (m.contains("MSK") || m.contains("FSK")) {
        return Some(AutoDecoder::Ax100(if t.baud > 0.0 { t.baud } else { 9600.0 }));
    }
    None
}

/// A USP downlink (SPUTNIX "Unified SPUTNIX Protocol": UmKA-1, CubeSX-HSE, VIZARD, Geoscan,
/// Monitor ...): SatNOGS writes "GMSK USP" in the mode or "(USP FEC)" / "(USP)" in the
/// description. The satellites switch between 1k2 .. 9k6 (and SatNOGS' rate is often not the
/// one they use: CubeSX-HSE-3 "4k8" sent 2k4, VIZARD-meteo "2k4" sent 9k6 on 2026-12-25), so
/// the decoder listens to all four.
fn usp_for(t: &sh_sat::Transmitter) -> bool {
    let m = t.mode.to_uppercase();
    if !(m.contains("FSK") || m.contains("MSK") || m.contains("USP")) {
        return false;
    }
    let has = |s: &str| s.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "USP");
    has(&m) || has(&t.description.to_uppercase())
}

/// Bandwidth USP needs in NFM: 9k6 GMSK (+-7 kHz) with room for the dongle's offset
const USP_BW: f64 = 25_000.0;

/// Switch the USP decoder. In NFM the channel is widened to fit the 9k6 mode.
fn set_usp(i: &Inner, on: bool) {
    let widen = {
        let mut c = lock(&i.cfg);
        c.usp = on;
        on && c.mode == "NFM" && c.bw < USP_BW
    };
    if widen {
        lock(&i.cfg).bw = USP_BW;
        i.bump_params(|p| p.bw = USP_BW);
    }
    if !on {
        *lock(&i.usp) = None;
    }
}

/// Run the USP decoder on the channel IQ. Frames join the AX.25 / packet list (modem "usp"):
/// the AX.25 frame inside as TNC2 (callsigns, printable text, hex).
fn usp_feed(i: &Inner, iq: &[sh_dsp::Complex32], rate: f64, vfo_hz: f64) {
    if iq.is_empty() || !lock(&i.cfg).usp {
        return;
    }
    let mut g = lock(&i.usp);
    if g.as_ref().map(|d| (d.rate() - rate).abs() > 1.0).unwrap_or(true) {
        *g = Some(sh_dsp::usp::UspDecoder::new(rate));
    }
    let Some(d) = g.as_mut() else { return };
    d.process_iq(iq);
    if d.frames.is_empty() {
        return;
    }
    let frames: Vec<sh_dsp::usp::UspFrame> = d.frames.drain(..).collect();
    drop(g);
    let now = now_unix();
    let mut q = lock(&i.aprs_frames);
    for f in &frames {
        q.0 += 1;
        let n = q.0;
        let hex: String = f.payload.iter().map(|b| format!("{b:02x}")).collect();
        let ax = f.ax25();
        let info = ax.as_ref().map(|a| sh_dsp::smog::ascii_runs(&a.info)).unwrap_or_default();
        q.1.push_back(json!({
            "n": n, "time": now, "freq_hz": vfo_hz, "modem": "usp", "baud": f.baud,
            "src": ax.as_ref().map(|a| a.src.clone()).unwrap_or_default(),
            "dst": ax.as_ref().map(|a| a.dst.clone()).unwrap_or_default(),
            "corrected": f.bit_errors, "rs_corrected": f.rs_errors, "snr_db": f.snr_db, "raw": hex, "info": info,
            "tnc2": format!("[{} {} B, {} bits / {} RS fixed, SNR {:.1} dB] {}", sh_dsp::usp::label(f.baud), f.payload.len(), f.bit_errors, f.rs_errors, f.snr_db, f.text()),
        }));
    }
    while q.1.len() > 200 {
        q.1.pop_front();
    }
}

fn usp_status(i: &Inner, on: bool) -> Value {
    let g = lock(&i.usp);
    let d = g.as_ref();
    let rate = d.map(|d| d.last_baud).unwrap_or(0.0);
    // the panel's label: the rate heard last, else the one SatNOGS lists
    let tx_baud = *lock(&i.usp_tx_baud);
    let label = if rate > 0.0 {
        sh_dsp::usp::label(rate)
    } else if tx_baud > 0.0 {
        sh_dsp::usp::label(tx_baud)
    } else {
        "USP".into()
    };
    json!({
        "on": on, "label": label,
        "count": d.map(|d| d.count).unwrap_or(0), "bad": d.map(|d| d.bad).unwrap_or(0), "rate": rate,
    })
}

/// Bandwidth the RA downlink needs in NFM: the 12.5 kbd mode (deviation 3125 Hz, ~19 kHz
/// Carson) plus room for Doppler and the dongle's offset, as `demod_for` gives a 12.5 kbd GMSK
const SMOG_BW: f64 = 31_000.0;

/// Switch the HUNITY / SMOG decoder (and its framing). In NFM the channel is widened to fit the
/// 12.5 kbd mode. Returns the framing in use.
fn set_smog(i: &Inner, on: bool, variant: Option<sh_dsp::smog::Variant>) -> sh_dsp::smog::Variant {
    let v = {
        let mut c = lock(&i.cfg);
        c.smog = on;
        if let Some(v) = variant {
            c.smog_variant = v.name().into();
        }
        sh_dsp::smog::Variant::parse(&c.smog_variant).unwrap_or(sh_dsp::smog::Variant::Mrc100)
    };
    let widen = on && {
        let c = lock(&i.cfg);
        c.mode == "NFM" && c.bw < SMOG_BW
    };
    if widen {
        lock(&i.cfg).bw = SMOG_BW;
        i.bump_params(|p| p.bw = SMOG_BW);
    }
    let mut g = lock(&i.smog);
    if !on || g.as_ref().is_some_and(|d| d.variant() != v) {
        *g = None;
    }
    v
}

/// Run the HUNITY / SMOG decoder on the channel IQ. Frames join the AX.25 / packet list (modem
/// "smog"), as hex with the printable text in them; signalling packets (the next bit rate) too.
fn smog_feed(i: &Inner, iq: &[sh_dsp::Complex32], rate: f64, vfo_hz: f64) {
    if iq.is_empty() || !lock(&i.cfg).smog {
        return;
    }
    let v = sh_dsp::smog::Variant::parse(&lock(&i.cfg).smog_variant).unwrap_or(sh_dsp::smog::Variant::Mrc100);
    let mut g = lock(&i.smog);
    if g.as_ref().map(|d| (d.rate() - rate).abs() > 1.0 || d.variant() != v).unwrap_or(true) {
        *g = Some(sh_dsp::smog::SmogDecoder::new(rate, v));
    }
    let Some(d) = g.as_mut() else { return };
    d.process_iq(iq);
    if d.frames.is_empty() && d.signals.is_empty() {
        return;
    }
    let frames: Vec<sh_dsp::smog::SmogFrame> = d.frames.drain(..).collect();
    let signals: Vec<sh_dsp::smog::Signal> = d.signals.drain(..).collect();
    drop(g);
    let now = now_unix();
    let mut q = lock(&i.aprs_frames);
    for f in &frames {
        q.0 += 1;
        let n = q.0;
        let hex: String = f.data.iter().map(|b| format!("{b:02x}")).collect();
        let label = smog_label(f.variant, f.baud);
        let text = sh_dsp::smog::ascii_runs(&f.data);
        q.1.push_back(json!({
            "n": n, "time": now, "freq_hz": vfo_hz, "src": "", "modem": "smog", "framing": f.variant.name(), "baud": f.baud,
            "corrected": f.corrected, "raw": hex, "info": text,
            "tnc2": format!("[{label} {} B, {} fixed] {}{hex}", f.data.len(), f.corrected, if text.is_empty() { String::new() } else { format!("{text} | ") }),
        }));
    }
    for s in &signals {
        q.0 += 1;
        let n = q.0;
        q.1.push_back(json!({
            "n": n, "time": now, "freq_hz": vfo_hz, "src": "", "modem": "smog", "baud": s.baud, "signalling": true,
            "next_baud": s.next_baud, "coding": s.coding, "tnc2": format!("[{}] {}", smog_label(v, s.baud), s.text()),
        }));
    }
    while q.1.len() > 200 {
        q.1.pop_front();
    }
}

/// "HUNITY 5k", "SMOG-1 1k25"
fn smog_label(v: sh_dsp::smog::Variant, baud: f64) -> String {
    let name = if v == sh_dsp::smog::Variant::Mrc100 { "HUNITY" } else { v.name() };
    let k = baud / 1000.0;
    let r = if (k - k.round()).abs() < 1e-9 { format!("{}k", k as u64) } else { format!("{}", k).replacen('.', "k", 1) };
    format!("{name} {r}")
}

fn smog_status(i: &Inner, on: bool) -> Value {
    let variant = lock(&i.cfg).smog_variant.clone();
    let g = lock(&i.smog);
    let d = g.as_ref();
    json!({
        "on": on, "variant": variant,
        "count": d.map(|d| d.count).unwrap_or(0), "bad": d.map(|d| d.bad).unwrap_or(0),
        "rate": d.map(|d| d.last_baud).unwrap_or(0.0), "signals": d.map(|d| d.signals_count).unwrap_or(0),
    })
}

/// Switch the BPSK decoder; `baud` (300 bd - 76.8 kbd) and `framing` change it. In NFM the
/// channel is widened to the signal plus room for the carrier offset (2 x baud + 8 kHz).
/// Returns (symbol rate, framing) in use.
/// FM channel the data decoders that are on need (Hz); None when none of them is on
fn data_channel_bw(c: &Config) -> Option<f64> {
    let mut w: Option<f64> = None;
    let mut need = |on: bool, bw: f64| {
        if on {
            w = Some(w.unwrap_or(0.0).max(bw));
        }
    };
    need(c.aprs, 16_000.0);
    need(c.fsk9k6, if c.fsk_baud >= 9600.0 { (2.0 * c.fsk_baud + 6000.0).max(20_000.0) } else { 2.0 * c.fsk_baud + 6000.0 });
    need(c.smog, SMOG_BW);
    need(c.usp, USP_BW);
    need(c.bpsk, 2.0 * c.bpsk_baud + 8000.0);
    // the burst receivers search +-5 kHz (more at fast rates) around the VFO for each burst
    need(c.ax100, sh_dsp::fsk9600::FskIqDecoder::channel_bw(c.ax100_baud));
    need(c.geoscan, sh_dsp::fsk9600::FskIqDecoder::channel_bw(c.geoscan_baud));
    w
}

/// BPSK has its carrier in the middle of the signal: in SSB, listen with the carrier at 1.5 kHz,
/// so the bursts are heard as a tone (at the VFO itself half of the signal would be cut off).
fn bpsk_beat(c: &Config, mode: Mode) -> f64 {
    match mode {
        Mode::Usb if c.bpsk => 1500.0,
        Mode::Lsb if c.bpsk => -1500.0,
        _ => 0.0,
    }
}

/// Write the selected satellite into the frames just decoded, so the panel does not show one
/// satellite's frames under the next one
fn stamp_frames(i: &Inner) {
    if lock(&i.aprs_frames).1.back().is_none_or(|f| f.get("sat").is_some()) {
        return;
    }
    let sel = lock(&i.cfg).selected;
    let mut q = lock(&i.aprs_frames);
    for f in q.1.iter_mut().rev() {
        if f.get("sat").is_some() {
            break;
        }
        f["sat"] = json!(sel);
    }
}

fn set_bpsk(i: &Inner, on: bool, baud: Option<f64>, framing: Option<sh_dsp::bpsk::BpskFraming>) -> (f64, sh_dsp::bpsk::BpskFraming) {
    let (b, f) = {
        let mut c = lock(&i.cfg);
        c.bpsk = on;
        if let Some(b) = baud.filter(|b| (300.0..=76_800.0).contains(b)) {
            c.bpsk_baud = b;
        }
        if let Some(f) = framing {
            c.bpsk_framing = f.key().into();
        }
        (c.bpsk_baud, sh_dsp::bpsk::BpskFraming::parse(&c.bpsk_framing).unwrap_or(sh_dsp::bpsk::BpskFraming::G3ruhHdlc))
    };
    let need = 2.0 * b + 8000.0;
    let widen = on && {
        let c = lock(&i.cfg);
        c.mode == "NFM" && c.bw < need
    };
    if widen {
        lock(&i.cfg).bw = need;
        i.bump_params(|p| p.bw = need);
    }
    let mut g = lock(&i.bpsk);
    if !on || g.as_ref().is_some_and(|d| (d.baud() - b).abs() > 0.5 || d.framing() != f) {
        *g = None;
    }
    (b, f)
}

/// "BPSK 2k4", "BPSK 9k6"
fn bpsk_label(baud: f64) -> String {
    let k = baud / 1000.0;
    let r = if (k - k.round()).abs() < 1e-9 { format!("{}k", k as u64) } else { format!("{}", k).replacen('.', "k", 1) };
    format!("BPSK {r}")
}

/// A CCSDS TM frame's primary header in words: "TM SCID 50 VC 2 #200" (the short 5-byte
/// header of ASRTU-1 and the BY02 family carries the same first fields)
fn tm_header(d: &[u8]) -> String {
    if d.len() < 4 {
        return String::new();
    }
    let w = u16::from_be_bytes([d[0], d[1]]);
    format!("TM SCID {} VC {} #{}", (w >> 4) & 0x3ff, (w >> 1) & 7, d[3])
}

/// Run the BPSK decoder on the channel IQ. AX.25 frames join the list like the 9k6 ones (and
/// the plugins); CCSDS frames as hex with their TM header.
fn bpsk_feed(i: &Inner, iq: &[sh_dsp::Complex32], rate: f64, vfo_hz: f64) {
    let (on, baud, framing) = {
        let c = lock(&i.cfg);
        (c.bpsk, c.bpsk_baud, c.bpsk_framing.clone())
    };
    if iq.is_empty() || !on {
        return;
    }
    let f = sh_dsp::bpsk::BpskFraming::parse(&framing).unwrap_or(sh_dsp::bpsk::BpskFraming::G3ruhHdlc);
    let mut g = lock(&i.bpsk);
    if g.as_ref().map(|d| (d.rate() - rate).abs() > 1.0 || (d.baud() - baud).abs() > 0.5 || d.framing() != f).unwrap_or(true) {
        // the symbol clock needs ~4 samples per symbol
        if rate < 4.0 * baud {
            *g = None;
            return;
        }
        *g = Some(sh_dsp::bpsk::BpskDecoder::new(rate, baud, f));
    }
    let Some(d) = g.as_mut() else { return };
    d.process_iq(iq);
    if d.frames.is_empty() {
        return;
    }
    let frames: Vec<sh_dsp::bpsk::BpskFrame> = d.frames.drain(..).collect();
    drop(g);
    let now = now_unix();
    let label = bpsk_label(baud);
    let mut ax = Vec::new();
    {
        let mut q = lock(&i.aprs_frames);
        for fr in &frames {
            q.0 += 1;
            let n = q.0;
            let hex: String = fr.data.iter().map(|b| format!("{b:02x}")).collect();
            q.1.push_back(match &fr.ax25 {
                Some(a) => {
                    let info = String::from_utf8_lossy(&a.info);
                    let pos = sh_dsp::afsk::aprs_position(&info).or_else(|| sh_dsp::afsk::mic_e_position(&a.dst, &info));
                    ax.push(sh_dsp::fsk9600::RawFrame { data: fr.data.clone(), ax25: Some(a.clone()), fixed: 0 });
                    json!({
                        "n": n, "time": now, "freq_hz": vfo_hz, "tnc2": a.tnc2(), "src": a.src, "dst": a.dst, "path": a.path,
                        "info": info, "lat": pos.map(|p| p.0), "lon": pos.map(|p| p.1), "modem": "bpsk", "baud": baud, "raw": hex,
                    })
                }
                None => {
                    let text = sh_dsp::smog::ascii_runs(&fr.data);
                    json!({
                        "n": n, "time": now, "freq_hz": vfo_hz, "src": "", "modem": "bpsk", "baud": baud, "framing": f.key(),
                        "corrected": fr.corrected, "raw": hex, "info": text,
                        "tnc2": format!("[{label} {} {} B, {} fixed] {}{hex}", tm_header(&fr.data), fr.data.len(), fr.corrected,
                            if text.is_empty() { String::new() } else { format!("{text} | ") }),
                    })
                }
            });
        }
        while q.1.len() > 200 {
            q.1.pop_front();
        }
    }
    let (plug, norad) = {
        let c = lock(&i.cfg);
        (c.plugins, if c.ground_aprs { None } else { c.selected })
    };
    if plug && !ax.is_empty() {
        let mut h = lock(&i.plugins);
        let host = h.get_or_insert_with(plugins::Host::load);
        for f in &ax {
            host.fsk9600(f, norad, vfo_hz, now);
        }
    }
}

fn bpsk_status(i: &Inner, c: &Config) -> Value {
    let g = lock(&i.bpsk);
    let d = g.as_ref();
    json!({
        "on": c.bpsk, "baud": c.bpsk_baud, "framing": c.bpsk_framing,
        "count": d.map(|d| d.count).unwrap_or(0), "bad": d.map(|d| d.bad).unwrap_or(0),
        // carrier: where the acquisition last saw it (Hz from the VFO) and how strong its line was
        "locked": d.map(|d| d.demod().since_seen < (d.demod().rate() as u64)).unwrap_or(false),
        "carrier_hz": d.map(|d| d.demod().carrier_hz).unwrap_or(0.0), "line_db": d.map(|d| d.demod().acq_db).unwrap_or(0.0),
    })
}

/// Hors 1's fast downlink: the Geoscan decoder at this rate uses its 38k4 framing
const HORS_BAUD: f64 = 38_400.0;

/// Switch the Geoscan burst decoder (9k6 CC1125 framing, or Hors 1's at 38k4). As for AX100 the
/// NFM channel is widened to hold the bursts anywhere in the search range.
fn set_geoscan(i: &Inner, on: bool, baud: Option<f64>) -> f64 {
    let b = {
        let mut c = lock(&i.cfg);
        c.geoscan = on;
        if let Some(b) = baud.filter(|b| (1200.0..=76_800.0).contains(b)) {
            c.geoscan_baud = b;
        }
        c.geoscan_baud
    };
    let need = sh_dsp::fsk9600::FskIqDecoder::channel_bw(b);
    let widen = on && {
        let c = lock(&i.cfg);
        c.mode == "NFM" && c.bw < need
    };
    if widen {
        lock(&i.cfg).bw = need;
        i.bump_params(|p| p.bw = need);
    }
    let mut g = lock(&i.geoscan);
    if !on || g.as_ref().is_some_and(|d| (d.baud() - b).abs() > 0.5) {
        *g = None;
    }
    b
}

/// The Geoscan decoder's label: "Geoscan 9k6", "Hors 38k4"
fn geoscan_label(baud: f64) -> String {
    let k = baud / 1000.0;
    let r = if (k - k.round()).abs() < 1e-9 { format!("{}k", k as u64) } else { format!("{k}").replacen('.', "k", 1) };
    if (baud - HORS_BAUD).abs() < 1.0 { format!("Hors {r}") } else { format!("Geoscan {r}") }
}

/// Run the Geoscan burst decoder on the channel IQ; frames (CRC checked) join the list as hex
fn geoscan_feed(i: &Inner, iq: &[sh_dsp::Complex32], rate: f64, vfo_hz: f64) {
    let (on, baud) = {
        let c = lock(&i.cfg);
        (c.geoscan, c.geoscan_baud)
    };
    if iq.is_empty() || !on {
        return;
    }
    let mut g = lock(&i.geoscan);
    if g.as_ref().map(|d| (d.rate() - rate).abs() > 1.0 || (d.baud() - baud).abs() > 0.5).unwrap_or(true) {
        // the burst receiver interpolates to 4 samples per bit; below ~2.2 the signal does not fit
        if rate < 2.2 * baud {
            *g = None;
            return;
        }
        let mk: fn(f64, f64) -> sh_dsp::fsk9600::G3ruhDecoder =
            if (baud - HORS_BAUD).abs() < 1.0 { sh_dsp::fsk9600::G3ruhDecoder::hors38k4 } else { sh_dsp::fsk9600::G3ruhDecoder::geoscan };
        *g = Some(sh_dsp::fsk9600::FskIqDecoder::build(rate, baud, mk));
    }
    let Some(d) = g.as_mut() else { return };
    d.process_iq(iq);
    if d.frames.is_empty() {
        return;
    }
    let frames: Vec<sh_dsp::fsk9600::RawFrame> = d.frames.drain(..).collect();
    drop(g);
    let now = now_unix();
    let label = geoscan_label(baud);
    let mut q = lock(&i.aprs_frames);
    let hors = (baud - HORS_BAUD).abs() < 1.0;
    for fr in &frames {
        // Bits repaired with the CRC now and then make a packet of noise
        if !hors && fr.fixed > 0 && !sh_dsp::geoscan_tm::plausible(&fr.data) {
            continue;
        }
        q.0 += 1;
        let n = q.0;
        let hex: String = fr.data.iter().map(|b| format!("{b:02x}")).collect();
        let text = if hors { hors_text(i, now, &fr.data) } else { lock(&i.geoscan_out).push(now, &fr.data, fr.fixed == 0) };
        let from = if hors { None } else { sh_dsp::geoscan_tm::sender(&fr.data).map(|s| s.0) };
        q.1.push_back(json!({
            "n": n, "time": now, "freq_hz": vfo_hz, "src": "", "from": from, "modem": "geoscan", "baud": baud, "raw": hex, "fixed": fr.fixed, "info": text,
            "tnc2": format!("[{label} {} B] {}{hex}", fr.data.len(), if text.is_empty() { String::new() } else { format!("{text} | ") }),
        }));
    }
    while q.1.len() > 200 {
        q.1.pop_front();
    }
}

/// What a Hors 1 frame says (docs/HORS.md): the blocks it completes and its other messages
fn hors_text(i: &Inner, now: f64, frame: &[u8]) -> String {
    let mut h = lock(&i.hors);
    let before = h.1.blocks;
    let items = h.1.push(now, frame);
    if h.1.blocks > before {
        h.0 = now;
    }
    if items.is_empty() {
        // parts of a block that is still coming
        let m = sh_dsp::hors::messages(frame);
        return m.first().map(|f| format!("node {:02x} block, {} messages", f.node(), m.len())).unwrap_or_default();
    }
    items.iter().map(|x| x.text()).collect::<Vec<_>>().join("; ")
}

/// Hors 1's last whole telemetry block, for the panel; none 15 minutes after it came (the pass
/// is over)
fn hors_telemetry(i: &Inner, now: f64) -> Option<String> {
    let h = lock(&i.hors);
    ((now - h.0).abs() < 900.0).then(|| h.1.last.as_ref().map(|m| m.text())).flatten()
}

/// The Geoscan picture to show, drawn (takes a while: never on the receiver's thread)
pub(crate) fn geoscan_image(i: &Inner) -> Option<(&'static str, sh_dsp::geoscan_pic::Drawn)> {
    let sel = lock(&i.cfg).selected;
    let (name, p) = lock(&i.geoscan_out).picture(now_unix(), sel).map(|p| (p.name, p.pic.clone()))?;
    p.draw().map(|d| (name, d))
}

fn geoscan_status(i: &Inner, c: &Config) -> Value {
    let telemetry = if (c.geoscan_baud - HORS_BAUD).abs() < 1.0 { hors_telemetry(i, now_unix()) } else { lock(&i.geoscan_out).telemetry(now_unix()) };
    let picture = if c.geoscan && (c.geoscan_baud - HORS_BAUD).abs() >= 1.0 {
        lock(&i.geoscan_out).picture(now_unix(), c.selected).map(|p| {
            json!({ "sat": p.name, "norad": p.norad, "file": format!("{:04x}", p.file), "time": p.last, "parts": p.pic.parts(), "total": p.pic.total() })
        })
    } else {
        None
    };
    let g = lock(&i.geoscan);
    let d = g.as_ref();
    json!({
        "on": c.geoscan, "baud": c.geoscan_baud, "label": geoscan_label(c.geoscan_baud),
        "count": d.map(|d| d.count).unwrap_or(0), "bad": d.map(|d| d.dec.bad_crc).unwrap_or(0),
        "bursts": d.map(|d| d.bursts).unwrap_or(0), "offset_hz": d.map(|d| d.offset_hz()).unwrap_or(0.0),
        "telemetry": telemetry, "picture": picture,
    })
}

/// Switch the AX100 ASM + Golay decoder (FORESAIL-1p). Its burst receiver filters for itself
/// and searches +-5 kHz around the VFO for each burst, so the NFM channel has to hold the
/// bursts anywhere in that range (FskIqDecoder::channel_bw: 32.7 kHz at 9k6).
fn set_ax100(i: &Inner, on: bool, baud: Option<f64>) -> f64 {
    let b = {
        let mut c = lock(&i.cfg);
        c.ax100 = on;
        if let Some(b) = baud.filter(|b| (1200.0..=76_800.0).contains(b)) {
            c.ax100_baud = b;
        }
        c.ax100_baud
    };
    let need = sh_dsp::fsk9600::FskIqDecoder::channel_bw(b);
    let widen = on && {
        let c = lock(&i.cfg);
        c.mode == "NFM" && c.bw < need
    };
    if widen {
        lock(&i.cfg).bw = need;
        i.bump_params(|p| p.bw = need);
    }
    let mut g = lock(&i.ax100);
    if !on || g.as_ref().is_some_and(|d| (d.baud() - b).abs() > 0.5) {
        *g = None;
    }
    b
}

/// Run the AX100 burst decoder on the channel IQ; frames (RS-corrected) join the list as hex
/// with the printable text in them (FORESAIL-1p's start with its callsign, OH2F1S)
fn ax100_feed(i: &Inner, iq: &[sh_dsp::Complex32], rate: f64, vfo_hz: f64) {
    let (on, baud) = {
        let c = lock(&i.cfg);
        (c.ax100, c.ax100_baud)
    };
    if iq.is_empty() || !on {
        return;
    }
    let mut g = lock(&i.ax100);
    if g.as_ref().map(|d| (d.rate() - rate).abs() > 1.0 || (d.baud() - baud).abs() > 0.5).unwrap_or(true) {
        if rate < 2.2 * baud {
            *g = None;
            return;
        }
        *g = Some(sh_dsp::fsk9600::FskIqDecoder::build(rate, baud, sh_dsp::fsk9600::G3ruhDecoder::ax100_asm));
    }
    let Some(d) = g.as_mut() else { return };
    d.process_iq(iq);
    if d.frames.is_empty() {
        return;
    }
    let frames: Vec<sh_dsp::fsk9600::RawFrame> = d.frames.drain(..).collect();
    drop(g);
    let now = now_unix();
    let k = baud / 1000.0;
    let label = if (k - k.round()).abs() < 1e-9 { format!("AX100 {}k", k as u64) } else { format!("AX100 {}", k).replacen('.', "k", 1) };
    let mut q = lock(&i.aprs_frames);
    for fr in &frames {
        q.0 += 1;
        let n = q.0;
        let hex: String = fr.data.iter().map(|b| format!("{b:02x}")).collect();
        let text = sh_dsp::smog::ascii_runs(&fr.data);
        q.1.push_back(json!({
            "n": n, "time": now, "freq_hz": vfo_hz, "src": "", "modem": "ax100", "baud": baud, "raw": hex, "info": text,
            "tnc2": format!("[{label} {} B] {}{hex}", fr.data.len(), if text.is_empty() { String::new() } else { format!("{text} | ") }),
        }));
    }
    while q.1.len() > 200 {
        q.1.pop_front();
    }
}

fn ax100_status(i: &Inner, c: &Config) -> Value {
    let g = lock(&i.ax100);
    let d = g.as_ref();
    json!({
        "on": c.ax100, "baud": c.ax100_baud,
        "count": d.map(|d| d.count).unwrap_or(0), "bad": d.map(|d| d.dec.bad_crc).unwrap_or(0),
        "bursts": d.map(|d| d.bursts).unwrap_or(0), "offset_hz": d.map(|d| d.offset_hz()).unwrap_or(0.0),
    })
}

fn fsk_status(i: &Inner, on: bool) -> Value {
    let g = lock(&i.fsk);
    json!({ "baud": lock(&i.cfg).fsk_baud, "on": on, "count": g.as_ref().map(|d| d.count).unwrap_or(0), "bad_crc": g.as_ref().map(|d| d.bad_crc).unwrap_or(0) })
}

/// LoRa decoder state in the DSP thread: its own mixer onto the VFO, the decoder (which
/// decimates the full-rate stream itself to about the LoRa bandwidth)
struct LoraRx {
    dec: sh_dsp::lora::LoraDecoder,
    nco: sh_dsp::Nco,
    rate: f64,
    offset: f64,
    params: sh_dsp::lora::LoraParams,
    buf: Vec<sh_dsp::Complex32>,
}

fn lora_params(c: &Config) -> sh_dsp::lora::LoraParams {
    // sync word 0: any (a first look at an unknown transmitter)
    let sync_word = (c.lora_sync != 0).then_some(c.lora_sync);
    sh_dsp::lora::LoraParams { sf: c.lora_sf, bw: c.lora_bw, cr: c.lora_cr, sync_word, ..Default::default() }
}

/// Run the LoRa decoder on the receiver's IQ (`offset` = VFO - centre). Frames join the
/// APRS / AX.25 list with modem "lora", the payload as hex (and printable ASCII).
fn lora_feed(i: &Inner, x: &[sh_dsp::Complex32], rate: f64, offset: f64, vfo_hz: f64) {
    let (on, p) = {
        let c = lock(&i.cfg);
        (c.lora, lora_params(&c))
    };
    if !on || x.is_empty() {
        return;
    }
    let mut g = lock(&i.lora);
    if rate < p.bw * 1.02 {
        i.lora_low.store(true, Ordering::Relaxed);
        *g = None;
        return;
    }
    i.lora_low.store(false, Ordering::Relaxed);
    if g.as_ref().map(|l| (l.rate - rate).abs() > 0.5 || l.params != p).unwrap_or(true) {
        *g = Some(LoraRx { dec: sh_dsp::lora::LoraDecoder::new(rate, p), nco: sh_dsp::Nco::new(offset, rate), rate, offset, params: p, buf: Vec::new() });
    }
    let Some(l) = g.as_mut() else { return };
    if (l.offset - offset).abs() > 0.1 {
        l.nco.set(offset, rate);
        l.offset = offset;
    }
    let (carrier, doppler) = *lock(&i.lora_rf);
    l.dec.set_rf(if carrier > 0.0 { carrier } else { vfo_hz }, doppler);
    l.buf.clear();
    for v in x {
        let m = l.nco.next();
        l.buf.push(*v * m);
    }
    let buf = std::mem::take(&mut l.buf);
    l.dec.process(&buf);
    l.buf = buf;
    if l.dec.frames.is_empty() {
        return;
    }
    let frames: Vec<sh_dsp::lora::LoraFrame> = l.dec.frames.drain(..).collect();
    drop(g);
    let now = now_unix();
    let mut q = lock(&i.aprs_frames);
    for f in frames.iter().filter(|f| f.crc_ok) {
        q.0 += 1;
        let n = q.0;
        let hex: String = f.payload.iter().map(|b| format!("{b:02x}")).collect();
        let ascii: String = f.payload.iter().map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '.' }).collect();
        let label = sh_dsp::lora::LoraParams { sf: f.sf, bw: f.bw, ..Default::default() }.label();
        q.1.push_back(json!({
            "n": n, "time": now, "freq_hz": vfo_hz, "src": "", "modem": "lora", "raw": hex, "info": ascii, "ascii": ascii,
            "tnc2": format!("[LoRa {label} {} B, SNR {:.1} dB] {ascii} | {hex}", f.payload.len(), f.snr_db),
            "crc": f.has_crc, "snr_db": f.snr_db, "cfo_hz": f.cfo_hz, "sf": f.sf, "bw": f.bw, "cr": f.cr,
        }));
        while q.1.len() > 200 {
            q.1.pop_front();
        }
    }
}

/// Switch the LoRa decoder and / or change its settings. Returns the settings in use.
fn set_lora(i: &Inner, on: bool, sf: Option<u8>, bw: Option<f64>, cr: Option<u8>, sync: Option<u8>) -> sh_dsp::lora::LoraParams {
    let mut c = lock(&i.cfg);
    c.lora = on;
    if let Some(v) = sf.filter(|v| (7..=12).contains(v)) {
        c.lora_sf = v;
    }
    if let Some(v) = bw.filter(|v| (7_000.0..=500_000.0).contains(v)) {
        c.lora_bw = v;
    }
    match cr {
        Some(v @ 1..=4) => c.lora_cr = v,
        Some(v @ 5..=8) => c.lora_cr = v - 4,
        _ => {}
    }
    if let Some(v) = sync {
        c.lora_sync = v;
    }
    let p = lora_params(&c);
    drop(c);
    if !on {
        *lock(&i.lora) = None;
    }
    p
}

fn lora_status(i: &Inner, on: bool, p: sh_dsp::lora::LoraParams) -> Value {
    let g = lock(&i.lora);
    let d = g.as_ref().map(|l| &l.dec);
    json!({
        "on": on, "sf": p.sf, "bw": p.bw, "cr": p.cr, "sync_word": p.sync_word, "label": p.label(),
        "rate_ok": !i.lora_low.load(Ordering::Relaxed),
        "count": d.map(|d| d.count).unwrap_or(0), "bad_crc": d.map(|d| d.bad_crc).unwrap_or(0),
        "bad_header": d.map(|d| d.bad_header).unwrap_or(0), "other_sync": d.map(|d| d.other_sync).unwrap_or(0),
        "last_snr": d.and_then(|d| d.last_snr), "last_cfo": d.and_then(|d| d.last_cfo), "busy": d.map(|d| d.busy()).unwrap_or(false),
    })
}

/// Run the SSTV decoder on new audio; finished pictures go to the list.
fn sstv_feed(i: &Inner, audio: &[f32]) {
    let want = lock(&i.cfg).sstv;
    let mut g = lock(&i.sstv);
    if g.is_none() && want {
        *g = Some(sh_dsp::sstv::SstvDecoder::new(sh_dsp::demod::AUDIO_RATE));
    }
    let Some(d) = g.as_mut() else { return };
    d.process(audio);
    if d.done.is_empty() {
        return;
    }
    let pics: Vec<_> = d.done.drain(..).collect();
    drop(g);
    let mut q = lock(&i.sstv_pics);
    for p in pics {
        q.0 += 1;
        q.1.push_back(p);
        while q.1.len() > 4 {
            q.1.pop_front();
        }
    }
}

/// SSTV state: on, the picture being received (mode, rows), how many are finished.
pub(crate) fn sstv_status(i: &Inner, on: bool) -> Value {
    // lock order: sstv, then sstv_pics
    let rx = lock(&i.sstv).as_ref().and_then(|d| d.current().map(|c| json!({ "mode": c.mode.name(), "rows": c.rows, "height": c.height, "syncs": c.syncs_found })));
    let q = lock(&i.sstv_pics);
    json!({ "on": on, "receiving": rx, "count": q.0, "last": q.1.back().map(|p| json!({ "mode": p.mode.name(), "rows": p.rows, "height": p.height })) })
}

/// The picture being received (`current`) or the last finished one, with its number (0 = in progress).
pub(crate) fn sstv_image(i: &Inner, current: bool) -> Option<(sh_dsp::sstv::SstvImage, u64)> {
    if current {
        if let Some(c) = lock(&i.sstv).as_ref().and_then(|d| d.current().cloned()) {
            return Some((c, 0));
        }
    }
    let q = lock(&i.sstv_pics);
    q.1.back().cloned().map(|p| (p, q.0))
}

fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(b.len() * 4 / 3 + 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

/// Plugin output after number `since`, and which plugins are loaded.
pub(crate) fn plugin_out(i: &Inner, since: u64) -> Value {
    let on = lock(&i.cfg).plugins;
    let mut h = lock(&i.plugins);
    let mut v = if on { h.get_or_insert_with(plugins::Host::load).since(since) } else { json!({ "plugins": [], "errors": [], "count": 0, "out": [] }) };
    v["on"] = on.into();
    v
}

/// Plugin state and the last `n` outputs (no loading here: status is polled often).
pub(crate) fn plugin_status(i: &Inner, on: bool, n: usize) -> Value {
    let h = lock(&i.plugins);
    match h.as_ref() {
        Some(h) => {
            let skip = h.out.1.len().saturating_sub(n);
            json!({ "on": on, "loaded": h.ids(), "errors": h.errors, "count": h.out.0, "out": h.out.1.iter().skip(skip).cloned().collect::<Vec<_>>(), "pins": h.pins })
        }
        None => json!({ "on": on, "loaded": [], "errors": [], "count": 0, "out": [], "pins": [] }),
    }
}

/// APRS decoder state and the last `n` frames.
pub(crate) fn aprs_status(i: &Inner, on: bool, n: usize) -> Value {
    // lock order everywhere: aprs, then aprs_frames
    let bad = lock(&i.aprs).as_ref().map(|d| d.bad_crc).unwrap_or(0);
    let sel = lock(&i.cfg).selected;
    let q = lock(&i.aprs_frames);
    let skip = q.1.len().saturating_sub(n);
    let here = q.1.iter().filter(|f| f["sat"].as_u64() == sel && f.get("band").is_none()).count();
    json!({ "on": on, "count": q.0, "count_sat": here, "bad_crc": bad, "frames": q.1.iter().skip(skip).cloned().collect::<Vec<_>>() })
}

/// Frames with a number above `since` (the lab link polls with the last number it saw).
pub(crate) fn aprs_since(i: &Inner, since: u64) -> Value {
    let bad = lock(&i.aprs).as_ref().map(|d| d.bad_crc).unwrap_or(0);
    let q = lock(&i.aprs_frames);
    json!({ "count": q.0, "bad_crc": bad, "frames": q.1.iter().filter(|f| f["n"].as_u64().unwrap_or(0) > since).cloned().collect::<Vec<_>>() })
}

fn sat_list(i: &Inner) -> Value {
    let s = lock(&i.sat);
    let c = lock(&i.cfg);
    let now = now_unix() + lock(&i.time_shift).0;
    let rows: Vec<&sat::Row> = s.rows.iter().filter(|r| r.pass.los >= now || r.pass.always).collect();
    let age = sat::cache_age_hours(&i.dir);
    json!({
        "now": now,
        "rows": rows,
        "stats": {
            "satellites": s.stats.satellites, "tles": s.stats.tles, "transmitters": s.stats.transmitters,
            "hungarian": s.stats.hungarian,
        },
        "status": s.status,
        "busy": s.busy,
        "progress": if s.calc_total > 0 { json!([s.calc_done, s.calc_total]) } else { Value::Null },
        "age_hours": age,
        "filter": c.filter,
        "favourites": c.favourites,
        "bands": sh_sat::Band::ALL.iter().map(|b| json!({"id": b, "name": b.name()})).collect::<Vec<_>>(),
    })
}

fn sat_detail(i: &Inner) -> Value {
    let c = lock(&i.cfg).clone();
    let Some(norad) = c.selected else { return json!({ "selected": Value::Null }) };
    let st: Station = c.station;
    let s = lock(&i.sat);
    let Some(sat) = s.sats.iter().find(|x| x.norad == norad) else { return json!({ "selected": Value::Null }) };
    let now = now_unix() + lock(&i.time_shift).0;
    let look = sat.orbit.look(&st, now).ok();
    let tx = c.selected_tx.as_ref().and_then(|u| sat.tx.iter().find(|t| &t.uuid == u)).or(sat.tx.first());
    let txs: Vec<Value> = sat
        .tx
        .iter()
        .map(|t| {
            json!({
                "uuid": t.uuid, "description": t.description, "mode": t.mode, "freq": t.centre(),
                "low": t.down_low, "high": t.down_high, "baud": t.baud, "active": t.active(),
                "matches": c.filter.tx_matches(t),
            })
        })
        .collect();
    let (doppler, rx) = match (look, tx) {
        (Some(l), Some(t)) => {
            let aos = if waiting_for_aos(l.el, s.sel_pass.as_ref(), now) {
                s.sel_pass.and_then(|p| sat.orbit.look(&st, p.aos).ok())
            } else {
                None
            };
            let f = s.tracker.target(t.centre(), &l, aos.as_ref());
            (f - t.centre() - s.tracker.user_offset, f)
        }
        _ => (0.0, 0.0),
    };
    json!({
        "selected": norad,
        "name": sat.name,
        "hungarian": sat.hungarian,
        "favourite": c.favourites.contains(&norad),
        "tx": txs,
        "selected_tx": tx.map(|t| t.uuid.clone()),
        "look": look.map(|l| json!({"az": l.az, "el": l.el, "range_km": l.range_km, "range_rate_kms": l.range_rate_kms})),
        "sub": sat.orbit.subpoint(now).ok().map(|(lat, lon, h)| json!({"lat": lat, "lon": lon, "alt_km": h})),
        // ground track for the map: 15 min back, 90 min ahead, 30 s steps
        "ground": (-30..=180).filter_map(|k| sat.orbit.subpoint(now + 30.0 * k as f64).ok().map(|(a, b, _)| [(a * 100.0).round() / 100.0, (b * 100.0).round() / 100.0])).collect::<Vec<_>>(),
        "pass": s.sel_pass,
        "track": s.track,
        "others": s.others,
        "tracking": s.tracking,
        "user_offset": s.tracker.user_offset,
        "doppler_hz": doppler,
        "rx_hz": rx,
        "now": now,
        "simulated": lock(&i.time_shift).0 != 0.0,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn decoder_from_satnogs_mode() {
        use super::{auto_decoder, AutoDecoder as D};
        assert_eq!(auto_decoder("GFSK", 1000.0), D::Fsk(1000.0));
        assert_eq!(auto_decoder("FSK", 0.0), D::Fsk(9600.0));
        assert_eq!(auto_decoder("GMSK", 4800.0), D::Fsk(4800.0));
        assert_eq!(auto_decoder("FSK AX.25 G3RUH", 9600.0), D::Fsk(9600.0));
        assert_eq!(auto_decoder("AFSK", 1200.0), D::Afsk);
        assert_eq!(auto_decoder("APRS", 0.0), D::Afsk);
        assert_eq!(auto_decoder("CW", 0.0), D::None);
        assert_eq!(auto_decoder("FM", 0.0), D::None);
        assert_eq!(auto_decoder("BPSK", 1200.0), D::Bpsk(1200.0, sh_dsp::bpsk::BpskFraming::G3ruhHdlc));
        assert_eq!(auto_decoder("QPSK", 1200.0), D::Unsupported);
        assert_eq!(auto_decoder("LoRa", 0.0), D::Lora);
        assert_eq!(auto_decoder("LORA", 250000.0), D::Lora);
    }

    use super::*;

    fn tx(norad: u64, mode: &str, baud: f64, desc: &str) -> sh_sat::Transmitter {
        sh_sat::Transmitter {
            uuid: "u".into(), description: desc.into(), kind: "Transmitter".into(), mode: mode.into(), service: "Amateur".into(),
            status: "active".into(), down_low: 437.39e6, down_high: 0.0, baud, alive: true, invert: false, norad, good: 0, total: 0,
        }
    }

    #[test]
    fn usp_downlinks_get_the_usp_decoder() {
        // SatNOGS entries of 2026-12-25 (CubeSX-HSE-3, UmKA-1, VIZARD-meteo)
        assert!(usp_for(&tx(57178, "GMSK USP", 4800.0, "Mode U - GMSK 4k8 (USP FEC) TLM")));
        assert!(usp_for(&tx(57172, "GMSK USP", 9600.0, "Mode U - GMSK 9k6 (USP) TLM")));
        assert!(usp_for(&tx(57189, "GMSK", 2400.0, "Mode U - GMSK 2k4 (USP FEC) TLM")));
        assert!(!usp_for(&tx(57172, "GMSK", 9600.0, "Mode U - GMSK 9k6 AX.25 G3RUH")));
        assert!(!usp_for(&tx(57172, "CW", 0.0, "Mode U - CW beacon (USP)")));
        assert!(!usp_for(&tx(1, "GMSK", 9600.0, "Mode U - GMSK 9k6 USPEX")));
        assert_eq!(sh_dsp::usp::label(4800.0), "USP 4k8");
    }

    #[test]
    fn hunity_family_gets_the_ra_decoder() {
        use sh_dsp::smog::Variant as V;
        // SatNOGS DB, 2026-12-25
        assert_eq!(smog_for(&tx(66670, "GMSK", 12500.0, "12k5 GMSK TLM")), Some(V::Mrc100));
        assert_eq!(smog_for(&tx(98537, "FSK", 1250.0, "Mode U")), Some(V::Mrc100));
        assert_eq!(smog_for(&tx(56993, "GMSK", 2500.0, "Mode U - GMSK2k5 AX.25")), Some(V::Mrc100));
        assert_eq!(smog_for(&tx(47964, "GMSK", 1250.0, "Mode U - GMSK1k25 - AO-40 FEC")), Some(V::Smog1));
        assert_eq!(smog_for(&tx(44830, "GMSK", 1250.0, "")), Some(V::SmogP));
        assert_eq!(smog_for(&tx(47964, "CW", 0.0, "Mode U - CW")), None);
        assert_eq!(smog_for(&tx(12345, "GMSK", 5000.0, "HUNITY 5k")), Some(V::Mrc100));
        assert_eq!(smog_for(&tx(12345, "GMSK", 9600.0, "GMSK9k6")), None);
        assert_eq!(smog_label(V::Mrc100, 1250.0), "HUNITY 1k25");
        assert_eq!(smog_label(V::Mrc100, 2500.0), "HUNITY 2k5");
        assert_eq!(smog_label(V::Mrc100, 5000.0), "HUNITY 5k");
        assert_eq!(smog_label(V::Smog1, 12500.0), "SMOG-1 12k5");
    }

    #[test]
    fn hunity_through_the_nfm_channel() {
        // 300 kHz IQ (RTL-SDR 2.4 MS/s / 8), HUNITY 40 kHz off the centre at each rate, through the
        // receiver's NFM channel (31 kHz, as auto demod sets it) into the decoder on channel_iq
        use sh_dsp::smog::{frame_bits, fsk_iq, set_crc, SmogDecoder, Variant};
        let fs = 300_000.0;
        for (k, baud) in sh_dsp::smog::RATES.into_iter().enumerate() {
            let mut f: Vec<u8> = (0..126).map(|j| (j * 7 + k * 31) as u8).collect();
            f[3..10].copy_from_slice(b"HG1NMHH");
            set_crc(Variant::Mrc100, &mut f);
            let mut bits = frame_bits(Variant::Mrc100, &f, 64);
            bits.extend(frame_bits(Variant::Mrc100, &f, 64));
            let iq = fsk_iq(&bits, fs, baud, baud / 4.0, 40_000.0 + 0.1 * baud);
            let mut dm = Demodulator::new(Mode::Nfm, fs, 40_000.0, 31_000.0);
            let mut dec: Option<SmogDecoder> = None;
            let mut audio = Vec::new();
            for c in iq.chunks(8192) {
                audio.clear();
                dm.process(c, &mut audio);
                let d = dec.get_or_insert_with(|| SmogDecoder::new(dm.channel_rate(), Variant::Mrc100));
                d.process_iq(dm.channel_iq());
            }
            let d = dec.unwrap();
            assert_eq!(d.frames.len(), 1, "{baud} bd at channel rate {}", dm.channel_rate());
            assert_eq!(d.frames[0].data, f);
            assert_eq!(d.last_baud, baud);
        }
    }

    #[test]
    fn bpsk_and_ax100_satellites_get_their_framing() {
        assert_eq!(auto_decoder("MSK AX.100 Mode 5", 9600.0), AutoDecoder::Ax100(9600.0));
        assert_eq!(auto_decoder("FSK AX.100 Mode 5", 4800.0), AutoDecoder::Ax100(4800.0));
        use sh_dsp::bpsk::BpskFraming;
        // SatNOGS DB entries of the 2026-12-25 recordings; framings from gr-satellites' satyaml
        match special_decoder(&tx(100892, "BPSK", 0.0, "Mode U - Transmitter")) {
            Some(AutoDecoder::Bpsk(b, f)) => assert_eq!((b, f), (2400.0, BpskFraming::G3ruhHdlc)),
            d => panic!("CRIMSON-1: {d:?}"),
        }
        match special_decoder(&tx(61781, "BPSK", 9600.0, "Mode U - BPSK 9k6")) {
            Some(AutoDecoder::Bpsk(b, f)) => assert_eq!((b, f.key()), (9600.0, "CCSDS-DIFF")),
            d => panic!("ASRTU-1: {d:?}"),
        }
        // ASRTU-1's FM transponder is not the BPSK telemetry
        assert_eq!(special_decoder(&tx(61781, "FM", 0.0, "Mode V/U - FM Transceiver")), None);
        assert_eq!(special_decoder(&tx(66778, "GMSK", 9600.0, "MODE U - GMSK 9k6 TLM Skylink")), Some(AutoDecoder::Ax100(9600.0)));
        assert_eq!(special_decoder(&tx(12345, "GMSK", 4800.0, "Skylink 4k8")), Some(AutoDecoder::Ax100(4800.0)));
        assert_eq!(special_decoder(&tx(12345, "GMSK", 9600.0, "GMSK 9k6 TLM")), None);
        assert_eq!(bpsk_label(2400.0), "BPSK 2k4");
        assert_eq!(bpsk_label(9600.0), "BPSK 9k6");
        assert_eq!(tm_header(&[0x03, 0x24, 0x02, 0xc8, 0x00]), "TM SCID 50 VC 2 #200");
    }

    #[test]
    fn bpsk_through_the_nfm_channel() {
        // CRIMSON-1 style: AX.25 G3RUH over 2k4 BPSK, 1.3 kHz off the VFO, at 300 kHz IQ, through
        // the receiver's NFM channel (12.8 kHz, as set_bpsk sets it) into the decoder
        let mut raw = Vec::new();
        for (c, last) in [("CQ    ", false), ("9V1CRM", true)] {
            raw.extend(c.bytes().map(|b| b << 1));
            raw.push(if last { 0x61 } else { 0xe0 });
        }
        raw.extend([0x03, 0xf0]);
        raw.extend((0..150u32).map(|k| (k * 11 + 5) as u8));
        let bits = sh_dsp::fsk9600::g3ruh_bits(&raw, 60, 4);
        let fs = 300_000.0;
        let mut iq = vec![sh_dsp::Complex32::new(0.0, 0.0); 30_000];
        iq.extend(sh_dsp::bpsk::bpsk_iq(&bits, fs, 2400.0, 60_000.0 + 1300.0, 0.4));
        iq.extend(vec![sh_dsp::Complex32::new(0.0, 0.0); 30_000]);
        let mut dm = Demodulator::new(Mode::Nfm, fs, 60_000.0, 12_800.0);
        let mut dec: Option<sh_dsp::bpsk::BpskDecoder> = None;
        let mut audio = Vec::new();
        for c in iq.chunks(8192) {
            audio.clear();
            dm.process(c, &mut audio);
            let d = dec.get_or_insert_with(|| sh_dsp::bpsk::BpskDecoder::new(dm.channel_rate(), 2400.0, sh_dsp::bpsk::BpskFraming::G3ruhHdlc));
            d.process_iq(dm.channel_iq());
        }
        let d = dec.unwrap();
        assert_eq!(d.frames.len(), 1, "channel rate {}", dm.channel_rate());
        assert_eq!(d.frames[0].ax25.as_ref().unwrap().src, "9V1CRM");
    }

    #[test]
    fn decoders_have_their_own_channel_outside_fm() {
        // BPSK 2k4 is heard in USB (carrier at 1.5 kHz) while the decoder reads its own FM channel
        let mut c = Config { bpsk: true, bpsk_baud: 2400.0, ..Config::default() };
        assert_eq!(data_channel_bw(&c), Some(12_800.0));
        assert_eq!(bpsk_beat(&c, Mode::Usb), 1500.0);
        assert_eq!(bpsk_beat(&c, Mode::Nfm), 0.0);
        c.aprs = true;
        assert_eq!(data_channel_bw(&c), Some(16_000.0));
        (c.aprs, c.bpsk) = (false, false);
        assert_eq!(data_channel_bw(&c), None);
        assert_eq!(bpsk_beat(&c, Mode::Usb), 0.0);
        // An unmodulated carrier on the VFO comes out of the USB receiver at 1.5 kHz
        let fs = 300_000.0;
        let iq: Vec<_> = (0..150_000)
            .map(|k| {
                let a = 2.0 * std::f64::consts::PI * ((60_000.0 * k as f64 / fs) % 1.0);
                sh_dsp::Complex32::new(0.3 * a.cos() as f32, 0.3 * a.sin() as f32)
            })
            .collect();
        let mut audio = Vec::new();
        Demodulator::new(Mode::Usb, fs, 60_000.0 - 1500.0, 2800.0).process(&iq, &mut audio);
        let tail = &audio[audio.len() / 2..];
        let ups = tail.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f64;
        let hz = ups * sh_dsp::demod::AUDIO_RATE / tail.len() as f64;
        assert!((hz - 1500.0).abs() < 20.0, "{hz}");
    }

    #[test]
    fn app_version_is_in_the_status() {
        let d = tmpdir("appversion");
        write_iss(&d);
        Config { update_days: 0.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        assert_eq!(cmd(&e, r#"{"cmd":"app","version":"0.2.0-beta19-rc8","rev":"abc1234"}"#)["ok"], true);
        assert_eq!(cmd(&e, r#"{"cmd":"status"}"#)["app"], "SatHunterSDR 0.2.0-beta19-rc8 (abc1234)");
    }

    #[test]
    fn battery_is_in_the_status() {
        let d = tmpdir("battery");
        write_iss(&d);
        Config { update_days: 0.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        assert!(cmd(&e, r#"{"cmd":"status"}"#)["battery"].is_null());
        assert_eq!(cmd(&e, r#"{"cmd":"battery","pct":48,"volts":3.81,"temp_c":17.5,"charging":false}"#)["ok"], true);
        let b = cmd(&e, r#"{"cmd":"status"}"#)["battery"].clone();
        assert_eq!((b["pct"].as_f64(), b["volts"].as_f64(), b["charging"].as_bool()), (Some(48.0), Some(3.81), Some(false)));
    }

    #[test]
    fn device_and_system_statistics() {
        let d = tmpdir("sysstats");
        write_iss(&d);
        Config { update_days: 0.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        assert_eq!(cmd(&e, r#"{"cmd":"device","net":{"wifi":true,"rssi_dbm":-61},"storage_free_mb":5000}"#)["ok"], true);
        let s = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!((s["device"]["net"]["rssi_dbm"].as_i64(), s["issues"].as_array().map(|a| a.len())), (Some(-61), Some(0)));
        let q = cmd(&e, r#"{"cmd":"sys_stats","hours":6}"#);
        assert_eq!((q["ok"].as_bool(), q["n"].as_u64(), q["series"]["cpu_pct"].as_array().map(|a| a.len())), (Some(true), Some(300), Some(300)));
    }

    #[test]
    fn satnogs_needs_a_name_and_forgets_when_off() {
        let d = tmpdir("satnogs");
        write_iss(&d);
        Config { update_days: 0.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        let st = |e: &Engine| cmd(e, r#"{"cmd":"status"}"#)["satnogs"].clone();
        assert_eq!(st(&e)["on"], false);
        assert_eq!(cmd(&e, r#"{"cmd":"satnogs","on":true}"#)["ok"], false);
        assert_eq!(cmd(&e, r#"{"cmd":"satnogs","on":true,"source":"HA0TEST","skip":[25544],"url":"http://127.0.0.1:9/"}"#)["ok"], true);
        assert_eq!((st(&e)["on"].as_bool(), st(&e)["source"].as_str(), st(&e)["skip"][0].as_u64()), (Some(true), Some("HA0TEST"), Some(25544)));
        let f = satnogs::Frame { norad: 1, time: 0.0, hex: "00".into(), source: "HA0TEST".into(), lat: 47.5, lon: 19.0 };
        e.inner.satnogs.lock().unwrap().add(vec![f]);
        assert_eq!(cmd(&e, r#"{"cmd":"satnogs","on":false}"#)["ok"], true);
        assert_eq!(st(&e)["waiting"], 0);
    }

    #[test]
    fn satnogs_takes_the_frames_of_the_tracked_satellite() {
        let d = tmpdir("satnogs_new");
        write_iss(&d);
        Config { update_days: 0.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        let i = &e.inner;
        let push = |sat: u64, stamp: bool| {
            lock(&i.cfg).selected = Some(sat);
            {
                let mut q = lock(&i.aprs_frames);
                q.0 += 1;
                let n = q.0;
                q.1.push_back(json!({ "n": n, "time": 1.0, "raw": "a0b1c2d3e4f50601" }));
            }
            if stamp {
                stamp_frames(i);
            }
        };
        let ns = |v: Vec<Value>| v.iter().map(|f| f["n"].as_u64().unwrap()).collect::<Vec<_>>();
        push(43784, true);
        push(43784, true);
        assert_eq!(ns(satnogs_new(i, Some(43784))), [1, 2], "stamped frames count");
        assert!(satnogs_new(i, Some(43784)).is_empty(), "each once");
        push(43784, true);
        push(25544, true);
        push(25544, false);
        assert_eq!(ns(satnogs_new(i, Some(25544))), [4, 5], "not those of the satellite before");
    }

    #[test]
    fn frames_name_their_satellite() {
        assert_eq!(frame_sender(&json!({ "from": 64891, "src": "" })), Some(64891));
        assert_eq!(frame_sender(&json!({ "src": "DP2TOA-1" })), Some(69872));
        assert_eq!(frame_sender(&json!({ "from": null, "src": "HA7DCD" })), None);
        assert_eq!(frame_sender(&json!({ "raw": "00" })), None);
    }

    #[test]
    fn frames_both_detectors_find_come_once() {
        let f = |d: &[u8]| sh_dsp::fsk9600::RawFrame { data: d.to_vec(), ax25: None, fixed: 0 };
        let mut r = VecDeque::new();
        // both found A, the sequence detector B as well
        let o = fsk_once(&mut r, vec![f(b"AAAA"), f(b"AAAA"), f(b"BBBB")], 1, 100.0, 0.65);
        assert_eq!(o.iter().map(|f| &f.data[..1]).collect::<Vec<_>>(), [b"A", b"B"]);
        // the next piece overlaps: B again
        assert!(fsk_once(&mut r, vec![f(b"BBBB")], 0, 100.26, 0.65).is_empty());
        // a repeated beacon, decoded by the discriminator, counts
        assert_eq!(fsk_once(&mut r, vec![f(b"AAAA")], 1, 100.5, 0.65).len(), 1);
        // and later by the sequence detector alone
        assert_eq!(fsk_once(&mut r, vec![f(b"BBBB")], 0, 105.0, 0.65).len(), 1);
    }

    #[test]
    fn single_non_ax25_frames_do_not_count() {
        let f = |d: &[u8]| sh_dsp::fsk9600::RawFrame { data: d.to_vec(), ax25: None, fixed: 0 };
        let mut u = VecDeque::new();
        // The two false ones of the ITUPSAT-1 pass
        assert!(confirm_raw(&mut u, vec![f(&[0x13, 0x2d, 0xda, 0x44, 0x31])]).is_empty());
        assert!(confirm_raw(&mut u, vec![f(&[0x78, 0x0d, 0x52, 0x5f, 0x9b])]).is_empty());
        // Real ones (NORAD 98914: 85 00 85 00 ...) come out from the second on, the first included
        assert!(confirm_raw(&mut u, vec![f(&[0x85, 0, 0x85, 0, 1])]).is_empty());
        assert_eq!(confirm_raw(&mut u, vec![f(&[0x85, 0, 0x85, 0, 2])]).len(), 2);
        assert_eq!(confirm_raw(&mut u, vec![f(&[0x85, 0, 0x85, 0, 3])]).len(), 1);
    }

    #[test]
    fn frames_belong_to_the_satellite_selected_when_they_came() {
        let d = tmpdir("stamp");
        write_iss(&d);
        Config { update_days: 0.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        let i = &e.inner;
        let push = |n: u64| {
            let mut q = lock(&i.aprs_frames);
            q.0 += 1;
            q.1.push_back(json!({ "n": n }));
        };
        lock(&i.cfg).selected = Some(100892);
        push(1);
        push(2);
        stamp_frames(i);
        lock(&i.cfg).selected = Some(40014);
        assert_eq!(aprs_status(i, false, 20)["count_sat"], 0);
        push(3);
        stamp_frames(i);
        let st = aprs_status(i, false, 20);
        assert_eq!((st["count"].as_u64(), st["count_sat"].as_u64()), (Some(3), Some(1)));
        assert_eq!(st["frames"][0]["sat"], 100892);
        assert_eq!(st["frames"][2]["sat"], 40014);
    }

    #[test]
    fn bpsk_and_ax100_switches_widen_nfm_and_report() {
        let d = tmpdir("bpsk");
        write_iss(&d);
        Config { update_days: 0.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        cmd(&e, r#"{"cmd":"mode","mode":"NFM","bw":12500}"#);
        let r = cmd(&e, r#"{"cmd":"bpsk","on":true,"baud":9600,"framing":"CCSDS-DIFF"}"#);
        assert_eq!(r["framing"], "CCSDS-DIFF", "{r}");
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!(st["bpsk"]["on"], true);
        assert_eq!(st["bpsk"]["baud"].as_f64(), Some(9600.0));
        assert_eq!(st["bw"].as_f64(), Some(27_200.0), "{}", st["bw"]);
        assert_eq!(cmd(&e, r#"{"cmd":"bpsk","on":true,"framing":"bogus"}"#)["ok"], false);
        cmd(&e, r#"{"cmd":"bpsk","on":false}"#);
        assert_eq!(cmd(&e, r#"{"cmd":"status"}"#)["bpsk"]["on"], false);
        let r = cmd(&e, r#"{"cmd":"ax100","on":true}"#);
        assert_eq!(r["baud"].as_f64(), Some(9600.0), "{r}");
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!(st["ax100"]["on"], true);
        assert_eq!(st["ax100"]["bursts"], 0);
        cmd(&e, r#"{"cmd":"ax100","on":false}"#);
        assert_eq!(cmd(&e, r#"{"cmd":"status"}"#)["ax100"]["on"], false);
    }

    #[test]
    fn geoscan_satellites_and_switch() {
        // Hors 1's two SatNOGS entries: the 38k4 one gets the Hors framing, the 9k6 one Geoscan's
        assert_eq!(special_decoder(&tx(57188, "FSK", 38400.0, "Mode U - Transmitter")), Some(AutoDecoder::Geoscan(38_400.0)));
        assert_eq!(special_decoder(&tx(57188, "FSK", 9600.0, "Mode U - FSK 9K6")), Some(AutoDecoder::Geoscan(9600.0)));
        // gr-satellites' GEOSCAN framing: GEOSCAN-EDELVEIS, Geoscan-1
        assert_eq!(special_decoder(&tx(53385, "FSK", 9600.0, "9k6 FSK")), Some(AutoDecoder::Geoscan(9600.0)));
        assert_eq!(special_decoder(&tx(64880, "GFSK", 0.0, "Mode U - Telemetry")), Some(AutoDecoder::Geoscan(9600.0)));
        assert_eq!(special_decoder(&tx(64880, "CW", 0.0, "CW beacon")), None);
        assert_eq!(geoscan_label(38_400.0), "Hors 38k4");
        assert_eq!(geoscan_label(9600.0), "Geoscan 9k6");
        let d = tmpdir("geoscan");
        write_iss(&d);
        Config { update_days: 0.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        cmd(&e, r#"{"cmd":"mode","mode":"NFM","bw":12500}"#);
        let r = cmd(&e, r#"{"cmd":"geoscan","on":true,"baud":38400}"#);
        assert_eq!(r["baud"].as_f64(), Some(38_400.0), "{r}");
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!(st["geoscan"]["on"], true);
        assert_eq!(st["geoscan"]["label"], "Hors 38k4");
        // the channel holds the 38k4 signal anywhere in its +-23 kHz search range
        assert!(st["bw"].as_f64().unwrap() >= 120_000.0, "{}", st["bw"]);
        cmd(&e, r#"{"cmd":"geoscan","on":false}"#);
        assert_eq!(cmd(&e, r#"{"cmd":"status"}"#)["geoscan"]["on"], false);
    }

    #[test]
    fn whole_band_switch_status_and_frames() {
        let d = tmpdir("whole");
        let e = Engine::new(&d);
        assert_eq!(cmd(&e, r#"{"cmd":"status"}"#)["whole_band"]["on"], false);
        assert_eq!(cmd(&e, r#"{"cmd":"whole_band","on":true}"#)["ok"], true);
        let i = &e.inner;
        let fs = 2_400_000.0;
        let mut bits: Vec<u8> = (0..200).map(|k| (k % 2) as u8).collect();
        let data: Vec<u8> = (0..90).collect();
        bits.extend(sh_dsp::ccsds::AsmGolayDeframer::encode(&data));
        let mut r = 1u64;
        let mut x: Vec<sh_dsp::Complex32> = (0..(1.8 * fs) as usize)
            .map(|_| {
                r = r.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                sh_dsp::Complex32::new((r >> 48) as f32 / 65536.0 - 0.5, (r >> 32 & 0xffff) as f32 / 65536.0 - 0.5) * 0.1
            })
            .collect();
        for (o, v) in x[(0.8 * fs) as usize..].iter_mut().zip(sh_dsp::smog::fsk_iq(&bits, fs, 9600.0, 2400.0, 300_000.0)) {
            *o += v * 0.02;
        }
        for c in x.chunks(262_144) {
            whole::feed(i, c, 437.0e6, fs, (0.0, 15_000.0));
            std::thread::sleep(Duration::from_millis(60));
        }
        let t = Instant::now();
        while lock(&i.aprs_frames).1.is_empty() && t.elapsed().as_secs() < 20 {
            std::thread::sleep(Duration::from_millis(50));
        }
        let f = lock(&i.aprs_frames).1.back().cloned().expect("a frame");
        assert_eq!((f["band"].as_bool(), f["modem"].as_str()), (Some(true), Some("ax100")));
        assert!((f["freq_hz"].as_f64().unwrap() - 437.3e6).abs() < 6e3);
        // never to SatNOGS
        assert!(satnogs_new(i, None).is_empty());
        assert_eq!(cmd(&e, r#"{"cmd":"status"}"#)["whole_band"]["count"], 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn hors_telemetry_text() {
        let d = tmpdir("hors");
        write_iss(&d);
        Config { update_days: 0.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        cmd(&e, r#"{"cmd":"geoscan","on":true,"baud":38400}"#);
        assert!(cmd(&e, r#"{"cmd":"status"}"#)["geoscan"]["telemetry"].is_null());
        // the real frames of the pass of 2026-12-25, as if they came now
        let now = now_unix();
        let mut text = Vec::new();
        for l in include_str!("../../sh-dsp/testdata/hors1_frames.txt").lines() {
            let Some((head, hex)) = l.split_once(" 97 B: ") else { continue };
            let t: f64 = head.split("t=").nth(1).unwrap().split('s').next().unwrap().trim().parse().unwrap();
            let f: Vec<u8> = (0..97).map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).unwrap()).collect();
            text.push(hors_text(&e.inner, now - 200.0 + t, &f));
        }
        assert_eq!(text.len(), 75);
        assert!(text.iter().any(|t| t == "node 11 block, 2 messages"));
        assert!(text.iter().any(|t| t.contains("node 08 date 2026-12-25 20:10:19 UTC")));
        assert!(text.iter().any(|t| t == "node 09 block: sat clock 2026-12-25 20:10:35 UTC"));
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        let t = st["geoscan"]["telemetry"].as_str().unwrap();
        assert!(t.starts_with("sat clock 2026-12-25 20:11:33 UTC | radio 435.300 / 435.300 MHz"), "{t}");
        // gone after the pass, and at 9k6
        assert!(hors_telemetry(&e.inner, now + 1000.0).is_none());
        cmd(&e, r#"{"cmd":"geoscan","on":true,"baud":9600}"#);
        assert!(cmd(&e, r#"{"cmd":"status"}"#)["geoscan"]["telemetry"].is_null());
    }

    #[test]
    fn smog_switch_widens_nfm_and_reports() {
        let d = tmpdir("smog");
        write_iss(&d);
        Config { update_days: 0.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        cmd(&e, r#"{"cmd":"mode","mode":"NFM","bw":12500}"#);
        let r = cmd(&e, r#"{"cmd":"smog","on":true}"#);
        assert_eq!(r["variant"], "MRC-100", "{r}");
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!(st["smog"]["on"], true);
        assert_eq!(st["smog"]["count"], 0);
        assert_eq!(st["bw"].as_f64(), Some(31_000.0), "{}", st["bw"]);
        assert_eq!(cmd(&e, r#"{"cmd":"smog","on":true,"variant":"SMOG-1"}"#)["variant"], "SMOG-1");
        assert_eq!(cmd(&e, r#"{"cmd":"smog","on":true,"variant":"bogus"}"#)["ok"], false);
        cmd(&e, r#"{"cmd":"smog","on":false}"#);
        assert_eq!(cmd(&e, r#"{"cmd":"status"}"#)["smog"]["on"], false);
    }

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sathunter-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sat")).unwrap();
        d
    }

    fn write_iss(d: &Path) {
        std::fs::write(d.join("sat/transmitters.json"), r#"[
          {"uuid":"aprs","description":"APRS","alive":true,"downlink_low":145825000,"mode":"AFSK","baud":1200,"norad_cat_id":25544,"status":"active","service":"Unknown"},
          {"uuid":"lin","description":"Lin","alive":true,"downlink_low":435760000,"downlink_high":435800000,"mode":"USB","norad_cat_id":25544,"status":"active","service":"Amateur"}]"#).unwrap();
        std::fs::write(d.join("sat/tle_satnogs.json"), r#"[{"tle0":"0 ISS","tle1":"1 25544U 98067A   26282.95044904  .00006711  00000-0  13074-3 0  9998","tle2":"2 25544  51.6315  92.1575 0006672 244.0714 115.9587 15.48795780589546","norad_cat_id":25544}]"#).unwrap();
        std::fs::write(d.join("sat/satellites.json"), r#"[{"name":"ISS","norad_cat_id":25544,"status":"in orbit","countries":"RU,US"}]"#).unwrap();
    }

    fn cmd(e: &Engine, j: &str) -> Value {
        serde_json::from_str(&e.command(j)).unwrap()
    }

    #[test]
    fn demo_runs_and_delivers_spectrum_and_audio() {
        let d = tmpdir("demo");
        write_iss(&d);
        // No download in the test: cache is fresh and auto update off
        Config { update_days: 0.0, rate: 1_024_000.0, fft_size: 2048, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        assert_eq!(cmd(&e, r#"{"cmd":"start"}"#)["ok"], true);
        std::thread::sleep(Duration::from_millis(600));
        let mut rows = vec![0.0f32; 2048 * 64];
        let mut meta = vec![0.0f64; 128];
        let (n, bins) = e.spectrum_rows(&mut rows, &mut meta);
        assert!(meta[1] > 0.0, "row rate");
        assert!(n > 0 && bins == 2048, "no spectrum rows");
        // Audio keeps coming (a loaded test machine may be slow: wait up to 3 s)
        let mut a = vec![0.0f32; 48_000];
        let mut got = 0;
        for _ in 0..30 {
            got += e.audio(&mut a);
            if got > 10_000 {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(got > 10_000, "audio {got}");
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!(st["running"], true);
        assert_eq!(cmd(&e, r#"{"cmd":"bogus"}"#)["ok"], false);
        cmd(&e, r#"{"cmd":"stop"}"#);
    }

    /// LoRa: the command and status, and frames from IQ 150 kHz off the centre (at 2.4 MS/s)
    /// landing in the frame list with modem "lora"
    #[test]
    fn lora_decoder_command_status_and_frames() {
        let d = tmpdir("lora");
        write_iss(&d);
        Config { update_days: 0.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        let r = cmd(&e, r#"{"cmd":"lora","on":true,"sf":9,"bw":125000,"cr":8}"#);
        assert_eq!(r["ok"], true, "{r}");
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!(st["lora"]["on"], true);
        assert_eq!(st["lora"]["sf"], 9);
        assert_eq!(st["lora"]["cr"], 4);
        assert_eq!(st["lora"]["label"], "SF9/125k");
        cmd(&e, r#"{"cmd":"lora","on":true,"sf":10,"bw":250000,"cr":1,"sync_word":18}"#);
        let p = sh_dsp::lora::LoraParams::default();
        let fs = 2_400_000.0;
        let off = 150_000.0;
        let pk = sh_dsp::lora::modulate(&p, b"NORBY-2 test frame", true, fs, 0.0);
        let mut x = vec![sh_dsp::Complex32::new(0.0, 0.0); 50_000];
        x.extend(pk);
        x.extend(vec![sh_dsp::Complex32::new(0.0, 0.0); 200_000]);
        let mut nco = sh_dsp::Nco::new(-off, fs);
        for v in x.iter_mut() {
            *v *= nco.next();
        }
        for c in x.chunks(65_536) {
            lora_feed(&e.inner, c, fs, off, 436.65e6);
        }
        let q = lock(&e.inner.aprs_frames);
        let f = q.1.iter().find(|f| f["modem"] == "lora").expect("a LoRa frame");
        assert_eq!(f["ascii"], "NORBY-2 test frame");
        drop(q);
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!(st["lora"]["count"], 1);
        assert_eq!(st["lora"]["rate_ok"], true);
        // an ESP board's rate is too low
        lora_feed(&e.inner, &x[..1000], 200_000.0, 0.0, 436.65e6);
        assert_eq!(cmd(&e, r#"{"cmd":"status"}"#)["lora"]["rate_ok"], false);
        assert_eq!(cmd(&e, r#"{"cmd":"lora","on":false}"#)["ok"], true);
        assert_eq!(cmd(&e, r#"{"cmd":"status"}"#)["lora"]["on"], false);
    }

    #[test]
    fn interference_settings_status_and_manual_notch() {
        let d = tmpdir("rfi");
        write_iss(&d);
        Config { update_days: 0.0, rate: 1_024_000.0, fft_size: 2048, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        // defaults: blanker on at 12 dB, automatic notches on
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!(st["rfi"]["nb"], true);
        assert_eq!(st["rfi"]["nb_threshold_db"], 12.0);
        assert_eq!(st["rfi"]["auto_notch"], true);
        assert_eq!(cmd(&e, r#"{"cmd":"start"}"#)["ok"], true);
        let r = cmd(&e, r#"{"cmd":"rfi","nb_threshold_db":15}"#);
        assert_eq!(r["ok"], true, "{r}");
        let vfo = cmd(&e, r#"{"cmd":"status"}"#)["vfo_hz"].as_f64().unwrap();
        let add = format!(r#"{{"cmd":"notch_add","hz":{}}}"#, vfo + 20_000.0);
        assert_eq!(cmd(&e, &add)["ok"], true);
        // the DSP thread picks it up and reports it, the audio keeps coming through the cleaners
        let mut a = vec![0.0f32; 48_000];
        let mut got = 0;
        let mut seen = false;
        for _ in 0..40 {
            got += e.audio(&mut a);
            let st = cmd(&e, r#"{"cmd":"status"}"#);
            if let Some(n) = st["rfi"]["notches"].as_array() {
                seen |= n.iter().any(|n| n["manual"] == true && (n["hz"].as_f64().unwrap() - vfo - 20_000.0).abs() < 1.0);
            }
            if seen && got > 10_000 {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(seen, "{}", cmd(&e, r#"{"cmd":"status"}"#)["rfi"]);
        assert!(got > 10_000, "audio {got}");
        // remembered
        let c = Config::load(&d.join("config.json"));
        assert_eq!((c.nb, c.nb_threshold_db, c.notches.len()), (true, 15.0, 1));
        assert_eq!(cmd(&e, &format!(r#"{{"cmd":"notch_remove","hz":{}}}"#, vfo + 20_500.0))["manual"].as_array().unwrap().len(), 0);
        cmd(&e, r#"{"cmd":"rfi","nb":false,"auto_notch":false}"#);
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!((st["rfi"]["nb"].clone(), st["rfi"]["auto_notch"].clone()), (json!(false), json!(false)));
        cmd(&e, r#"{"cmd":"stop"}"#);
    }

    #[test]
    fn center_tuning_keeps_the_vfo_in_the_middle() {
        let d = tmpdir("ctune");
        write_iss(&d);
        Config { update_days: 0.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        cmd(&e, r#"{"cmd":"source","id":"demo"}"#);
        assert_eq!(cmd(&e, r#"{"cmd":"center_tuning","on":true}"#)["ok"], true);
        cmd(&e, r#"{"cmd":"tune","hz":101500000}"#);
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!(st["center_hz"], st["vfo_hz"]);
        assert_eq!(st["vfo_hz"].as_f64(), Some(101.5e6));
        cmd(&e, r#"{"cmd":"center","hz":102000000}"#);
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!(st["vfo_hz"].as_f64(), Some(102e6));
        assert_eq!(st["center_tuning"], true);
    }

    #[test]
    fn ground_aprs_mode_tunes_and_stops_tracking() {
        let d = tmpdir("gaprs");
        write_iss(&d);
        Config { update_days: 0.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        for _ in 0..200 {
            if cmd(&e, r#"{"cmd":"sat_list"}"#)["rows"].as_array().map(|r| !r.is_empty()).unwrap_or(false) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        cmd(&e, r#"{"cmd":"source","id":"demo"}"#);
        cmd(&e, r#"{"cmd":"sat_select","norad":25544}"#);
        assert_eq!(cmd(&e, r#"{"cmd":"ground_aprs","on":true}"#)["ok"], true);
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!(st["vfo_hz"].as_f64(), Some(144.8e6));
        assert_eq!(st["mode"], "NFM");
        assert_eq!(st["aprs"]["on"], true);
        assert_eq!(st["ground_aprs"]["on"], true);
        let det = cmd(&e, r#"{"cmd":"sat_detail"}"#);
        assert_eq!(det["tracking"], false, "{det}");
        // another frequency, remembered
        cmd(&e, r#"{"cmd":"ground_aprs","on":true,"hz":144390000}"#);
        assert_eq!(cmd(&e, r#"{"cmd":"status"}"#)["vfo_hz"].as_f64(), Some(144.39e6));
        // tracking a satellite again ends the mode
        cmd(&e, r#"{"cmd":"sat_track","on":true}"#);
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!(st["ground_aprs"]["on"], false);
        assert_eq!(st["ground_aprs"]["hz"].as_f64(), Some(144.39e6));
    }

    #[test]
    fn decimation_narrows_the_span_and_keeps_the_vfo_inside() {
        let d = tmpdir("decim");
        write_iss(&d);
        Config { update_days: 0.0, rate: 2_400_000.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        cmd(&e, r#"{"cmd":"source","id":"demo"}"#);
        assert_eq!(cmd(&e, r#"{"cmd":"decimation","factor":8}"#)["factor"], 8);
        cmd(&e, r#"{"cmd":"tune","hz":145800000}"#);
        std::thread::sleep(Duration::from_millis(500));
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!(st["decimation"], 8);
        assert_eq!(st["spectrum_rate"].as_f64(), Some(300_000.0));
        let (c, v) = (st["spectrum_center_hz"].as_f64().unwrap(), st["vfo_hz"].as_f64().unwrap());
        assert!((v - c).abs() < 0.45 * 300_000.0, "vfo {v} outside the decimated span around {c}");
        // and back to the full span
        cmd(&e, r#"{"cmd":"decimation","factor":1}"#);
        std::thread::sleep(Duration::from_millis(500));
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!(st["spectrum_rate"].as_f64(), Some(2_400_000.0));
        cmd(&e, r#"{"cmd":"stop"}"#);
    }

    /// Spectrum rows for `ms`: (centre, rate, max-hold over the rows).
    fn collect_rows(e: &Engine, ms: u64) -> (f64, f64, Vec<f32>) {
        let mut rows = vec![0.0f32; 16384 * 64];
        let mut meta = vec![0.0f64; 128];
        let mut hold: Vec<f32> = Vec::new();
        let (mut c, mut r) = (0.0, 0.0);
        let t0 = std::time::Instant::now();
        while t0.elapsed() < Duration::from_millis(ms) {
            let (n, bins) = e.spectrum_rows(&mut rows, &mut meta);
            for k in 0..n {
                if hold.len() != bins {
                    hold = vec![-200.0; bins];
                }
                c = meta[2 * k];
                r = meta[2 * k + 1];
                for (h, v) in hold.iter_mut().zip(&rows[k * bins..(k + 1) * bins]) {
                    *h = h.max(*v);
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        (c, r, hold)
    }

    /// The demo's CW beacon (432.400 MHz) through decimation by 8: the span is 300 kHz around
    /// the VFO, the beacon is in its bin and well above the noise, and the CW audio comes.
    #[test]
    fn decimated_demo_beacon_is_where_it_should_be() {
        let d = tmpdir("decim_cw");
        write_iss(&d);
        Config { update_days: 0.0, rate: 2_400_000.0, fft_size: 8192, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        cmd(&e, r#"{"cmd":"source","id":"demo"}"#);
        cmd(&e, r#"{"cmd":"decimation","factor":8}"#);
        cmd(&e, r#"{"cmd":"mode","mode":"CW"}"#);
        cmd(&e, r#"{"cmd":"tune","hz":432400000}"#);
        std::thread::sleep(Duration::from_millis(300));
        e.spectrum_rows(&mut vec![0.0f32; 16384 * 64], &mut vec![0.0f64; 128]); // drop rows from before the retune
        let (c, r, hold) = collect_rows(&e, 2500);
        assert_eq!(r, 300_000.0);
        assert!((432.4e6 - c).abs() < 0.4 * r, "beacon outside the span: centre {c}");
        let n = hold.len();
        let bin_hz = r / n as f64;
        let peak = hold.iter().enumerate().max_by(|a, b| a.1.partial_cmp(b.1).unwrap()).unwrap();
        let f_peak = c + (peak.0 as f64 - n as f64 / 2.0) * bin_hz;
        assert!((f_peak - 432.4e6).abs() < 3.0 * bin_hz.max(100.0), "peak at {f_peak} Hz");
        let mut sorted = hold.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let median = sorted[n / 2];
        assert!(peak.1 - median > 15.0, "beacon {} dB over the noise", peak.1 - median);
        let mut a = vec![0.0f32; 48_000];
        let mut got = 0;
        let mut energy = 0.0f32;
        for _ in 0..20 {
            let k = e.audio(&mut a);
            energy += a[..k].iter().map(|v| v * v).sum::<f32>();
            got += k;
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(got > 20_000 && energy > 1.0, "audio {got} samples, energy {energy}");
        cmd(&e, r#"{"cmd":"stop"}"#);
    }

    /// Record the demo's CW beacon through decimation, read the file back and decode the
    /// beacon from the recording with the same demodulator and the CW decoder.
    #[test]
    fn iq_recording_plays_back_and_decodes() {
        let d = tmpdir("rec");
        write_iss(&d);
        Config { update_days: 0.0, rate: 2_400_000.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        cmd(&e, r#"{"cmd":"source","id":"demo"}"#);
        cmd(&e, r#"{"cmd":"decimation","factor":8}"#);
        cmd(&e, r#"{"cmd":"tune","hz":432400000}"#);
        std::thread::sleep(Duration::from_millis(300));
        let out = d.join("rec");
        let r = cmd(&e, &format!(r#"{{"cmd":"record_start","dir":"{}"}}"#, out.display()));
        assert_eq!(r["ok"], true, "{r}");
        let name = r["name"].as_str().unwrap().to_string();
        assert!(name.starts_with("baseband_") && name.ends_with(".wav"));
        std::thread::sleep(Duration::from_millis(500));
        assert!(cmd(&e, r#"{"cmd":"status"}"#)["recording"]["secs"].as_f64().unwrap() > 0.1);
        std::thread::sleep(Duration::from_millis(5500));
        let r = cmd(&e, r#"{"cmd":"record_stop"}"#);
        assert_eq!(r["ok"], true, "{r}");
        assert!(cmd(&e, r#"{"cmd":"status"}"#)["recording"].is_null());
        cmd(&e, r#"{"cmd":"stop"}"#);
        let (fs, iq, meta) = record::read_wav(&std::fs::read(out.join(&name)).unwrap()).unwrap();
        assert_eq!(fs, 300_000.0);
        assert!(iq.len() as f64 > 5.0 * fs, "{} samples", iq.len());
        assert_eq!(meta["decimation"], 8);
        let center = meta["center_hz"].as_f64().unwrap();
        // Demodulate the recording as CW (USB-like beat) and decode
        let mut dm = Demodulator::new(Mode::Cw, fs, 432.4e6 - center, 500.0);
        let mut audio = Vec::new();
        dm.process(&iq, &mut audio);
        let rep = sh_dsp::cw::decode(&audio, sh_dsp::demod::AUDIO_RATE, (300.0, 3500.0));
        assert!(rep.text.contains("VV DE HG0"), "decoded {:?}", rep.text); // the 6 s recording ends there
    }

    #[test]
    fn field_test_writes_log_iq_and_summary() {
        let d = tmpdir("field");
        write_iss(&d);
        Config { update_days: 0.0, rate: 2_400_000.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        cmd(&e, r#"{"cmd":"source","id":"demo"}"#);
        cmd(&e, r#"{"cmd":"mode","mode":"CW","bw":500}"#);
        cmd(&e, r#"{"cmd":"tune","hz":432400000}"#);
        std::thread::sleep(Duration::from_millis(300));
        let out = d.join("ft");
        let r = cmd(&e, &format!(r#"{{"cmd":"field_start","dir":"{}","name":"t1"}}"#, out.display()));
        assert_eq!(r["ok"], true, "{r}");
        assert!(cmd(&e, r#"{"cmd":"field_screen"}"#)["path"].as_str().unwrap().ends_with("screen_001.jpg"));
        std::thread::sleep(Duration::from_millis(3500));
        assert!(cmd(&e, r#"{"cmd":"status"}"#)["field"]["iq_bytes"].as_u64().unwrap() > 0);
        let r = cmd(&e, r#"{"cmd":"field_stop"}"#);
        assert_eq!(r["ok"], true, "{r}");
        assert!(cmd(&e, r#"{"cmd":"status"}"#)["field"].is_null());
        cmd(&e, r#"{"cmd":"stop"}"#);
        let dir = out.join("t1");
        let log = std::fs::read_to_string(dir.join("log.jsonl")).unwrap();
        assert!(log.lines().count() >= 2, "{log}");
        assert!(log.lines().any(|l| l.contains("level_db")));
        let (fs, iq, _) = record::read_wav(&std::fs::read(dir.join("channel_1.wav")).unwrap()).unwrap();
        assert!(fs > 0.0 && fs < 100_000.0, "channel rate {fs}");
        assert!(iq.len() as f64 > 2.0 * fs, "{} samples", iq.len());
        let sum: Value = serde_json::from_slice(&std::fs::read(dir.join("summary.json")).unwrap()).unwrap();
        assert!(sum["duration_s"].as_f64().unwrap() > 3.0);
        assert!(dir.join("meta.json").exists());
    }

    /// The lab link over real HTTP: PIN check, a command, a phase on the console, and a
    /// measurement of the demo's CW beacon (level, frequency) and its CW decode.
    #[test]
    fn lab_link_measures_the_demo_beacon() {
        let d = tmpdir("lab");
        write_iss(&d);
        Config { update_days: 0.0, rate: 2_400_000.0, fft_size: 8192, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        cmd(&e, r#"{"cmd":"source","id":"demo"}"#);
        let st = cmd(&e, r#"{"cmd":"lab_start","port":18765}"#);
        assert_eq!(st["on"], true, "{st}");
        let pin = st["pin"].as_str().unwrap().to_string();
        let base = "http://127.0.0.1:18765";
        let get = |p: &str| -> (u16, Value) {
            match ureq::get(&format!("{base}{p}")).call() {
                Ok(mut r) => (r.status().as_u16(), serde_json::from_str(&r.body_mut().read_to_string().unwrap()).unwrap_or(Value::Null)),
                Err(ureq::Error::StatusCode(c)) => (c, Value::Null),
                Err(e) => panic!("{e}"),
            }
        };
        let post = |p: &str, body: &str| -> Value {
            let mut r = ureq::post(&format!("{base}{p}?pin={pin}")).send(body.as_bytes()).unwrap();
            serde_json::from_str(&r.body_mut().read_to_string().unwrap()).unwrap()
        };
        assert_eq!(get("/status?pin=000000").0, 403);
        assert_eq!(get(&format!("/status?pin={pin}")).1["running"], true);
        assert_eq!(post("/cmd", r#"{"cmd":"decimation","factor":8}"#)["ok"], true);
        assert_eq!(post("/cmd", r#"{"cmd":"mode","mode":"CW"}"#)["ok"], true);
        assert_eq!(post("/cmd", r#"{"cmd":"tune","hz":432400000}"#)["ok"], true);
        assert_eq!(post("/phase", r#"{"phase":"self test","step":1,"total":2,"detail":"demo beacon"}"#)["ok"], true);
        std::thread::sleep(Duration::from_millis(500));
        let (code, m) = get(&format!("/measure?pin={pin}&hz=432400000&bw=2000&secs=3"));
        assert_eq!(code, 200, "{m}");
        assert!(m["peak_snr_db"].as_f64().unwrap() > 15.0, "{m}");
        assert!(m["offset_hz"].as_f64().unwrap().abs() < 100.0, "{m}");
        std::thread::sleep(Duration::from_millis(5000));
        let (_, c) = get(&format!("/cw?pin={pin}&secs=8"));
        assert!(c["text"].as_str().unwrap_or("").contains("DE HG0DEMO") || c["text"].as_str().unwrap_or("").contains("DEMO"), "{c}");
        let lg = cmd(&e, r#"{"cmd":"status"}"#)["lab"]["log"].to_string();
        assert!(lg.contains("PHASE [1/2] self test") && lg.contains("PC connected"), "{lg}");
        cmd(&e, r#"{"cmd":"lab_stop"}"#);
        assert!(ureq::get(&format!("{base}/status?pin={pin}")).call().is_err());
        cmd(&e, r#"{"cmd":"stop"}"#);
    }

    #[test]
    fn satellite_selection_tracks_doppler() {
        let d = tmpdir("sat");
        write_iss(&d);
        Config { update_days: 0.0, ..Config::default() }.save(&d.join("config.json"));
        let e = Engine::new(&d);
        // Wait for the pass list
        let mut list = Value::Null;
        for _ in 0..200 {
            list = cmd(&e, r#"{"cmd":"sat_list"}"#);
            if list["rows"].as_array().map(|r| !r.is_empty()).unwrap_or(false) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(list["rows"][0]["norad"], 25544, "{list}");
        cmd(&e, r#"{"cmd":"start"}"#);
        cmd(&e, r#"{"cmd":"sat_select","norad":25544,"tx":"lin"}"#);
        // the tracker picks it up within a cycle (longer on a loaded CI machine)
        let mut det = Value::Null;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(100));
            det = cmd(&e, r#"{"cmd":"sat_detail"}"#);
            if det["tracking"] == true && det["rx_hz"].is_number() {
                std::thread::sleep(Duration::from_millis(300));
                det = cmd(&e, r#"{"cmd":"sat_detail"}"#);
                break;
            }
        }
        assert_eq!(det["tracking"], true, "{det}");
        let rx = det["rx_hz"].as_f64().unwrap();
        assert!((rx - 435_780_000.0).abs() < 12_000.0, "rx {rx}");
        let st = cmd(&e, r#"{"cmd":"status"}"#);
        assert_eq!(st["mode"], "USB");
        assert!((st["vfo_hz"].as_f64().unwrap() - rx).abs() < 50.0, "vfo {} rx {rx}", st["vfo_hz"]);
        // Simulated pass: the satellite comes up within seconds
        // (only when the next pass is still ahead: with the real clock the ISS can be up right now,
        // and then there is nothing to simulate)
        let mut det = cmd(&e, r#"{"cmd":"sat_detail"}"#);
        for _ in 0..40 {
            if det["pass"].is_object() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            det = cmd(&e, r#"{"cmd":"sat_detail"}"#);
        }
        let ahead = det["pass"]["aos"].as_f64().zip(det["now"].as_f64()).is_some_and(|(aos, now)| aos > now + 5.0);
        if ahead && det["pass"]["always"] != true {
            cmd(&e, r#"{"cmd":"simulate"}"#);
            for _ in 0..40 {
                std::thread::sleep(Duration::from_millis(100));
                det = cmd(&e, r#"{"cmd":"sat_detail"}"#);
                if det["simulated"] == true {
                    break;
                }
            }
            assert_eq!(det["simulated"], true, "{det}");
        }
        cmd(&e, r#"{"cmd":"stop"}"#);
    }
}

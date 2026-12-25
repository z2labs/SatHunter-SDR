//! Field test: everything about one live satellite pass in one folder, to be zipped and sent in
//! for analysis (no laptop needed in the field).
//!
//! `<dir>/<name>/`
//! - `meta.json`        receiver, satellite, downlink, station, app version at the start
//! - `log.jsonl`        once a second: frequencies, Doppler, look angles, level, decoder counts;
//!                      plus every decoded frame and every engine message, as they come
//! - `channel_N.wav`    the demodulator's channel IQ (VFO-centred, Doppler-tracked, the channel
//!                      rate: small enough for a whole pass); a new file when the rate changes
//! - `screen_NNN.jpg`   screenshots the app adds every 30 s
//! - `summary.json`     written at the end: duration, max elevation, frames per decoder, peaks

use serde_json::{json, Value};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::record::Recorder;

pub struct FieldTest {
    pub name: String,
    pub dir: PathBuf,
    log: BufWriter<File>,
    rec: Option<Recorder>,
    rec_n: u32,
    pub start_unix: f64,
    pub iq_bytes: u64,
    pub frames: u64,
    pub max_el: f64,
    pub peak_level_db: f64,
    pub last_frame_n: u64,
    pub screens: u32,
    by_modem: std::collections::BTreeMap<String, u64>,
    meta: Value,
}

impl FieldTest {
    pub fn start(base: &Path, name: &str, now: f64, meta: Value, frames_n: u64) -> std::io::Result<FieldTest> {
        let dir = base.join(name);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("meta.json"), serde_json::to_vec_pretty(&meta).unwrap_or_default())?;
        let log = BufWriter::new(File::create(dir.join("log.jsonl"))?);
        Ok(FieldTest {
            name: name.into(),
            dir,
            log,
            rec: None,
            rec_n: 0,
            start_unix: now,
            iq_bytes: 0,
            frames: 0,
            max_el: -90.0,
            peak_level_db: -200.0,
            last_frame_n: frames_n,
            screens: 0,
            by_modem: Default::default(),
            meta,
        })
    }

    pub fn line(&mut self, v: &Value) {
        let _ = serde_json::to_writer(&mut self.log, v);
        let _ = self.log.write_all(b"\n");
    }

    /// The once-a-second snapshot
    pub fn tick(&mut self, v: Value) {
        if let Some(el) = v.pointer("/look/el").and_then(Value::as_f64) {
            self.max_el = self.max_el.max(el);
        }
        if let Some(l) = v.get("level_db").and_then(Value::as_f64) {
            self.peak_level_db = self.peak_level_db.max(l);
        }
        self.line(&v);
        let _ = self.log.flush();
    }

    pub fn frame(&mut self, f: &Value) {
        self.frames += 1;
        let m = f.get("modem").and_then(Value::as_str).unwrap_or("afsk").to_string();
        *self.by_modem.entry(m).or_default() += 1;
        self.line(&json!({ "frame": f }));
    }

    /// Channel IQ from the DSP thread
    pub fn push(&mut self, samples: &[sh_dsp::Complex32], rate: f64, vfo_hz: f64, now: f64) {
        if samples.is_empty() || rate <= 0.0 {
            return;
        }
        if self.rec.as_ref().map(|r| (r.rate - rate).abs() > 0.5).unwrap_or(false) {
            self.close_iq("channel rate changed");
        }
        if self.rec.is_none() {
            self.rec_n += 1;
            let name = format!("channel_{}.wav", self.rec_n);
            let Ok(f) = File::create(self.dir.join(&name)) else { return };
            let mut meta = self.meta.clone();
            if let Some(m) = meta.as_object_mut() {
                m.insert("format".into(), json!("channel IQ around the VFO, 2 x 16-bit PCM, I left, Q right"));
                m.insert("sample_rate".into(), json!(rate));
            }
            match Recorder::start(f, name.clone(), rate, vfo_hz, now, meta) {
                Ok(r) => {
                    self.line(&json!({ "t": now, "event": "iq", "file": name, "rate": rate }));
                    self.rec = Some(r);
                }
                Err(_) => return,
            }
        }
        if let Some(r) = self.rec.as_mut() {
            r.push(samples, vfo_hz, vfo_hz, None);
            self.iq_bytes = r.bytes();
        }
    }

    fn close_iq(&mut self, why: &str) {
        if let Some(r) = self.rec.take() {
            let _ = r.finish(json!({ "end": why }));
        }
    }

    pub fn screen_path(&mut self) -> PathBuf {
        self.screens += 1;
        self.dir.join(format!("screen_{:03}.jpg", self.screens))
    }

    pub fn status(&self, now: f64) -> Value {
        json!({ "name": self.name, "dir": self.dir, "secs": now - self.start_unix, "iq_bytes": self.iq_bytes, "frames": self.frames, "max_el": self.max_el })
    }

    pub fn finish(mut self, now: f64, why: &str) -> Value {
        self.close_iq(why);
        let s = json!({
            "name": self.name,
            "end": why,
            "duration_s": now - self.start_unix,
            "max_el": self.max_el,
            "peak_level_db": self.peak_level_db,
            "frames": self.frames,
            "frames_by_decoder": self.by_modem,
            "screens": self.screens,
            "iq_files": self.rec_n,
        });
        self.line(&json!({ "t": now, "event": "end", "why": why }));
        let _ = self.log.flush();
        let _ = std::fs::write(self.dir.join("summary.json"), serde_json::to_vec_pretty(&s).unwrap_or_default());
        json!({ "dir": self.dir, "summary": s })
    }
}

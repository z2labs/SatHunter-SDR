//! Decoded frames to SatNOGS DB (db.satnogs.org), when the user has switched it on: the SiDS
//! request every telemetry forwarder uses. Only frames received live from the tracked satellite,
//! under the station name the user gave, with the middle of the 2 x 1 degree Maidenhead square as
//! the place (never the real position). Without internet they wait in `<dir>/satnogs_queue.jsonl`.
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const URL: &str = "https://db.satnogs.org/api/telemetry/";
const MAX_QUEUE: usize = 5000;
/// Sent in one go; the rest a second later
const BATCH: usize = 20;
const MAX_WAIT_S: f64 = 900.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub norad: u64,
    pub time: f64,
    pub hex: String,
    pub source: String,
    pub lat: f64,
    pub lon: f64,
}

/// A callsign or station name: what may stand in a report, at most 50 characters
pub fn clean_source(s: &str) -> String {
    s.trim().chars().filter(|c| c.is_ascii_alphanumeric() || " -_/.".contains(*c)).take(50).collect::<String>().trim().to_string()
}

/// The middle of the Maidenhead square (JN97: 47.5 N, 19 E)
pub fn square(lat: f64, lon: f64) -> (f64, f64) {
    ((lat.clamp(-90.0, 89.999) + 90.0).floor() - 89.5, ((lon.clamp(-180.0, 179.999) + 180.0) / 2.0).floor() * 2.0 - 179.0)
}

/// "2026-12-27T14:34:17.250Z"
pub fn iso(t: f64) -> String {
    let ms = (t * 1000.0).round() as i64;
    let (s, ms) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let (days, r) = (s.div_euclid(86_400), s.rem_euclid(86_400));
    // civil date from the day number (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{ms:03}Z", r / 3600, r / 60 % 60, r % 60)
}

impl Frame {
    pub fn form(&self) -> Vec<(&'static str, String)> {
        let deg = |v: f64, p: char, n: char| format!("{:.3}{}", v.abs(), if v < 0.0 { n } else { p });
        vec![
            ("noradID", self.norad.to_string()),
            ("source", self.source.clone()),
            ("timestamp", iso(self.time)),
            ("frame", self.hex.to_uppercase()),
            ("locator", "longLat".into()),
            ("longitude", deg(self.lon, 'E', 'W')),
            ("latitude", deg(self.lat, 'N', 'S')),
            ("version", concat!("SatHunterSDR ", env!("CARGO_PKG_VERSION")).into()),
        ]
    }

    fn to_json(&self) -> Value {
        json!({ "norad": self.norad, "time": self.time, "hex": self.hex, "source": self.source, "lat": self.lat, "lon": self.lon })
    }

    fn from_json(v: &Value) -> Option<Self> {
        Some(Frame {
            norad: v["norad"].as_u64()?,
            time: v["time"].as_f64()?,
            hex: v["hex"].as_str()?.into(),
            source: v["source"].as_str()?.into(),
            lat: v["lat"].as_f64()?,
            lon: v["lon"].as_f64()?,
        })
    }
}

/// The bytes of a frame of the decoder list that may be sent: complete, with a good check, and not
/// one whose bits the check itself had to repair (a few of those are wrong)
pub fn sendable(f: &Value) -> Option<&str> {
    if f["signalling"].as_bool() == Some(true) || f["local"].as_bool() == Some(true) || f["fixed"].as_u64().unwrap_or(0) > 0 {
        return None;
    }
    f["raw"].as_str().filter(|r| r.len() >= 16 && r.len() % 2 == 0)
}

pub enum Sent {
    Ok,
    /// The server does not want this frame: trying again is of no use
    Refused(String),
    /// No connection, or the server is busy: later
    Later(String),
}

pub fn send(url: &str, f: &Frame) -> Sent {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).build().into();
    match agent.post(url).header("User-Agent", "SatHunterSDR").send_form(f.form()) {
        Ok(_) => Sent::Ok,
        Err(ureq::Error::StatusCode(c)) if (400..500).contains(&c) && c != 408 && c != 429 => Sent::Refused(format!("refused ({c})")),
        Err(e) => Sent::Later(e.to_string()),
    }
}

pub struct Satnogs {
    path: PathBuf,
    queue: VecDeque<Frame>,
    /// number of the last frame of the decoder list looked at, and the satellite then
    pub last_n: u64,
    pub last_norad: Option<u64>,
    pub busy: bool,
    next: f64,
    wait: f64,
    pub sent: u64,
    pub refused: u64,
    error: String,
}

impl Satnogs {
    pub fn open(dir: &Path) -> Self {
        let path = dir.join("satnogs_queue.jsonl");
        let queue = std::fs::read_to_string(&path).unwrap_or_default().lines().filter_map(|l| Frame::from_json(&serde_json::from_str(l).ok()?)).collect();
        Satnogs { path, queue, last_n: 0, last_norad: None, busy: false, next: 0.0, wait: 0.0, sent: 0, refused: 0, error: String::new() }
    }

    fn save(&self) {
        if self.queue.is_empty() {
            let _ = std::fs::remove_file(&self.path);
            return;
        }
        let s: String = self.queue.iter().map(|f| f.to_json().to_string() + "\n").collect();
        let tmp = self.path.with_extension("tmp");
        if std::fs::write(&tmp, s).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }

    pub fn add(&mut self, f: Vec<Frame>) {
        if f.is_empty() {
            return;
        }
        self.queue.extend(f);
        while self.queue.len() > MAX_QUEUE {
            self.queue.pop_front();
        }
        self.save();
    }

    /// Switched off: nothing more leaves the phone
    pub fn clear(&mut self) {
        self.queue.clear();
        self.error.clear();
        self.save();
    }

    /// Frames of these satellites are not sent (any more)
    pub fn skip(&mut self, norads: &[u64]) {
        self.queue.retain(|f| !norads.contains(&f.norad));
        self.save();
    }

    /// The next batch, when it is time for one; `done` must follow
    pub fn take(&mut self, now: f64) -> Vec<Frame> {
        if self.busy || self.queue.is_empty() || (now < self.next && self.next - now <= MAX_WAIT_S) {
            return Vec::new();
        }
        self.busy = true;
        self.queue.iter().take(BATCH).cloned().collect()
    }

    pub fn done(&mut self, now: f64, r: Vec<(Frame, Sent)>) {
        self.busy = false;
        for (f, s) in r {
            match s {
                Sent::Ok => {
                    self.sent += 1;
                    self.wait = 0.0;
                    self.error.clear();
                }
                Sent::Refused(e) => {
                    self.refused += 1;
                    self.error = e;
                }
                Sent::Later(e) => {
                    self.wait = (self.wait * 2.0).clamp(30.0, MAX_WAIT_S);
                    self.next = now + self.wait;
                    self.error = e;
                    break;
                }
            }
            if let Some(k) = self.queue.iter().position(|q| *q == f) {
                self.queue.remove(k);
            }
        }
        self.save();
    }

    pub fn status(&self) -> Value {
        json!({ "waiting": self.queue.len(), "sent": self.sent, "refused": self.refused, "error": self.error })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn frame(k: u64) -> Frame {
        let (lat, lon) = square(47.123456, 19.654321);
        Frame { norad: 100892, time: 1_798_382_057.25 + k as f64, hex: format!("a0b1c2d3e4f506{k:02x}"), source: "HA0TEST".into(), lat, lon }
    }

    #[test]
    fn the_request() {
        assert_eq!(square(47.9, 18.1), (47.5, 19.0));
        assert_eq!(square(-33.2, -70.6), (-33.5, -71.0));
        assert_eq!(iso(1_798_382_057.25), "2026-12-27T14:34:17.250Z");
        assert_eq!(iso(951_782_400.0), "2000-02-29T00:00:00.000Z");
        assert_eq!(clean_source("  HA5ABC/P & <x>\n"), "HA5ABC/P  x");
        let f: std::collections::HashMap<_, _> = frame(1).form().into_iter().collect();
        assert_eq!((f["noradID"].as_str(), f["longitude"].as_str(), f["latitude"].as_str()), ("100892", "19.000E", "47.500N"));
        assert_eq!(f["frame"], "A0B1C2D3E4F50601");
        assert!(sendable(&json!({ "raw": "a0b1c2d3e4f50601" })).is_some());
        assert!(sendable(&json!({ "raw": "a0b1c2d3e4f50601", "fixed": 1 })).is_none());
        assert!(sendable(&json!({ "tnc2": "x" })).is_none());
    }

    #[test]
    fn sends_waits_and_gives_up() {
        let d = std::env::temp_dir().join(format!("sh_satnogs_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", server.server_addr().to_ip().unwrap());
        let t = std::thread::spawn(move || {
            let mut got = Vec::new();
            for code in [201u16, 400, 500] {
                let mut rq = server.recv().unwrap();
                let mut b = String::new();
                rq.as_reader().read_to_string(&mut b).unwrap();
                got.push(b);
                rq.respond(tiny_http::Response::from_string("").with_status_code(code)).unwrap();
            }
            got
        });
        let mut s = Satnogs::open(&d);
        s.add((0..4).map(frame).collect());
        let b = s.take(100.0);
        assert_eq!(b.len(), 4);
        assert!(s.take(100.0).is_empty(), "one batch at a time");
        let r = b.into_iter().take(3).map(|f| (f.clone(), send(&url, &f))).collect();
        s.done(100.0, r);
        let got = t.join().unwrap();
        assert!(got[0].contains("noradID=100892") && got[0].contains("timestamp=2026-12-27T14%3A34%3A17.250Z"), "{}", got[0]);
        let v = s.status();
        assert_eq!((v["sent"].as_u64(), v["refused"].as_u64(), v["waiting"].as_u64()), (Some(1), Some(1), Some(2)));
        assert!(s.take(110.0).is_empty(), "waits after a server error");
        // the app was closed: they are still there
        let mut s = Satnogs::open(&d);
        assert_eq!(s.take(0.0).len(), 2);
        s.busy = false;
        s.skip(&[100892]);
        assert_eq!(s.status()["waiting"], 0);
        std::fs::remove_dir_all(&d).ok();
    }
}

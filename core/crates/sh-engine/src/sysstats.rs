//! System statistics: how the phone and its Wi-Fi did over the last days. One averaged row a
//! minute (CPU, memory, battery, Wi-Fi signal, link speed, traffic, packet loss) and a list of
//! issues with their start and end, in `<dir>/sysstats.jsonl`. Shown on Settings -> System
//! statistics and served by the lab link (`GET /stats?hours=&points=`). Nothing leaves the phone
//! otherwise.
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};

const KEEP_S: f64 = 7.0 * 86_400.0;
const ROW_S: f64 = 60.0;
/// The app reports battery and network every 10 s; older values are not shown as current
const STALE_S: f64 = 40.0;
/// A pause between two rows longer than this: the app was not running
const GAP_S: f64 = 180.0;
const MAX_EVENTS: usize = 500;

/// Averaged over the minute
const MEAN: [&str; 14] = [
    "cpu_pct", "dsp_pct", "mem_mb", "mem_free_mb", "temp_c", "bat_pct", "bat_v", "rssi_dbm", "link_down_mbps", "link_up_mbps", "down_kbps", "up_kbps",
    "ping_ms", "loss_pct",
];
/// Counted over the minute: lost sample blocks, pieces the sensitive detector skipped
const SUM: [&str; 2] = ["dropped", "seq_skipped"];
const N: usize = MEAN.len() + SUM.len();

fn keys() -> impl Iterator<Item = &'static str> {
    MEAN.into_iter().chain(SUM)
}

#[derive(Clone)]
struct Row {
    t: f64,
    v: [f32; N], // NaN: not known
}

#[derive(Clone, Debug)]
struct Event {
    t: f64,
    /// None: still going on. Point events end when they start.
    end: Option<f64>,
    kind: String,
    text: String,
    warn: bool,
}

/// A condition being watched: since when it holds, or since when it no longer does
#[derive(Default)]
struct Watch {
    since: Option<f64>,
    clear: Option<f64>,
}

/// What the receiver knows at this moment
pub struct Now<'a> {
    pub t: f64,
    pub load: &'a Value,
    pub battery: &'a Value,
    /// Network and storage from the app, and when it came
    pub device: &'a Value,
    pub device_t: f64,
    pub dropped: u64,
}

pub struct SysStats {
    path: PathBuf,
    rows: VecDeque<Row>,
    events: VecDeque<Event>,
    sum: [f64; N],
    n: [u32; N],
    from: Option<f64>,
    watch: HashMap<&'static str, Watch>,
    last_dropped: u64,
    last_skipped: u64,
    loss: Option<f64>,
    charging: Option<bool>,
    channel: Option<i64>,
    /// Wi-Fi was there since the start: without, its absence is no issue (in the field)
    had_wifi: bool,
    trimmed: f64,
}

impl SysStats {
    pub fn open(dir: &Path, now: f64) -> Self {
        let mut s = SysStats {
            path: dir.join("sysstats.jsonl"),
            rows: VecDeque::new(),
            events: VecDeque::new(),
            sum: [0.0; N],
            n: [0; N],
            from: None,
            watch: HashMap::new(),
            last_dropped: 0,
            last_skipped: 0,
            loss: None,
            charging: None,
            channel: None,
            had_wifi: false,
            trimmed: now,
        };
        for l in std::fs::read_to_string(&s.path).unwrap_or_default().lines() {
            // a line cut off by a crash is skipped
            if let Ok(v) = serde_json::from_str::<Value>(l) {
                s.read_line(&v);
            }
        }
        s.forget(now);
        // What was going on when the app ended is over
        let last = s.rows.back().map(|r| r.t);
        for e in s.events.iter_mut().filter(|e| e.end.is_none()) {
            e.end = Some(last.unwrap_or(e.t).max(e.t));
        }
        if let Some(t) = last.filter(|t| now - t > GAP_S) {
            s.events.push_back(Event { t, end: Some(now), kind: "off".into(), text: "The app was not running".into(), warn: false });
        }
        s.rewrite();
        s
    }

    fn read_line(&mut self, v: &Value) {
        let Some(t) = v["t"].as_f64() else { return };
        if let Some(kind) = v["event"].as_str() {
            // an event is written when it starts and again when it ends
            let e = Event {
                t,
                end: v["end"].as_f64(),
                kind: kind.into(),
                text: v["text"].as_str().unwrap_or("").into(),
                warn: v["warn"].as_bool().unwrap_or(false),
            };
            match self.events.iter_mut().rev().find(|o| o.t == t && o.kind == e.kind) {
                Some(o) => *o = e,
                None => self.events.push_back(e),
            }
        } else {
            let mut r = Row { t, v: [f32::NAN; N] };
            for (k, name) in keys().enumerate() {
                if let Some(x) = v[name].as_f64() {
                    r.v[k] = x as f32;
                }
            }
            self.rows.push_back(r);
        }
    }

    fn forget(&mut self, now: f64) {
        // rows from the future: the clock was set back
        self.rows.retain(|r| r.t > now - KEEP_S && r.t <= now + ROW_S);
        self.events.retain(|e| e.end.unwrap_or(now) > now - KEEP_S && e.t <= now + ROW_S);
        while self.events.len() > MAX_EVENTS {
            self.events.pop_front();
        }
    }

    fn row_json(r: &Row) -> Value {
        let mut m = Map::new();
        m.insert("t".into(), json!(r.t.round()));
        for (k, name) in keys().enumerate() {
            if r.v[k].is_finite() {
                m.insert(name.into(), json!((r.v[k] as f64 * 100.0).round() / 100.0));
            }
        }
        Value::Object(m)
    }

    fn event_json(e: &Event) -> Value {
        json!({ "event": e.kind, "t": e.t, "end": e.end, "text": e.text, "warn": e.warn })
    }

    fn rewrite(&self) {
        let mut s = String::new();
        for v in self.rows.iter().map(Self::row_json).chain(self.events.iter().map(Self::event_json)) {
            s.push_str(&v.to_string());
            s.push('\n');
        }
        let tmp = self.path.with_extension("tmp");
        if std::fs::write(&tmp, s).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }

    fn append(&self, v: &Value) {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.path) {
            let _ = writeln!(f, "{v}");
        }
    }

    fn point(&mut self, t: f64, kind: &str, text: String) -> String {
        let e = Event { t, end: Some(t), kind: kind.into(), text: text.clone(), warn: false };
        self.append(&Self::event_json(&e));
        self.events.push_back(e);
        text
    }

    /// `bad`: Some(true) the condition holds, Some(false) it does not, None between the two
    /// limits or not known (changes nothing). A line for the lab log when it starts or ends.
    fn watch(&mut self, t: f64, kind: &'static str, bad: Option<bool>, raise_s: f64, clear_s: f64, text: impl Fn() -> String) -> Option<String> {
        let open = self.events.iter().rposition(|e| e.kind == kind && e.end.is_none());
        let w = self.watch.entry(kind).or_default();
        match bad {
            Some(true) => {
                w.clear = None;
                let since = *w.since.get_or_insert(t);
                if open.is_none() && t - since >= raise_s {
                    let e = Event { t: since, end: None, kind: kind.into(), text: text(), warn: true };
                    self.append(&Self::event_json(&e));
                    let line = format!("issue: {}", e.text);
                    self.events.push_back(e);
                    return Some(line);
                }
            }
            Some(false) => {
                w.since = None;
                let since = *w.clear.get_or_insert(t);
                if let Some(k) = open.filter(|_| t - since >= clear_s) {
                    self.events[k].end = Some(since);
                    let e = self.events[k].clone();
                    self.append(&Self::event_json(&e));
                    return Some(format!("over after {:.0} s: {}", since - e.t, e.text));
                }
            }
            None => {}
        }
        None
    }

    /// Once a second. Returns lines for the lab log.
    pub fn tick(&mut self, now: Now) -> Vec<String> {
        let t = now.t;
        let mut out = Vec::new();
        let null = Value::Null;
        let dev = if t - now.device_t < STALE_S { now.device } else { &null };
        let net = &dev["net"];
        let wifi = net["wifi"].as_bool();
        let pct = now.battery["pct"].as_f64();
        let charging = now.battery["charging"].as_bool();
        let temp = now.battery["temp_c"].as_f64();

        // The counters start again with the source and the app
        let dropped = if now.dropped >= self.last_dropped { now.dropped - self.last_dropped } else { now.dropped };
        self.last_dropped = now.dropped;
        let s = now.load["seq_skipped"].as_u64().unwrap_or(0);
        let skipped = s.saturating_sub(self.last_skipped);
        self.last_skipped = s;

        let mean: [Option<f64>; MEAN.len()] = [
            now.load["cpu_pct"].as_f64(),
            now.load["dsp_pct"].as_f64(),
            now.load["mem_mb"].as_f64(),
            now.load["mem_free_mb"].as_f64(),
            temp,
            pct,
            now.battery["volts"].as_f64(),
            net["rssi_dbm"].as_f64(),
            net["link_down_mbps"].as_f64(),
            net["link_up_mbps"].as_f64(),
            net["down_kbps"].as_f64(),
            net["up_kbps"].as_f64(),
            net["ping_ms"].as_f64(),
            net["loss_pct"].as_f64(),
        ];
        for (k, v) in mean.iter().enumerate() {
            if let Some(v) = v.filter(|v| v.is_finite()) {
                self.sum[k] += v;
                self.n[k] += 1;
            }
        }
        for (k, v) in [dropped, skipped].into_iter().enumerate() {
            self.sum[MEAN.len() + k] += v as f64;
            self.n[MEAN.len() + k] = 1;
        }

        // Issues, with a limit to start and an easier one to end
        let between = |v: Option<f64>, bad: fn(f64) -> bool, good: fn(f64) -> bool| v.and_then(|v| if bad(v) { Some(true) } else if good(v) { Some(false) } else { None });
        self.had_wifi |= wifi == Some(true);
        let off = wifi == Some(false);
        out.extend(self.watch(t, "wifi_off", wifi.map(|w| !w && self.had_wifi), 15.0, 10.0, || "No Wi-Fi connection".into()));
        let rssi = net["rssi_dbm"].as_f64();
        out.extend(self.watch(t, "wifi_weak", if off { Some(false) } else { between(rssi, |v| v <= -78.0, |v| v >= -74.0) }, 30.0, 60.0, || format!("Weak Wi-Fi signal ({:.0} dBm)", rssi.unwrap_or(0.0))));
        // Five pings every 10 s: smoothed over about half a minute
        self.loss = net["loss_pct"].as_f64().map(|v| self.loss.map_or(v, |o| o + (v - o) / 30.0));
        let loss = self.loss;
        out.extend(self.watch(t, "wifi_loss", if off { Some(false) } else { between(loss, |v| v >= 15.0, |v| v < 5.0) }, 20.0, 30.0, || format!("Wi-Fi loses packets ({:.0} %)", loss.unwrap_or(0.0))));
        let hot = match (now.battery["thermal"].as_i64(), temp) {
            (None, None) => None,
            (s, c) => Some(s.unwrap_or(0) >= 3 || c.unwrap_or(0.0) >= 45.0),
        };
        out.extend(self.watch(t, "hot", hot, 10.0, 60.0, || format!("The phone is hot (battery {:.0} C)", temp.unwrap_or(0.0))));
        let free = now.load["mem_free_mb"].as_f64();
        out.extend(self.watch(t, "mem_low", between(free, |v| v < 300.0, |v| v > 400.0), 10.0, 30.0, || format!("Little free memory ({:.0} MB)", free.unwrap_or(0.0))));
        let disk = dev["storage_free_mb"].as_f64();
        out.extend(self.watch(t, "storage_low", between(disk, |v| v < 1000.0, |v| v > 1200.0), 0.0, 10.0, || format!("Little free storage ({:.0} MB)", disk.unwrap_or(0.0))));
        out.extend(self.watch(t, "dropped", Some(dropped > 0), 0.0, 60.0, || "Radio samples lost: the phone or the USB does not keep up".into()));
        out.extend(self.watch(t, "seq_behind", Some(skipped > 0), 0.0, 60.0, || "The sensitive 9k6 detector does not keep up".into()));
        let low = match (pct, charging) {
            (Some(p), Some(c)) => Some(p < 20.0 && !c),
            _ => None,
        };
        out.extend(self.watch(t, "battery_low", low, 0.0, 0.0, || format!("Battery low ({:.0} %)", pct.unwrap_or(0.0))));

        // Changes worth knowing
        if let Some(c) = charging {
            if self.charging.is_some_and(|o| o != c) {
                let s = self.point(t, "charger", if c { "Charger connected" } else { "Charger disconnected" }.into());
                out.push(s);
            }
            self.charging = Some(c);
        }
        if let Some(c) = net["channel"].as_i64().filter(|c| *c > 0) {
            if let Some(o) = self.channel.filter(|o| *o != c) {
                let s = self.point(t, "wifi_change", format!("Wi-Fi changed from channel {o} to {c}"));
                out.push(s);
            }
            self.channel = Some(c);
        }

        let from = *self.from.get_or_insert(t);
        if t - from >= ROW_S || t < from {
            let mut r = Row { t, v: [f32::NAN; N] };
            for k in 0..N {
                if self.n[k] > 0 {
                    let mean = k < MEAN.len();
                    r.v[k] = (if mean { self.sum[k] / self.n[k] as f64 } else { self.sum[k] }) as f32;
                }
            }
            self.append(&Self::row_json(&r));
            self.rows.push_back(r);
            self.sum = [0.0; N];
            self.n = [0; N];
            self.from = Some(t);
            if (t - self.trimmed).abs() > 86_400.0 {
                self.trimmed = t;
                self.forget(t);
                self.rewrite();
            } else {
                self.forget(t);
            }
        }
        out
    }

    /// The issues going on now, for the status
    pub fn open_issues(&self) -> Vec<Value> {
        self.events.iter().filter(|e| e.end.is_none()).map(|e| json!({ "kind": e.kind, "text": e.text, "since": e.t })).collect()
    }

    /// The last `hours` in at most `points` steps: `series[name][k]` belongs to `t0 + k * step_s`,
    /// null where nothing is known
    pub fn query(&self, now: f64, hours: f64, points: usize) -> Value {
        let hours = if hours.is_finite() { hours.clamp(0.1, KEEP_S / 3600.0) } else { 24.0 };
        let step = (hours * 3600.0 / points.clamp(10, 2000) as f64).max(ROW_S);
        let n = (hours * 3600.0 / step).ceil() as usize;
        let t0 = now - n as f64 * step;
        let mut sum = vec![[0.0f64; N]; n];
        let mut cnt = vec![[0u32; N]; n];
        for r in self.rows.iter().filter(|r| r.t > t0) {
            let b = (((r.t - t0) / step) as usize).min(n - 1);
            for k in 0..N {
                if r.v[k].is_finite() {
                    sum[b][k] += r.v[k] as f64;
                    cnt[b][k] += 1;
                }
            }
        }
        let mut series = Map::new();
        for (k, name) in keys().enumerate() {
            let v: Vec<Value> = (0..n)
                .map(|b| match cnt[b][k] {
                    0 => Value::Null,
                    c => {
                        let v = if k < MEAN.len() { sum[b][k] / c as f64 } else { sum[b][k] };
                        json!((v * 100.0).round() / 100.0)
                    }
                })
                .collect();
            series.insert(name.into(), Value::Array(v));
        }
        // newest first
        let events: Vec<Value> = self.events.iter().rev().filter(|e| e.end.unwrap_or(now) > t0).map(Self::event_json).collect();
        json!({ "t0": t0, "step_s": step, "n": n, "series": series, "events": events })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sh_sysstats_{n}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn run(s: &mut SysStats, from: f64, secs: usize, net: Value) -> Vec<String> {
        let (load, bat) = (json!({ "cpu_pct": 130.0, "mem_mb": 150.0, "mem_free_mb": 2400.0, "seq_skipped": 0 }), json!({ "pct": 100, "temp_c": 10.0, "charging": true }));
        let dev = json!({ "net": net, "storage_free_mb": 50_000 });
        (0..secs).flat_map(|k| s.tick(Now { t: from + k as f64, load: &load, battery: &bat, device: &dev, device_t: from + k as f64, dropped: 0 })).collect()
    }

    #[test]
    fn rows_issues_and_a_restart() {
        let d = dir("rows");
        let t = 1_800_000_000.0;
        let good = json!({ "wifi": true, "rssi_dbm": -60, "loss_pct": 0, "channel": 1, "down_kbps": 10.0, "up_kbps": 2000.0 });
        let bad = json!({ "wifi": true, "rssi_dbm": -60, "loss_pct": 60, "channel": 1 });
        {
            let mut s = SysStats::open(&d, t);
            assert!(run(&mut s, t, 300, good.clone()).is_empty(), "nothing wrong, nothing to say");
            let l = run(&mut s, t + 300.0, 120, bad.clone());
            assert!(l.len() == 1 && l[0].contains("loses packets"), "{l:?}");
            assert_eq!(s.open_issues()[0]["kind"], "wifi_loss");
            let l = run(&mut s, t + 420.0, 240, good.clone());
            assert!(l.len() == 1 && l[0].starts_with("over after"), "{l:?}");
            assert!(s.open_issues().is_empty());
            // killed in the middle of an issue, and in the middle of a line
            run(&mut s, t + 660.0, 120, bad);
            assert_eq!(s.open_issues().len(), 1);
            s.append(&json!("cut"));
            std::fs::OpenOptions::new().append(true).open(&s.path).unwrap().write_all(b"{\"t\":18000").unwrap();
        }
        let now = t + 3600.0;
        let s = SysStats::open(&d, now);
        assert!(s.open_issues().is_empty());
        let q = s.query(now, 1.0, 60);
        assert_eq!((q["n"].as_u64(), q["step_s"].as_f64()), (Some(60), Some(60.0)));
        let cpu = q["series"]["cpu_pct"].as_array().unwrap();
        assert_eq!(cpu.iter().filter(|v| v.as_f64() == Some(130.0)).count(), 12, "{cpu:?}");
        assert!(cpu[30].is_null() && q["series"]["up_kbps"][2] == 2000.0, "{q}");
        let e: Vec<&str> = q["events"].as_array().unwrap().iter().map(|e| e["event"].as_str().unwrap()).collect();
        assert_eq!(e, ["off", "wifi_loss", "wifi_loss"]);
        assert_eq!(q["events"][1]["end"].is_null(), false);
        // a week later everything is forgotten
        assert!(SysStats::open(&d, now + 8.0 * 86_400.0).rows.is_empty());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn changes_and_counters() {
        let d = dir("changes");
        let mut s = SysStats::open(&d, 1000.0);
        let (l, none) = (json!({}), json!(null));
        let mut tick = |t: f64, bat: Value, ch: i64, dropped: u64| s.tick(Now { t, load: &l, battery: &bat, device: &json!({ "net": { "wifi": true, "channel": ch } }), device_t: t, dropped });
        assert!(tick(1000.0, json!({ "charging": true, "pct": 90 }), 1, 0).is_empty());
        assert_eq!(tick(1001.0, json!({ "charging": false, "pct": 90 }), 6, 0), ["Charger disconnected", "Wi-Fi changed from channel 1 to 6"]);
        assert!(tick(1002.0, json!({ "charging": false, "pct": 19 }), 6, 3).iter().any(|l| l.contains("Battery low")));
        // the source was restarted: the counter begins again
        tick(1003.0, json!({ "charging": true, "pct": 19 }), 6, 1);
        for k in 0..60 {
            s.tick(Now { t: 1004.0 + k as f64, load: &l, battery: &none, device: &none, device_t: 0.0, dropped: 1 });
        }
        assert_eq!(s.query(1064.0, 1.0, 60)["series"]["dropped"].as_array().unwrap().iter().filter_map(|v| v.as_f64()).sum::<f64>(), 4.0);
        std::fs::remove_dir_all(&d).ok();
    }
}

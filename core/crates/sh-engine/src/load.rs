//! How busy the phone is with the receiver: CPU time of the app and of its threads (from
//! `/proc/self/task`), and how the sensitive 9k6 detector keeps up. In the lab status, the field
//! test log, the settings and the screen saver.
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Seconds a percentage is averaged over
const WINDOW_S: f64 = 5.0;
/// Linux counts CPU time in 1/100 s for user space on every Android and PC kernel
const TICKS: f64 = 100.0;

/// The sensitive detector's counts since the app started
#[derive(Default)]
pub struct SeqLoad {
    pub done: AtomicU64,
    /// pieces lost because the detector was still busy
    pub skipped: AtomicU64,
    pub busy_us: AtomicU64,
}

#[derive(Default)]
pub struct Load {
    last: Option<(Instant, HashMap<u64, (String, u64)>, u64, u64)>,
    now: Option<Value>,
}

/// CPU ticks of a `/proc/.../stat` line: (thread name, user + system)
fn ticks(stat: &str) -> Option<(String, u64)> {
    let (a, b) = (stat.find('(')?, stat.rfind(')')?);
    let f: Vec<&str> = stat[b + 1..].split_whitespace().collect();
    Some((stat[a + 1..b].to_string(), f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?))
}

fn threads() -> HashMap<u64, (String, u64)> {
    let Ok(d) = std::fs::read_dir("/proc/self/task") else { return HashMap::new() };
    d.flatten()
        .filter_map(|e| Some((e.file_name().to_string_lossy().parse().ok()?, ticks(&std::fs::read_to_string(e.path().join("stat")).ok()?)?)))
        .collect()
}

/// A "Name:   1234 kB" line of `/proc/self/status` or `/proc/meminfo`, in MB
fn mb(text: &str, name: &str) -> Option<f64> {
    let l = text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))?;
    Some((l.split_whitespace().next()?.parse::<f64>().ok()? / 1024.0).round())
}

/// (memory the app uses, the most it has used, free for apps on the phone, all of the phone's), MB
fn memory() -> [Option<f64>; 4] {
    let own = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let all = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    [mb(&own, "VmRSS"), mb(&own, "VmHWM"), mb(&all, "MemAvailable"), mb(&all, "MemTotal")]
}

impl Load {
    /// Call about once a second
    pub fn sample(&mut self, seq: &SeqLoad) {
        if self.last.as_ref().is_some_and(|l| l.0.elapsed().as_secs_f64() < WINDOW_S) {
            return;
        }
        let (t, now) = (Instant::now(), threads());
        let (done, busy) = (seq.done.load(Ordering::Relaxed), seq.busy_us.load(Ordering::Relaxed));
        if let Some((t0, old, done0, busy0)) = self.last.take() {
            let s = t.duration_since(t0).as_secs_f64();
            let mut by: HashMap<&str, f64> = HashMap::new();
            for (id, (name, n)) in &now {
                // threads that ended meanwhile are missing, new ones count from their start
                let d = n.saturating_sub(old.get(id).map_or(0, |o| o.1));
                *by.entry(name).or_default() += 100.0 * d as f64 / TICKS / s;
            }
            let r = |v: f64| (v * 10.0).round() / 10.0;
            let n = done - done0;
            let [rss, peak, free, total] = memory();
            self.now = Some(json!({
                // 100 % = one core
                "cpu_pct": r(by.values().sum()),
                "cores": std::thread::available_parallelism().map_or(0, |n| n.get()),
                "mem_mb": rss,
                "mem_peak_mb": peak,
                "mem_free_mb": free,
                "mem_total_mb": total,
                "dsp_pct": r(by.get("dsp").copied().unwrap_or(0.0)),
                "seq_pct": r(by.get("g3ruh-seq").copied().unwrap_or(0.0)),
                "seq_ms": if n > 0 { json!(r((busy - busy0) as f64 / 1000.0 / n as f64)) } else { Value::Null },
            }));
        }
        self.last = Some((t, now, done, busy));
    }

    /// For the status: the last window, and the detector's totals
    pub fn status(&self, seq: &SeqLoad) -> Value {
        let mut v = self.now.clone().unwrap_or_else(|| json!({}));
        v["seq_done"] = json!(seq.done.load(Ordering::Relaxed));
        v["seq_skipped"] = json!(seq.skipped.load(Ordering::Relaxed));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_line_with_odd_names() {
        let s = "123 (my (odd) name) S 1 2 3 4 5 6 7 8 9 10 250 50 0 0 20 0 9";
        assert_eq!(ticks(s), Some(("my (odd) name".into(), 300)));
        assert_eq!(ticks("garbage"), None);
    }

    #[test]
    fn memory_lines() {
        let s = "Name:\tx\nVmHWM:\t  300000 kB\nVmRSS:\t  204800 kB\n";
        assert_eq!((mb(s, "VmRSS"), mb(s, "VmHWM"), mb(s, "Vm"), mb(s, "MemTotal")), (Some(200.0), Some(293.0), None, None));
    }

    #[test]
    fn a_busy_thread_shows() {
        let seq = SeqLoad::default();
        let mut l = Load::default();
        l.sample(&seq);
        let t = std::thread::Builder::new().name("dsp".into()).spawn(|| {
            let t = Instant::now();
            let mut x = 1u64;
            while t.elapsed().as_secs_f64() < WINDOW_S + 1.0 {
                x = std::hint::black_box(x.wrapping_mul(31) + 1);
            }
            x
        });
        std::thread::sleep(std::time::Duration::from_secs_f64(WINDOW_S + 0.1));
        seq.done.fetch_add(2, Ordering::Relaxed);
        seq.busy_us.fetch_add(120_000, Ordering::Relaxed);
        l.sample(&seq);
        let v = l.status(&seq);
        assert!(v["dsp_pct"].as_f64().unwrap() > 30.0, "{v}");
        assert!(v["cpu_pct"].as_f64() >= v["dsp_pct"].as_f64());
        assert!(v["mem_mb"].as_f64().unwrap() > 1.0 && v["mem_total_mb"].as_f64() > v["mem_mb"].as_f64(), "{v}");
        assert_eq!((v["seq_ms"].as_f64(), v["seq_done"].as_u64()), (Some(60.0), Some(2)));
        t.unwrap().join().unwrap();
    }
}

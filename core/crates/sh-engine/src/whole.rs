//! Whole-band reception: signals anywhere in the receiver's span, beside the tuned satellite.
//! Its own thread, so a busy band never holds up the tuned channel; blocks it has no time for are
//! left out. Its frames join the list with `"band": true`; they are not sent to SatNOGS, because
//! which satellite they are from is partly a guess from the frequency.
use crate::{Inner, lock, now_unix};
use serde_json::{Value, json};
use sh_dsp::Complex32;
use sh_dsp::wideband::{Found, WholeBand};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};

/// Decoding may take this share of one core on average
const LIMIT: f64 = 0.8;
/// A satellite's predicted frequency is this near to a signal it sent (receiver error, old TLE)
const NEAR_HZ: f64 = 5_000.0;

struct Piece {
    x: Vec<Complex32>,
    center_hz: f64,
    rate: f64,
    skip: (f64, f64),
}

#[derive(Default)]
struct Stats {
    count: AtomicU64,
    skipped: AtomicU64,
    /// open channels, load in per mille
    open: AtomicU64,
    load: AtomicU64,
}

pub struct Whole {
    to: SyncSender<Piece>,
    stats: Arc<Stats>,
}

/// From the receiver's thread; never waits
pub fn feed(i: &Arc<Inner>, x: &[Complex32], center_hz: f64, rate: f64, skip: (f64, f64)) {
    let on = lock(&i.cfg).whole_band;
    let mut g = lock(&i.whole);
    if !on {
        *g = None; // the thread ends with its sender
        return;
    }
    if g.is_none() {
        let (to, from) = sync_channel::<Piece>(16);
        let stats: Arc<Stats> = Arc::default();
        let (i2, s2) = (Arc::downgrade(i), stats.clone());
        let t = std::thread::Builder::new().name("whole-band".into()).spawn(move || {
            let mut w: Option<(WholeBand, f64)> = None;
            for p in from {
                let Some(i) = i2.upgrade() else { break };
                match w.as_mut() {
                    Some((b, c)) if b.rate() == p.rate => {
                        if *c != p.center_hz {
                            b.reset();
                            *c = p.center_hz;
                        }
                    }
                    _ => {
                        let mut b = WholeBand::new(p.rate);
                        b.limit = LIMIT;
                        w = Some((b, p.center_hz));
                    }
                }
                let Some((b, _)) = w.as_mut() else { continue };
                let found = b.process(&p.x, Some(p.skip));
                s2.open.store(b.channels().len() as u64, Ordering::Relaxed);
                s2.load.store((b.load() * 1000.0) as u64, Ordering::Relaxed);
                s2.count.fetch_add(found.len() as u64, Ordering::Relaxed);
                push(&i, found, p.center_hz);
            }
        });
        if t.is_err() {
            return;
        }
        *g = Some(Whole { to, stats });
    }
    if let Some(w) = g.as_ref() {
        if w.to.try_send(Piece { x: x.to_vec(), center_hz, rate, skip }).is_err() {
            w.stats.skipped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The satellite predicted nearest to a frequency, when no other one is as near
fn who(i: &Inner, hz: f64) -> Option<(u64, String)> {
    let s = lock(&i.sat);
    let mut m: Vec<_> = s.markers.iter().filter(|m| (m.freq - hz).abs() <= NEAR_HZ).map(|m| (m.norad, m.name.clone())).collect();
    m.sort();
    m.dedup();
    (m.len() == 1).then(|| m.remove(0))
}

fn push(i: &Inner, found: Vec<Found>, center_hz: f64) {
    for f in found {
        let hz = center_hz + f.offset_hz;
        let near = who(i, hz);
        let from = if f.kind == "geoscan" { sh_dsp::geoscan_tm::sender(&f.data).map(|s| s.0) } else { None };
        let hex: String = f.data.iter().map(|b| format!("{b:02x}")).collect();
        let src = f.ax25.as_ref().map(|a| a.src.clone()).unwrap_or_default();
        let info = f.ax25.as_ref().map(|a| sh_dsp::smog::ascii_runs(&a.info)).unwrap_or_else(|| sh_dsp::smog::ascii_runs(&f.data));
        let name = near.as_ref().map(|n| n.1.clone());
        let title = match (&name, src.is_empty()) {
            (Some(n), _) => format!("{n}? "),
            (None, true) => "unknown ".into(),
            (None, false) => String::new(),
        };
        let body = f.ax25.as_ref().map(|a| a.tnc2()).unwrap_or_else(|| if info.is_empty() { hex.clone() } else { format!("{info} | {hex}") });
        let mut q = lock(&i.aprs_frames);
        q.0 += 1;
        let n = q.0;
        q.1.push_back(json!({
            "n": n, "time": now_unix(), "freq_hz": hz, "band": true, "sat": from.or(near.as_ref().map(|n| n.0)), "name": name,
            "modem": f.kind, "baud": f.baud, "src": src, "dst": f.ax25.as_ref().map(|a| a.dst.clone()).unwrap_or_default(),
            "raw": hex, "info": info,
            "tnc2": format!("[{title}{:.3} MHz, {} {} B] {body}", hz / 1e6, f.kind, f.data.len()),
        }));
        while q.1.len() > 200 {
            q.1.pop_front();
        }
    }
}

pub fn status(i: &Inner) -> Value {
    let on = lock(&i.cfg).whole_band;
    let g = lock(&i.whole);
    let v = |f: fn(&Stats) -> &AtomicU64| g.as_ref().map_or(0, |w| f(&w.stats).load(Ordering::Relaxed));
    json!({ "on": on, "count": v(|s| &s.count), "open": v(|s| &s.open), "load_pct": v(|s| &s.load) as f64 / 10.0, "skipped": v(|s| &s.skipped) })
}

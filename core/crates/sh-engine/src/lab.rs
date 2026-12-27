//! Lab link: the receiver as a measuring instrument on the LAN. Debug mode in the app starts it;
//! a script on a PC (tools/lab/lab.py) drives a signal generator, tells the phone which phase
//! it is in, and reads the measurements back. Off by default; every request needs the PIN the
//! phone shows.
//!
//! HTTP on port 8765 (JSON unless noted):
//!   GET  /                       short help page (no PIN needed)
//!   GET  /status                 the engine status
//!   POST /cmd                    any engine command (the app's JSON API)
//!   GET  /measure?hz=&bw=&secs=  channel at `hz`: peak level, noise floor, SNR, frequency offset
//!   GET  /fm?secs=               the FM discriminator (before the audio filter) as a WAV at the channel rate
//!   GET  /spectrum?secs=         the spectrum the app shows, averaged over `secs`: centre, rate, dB per bin
//!   GET  /cw?secs=               CW decode of the last `secs` of demodulated audio
//!   GET  /iq?secs=               `secs` of IQ as an SDR++ style WAV (binary)
//!   GET  /screenshot             the app's screen as a JPEG (the app grabs its own window)
//!   GET  /audio?secs=            `secs` of demodulated audio, 16-bit mono WAV at 48 kHz
//!   GET  /aprs?since=            APRS frames decoded after frame number `since` (decoder: cmd aprs)
//!   GET  /plugins?since=         decoder-plugin output (text, values, map pins) after number `since`
//!   GET  /sstv                   SSTV decoder state (cmd sstv to switch it on)
//!   GET  /sstv.ppm?current=1     the last SSTV picture (or the one being received) as PPM
//!   GET  /geoscan.ppm            the Geoscan picture being received (or the selected satellite's last one)
//!   POST /phase                  {"phase","step","total","detail"}: shown on the phone's console
//!   POST /log                    {"line"}: a line on the phone's console
//!   GET  /log                    the console lines
//! PIN: `?pin=123456` or the header `X-Lab-Pin`.

use super::*;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

pub const PORT: u16 = 8765;
const LOG_MAX: usize = 200;

/// What the DSP hands the lab link while it is on.
#[derive(Default)]
pub(crate) struct Tap {
    /// (centre Hz, rate, spectrum row dBFS)
    pub rows: VecDeque<(f64, f64, Vec<f32>)>,
    /// demodulated audio, 48 kHz
    pub audio: VecDeque<f32>,
    /// the FM discriminator before the audio filter (rad/sample) and its rate: /fm for data decoders
    pub fm: VecDeque<f32>,
    pub fm_rate: f64,
}

pub(crate) struct Lab {
    pub port: u16,
    pub pin: String,
    pub phase: Value,
    pub log: VecDeque<String>,
    pub client: String,
    pub requests: u64,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

const TAP_ROWS: usize = 30 * 60; // ~60 s of rows at 30 fps
const TAP_AUDIO: usize = 48_000 * 125; // /audio?secs= up to 120 s (a whole SSTV picture)

/// The phone's offset from UTC, seconds (set by the app: `utc_offset`); the lab log shows local time
pub(crate) static UTC_OFFSET_S: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

fn clock() -> String {
    let t = now_unix() as i64 + UTC_OFFSET_S.load(Ordering::Relaxed);
    format!("{:02}:{:02}:{:02}", t.rem_euclid(86_400) / 3600, t.rem_euclid(3600) / 60, t.rem_euclid(60))
}

pub(crate) fn log(i: &Inner, line: impl Into<String>) {
    if let Some(l) = lock(&i.lab).as_mut() {
        l.log.push_back(format!("{} {}", clock(), line.into()));
        while l.log.len() > LOG_MAX {
            l.log.pop_front();
        }
    }
}

/// The address the phone is reached at on the LAN (the interface of the default route; the
/// app also lists every interface itself).
fn lan_ips() -> Vec<String> {
    let mut v = Vec::new();
    for probe in ["192.0.2.1:9", "10.255.255.255:9", "172.31.255.255:9"] {
        if let Ok(s) = std::net::UdpSocket::bind("0.0.0.0:0") {
            if s.connect(probe).is_ok() {
                if let Ok(a) = s.local_addr() {
                    let ip = a.ip().to_string();
                    if !a.ip().is_loopback() && !a.ip().is_unspecified() && !v.contains(&ip) {
                        v.push(ip);
                    }
                }
            }
        }
    }
    v
}

pub(crate) fn valid_pin(p: &str) -> bool {
    (4..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit())
}

/// A new PIN for the running lab link (the setting is saved by the caller)
pub(crate) fn set_pin(i: &Inner, pin: &str) {
    if let Some(l) = lock(&i.lab).as_mut() {
        l.pin = if valid_pin(pin) { pin.to_string() } else { new_pin() };
    }
}

fn new_pin() -> String {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mut x = (n as u64) ^ 0x9E37_79B9_7F4A_7C15;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    format!("{:06}", x % 1_000_000)
}

pub(crate) fn status(i: &Inner) -> Value {
    match lock(&i.lab).as_ref() {
        None => json!({ "on": false }),
        Some(l) => json!({
            "on": true,
            "port": l.port,
            "pin": l.pin,
            "ips": lan_ips(),
            "phase": l.phase,
            "client": l.client,
            "requests": l.requests,
            "log": l.log.iter().rev().take(14).rev().cloned().collect::<Vec<_>>(),
        }),
    }
}

pub(crate) fn start(i: &Arc<Inner>, port: Option<u16>) -> Result<Value, String> {
    if lock(&i.lab).is_some() {
        return Ok(status(i));
    }
    let port = port.unwrap_or(PORT);
    let server = tiny_http::Server::http(("0.0.0.0", port)).map_err(|e| format!("lab link: port {port}: {e}"))?;
    let stop = Arc::new(AtomicBool::new(false));
    let fixed = lock(&i.cfg).lab_pin.trim().to_string();
    let pin = if valid_pin(&fixed) { fixed } else { new_pin() };
    *lock(&i.lab) = Some(Lab {
        port,
        pin: pin.clone(),
        phase: Value::Null,
        log: VecDeque::new(),
        client: String::new(),
        requests: 0,
        stop: stop.clone(),
        thread: None,
    });
    *lock(&i.tap) = Tap::default();
    i.lab_on.store(true, Ordering::SeqCst);
    let ii = i.clone();
    let t = std::thread::Builder::new()
        .name("lab-link".into())
        .spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match server.recv_timeout(Duration::from_millis(200)) {
                    Ok(Some(rq)) => handle(&ii, rq),
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
        })
        .map_err(|e| e.to_string())?;
    if let Some(l) = lock(&i.lab).as_mut() {
        l.thread = Some(t);
    }
    let ips = lan_ips();
    log(i, format!("lab link on, port {port}, PIN {pin}"));
    if ips.is_empty() {
        log(i, "no LAN address yet: connect Wi-Fi or USB Ethernet");
    }
    for ip in &ips {
        log(i, format!("on the PC: python lab.py --phone {ip} --pin {pin}"));
    }
    Ok(status(i))
}

pub(crate) fn stop(i: &Inner) {
    i.lab_on.store(false, Ordering::SeqCst);
    let l = lock(&i.lab).take();
    if let Some(mut l) = l {
        l.stop.store(true, Ordering::SeqCst);
        if let Some(t) = l.thread.take() {
            let _ = t.join();
        }
    }
    *lock(&i.tap) = Tap::default();
}

/// The FM discriminator's samples (NFM / WFM), for /fm.
pub(crate) fn feed_fm(i: &Inner, fm: &[f32], rate: f64) {
    if fm.is_empty() {
        return;
    }
    let mut t = lock(&i.tap);
    if (t.fm_rate - rate).abs() > 0.5 {
        t.fm.clear();
        t.fm_rate = rate;
    }
    t.fm.extend(fm.iter());
    let max = (rate * 65.0) as usize;
    while t.fm.len() > max {
        t.fm.pop_front();
    }
}

/// Called by the DSP thread for every block while the lab link is on.
pub(crate) fn feed(i: &Inner, center: f64, rate: f64, rows: &[Vec<f32>], audio: &[f32]) {
    let mut t = lock(&i.tap);
    for r in rows {
        t.rows.push_back((center, rate, r.clone()));
    }
    while t.rows.len() > TAP_ROWS {
        t.rows.pop_front();
    }
    t.audio.extend(audio.iter());
    while t.audio.len() > TAP_AUDIO {
        t.audio.pop_front();
    }
}

fn query(url: &str) -> std::collections::HashMap<String, String> {
    url.split_once('?')
        .map(|(_, q)| q.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_string(), v.replace("%20", " "))).collect())
        .unwrap_or_default()
}

/// Most bytes in one `/file` answer: a request holds up the ones after it, so big files go in parts
const FILE_PART: u64 = 16 << 20;

/// Folders whose files can be downloaded: the field tests and the app's recordings. Nothing else.
fn file_roots(dir: &std::path::Path) -> Vec<(&'static str, std::path::PathBuf)> {
    vec![("fieldtests", dir.join("fieldtests")), ("recordings", "/storage/emulated/0/Download/SatHunter".into())]
}

/// Files under the roots (up to one folder deep), newest first
fn files(roots: &[(&'static str, std::path::PathBuf)]) -> Vec<Value> {
    let mut v = Vec::new();
    let mut add = |name: String, p: &std::path::Path| {
        if let Ok(m) = p.metadata().map(|m| (m.len(), m.modified().ok())) {
            let t = m.1.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_secs_f64());
            v.push((t, json!({ "path": name, "size": m.0, "mtime": t })));
        }
    };
    let list = |d: &std::path::Path| std::fs::read_dir(d).map(|r| r.flatten().map(|e| e.path()).collect::<Vec<_>>()).unwrap_or_default();
    let base = |p: &std::path::Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    for (root, dir) in roots {
        for p in list(dir) {
            if p.is_dir() {
                for f in list(&p).into_iter().filter(|f| f.is_file()) {
                    add(format!("{root}/{}/{}", base(&p), base(&f)), &f);
                }
            } else {
                add(format!("{root}/{}", base(&p)), &p);
            }
        }
    }
    v.sort_by(|a, b| b.0.total_cmp(&a.0));
    v.into_iter().map(|x| x.1).collect()
}

/// The file a `/files` path names; None for anything outside the roots
fn file_path(roots: &[(&'static str, std::path::PathBuf)], path: &str) -> Option<std::path::PathBuf> {
    let (root, rest) = path.split_once('/')?;
    let base = roots.iter().find(|r| r.0 == root)?.1.canonicalize().ok()?;
    let p = base.join(rest).canonicalize().ok()?;
    (p.starts_with(&base) && p.is_file()).then_some(p)
}

fn file(i: &Inner, rq: tiny_http::Request, path: &str, offset: u64, len: u64) {
    use std::io::{Read, Seek};
    let open = || -> Option<(std::fs::File, u64)> {
        let mut f = std::fs::File::open(file_path(&file_roots(&i.dir), path)?).ok()?;
        let size = f.metadata().ok()?.len();
        f.seek(std::io::SeekFrom::Start(offset.min(size))).ok()?;
        Some((f, size))
    };
    let Some((f, size)) = open() else {
        return reply(rq, 404, &json!({ "ok": false, "error": "no such file (see /files)" }));
    };
    let n = len.min(FILE_PART).min(size.saturating_sub(offset));
    let h = |k: &str, v: String| tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap();
    let heads = vec![h("Content-Type", "application/octet-stream".into()), h("X-File-Size", size.to_string())];
    send(rq, tiny_http::Response::new(200.into(), heads, f.take(n), Some(n as usize), None));
}

/// Large answers being sent now
static SENDING: AtomicUsize = AtomicUsize::new(0);
/// More than this many at once are refused (each may hold a 20 s IQ clip in memory)
const MAX_SENDING: usize = 6;

/// Send a large answer on a thread of its own. Over a bad Wi-Fi link the connection can stand
/// still until TCP gives it up (about 15 minutes): the lab link must go on answering meanwhile
/// (2026-12-27: it did not, and the measurement stood still from 00:27 to 00:42).
fn send<R: std::io::Read + Send + 'static>(rq: tiny_http::Request, r: tiny_http::Response<R>) {
    if SENDING.fetch_add(1, Ordering::SeqCst) >= MAX_SENDING {
        SENDING.fetch_sub(1, Ordering::SeqCst);
        return reply(rq, 503, &json!({ "ok": false, "error": "too many downloads at once" }));
    }
    let t = std::thread::Builder::new().name("lab-send".into()).spawn(move || {
        let _ = rq.respond(r);
        SENDING.fetch_sub(1, Ordering::SeqCst);
    });
    if t.is_err() {
        SENDING.fetch_sub(1, Ordering::SeqCst);
    }
}

fn reply(rq: tiny_http::Request, code: u16, v: &Value) {
    let h = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
    let _ = rq.respond(tiny_http::Response::from_string(v.to_string()).with_status_code(code).with_header(h));
}

const HELP: &str = "<!doctype html><meta charset=utf-8><title>SatHunterSDR lab link</title>\
<body style='font-family:monospace;background:#0a0f16;color:#5ae08c;padding:16px'>\
<h3>SatHunterSDR lab link</h3><p>The phone shows its address and PIN on the lab console.</p>\
<p>On the PC: <b>python tools/lab/lab.py --phone &lt;address&gt; --pin &lt;PIN&gt;</b></p>\
<p>JSON API (PIN as ?pin= or X-Lab-Pin): /status, POST /cmd, /measure?hz=&amp;bw=&amp;secs=, /cw?secs=, /iq?secs=, /audio?secs=, /screenshot, /stats?hours=, POST /phase, POST /log, /log</p></body>";

fn handle(i: &Arc<Inner>, mut rq: tiny_http::Request) {
    let url = rq.url().to_string();
    let path = url.split('?').next().unwrap_or("").to_string();
    let q = query(&url);
    let who = rq.remote_addr().map(|a| a.ip().to_string()).unwrap_or_default();
    if path == "/" {
        let h = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap();
        let _ = rq.respond(tiny_http::Response::from_string(HELP).with_header(h));
        return;
    }
    let pin_hdr = rq.headers().iter().find(|h| h.field.equiv("X-Lab-Pin")).map(|h| h.value.as_str().to_string());
    let pin = lock(&i.lab).as_ref().map(|l| l.pin.clone()).unwrap_or_default();
    if pin.is_empty() || (q.get("pin") != Some(&pin) && pin_hdr.as_deref() != Some(pin.as_str())) {
        log(i, format!("{who}: wrong PIN for {path}"));
        return reply(rq, 403, &json!({ "ok": false, "error": "wrong or missing PIN" }));
    }
    let first = {
        let mut g = lock(&i.lab);
        match g.as_mut() {
            Some(l) => {
                l.requests += 1;
                let f = l.client != who;
                l.client = who.clone();
                f
            }
            None => false,
        }
    };
    if first {
        log(i, format!("PC connected: {who}"));
    }
    let mut body = String::new();
    let _ = rq.as_reader().take(1 << 20).read_to_string(&mut body);
    let num = |k: &str, d: f64| q.get(k).and_then(|v| v.parse::<f64>().ok()).unwrap_or(d);
    let r: Result<Value, String> = match (rq.method().as_str(), path.as_str()) {
        ("GET", "/status") => Ok(super::status(i)),
        ("POST", "/cmd") => match serde_json::from_str::<Cmd>(&body) {
            Ok(Cmd::LabStart { .. }) | Ok(Cmd::LabStop) => Err("not over the lab link".into()),
            Ok(c) => {
                let short: String = body.chars().take(60).collect();
                log(i, format!("cmd {short}"));
                run_cmd(i, c)
            }
            Err(e) => Err(format!("bad command: {e}")),
        },
        ("GET", "/measure") => measure(i, num("hz", f64::NAN), num("bw", 2000.0), num("secs", 2.0).clamp(0.2, 30.0)),
        ("GET", "/spectrum") => spectrum(i, num("secs", 1.0).clamp(0.2, 30.0)),
        ("GET", "/cw") => cw(i, num("secs", 20.0).clamp(2.0, 60.0)),
        ("GET", "/iq") => return iq(i, rq, num("secs", 2.0).clamp(0.1, 30.0)),
        ("GET", "/audio") => return audio(i, rq, num("secs", 2.0).clamp(0.1, 120.0)),
        ("GET", "/fm") => return fm(i, rq, num("secs", 2.0).clamp(0.1, 60.0)),
        ("GET", "/aprs") => Ok(super::aprs_since(i, num("since", 0.0).max(0.0) as u64)),
        ("GET", "/plugins") => Ok(super::plugin_out(i, num("since", 0.0).max(0.0) as u64)),
        ("GET", "/sstv") => Ok(super::sstv_status(i, lock(&i.cfg).sstv)),
        ("GET", "/stats") => Ok(super::sys_stats(i, num("hours", 24.0), num("points", 300.0).max(1.0) as usize)),
        ("GET", "/files") => Ok(json!({ "ok": true, "files": files(&file_roots(&i.dir)) })),
        ("GET", "/file") => return file(i, rq, q.get("path").map(String::as_str).unwrap_or(""), num("offset", 0.0).max(0.0) as u64, num("len", FILE_PART as f64).max(1.0) as u64),
        ("GET", "/screenshot") => {
            // the app grabs its own window (MainActivity, PixelCopy) and writes a JPEG
            let n = i.screenshot_req.fetch_add(1, Ordering::SeqCst) + 1;
            let t0 = std::time::Instant::now();
            while i.screenshot_done.load(Ordering::SeqCst) < n && t0.elapsed() < std::time::Duration::from_secs(6) {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            if i.screenshot_done.load(Ordering::SeqCst) < n {
                return reply(rq, 504, &json!({ "ok": false, "error": "the app did not answer (screen off, or not in front?)" }));
            }
            return match std::fs::read(i.dir.join("lab_screen.jpg")) {
                Ok(b) => {
                    log(i, format!("screenshot {} kB", b.len() / 1024));
                    let h = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"image/jpeg"[..]).unwrap();
                    send(rq, tiny_http::Response::from_data(b).with_header(h));
                }
                Err(e) => reply(rq, 500, &json!({ "ok": false, "error": e.to_string() })),
            };
        }
        ("GET", "/sstv.ppm") => {
            return match super::sstv_image(i, num("current", 0.0) > 0.0) {
                Some((img, _)) => {
                    let mut b = format!("P6\n{} {}\n255\n", img.width, img.height).into_bytes();
                    b.extend_from_slice(&img.rgb);
                    let h = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"image/x-portable-pixmap"[..]).unwrap();
                    send(rq, tiny_http::Response::from_data(b).with_header(h));
                }
                None => reply(rq, 404, &json!({ "ok": false, "error": "no picture yet" })),
            };
        }
        ("GET", "/geoscan.ppm") => {
            return match super::geoscan_image(i) {
                Some((_, d)) => {
                    let mut b = format!("P6\n{} {}\n255\n", sh_dsp::geoscan_pic::W, sh_dsp::geoscan_pic::H).into_bytes();
                    b.extend_from_slice(&d.rgb);
                    let h = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"image/x-portable-pixmap"[..]).unwrap();
                    send(rq, tiny_http::Response::from_data(b).with_header(h));
                }
                None => reply(rq, 404, &json!({ "ok": false, "error": "no picture yet" })),
            };
        }
        ("POST", "/phase") => {
            let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let p = v["phase"].as_str().unwrap_or("").to_string();
            let step = match (v["step"].as_u64(), v["total"].as_u64()) {
                (Some(a), Some(b)) => format!("[{a}/{b}] "),
                _ => String::new(),
            };
            log(i, format!("PHASE {step}{p} {}", v["detail"].as_str().unwrap_or("")));
            if let Some(l) = lock(&i.lab).as_mut() {
                l.phase = v;
            }
            Ok(json!({}))
        }
        ("POST", "/log") => {
            let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            log(i, format!("PC: {}", v["line"].as_str().unwrap_or(&body)));
            Ok(json!({}))
        }
        ("GET", "/log") => Ok(json!({ "log": lock(&i.lab).as_ref().map(|l| l.log.iter().cloned().collect::<Vec<_>>()).unwrap_or_default() })),
        _ => Err(format!("unknown {} {}", rq.method(), path)),
    };
    match r {
        Ok(mut v) => {
            if v.is_object() {
                v["ok"] = json!(true);
            }
            reply(rq, 200, &v)
        }
        Err(e) => {
            log(i, format!("error: {e}"));
            reply(rq, 400, &json!({ "ok": false, "error": e }))
        }
    }
}

/// Average the spectrum over `secs` (fresh rows only) and measure the channel at `hz`.
/// The display spectrum (power average of the rows over `secs`), as the app draws it.
fn spectrum(i: &Inner, secs: f64) -> Result<Value, String> {
    if !i.running.load(Ordering::SeqCst) {
        return Err("the receiver is not running".into());
    }
    lock(&i.tap).rows.clear();
    std::thread::sleep(Duration::from_secs_f64(secs));
    let rows: Vec<(f64, f64, Vec<f32>)> = lock(&i.tap).rows.iter().cloned().collect();
    let Some((c, rate, last)) = rows.last().cloned() else { return Err("no spectrum rows (receiver stalled?)".into()) };
    let n = last.len();
    let same: Vec<&Vec<f32>> = rows.iter().filter(|r| (r.0 - c).abs() < 0.5 && r.1 == rate && r.2.len() == n).map(|r| &r.2).collect();
    let mut avg = vec![0.0f64; n];
    for r in &same {
        for (a, v) in avg.iter_mut().zip(r.iter()) {
            *a += 10f64.powf(*v as f64 / 10.0);
        }
    }
    let db: Vec<f64> = avg.iter().map(|a| ((10.0 * (a / same.len() as f64).max(1e-30).log10()) * 100.0).round() / 100.0).collect();
    Ok(json!({ "center_hz": c, "rate": rate, "bins": n, "rows": same.len(), "db": db }))
}

fn measure(i: &Inner, hz: f64, bw: f64, secs: f64) -> Result<Value, String> {
    if !i.running.load(Ordering::SeqCst) {
        return Err("the receiver is not running".into());
    }
    lock(&i.tap).rows.clear();
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_secs_f64(secs));
    let rows: Vec<(f64, f64, Vec<f32>)> = lock(&i.tap).rows.iter().cloned().collect();
    let Some((c, rate, first)) = rows.last().cloned() else { return Err("no spectrum rows (receiver stalled?)".into()) };
    let n = first.len();
    let same: Vec<&Vec<f32>> = rows.iter().filter(|r| (r.0 - c).abs() < 0.5 && r.1 == rate && r.2.len() == n).map(|r| &r.2).collect();
    let mut avg = vec![0.0f64; n];
    for r in &same {
        for (a, v) in avg.iter_mut().zip(r.iter()) {
            *a += 10f64.powf(*v as f64 / 10.0);
        }
    }
    for a in avg.iter_mut() {
        *a /= same.len() as f64;
    }
    let bin_hz = rate / n as f64;
    let f_of = |k: usize| c + (k as f64 - n as f64 / 2.0) * bin_hz;
    let hz = if hz.is_finite() { hz } else { lock(&i.cfg).vfo_hz };
    // noise: median bin away from the channel, DC and the band edges
    let mut noise: Vec<f64> = (0..n)
        .filter(|&k| (f_of(k) - hz).abs() > bw.max(4.0 * bin_hz) && (k as i64 - n as i64 / 2).abs() > 3 && k > n / 16 && k < n * 15 / 16)
        .map(|k| avg[k])
        .collect();
    noise.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let floor = noise.get(noise.len() / 2).copied().unwrap_or(1e-30).max(1e-30);
    let in_ch: Vec<usize> = (0..n).filter(|&k| (f_of(k) - hz).abs() <= bw / 2.0).collect();
    if in_ch.is_empty() {
        return Err(format!("{hz:.0} Hz is not in the span {:.0}..{:.0}", c - rate / 2.0, c + rate / 2.0));
    }
    let kp = *in_ch.iter().max_by(|a, b| avg[**a].partial_cmp(&avg[**b]).unwrap()).unwrap();
    // parabolic interpolation of the peak frequency
    let frac = if kp > 0 && kp + 1 < n {
        let (a, b, d) = (avg[kp - 1].ln(), avg[kp].ln(), avg[kp + 1].ln());
        let den = a - 2.0 * b + d;
        if den.abs() > 1e-12 { 0.5 * (a - d) / den } else { 0.0 }
    } else {
        0.0
    };
    let peak_hz = f_of(kp) + frac * bin_hz;
    let ch_power: f64 = in_ch.iter().map(|&k| avg[k]).sum();
    let ch_noise = floor * in_ch.len() as f64;
    let db = |x: f64| 10.0 * x.max(1e-30).log10();
    let v = json!({
        "hz": hz,
        "bw": bw,
        "secs": t0.elapsed().as_secs_f64(),
        "rows": same.len(),
        "bin_hz": bin_hz,
        "center_hz": c,
        "rate": rate,
        "peak_dbfs": db(avg[kp]),
        "noise_dbfs_per_bin": db(floor),
        "peak_snr_db": db(avg[kp] / floor),
        "channel_snr_db": db((ch_power - ch_noise).max(1e-30) / ch_noise),
        "peak_hz": peak_hz,
        "offset_hz": peak_hz - hz,
        "offset_ppm": (peak_hz - hz) / hz * 1e6,
        "cn0_dbhz": db(avg[kp] / floor) + 10.0 * (bin_hz * 2.0).log10(), // BH4 window: ~2 bins noise bandwidth
    });
    log(i, format!("measure {:.4} MHz: peak {:+.1} dB over noise, offset {:+.0} Hz", hz / 1e6, db(avg[kp] / floor), peak_hz - hz));
    Ok(v)
}

/// CW decode of the last `secs` of audio.
fn cw(i: &Inner, secs: f64) -> Result<Value, String> {
    let n = (secs * sh_dsp::demod::AUDIO_RATE) as usize;
    let a: Vec<f32> = {
        let t = lock(&i.tap);
        let skip = t.audio.len().saturating_sub(n);
        t.audio.iter().skip(skip).copied().collect()
    };
    if a.len() < 48_000 {
        return Err("less than 1 s of audio yet".into());
    }
    // Look for the tone over the whole CW audio passband (beat note +- bw/2): a fixed 200-3500 Hz
    // band cut the top off filters wider than 3 kHz (lab 2026-11-02, Doppler test)
    let bw = lock(&i.cfg).bw;
    let beat = sh_dsp::demod::cw_beat(bw);
    let band = ((beat - bw / 2.0 - 100.0).max(150.0), (beat + bw / 2.0 + 100.0).max(1500.0));
    let r = sh_dsp::cw::decode(&a, sh_dsp::demod::AUDIO_RATE, band);
    log(i, format!("cw: \"{}\" {:.0} WPM C/N0 {:.0} dB-Hz", r.text, r.wpm, r.cn0_dbhz));
    Ok(json!({
        "text": r.text, "wpm": r.wpm, "snr_db": r.snr_db, "cn0_dbhz": r.cn0_dbhz, "drift_hz_s": r.drift_hz_s,
        "tone_hz": r.tone.first().map(|t| t.1), "secs": a.len() as f64 / sh_dsp::demod::AUDIO_RATE,
    }))
}

/// The last `secs` of the FM discriminator (before the audio filter: what the 9k6 decoder sees),
/// 16-bit mono WAV at the channel rate, full scale = pi rad/sample.
fn fm(i: &Arc<Inner>, rq: tiny_http::Request, secs: f64) {
    lock(&i.tap).fm.clear();
    std::thread::sleep(Duration::from_secs_f64(secs));
    let (a, rate): (Vec<f32>, f64) = {
        let t = lock(&i.tap);
        (t.fm.iter().copied().collect(), t.fm_rate)
    };
    if a.is_empty() {
        return reply(rq, 400, &json!({ "ok": false, "error": "no FM samples (NFM / WFM, receiver running?)" }));
    }
    let rate = rate.round() as u32;
    let data_len = (a.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + a.len() * 2);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for v in &a {
        b.extend_from_slice(&(((v / std::f32::consts::PI).clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    log(i, format!("fm: {:.1} s at {} Hz sent", a.len() as f64 / rate as f64, rate));
    let h = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"audio/wav"[..]).unwrap();
    send(rq, tiny_http::Response::from_data(b).with_header(h));
}

/// `secs` of IQ as a WAV, through the recorder into a scratch file.
/// The last `secs` of demodulated audio (after the filter, demodulator and AGC) as a 16-bit
/// mono WAV at 48 kHz: the PC measures filter shapes and tone pitch from it.
fn audio(i: &Arc<Inner>, rq: tiny_http::Request, secs: f64) {
    lock(&i.tap).audio.clear();
    std::thread::sleep(Duration::from_secs_f64(secs));
    let a: Vec<f32> = lock(&i.tap).audio.iter().copied().collect();
    if a.is_empty() {
        return reply(rq, 400, &json!({ "ok": false, "error": "no audio (receiver stopped?)" }));
    }
    let rate = sh_dsp::demod::AUDIO_RATE as u32;
    let data_len = (a.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + a.len() * 2);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for v in &a {
        b.extend_from_slice(&((v.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    log(i, format!("audio: {:.1} s sent", a.len() as f64 / rate as f64));
    let h = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"audio/wav"[..]).unwrap();
    send(rq, tiny_http::Response::from_data(b).with_header(h));
}

fn iq(i: &Arc<Inner>, rq: tiny_http::Request, secs: f64) {
    if lock(&i.recorder).is_some() {
        return reply(rq, 409, &json!({ "ok": false, "error": "a recording is running on the phone" }));
    }
    let dir = i.dir.join("lab");
    let _ = std::fs::remove_dir_all(&dir);
    let r = record_start(i, Some(dir.display().to_string()), None, Some("lab_iq.wav".into()));
    if let Err(e) = r {
        return reply(rq, 400, &json!({ "ok": false, "error": e }));
    }
    std::thread::sleep(Duration::from_secs_f64(secs));
    let _ = record_stop(i, "lab link");
    match std::fs::read(dir.join("lab_iq.wav")) {
        Ok(b) => {
            log(i, format!("iq: {:.1} s, {} kB sent", secs, b.len() / 1000));
            let h = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"audio/wav"[..]).unwrap();
            send(rq, tiny_http::Response::from_data(b).with_header(h));
        }
        Err(e) => reply(rq, 500, &json!({ "ok": false, "error": e.to_string() })),
    }
}

#[cfg(test)]
mod file_tests {
    use super::*;

    #[test]
    fn only_field_tests_and_recordings_can_be_downloaded() {
        let d = std::env::temp_dir().join(format!("sh_files_{}", std::process::id()));
        std::fs::create_dir_all(d.join("fieldtests/a")).unwrap();
        std::fs::write(d.join("fieldtests/a/channel_1.wav"), b"IQ").unwrap();
        std::fs::write(d.join("config.json"), b"secret").unwrap();
        let roots = vec![("fieldtests", d.join("fieldtests")), ("recordings", d.join("none"))];
        let f = files(&roots);
        assert_eq!(f.len(), 1);
        assert_eq!((f[0]["path"].as_str(), f[0]["size"].as_u64()), (Some("fieldtests/a/channel_1.wav"), Some(2)));
        assert!(file_path(&roots, "fieldtests/a/channel_1.wav").is_some());
        for bad in ["fieldtests/../config.json", "fieldtests/a/../../config.json", "/etc/passwd", "fieldtests//etc/passwd", "config.json", "recordings/x", "fieldtests/a", ""] {
            assert!(file_path(&roots, bad).is_none(), "{bad}");
        }
        std::fs::remove_dir_all(&d).ok();
    }

    /// A client that asks for a large answer and never reads it must not hold up the others
    #[test]
    fn a_stalled_download_does_not_hold_up_the_link() {
        use std::io::Write;
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let at = server.server_addr().to_ip().unwrap();
        std::thread::spawn(move || {
            for rq in server.incoming_requests() {
                if rq.url() == "/big" {
                    send(rq, tiny_http::Response::from_data(vec![0u8; 64 << 20]));
                } else {
                    reply(rq, 200, &json!({ "ok": true }));
                }
            }
        });
        let ask = |path: &str| {
            let mut c = std::net::TcpStream::connect(at).unwrap();
            write!(c, "GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
            c
        };
        let stalled = ask("/big");
        std::thread::sleep(Duration::from_millis(300));
        let mut c = ask("/status");
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut b = [0u8; 12];
        c.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"HTTP/1.1 200");
        drop(stalled);
    }
}

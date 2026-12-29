#!/usr/bin/env python3
"""Unattended satellite reception over the lab link: listens to what is really transmitting.

    python field_smart.py PHONE_IP PIN END(YYYY-MM-DDTHH:MM) OUTDIR

The phone and the antenna are left outside. This program, on a PC in the same network:
1. sweeps 434.8 - 438.5 MHz in two tunings (about 12 s) and looks at the Doppler-corrected frequency of
   every satellite above the horizon; lines that stand still from sweep to sweep are local interference;
2. selects the strongest satellite heard, or, when none is, the most promising one overhead (many
   satellites send only a short burst every 30 - 60 s, which a sweep misses);
3. records IQ clips and looks for a signal in each: stays while there is one, otherwise sweeps again;
4. pins the satellites in PIN_SATS for their whole pass.
AZ=270-90 (environment): the antenna sees only these azimuths (a window); a satellite that is not heard is
tried only there.
Clips without any signal are deleted (not for pinned satellites). Stop it with a file OUTDIR/STOP.
"""
import json, os, re, socket, struct, subprocess, sys, time, urllib.request
from concurrent.futures import ThreadPoolExecutor
import numpy as np

ip, pin, end, out = sys.argv[1:5]
os.makedirs(out, exist_ok=True)
BASE = "http://%s:8765" % ip
STOP = os.path.join(out, "STOP")
T_END = time.mktime(time.strptime(end, "%Y-%m-%dT%H:%M"))
CLIP, MAX_GB = 20, float(os.environ.get("MAX_GB", 60))
CENTRES = (435.85e6, 437.45e6)
seen_app = [None]  # version the phone reported last
asked = [0.0]  # when a satellite data update was last asked for
PIN_SATS = {57188, 61753, 61754}  # Hors 1, 3, 4: their telemetry is being worked out
# decoder to switch on after selecting (Hors 1 is listed at 9k6 first, but was heard at 38k4)
# (Hors 3 and 4: assumed to be the same)
DECODER = {n: {"cmd": "geoscan", "on": True, "baud": 38400} for n in PIN_SATS}
FAMILY = ("GEOSCAN", "INNOSAT", "HORS", "YARILO", "ALFEROV", "HORIZON", "COLIBRI", "STRATOSAT", "TUSUR", "VIZARD", "HADES")
if os.name == "nt":
    import ctypes
    ctypes.windll.kernel32.SetThreadExecutionState(0x80000001)  # no idle sleep while this runs

# field tests recorded on the phone itself (its app's own folder): needs no Wi-Fi
PHONE_DIR = "/data/user/0/io.z2labs.sathunter/files/fieldtests"

AZ = [float(a) for a in os.environ["AZ"].split("-")] if os.environ.get("AZ") else None


def in_view(m):
    """Roughly: a satellite is on the side where it rises until the middle of its pass, then where it sets"""
    r = next((r["pass"] for r in _list[1] if r["norad"] == m["norad"]), None)
    if AZ is None or r is None:
        return True
    az = r["aos_az"] if time.time() < r["tmax"] else r["los_az"]
    a, b = AZ
    return a <= az <= b if a <= b else az >= a or az <= b


saved = 0
seen = 0
light_until = 0.0  # no IQ transfers before this time (weak link)
total, tried, heard = {}, {}, {}
hot_history = []  # per sweep: set of 1.5 kHz cells that were hot


def get(path, timeout=20):
    """One retry: a status or spectrum request may be lost on a busy Wi-Fi"""
    try:
        return fetch(path, timeout)
    except Exception:  # noqa: BLE001
        if path.startswith("/iq"):
            raise
        time.sleep(1)
        return fetch(path, timeout + 15)


def fetch(path, timeout):
    """`timeout` is for the whole answer, not only for each packet (a slow link trickles)"""
    end_t = time.time() + timeout
    out_b = bytearray()
    with urllib.request.urlopen("%s%s%spin=%s" % (BASE, path, "&" if "?" in path else "?", pin), timeout=timeout) as r:
        while True:
            b = r.read(65536)
            if not b:
                return bytes(out_b)
            out_b += b
            if time.time() > end_t:
                raise TimeoutError("slow link: %.1f MB in %d s" % (len(out_b) / 1e6, timeout))


def cmd(**k):
    r = urllib.request.Request("%s/cmd?pin=%s" % (BASE, pin), data=json.dumps(k).encode(), method="POST")
    return json.load(urllib.request.urlopen(r, timeout=25))


def log(s):
    line = time.strftime("%m-%d %H:%M:%S ") + s
    print(line, flush=True)
    open(os.path.join(out, "field_smart.log"), "a", encoding="utf-8").write(line + "\n")


def find_phone():
    """The phone may have moved: to its own hotspot (then it is this PC's gateway) or to another
    router (then it is somewhere in this PC's /24 networks)"""
    global BASE
    ips = [ip]
    try:
        t = subprocess.run(["route", "print", "-4", "0.0.0.0"] if os.name == "nt" else ["ip", "route"], capture_output=True, text=True, errors="replace").stdout
        ips += re.findall(r"0\.0\.0\.0\s+0\.0\.0\.0\s+(\d+\.\d+\.\d+\.\d+)", t) + re.findall(r"default via (\S+)", t)
    except OSError:
        pass
    own = socket.gethostbyname_ex(socket.gethostname())[2]
    if os.name != "nt":  # Debian and Ubuntu give 127.0.1.1 for their own name
        own = re.findall(r"inet (\d+\.\d+\.\d+\.\d+)", subprocess.run(["ip", "-4", "addr"], capture_output=True, text=True).stdout)
    nets = {a.rsplit(".", 1)[0] for a in own if a.startswith(("192.168.", "172."))}

    def is_open(a):
        with socket.socket() as s:
            s.settimeout(1.5)
            return a if s.connect_ex((a, 8765)) == 0 else None

    with ThreadPoolExecutor(64) as ex:
        ips += [a for a in ex.map(is_open, ["%s.%d" % (n, k) for n in sorted(nets) for k in range(1, 255)]) if a]
    for a in dict.fromkeys(ips):
        try:
            urllib.request.urlopen("http://%s:8765/status?pin=%s" % (a, pin), timeout=8).read()
        except Exception:  # noqa: BLE001
            continue
        if BASE != "http://%s:8765" % a:
            BASE = "http://%s:8765" % a
            log("phone found at %s" % a)
        return


def running():
    return time.time() < T_END and not os.path.exists(STOP)


def weight(name, norad):
    w = 1.5 if any(f in name.upper() for f in FAMILY) else 1.0
    return w / (1 + 0.5 * total.get(norad, 0) ** 0.5)


def sweep():
    """[(score, marker, snr dB)] of the satellites heard now, and all markers above the horizon"""
    cmd(cmd="sat_track", on=False)
    cmd(cmd="decimation", factor=1)
    found, up, cells, keep = [], {}, set(), {}
    for c in CENTRES:
        cmd(cmd="center", hz=c)
        time.sleep(1.6)  # retune, and the markers' once-a-second refresh
        hold, f = None, None
        for _ in range(9):
            s = json.loads(get("/spectrum?secs=0.4"))
            if abs(s["center_hz"] - c) > 50e3:
                continue
            p = np.array(s["db"])
            hold = p if hold is None else np.maximum(hold, p)
            f = s["center_hz"] + (np.arange(s["bins"]) - s["bins"] / 2) * s["rate"] / s["bins"]
        if hold is None:
            continue
        w = len(f) // 24
        floor = np.array([np.median(hold[max(0, k - w):k + w]) for k in range(0, len(f), 32)]).repeat(32)[: len(f)]
        snr = hold - floor
        keep["f%d" % len(keep)], keep["p%d" % len(keep)] = f, hold.astype(np.float32)
        cells |= {int(x // 1500) for x in f[snr > 2.5]}
        marks = json.loads(get("/status"))["markers"]
        keep["m%d" % len(keep)] = json.dumps([{k: m[k] for k in ("name", "norad", "freq", "el")} for m in marks if m["el"] >= 5])
        for m in marks:
            if m["el"] < 5 or m["freq"] > 438.05e6 or abs(m["freq"] - c) > 1.05e6 or abs(m["freq"] - c) < 3e3:
                continue
            up.setdefault(m["norad"], m)
            # linear transponders: the whole passband
            lo, hi = (m["low"], m["high"]) if m["high"] > m["low"] > 0 else (m["freq"], m["freq"])
            k = np.where((f > lo - 4500) & (f < hi + 4500))[0]
            still = {x for h in hot_history[-6:] for x in h if sum(x in g or x - 1 in g or x + 1 in g for g in hot_history[-6:]) >= 3}
            k = [i for i in k if not still & {int(f[i] // 1500) - 1, int(f[i] // 1500), int(f[i] // 1500) + 1}]
            if len(k) and snr[k].max() > 3:
                top = snr[k].max()
                wide = sum(snr[i] > max(2.5, top - 8) for i in k) * s["rate"] / s["bins"] > 2200
                # a wide signal belongs to the data transmitter, a line to the CW beacon
                fits = wide != (m["mode"] == "CW")
                found.append((float(top), dict(m, fits=fits)))
    hot_history.append(cells)
    np.savez_compressed(os.path.join(out, "sweep_%s.npz" % time.strftime("%m%d-%H%M%S")), t=time.time(), **keep)
    found = [(s * weight(m["name"], m["norad"]) * (0.3 if time.time() - tried.get(m["norad"], 0) < 240 else 1), m, s) for s, m in found]
    found.sort(key=lambda x: (-round(x[0], 3), not x[1]["fits"]))
    cmd(cmd="decimation", factor=8)
    return found, list(up.values())


def signal_in(data):
    """(burst dB, line dB) of the strongest signal within +-12 kHz of the tracked frequency"""
    n = struct.unpack("<I", data[40:44])[0]
    fs = struct.unpack("<I", data[24:28])[0]
    tail = data[44 + n:]
    m = json.loads(tail[tail.index(b"{"):tail.rindex(b"}") + 1])
    x = np.frombuffer(data, "<i2", n // 2, 44).astype(np.float32)
    z = x[0::2] + 1j * x[1::2]
    if len(m.get("retunes") or []) > 1:
        z = z[int((m["retunes"][-1]["t_s"] + 0.5) * fs):]
    c = (m.get("retunes") or [{"center_hz": m["center_hz"]}])[-1]["center_hz"]
    T = max(len(z) / fs, 1e-3)
    t = np.arange(len(z), dtype=np.float64) / fs
    f0, f1 = m["vfo_hz"] - c, m.get("vfo_hz_at_end", m["vfo_hz"]) - c
    if abs(f1 - f0) > 3000:
        f0 = f1
    z = z * np.exp(-2j * np.pi * (f0 * t + (f1 - f0) * t * t / (2 * T))).astype(np.complex64)
    N = 1024
    k = len(z) // N
    if k < 100:
        return 0.0, 0.0
    P = np.abs(np.fft.fftshift(np.fft.fft(z[: k * N].reshape(k, N) * np.hanning(N).astype(np.float32), axis=1), axes=1)) ** 2
    f = (np.arange(N) - N / 2) * fs / N
    near, far = np.abs(f) < 12e3, (np.abs(f) > 15e3) & (np.abs(f) < 60e3)
    b = k // 15
    B = P[: b * 15].reshape(b, 15, N).mean(1)
    noise = np.median(B[:, far], axis=1) + 1e-9
    band = np.stack([B[:, (f > c0 - 4e3) & (f < c0 + 4e3)].mean(1) for c0 in (-8e3, -4e3, 0, 4e3, 8e3)], 1) / noise[:, None]
    ref = np.median(B[:, far].mean(1) / noise)
    A = P.mean(0)
    return float(10 * np.log10(band.max() / ref)), float(10 * np.log10(A[near].max() / np.median(A[far])))


def listen(m, until, pinned, why):
    """Record and decode one satellite; returns when it goes quiet or sets"""
    global seen
    name = m["name"].replace(" ", "_").replace("/", "_")
    sel = {"cmd": "sat_select", "norad": m["norad"]}
    if m.get("tx"):
        sel["tx"] = m["tx"]
    cmd(**sel)
    if m["norad"] in DECODER:
        time.sleep(1.5)
        cmd(**DECODER[m["norad"]])
    time.sleep(2.5)  # the source restarts after the sweep
    seen = json.loads(get("/aprs?since=0")).get("count", 0)
    log("%s selected (%s), el %.0f, until %s" % (m["name"], why, m.get("el", 0), time.strftime("%H:%M:%S", time.localtime(until))))
    local = pinned or (why.startswith("heard") and time.time() < light_until)
    if local:
        try:
            a = cmd(cmd="field_start", dir=PHONE_DIR)
            if not a.get("ok"):  # one left running when the link broke
                cmd(cmd="field_stop")
                a = cmd(cmd="field_start", dir=PHONE_DIR)
            log("  recording on the phone: %s" % json.dumps(a)[:200])
        except Exception as e:  # noqa: BLE001
            local = False
            log("  no recording on the phone: %r" % e)
    try:
        follow(m, until, pinned, name)
    finally:
        for _ in range(4 if local else 0):
            try:
                log("  phone recording ended: %s" % json.dumps(cmd(cmd="field_stop"))[:200])
                break
            except Exception as e:  # noqa: BLE001
                log("  field_stop: %r" % e)
                time.sleep(5)
    tried[m["norad"]] = time.time()


def follow(m, until, pinned, name):
    """The receiving part of listen()"""
    global saved, seen, light_until
    quiet, shot = 0, 0
    while running() and time.time() < until:
        d, burst, line = None, 0.0, 0.0
        if time.time() > light_until:
            t = time.time()
            try:
                d = get("/iq?secs=%d" % CLIP, CLIP + 40)
                burst, line = signal_in(d)
                if time.time() - t > CLIP + 35:
                    raise TimeoutError("slow link")
            except Exception as e:  # noqa: BLE001
                # weak Wi-Fi: no IQ for a while, the phone goes on decoding by itself
                light_until = time.time() + 300
                log("  no IQ for 5 min: %r" % e)
        else:
            time.sleep(CLIP)
        try:
            st = json.loads(get("/status"))
            new = json.loads(get("/aprs?since=%d" % seen)).get("frames", [])
        except Exception as e:  # noqa: BLE001
            # stay on the satellite: the phone goes on by itself
            log("  no status: %r" % e)
            quiet += 0.4
            if not pinned and quiet >= 3:
                break
            time.sleep(5)
            find_phone()
            continue
        for f in new:
            seen = max(seen, f.get("n", seen))
            log("  FRAME %s %s>%s raw %s" % (f.get("modem"), f.get("src"), f.get("dst"), f.get("raw") or f.get("tnc2")))
        total[m["norad"]] = total.get(m["norad"], 0) + len(new)
        on = burst > 1.8 or line > 4.0 or bool(new)
        if on:
            heard[m["name"]] = max(heard.get(m["name"], 0), round(max(burst, line), 1))
        quiet = 0 if on else quiet + (1 if d is not None else 0.4)
        if st.get("app") != seen_app[0]:
            seen_app[0] = st.get("app")
            log("app: %s" % seen_app[0])
        s = st.get("sat_data") or {}
        if (s.get("age_hours") or 0) > 30 and time.time() - asked[0] > 3600:
            asked[0] = time.time()
            log("  SATELLITE DATA %.0f h OLD, asking for an update (%s)" % (s["age_hours"], s.get("status") or "no error"))
            try:
                cmd(cmd="sat_update")
            except Exception as e:  # noqa: BLE001
                log("  sat_update: %r" % e)
        b = st.get("battery") or {}
        l = st.get("load") or {}
        load = " | cpu %s%% dsp %s%% seq %s%% %s ms, %s skipped, mem %s MB, %s free" % tuple(l.get(k) for k in ("cpu_pct", "dsp_pct", "seq_pct", "seq_ms", "seq_skipped", "mem_mb", "mem_free_mb")) if "cpu_pct" in l else ""
        n = (st.get("device") or {}).get("net") or {}
        if n.get("wifi"):
            load += " | wifi ch %s %s dBm, %s/%s Mbit/s, loss %s%%" % tuple(n.get(k) for k in ("channel", "rssi_dbm", "link_down_mbps", "link_up_mbps", "loss_pct"))
        for x in st.get("issues") or []:
            load += " | ISSUE %s" % x.get("text")
        log("%s %s burst %.1f line %.1f dB | vfo %.4f %s | batt %s%% %s V %s C%s" % (
            m["name"], "SIGNAL" if on else "quiet" if d is not None else "no IQ", burst, line, st["vfo_hz"] / 1e6, st["mode"], b.get("pct"), b.get("volts"), b.get("temp_c"), " charging" if b.get("charging") else "") + load)
        if d is not None and (on or pinned) and saved < MAX_GB * 1e9:
            open(os.path.join(out, "%s_%s.wav" % (name, time.strftime("%m%d-%H%M%S", time.localtime(time.time() - CLIP)))), "wb").write(d)
            saved += len(d)
        if on and time.time() - shot > 180:
            shot = time.time()
            try:
                open(os.path.join(out, "%s_%s.jpg" % (name, time.strftime("%m%d-%H%M%S"))), "wb").write(get("/screenshot", 25))
            except Exception as e:  # noqa: BLE001
                log("  screenshot: %s" % e)
        if not pinned and quiet >= 3:
            break
        if not pinned and pinned_now()[0]:
            break


_list = [0, []]


def pinned_now():
    """(satellite of PIN_SATS that is up now, its LOS)"""
    if time.time() - _list[0] > 600:
        _list[1] = cmd(cmd="sat_list")["rows"]
        _list[0] = time.time()
    for r in _list[1]:
        p = r["pass"]
        if r["norad"] in PIN_SATS and p["aos"] - 5 < time.time() < p["los"] - 20 and p["max_el"] > 5:
            return r, p["los"]
    return None, 0


log("start, until %s" % end)
while running():
    try:
        r, los = pinned_now()
        if r:
            listen({"name": r["name"], "norad": r["norad"]}, los, True, "pinned")
            _list[0] = 0
            continue
        found, up = sweep()
        log("sweep: %d satellites up, heard: %s" % (len(up), ", ".join("%s %s %.1f dB" % (m["name"], m["mode"], s) for _, m, s in found[:6]) or "none"))
        if found:
            m, why = found[0][1], "heard %.1f dB" % found[0][2]
        else:
            up = [m for m in up if time.time() - tried.get(m["norad"], 0) > 420 and m["el"] > 12 and in_view(m)]
            if not up:
                time.sleep(20)
                continue
            m, why = max(up, key=lambda m: weight(m["name"], m["norad"]) * min(m["el"], 60)), "overhead"
        listen(m, m["los"] - 10 if m["los"] else time.time() + 600, False, why)
    except Exception as e:  # noqa: BLE001
        log("  error: %r" % e)
        time.sleep(5)
        find_phone()
log("END heard: %s" % json.dumps(heard))
log("END frames by NORAD id: %s" % json.dumps({k: v for k, v in total.items() if v}))

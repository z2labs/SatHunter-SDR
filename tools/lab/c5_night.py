#!/usr/bin/env python3
"""Overnight characterization of an ESP32-C5 (narrow I/Q, two-bank firmware) on the phone, conducted.

    python tools/lab/c5_night.py --phone 192.168.1.237 --pin 1027 --atten 60 --until 07:00

Chain: HackRF (hackrf_server.py running) -> attenuators (--atten) -> C5 u.FL. Levels are at the C5
input from the HackRF's nominal output (P0 -48 dBm at txvga 0; not calibrated at 2.4/5.8 GHz, and
the HackRF's output falls with frequency, so 5 GHz levels read high). Results go to
~/measurements/<date_time>_c5-night/results.json, one key per part, written after every point.

Parts (each guarded: a failure is logged and the night goes on):
  ppm       crystal error at 2440.3 MHz, then the app's ppm set to it and the residual checked
  gain      tone and floor against the gain index at 2440.3 and 5800 MHz
  linearity tone level sweep at gain 72 and 40 (floor, MDS, compression)
  range     tuning range: tone SNR across 2.0-3.0 GHz and 4.0-6.0 GHz (where the C5 is usable)
  passband  flatness, image and aliasing over the channel at 250 / 125 / 62.5 kS/s
  spurs     generator off: peaks across the 2.4 GHz band and a few 5 GHz centres
  wifi      burst statistics at 2412 / 2440 / 2462 MHz with the antenna off (board pickup?)
  sens      CW + 9600 G3RUH decode against level at 2440.3, 2405 and 5800 MHz
  soak      until --until: every 10 min floor, tone (ppm drift, SNR), drops, a 9k6 burst, Wi-Fi bursts
"""
import argparse, io, json, os, sys, time, traceback, wave
import numpy as np
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lab import Phone, cw_keying  # noqa: E402
from hackrf_gen import HackRfGen  # noqa: E402
from rx_extra import g3ruh_waveform  # noqa: E402

ap = argparse.ArgumentParser()
ap.add_argument("--phone", required=True); ap.add_argument("--pin", required=True)
ap.add_argument("--atten", type=float, default=60.0)
ap.add_argument("--until", default="07:00", help="local time the soak stops")
ap.add_argument("--parts", default="ppm,gain,linearity,range,passband,spurs,wifi,sens,soak")
ap.add_argument("--gain", type=float, default=72)
ap.add_argument("--ppm0", type=float, default=11.2, help="starting guess of the board's crystal error")
ap.add_argument("--board", default="c5", choices=["c5", "hackrf"], help="frequency plan: ESP32-C5 or HackRF One receiver")
ap.add_argument("--f0", type=float, help="main test frequency (Hz), overrides the board plan")
ap.add_argument("--soak-tone", type=float, help="soak tone level (dBm)")
ap.add_argument("--soak-decode", type=float, help="soak CW/9k6 decode level (dBm)")
ap.add_argument("--cal", help="HackRF generator calibration JSON (P0 per frequency); default nominal -48 dBm")
a = ap.parse_args()

out = os.path.join(os.path.expanduser("~"), "measurements", time.strftime("%Y-%m-%d_%H%M") + "_c5-night")
os.makedirs(out, exist_ok=True)
# HackRF #1's reference error from its BB60C calibration, nominal output level (no cal above 438 MHz)
cal = os.path.join(out, "hackrf_cal_used.json")
if a.cal:
    c0 = json.load(open(a.cal))
    # outside the calibrated points the level is nominal (-48 dBm at txvga 0), not the edge value
    p0 = dict(c0.get("p0", {}))
    lo, hi = min(float(k) for k in p0), max(float(k) for k in p0)
    p0[str(int(lo * 0.9))] = -48.0
    p0[str(int(hi * 1.1))] = -48.0
    p0["6000000000"] = -48.0
    p0["1000000"] = -48.0
    json.dump({**c0, "p0": p0, "note_c5_night": f"calibrated {lo / 1e6:.1f}-{hi / 1e6:.1f} MHz, nominal -48 dBm elsewhere"}, open(cal, "w"))
else:
    json.dump({"method": "nominal P0 -48 dBm (no calibration at 2.4/5.8 GHz)", "p0": {}, "ppm": -0.8}, open(cal, "w"))
HR = a.board == "hackrf"
# Frequency plan per board
PLAN = {
    "c5": {"f0": 2440.3e6, "f_hi": 5800.3e6, "gains": range(0, 83, 4), "lin_gains": (a.gain, 40), "rates": (250e3, 125e3, 62.5e3),
           "sens": ((2440.3e6, range(-90, -141, -4)), (2405.3e6, range(-94, -137, -6)), (5800.3e6, range(-90, -141, -6))),
           "spurs": [x * 1e6 for x in range(2400, 2501, 5)] + [5180e6, 5500e6, 5800e6, 5900e6],
           "wifi": (2412e6, 2437e6, 2440.3e6, 2462e6, 2484e6)},
    "hackrf": {"f0": 436.1e6, "f_hi": 2440.3e6, "gains": range(0, 117, 4), "lin_gains": (a.gain, 40), "rates": (2e6, 8e6),
               "sens": ((436.1e6, range(-100, -151, -4)), (145.9e6, range(-100, -151, -6)), (2440.3e6, range(-100, -151, -6))),
               "spurs": [x * 1e6 for x in (100, 144, 145, 146, 200, 400, 433, 435, 436, 437, 438, 450, 900, 1000, 1575, 2400, 2440, 2480, 5800)],
               "wifi": ()},
}[a.board]
ph = Phone(a.phone, a.pin); a_atten = a.atten; gen = HackRfGen(a.atten, cal=cal)
R = {"atten": a.atten, "gain": a.gain, "started": time.strftime("%Y-%m-%d %H:%M:%S"),
     "note": "conducted, HackRF nominal levels at the C5 input (2.4 GHz about right, 5 GHz reads high)"}
LOG = open(os.path.join(out, "night.log"), "a", buffering=1)
F0 = a.f0 or PLAN["f0"]
EPPM = a.ppm0  # the C5's crystal error against the HackRF; the generator is offset by it (app ppm stays 0)


def g(hz):
    return hz * (1 - eppm(hz) * 1e-6)


# Per-frequency error: a HackRF receiver's tuning error is not one ppm figure (2026-12-24: -7.9 ppm
# at 436 MHz, +2 ppm at 2440 MHz), so each band keeps its own lock
EPPMS = {}


def eppm(hz):
    if not EPPMS:
        return EPPM
    k = min(EPPMS, key=lambda f: abs(f - hz))
    return EPPMS[k] if abs(k - hz) < 0.05 * hz else EPPM


def gen_alive():
    """The HackRF server can stop transmitting (written_s frozen, underruns rising: 2026-12-21
    23:02 and 2026-12-22 22:31). Check it and restart the server (Windows scheduled task
    HackRFServer) if it is stuck."""
    global gen
    try:
        a = gen._cmd(cmd="status")["written_s"]; time.sleep(1.2); b = gen._cmd(cmd="status")["written_s"]
        if b > a:
            return True
    except BaseException as e:
        log(f"HackRF server status failed: {e!r}")
    log("HackRF server stuck: restarting it")
    R.setdefault("hackrf_restarts", []).append(time.strftime("%H:%M:%S"))
    try:
        gen._cmd(cmd="quit")
    except BaseException:
        pass
    try:
        gen.close()
    except BaseException:
        pass
    time.sleep(4)
    import subprocess
    subprocess.run(["schtasks", "/run", "/tn", "HackRFServer"], capture_output=True)
    time.sleep(14)
    gen = HackRfGen(a_atten, cal=cal)
    return False


def lock(hz, dbm=-90):
    """Re-measure the C5's error on a strong tone at `hz` and offset the generator by it. The error
    drifts (warm-up) and differs a little per band (2.4 GHz +11.2 ppm, 5 GHz about +12.5 ppm on
    2026-12-21), more than a 2 kHz measurement window allows."""
    global EPPM
    gen_alive()
    EPPM = eppm(hz)
    ph.cmd(cmd="tune", hz=hz); time.sleep(2.0)
    for _ in range(2):
        gen.cw(g(hz), dbm); time.sleep(1.6)
        m = ph.measure(hz, bw=150e3, secs=2)
        if m["peak_snr_db"] < 15:
            log(f"lock {hz / 1e6:.1f}: weak ({m['peak_snr_db']:.1f} dB), error kept at {EPPM:+.3f} ppm"); break
        new = EPPM + m["offset_hz"] / hz * 1e6
        if abs(new - EPPM) > 2.5 and any(abs(f - hz) < 0.05 * hz for f in EPPMS):
            # more than 2.5 ppm in one step: a spur, not our tone (2026-12-22 22:31, generator dead)
            log(f"lock {hz / 1e6:.1f}: jump to {new:+.3f} ppm rejected (spur?)"); break
        EPPM = new
    EPPMS[hz] = EPPM
    R.setdefault("locks", []).append({"t": time.strftime("%H:%M:%S"), "mhz": hz / 1e6, "ppm": round(EPPM, 3)})
    log(f"lock {hz / 1e6:.1f} MHz: C5 error {EPPM:+.3f} ppm")


def log(s):
    line = time.strftime("%H:%M:%S ") + s
    print(line, flush=True); LOG.write(line + "\n")


def save():
    json.dump(R, open(os.path.join(out, "results.json"), "w"), indent=1)


def guard(name, fn):
    log(f"== {name}")
    try:
        fn()
    except BaseException as e:  # Phone/HackRfGen raise SystemExit on errors
        if isinstance(e, KeyboardInterrupt):
            raise
        R.setdefault("errors", []).append({"part": name, "t": time.strftime("%H:%M:%S"), "error": repr(e),
                                           "tb": traceback.format_exc()[-800:]})
        log(f"{name} FAILED: {e!r}")
        time.sleep(5)
    save()


def tone(hz, dbm, settle=1.6):
    try:
        gen.cw(g(hz), dbm)
    except SystemExit as e:
        return str(e)
    time.sleep(settle)
    return None


def meas(hz, bw=2000, secs=2):
    m = ph.measure(hz, bw=bw, secs=secs)
    return {k: (round(v, 2) if isinstance(v, float) else v) for k, v in m.items()
            if k in ("peak_dbfs", "noise_dbfs_per_bin", "peak_snr_db", "cn0_dbhz", "offset_hz", "offset_ppm", "center_hz", "rate")}


def setup(hz=F0, rate=None, gain=None):
    rate = rate or PLAN["rates"][0]
    ph.cmd(cmd="rate", hz=rate); ph.cmd(cmd="gain", db=a.gain if gain is None else gain)
    ph.cmd(cmd="mode", mode="CW", bw=500.0); ph.cmd(cmd="tune", hz=hz); time.sleep(2.5)


def status():
    st = ph.status()
    return {k: st.get(k) for k in ("dropped", "rate", "gain", "ppm", "center_hz", "running", "source_status")}


# ------------------------------------------------------------------------------------------------
def p_ppm():
    # app ppm 0 (this app build may not pass it to the board), the generator follows the C5 instead
    global EPPM
    ph.cmd(cmd="ppm", ppm=0.0); setup()
    rows = []
    for hz in (F0, PLAN["f_hi"]):
        ph.cmd(cmd="tune", hz=hz); time.sleep(2.5)
        tone(hz, -90); m = meas(hz, bw=150e3); rows.append({"hz": hz, **m})
        log(f"{hz / 1e6:.1f} MHz raw offset {m['offset_hz']:+.0f} Hz ({m['offset_ppm']:+.2f} ppm), SNR {m['peak_snr_db']} dB")
    EPPM = rows[0]["offset_ppm"]; R["ppm"] = {"raw": rows, "used_ppm": EPPM}
    ph.cmd(cmd="tune", hz=F0); time.sleep(2.5); tone(F0, -90); r = meas(F0, bw=4000)
    R["ppm"]["residual"] = r; log(f"generator offset by {EPPM:+.2f} ppm: residual {r['offset_hz']:+.0f} Hz")
    gen.off()


def p_gain():
    R["gain_sweep"] = {}
    for hz in (F0, PLAN["f_hi"]):
        rows = []; R["gain_sweep"][str(int(hz))] = rows
        setup(hz); lock(hz)
        for gi in PLAN["gains"]:
            ph.cmd(cmd="gain", db=gi); gen.off(); time.sleep(1.6)
            fl = meas(hz)
            err = tone(hz, -90)
            m = meas(hz) if not err else {"error": err}
            rows.append({"gain": gi, "floor_dbfs_bin": fl["noise_dbfs_per_bin"], "tone": m}); save()
            log(f"{hz / 1e6:.1f} MHz gain {gi:2d}: floor {fl['noise_dbfs_per_bin']:6.1f} dBFS/bin, tone {m.get('peak_dbfs', 0):6.1f} dBFS, SNR {m.get('peak_snr_db', 0):5.1f}")
    gen.off()


def p_linearity():
    R["linearity"] = {}
    for gg in PLAN["lin_gains"]:
        rows = []; R["linearity"][str(int(gg))] = rows
        setup(gain=gg); lock(F0, -80 if gg < 60 else -90)
        for lv in range(-135, -14, 5):
            err = tone(F0, lv)
            if err:
                rows.append({"level": lv, "error": err}); continue
            m = meas(F0); rows.append({"level": lv, **m}); save()
            log(f"gain {gg:.0f} {lv:5d} dBm: {m['peak_dbfs']:6.1f} dBFS, SNR {m['peak_snr_db']:5.1f}, C/N0 {m['cn0_dbhz']:5.1f}")
    gen.off()


def p_range():
    rows = []; R["range"] = rows
    fl = [x * 1e6 for x in (1, 3, 10, 30, 50, 100, 145, 200, 300, 436, 500, 700, 900, 1000, 1200, 1500, 1800, 2000, 2200, 2440, 2600, 3000, 3500,
                            4000, 4500, 5000, 5500, 5800, 6000)] if HR else list(np.arange(2000e6, 2300e6, 50e6)) + list(np.arange(2300e6, 2610e6, 10e6)) + list(np.arange(2650e6, 3001e6, 50e6)) \
        + list(np.arange(4000e6, 4800e6, 100e6)) + list(np.arange(4800e6, 6001e6, 25e6))
    setup()
    for hz in fl:
        hz = float(hz) + 300e3
        try:
            ph.cmd(cmd="tune", hz=hz); time.sleep(2.0)
        except SystemExit as e:
            rows.append({"mhz": hz / 1e6, "error": str(e)}); log(f"{hz / 1e6:.1f}: tune refused"); continue
        gen.off(); time.sleep(1.4); f = meas(hz)
        err = tone(hz, -100)
        m = meas(hz, bw=20000) if not err else {"error": err}
        st = status()
        rows.append({"mhz": hz / 1e6, "floor_dbfs_bin": f["noise_dbfs_per_bin"], "tone": m, "center_hz": st.get("center_hz")}); save()
        log(f"{hz / 1e6:8.1f} MHz: floor {f['noise_dbfs_per_bin']:6.1f}, tone -100 dBm SNR {m.get('peak_snr_db', 0):5.1f} dB, off {m.get('offset_hz', 0):+6.0f} Hz, centre {st.get('center_hz')}")
    gen.off()


def p_passband():
    R["passband"] = {}
    for rate in PLAN["rates"]:
        rows = []; R["passband"][str(int(rate))] = rows
        setup(rate=rate); lock(F0); ph.cmd(cmd="tune", hz=F0); time.sleep(2)
        c = ph.status().get("center_hz") or F0
        # keep the hardware put: tones are measured by absolute frequency within the span
        step = rate / 50
        for k in range(-37, 38):
            off = k * step  # +-0.74 x rate: beyond Nyquist the tone must not show up (aliasing)
            hz = c + off
            err = tone(hz, -90, settle=1.4)
            if err:
                continue
            sp = ph._req("GET", "/spectrum")
            db = np.array(sp.get("db") or sp.get("bins") or sp.get("power"), dtype=float)
            r = float(sp.get("rate") or rate); cc = float(sp.get("center_hz") or c); n = len(db)
            fb = cc + (np.arange(n) - n / 2) / n * r
            med = float(np.median(db))
            ki = int(np.argmax(db)); top = {"hz_off": round(fb[ki] - cc), "over_floor": round(db[ki] - med, 1)}
            def at(f):
                j = int(round((f - cc) / r * n + n / 2))
                return round(float(db[max(0, j - 2):j + 3].max() - med), 1) if 2 <= j < n - 2 else None
            row = {"off": off, "tone": at(hz), "image": at(2 * cc - hz), "strongest": top}
            rows.append(row)
            log(f"rate {rate / 1e3:5.1f}k off {off / 1e3:+7.2f} kHz: tone {row['tone']}, image {row['image']}, strongest {top}")
        save()
    gen.off(); setup()


def p_spurs():
    rows = []; R["spurs"] = rows
    gen.off()
    centres = PLAN["spurs"]
    setup()
    for c in centres:
        ph.cmd(cmd="tune", hz=float(c)); time.sleep(2.5)
        sp = ph._req("GET", "/spectrum")
        db = np.array(sp.get("db") or sp.get("bins") or sp.get("power"), dtype=float)
        r = float(sp.get("rate") or 250e3); cc = float(sp.get("center_hz") or c); n = len(db)
        med = float(np.median(db)); pk = []
        for i in np.argsort(-db):
            if db[i] < med + 10 or len(pk) >= 8:
                break
            f = (i - n / 2) / n * r
            if all(abs(f - g) > r / 100 for g, _ in pk):
                pk.append((round(f), round(float(db[i] - med), 1)))
        rows.append({"centre_mhz": cc / 1e6, "peaks_hz_db": pk}); save()
        log(f"{cc / 1e6:.1f} MHz spurs (Hz from centre, dB over median): {pk}")


def bursts(hz, secs=3):
    ph.cmd(cmd="tune", hz=hz); time.sleep(2.5)
    w = wave.open(io.BytesIO(ph._req("GET", f"/iq?secs={secs}", timeout=60)))
    fs, sw = w.getframerate(), w.getsampwidth(); raw = w.readframes(w.getnframes())
    x = (np.frombuffer(raw, np.int16).astype(np.float32) if sw == 2 else
         np.frombuffer(raw, np.float32) if sw == 4 else np.frombuffer(raw, np.uint8).astype(np.float32) - 128)
    x = x[0::2] + 1j * x[1::2]; n = fs // 1000; m = len(x) // n
    p = 10 * np.log10(np.mean(np.abs(x[:m * n].reshape(m, n)) ** 2, axis=1) + 1e-12)
    q = np.percentile(p, 10); loud = p > q + 6
    runs, r = [], 0
    for v in loud:
        if v: r += 1
        elif r: runs.append(r); r = 0
    if r: runs.append(r)
    return {"mhz": hz / 1e6, "p99_over_floor_db": round(float(np.percentile(p, 99) - q), 1),
            "max_over_floor_db": round(float(p.max() - q), 1), "loud_pct": round(100 * float(loud.mean()), 2),
            "bursts_per_s": round(len(runs) / (m / 1000), 1), "burst_ms_median": float(np.median(runs)) if runs else 0}


def p_wifi():
    gen.off(); setup(); rows = []; R["wifi"] = rows
    for hz in PLAN["wifi"]:
        b = bursts(hz); rows.append(b); save(); log(f"Wi-Fi bursts {b}")


WPM, TEXT, DEV = 15, "VVV DE HG0LAB TEST", 3000
G3, G3_S = None, None


def decode_row(hz, lv, g3_secs=12):
    global G3, G3_S
    if G3 is None:
        G3, G3_S = g3ruh_waveform(100e3, DEV)
    row = {"level": lv}
    ph.cmd(cmd="mode", mode="CW", bw=500.0)
    err = tone(hz, lv, settle=1.5)
    if err:
        row["error"] = err; return row
    row.update(meas(hz))
    msg_s = len(cw_keying(TEXT, WPM, 100)) / 100
    env = np.array(cw_keying(TEXT, WPM, 100e3)).astype(np.complex64)
    gen.play(g(hz), lv, f"c5n_cw_{WPM}.cf32", env, 100e3); time.sleep(max(8.0, 2.2 * msg_s))
    c = ph.cw(max(8, int(2.2 * msg_s)))
    row["cw_text"] = c["text"]; row["cw_ok"] = TEXT.replace(" ", "") in c["text"].replace(" ", "")
    ph.cmd(cmd="mode", mode="NFM", bw=20000.0); ph.cmd(cmd="fsk9k6", on=True)
    gen.play(g(hz), lv, f"c5n_g3ruh_{DEV}.cf32", G3, 100e3); time.sleep(1.5)
    c0 = ph._req("GET", "/aprs?since=0")["count"]; t0 = time.time(); time.sleep(g3_secs)
    r = ph._req("GET", f"/aprs?since={c0}"); dt = time.time() - t0
    good = [f for f in r["frames"] if "SatHunter 9k6 lab frame" in f.get("info", "")]
    row["g3ruh_frames"] = len(good); row["g3ruh_success"] = round(min(1.0, len(good) / (dt * 10 / G3_S)), 3)
    ph.cmd(cmd="fsk9k6", on=False); ph.cmd(cmd="mode", mode="CW", bw=500.0)
    return row


def p_sens():
    R["sens"] = {}
    for hz, levels in PLAN["sens"]:
        rows = []; R["sens"][str(int(hz))] = rows
        setup(hz)
        for i, lv in enumerate(levels):
            if i % 4 == 0:
                lock(hz); ph.cmd(cmd="mode", mode="CW", bw=500.0)
            row = decode_row(hz, lv); rows.append(row); save()
            log(f"{hz / 1e6:.1f} {lv:5d} dBm: SNR {row.get('peak_snr_db')}, C/N0 {row.get('cn0_dbhz')}, CW {'OK ' if row.get('cw_ok') else 'BAD'}, 9k6 {row.get('g3ruh_success')}")
            if row.get("cn0_dbhz") is not None and row["cn0_dbhz"] < 30 and not row.get("cw_ok"):
                break
    gen.off(); setup()


def p_soak():
    hh, mm = (int(x) for x in a.until.split(":"))
    lt = time.localtime(); end = time.mktime((lt.tm_year, lt.tm_mon, lt.tm_mday, hh, mm, 0, 0, 0, -1))
    if end < time.time():
        end += 86400
    rows = []; R["soak"] = rows; k = 0
    while time.time() < end - 300:
        t0 = time.time(); row = {"t": time.strftime("%Y-%m-%d %H:%M:%S")}
        try:
            setup(); lock(F0); gen.off(); time.sleep(1.4)
            row["floor"] = meas(F0)["noise_dbfs_per_bin"]
            tone(F0, a.soak_tone if a.soak_tone is not None else (-120 if HR else -110)); row["tone"] = meas(F0, bw=4000)
            row["status"] = status()
            if k % 3 == 0:
                d = decode_row(F0, a.soak_decode if a.soak_decode is not None else (-124 if HR else -118), g3_secs=10)
                row["decode"] = {x: d.get(x) for x in ("cn0_dbhz", "cw_ok", "g3ruh_success")}
            if k % 6 == 0 and PLAN["wifi"]:
                gen.off(); row["wifi"] = [bursts(h) for h in (2412e6, 2440.3e6)]
        except BaseException as e:
            if isinstance(e, KeyboardInterrupt):
                raise
            row["error"] = repr(e)
        gen.off(); rows.append(row); save()
        log(f"soak {k}: floor {row.get('floor')}, tone {row.get('tone', {}).get('offset_hz')} Hz SNR {row.get('tone', {}).get('peak_snr_db')}, "
            f"dropped {row.get('status', {}).get('dropped')}, decode {row.get('decode')}, err {row.get('error')}")
        k += 1
        time.sleep(max(5, 600 - (time.time() - t0)))


parts = {"ppm": p_ppm, "gain": p_gain, "linearity": p_linearity, "range": p_range, "passband": p_passband,
         "spurs": p_spurs, "wifi": p_wifi, "sens": p_sens, "soak": p_soak}
log(f"results: {out}; status {status()}")
R["status_start"] = status(); save()
try:
    for p in a.parts.split(","):
        guard(p, parts[p])
finally:
    try:
        R["status_end"] = status()
    except BaseException:
        pass
    R["finished"] = time.strftime("%Y-%m-%d %H:%M:%S"); save(); gen.close(); log("done")

#!/usr/bin/env python3
"""Modulation / decoder check of the app over the lab link, with a HackRF generator (hackrf_server.py).

    python tools/lab/mod_check.py --phone 192.168.1.237 --pin 1027 [--atten 60] [--hz 2440.3e6]

1. auto: for satellites in the app's list, select one downlink per mode class (GFSK / FSK / GMSK
   at various bit rates, AFSK, CW, BPSK ...) and read back what the auto demod set: mode,
   bandwidth, which decoder, its bit rate. No RF.
2. rf: at --hz, generate CW, AFSK 1200 AX.25 and G3RUH FSK at 1000 / 1200 / 2400 / 4800 / 9600 bd
   at two levels and count the decoded lab frames.
3. sat: select TRISAT-R (GFSK 1000 bd, NORAD 53108), put the generator on the frequency the app
   tunes to and count the decoded frames (the whole auto chain end to end).
The previous receiver state (frequency, mode, bandwidth, decoders) is restored at the end.
"""
import argparse, json, math, os, sys, time
import numpy as np
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lab import Phone, cw_keying  # noqa: E402
from hackrf_gen import HackRfGen  # noqa: E402
from aprs_gen import ui_frame, hdlc_nrzi, afsk  # noqa: E402

ap = argparse.ArgumentParser()
ap.add_argument("--phone", required=True); ap.add_argument("--pin", required=True)
ap.add_argument("--atten", type=float, default=60.0)
ap.add_argument("--hz", type=float, default=2440.3e6)
ap.add_argument("--levels", default="-90,-105")
ap.add_argument("--parts", default="auto,rf,sat")
ap.add_argument("--ppm-ref", type=float, help="the receiver's known error (ppm); a lock more than 2.5 ppm off it is a spur (436 MHz: the generator's LO leak, 2026-12-24) and is replaced by it")
a = ap.parse_args()
ph = Phone(a.phone, a.pin)
here = os.path.dirname(os.path.abspath(__file__))
gen = HackRfGen(a.atten, cal=os.path.join(here, "hackrf_cal.json"))
RATE = 100e3
out = {"time": time.strftime("%Y-%m-%d %H:%M:%S"), "auto": [], "rf": [], "sat": None}


def log(s):
    print(f"{time.strftime('%H:%M:%S')} {s}", flush=True)


def frames(text, n=10, size=60):
    return [ui_frame("HG0LAB-3", "CQ", [], (f"{text} {k:02d} " + "x" * size)[:size].encode()) for k in range(n)]


def fsk_wave(baud, dev, text, n=10, gap_s=0.05):
    """G3RUH: HDLC + NRZI, scrambled 1 + x^12 + x^17, raised-cosine NRZ, FM with `dev`."""
    bits = []
    for raw in frames(text, n):
        bits += hdlc_nrzi(raw, 24, 4) + [1] * int(gap_s * baud)
    reg, line = 0, []
    for d in bits:
        s = d ^ ((reg >> 11) & 1) ^ ((reg >> 16) & 1)
        reg = ((reg << 1) | s) & 0x3FFFF
        line.append(s)
    sps = RATE / baud
    n_s = int(np.ceil(len(line) * sps))
    t = np.arange(-4 * sps, 4 * sps + 1) / sps
    beta = 0.5
    den = 1 - (2 * beta * t) ** 2
    h = np.sinc(t) * np.where(np.abs(den) < 1e-6, np.pi / 4, np.cos(np.pi * beta * t) / np.where(np.abs(den) < 1e-6, 1, den))
    imp = np.zeros(n_s)
    idx = ((np.arange(len(line)) + 0.5) * sps).astype(int)
    imp[idx[idx < n_s]] = (2 * np.array(line) - 1)[idx < n_s]
    bb = np.convolve(imp, h, mode="same"); bb /= np.abs(bb).max()
    return np.exp(2j * np.pi * dev * np.cumsum(bb) / RATE).astype(np.complex64), n_s / RATE


def afsk_wave(text, n=6, gap_s=0.3):
    audio = []
    for raw in frames(text, n):
        audio += afsk(hdlc_nrzi(raw, 40, 3), RATE) + [0.0] * int(gap_s * RATE)
    au = np.array(audio)
    return np.exp(2j * np.pi * 3000.0 * np.cumsum(au) / RATE).astype(np.complex64), len(au) / RATE


def lock(hz, dbm=-80.0):
    """The receiver's error at `hz` (two HackRFs' references differ by ~2 ppm, more than a CW
    filter allows): the generator is then put `off` lower, as c5_night does."""
    off = 0.0
    for _ in range(2):
        gen.cw(hz - off, dbm); time.sleep(1.6)
        m = ph.measure(hz, bw=150e3, secs=2)
        if m.get("peak_snr_db", 0) < 15:
            break
        off += m["offset_hz"]
    gen.off()
    if a.ppm_ref is not None and abs(off / hz * 1e6 - a.ppm_ref) > 2.5:
        log(f"lock {hz / 1e6:.4f} MHz: {off / hz * 1e6:+.2f} ppm is a spur, using {a.ppm_ref:+.2f} ppm")
        off = a.ppm_ref * 1e-6 * hz
    log(f"lock {hz / 1e6:.4f} MHz: receiver error {off:+.0f} Hz ({off / hz * 1e6:+.2f} ppm)")
    return off


def count(c0, text):
    r = ph._req("GET", f"/aprs?since={c0}")
    return sum(1 for f in r.get("frames", []) if text in f.get("info", ""))


def aprs_n():
    return ph._req("GET", "/aprs?since=0").get("count", 0)


def decoders(st):
    f = st.get("fsk9k6") or {}
    return {"mode": st.get("mode"), "bw": st.get("bw"), "aprs": (st.get("aprs") or {}).get("on"),
            "fsk": f.get("on"), "fsk_baud": f.get("baud"), "vfo_hz": st.get("vfo_hz")}


st0 = ph.status()
if "baud" not in (st0.get("fsk9k6") or {}):
    raise SystemExit("the app on the phone is older than v0.2.0-beta17-hrf4 (no FSK bit rate in the status)")
saved = decoders(st0)
log(f"before: {saved}")
parts = a.parts.split(",")

try:
    if "auto" in parts:
        rows = ph.cmd(cmd="sat_list").get("rows", [])
        want = {}
        for r in rows[:150]:
            norad = r.get("norad")
            if not norad:
                continue
            ph.cmd(cmd="sat_select", norad=norad)
            det = ph.cmd(cmd="sat_detail")
            for t in det.get("transmitters", det.get("tx", [])):
                m = (t.get("mode") or "").upper(); b = int(t.get("baud") or 0)
                key = f"{m} {b}"
                if key not in want and len(want) < 14:
                    want[key] = (norad, r.get("name"), t.get("uuid"))
            if len(want) >= 14:
                break
        for key, (norad, name, uuid) in sorted(want.items()):
            ph.cmd(cmd="sat_select", norad=norad, tx=uuid); time.sleep(0.4)
            d = decoders(ph.status())
            row = {"downlink": key, "sat": name, **d}
            out["auto"].append(row)
            log(f"auto {key:22s} {name or norad!s:16.16s} -> {d['mode']} {d['bw']:.0f} Hz, APRS {d['aprs']}, FSK {d['fsk']} {d['fsk_baud']}")
        ph.cmd(cmd="sat_track", on=False)

    if "rf" in parts:
        ph.cmd(cmd="sat_track", on=False)
        ph.cmd(cmd="tune", hz=a.hz)
        ph.cmd(cmd="aprs", on=False); ph.cmd(cmd="fsk9k6", on=False)
        OFF = lock(a.hz); out["lock_hz"] = OFF
        tests = [("CW", None)] + [("AFSK", 1200)] + [("FSK", b) for b in (1000, 1200, 2400, 4800, 9600)]
        for lv in [float(x) for x in a.levels.split(",")]:
            for kind, baud in tests:
                row = {"kind": kind, "baud": baud, "level": lv}
                if kind == "CW":
                    text = "VVV DE HG0LAB TEST"
                    ph.cmd(cmd="mode", mode="CW", bw=500.0)
                    env = np.array(cw_keying(text, 15, RATE)).astype(np.complex64)
                    gen.play(a.hz - OFF, lv, "mc_cw15.cf32", env, RATE)
                    # /cw decodes the audio of the LAST `secs`: let two messages play first
                    secs = max(8, int(2.2 * len(env) / RATE) + 1)
                    time.sleep(secs)
                    c = ph.cw(secs)
                    row.update(ok=text.replace(" ", "") in c.get("text", "").replace(" ", ""), text=c.get("text", "")[-60:])
                    log(f"rf {lv:5.0f} dBm CW: {'OK' if row['ok'] else 'BAD'} '{row['text']}'")
                else:
                    tag = f"SH {kind} {baud} lab frame"
                    if kind == "AFSK":
                        ph.cmd(cmd="mode", mode="NFM", bw=16000.0); ph.cmd(cmd="aprs", on=True)
                        iq, secs = afsk_wave(tag)
                    else:
                        ph.cmd(cmd="mode", mode="NFM", bw=max(12500.0, 2.0 * baud + 6000.0))
                        ph.cmd(cmd="fsk9k6", on=True, baud=float(baud))
                        iq, secs = fsk_wave(baud, max(600.0, 0.3125 * baud), tag)
                    n_per = 6 if kind == "AFSK" else 10
                    gen.play(a.hz - OFF, lv, f"mc_{kind}_{baud}.cf32", iq, RATE); time.sleep(1.0)
                    c0 = aprs_n(); t0 = time.time(); time.sleep(max(10.0, 3 * secs))
                    got = count(c0, tag); dt = time.time() - t0
                    exp = dt / secs * n_per
                    row.update(frames=got, expected=round(exp, 1), success=round(min(1.0, got / exp), 3))
                    log(f"rf {lv:5.0f} dBm {kind} {baud}: {got} frames of ~{exp:.0f} ({row['success']:.0%})")
                    ph.cmd(cmd="aprs", on=False); ph.cmd(cmd="fsk9k6", on=False)
                gen.off()
                out["rf"].append(row)

    if "sat" in parts:
        ph.cmd(cmd="sat_select", norad=53108)
        det = ph.cmd(cmd="sat_detail")
        tx = next((t for t in det.get("transmitters", det.get("tx", [])) if "FSK" in (t.get("mode") or "").upper() and (t.get("baud") or 0) == 1000), None)
        if tx:
            ph.cmd(cmd="sat_select", norad=53108, tx=tx["uuid"]); time.sleep(1.5)
            d = decoders(ph.status())
            off = lock(d["vfo_hz"])
            ph.cmd(cmd="sat_select", norad=53108, tx=tx["uuid"]); time.sleep(1.5)
            d = decoders(ph.status())
            tag = "SH TRISAT lab frame"
            iq, secs = fsk_wave(1000, 600.0, tag)
            gen.play(d["vfo_hz"] - off, -80.0, "mc_trisat.cf32", iq, RATE); time.sleep(1.0)
            c0 = aprs_n(); t0 = time.time(); time.sleep(max(12.0, 3 * secs))
            got = count(c0, tag); exp = (time.time() - t0) / secs * 10
            out["sat"] = {**d, "tx": tx.get("description"), "frames": got, "expected": round(exp, 1)}
            log(f"sat TRISAT-R {tx.get('description')}: app set {d}; {got} frames of ~{exp:.0f} at -80 dBm")
        else:
            log("sat: TRISAT-R 1000 bd downlink not in the list")
        gen.off()
finally:
    try:
        gen.off()
        ph.cmd(cmd="sat_track", on=False)
        ph.cmd(cmd="tune", hz=saved["vfo_hz"])
        ph.cmd(cmd="mode", mode=saved["mode"], bw=saved["bw"])
        ph.cmd(cmd="aprs", on=bool(saved["aprs"]))
        ph.cmd(cmd="fsk9k6", on=bool(saved["fsk"]), baud=float(saved["fsk_baud"] or 9600))
    except Exception as e:  # noqa: BLE001
        log(f"restore failed: {e}")
    p = os.path.join(os.path.expanduser("~"), f"mod_check_{time.strftime('%Y%m%d_%H%M')}.json")
    json.dump(out, open(p, "w"), indent=1)
    log(f"saved {p}")

#!/usr/bin/env python3
"""Quick check of a new app build with an ESP board on the phone (HackRF server running).

    python tools/lab/esp_smoke.py 192.168.1.237 1027 [--atten 60] [--hz 2440.3e6]

Checks: stream runs with no drops; the app's ppm setting moves the board (residual near 0 after
setting it); a tone at -94 dBm; CW and 9600 bd G3RUH decode at -94 dBm; all three sample rates.
"""
import argparse, os, sys, time
import numpy as np
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lab import Phone, cw_keying  # noqa: E402
from hackrf_gen import HackRfGen  # noqa: E402
from rx_extra import g3ruh_waveform  # noqa: E402

ap = argparse.ArgumentParser()
ap.add_argument("phone"); ap.add_argument("pin")
ap.add_argument("--atten", type=float, default=60.0); ap.add_argument("--hz", type=float, default=2440.3e6)
a = ap.parse_args()
ph = Phone(a.phone, a.pin); gen = HackRfGen(a.atten, cal="-"); F = a.hz
ok = []


def check(name, cond, detail):
    ok.append(cond); print(f"{'PASS' if cond else 'FAIL'}  {name}: {detail}", flush=True)


st = ph.status()
print("source:", st.get("source_status"), "| gain", st.get("gain"), "| ppm", st.get("ppm"))
ph.cmd(cmd="rate", hz=250e3); ph.cmd(cmd="mode", mode="CW", bw=500.0); ph.cmd(cmd="tune", hz=F)
# raw error with the app's ppm at 0
ph.cmd(cmd="ppm", ppm=0.0); time.sleep(3)
gen.cw(F, -90); time.sleep(2)
m = ph.measure(F, bw=150e3, secs=2); raw = m["offset_ppm"]
print(f"raw board error {m['offset_hz']:+.0f} Hz ({raw:+.2f} ppm), SNR {m['peak_snr_db']:.1f} dB")
# the app corrects it: ppm = minus the apparent offset (positive = crystal runs fast)
ph.cmd(cmd="ppm", ppm=round(-raw, 2)); time.sleep(3)
r = ph.measure(F, bw=20e3, secs=2)
check("ppm reaches the board", abs(r["offset_hz"]) < 400, f"set {-raw:+.2f} ppm, residual {r['offset_hz']:+.0f} Hz")
for rate in (250e3, 125e3, 62.5e3):
    ph.cmd(cmd="rate", hz=rate); ph.cmd(cmd="tune", hz=F); time.sleep(3)
    m = ph.measure(F, bw=rate / 20, secs=2)
    check(f"tone at {rate / 1e3:g} kS/s", m["peak_snr_db"] > 30 and abs(m["offset_hz"]) < 400, f"SNR {m['peak_snr_db']:.1f} dB, offset {m['offset_hz']:+.0f} Hz")
ph.cmd(cmd="rate", hz=250e3); ph.cmd(cmd="tune", hz=F); time.sleep(3)
gen.cw(F, -94); time.sleep(2); m = ph.measure(F, secs=2)
print(f"-94 dBm: C/N0 {m['cn0_dbhz']:.1f} dB-Hz")
text, wpm = "VVV DE HG0LAB TEST", 15
env = np.array(cw_keying(text, wpm, 100e3)).astype(np.complex64)
gen.play(F, -94, f"smoke_cw_{wpm}.cf32", env, 100e3)
secs = int(2.2 * len(cw_keying(text, wpm, 100)) / 100) + 1; time.sleep(secs)
c = ph.cw(secs)
check("CW decode at -94 dBm", text.replace(" ", "") in c["text"].replace(" ", ""), repr(c["text"]))
g3, g3s = g3ruh_waveform(100e3, 3000)
ph.cmd(cmd="mode", mode="NFM", bw=20000.0); ph.cmd(cmd="fsk9k6", on=True)
gen.play(F, -94, "smoke_g3ruh.cf32", g3, 100e3); time.sleep(1.5)
c0 = ph._req("GET", "/aprs?since=0")["count"]; t0 = time.time(); time.sleep(12)
fr = ph._req("GET", f"/aprs?since={c0}")["frames"]; dt = time.time() - t0
good = sum(1 for f in fr if "SatHunter 9k6 lab frame" in f.get("info", ""))
rate_ok = good / (dt * 10 / g3s)
check("9k6 decode at -94 dBm", rate_ok > 0.7, f"{good} frames ({100 * min(1, rate_ok):.0f} %)")
ph.cmd(cmd="fsk9k6", on=False); ph.cmd(cmd="mode", mode="CW", bw=500.0); gen.off()
st = ph.status()
check("no dropped samples", (st.get("dropped") or 0) == 0, f"dropped {st.get('dropped')}, running {st.get('running')}")
print(f"\n{sum(ok)}/{len(ok)} passed; the app's ppm is left at {-raw:+.2f}")

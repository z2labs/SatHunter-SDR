#!/usr/bin/env python3
"""ESP32-C6 + phone sensitivity over the air with the HackRF (hackrf_server.py running).

    python tools/lab/c6_sens.py --phone 192.168.1.212 --pin 1027 --freq 2440.3e6

Levels are the HackRF's nominal output (P0 -48 dBm at txvga 0, not calibrated at 2.4 GHz) and the
path is over the air: read them as relative. Each step: CW SNR and C/N0 in the phone's channel,
CW decode, then 9600 bd G3RUH AX.25 frames (NFM 20 kHz, 3 kHz deviation) decoded per second.
The C6's crystal error is measured first and the generator is offset so the signal lands where
the phone tunes. Results: measurements/<date_time>_c6-sens/results.json
"""
import argparse, json, os, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lab import Phone, cw_keying  # noqa: E402
from hackrf_gen import HackRfGen  # noqa: E402
from rx_extra import g3ruh_waveform  # noqa: E402

ap = argparse.ArgumentParser()
ap.add_argument("--phone", required=True); ap.add_argument("--pin", required=True)
ap.add_argument("--freq", type=float, default=2440.3e6)
ap.add_argument("--gain", type=float, default=50)
ap.add_argument("--levels", default="-40,-50,-60,-65,-70,-75,-80,-85,-90,-95,-100")
ap.add_argument("--text", default="VVV DE HG0LAB TEST"); ap.add_argument("--wpm", type=float, default=15)
ap.add_argument("--g3ruh-secs", type=float, default=12); ap.add_argument("--dev", type=float, default=3000)
a = ap.parse_args()
root = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
out = os.path.join(os.path.expanduser("~"), "measurements", time.strftime("%Y-%m-%d_%H%M") + "_c6-sens")
os.makedirs(out, exist_ok=True)
ph = Phone(a.phone, a.pin); gen = HackRfGen(0.0, cal="-")
res = {"freq": a.freq, "gain": a.gain, "note": "over the air, HackRF nominal levels (relative)", "rows": []}
def save(): json.dump(res, open(os.path.join(out, "results.json"), "w"), indent=1)
try:
    ph.cmd(cmd="gain", db=a.gain); ph.cmd(cmd="mode", mode="CW", bw=500.0); ph.cmd(cmd="tune", hz=a.freq); time.sleep(2)
    gen.cw(a.freq, -50); time.sleep(2)
    m = ph.measure(a.freq, bw=120e3, secs=2)
    err = m["offset_hz"]; res["c6_offset_hz"] = err; print(f"C6 offset {err:+.0f} Hz ({err / a.freq * 1e6:+.1f} ppm), peak SNR {m['peak_snr_db']:.1f} dB", flush=True)
    f_gen = a.freq - err
    gen.off(); time.sleep(1.5)
    m0 = ph.measure(a.freq, bw=2000, secs=3); res["floor"] = m0; print(f"floor: noise {m0['noise_dbfs_per_bin']:.1f} dBFS/bin", flush=True)
    iq, loop_s = g3ruh_waveform(100e3, a.dev); per_s = 10 / loop_s
    cw_iq = None
    for lv in [float(x) for x in a.levels.split(",")]:
        row = {"level_dbm": lv}
        ph.cmd(cmd="mode", mode="CW", bw=500.0); gen.cw(f_gen, lv); time.sleep(1.5)
        m = ph.measure(a.freq, bw=2000, secs=3)
        row.update({k: m.get(k) for k in ("peak_snr_db", "cn0_dbhz", "offset_hz", "peak_dbfs")})
        msg_s = len(cw_keying(a.text, a.wpm, 100)) / 100
        import numpy as np
        env = np.array(cw_keying(a.text, a.wpm, 100e3)).astype(np.complex64)
        gen.play(f_gen, lv, f"c6sens_cw_{int(a.wpm)}.cf32", env, 100e3); time.sleep(max(8.0, 2.2 * msg_s))
        c = ph.cw(max(8, int(2.2 * msg_s)))
        row["cw_text"] = c["text"]; row["cw_ok"] = a.text.replace(" ", "") in c["text"].replace(" ", "")
        ph.cmd(cmd="mode", mode="NFM", bw=20000.0); ph.cmd(cmd="fsk9k6", on=True)
        gen.play(f_gen, lv, f"c6sens_g3ruh_{int(a.dev)}.cf32", iq, 100e3); time.sleep(1.5)
        c0 = ph._req("GET", "/aprs?since=0")["count"]; t0 = time.time(); time.sleep(a.g3ruh_secs)
        r = ph._req("GET", f"/aprs?since={c0}"); dt = time.time() - t0
        good = [f for f in r["frames"] if "SatHunter 9k6 lab frame" in f.get("info", "")]
        row["g3ruh_frames"] = len(good); row["g3ruh_success"] = min(1.0, len(good) / (dt * per_s))
        res["rows"].append(row); save()
        print(f"{lv:6.1f} dBm: CW SNR {row['peak_snr_db']:5.1f} dB, C/N0 {row['cn0_dbhz']:5.1f} dB-Hz, decode {'OK ' if row['cw_ok'] else 'BAD'} "
              f"\"{c['text'][:30]}\"; 9k6 {len(good)} frames ({100 * row['g3ruh_success']:.0f} %)", flush=True)
    gen.off()
finally:
    gen.close(); res["finished"] = time.strftime("%H:%M:%S"); save(); print("results:", out, flush=True)

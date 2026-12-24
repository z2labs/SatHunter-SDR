#!/usr/bin/env python3
"""Quick check of a HackRF receiver on the phone: tone level and floor against gain.

    python tools/lab/hackrf_rx_check.py 192.168.1.237 1027 [MHz] [atten]
"""
import os, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lab import Phone  # noqa: E402
from hackrf_gen import HackRfGen  # noqa: E402

ph = Phone(sys.argv[1], sys.argv[2])
F = float(sys.argv[3]) * 1e6 if len(sys.argv) > 3 else 436.1e6
atten = float(sys.argv[4]) if len(sys.argv) > 4 else 60.0
gen = HackRfGen(atten, cal=os.path.join(os.path.dirname(os.path.abspath(__file__)), "hackrf_cal.json"))
ph.cmd(cmd="bias_tee", on=False)
ph.cmd(cmd="rate", hz=2e6); ph.cmd(cmd="mode", mode="CW", bw=500.0); ph.cmd(cmd="tune", hz=F)
for g in (40, 72, 96):
    ph.cmd(cmd="gain", db=g); time.sleep(2)
    for lv in (None, -60, -80):
        if lv is None:
            gen.off()
        else:
            gen.cw(F, lv)
        time.sleep(2)
        m = ph.measure(F, bw=400e3, secs=2)
        sp = ph._req("GET", "/spectrum")
        print(f"gain {g:3d} tone {lv}: " + str({k: round(v, 1) for k, v in m.items() if k in ("peak_dbfs", "noise_dbfs_per_bin", "peak_snr_db", "offset_hz")})
              + f" | spectrum {sp.get('rate')} @ {sp.get('center_hz')}", flush=True)
print(ph.status().get("source_status"))
gen.off()

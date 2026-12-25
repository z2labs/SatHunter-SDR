#!/usr/bin/env python3
"""CW decode against the span (decimation) on the phone: is the CW chain fine at a high input rate?

    python tools/lab/cw_decim_check.py 192.168.1.237 1027 MHz level_dBm [atten] [ppm]
"""
import os, sys, time
import numpy as np
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lab import Phone, cw_keying  # noqa: E402
from hackrf_gen import HackRfGen  # noqa: E402

ph = Phone(sys.argv[1], sys.argv[2]); F = float(sys.argv[3]) * 1e6; lv = float(sys.argv[4])
atten = float(sys.argv[5]) if len(sys.argv) > 5 else 60.0
ppm = float(sys.argv[6]) if len(sys.argv) > 6 else 0.0
gen = HackRfGen(atten, cal="-")
text, wpm = "VVV DE HG0LAB TEST", 15
env = np.array(cw_keying(text, wpm, 100e3)).astype(np.complex64)
secs = int(2.2 * len(cw_keying(text, wpm, 100)) / 100) + 1
ph.cmd(cmd="mode", mode="CW", bw=500.0); ph.cmd(cmd="tune", hz=F)
for d in (1, 2, 4, 8):
    ph.cmd(cmd="decimation", factor=d); time.sleep(2.5)
    gen.cw(F * (1 - ppm * 1e-6), lv); time.sleep(1.6)
    m = ph.measure(F, bw=3000, secs=2)
    gen.play(F * (1 - ppm * 1e-6), lv, f"cwchk_{wpm}.cf32", env, 100e3); time.sleep(secs)
    c = ph.cw(secs)
    st = ph.status()
    print(f"decimation {d}: span {st.get('rate', 0) / d / 1e3:.0f} kHz, tone offset {m['offset_hz']:+.0f} Hz, C/N0 {m.get('cn0_dbhz', 0):.1f}, "
          f"CW {c.get('wpm')} wpm {c['text'][:60]!r}, dropped {st.get('dropped')}", flush=True)
gen.off(); ph.cmd(cmd="decimation", factor=1)

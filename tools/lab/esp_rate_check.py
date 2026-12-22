#!/usr/bin/env python3
"""Frequency axis check per sample rate: HackRF tones at known offsets, where the phone sees them.

    python tools/lab/esp_rate_check.py 192.168.1.237 1027 [ppm] [rates]

ppm: the board's crystal error against the HackRF (the generator is offset by it).
"""
import sys, time, os
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lab import Phone  # noqa: E402
from hackrf_gen import HackRfGen  # noqa: E402

ip, pin = sys.argv[1], sys.argv[2]
E = float(sys.argv[3]) if len(sys.argv) > 3 else 0.0
rates = [float(r) for r in (sys.argv[4] if len(sys.argv) > 4 else "250000,125000,62500").split(",")]
ph = Phone(ip, pin); gen = HackRfGen(60, cal="-")
F = 2440.3e6
ph.cmd(cmd="gain", db=72); ph.cmd(cmd="mode", mode="CW", bw=500.0)
for rate in rates:
    ph.cmd(cmd="rate", hz=rate); ph.cmd(cmd="tune", hz=F); time.sleep(3)
    st = ph.status()
    print(f"rate {rate:.0f}: center {st.get('center_hz')} spectrum {st.get('spectrum_center_hz')} {st.get('spectrum_rate')}", flush=True)
    c = st.get("spectrum_center_hz") or st.get("center_hz")
    for frac in (-0.4, -0.3, -0.15, 0.05, 0.15, 0.3, 0.4):
        off = round(frac * rate); hz = c + off
        gen.cw(hz * (1 - E * 1e-6), -90); time.sleep(2)
        m = ph.measure(hz, bw=rate / 20, secs=2)
        print(f"  centre {off:+7d} Hz: seen {m['offset_hz']:+8.1f} Hz from it, SNR {m['peak_snr_db']:.1f}, centre {m['center_hz']}", flush=True)
gen.off(); ph.cmd(cmd="rate", hz=250000.0)

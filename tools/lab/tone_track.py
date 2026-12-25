#!/usr/bin/env python3
"""Record I/Q from the phone with a steady tone on and track the tone's frequency and level over
time (is the receiver's LO stable?).

    python tools/lab/tone_track.py 192.168.1.237 1027 MHz level_dBm [atten] [ppm] [decimation]
"""
import io, os, sys, time, wave
import numpy as np
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lab import Phone  # noqa: E402
from hackrf_gen import HackRfGen  # noqa: E402

ph = Phone(sys.argv[1], sys.argv[2]); F = float(sys.argv[3]) * 1e6; lv = float(sys.argv[4])
atten = float(sys.argv[5]) if len(sys.argv) > 5 else 60.0
ppm = float(sys.argv[6]) if len(sys.argv) > 6 else 0.0
dec = int(sys.argv[7]) if len(sys.argv) > 7 else 8
gen = HackRfGen(atten, cal="-")
ph.cmd(cmd="mode", mode="CW", bw=500.0); ph.cmd(cmd="tune", hz=F); ph.cmd(cmd="decimation", factor=dec); time.sleep(2.5)
gen.cw(F * (1 - ppm * 1e-6), lv); time.sleep(1.6)
st = ph.status(); c = st.get("center_hz")
w = wave.open(io.BytesIO(ph._req("GET", "/iq?secs=3", timeout=60)))
fs, sw = w.getframerate(), w.getsampwidth(); raw = w.readframes(w.getnframes())
x = (np.frombuffer(raw, np.int16).astype(np.float32) if sw == 2 else np.frombuffer(raw, np.float32) if sw == 4
     else np.frombuffer(raw, np.uint8).astype(np.float32) - 128)
x = x[0::2] + 1j * x[1::2]
print(f"I/Q {len(x)} samples at {fs} S/s, centre {c}, tone expected at {F - c:+.0f} Hz")
n = 1 << int(np.log2(fs * 0.05))
for k in range(0, min(len(x) // n, 40)):
    seg = x[k * n:(k + 1) * n] * np.hanning(n)
    s = np.abs(np.fft.fftshift(np.fft.fft(seg, 4 * n))) ** 2
    f = (np.argmax(s) - 2 * n) * fs / (4 * n)
    print(f"{k * n / fs * 1000:6.0f} ms: peak {f:+9.1f} Hz, {10 * np.log10(s.max() / np.median(s)):5.1f} dB over median")
gen.off(); ph.cmd(cmd="decimation", factor=1)

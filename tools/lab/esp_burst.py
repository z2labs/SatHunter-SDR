#!/usr/bin/env python3
"""Bursty interference check on the phone's ESP I/Q, generator silent.

    python tools/lab/esp_burst.py 192.168.1.237 1027 2440.3e6,2412e6,2462e6,2484e6,5800e6

Per frequency: 3 s of I/Q from the lab link, power in 1 ms slices. Reports the quiet floor (10th
percentile), how often and how far the slices rise above it, typical burst length, and whether
the loud slices are wideband (Wi-Fi like) or a narrow carrier.
"""
import io, json, socket, sys, time, urllib.request, wave
import numpy as np

ip, pin, freqs = sys.argv[1], sys.argv[2], [float(f) for f in sys.argv[3].split(",")]
base = f"http://{ip}:8765"

def req(path, data=None, binary=False, timeout=40):
    url = f"{base}{path}{'&' if '?' in path else '?'}pin={pin}"
    r = urllib.request.Request(url, data=json.dumps(data).encode() if data else None,
                               headers={"Content-Type": "application/json"} if data else {})
    with urllib.request.urlopen(r, timeout=timeout) as f:
        b = f.read()
    return b if binary else json.loads(b)

try:
    s = socket.create_connection(("127.0.0.1", 5125), 5); sf = s.makefile("rw")
    sf.write(json.dumps({"cmd": "silence"}) + "\n"); sf.flush(); sf.readline()
except OSError:
    print("(no HackRF server, generator state unknown)")

out = []
for f in freqs:
    req("/cmd", {"cmd": "tune", "hz": f}); time.sleep(2.5)
    st = req("/status"); rate = float(st.get("rate", 250e3))
    w = wave.open(io.BytesIO(req("/iq?secs=3", binary=True, timeout=60)))
    nch, sw, fs = w.getnchannels(), w.getsampwidth(), w.getframerate()
    raw = w.readframes(w.getnframes())
    x = (np.frombuffer(raw, np.int16).astype(np.float32) if sw == 2 else
         np.frombuffer(raw, np.float32) if sw == 4 else (np.frombuffer(raw, np.uint8).astype(np.float32) - 128))
    x = x[0::2] + 1j * x[1::2]
    n = int(fs / 1000); m = len(x) // n
    p = 10 * np.log10(np.mean(np.abs(x[:m * n].reshape(m, n)) ** 2, axis=1) + 1e-12)
    q = np.percentile(p, 10)
    loud = p > q + 6
    runs, r = [], 0
    for v in loud:
        if v: r += 1
        elif r: runs.append(r); r = 0
    if r: runs.append(r)
    # spectral flatness of the loud vs quiet slices: Wi-Fi fills the whole passband
    def flat(sel):
        if sel.sum() == 0: return None
        seg = x[:m * n].reshape(m, n)[sel]
        sp = np.mean(np.abs(np.fft.fft(seg * np.hanning(n), axis=1)) ** 2, axis=0) + 1e-12
        return float(10 * np.log10(np.exp(np.mean(np.log(sp))) / np.mean(sp)))
    row = {"freq_mhz": f / 1e6, "fs": fs, "gain": st.get("gain"), "floor_db": round(float(q), 1),
           "p99_over_floor_db": round(float(np.percentile(p, 99) - q), 1),
           "max_over_floor_db": round(float(p.max() - q), 1),
           "loud_pct": round(100 * float(loud.mean()), 1), "bursts_per_s": round(len(runs) / (m / 1000), 1),
           "burst_ms_median": float(np.median(runs)) if runs else 0,
           "flatness_loud_db": flat(loud), "flatness_quiet_db": flat(~loud)}
    out.append(row); print(json.dumps(row), flush=True)

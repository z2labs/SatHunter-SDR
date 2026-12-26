#!/usr/bin/env python3
"""Band waterfall from field_smart.py's sweeps, with the satellites overhead at their Doppler-corrected
frequency.    python plot_sweeps.py OUTDIR picture.png [LAST_N]"""
import glob, json, sys, time
import numpy as np
import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt

files = sorted(glob.glob(sys.argv[1] + "/sweep_*.npz"))[-int(sys.argv[3]) if len(sys.argv) > 3 else 0:]
lo, hi, bin_hz = 434.8e6, 438.5e6, 2400.0
edges = np.arange(lo, hi + bin_hz, bin_hz)
rows, times, marks = [], [], []
for fn in files:
    z = np.load(fn)
    row = np.full(len(edges) - 1, np.nan)
    ms = {}
    for k in z.files:
        if k[0] == "f" and k[1:].isdigit():
            f, p = z[k], z["p%d" % (int(k[1:]) + 1)]
            ok = np.abs(f - f.mean()) < 1.08e6
            f, p = f[ok], p[ok]
            w = 170
            floor = np.interp(np.arange(len(p)), np.arange(0, len(p), 32), [np.median(p[max(0, i - w):i + w]) for i in range(0, len(p), 32)])
            c = np.digitize(f, edges) - 1
            for i, v in zip(c, p - floor):
                if 0 <= i < len(row) and not row[i] >= v:
                    row[i] = v
        elif k[0] == "m" and k[1:].isdigit():
            for m in json.loads(str(z[k])):
                ms[(m["name"], round(m["freq"]))] = m
    rows.append(row), times.append(float(z["t"])), marks.append(ms)
R = np.array(rows)
fig, (a, b) = plt.subplots(2, 1, figsize=(14, 10), dpi=110, height_ratios=(1, 2), sharex=True)
x = (edges[:-1] + bin_hz / 2) / 1e6
a.plot(x, np.nanmax(R, 0), color="#2a6fbb", lw=0.7)
a.set_ylabel("strongest seen, dB over noise"), a.set_ylim(-2, 45), a.grid(alpha=0.25)
last, used = marks[-1], []
for (name, fr), m in sorted(last.items(), key=lambda q: q[1]["freq"]):
    y = 40
    while any(abs(fr - u) < 0.24e6 and y == v for u, v in used) and y > 12:
        y -= 3.2
    used.append((fr, y))
    a.axvline(fr / 1e6, color="#d0702b", lw=0.6, alpha=0.6)
    a.text(fr / 1e6 + 0.004, y, "%s %.0f°" % (name, m["el"]), fontsize=7.5, color="#7a3d10")
b.imshow(R, aspect="auto", cmap="magma", vmin=0.5, vmax=8, extent=[lo / 1e6, hi / 1e6, len(R), 0], interpolation="nearest")
step = max(1, len(R) // 14)
b.set_yticks(np.arange(0, len(R), step) + 0.5, [time.strftime("%H:%M", time.localtime(t)) for t in times[::step]])
b.set_xlabel("MHz"), b.set_ylabel("sweep (local time)")
a.set_title("SatHunterSDR band sweeps %s - %s (max hold, 2 x 3.6 s per sweep)" % (time.strftime("%Y-%m-%d %H:%M", time.localtime(times[0])), time.strftime("%H:%M", time.localtime(times[-1]))), loc="left", fontsize=11)
fig.tight_layout(), fig.savefig(sys.argv[2])
print(len(R), "sweeps")

#!/usr/bin/env python3
"""Turn the IQ clips of one satellite pass into something to publish.

    python tools/lab/pass_archive.py CLIP_DIR SATELLITE OUT_DIR [--rate 50000]

Reads CLIP_DIR/SATELLITE_*.wav (clips saved over the lab link, 2 x int16, JSON after the data) and
writes to OUT_DIR:
  <date>_<satellite>.wav   whole pass, downlink at 0 Hz (Doppler taken out along the VFO the app
                           tracked), decimated, gaps between the clips filled with zeros
  <date>_<satellite>.png   waterfall of the pass
  <date>_<satellite>.json  what is in the files

The repository is public: the exact station position in the app's metadata is NOT copied, only the
4-character locator (about 100 km).
"""
import argparse, glob, json, os, struct, time
import numpy as np
from scipy import signal

SCALE = 4.0  # +12 dB: the wanted signal is weak, the strong neighbours are filtered off


def read(p):
    b = open(p, "rb").read()
    n = struct.unpack("<I", b[40:44])[0]
    fs = struct.unpack("<I", b[24:28])[0]
    tail = b[44 + n:]
    meta = json.loads(tail[tail.index(b"{"):tail.rindex(b"}") + 1])
    x = np.frombuffer(b, "<i2", n // 2, 44).astype(np.float32) / 32768
    return fs, x[0::2] + 1j * x[1::2], meta


def locator4(lat, lon):
    a, o = lat + 90, lon + 180
    return chr(65 + int(o // 20)) + chr(65 + int(a // 10)) + str(int(o % 20 // 2)) + str(int(a % 10))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("clips"), ap.add_argument("sat"), ap.add_argument("out")
    ap.add_argument("--rate", type=int, default=50000)
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)
    parts, meta0, clips = [], None, []
    for p in sorted(glob.glob(os.path.join(a.clips, a.sat + "_*.wav"))):
        if os.path.getsize(p) < 100000:
            continue
        fs, z, m = read(p)
        t = np.arange(len(z)) / fs
        f0, f1 = m["vfo_hz"] - m["center_hz"], m["vfo_hz_at_end"] - m["center_hz"]
        T = len(z) / fs
        z = z * np.exp(-2j * np.pi * (f0 * t + (f1 - f0) * t * t / (2 * T)))
        # Started before the receiver had moved to this satellite: blank it up to the last retune
        rt = m.get("retunes") or []
        if len(rt) > 1:
            z = z * np.exp(-2j * np.pi * (rt[0]["center_hz"] - rt[-1]["center_hz"]) * t)
            z[: int(min(rt[-1]["t_s"] + 0.5, T) * fs)] = 0
        y = signal.resample_poly(z, a.rate, fs)
        parts.append((m["start_unix"], y))
        clips.append({"file": os.path.basename(p), "t_s": m["start_unix"], "secs": round(T, 2), "vfo_hz": round(m["vfo_hz"])})
        meta0 = meta0 or m
    t0 = parts[0][0]
    total = np.zeros(int((parts[-1][0] - t0) * a.rate) + len(parts[-1][1]) + 1, np.complex64)
    for s, y in parts:
        k = int((s - t0) * a.rate)
        total[k:k + len(y)] = y
    for c in clips:
        c["t_s"] = round(c["t_s"] - t0, 2)
    peak = float(max(np.abs(total.real).max(), np.abs(total.imag).max()))
    g = min(SCALE, 0.98 / peak)
    name = time.strftime("%Y-%m-%d_%H%M", time.gmtime(t0)) + "_" + a.sat
    iq = np.empty(2 * len(total), "<i2")
    iq[0::2], iq[1::2] = np.round(total.real * g * 32767), np.round(total.imag * g * 32767)
    d = iq.tobytes()
    with open(os.path.join(a.out, name + ".wav"), "wb") as w:
        w.write(b"RIFF" + struct.pack("<I", 36 + len(d)) + b"WAVEfmt " + struct.pack("<IHHIIHH", 16, 1, 2, a.rate, a.rate * 4, 4, 16) + b"data" + struct.pack("<I", len(d)) + d)
    st = meta0["station"]
    info = {
        "satellite": meta0["satellite"], "transmitter": meta0["transmitter"], "start_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(t0)),
        "seconds": round(len(total) / a.rate, 1), "recorded_seconds": round(sum(c["secs"] for c in clips), 1),
        "rate": a.rate, "format": "WAV, I left, Q right, int16", "gain_applied_db": round(20 * np.log10(g), 2),
        "doppler": "removed (0 Hz = the frequency the app tracked)", "receiver": "%s, gain %.1f dB, bias tee %s" % (meta0["source"], meta0["gain_db"], "on" if meta0["bias_tee"] else "off"),
        "app": meta0["app"], "locator": locator4(st["lat"], st["lon"]), "dropped_blocks": meta0["dropped_blocks"], "clips": clips,
    }
    json.dump(info, open(os.path.join(a.out, name + ".json"), "w"), indent=1)
    plot(total, a.rate, info, os.path.join(a.out, name + ".png"))
    print(name, info["seconds"], "s, peak", round(peak, 3), "gain", round(g, 2), "size MB", round(len(d) / 1e6, 1))


def plot(z, fs, info, path):
    import matplotlib
    matplotlib.use("Agg")
    import matplotlib.pyplot as plt
    n, row = 512, 0.5
    m = int(row * fs) // n
    rows = len(z) // (m * n)
    w = np.hanning(n).astype(np.float32)
    P = np.empty((rows, n), np.float32)
    for r in range(rows):
        s = z[r * m * n:(r + 1) * m * n].reshape(m, n)
        P[r] = (np.abs(np.fft.fftshift(np.fft.fft(s * w, axis=1), axes=1)) ** 2).mean(0)
    dead = P.sum(1) < 1e-9
    P[dead] = np.nan
    db = 10 * np.log10(P)
    db -= np.nanmedian(db)
    fig, ax = plt.subplots(figsize=(9, 8), dpi=110)
    cm = plt.get_cmap("magma").copy()
    cm.set_bad("#8a8a8a")
    k = fs / 2000
    im = ax.imshow(db, aspect="auto", cmap=cm, vmin=-2, vmax=15, extent=[-k, k, rows * m * n / fs, 0], interpolation="nearest")
    tx = info["transmitter"]
    ax.set_xlabel("offset from the tracked downlink (kHz)")
    ax.set_ylabel("time from %s UTC (s)" % info["start_utc"][11:19])
    ax.set_title("%s  %.3f MHz %s  %s\n%s, locator %s; grey = no recording" % (info["satellite"]["name"], tx["downlink_low"] / 1e6, tx["mode"], info["start_utc"][:10], info["receiver"], info["locator"]), fontsize=10, loc="left")
    fig.colorbar(im, label="dB over the median", pad=0.02)
    fig.tight_layout()
    fig.savefig(path)


if __name__ == "__main__":
    main()

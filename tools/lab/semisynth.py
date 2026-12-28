#!/usr/bin/env python3
"""Semi-synthetic decoder test: real recordings made worse by a known amount.

    python3 tools/lab/semisynth.py RECORDINGS_DIR OUT_DIR [--case NAME] [--seeds 3]
                                   [--impair noise,offset,fade,cw] [--jobs N]

A real pass keeps what a generator does not know (the satellite's own framing, deviation, drift,
bursts). Each case is cut around the VFO, then impaired and decoded with the app's decoders:

  noise   white noise added until the signal to noise ratio is STEP dB lower
  offset  carrier moved by STEP Hz
  fade    signal and noise faded by STEP dB, sinusoidally, 2 Hz, over the original noise floor
  cw      a steady carrier STEP dB over the signal, 0.35 x baud off its centre

Result: curves.csv (case, impairment, step, estimated Eb/N0, frames per seed). The frames of the untouched
recording are the reference, so a case only says how much margin is left, not how many frames the
satellite sent. Tune on some recordings and check on others: "hold": true cases are for checking only.
"""
import argparse, csv, json, multiprocessing, os, struct, subprocess, sys
import numpy as np
from scipy import signal
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from iq_regression import frames, CORE, EX

CASES = os.path.join(os.path.dirname(os.path.abspath(__file__)), "semisynth.json")
STEPS = {"noise": "0,0.5,1,1.5,2,2.5,3,4,5,6,8,10,12", "offset": "-3000,-2000,-1000,-500,0,500,1000,2000,3000",
         "fade": "1,3,6,10", "cw": "-20,-15,-10,-5,0,5"}
BIN = {"usp": "usp_iq", "bpsk": "bpsk_iq", "burst": "burst_iq", "smog": "smog_iq"}


def load(path, off, width):
    """The channel around `off`, at least `width` wide, at a low rate: complex64, rate."""
    b = open(path, "rb").read(4096)
    fs, i = struct.unpack("<I", b[24:28])[0], b.index(b"data")
    n = struct.unpack("<I", b[i + 4:i + 8])[0] // 4
    x = np.memmap(path, dtype="<i2", mode="r", offset=i + 8)[:2 * n]
    n = len(x) // 2
    d = max(1, int(fs // width))
    if d == 1:
        z = (x[0:2 * n:2] + 1j * x[1:2 * n:2]).astype(np.complex64)
        return z * np.exp(-2j * np.pi * off * np.arange(n) / fs).astype(np.complex64), float(fs)
    h = signal.firwin(16 * d + 1, 0.8 / d).astype(np.float32)
    out, blk = [], d * 40000
    for a in range(0, n, blk):                       # overlap: the filter's length either side
        lo, hi = max(0, a - 16 * d), min(n, a + blk + 16 * d)
        z = x[2 * lo:2 * hi:2].astype(np.float32) + 1j * x[2 * lo + 1:2 * hi:2].astype(np.float32)
        z = z * np.exp(-2j * np.pi * ((off * np.arange(lo, hi)) / fs % 1.0))
        y = signal.upfirdn(h, z.astype(np.complex64), 1, d)[8:]     # delay 8 d samples = 8 out
        k = (a - lo) // d
        out.append(y[k:k + (min(n, a + blk) - a) // d])
    return np.concatenate(out).astype(np.complex64), fs / d


def levels(x, fs, centre, baud):
    """(N0 per Hz, signal power): in-band power in 20 ms steps, floor = quiet steps or, for a steady
    signal, the bands beside it; signal = the strong steps."""
    n = int(0.02 * fs)
    y = x[:len(x) // n * n].reshape(-1, n)
    y = y[(y != 0).mean(1) > 0.9]              # without gaps in the recording
    f = np.fft.fftfreq(n, 1 / fs)
    P = np.abs(np.fft.fft(y, axis=1)) ** 2 / n / fs
    band = np.abs(f - centre) < 0.7 * baud
    side = (np.abs(f - centre) > 1.1 * baud) & (np.abs(f) < 0.35 * fs)
    inb = P[:, band].mean(1)
    n0 = np.percentile(inb, 10)
    if side.sum() > 10:
        n0 = min(n0, np.median(np.median(P[:, side], axis=1)) / np.log(2))
    s = np.percentile(inb, 90) - n0
    return n0, max(s, 1e-12) * 1.4 * baud


def impair(x, fs, kind, step, n0, sig, centre, baud, rng):
    t = np.arange(len(x)) / fs
    noise = lambda p: np.sqrt(p / 2) * (rng.standard_normal(len(x)) + 1j * rng.standard_normal(len(x)))
    if kind == "noise":
        return x + noise(n0 * fs * (10 ** (step / 10) - 1)) if step else x
    if kind == "offset":
        return x * np.exp(2j * np.pi * step * t)
    if kind == "fade":
        g = 10 ** (-step / 20 * (0.5 - 0.5 * np.cos(2 * np.pi * 2 * t + rng.uniform(0, 6.28))))
        return x * g + noise(n0 * fs) * np.sqrt(1 - g ** 2)
    f = centre + 0.35 * baud
    return x + np.sqrt(sig) * 10 ** (step / 20) * np.exp(1j * (2 * np.pi * f * t + rng.uniform(0, 6.28)))


def write(path, x, fs):
    m = np.abs(x.view(np.float32)).max()
    k = 1.0 if m < 32000 and m > 2000 else 30000 / m
    d = np.round(x.view(np.float32) * k).astype("<i2").tobytes()
    fs = int(round(fs))
    with open(path, "wb") as w:
        w.write(b"RIFF" + struct.pack("<I", 36 + len(d)) + b"WAVEfmt " + struct.pack("<IHHIIHH", 16, 1, 2, fs, 4 * fs, 4, 16)
                + b"data" + struct.pack("<I", len(d)) + d)


def run(job):
    """One impaired copy through the decoder: (job key, frames)."""
    key, c, path, fs, kind, step, seed, n0, sig, tmp = job
    x = np.load(path).astype(np.float32).view(np.complex64)
    y = impair(x, fs, kind, step, n0, sig, c.get("centre", 0), c["baud"], np.random.default_rng(seed))
    t = os.path.join(tmp, f"semisynth_{os.getpid()}.wav")
    write(t, np.asarray(y, np.complex64), fs)
    r = subprocess.run([os.path.join(EX, BIN[c["kind"]]), t, "0"] + [str(v) for v in c.get("args", [])],
                       capture_output=True, text=True)
    os.remove(t)
    return key, frames(r.stdout + r.stderr, c["kind"])


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("rec"); a.add_argument("out"); a.add_argument("--case"); a.add_argument("--seeds", type=int, default=3)
    a.add_argument("--impair", default="noise", help="one or more, with commas; the steps of each in STEPS")
    a.add_argument("--steps", help="steps instead of the default ones")
    a.add_argument("--jobs", type=int, default=os.cpu_count())
    a.add_argument("--cut", action="store_true", help="only cut the channels to OUT_DIR/cut (to run elsewhere)")
    a = a.parse_args()
    cut = os.path.join(a.out, "cut")
    os.makedirs(cut, exist_ok=True)
    if not a.cut:
        subprocess.run(["cargo", "build", "--release", "-q", "-p", "sh-dsp", "--examples"], cwd=CORE, check=True)
    jobs, info = [], {}
    for c in json.load(open(CASES))["cases"]:
        if a.case and a.case not in c["name"]:
            continue
        q = os.path.join(cut, c["name"].replace(" ", "_") + ".npy")
        if not os.path.exists(q):
            p = os.path.join(a.rec, c["file"])
            if not os.path.exists(p):
                print("missing:", c["name"])
                continue
            x, fs = load(p, c["offset"], max(100000, 8 * c["baud"]))
            np.save(q, np.round(x[:int(150 * fs)].view(np.float32)).astype(np.int16))     # 2.5 min is enough
            json.dump({"fs": fs}, open(q + ".json", "w"))
        x, fs = np.load(q).astype(np.float32).view(np.complex64), json.load(open(q + ".json"))["fs"]
        n0, sig = levels(x, fs, c.get("centre", 0), c["baud"])
        info[c["name"]] = 10 * np.log10(sig / n0 / c["baud"])
        print(f"{c['name']:28} {len(x) / fs:6.1f} s at {fs:.0f} S/s, Eb/N0 {info[c['name']]:.1f} dB", flush=True)
        for kind in a.impair.split(","):
            for step in [float(v) for v in (a.steps or STEPS[kind]).split(",")]:
                for seed in range(1 if kind == "offset" or (kind == "noise" and step == 0) else a.seeds):
                    jobs.append(((c["name"], kind, step), c, q, fs, kind, step, seed, n0, sig, a.out))
    if a.cut:
        return
    got = {}
    with multiprocessing.Pool(a.jobs) as pool:
        for i, (key, n) in enumerate(pool.imap_unordered(run, jobs)):
            got.setdefault(key, []).append(n)
            if i % 50 == 0:
                print(f"{i} / {len(jobs)}", flush=True)
    with open(os.path.join(a.out, "curves.csv"), "w", newline="") as fh:
        w = csv.writer(fh)
        w.writerow(["case", "impairment", "step", "ebn0_db", "mean_frames", "frames"])
        for (name, kind, step), ns in got.items():
            e = info[name] - (step if kind == "noise" else 0)
            w.writerow([name, kind, step, round(e, 1), round(float(np.mean(ns)), 2), " ".join(map(str, sorted(ns)))])
    for (name, kind, step), ns in sorted(got.items()):
        print(f"{name:28} {kind:6} {step:7g}  {np.mean(ns):6.1f}  {sorted(ns)}")


if __name__ == "__main__":
    main()

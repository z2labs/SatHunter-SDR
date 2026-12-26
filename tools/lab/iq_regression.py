#!/usr/bin/env python3
"""Decoder regression test on real IQ recordings: run before every release and after any
decoder / DSP change. Every case must decode at least its baseline number of frames.

    python3 tools/lab/iq_regression.py RECORDINGS_DIR [--update]

RECORDINGS_DIR holds the app's IQ WAVs (2 x int16, JSON metadata after the data chunk), e.g. the
2026-12-25 Budapest set (Zoltan's laptop: C:\\Measurement\\SatHunter_Android\\SatHunter, plus the
cut/decimated copies made from the big ones). Missing files are reported and skipped, not failed.
The decoders run through the example binaries in core/ (built here in release mode).
Baseline: tools/lab/iq_regression.json (frames per case; for CW cases: characters of the
reference text decoded in order). --update raises baselines that improved.
"""
import json, os, re, struct, subprocess, sys
import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
CORE = os.path.join(HERE, "..", "..", "core")
BASE = os.path.join(HERE, "iq_regression.json")
EX = os.path.join(CORE, "target", "release", "examples")


def frames(out, kind):
    """Number of decoded frames from an example's output."""
    pats = {
        "smog": r"^frames (\d+)", "usp": r"^frames (\d+)", "bpsk": r"^frames (\d+)",
        "fsk": r"^frames (\d+)", "lora": r"^(\d+) good", "aprs": r"^(\d+) frames",
        "burst": r"^frames (\d+)",
    }
    if kind == "cw":
        # CW: characters of the expected text found in order in the decoded text (see main)
        m = re.findall(r"^text\s+: (.*)$", out, re.M)
        return m[-1] if m else ""
    m = re.findall(pats[kind], out, re.M)
    return int(m[-1]) if m else 0


def cut_cf32(src, off, rate_out, dst):
    """Mix `off` to 0, decimate (block average after a Hann low-pass) and write complex64."""
    from scipy import signal
    b = open(src, "rb").read(64)
    n = struct.unpack("<I", b[40:44])[0] // 4
    fs = struct.unpack("<I", b[24:28])[0]
    x = np.memmap(src, dtype="<i2", mode="r", offset=44, shape=(2 * n,))
    d = max(1, int(round(fs / rate_out)))
    sos = signal.butter(6, min(0.4 * fs / d, 40e3), fs=fs, output="sos")
    zi = np.zeros((sos.shape[0], 2), complex)
    with open(dst, "wb") as w:
        for a in range(0, n, d * 100000):
            s = x[2 * a:2 * min(n, a + d * 100000)].astype(np.float32)
            z = (s[0::2] + 1j * s[1::2]) / 32768
            z = z * np.exp(-2j * np.pi * off * (np.arange(len(z)) + a) / fs)
            y, zi = signal.sosfilt(sos, z, zi=zi)
            w.write(y[::d].astype(np.complex64).tobytes())
    return fs / d


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    rec = sys.argv[1]
    update = "--update" in sys.argv
    base = json.load(open(BASE))
    subprocess.run(["cargo", "build", "--release", "-q", "-p", "sh-dsp", "--examples"], cwd=CORE, check=True)
    tmp = os.path.join(HERE, ".iq_regression_tmp")
    os.makedirs(tmp, exist_ok=True)
    fails, rows = 0, []
    for c in base["cases"]:
        f = os.path.join(rec, c["file"])
        if not os.path.exists(f):
            rows.append((c["name"], "missing", c["min_frames"], "-"))
            continue
        if c["kind"] in ("aprs", "lora"):
            cf = os.path.join(tmp, c["name"] + ".cf32")
            if not os.path.exists(cf):
                rate = cut_cf32(f, c["offset"], c.get("rate", 128000), cf) if c["kind"] == "aprs" else None
            if c["kind"] == "aprs":
                cmd = [os.path.join(EX, "aprs_iq"), cf, str(int(c.get("rate", 128000))), "0"]
            else:
                cmd = [os.path.join(EX, "lora_decode"), cf] + [str(a) for a in c["args"]]
        else:
            ex = {"smog": "smog_iq", "usp": "usp_iq", "bpsk": "bpsk_iq", "fsk": "fsk_iq", "burst": "burst_iq", "cw": "cw_iq"}[c["kind"]]
            cmd = [os.path.join(EX, ex), f, str(c["offset"])] + [str(a) for a in c.get("args", [])]
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=1800)
        out = r.stdout + r.stderr
        n = frames(out, c["kind"])
        if c["kind"] == "cw":
            # CW: the number of characters of the reference text matched in order (LCS)
            ref, got = c["text"], n
            L = [[0] * (len(got) + 1) for _ in range(len(ref) + 1)]
            for i in range(len(ref)):
                for j in range(len(got)):
                    L[i + 1][j + 1] = L[i][j] + 1 if ref[i] == got[j] else max(L[i][j + 1], L[i + 1][j])
            n = L[len(ref)][len(got)]
        ok = n >= c["min_frames"]
        fails += not ok
        rows.append((c["name"], "ok" if ok else "FAIL", c["min_frames"], n))
        if update and n > c["min_frames"]:
            c["min_frames"] = n
    w = max(len(r[0]) for r in rows)
    print(f"{'case':{w}}  result  baseline  now")
    for r in rows:
        print(f"{r[0]:{w}}  {r[1]:6}  {r[2]:8}  {r[3]}")
    if update:
        json.dump(base, open(BASE, "w"), indent=1)
    print("FAILED" if fails else "all cases at or above baseline")
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()

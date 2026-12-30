#!/usr/bin/env python3
"""The app's whole-band receiver against decoding every channel all the time.

    whole_band_test.py REC BAND WHOLE_BAND_BINARY [JOBS]

BAND: text files of `band_scan` (every decoder on every channel). A frame counts as found when the
whole-band receiver gave out the same bytes in the same recording.
"""
import collections, glob, os, subprocess, sys
from concurrent.futures import ThreadPoolExecutor
rec, band, exe = sys.argv[1:4]
jobs = int(sys.argv[4]) if len(sys.argv) > 4 else 4
paths = {}
for p in sorted(glob.glob(os.path.join(rec, "**", "*.wav"), recursive=True)):
    b = os.path.basename(p)[:-4]
    if os.path.exists(os.path.join(band, b + ".txt")): paths.setdefault(b, p)


def frames(lines):
    d = {}
    for l in lines:
        a = l.split()
        if len(a) == 5 and a[0] != "#" and (a[3] == "1" or a[1] in ("ax100", "usp", "geoscan", "asrtu")):
            d.setdefault(a[4], a[1].replace("bpsk2k4", "bpsk"))
    return d


def one(b):
    r = subprocess.run(["nice", "-n", "10", exe, paths[b]], capture_output=True, text=True).stdout.splitlines()
    c = r[-1].split() if r and r[-1].startswith("#") else ["#", "", "0", "0", "0", "0"]
    return b, frames(open(os.path.join(band, b + ".txt"))), frames(r), [float(v) for v in c[-4:]]


tot, got, new = collections.Counter(), collections.Counter(), collections.Counter()
s = [0.0] * 4
with ThreadPoolExecutor(jobs) as ex:
    for k, (b, a, w, c) in enumerate(ex.map(one, paths)):
        for h, kind in a.items():
            tot[kind] += 1
            got[kind] += h in w
            if h not in w: print("lost", b, kind, h[:40], flush=True)
        for h, kind in w.items():
            if h not in a: new[kind] += 1; print("new", b, kind, h[:40], flush=True)
        s = [x + y for x, y in zip(s, c)]
        if k % 100 == 99: print(k + 1, "recordings,", sum(got.values()), "of", sum(tot.values()), flush=True)
print("frames", {k: f"{got[k]}/{v}" for k, v in tot.items()}, "total", sum(got.values()), "of", sum(tot.values()), "| not in the full scan", dict(new))
print(f"{s[0]:.0f} s of recordings, CPU {s[1] / s[0]:.2f} of a core, {s[2] / s[0]:.2f} channels open on average, {s[3]:.0f} opened")
print("ALLDONE")

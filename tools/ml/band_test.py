#!/usr/bin/env python3
"""Does a signal detector over the whole recorded band bring frames, beside the tuned satellite?

    band_test.py REC WORK BAND_SCAN_BINARY [NET.pt]

1. `band_scan` runs every decoder on every channel (10 kHz apart) of the wide recordings: all frames there are.
2. The detectors look at the same band (channels of 50 kHz, 20 kHz apart, 0.66 s windows). A frame counts as
   found when a window that holds its time and frequency is over the threshold.
Thresholds: 1 % false alarms on background of another day; "both" = network or energy at 0.5 % each.
Result: frames away from the tuned satellite, share found per detector, and the share of the band that would
have to be decoded (the cost).
"""
import collections, glob, hashlib, json, os, subprocess, sys
from concurrent.futures import ThreadPoolExecutor
import numpy as np, torch
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import sigdet as S

rec, work, exe = sys.argv[1:4]
out = os.path.join(work, "band"); os.makedirs(out, exist_ok=True)
files = []
for p in sorted(glob.glob(os.path.join(rec, "**", "*.wav"), recursive=True)):
    x, fs, m = S.wav(p)
    b = os.path.basename(p)[:-4]
    if fs >= 200000 and b not in {f[1] for f in files}:
        files.append((p, b, fs, len(x) // 2, m))
print(len(files), "wide recordings", round(sum(f[3] / f[2] for f in files)), "s", flush=True)


def scan(f):
    o = os.path.join(out, f[1] + ".txt")
    if not os.path.exists(o):
        with open(o + ".part", "w") as h:
            r = subprocess.run(["nice", "-n", "10", exe, f[0]], stdout=h)
        if r.returncode:
            print("failed", f[1], flush=True); return
        os.rename(o + ".part", o)
        print("scanned", f[1], flush=True)


with ThreadPoolExecutor(4) as ex:
    list(ex.map(scan, sorted(files, key=lambda f: f[3] * f[2])))

net = S.Net().to(S.dev)
net.load_state_dict(torch.load(sys.argv[4] if len(sys.argv) > 4 else os.path.join(work, "best.pt"))["net"]); net.eval()
bg = S.Backgrounds(os.path.join(work, "bg_test.pt"))
torch.manual_seed(1)
with torch.no_grad():
    o, e = [], []
    for _ in range(192):
        y = bg.draw(128); o.append(net(y)); e.append(S.energy(y))
    o, e = torch.cat(o), torch.cat(e)
    q = lambda v: torch.stack([o[:, i].quantile(1 - v / o.shape[1]) for i in range(o.shape[1])])
    t1, t5, e1, e5 = q(.01), q(.005), e.quantile(.99), e.quantile(.995)
HOP = S.T // 2
DET = ("network", "energy", "both")
frames, cost = [], collections.Counter()
for p, b, fs, n, m in files:
    if not os.path.exists(os.path.join(out, b + ".txt")):
        continue
    ev = [(v.get("t_s", 0.0), v["vfo_hz"] - m["center_hz"]) for v in m.get("events", []) if "vfo_hz" in v] if "center_hz" in m else []
    uniq = {}
    for l in open(os.path.join(out, b + ".txt")):
        a = l.split()
        if len(a) < 5: continue
        f, k, t, ax, hx = float(a[0]), a[1], float(a[2]), a[3] == "1", a[4]
        uniq.setdefault((hx, round(t / 3)), []).append((f, k, t, ax))
    chans = np.arange(-int(0.40 * fs / 20000), int(0.40 * fs / 20000) + 1) * 20000.0
    x, _, _ = S.wav(p)
    hits = {}
    with torch.no_grad():
        for c in chans:
            z = torch.from_numpy(S.channel(x[:2 * n], fs, float(c))).to(S.dev)
            if len(z) < S.T: continue
            w = z.unfold(0, S.T, HOP)
            a, g = torch.cat([net(v) for v in w.split(64)]), torch.cat([S.energy(v) for v in w.split(64)])
            r = {"network": (a > t1).any(1), "energy": g > e1, "both": (a > t5).any(1) | (g > e5)}
            hits[c] = {k: v.cpu().numpy() for k, v in r.items()}
            cost["windows"] += len(w)
            for k in DET: cost[k] += int(r[k].sum())
    for (hx, _), v in uniq.items():
        f, k, t, ax = np.median([a[0] for a in v]), v[0][1], v[0][2], any(a[3] for a in v)
        vfo = None
        if ev: vfo = next((h for s, h in reversed(ev) if s <= t), ev[0][1])
        # the frame ends about at t; a window holds it when it covers t - 0.3 s
        found = {d: any(h[d][max(0, int((t - .3 - S.T / S.FS) * S.FS / HOP)):int((t + .1) * S.FS / HOP) + 1].any() for c, h in hits.items() if abs(c - f) <= 20000) for d in DET}
        frames.append(dict(rec=b, off=float(f), kind=k, t=t, ax25=ax, n=len(hx) // 2, chans=len(v), id=hashlib.sha1(hx.encode()).hexdigest()[:12], head=hx[:56], away=None if vfo is None else round(float(f - vfo)), **found))
json.dump(dict(frames=frames, cost=cost), open(os.path.join(work, "band.json"), "w"), indent=1)
sure = [f for f in frames if f["ax25"] or f["kind"] in ("ax100", "usp", "geoscan", "asrtu")]
print("frames", len(frames), "sure", len(sure), "| to decode, share of the band:", {d: round(cost[d] / max(1, cost["windows"]), 4) for d in DET})
for name, s in (("tuned satellite", [f for f in sure if f["away"] is not None and abs(f["away"]) <= 15000]), ("elsewhere in the band", [f for f in sure if f["away"] is not None and abs(f["away"]) > 15000]), ("no tuning data", [f for f in sure if f["away"] is None])):
    print("==", name, len(s), "frames", {d: sum(f[d] for f in s) for d in DET}, collections.Counter(f["kind"] for f in s))
    if name.startswith("else"):
        for r, k in collections.Counter((f["rec"], f["kind"], round(f["off"], -4)) for f in s).most_common(60): print("  ", *r, k)
print("ALLDONE")

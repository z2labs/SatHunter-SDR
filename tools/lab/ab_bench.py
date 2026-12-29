#!/usr/bin/env python3
"""Two builds of tune_bench on the same recordings and the same added noise.

    ab_bench.py OLD_BINARY NEW_BINARY WORK [KIND,KIND] [--seeds 6]

WORK: from `evolve.py prepare`. Frames known from the clean recordings, per kind of signal, for the
satellites used in the search and the held-out ones; unknown = frames that nothing else confirms.
"""
import collections, json, os, sys
from concurrent.futures import ThreadPoolExecutor
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import evolve as E

old, new, work = sys.argv[1:4]
kinds = sys.argv[4].split(",") if len(sys.argv) > 4 and not sys.argv[4].startswith("--") else None
seeds = int(sys.argv[sys.argv.index("--seeds") + 1]) if "--seeds" in sys.argv else 6
cases = [c for c in json.load(open(os.path.join(work, "cases.json"))) if (not kinds or c["kind"] in kinds) and c.get("cpu0", 0) < 60]
os.makedirs(os.path.join(work, "tmp"), exist_ok=True)
runs = {}
for name, exe in (("old", old), ("new", new)):
    E.BENCH = exe
    todo = [(c, v, s) for c in cases for v in c["levels"] for s in range(seeds)] + [(c, 0, -1) for c in cases]
    with ThreadPoolExecutor(E.JOBS) as ex:
        res = list(ex.map(lambda t: E.bench(work, {}, [E.job(t[0], [t[1]], 700 + max(t[2], 0))]), todo))
    runs[name] = {(c["id"], v, s): next(iter(r.values()), (0.0, frozenset())) for (c, v, s), r in zip(todo, res)}
known = {c["id"]: set(c["known"]) for c in cases}
seen = collections.defaultdict(set)
for r in runs.values():
    for (cid, v, s), (_, h) in r.items():
        for x in h:
            seen[cid, x].add((v, s))
for (cid, x), n in seen.items():
    if len(n) >= 3:
        known[cid].add(x)
out = {}
for c in cases:
    g = out.setdefault(f"{E.group(c['kind'])} {'hold-out' if c['hold'] else 'search'}", {n: [0, 0, 0, 0.0] for n in runs} | {"recordings": 0})
    g["recordings"] += 1
    for n, r in runs.items():
        for (cid, v, s), (cpu, h) in r.items():
            if cid == c["id"]:
                g[n][2 if s < 0 else 0] += len(h & known[cid])
                g[n][1] += len(h - known[cid]) if s >= 0 else 0
                g[n][3] += cpu
for k, g in out.items():
    o, n = g["old"], g["new"]
    print(f"{k:18} {g['recordings']:2} recordings | noisy {o[0] / seeds:6.1f} -> {n[0] / seeds:6.1f} frames | clean {o[2]} -> {n[2]} | unknown {o[1] / seeds:.1f} -> {n[1] / seeds:.1f} | CPU x{n[3] / max(o[3], 0.01):.2f}")
json.dump(out, open(os.path.join(work, "ab.json"), "w"), indent=1)

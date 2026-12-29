#!/usr/bin/env python3
"""Genetic search for decoder parameters and decoder variants on real recordings.

    evolve.py prepare RECORDINGS_DIR WORK     cut the channels, find what decodes, choose noise levels
    evolve.py run WORK --until 07:00          evolve every kind of signal in turn
    evolve.py redo OLD_WORK WORK KIND         cases of one kind again, from the channels already cut
    evolve.py final WORK                      best against the present decoder on the held-out satellites

Each decoder kind has a genome: thresholds, filter widths, loop constants, and switches for the
variants (erasure decoding, a second pass with a decision-directed phase, bits repaired by the CRC).
An individual decodes the recordings with noise added until the present decoder loses part of the
frames; fitness is the share of the known frames it gets. Known = seen in the clean recording, or again
and again under different noise. Anything else counts against it: a decoder must not make frames up.
The present decoder is in every generation, on the same noise. Satellites marked hold-out are never
used for the search. Needs: cargo build --release -p sh-dsp --features tune --example tune_bench
"""
import collections, glob, json, os, re, subprocess, sys, time
from concurrent.futures import ThreadPoolExecutor
import numpy as np
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from semisynth import levels

BENCH = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../core/target/release/examples/tune_bench")
JOBS = int(os.environ.get("JOBS", os.cpu_count()))
# gene: (low, high, default, kind of number)
BURST = {"b_strong": (1.8, 4, 2.5, "f"), "b_level": (0.05, 1, 0.2, "f"), "b_loud": (1.25, 2.5, 1.6, "f"), "b_cut": (0.45, 0.9, 0.625, "f"),
         "b_pre": (0.005, 0.03, 0.01, "f"), "b_quiet": (0.008, 0.05, 0.02, "f"), "b_try": (0.4, 2, 1, "f")}
GENES = {
    "ax100": {**BURST, "a_keep": (0.7, 0.98, 0.84, "f"), "a_h1": (0.45, 1.0, 0.67, "f"), "a_h2": (0.45, 1.0, 0.5, "f"), "a_bt": (0.3, 1.5, 0.74, "f"),
              "a_cut": (0.5, 1.0, 0.74, "f"), "a_df": (0.5, 2.5, 1.32, "f"), "a_sync": (3, 7, 4, "i"), "a_erase": (0, 24, 7, "i"),
              "a_iter": (0, 2, 1, "i"), "a_win": (4, 60, 15, "i"), "a_keep2": (0.85, 0.995, 0.985, "f")},
    "geoscan": {**BURST, "c_h": (0.8, 1.2, 1, "f"), "c_bt2": (0.4, 2, 1, "f"), "c_bt": (0.4, 2, 0.503, "f"), "c_cut": (0.5, 1.1, 0.88, "f"), "c_df": (0.5, 2.5, 1.367, "f"),
                "c_keep1": (0.75, 0.98, 0.9, "f"), "c_keep2": (0.6, 0.95, 0.78, "f"), "c_weak": (4, 16, 9, "i"), "c_ev": (0, 30, 0, "i"), "c_iter": (0, 2, 0, "i"),
                "c_win": (4, 60, 16, "i"), "c_keep3": (0.85, 0.995, 0.96, "f")},
    "hors": {**BURST, "h_lp1": (0.4, 1.0, 0.7, "f"), "h_pll1": (0.005, 0.15, 0.03, "f"), "h_lp2": (0.4, 1.0, 0.55, "f"), "h_pll2": (0.005, 0.15, 0.03, "f")},
    "g3ruh": {"g_lp1": (0.4, 0.9, 0.6, "f"), "g_pll1": (0.01, 0.2, 0.1, "f"), "g_lp2": (0.4, 0.9, 0.7, "f"), "g_pll2": (0.01, 0.2, 0.025, "f"),
              "g_sig": (1.1, 2, 1.45, "f"), "g_h1": (0.4, 1.0, 0.5, "f"), "g_h2": (0.4, 1.0, 0.527, "f"), "g_bt": (0.3, 1.5, 0.5, "f"), "g_cut": (0.5, 1.0, 0.73, "f"),
              "g_keep": (0.7, 0.98, 0.9, "f"), "g_df": (0.4, 2, 1, "f"), "g_iter": (0, 2, 1, "i"), "g_win": (4, 60, 23, "i"), "g_keep2": (0.85, 0.995, 0.968, "f"),
              "g_weak": (0, 30, 11, "i"), "g_ev": (0, 1, 1, "i"), "g_deep": (0, 12, 8, "i"), "g_best": (1, 6, 3, "i")},
    "bpsk": {"p_costas": (0.005, 0.1, 0.04, "f"), "p_timing": (0.02, 1, 0.4, "f"), "p_lp": (0.5, 1.0, 0.64, "f"), "p_acq": (11, 22, 12.7, "f"), "p_agc": (5, 100, 10.5, "f"), "p_jump": (0.005, 0.06, 0.0095, "f")},
}
for k, v in {"b_cut": 0.68, "b_pre": 0.0058, "b_quiet": 0.0133, "b_strong": 2.94, "b_loud": 1.48, "b_level": 0.117, "b_try": 0.936}.items():
    GENES["geoscan"][k] = (*GENES["geoscan"][k][:2], v, "f")       # its own gate
GENES["asrtu"] = GENES["bpsk"]
# the variants, switched on alone or all together (for the first generation and the final table)
VARIANTS = {
    "ax100": {"gate of beta19": {"b_loud": 2.5, "b_level": 1.0}, "erasures": {"a_erase": 16}, "second pass": {"a_iter": 1}, "both": {"a_erase": 16, "a_iter": 1}},
    "geoscan": {"gate of beta19": {"b_loud": 2.5, "b_level": 1.0}, "second pass": {"c_iter": 1}, "more weak bits": {"c_weak": 14}, "CRC repair, paths": {"c_ev": 20}, "paths + second pass": {"c_ev": 20, "c_iter": 1}},
    "hors": {"gate of beta19": {"b_loud": 2.5, "b_level": 1.0}},
    "g3ruh": {"CRC repair, bits": {"g_weak": 12, "g_ev": 0}, "CRC repair, paths": {"g_weak": 20}, "second pass": {"g_iter": 1}, "paths + second pass": {"g_weak": 20, "g_iter": 1}},
    "bpsk": {"slow clock": {"p_timing": 0.15}, "narrow loop": {"p_costas": 0.02}}, "asrtu": {"slow clock": {"p_timing": 0.15}},
}
OFF = {"a_erase": 0, "a_iter": 0, "c_iter": 0, "c_ev": 0, "g_weak": 0, "g_iter": 0}
HOLD = ("FORESAIL", "INNOCUBE", "Geoscan-4", "Geoscan-6", "Geoscan-3", "InnoSat", "BISONSAT", "OrigamiSat", "LASARsat", "S-Net", "Foresail", "ASRTU")
BY_NAME = [("FrontierSat", "ax100"), ("FORESAIL", "ax100"), ("INNOCUBE", "ax100"), ("InnoCube", "ax100"), ("Geoscan", "geoscan"), ("InnoSat", "geoscan"), ("G2_", "geoscan"),
           ("Hors", "hors"), ("hors", "hors"), ("CRIMSON", "bpsk"), ("ASRTU", "asrtu")]


def group(kind):
    return "bpsk" if kind == "asrtu" else kind         # the same demodulator


def noise(y, rate, baud):
    """Noise power per Hz; a recording that is only as wide as the channel has none beside it"""
    n = int(0.02 * rate)
    f = np.abs(np.fft.fftfreq(n, 1 / rate)) < 0.7 * min(baud, 0.4 * rate)
    z = y[:len(y) // n * n].reshape(-1, n)
    z = z[(z != 0).mean(1) > 0.9]
    inb = np.percentile((np.abs(np.fft.fft(z, axis=1)) ** 2 / n / rate)[:, f].mean(1), 10)
    n0 = levels(y, rate, 0, baud)[0]
    return float(n0 if n0 > 0.2 * inb else inb)


def pick_levels(work, keep):
    """Noise levels where the present decoder gets some of the known frames but not all"""
    lv = [0, 0.5, 1, 1.5, 2, 3, 4, 5, 6, 8, 10, 12, 14, 17, 20, 24]
    with ThreadPoolExecutor(JOBS) as ex:
        res = list(ex.map(lambda t: bench(work, defaults(t[0]["kind"]), [job(t[0], [t[1]], t[2])]), [(c, v, sd) for c in keep for v in lv for sd in (2, 3)]))
    it = iter(res)
    for c in keep:
        k = set(c["known"])
        share = [np.mean([len(next(iter(next(it).values()), (0, set()))[1] & k) for _ in (2, 3)]) / len(k) for _ in lv]
        c["share0"] = [round(float(s), 3) for s in share]
        # half and nearly nothing: where a better decoder shows
        good = [v for v, s in zip(lv, share) if 0.05 <= s <= 0.9]
        edge = next((v for v, s in zip(lv, share) if s < 0.05), 24)
        c["levels"] = sorted(set(([good[len(good) // 3], good[-1]] if good else []) + [edge]))
        c["hold"] = any(h in c["sat"] or h in c["id"] for h in HOLD)
    # a "frame" of noise passes a CRC-16 now and then: gone with the first bit of added noise
    return [c for c in keep if not (c["kind"] in ("g3ruh", "bpsk") and len(c["known"]) <= 2 and max(c["share0"][1:4]) == 0)]


def log(work, s):
    s = time.strftime("%m-%d %H:%M:%S ") + s
    print(s, flush=True)
    open(os.path.join(work, "evolve.log"), "a").write(s + "\n")


def cut(path, dst, width):
    """Channel around the VFO as the metadata tells it (Doppler steps too) -> int16 file, rate, name of the satellite"""
    size = os.path.getsize(path)
    head = open(path, "rb").read(4096)
    fs, i = int.from_bytes(head[24:28], "little"), head.index(b"data")
    n = min(int.from_bytes(head[i + 4:i + 8], "little"), size - i - 8)
    meta = {}
    with open(path, "rb") as fh:
        fh.seek(i + 8 + n)
        t = fh.read()
        if b"{" in t:
            try: meta = json.loads(t[t.index(b"{"):t.rindex(b"}") + 1])
            except ValueError: pass
    for j in (path[:-4] + ".json",):
        if not meta and os.path.exists(j):
            try: meta = json.load(open(j))
            except ValueError: pass
    n //= 4
    x = np.memmap(path, dtype="<i2", mode="r", offset=i + 8)[:2 * n]
    d = max(1, int(fs // width))
    ev = [(e.get("t_s", 0.0), e["vfo_hz"]) for e in meta.get("events", []) if "vfo_hz" in e] if "center_hz" in meta else []
    off = np.zeros(0)
    if ev:
        tt = np.array([e[0] for e in ev]) * fs
        hz = np.array([e[1] for e in ev]) - meta["center_hz"]
    sat = next((e["satellite"]["name"] for e in meta.get("events", []) if e.get("satellite")), "")
    from scipy import signal
    h = signal.firwin(16 * d + 1, 0.8 / d).astype(np.float32) if d > 1 else None
    out, ph, blk = [], 0.0, d * 40000
    tail = np.zeros(16 * d, np.complex64)
    n = min(n, 150 * fs)
    for a in range(0, n, blk):
        b = min(n, a + blk)
        z = x[2 * a:2 * b:2].astype(np.float32) + 1j * x[2 * a + 1:2 * b:2].astype(np.float32)
        if ev:
            f = hz[np.clip(np.searchsorted(tt, np.arange(a, b), side="right") - 1, 0, None)]
            p = ph + np.cumsum(f) / fs
            z = z * np.exp(-2j * np.pi * (p % 1.0))
            ph = p[-1] % 1.0
        if d > 1:
            w = np.concatenate([tail, z.astype(np.complex64)])
            tail = w[-16 * d:]
            z = signal.upfirdn(h, w, 1, d)[16:16 + (b - a) // d]
        out.append(z)
    y = np.concatenate(out).astype(np.complex64)
    m = np.abs(y.view(np.float32)).max()
    y *= min(8000 / max(np.percentile(np.abs(y), 99), 1e-9), 32000 / max(m, 1e-9))
    np.round(y.view(np.float32)).astype("<i2").tofile(dst)
    return y, fs / d, sat


def bench(work, genome, jobs, limit=None):
    """jobs: [(id, file, rate, n0, kind, baud, levels, seed)] -> {(id, db): (cpu, set of hashes)}"""
    p = os.path.join(work, "tmp", f"{os.getpid()}_{time.time_ns()}_{abs(hash(str(jobs))) % 10**6}.txt")
    open(p, "w").write("".join(" ".join(map(str, j)) + "\n" for j in jobs))
    env = dict(os.environ, SH_TUNE=",".join(f"{k}={v:.6g}" for k, v in genome.items()))
    try:
        r = subprocess.run([BENCH, p], capture_output=True, text=True, env=env, timeout=limit)
    except subprocess.TimeoutExpired:
        return {}
    finally:
        os.remove(p)
    if r.returncode:
        print("bench failed", genome, r.stderr[-300:], flush=True)
    out = {}
    for l in r.stdout.splitlines():
        a = l.split()
        out[(a[0], float(a[1]))] = (float(a[2]), frozenset(a[3:]))
    return out


def job(c, lv, seed):
    return (c["id"], c["cut"], c["rate"], c["n0"], c["kind"], c["baud"], ",".join(f"{v:g}" for v in lv), seed)


def defaults(kind):
    return {k: g[2] for k, g in GENES[kind].items()}


def prepare(rec, work):
    for d in ("cut", "tmp"):
        os.makedirs(os.path.join(work, d), exist_ok=True)
    seen, files = set(), []
    for p in sorted(glob.glob(os.path.join(rec, "**", "*.wav"), recursive=True)):
        if os.path.basename(p) not in seen and os.path.getsize(p) > 1e6:
            seen.add(os.path.basename(p))
            files.append(p)
    log(work, f"{len(files)} recordings")

    def one(p):
        base = re.sub(r"[^\w.-]", "_", os.path.basename(p)[:-4])
        try:
            hors = "ors" in base or "434830266" in base
            dst = os.path.join(work, "cut", base + ".iq")
            y, rate, sat = cut(p, dst, 150000 if hors else 50000)
        except Exception as e:  # noqa: BLE001
            return [f"{base}: {e!r}"]
        name = sat or base
        kinds = [k for n, k in BY_NAME if n in name or n in base][:1]
        if not kinds:
            kinds = ["g3ruh"] + (["bpsk", "asrtu", "ax100", "geoscan"] if "baseband" in base else [])
        out = []
        for k in kinds:
            bauds = {"hors": [38400], "bpsk": [2400, 1200, 9600], "asrtu": [9600]}.get(k, [9600])
            for baud in bauds:
                n0 = noise(y, rate, baud)
                out.append({"id": f"{base}|{k}|{baud}", "sat": name.replace(" ", "_"), "cut": dst, "rate": rate, "n0": float(n0), "kind": k, "baud": baud, "secs": len(y) / rate})
        return out

    with ThreadPoolExecutor(max(2, JOBS // 3)) as ex:
        cases = [c for r in ex.map(one, files) for c in r]
    for c in [c for c in cases if isinstance(c, str)]:
        log(work, "skipped " + c)
    cases = [c for c in cases if not isinstance(c, str)]
    known(work, cases)


def redo(old, work, kind):
    """The cases of one kind again from the channels of an earlier `prepare` (after a change in the bench)"""
    os.makedirs(os.path.join(work, "tmp"), exist_ok=True)
    known(work, [c for c in json.load(open(os.path.join(old, "cases.json"))) if c["kind"] == kind])


def known(work, cases):
    # what decodes at all, with the present decoder or with every variant on
    todo = []
    for c in cases:
        g = [defaults(c["kind"])]
        for v in VARIANTS[c["kind"]].values():
            g.append({**defaults(c["kind"]), **v})
        todo += [(c, i, x) for i, x in enumerate(g)]
    with ThreadPoolExecutor(JOBS) as ex:
        res = list(ex.map(lambda t: bench(work, t[2], [job(t[0], [0], 1)]), todo))
    got, first = collections.defaultdict(collections.Counter), {}
    for (c, i, _), r in zip(todo, res):
        for (cpu, h) in r.values():
            got[c["id"]].update(h)
            if i == 0:
                first[c["id"]] = h
                c["cpu0"] = cpu
    keep = []
    for c in cases:
        # known frames: the present decoder has them (HDLC noise frames show up once), or two variants
        t = {h for h, n in got[c["id"]].items() if n >= 2 or (h in first.get(c["id"], ()) and c["kind"] not in ("g3ruh", "bpsk"))}
        if t:
            c["known"] = sorted(t)
            keep.append(c)
    log(work, f"{len(keep)} of {len(cases)} cases have frames")
    keep = pick_levels(work, keep)
    json.dump(keep, open(os.path.join(work, "cases.json"), "w"), indent=1)
    for k in GENES:
        for hold in (0, 1):
            q = [c for c in keep if c["kind"] == k and c["hold"] == hold]
            if q:
                log(work, f"{k:8} {'hold-out' if hold else 'search  '} {len(q):3} cases, {sum(len(c['known']) for c in q):4} frames: " + ", ".join(f"{s} {n}" for s, n in collections.Counter(c["sat"] for c in q).items()))


class Scorer:
    """Shares of known frames; hashes that keep coming back under different noise become known"""
    def __init__(self, cases):
        self.known = {c["id"]: set(c["known"]) for c in cases}
        self.base = {c["id"]: len(c["known"]) for c in cases}
        self.seen = collections.defaultdict(set)

    def learn(self, cid, db, seed, h):
        for x in h:
            if x not in self.known[cid]:
                self.seen[(cid, x)].add((db, seed))
                if len(self.seen[(cid, x)]) >= 3:
                    self.known[cid].add(x)

    def score(self, cid, h):
        k = self.known[cid]
        return len(h & k), len(h - k)


def evaluate(work, sc, genomes, cases, seed, levels=None):
    """[(mean share, false frames, CPU s, {case: hits})] of each genome"""
    # one level a task, the longest first: no waiting for one long recording at the end
    tasks = [(i, c, v) for i in range(len(genomes)) for c in cases for v in (levels or c["levels"])]
    tasks.sort(key=lambda t: -t[1].get("cpu0", 1))
    with ThreadPoolExecutor(JOBS) as ex:
        res = list(ex.map(lambda t: bench(work, genomes[t[0]], [job(t[1], [t[2]], seed)], 60 + 15 * t[1].get("cpu0", 1)), tasks))
    for (i, c, v), r in zip(tasks, res):
        if not r:
            r[(c["id"], float(v))] = (15 * c.get("cpu0", 1), frozenset())     # far too slow: no frames
    for (i, c, _), r in zip(tasks, res):
        for (cid, db), (_, h) in r.items():
            sc.learn(cid, db, seed, h)
    out = [[0.0, 0, 0.0, collections.Counter(), 0.0] for _ in genomes]
    for (i, c, _), r in zip(tasks, res):
        w = min(len(sc.known[c["id"]]), 12) ** 0.5
        for (cid, db), (cpu, h) in r.items():
            hit, bad = sc.score(cid, h)
            o = out[i]
            o[0] += w * hit / len(sc.known[cid])
            o[1] += bad
            o[2] += cpu
            o[3][cid] += hit
            o[4] += w
    return [(o[0] / max(o[4], 1e-9), o[1], o[2], o[3]) for o in out]


def clip(kind, g):
    out = {}
    for k, (lo, hi, _, t) in GENES[kind].items():
        v = min(max(g[k], lo), hi)
        out[k] = int(round(v)) if t == "i" else float(f"{v:.5g}")
    return out


def child(kind, a, b, rng, rate):
    g = {}
    for k, (lo, hi, _, t) in GENES[kind].items():
        x, y = sorted((a[k], b[k]))
        v = rng.uniform(x - 0.3 * (y - x), y + 0.3 * (y - x)) if rng.random() < 0.7 else (a if rng.random() < 0.5 else b)[k]
        if rng.random() < rate:
            v += rng.normal() * (hi - lo) * 0.15
        g[k] = v
    return clip(kind, g)


def run(work, until):
    end = time.mktime(time.strptime(time.strftime("%Y-%m-%d ") + until, "%Y-%m-%d %H:%M"))
    if end < time.time():
        end += 86400
    allc = json.load(open(os.path.join(work, "cases.json")))
    st = {}
    old = json.load(open(os.path.join(work, "seed.json"))) if os.path.exists(os.path.join(work, "seed.json")) else {}
    for kind in GENES:
        cases = [c for c in allc if group(c["kind"]) == kind and not c["hold"]]
        if not cases:
            cases = []
        if sum(len(c["known"]) for c in cases) < 4:
            continue
        # one generation in a few minutes: the cases with most frames per second of CPU
        cases.sort(key=lambda c: -min(len(c["known"]), 12) / (c.get("cpu0", 1) + 0.5))
        lim, use = 120.0, []          # CPU s per individual
        for c in cases:
            if sum(q["cpu0"] * len(q["levels"]) for q in use) < lim:
                use.append(c)
        rng = np.random.default_rng(abs(hash(kind)) % 2**32)
        base = clip(kind, defaults(kind))
        pop = [base] + [clip(kind, {**base, **v}) for v in VARIANTS[kind].values()]
        for g, _ in old.get(kind, {}).get("leaders", [])[:8]:
            pop.append(clip(kind, {**base, **g}))
        full = {k: v for d in VARIANTS[kind].values() for k, v in d.items() if not k.startswith("b_")}
        while len(pop) < 24:
            pop.append(child(kind, clip(kind, {**base, **(full if rng.random() < 0.6 else {})}), base, rng, 0.35))
        st[kind] = dict(cases=use, sc=Scorer(use), rng=rng, pop=pop, base=base, hist={}, gen=0)
        log(work, f"{kind}: {len(use)} of {len(cases)} cases in the search")
    while time.time() < end - 60:
        for kind, s in st.items():
            if time.time() > end - 60:
                break
            t = time.time()
            s["gen"] += 1
            r = evaluate(work, s["sc"], s["pop"], s["cases"], 100 + s["gen"])
            b = r[0]
            for g, (sh, bad, cpu, _) in zip(s["pop"], r):
                # against the present decoder on the same noise; much more CPU or invented frames cost
                x = cpu / max(b[2], 0.01)
                f = sh - b[0] - 0.01 * max(0, bad - b[1]) - 0.01 * max(0.0, x - 2.5)
                h = s["hist"].setdefault(json.dumps(g, sort_keys=True), [0.0, 0, 0.0, 0])
                h[0] += f; h[1] += 1; h[2] += x; h[3] += bad
            # a good result must be good again: shrink the means of few tries
            rank = sorted(s["hist"].items(), key=lambda kv: -(kv[1][0] / kv[1][1] * kv[1][1] / (kv[1][1] + 1.0)))
            top = [json.loads(k) for k, _ in rank[:8]]
            k0, h0 = rank[0]
            log(work, f"{kind} gen {s['gen']}: present {b[0]:.3f}, best of gen {max(x[0] for x in r):.3f}; leader {h0[0] / h0[1]:+.3f} over {h0[1]} tries, CPU x{h0[2] / h0[1]:.2f}, unknown frames {h0[3] / h0[1]:.1f} | {time.time() - t:.0f} s")
            pop = [s["base"]] + top[:4]
            while len(pop) < 24:
                a, c = (top[min(s["rng"].integers(0, len(top), 2))] for _ in range(2))
                pop.append(child(kind, a, c, s["rng"], 0.15 if s["gen"] > 6 else 0.25))
            s["pop"] = pop
            json.dump({k: {"gen": v["gen"], "leaders": [[json.loads(a), b] for a, b in sorted(v["hist"].items(), key=lambda kv: -(kv[1][0] / (kv[1][1] + 1.0)))[:12]],
                           "known": {c: sorted(h) for c, h in v["sc"].known.items()}} for k, v in st.items() if v["hist"]}, open(os.path.join(work, "state.json"), "w"))


def final(work, seeds=6):
    allc = json.load(open(os.path.join(work, "cases.json")))
    st = json.load(open(os.path.join(work, "state.json")))
    out = {}
    for kind, s in st.items():
        base = clip(kind, defaults(kind))
        lead = [g for g, h in s["leaders"] if h[1] >= 3][:3] or [s["leaders"][0][0]]
        rows = [("present", base)] + [(n, clip(kind, {**base, **v})) for n, v in VARIANTS[kind].items()]
        rows += [(f"evolved {i + 1}", g) for i, g in enumerate(lead)]
        off = {k: 0 for k in OFF if k in GENES[kind]}
        if off:
            rows.append(("evolved 1, variants off", clip(kind, {**lead[0], **off})))
        for hold in (False, True):
            cases = [c for c in allc if group(c["kind"]) == kind and c["hold"] == hold and c.get("cpu0", 0) < 60]
            if not cases:
                continue
            sc = Scorer(cases)
            for c, h in s["known"].items():
                if c in sc.known:
                    sc.known[c] |= set(h)
            tot = [[0.0, 0, 0.0, collections.Counter()] for _ in rows]
            for sd in range(seeds):
                for t, r in zip(tot, evaluate(work, sc, [g for _, g in rows], cases, 900 + sd)):
                    t[0] += r[0]; t[1] += r[1]; t[2] += r[2]; t[3].update(r[3])
            clean = evaluate(work, sc, [g for _, g in rows], cases, 1, [0])
            name = f"{kind} {'hold-out' if hold else 'search set'}"
            out[name] = [{"variant": n, "share": t[0] / seeds, "frames": sum(t[3].values()) / seeds, "unknown": t[1] / seeds, "cpu_x": t[2] / max(tot[0][2], 0.01),
                          "clean_frames": sum(c[3].values()), "per_case": {k: v / seeds for k, v in t[3].items()}, "genome": g} for (n, g), t, c in zip(rows, tot, clean)]
            log(work, f"== {name}: {len(cases)} cases")
            for r in out[name]:
                log(work, f"  {r['variant']:26} share {r['share']:.3f}  frames {r['frames']:7.1f}  clean {r['clean_frames']:4}  unknown {r['unknown']:5.1f}  CPU x{r['cpu_x']:.2f}")
            json.dump(out, open(os.path.join(work, "final.json"), "w"), indent=1)
    log(work, "FINAL DONE")


if __name__ == "__main__":
    a = sys.argv[1:]
    if a[0] == "prepare":
        prepare(a[1], a[2])
    elif a[0] == "redo":
        redo(a[1], a[2], a[3])
    elif a[0] == "run":
        run(a[1], a[a.index("--until") + 1])
    else:
        final(a[1])

#!/usr/bin/env python3
"""Small network that says whether a piece of a 50 kHz channel holds a signal, and of what kind.

    sigdet.py prep REC WORK        backgrounds and real signals from the recordings
    sigdet.py train WORK --until HH:MM
    sigdet.py eval WORK
    sigdet.py prep2 REC BAND WORK  from all recordings and the frames `band_scan` found in them (BAND: its
                                   text files): backgrounds without decoded frames, and every decoded frame as
                                   a real training or test signal (27 December is the test day)

Training: synthetic bursts and carriers (random rate, deviation, length, drift, fading) added to real
background from the recordings, at a known signal to noise ratio. Test: background of another day and
real satellite signals, made weaker by a known amount. Compared with the present way: the strongest
10 kHz x 30 ms patch of the spectrogram over its median.
"""
import glob, json, os, re, sys, time
import numpy as np
import torch, torch.nn as nn, torch.nn.functional as F

FS, T = 50000, 32768                      # 0.66 s
KINDS = ["fsk", "psk", "cw", "afsk", "lora"]
NF, HOP = 256, 128
dev = "cuda" if torch.cuda.is_available() else "cpu"


# ---------------------------------------------------------------- data
def wav(p):
    b = open(p, "rb").read(4096)
    fs, i = int.from_bytes(b[24:28], "little"), b.index(b"data")
    size = os.path.getsize(p)
    n = min(int.from_bytes(b[i + 4:i + 8], "little"), size - i - 8)
    with open(p, "rb") as fh:
        fh.seek(i + 8 + n)
        t = fh.read()
    m = {}
    if b"{" in t:
        try: m = json.loads(t[t.index(b"{"):t.rindex(b"}") + 1])
        except ValueError: pass
    return np.memmap(p, dtype="<i2", mode="r", offset=i + 8, shape=(n // 4 * 2,)), fs, m


def channel(x, fs, off, ev=None):
    from scipy import signal
    z = x[0::2].astype(np.float32) + 1j * x[1::2].astype(np.float32)
    if ev is not None:
        tt, hz = ev
        f = hz[np.clip(np.searchsorted(tt, np.arange(len(z)), side="right") - 1, 0, None)] + off
        z = z * np.exp(-2j * np.pi * (np.cumsum(f) / fs % 1.0))
    elif off:
        z = z * np.exp(-2j * np.pi * (off * np.arange(len(z)) / fs % 1.0))
    z = z.astype(np.complex64)
    if fs == FS:
        return z
    g = np.gcd(int(fs), FS)
    return signal.resample_poly(z, FS // g, int(fs) // g).astype(np.complex64)


def day(p, m):
    if m.get("end_unix"):
        return time.strftime("%m%d", time.localtime(m["end_unix"]))
    q = re.search(r"12(2[5-8])|2026-12-(2[5-8])|202612(2[5-8])|(2[5-8])-12-2026", os.path.basename(p))
    return "12" + next(g for g in q.groups() if g) if q else "1226"


def prep(rec, work):
    """bg_train / bg_test: channels beside the tuned one; real.pt: channels with decodable frames"""
    os.makedirs(work, exist_ok=True)
    cases = json.load(open(os.path.join(work, "cases.json")))
    good = {}
    for c in cases:
        s = c["share0"]
        # frames that survive 2 dB of noise: the signal is well over the floor
        good.setdefault(c["id"].split("|")[0], []).append((c["kind"], len(c["known"]), s[4] if len(s) > 4 else 0, c["sat"]))
    bg, real, seen = {"train": [], "test": []}, [], set()
    rng = np.random.default_rng(5)
    for p in sorted(glob.glob(os.path.join(rec, "**", "*.wav"), recursive=True)):
        b = os.path.basename(p)[:-4]
        if b in seen or os.path.getsize(p) < 1e6:
            continue
        seen.add(b)
        try:
            x, fs, m = wav(p)
            x = x[:2 * int(min(len(x) // 2, 60 * fs))]
            ev = None
            v = [(e.get("t_s", 0.0), e["vfo_hz"]) for e in m.get("events", []) if "vfo_hz" in e] if "center_hz" in m else []
            if v:
                ev = (np.array([e[0] for e in v]) * fs, np.array([e[1] for e in v]) - m["center_hz"])
            key = re.sub(r"[^\w.-]", "_", b)
            if key in good and good[key][0][0] != "hors":
                z = channel(x, fs, 0, ev)
                real.append({"name": key, "kind": good[key][0][0], "sat": good[key][0][3], "n": good[key][0][1], "iq": torch.from_numpy(np.round(z.view(np.float32)).clip(-32767, 32767).astype(np.int16))})
            if fs >= 200000 and v:
                d = day(p, m)
                vfo = float(np.mean(ev[1]))
                offs = [o for o in np.arange(-0.38 * fs, 0.38 * fs, 45000) if abs(o - vfo) > 45000 and abs(o) > 3000]
                rng.shuffle(offs)
                for o in offs[:3]:
                    z = channel(x, fs, float(o))
                    bg["test" if d == "1227" else "train"].append(torch.from_numpy(np.round(z.view(np.float32)).clip(-32767, 32767).astype(np.int16)))
        except Exception as e:  # noqa: BLE001
            print("skip", b, repr(e)[:100])
    for k, v in bg.items():
        torch.save(v, os.path.join(work, f"bg_{k}.pt"))
        print(k, len(v), "channels", sum(len(a) for a in v) / 2 / FS, "s")
    torch.save(real, os.path.join(work, "real.pt"))
    print("real", len(real), {k: sum(r["kind"] == k for r in real) for k in ("ax100", "geoscan", "g3ruh", "bpsk", "asrtu")})


SURE = {"geoscan": 0, "g3ruh": 0, "ax100": 0, "usp": 0, "bpsk2k4": 1, "asrtu": 1}       # decoder -> kind
PRE = 1.4                                                              # s kept before a frame's end


def one2(a):
    """One recording: (day, backgrounds, frames)"""
    p, txt, seed = a
    x, fs, m = wav(p)
    i16 = lambda z: np.round(z.view(np.float32)).clip(-32767, 32767).astype(np.int16)
    fr = {}
    for l in open(txt):
        v = l.split()
        if len(v) == 5 and (v[3] == "1" or v[1] in ("ax100", "usp", "geoscan", "asrtu")):
            fr.setdefault((v[4], round(float(v[2]) / 2)), []).append((float(v[0]), v[1], float(v[2])))
    fr = [(float(np.median([q[0] for q in v])), v[0][1], v[0][2]) for v in fr.values()]
    out = []
    for f in sorted({round(q[0], -3) for q in fr}):
        z = channel(x, fs, f)
        for g, k, t in fr:
            i = int((t - PRE) * FS)
            if round(g, -3) == f and i >= 0 and i + int(1.6 * FS) <= len(z):
                out.append({"kind": k, "rec": os.path.basename(p)[:-4], "iq": i16(z[i:i + int(1.6 * FS)])})
    bg = []
    if "center_hz" in m:
        vfo = m.get("vfo_hz", m["center_hz"]) - m["center_hz"]
        offs = [o for o in np.arange(-0.38 * fs, 0.38 * fs, 45000) if abs(o - vfo) > 45000 and abs(o) > 3000 and all(abs(o - q[0]) > 40000 for q in fr)]
        np.random.default_rng(seed).shuffle(offs)
        bg = [i16(channel(x[:2 * int(min(len(x) // 2, 60 * fs))], fs, float(o))) for o in offs[:2]]
    return day(p, m), bg, out


def prep2(rec, band, work):
    from multiprocessing import Pool
    os.makedirs(work, exist_ok=True)
    jobs, seen = [], set()
    for p in sorted(glob.glob(os.path.join(rec, "**", "*.wav"), recursive=True)):
        b = os.path.basename(p)[:-4]
        if b not in seen and os.path.exists(os.path.join(band, b + ".txt")):
            seen.add(b); jobs.append((p, os.path.join(band, b + ".txt"), len(jobs)))
    bg, real = {"train": [], "test": []}, {"train": [], "test": []}
    with Pool(4) as pool:
        for d, b, f in pool.imap_unordered(one2, jobs, chunksize=4):
            k = "test" if d == "1227" else "train"
            bg[k] += [torch.from_numpy(v) for v in b]
            real[k] += [dict(q, iq=torch.from_numpy(q["iq"])) for q in f]
    rng = np.random.default_rng(7)
    for k, cap in (("train", 9000), ("test", 3500)):                     # seconds that fit the card
        rng.shuffle(bg[k])
        n, keep = 0, []
        for v in bg[k]:
            if n < cap * FS * 2: keep.append(v); n += len(v)
        torch.save(keep, os.path.join(work, f"bg_{k}.pt"))
        torch.save(real[k], os.path.join(work, f"frames_{k}.pt"))
        c = {}
        for q in real[k]: c[q["kind"]] = c.get(q["kind"], 0) + 1
        print(k, len(bg[k]), "channels,", round(n / 2 / FS), "s kept;", len(real[k]), "frames", c, flush=True)


class Frames:
    """Decoded frames of real satellites, made weaker"""
    def __init__(self, path):
        self.f = torch.load(path)
        self.x = torch.stack([q["iq"].view(-1, 2) for q in self.f]).to(dev)
        self.k = torch.tensor([SURE[q["kind"]] for q in self.f], device=dev)
        n = {}                                                          # every decoder's frames weigh the same
        for q in self.f: n[q["kind"]] = n.get(q["kind"], 0) + 1
        self.p = torch.tensor([1.0 / n[q["kind"]] for q in self.f], device=dev)

    def cut(self, i):
        """The window holds the last 0.3 s before the frame's end"""
        s = ((PRE - T / FS) * FS + torch.rand(len(i), device=dev) * (T - 0.3 * FS)).long().clamp(max=self.x.shape[1] - T)
        return torch.view_as_complex(self.x[i[:, None], s[:, None] + torch.arange(T, device=dev)].float())

    def draw(self, n):
        i = torch.multinomial(self.p, n, replacement=True)
        y = self.cut(i) * torch.exp(2j * np.pi * (u(n, -9000, 9000) * torch.arange(T, device=dev)[None] / FS + torch.rand(n, 1, device=dev)))
        y = torch.where(torch.rand(n, 1, device=dev) < 0.5, y, y.conj())
        y = weaker(y, u(n, 0, 18)[:, 0] * (torch.rand(n, device=dev) < 0.8))
        lab = torch.zeros(n, len(KINDS), device=dev)
        lab[torch.arange(n), self.k[i]] = 1
        return y, lab


def weaker(y, db):
    s = (noise_density(y) / (10000 / FS) * (10 ** (db / 10) - 1)).sqrt()
    return y + s[:, None] * torch.randn_like(y)


class Backgrounds:
    def __init__(self, path):
        a = [v for v in torch.load(path) if len(v) >= 2 * T + 4]
        self.len = torch.tensor([len(v) // 2 for v in a], device=dev)
        self.off = torch.cumsum(self.len, 0) - self.len
        self.x = torch.cat([v[:len(v) // 2 * 2].view(-1, 2) for v in a]).to(dev)
        self.p = (self.len / self.len.sum()).float()

    def draw(self, n):
        i = torch.multinomial(self.p, n, replacement=True)
        s = self.off[i] + (torch.rand(n, device=dev) * (self.len[i] - T)).long()
        y = self.x[s[:, None] + torch.arange(T, device=dev)].float()
        y = torch.view_as_complex(y)
        y = y * torch.exp(2j * np.pi * torch.rand(n, 1, device=dev))
        return torch.where(torch.rand(n, 1, device=dev) < 0.5, y, y.conj())        # mirrored spectrum too


def lowpass(x, bw):
    """x (B, T) limited to +-bw Hz (B,), soft edges"""
    f = torch.fft.fftfreq(T, 1 / FS, device=dev)[None].abs()
    return torch.fft.ifft(torch.fft.fft(x) * torch.sigmoid((bw[:, None] - f) / 200))


def u(n, a, b):
    return a + (b - a) * torch.rand(n, 1, device=dev)


def synth(kind):
    """Unit power signals (B, T) of the given kinds (B,), and how much of the window they fill"""
    n = len(kind)
    t = torch.arange(T, device=dev)[None].float()
    out = torch.zeros(n, T, dtype=torch.complex64, device=dev)
    phase0 = 2 * np.pi * torch.rand(n, 1, device=dev)
    k = kind == 0                                                       # FSK / GFSK / GMSK
    if k.any():
        m = int(k.sum())
        rates = torch.tensor([1200., 2400., 4800., 9600., 9600., 9600., 9600., 19200.], device=dev)
        baud = rates[torch.randint(len(rates), (m,), device=dev)][:, None]
        h = u(m, 0.45, 1.05)
        bits = (torch.rand(m, T, device=dev) < 0.5).float() * 2 - 1
        pre = torch.rand(m, 1, device=dev) < 0.3                         # packets begin with 0101
        alt = (torch.arange(T, device=dev)[None] % 2).float() * 2 - 1
        npre = u(m, 30, 300)
        bits = torch.where(pre & (torch.arange(T, device=dev)[None] < npre), alt, bits)
        nrz = torch.gather(bits, 1, (t * baud / FS).long().clamp(max=T - 1)).to(torch.complex64)
        f = lowpass(nrz, (baud * u(m, 0.4, 1.0))[:, 0]).real
        out[k] = torch.exp(1j * (np.pi * h * baud / FS * torch.cumsum(f, 1)))
    k = kind == 1                                                       # BPSK
    if k.any():
        m = int(k.sum())
        baud = torch.tensor([1200., 2400., 4800., 9600., 19200.], device=dev)[torch.randint(5, (m,), device=dev)][:, None]
        bits = (torch.rand(m, T, device=dev) < 0.5).float() * 2 - 1
        s = lowpass(torch.gather(bits, 1, (t * baud / FS).long()).to(torch.complex64), (baud * u(m, 0.5, 1.2))[:, 0])
        out[k] = s / s.abs().pow(2).mean(1, keepdim=True).sqrt()
    k = kind == 2                                                       # Morse
    if k.any():
        m = int(k.sum())
        dot = u(m, 0.04, 0.12) * FS
        key = (torch.rand(m, 200, device=dev) < 0.6).float()
        s = torch.gather(key, 1, (t / dot).long().clamp(max=199))
        s = lowpass(s.to(torch.complex64), torch.full((m,), 150.0, device=dev))
        out[k] = s / s.abs().pow(2).mean(1, keepdim=True).sqrt().clamp(min=0.2)
    k = kind == 3                                                       # AFSK in FM
    if k.any():
        m = int(k.sum())
        bits = torch.rand(m, T, device=dev) < 0.5
        tone = torch.where(torch.gather(bits, 1, (t * 1200 / FS).long()), 1200.0, 2200.0)
        a = torch.sin(2 * np.pi * torch.cumsum(tone, 1) / FS)
        out[k] = torch.exp(1j * 2 * np.pi * u(m, 1500, 3500) / FS * torch.cumsum(a, 1))
    k = kind == 4                                                       # LoRa-like chirps, 10 - 42 kHz
    if k.any():
        m = int(k.sum())
        bw = torch.tensor([10400., 15600., 20800., 31250., 41700.], device=dev)[torch.randint(5, (m,), device=dev)][:, None]
        sf = torch.randint(7, 11, (m, 1), device=dev).float()
        ts = 2 ** sf / bw * FS
        sym = torch.rand(m, T // 50, device=dev)
        sym[:, :8] = 0
        x = (t / ts + torch.gather(sym, 1, (t / ts).long().clamp(max=T // 50 - 1))) % 1.0
        up = torch.where(torch.rand(m, 1, device=dev) < 0.85, 1.0, -1.0)
        out[k] = torch.exp(1j * 2 * np.pi * torch.cumsum(up * bw * (x - 0.5), 1) / FS)
    # burst: where it starts and ends; carriers fill the window more often
    dur = torch.where((torch.rand(n, 1, device=dev) < 0.3) | (kind == 2)[:, None], torch.full((n, 1), 2.0 * T, device=dev), u(n, 0.03, 0.6) * FS)
    start = u(n, 0, 1) * (T - 0.02 * FS)
    start = torch.where(dur > T, torch.full_like(start, -1.0), start)
    on = ((t >= start) & (t < start + dur)).float()
    off = u(n, -14000, 14000) + u(n, -40, 40) * 0
    drift = u(n, -150, 150)                                             # Hz per s
    ph = 2 * np.pi * (off * t / FS + 0.5 * drift * (t / FS) ** 2) + phase0
    fade = 1 + 0.4 * torch.rand(n, 1, device=dev) * torch.sin(2 * np.pi * u(n, 0.3, 3) * t / FS + phase0)
    return out * torch.exp(1j * ph) * on * fade, on.mean(1)


def noise_density(y):
    """Median power per bin -> noise power in 10 kHz (exponential distribution: median = ln 2 mean)"""
    s = torch.stft(y, NF, HOP, window=torch.hann_window(NF, device=dev), return_complex=True, center=False).abs() ** 2
    w = torch.hann_window(NF, device=dev).pow(2).sum()
    return s.flatten(1).median(1).values / np.log(2) / w * (10000 / FS)


def mix(bg, n, snr=None, frac=0.6, kind=None, spurs=False, dilute=False):
    """(IQ, labels, SNR in 10 kHz): share `frac` of the windows gets a signal"""
    y = bg.draw(n)
    if dilute:                                                           # as the decoded frames get it: added noise alone is no signal
        y = weaker(y, u(n, 0, 20)[:, 0] * (torch.rand(n, device=dev) < 0.7))
    lab = torch.zeros(n, len(KINDS), device=dev)
    kind = torch.randint(len(KINDS), (n,), device=dev) if kind is None else torch.full((n,), kind, device=dev)
    has = torch.rand(n, device=dev) < frac
    s, _ = synth(kind)
    db = u(n, -9, 14)[:, 0] if snr is None else torch.full((n,), float(snr), device=dev)
    db = db - (kind == 2) * 8.0                                          # a narrow one shows earlier
    a = (noise_density(y) * 10 ** (db / 10)).sqrt()
    y = y + s * (a * has)[:, None]
    if spurs:                                                            # steady carriers of the receiver and of the house: no signal
        t = torch.arange(T, device=dev)[None].float() / FS
        for _ in range(2):
            on = torch.rand(n, device=dev) < 0.25
            c = torch.exp(2j * np.pi * (u(n, -23000, 23000) * t + 0.5 * u(n, -60, 60) * t ** 2 + torch.rand(n, 1, device=dev)))
            w = torch.where(torch.rand(n, 1, device=dev) < 0.3, 1 + u(n, 0, 0.5) * torch.sin(2 * np.pi * (u(n, 40, 400) * t)), torch.ones(n, 1, device=dev))
            y = y + c * w * ((noise_density(y) * 10 ** (u(n, -20, 8)[:, 0] / 10)).sqrt() * on)[:, None]
    lab[has, kind[has]] = 1
    return y, lab, db


# ---------------------------------------------------------------- network
class Net(nn.Module):
    """Spectrogram -> one score per kind and place; the window's score is the highest"""
    def __init__(self, c=(16, 32, 48, 64, 64)):
        super().__init__()
        self.register_buffer("win", torch.hann_window(NF))
        L, i = [], 1
        for k, o in enumerate(c):
            if i == 1:
                L += [nn.Conv2d(1, o, 5, 2, 2, bias=False), nn.BatchNorm2d(o), nn.ReLU()]
            else:
                L += [nn.Conv2d(i, i, (5, 3), (2, 2) if k < 4 else 1, (2, 1), groups=i, bias=False), nn.BatchNorm2d(i), nn.ReLU(),
                      nn.Conv2d(i, o, 1, bias=False), nn.BatchNorm2d(o), nn.ReLU(),
                      nn.Conv2d(o, o, 3, 1, 1, groups=o, bias=False), nn.BatchNorm2d(o), nn.ReLU(), nn.Conv2d(o, o, 1, bias=False), nn.BatchNorm2d(o), nn.ReLU()]
            i = o
        self.body = nn.Sequential(*L)
        self.head = nn.Conv2d(i, len(KINDS), 1)

    def spec(self, y):
        s = torch.stft(y, NF, HOP, window=self.win, return_complex=True, center=False).abs() ** 2
        s = torch.fft.fftshift(s, 1)[:, 12:-12]                          # without the filter edges
        return torch.log10(s / s.flatten(1).median(1).values.clamp(min=1e-9)[:, None, None] + 1e-2)

    def forward(self, y):
        m = self.head(self.body(self.spec(y)[:, None])).flatten(2)
        return torch.logsumexp(m * 2, 2) / 2 - np.log(m.shape[2]) / 2


def energy(y):
    """The present way: strongest 10 kHz x 30 ms patch over the median, dB"""
    s = torch.stft(y, NF, HOP, window=torch.hann_window(NF, device=dev), return_complex=True, center=False).abs() ** 2
    s = torch.fft.fftshift(s, 1)[:, 12:-12]
    q = F.avg_pool2d(s[:, None], (51, 12), (8, 4)).flatten(1)
    return 10 * torch.log10(q.amax(1) / q.median(1).values.clamp(min=1e-9))


@torch.no_grad()
def scores(net, make, n, bs=128):
    a, b = [], []
    for _ in range(0, n, bs):
        y = make(bs)
        a.append(net(y)); b.append(energy(y))
    return torch.cat(a), torch.cat(b)


@torch.no_grad()
def evaluate(work, net, full=False):
    net.eval()
    bg = Backgrounds(os.path.join(work, "bg_test.pt"))
    torch.manual_seed(1)
    n0, e0 = scores(net, bg.draw, 24000 if full else 12000)
    tn = torch.stack([n0[:, i].quantile(1 - 0.01 / len(KINDS)) for i in range(len(KINDS))])       # 1 % false alarms on real
    te = e0.quantile(0.99).item()                                       # background, a fifth for each kind
    res = {"threshold": tn.tolist(), "false_alarms": (n0 > tn).any(1).float().mean().item(), "energy_threshold_db": te, "synthetic": {}, "real": {}}
    for k, name in enumerate(KINDS):
        rows = []
        for snr in range(-9, 13, 3 if not full else 1):
            a, b = scores(net, lambda n: mix(bg, n, snr, 1.0, k)[0], 1024 if full else 384)
            rows.append((snr, (a > tn).any(1).float().mean().item(), (b > te).float().mean().item()))
        res["synthetic"][name] = rows
    # real signals: windows that hold one (the energy detector sees it clearly), then noise on top
    fp = os.path.join(work, "frames_test.pt")
    if os.path.exists(fp):                                              # chosen by what decodes, not by a detector
        fr = Frames(fp)
        lv = {}
        res["false_alarms_noise"] = {}

        def level(add):
            """Thresholds for 1 % false alarms on background with the same noise added; else the added noise itself counts as a find"""
            if add not in lv:
                a, b = scores(net, lambda n: weaker(bg.draw(n), torch.full((n,), float(add), device=dev)), 12000)
                res["false_alarms_noise"][add] = (a > tn).any(1).float().mean().item()
                lv[add] = (torch.stack([a[:, j].quantile(1 - 0.01 / len(KINDS)) for j in range(len(KINDS))]), b.quantile(0.99).item())
            return lv[add]
        for k in SURE:
            i = torch.tensor([j for j, q in enumerate(fr.f) if q["kind"] == k], device=dev, dtype=torch.long)
            for add in range(0, 25, 3) if len(i) else ():
                ta, ea = level(add)
                pick = res["real"].setdefault(k, {}).setdefault(add, [0, 0, 0])
                for _ in range(max(1, 400 // len(i))):
                    for j in i.split(128):
                        y = weaker(fr.cut(j), torch.full((len(j),), float(add), device=dev))
                        pick[0] += len(y); pick[1] += (net(y) > ta).any(1).sum().item(); pick[2] += (energy(y) > ea).sum().item()
        net.train()
        return res
    for r in torch.load(os.path.join(work, "real.pt")):
        x = torch.view_as_complex(r["iq"].to(dev).float().view(-1, 2))
        w = x.unfold(0, T, T // 2)
        e = torch.cat([energy(q) for q in w.split(64)])
        if (e > te + 2).sum() < 1:
            continue
        w = w[e > te + 2][:48]
        nd = noise_density(w)
        g = res["real"].setdefault(r["kind"], {})
        for add in range(0, 17, 2):
            sig = (nd / (10000 / FS) * (10 ** (add / 10) - 1)).sqrt()[:, None]
            y = torch.cat([w + sig * torch.randn_like(w) for _ in range(4)])
            pick = g.setdefault(add, [0, 0, 0])
            pick[0] += len(y); pick[1] += (net(y) > tn).any(1).sum().item(); pick[2] += (energy(y) > te).sum().item()
    net.train()
    return res


def show(r, out=print):
    out(f"thresholds (1 % false alarms on background of another day): net {' '.join(f'{v:.1f}' for v in r['threshold'])} ({100 * r['false_alarms']:.2f} %), energy {r['energy_threshold_db']:.1f} dB")
    if r.get("false_alarms_noise"):
        out("  false alarms at the fixed threshold with noise added: " + "  ".join(f"+{a}dB {100 * v:.1f} %" for a, v in r["false_alarms_noise"].items()))
    for k, rows in r["synthetic"].items():
        out(f"  {k:5} " + "  ".join(f"{s:+d}dB {100 * a:.0f}/{100 * b:.0f}" for s, a, b in rows) + "   (% found: net/energy)")
    for k, g in r["real"].items():
        out(f"  real {k:8} " + "  ".join(f"+{a}dB {100 * v[1] / v[0]:.0f}/{100 * v[2] / v[0]:.0f}" for a, v in g.items()) + f"   ({g[0][0]} windows)")


def train(work, until, wide=False):
    end = time.mktime(time.strptime(time.strftime("%Y-%m-%d ") + until, "%Y-%m-%d %H:%M"))
    end += 86400 if end < time.time() else 0
    bg = Backgrounds(os.path.join(work, "bg_train.pt"))
    fp = os.path.join(work, "frames_train.pt")
    frames = Frames(fp) if os.path.exists(fp) else None
    log = lambda s: (print(time.strftime("%H:%M:%S ") + s, flush=True), open(os.path.join(work, "train.log"), "a").write(time.strftime("%H:%M:%S ") + s + "\n"))
    size = (24, 48, 80, 112, 112) if wide else (16, 32, 48, 64, 64)
    net = Net(size).to(dev)
    ema = Net(size).to(dev); ema.load_state_dict(net.state_dict())
    log(f"{sum(p.numel() for p in net.parameters())} parameters, background {len(bg.x) / FS:.0f} s")
    opt = torch.optim.AdamW(net.parameters(), 2e-3, weight_decay=1e-3)
    t0, step, run, last, best = time.time(), 0, 0.0, 0.0, -1.0
    while time.time() < end - 120:
        q = (time.time() - t0) / (end - 120 - t0)
        for g in opt.param_groups:
            g["lr"] = 2e-3 * min(1, step / 500) * (0.02 + 0.98 * 0.5 * (1 + np.cos(np.pi * q)))
        with torch.no_grad():
            y, lab, db = mix(bg, 96, spurs=True, dilute=True)
            # signals nobody could find teach nothing
            wt = torch.where((lab.sum(1) > 0) & (db < -8), 0.3, 1.0)
            if frames:
                a, b = frames.draw(32)
                y, lab, wt = torch.cat([y[:80], a]), torch.cat([lab[:80], b]), torch.cat([wt[:80], torch.ones(32, device=dev)])
        l = (F.binary_cross_entropy_with_logits(net(y), lab, reduction="none").mean(1) * wt).mean()
        opt.zero_grad(); l.backward()
        nn.utils.clip_grad_norm_(net.parameters(), 2.0)
        opt.step()
        with torch.no_grad():
            for a, b in zip(ema.state_dict().values(), net.state_dict().values()):
                a.lerp_(b, 0.002) if a.is_floating_point() else a.copy_(b)
        run = l.item() if step == 0 else run + (l.item() - run) * 0.01
        step += 1
        if step in (300, 1500) or time.time() - last > 1500:
            last = time.time()
            r = evaluate(work, ema)
            s = 0.5 * np.mean([a for rows in r["synthetic"].values() for _, a, _ in rows]) + 0.5 * np.mean([v[1] / v[0] for g in r["real"].values() for v in g.values()])
            torch.save({"net": ema.state_dict(), "step": step, "res": r}, os.path.join(work, "last.pt"))
            if s > best:
                best = s
                torch.save({"net": ema.state_dict(), "step": step, "res": r}, os.path.join(work, "best.pt"))
            log(f"step {step}, loss {run:.4f}, found on average {s:.3f}, {step / (time.time() - t0):.1f} steps/s")
            show(r, log)
    r = evaluate(work, ema, True)
    torch.save({"net": ema.state_dict(), "step": step, "res": r}, os.path.join(work, "final.pt"))
    json.dump(r, open(os.path.join(work, "final.json"), "w"))
    log(f"FINAL step {step}")
    show(r, log)


if __name__ == "__main__":
    a = sys.argv[1:]
    if a[0] == "prep":
        prep(a[1], a[2])
    elif a[0] == "prep2":
        prep2(a[1], a[2], a[3])
    elif a[0] == "train":
        train(a[1], a[a.index("--until") + 1], "--wide" in a)
    else:
        c = torch.load(a[2] if len(a) > 2 else os.path.join(a[1], "best.pt"))
        w = [v.shape[0] for k, v in c["net"].items() if k.startswith("body") and v.dim() == 4 and v.shape[1] != 1]
        n = Net((c["net"]["body.0.weight"].shape[0], *w[::2])).to(dev); n.load_state_dict(c["net"])
        show(evaluate(a[1], n, True))

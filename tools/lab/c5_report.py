#!/usr/bin/env python3
"""Report and charts for the ESP32-C5 overnight run (tools/lab/c5_night.py).

    python tools/lab/c5_report.py OUT_DIR --run1 DIR --run2 DIR [--ota DIR] [--logs FILE ...]

run1: the first night run (its tuning range, spurs and Wi-Fi parts are valid; its other parts lost
the tone to crystal drift). run2: the re-run with the generator locked to the C5 (gain, linearity,
passband, sensitivity, soak). ota: the evening's over-the-air sweep (c6_sens.py on the C5).
Copies the raw results into OUT_DIR and writes report.md plus PNG charts there.
"""
import argparse, json, os, shutil
from datetime import datetime
import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt

ap = argparse.ArgumentParser()
ap.add_argument("out"); ap.add_argument("--run1", required=True); ap.add_argument("--run2", required=True)
ap.add_argument("--ota"); ap.add_argument("--logs", nargs="*", default=[])
ap.add_argument("--run2b", help="a later run whose passband, sens, soak and locks replace run2's")
ap.add_argument("--title", default="ESP32-C5 conducted characterization, overnight 2026-12-21/22")
ap.add_argument("--runs-md", help="markdown file that replaces the default description of the runs")
ap.add_argument("--summary-md", help="markdown file that replaces the default summary (its figures are from the first night)")
a = ap.parse_args()
os.makedirs(a.out, exist_ok=True)
R1 = json.load(open(os.path.join(a.run1, "results.json")))
R2 = json.load(open(os.path.join(a.run2, "results.json")))
OTA = json.load(open(os.path.join(a.ota, "results.json"))) if a.ota else None
if a.run2b:
    R2b = json.load(open(os.path.join(a.run2b, "results.json")))
    for k in ("passband", "sens", "soak", "locks"):
        if k in R2b:
            R2[k] = R2b[k]
    shutil.copy(os.path.join(a.run2b, "results.json"), os.path.join(a.out, "results_run2b.json"))
for src, name in ((a.run1, "run1"), (a.run2, "run2"), (a.ota, "ota")):
    if src:
        shutil.copy(os.path.join(src, "results.json"), os.path.join(a.out, f"results_{name}.json"))
for f in a.logs:
    shutil.copy(f, os.path.join(a.out, os.path.basename(f)))

# reference palette (dataviz skill), light surface
S1, S2, S3 = "#257de0", "#f47230", "#00b894"
INK, INK2, GRID = "#191919", "#666666", "#e6e6e6"
plt.rcParams.update({"font.size": 10, "axes.edgecolor": INK2, "axes.labelcolor": INK, "xtick.color": INK2,
                     "ytick.color": INK2, "axes.grid": True, "grid.color": GRID, "grid.linewidth": 0.8,
                     "axes.spines.top": False, "axes.spines.right": False, "legend.frameon": False,
                     "lines.linewidth": 2, "lines.markersize": 5, "savefig.dpi": 130})
NOTE = "Levels: HackRF nominal output (P0 -48 dBm) through 2 x 30 dB; about +-3 dB at 2.4 GHz, reads high at 5 GHz"


def fig(title, w=8, h=4.4):
    f, ax = plt.subplots(figsize=(w, h))
    ax.set_title(title, loc="left", color=INK, fontsize=12)
    f.text(0.01, 0.01, NOTE, color=INK2, fontsize=7)
    return f, ax


def save(f, name):
    f.tight_layout(rect=(0, 0.03, 1, 1)); f.savefig(os.path.join(a.out, name)); plt.close(f)
    return name


charts = {}
# ---- 1 linearity
f, ax = fig("C5 at 2440.3 MHz: tone level out vs level in")
for g, col in (("72", S1), ("40", S2)):
    rows = [r for r in R2["linearity"][g] if "peak_dbfs" in r]
    ax.plot([r["level"] for r in rows], [r["peak_dbfs"] for r in rows], "o-", color=col, label=f"gain {g}")
ax.set_xlabel("input level (dBm, nominal)"); ax.set_ylabel("tone peak (dBFS, app spectrum)"); ax.legend(loc="upper left")
charts["linearity"] = save(f, "linearity.png")

# ---- 2 C/N0 vs level
f, ax = fig("C5 at 2440.3 MHz: carrier to noise density vs input level")
for g, col in (("72", S1), ("40", S2)):
    rows = [r for r in R2["linearity"][g] if "cn0_dbhz" in r]
    ax.plot([r["level"] for r in rows], [r["cn0_dbhz"] for r in rows], "o-", color=col, label=f"gain {g}")
ax.set_xlabel("input level (dBm, nominal)"); ax.set_ylabel("C/N0 (dB-Hz)"); ax.legend(loc="upper left")
charts["cn0"] = save(f, "cn0_vs_level.png")

# ---- 3 decode vs C/N0
f, ax = fig("9600 bd G3RUH frames decoded vs C/N0 (CW: filled = decoded)")
series = [(R2["sens"].get("2440300000", []), S1, "2440.3 MHz, conducted"),
          (R2["sens"].get("2405300000", []), S2, "2405.3 MHz, conducted")]
if OTA:
    series.append((OTA["rows"], S3, "2440.3 MHz, over the air (Wi-Fi around)"))
for rows, col, lab in series:
    rows = [r for r in rows if r.get("cn0_dbhz") is not None and (r.get("g3ruh_success") is not None)]
    rows.sort(key=lambda r: r["cn0_dbhz"])
    x = [r["cn0_dbhz"] for r in rows]; y = [100 * r["g3ruh_success"] for r in rows]
    ax.plot(x, y, "-", color=col, label=lab)
    for r, xi, yi in zip(rows, x, y):
        ax.plot([xi], [yi], "o", markersize=7, markeredgecolor=col, markerfacecolor=col if r.get("cw_ok") else "white")
ax.set_xlabel("C/N0 (dB-Hz)"); ax.set_ylabel("9k6 frames decoded (%)"); ax.set_ylim(-3, 103); ax.legend(loc="upper left")
charts["decode"] = save(f, "decode_vs_cn0.png")

# ---- 4 gain sweep
f, ax = fig("SNR of a -90 dBm tone vs gain index")
for hz, col, lab in (("2440300000", S1, "2440.3 MHz"), ("5800000000", S2, "5800 MHz (HackRF level lower)")):
    rows = [r for r in R2["gain_sweep"].get(hz, []) if "peak_snr_db" in r["tone"]]
    ax.plot([r["gain"] for r in rows], [r["tone"]["peak_snr_db"] for r in rows], "o-", color=col, label=lab)
ax.set_xlabel("gain index (GAIN MANUAL)"); ax.set_ylabel("tone SNR in a 61 Hz bin (dB)"); ax.legend(loc="upper left")
charts["gain"] = save(f, "gain_sweep.png")

# ---- 5 tuning range
rng = [r for r in R1["range"] if "tone" in r and "peak_snr_db" in r["tone"]]
f, axs = plt.subplots(1, 2, figsize=(10, 4.4), sharey=True, gridspec_kw={"width_ratios": [1, 1.4]})
for ax, lo, hi in ((axs[0], 2000, 3050), (axs[1], 3950, 6050)):
    rr = [r for r in rng if lo <= r["mhz"] <= hi]
    ax.plot([r["mhz"] for r in rr], [r["tone"]["peak_snr_db"] for r in rr], "o-", color=S1)
    ax.axhline(10, color=INK2, linewidth=1, linestyle=":")
    ax.set_xlim(lo, hi); ax.set_xlabel("frequency (MHz)")
axs[0].set_ylabel("SNR of a -100 dBm tone (dB)")
axs[0].set_title("Tuning range (firmware accepts 2150-5975 MHz)", loc="left", color=INK, fontsize=12)
refused = [r["mhz"] for r in R1["range"] if "error" in r]
f.text(0.01, 0.01, NOTE + f"; tune refused at {', '.join('%.0f' % m for m in refused)} MHz", color=INK2, fontsize=7)
charts["range"] = save(f, "tuning_range.png")

# ---- 6 passband
f, ax = fig("Passband at 2440.3 MHz: tone and its alias, dB over the floor")
for rate, col in (("250000", S1), ("125000", S2)):
    rows = R2["passband"].get(rate, [])
    inb = [r for r in rows if r["tone"] is not None and abs(r["off"]) > 1]
    ax.plot([r["off"] / 1e3 for r in inb], [r["tone"] for r in inb], "o-", color=col, markersize=3, label=f"{int(rate) / 1e3:g} kS/s, tone in band")
    out = [r for r in rows if r["tone"] is None]
    ax.plot([r["strongest"]["hz_off"] / 1e3 for r in out], [r["strongest"]["over_floor"] for r in out], "x", color=col,
            label=f"{int(rate) / 1e3:g} kS/s, alias of a tone outside")
ax.set_xlabel("offset from the centre (kHz); aliases plotted where they land"); ax.set_ylabel("dB over the floor"); ax.legend(loc="lower center", fontsize=8)
charts["passband"] = save(f, "passband.png")

# ---- 7 soak
soak = [r for r in R2.get("soak", []) if "tone" in r]
locks = [l for l in R2.get("locks", []) if l["mhz"] == 2440.3]
t0 = datetime.strptime(soak[0]["t"], "%Y-%m-%d %H:%M:%S")
f, axs = plt.subplots(2, 1, figsize=(8, 5.6), sharex=True)
axs[0].set_title("Soak at 2440.3 MHz, gain 72 (every 10 min)", loc="left", color=INK, fontsize=12)
day = soak[0]["t"][:10]
def hours(ts):
    d = datetime.strptime(ts if len(ts) > 8 else f"{day} {ts}", "%Y-%m-%d %H:%M:%S")
    h = (d - t0).total_seconds() / 3600
    return h + 24 if h < -12 else h
lk = [(hours(l["t"]), l["ppm"]) for l in locks if hours(l["t"]) >= -0.05]
axs[0].plot([x for x, _ in lk], [y for _, y in lk], "o-", color=S1, markersize=3)
axs[0].set_ylabel("C5 error vs HackRF (ppm)")
axs[1].plot([hours(r["t"]) for r in soak], [r["tone"]["peak_snr_db"] for r in soak], "o-", color=S2, markersize=3)
axs[1].set_ylabel("SNR of -110 dBm tone (dB)"); axs[1].set_xlabel(f"hours since {soak[0]['t']}")
f.text(0.01, 0.01, "dropped samples over the whole soak: %s" % max((r.get("status", {}).get("dropped") or 0) for r in soak), color=INK2, fontsize=7)
charts["soak"] = save(f, "soak.png")

# ---- report
def tbl(head, rows):
    return "\n".join(["| " + " | ".join(head) + " |", "|" + "---|" * len(head)] + ["| " + " | ".join(str(c) for c in r) + " |" for r in rows])

sens_rows = []
for hz, rows in R2["sens"].items():
    for r in rows:
        if r.get("cn0_dbhz") is None:
            continue
        sens_rows.append([f"{int(hz) / 1e6:.1f}", r["level"], f"{r['cn0_dbhz']:.1f}", "ok" if r.get("cw_ok") else "no",
                          f"{100 * r['g3ruh_success']:.0f} %"])
soak_dec = [r.get("decode") or r.get("decode_-118") for r in soak if r.get("decode") or r.get("decode_-118")]
cw_ok = sum(1 for d in soak_dec if d.get("cw_ok"))
ppms = [y for x, y in lk if x > 0.5]
md = f"""# {a.title}

Board: ESP32-C5 DevKit (u.FL), firmware 2026-12-21 3ab3b65+ (two-bank narrow I/Q, lab build).
It ran on a Xiaomi phone with SatHunterSDR (beta15-c5a), controlled over the lab link.

Generator: HackRF One (home unit) -> 30 dB + 30 dB -> C5 u.FL.

{NOTE}. Script: `tools/lab/c5_night.py`; this report: `tools/lab/c5_report.py`.

Runs:
- `results_run1.json` (21:08-23:06): its tuning range, spurs and Wi-Fi parts are used here. Its other parts lost the tone because the C5's crystal error drifted outside the measurement window. At 23:02 the HackRF stopped transmitting when a USB hub was replugged.
- `results_run2.json` (23:11-06:57): re-locks the generator to the C5's error per frequency. Gain, linearity, passband, sensitivity and the 7 h soak come from this run.
- `results_ota.json`: the evening's over-the-air sweep, with Wi-Fi around (for comparison).

## Summary

- **Sensitivity at 2440 MHz, gain 72:**
  - The noise floor N0 is about -158.5 dBm/Hz (C/N0 28.5 dB-Hz at -130 dBm), so the noise figure is about 15-16 dB on nominal levels.
  - CW at 15 wpm decodes down to about -118 dBm (40-41 dB-Hz); the soak decoded it {cw_ok} of {len(soak_dec)} times at -118 dBm.
  - 9600 bd G3RUH reaches 50 % frames at about -103 dBm (57 dB-Hz), the same C/N0 as the ESP32-C6.
- **Linearity:** at gain 72 linear to about -80 dBm, saturated at -75 dBm. Gain 40 is about 18 dB less sensitive and linear to -65 dBm (the HackRF's limit).
- **Gain:** at 2440 MHz the SNR plateaus from gain index 68. At 5800 MHz the indices 0-48 do almost nothing.
- **Tuning range:**
  - The firmware accepts 2150-5975 MHz.
  - Usable: 2200-2700 MHz and 4825-5975 MHz.
  - Dead: 2750-4800 MHz.
- **Passband:**
  - 250 kS/s: flat to +-60 kHz, -4 dB at +-100 kHz, -10 dB at +-120 kHz.
  - Image more than 45 dB down.
  - Aliases are only 18-30 dB down (CIC3), so trust only +-60 kHz when strong neighbours are present.
  - 125 kS/s: flat to +-30 kHz.
  - 62.5 kS/s (not shown): the overnight pass was invalid because the stream re-centred during it. A re-check on 2026-12-22 (`tools/lab/esp_rate_check.py`) found the frequency axis right at 250, 125 and 62.5 kS/s: every tone landed at the same place to within 50 Hz.
- **Crystal:** +{min(ppms):.2f} to +{max(ppms):.2f} ppm against the HackRF over the soak, no trend.
- **Soak:** 7 h, 0 dropped samples, floor and SNR within about 1 dB.

## Sensitivity (CW and 9k6 decode, gain 72)

![decode](decode_vs_cn0.png)

{tbl(["MHz", "level dBm", "C/N0 dB-Hz", "CW", "9k6 frames"], sens_rows)}

The decode sweep at 5800 MHz stopped after -90 dBm (48 dB-Hz). The HackRF's 5.8 GHz output has to be checked before it is re-run.

## Linearity and C/N0

![linearity](linearity.png)

![cn0](cn0_vs_level.png)

## Gain

![gain](gain_sweep.png)

## Tuning range

![range](tuning_range.png)

## Passband, image and aliasing

![passband](passband.png)

## Spurs (generator off)

{tbl(["centre MHz", "peaks (Hz from centre, dB over median)"], [[f"{r['centre_mhz']:.1f}", r['peaks_hz_db']] for r in R1.get('spurs', [])])}

## Wi-Fi picked up with no antenna (u.FL to the attenuators)

{tbl(["MHz", "bursts/s", "median ms", "99th pct over floor dB", "loud %"], [[r['mhz'], r['bursts_per_s'], r['burst_ms_median'], r['p99_over_floor_db'], r['loud_pct']] for r in R1.get('wifi', [])])}

## Soak

![soak](soak.png)
"""
import re
if a.runs_md:
    md = re.sub(r"(?s)(Runs:\n).*?(\n## Summary)", lambda m: m.group(1) + open(a.runs_md, encoding="utf-8").read().strip() + "\n" + m.group(2), md)
if a.summary_md:
    md = re.sub(r"(?s)(## Summary\n\n).*?(\n## Sensitivity)", lambda m: m.group(1) + open(a.summary_md, encoding="utf-8").read().strip() + "\n" + m.group(2), md)
open(os.path.join(a.out, "report.md"), "w", encoding="utf-8").write(md)
print("written", a.out, sorted(os.listdir(a.out)))

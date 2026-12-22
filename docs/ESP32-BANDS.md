# Where each ESP32 receives: frequency ranges, bands and repositories

Status: 2026-12-22. All the chips below use their Wi-Fi radio as a receiver: the RF dump is read out as I/Q, so the receiver is whatever the Wi-Fi front end, LO and filters can do. Levels and ranges come from the ESP-SDR upstream table (over the air, October 2026) and from our own conducted measurements. The C5 data is in [`measurements/2026-12-22_c5-conducted-overnight/`](../measurements/2026-12-22_c5-conducted-overnight/report.md).

## 1. Summary per chip

"Firmware accepts" is what `RANGE?` and the PLL allow. "Receives" is where a test tone was actually seen. "SatHunter tunes" is the range the app allows. In this table ✓ means a test tone was received at that frequency, and – means nothing was received.

| Chip | Firmware accepts | Receives (measured) | SatHunter tunes | Mode in SatHunterSDR |
|---|---|---|---|---|
| ESP32-S3 | 100–6000 MHz | 1850–2750 MHz (below 2210 through the 5/6 LO divider) | **2204–2804 MHz** | Full receiver: continuous I/Q 250 / 125 / 62.5 kS/s |
| ESP32-S31 | 100–6000 MHz | about 2150–2850 MHz | **2150–2850 MHz** | Full receiver: high-speed USB I/Q 4 / 8 / 16 / 20 MS/s |
| ESP32-C5 | 100–6000 MHz | 2150–2700 MHz and 4825–5975 MHz (conducted, ours); upstream: 2200, 2300–2650, 5180–5800 MHz | **2150–2900 and up to 6000 MHz** | Narrow I/Q 250 / 125 / 62.5 kS/s (two-bank ring, experimental), 2.4 **and 5 GHz** |
| ESP32-C6 | 100–6000 MHz | 1950–2850 MHz | **2150–2900 MHz** | Narrow I/Q 250 / 125 / 62.5 kS/s (experimental) |
| ESP32-C61 | 100–6000 MHz | 2200–2850 MHz | spectrum only | Spectrum and waterfall (snapshots) |
| ESP32 (classic) | 100–6000 MHz | 1850–2850 MHz | – | Not in the app |
| ESP32-C2 | 100–6000 MHz | 1850–2950 MHz (the widest) | – | Not in the app |
| ESP32-C3, S2 | 100–6000 MHz | 1850–2750 MHz (the S2 is the least sensitive) | spectrum only (C3) | Spectrum and waterfall |
| ESP32-H2 (802.15.4) | 100–6000 MHz | 2300–2650 MHz only | – | Not in the app |

Upstream table (ESP-SDR `docs/rx-controls.md`, "Measured reception range"):

| Chip | 1850 | 1950 | 2100 | 2200 | 2300–2650 | 2750 | 2850 | 2950 | 5180–5800 |
|---|---|---|---|---|---|---|---|---|---|
| C2 | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | |
| ESP32 | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | – | |
| C3, S2, S3 | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | – | – | |
| C6 | – | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | – | |
| C61, S31 | – | – | – | ✓ | ✓ | ✓ | ✓ | – | |
| C5 | – | – | – | ✓ | ✓ | – | – | – | ✓ |
| H2 | – | – | – | – | ✓ | – | – | – | |

Nothing was received at 1500–1800 or 3050 MHz on any chip.

Notes:
- **S3 in SatHunter:** 2204–2804 MHz, because the S3 stream tunes with an LO fs/4 below and a kHz offset.
  - The newest upstream firmware also reaches 1842–2209 MHz through the 5/6 divider (`FREQ 2001` programs a 2401.2 MHz PLL).
  - The app does not use that range yet.
- **C6 in SatHunter:** the app limits tuning to 2150 MHz and up. The chip itself also receives at 1950–2100 MHz, which would need the 5/6 divider path; it is not tested here.
- **C5:** the only chip with a 5 GHz path.
  - Its 2.4 GHz side ends lower (about 2700–2750 MHz) than on the S3 or C6.
  - 2750–4800 MHz is a dead gap; 3500 MHz is inside it.
  - ESPsoup reports 2130–2730 and 4790–5990 MHz for the same chip, matching ours within one step.
- **Gain:** the C5 needs gain index 70 or more at 2.4 GHz; below that its own noise sets the floor. At 5.8 GHz the indices 0–48 do almost nothing.
- **Anti-aliasing:** below 80 MS/s the dump drops samples with no anti-alias filter, so strong signals up to 20–50 MHz away fold in.
  - The analog `BANDWIDTH` filter helps. Its range per chip: C5 11–48 MHz, C6 12–54 MHz, S3 13–69 MHz, C61/S31 13–54 MHz, ESP32 12–67 MHz, C2 12–20 MHz, H2 4–11 MHz.
  - Measured on the C5 at 250 kS/s: a tone 150 kHz out of band folds back only 18 dB down.

## 2. C5 measured (conducted, 2026-12-21/22)

HackRF through 2 x 30 dB into the u.FL, the C5 on a phone, gain 72. A -100 dBm tone, SNR in a 20 kHz window. Levels are nominal: about ±3 dB at 2.4 GHz, and the HackRF's output falls at 5 GHz.

| Range | SNR |
|---|---|
| 2150 MHz | 19 dB (edge) |
| 2200–2400 MHz | 37–41 dB |
| 2410–2430 MHz | 33–36 dB (the house Wi-Fi leaks in) |
| 2440–2700 MHz | 42–47 dB |
| 2750–4800 MHz | nothing |
| 4825–4875 MHz | 12–19 dB (edge) |
| 4900–5150 MHz | 21–32 dB |
| 5175–5975 MHz | 20–29 dB |
| 6000 MHz | refused by the firmware |

At 2440 MHz:
- CW decodes down to about -118 dBm (40 dB-Hz).
- 9600 bd G3RUH reaches 50 % of frames at about -103 dBm (57 dB-Hz).
- The noise figure is about 15–16 dB.
- Linear to about -80 dBm at gain 72.

## 3. What falls inside these ranges

| Band | Frequencies | S3 | S31 | C6 | C5 | Notes |
|---|---|---|---|---|---|---|
| Space research / EESS S-band downlink (cubesats, e.g. Mauve 2250 MHz) | 2200–2290 MHz | ✓ (from 2204) | ✓ | ✓ | ✓ | The main SatHunter target besides 13 cm |
| Amateur 13 cm (Region 1) | 2300–2450 MHz | ✓ | ✓ | ✓ | ✓ | Amateur-satellite sub-band 2400–2450 MHz |
| ISM / Wi-Fi 2.4 GHz | 2400–2483.5 MHz | ✓ | ✓ | ✓ | ✓ | Strong local signals, which also alias in |
| MSS downlink (Globalstar) | 2483.5–2500 MHz | ✓ | ✓ | ✓ | ✓ | |
| LTE bands 7 / 38 / 40 / 41 | 2300–2690 MHz | ✓ | ✓ | ✓ | ✓ (to ~2700) | ESPsoup uses them for crystal calibration |
| Wi-Fi 5 GHz (UNII-1..3) | 5150–5895 MHz | – | – | – | ✓ | |
| Amateur 6 cm (5650–5850 MHz; satellite 5650–5670 up, 5830–5850 down) | 5650–5850 MHz | – | – | – | ✓ | |
| Analog FPV video 5.8 GHz (Raceband, Fatshark, Boscam, Lowband) | 5362–5945 MHz | – | – | – | ✓ | Wideband FM: C5VRX and ESPsoup TV |
| 2.4 GHz analog AV senders | 2414–2468 MHz | ✓ | ✓ | ✓ | ✓ | ESPsoup TV |
| 1.2/1.3 GHz FPV, GNSS L-band | 1.1–1.6 GHz | – | – | – | – | Below every chip's range |
| 3.5 GHz (5G n78) | 3300–3800 MHz | – | – | – | – | Inside the C5 gap |

## 4. Repositories

### Our own

| Repository | What | ESP chips |
|---|---|---|
| [z2labs/SatHunter-SDR](https://github.com/z2labs/SatHunter-SDR) | Android-first satellite SDR app (Rust core + Kotlin). Bundles and flashes ESP-SDR firmware. The C6/C5 narrow I/Q patches are in `firmware/patches-dev/`. Docs: `docs/ESP32.md` and this file. Lab tools: `tools/lab/` | S3, S31, C5, C6 (+ C61/C3 spectrum) |
| [z2labs/z2-web-sdr](https://github.com/z2labs/z2-web-sdr) | Browser client (Web Serial / WebUSB), live at z2labs.github.io/z2-web-sdr | S3 (+ HackRF, Ionos SDR) |
| [z2labs/SDRPlusPlus](https://github.com/z2labs/SDRPlusPlus) (`esp-sdr` branch) | Earlier SDR++ fork "Z2 SDR" (Android + desktop), to be retired | S3 |
| [z2labs/sdrpp-esp-sdr-source](https://github.com/z2labs/sdrpp-esp-sdr-source) | ESP-SDR source module for that fork, flasher and measurement tools | S3 |
| [z2labs/esp-sdr-bridge](https://github.com/z2labs/esp-sdr-bridge) | SpyServer / rtl_tcp bridge | S3 |
| [zodoczi/esp-sdr](https://github.com/zodoczi/esp-sdr) | Older firmware fork (S3 IQ stream with in-stream retune, branches `iq-smooth`, `s3-iq-stream`) | S3 |

### Upstream and others

| Repository | What | ESP chips | Frequencies |
|---|---|---|---|
| [ESPARGOS/esp-sdr](https://github.com/ESPARGOS/esp-sdr) | **ESP-SDR**, the upstream firmware (GPL-3.0-or-later). Spectrum, snapshot I/Q, S3 I/Q stream, S31 high-speed stream, `BANDWIDTH`, `RANGE?`. SatHunter pins commit `3ab3b65` (`firmware/esp-sdr.json`) | ESP32, S2, S3, S31, C2, C3, C5, C6, C61, H2 | the upstream table above |
| [pit711/ESPsoup](https://github.com/pit711/ESPsoup) | C5 scanner app (desktop): spectrum up to 80 MHz wide, analog TV, Wi-Fi channels, find-on-frequency with GPS heatmap. Also RTL-SDR/PlutoSDR and an MR60BHA2 60 GHz radar tool | C5 (radar tool: C6 kit) | 2.13–2.73 and 4.79–5.99 GHz |
| [pit711/espsoup-firmware](https://github.com/pit711/espsoup-firmware) | ESPsoup's ESP-SDR fork. Continuous capture (91–96 % duty), a gap-free PARLIO path (4+4 bit), hardware DC calibration, `TUNEM` driver tuning above 5.7 GHz | C5 | as above |
| [konradit/C5VRX](https://github.com/konradit/C5VRX) (its docs name `Twotoz/C5VRX` as canonical) | Standalone analog 5.8 GHz FPV receiver on the XIAO ESP32-C5. 40 MS/s I/Q from the modem diagnostic bus via PARLIO, WBFM, CVBS out through a resistor DAC | C5 | 5.8 GHz FPV, 48 channels |

## 5. Choosing a chip

- **2.2–2.8 GHz satellites, full receiver on a phone:** ESP32-S3 (proven, 250 kS/s continuous) or ESP32-C6 (narrow I/Q, cheap).
- **Wide spans (up to 20 MS/s) at 2.15–2.85 GHz:** ESP32-S31 over high-speed USB.
- **5 GHz (amateur 6 cm, FPV, 5 GHz Wi-Fi) plus 2.4 GHz:** ESP32-C5, the only one with 5 GHz. In SatHunter it is gap-free narrow I/Q (experimental), with the same 9k6 sensitivity as the C6.
- **Below 2.2 GHz (to 1.85 GHz):** ESP32, C2, C3, S2 or S3 through the 5/6 LO divider. SatHunter does not tune there yet.

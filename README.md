# SatHunterSDR

![SatHunterSDR: hunt satellites with your phone](docs/img/banner.png)

A satellite-hunting SDR receiver for Android: pick a satellite, the app tunes to it and follows
its Doppler shift, and a sky radar turns with your phone so you can point the antenna.
Made for classrooms first: it runs without hardware (a simulated RTL-SDR with a simulated pass),
and decoders are small plugins that students can write. Tested end to end, in the field and in the
lab, with the [Spacewalker LNA 434 MHz](docs/LNA-CHARACTERISATION.md) and an RTL-SDR Blog V3.

![SatHunterSDR block diagram](docs/img/sathunter-block-diagram.png)

From the satellite to the screen: the RF front end, the Rust core (sources, engine, DSP, orbits, plugins),
the Android UI, and the lab instruments that replace the sky for repeatable tests
([docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)).

**Summary for engineers** (3 pages: bugs found and fixed, lab and field results):
[docs/report/SatHunterSDR-lab-field-summary.pdf](docs/report/SatHunterSDR-lab-field-summary.pdf)

## Features (0.2 beta)

- **Satellites**: SatNOGS DB and CelesTrak data, pass prediction (SGP4, checked against Skyfield and an independent SGP4 to 0.16 Hz of Doppler), filters by band, mode, status; favourites first, "Next pass" or "Best heard" (SatNOGS reception) order.
- **Doppler tracking**: tunes to the selected downlink and follows it, gliding between updates (±9 Hz at 116 Hz/s). Your own retuning is kept as an offset (linear transponders).
- **Radar**: the whole pass with AOS/LOS times, the satellite, others overhead. A compass mode follows the phone; aim mode guides you to the satellite.
- **Receiver**: GPU spectrum and waterfall, NFM / WFM / AM / USB / LSB / CW, pinch zoom, drag to tune, full-screen mode with floating controls that fade away; satellite labels on the waterfall at their Doppler-shifted frequency.
- **Decoders**: CW, APRS / AX.25 (AFSK1200, three merged detectors) with a frame list, 9600 bd G3RUH FSK telemetry (AX.25 and other HDLC frames), LoRa (NORBY, NORBY-2, MULE-4T, TRISAT: SF10 / 250 kHz, any SF 7-12 and bandwidth; needs an RTL-SDR or a HackRF), HUNITY / MRC-100 / SMOG-1 / SMOG-P / ATL-1 (the Hungarian BME satellites: RA FEC, all four bit rates 1k25-12k5 at once, [docs](docs/HUNITY.md)), USP (SPUTNIX / Geoscan GMSK telemetry of ~30 Russian cubesats: UmKA-1, CubeSX-HSE, VIZARD, Monitor ...; Viterbi + RS, 1k2-9k6 at once, [docs](docs/USP.md)), BPSK (AX.25 G3RUH: CRIMSON-1; CCSDS concatenated with Viterbi + Reed-Solomon: ASRTU-1), GomSpace AX100 ASM + Golay bursts (FORESAIL-1p, FrontierSat), SSTV (Robot 36, PD120), Luau decoder plugins; checked in CI on real SatNOGS recordings (LoRa: on simulated packets so far, see [docs/DECODERS_ROADMAP.md](docs/DECODERS_ROADMAP.md#lora)).
- **World map** (offline): your station, the satellite's footprint and ground track, the APRS stations heard, with distances.
- **Terrestrial APRS mode** (Settings): the local APRS network on 144.800 MHz (or 144.390 / 145.175 ...), tracking off, every station on the map; for testing the decoder and the map on the ground.
- **SDRs**: RTL-SDR (bias tee, ppm correction).
  - Full receivers: ESP32-S3 (ESP-SDR firmware, 2204–2804 MHz) and ESP32-S31 (stream firmware, high-speed USB, 4–20 MS/s).
  - Gap-free narrow I/Q (experimental): ESP32-C6, and ESP32-C5 on 2.4 and 5 GHz.
  - Spectrum viewers: the other ESP32s.
  - Plug and play over USB OTG. The app installs the ESP firmware itself.
  - Details: [docs/ESP32.md](docs/ESP32.md); where each chip receives: [docs/ESP32-BANDS.md](docs/ESP32-BANDS.md). What has been measured is in the table below.
- **IQ recorder**: SDR++ compatible WAV with the receiver settings and the satellite inside.
- **Updates**: the app finds new GitHub releases and installs them.
- **Demo source**: FM broadcast, airband, APRS, a CW beacon, ISM bursts and the selected satellite at its real Doppler frequency, with "Simulate this pass now".
- **Lab link**: a LAN API that turns the phone into a measuring receiver for scripts ([docs/LAB.md](docs/LAB.md)).

Coming next: GMSK with sync words / RS and satellite-specific telemetry plugins, the ESP-SDR wideband spectrum mode, HackRF One as a receiver, rtl_tcp, more sources.

## Tested SDRs

✅ measured with SatHunterSDR on a phone, with a report in [measurements/](measurements/README.md) or [docs/](docs/). 🔴 still to do. "Conducted" means a generator through attenuators into the antenna port, at known levels.

| SDR | In the app | Conducted sensitivity | CW / 9k6 / APRS / SSTV decode | Overnight soak | Frequency range | Satellites in the field |
|---|---|---|---|---|---|---|
| RTL-SDR Blog V3 + Spacewalker LNA 434 | full receiver | ✅ NF 2.0 dB, MDS -154.4 dBm | ✅ all four ([results](#results-at-a-glance)) | ✅ drift, three nights | ✅ 70 cm and 2 m | ✅ ITUPSAT 1, CUBEBUG-2, SatNOGS replays |
| ESP32-C5 (two-bank narrow I/Q) | narrow I/Q, 2.4 + 5 GHz | ✅ NF about 15-16 dB at 2.44 GHz | ✅ CW, 9k6 | ✅ two nights, 0 dropped samples | ✅ 2150-2700 and 4825-5975 MHz | 🔴 |
| ESP32-C6 (narrow I/Q) | narrow I/Q, 2.4 GHz | 🔴 (over the air only, relative levels) | ✅ CW, 9k6 over the air | 🔴 | 🔴 (upstream table only) | 🔴 |
| ESP32-S3 | full receiver | 🔴 | 🔴 | 🔴 | 🔴 (upstream table only) | 🔴 |
| ESP32-S31 | full receiver, 4-20 MS/s | 🔴 (USB transport tested, RF not yet) | 🔴 | 🔴 | 🔴 | 🔴 |
| ESP32-C61, C3 | spectrum viewer | 🔴 | – | 🔴 | 🔴 | – |
| ESP32 (classic), S2, C2, H2 | 🔴 not in the app yet | 🔴 | 🔴 | 🔴 | 🔴 | 🔴 |
| HackRF One (clone, front-end amp dead) | full receiver, 2-20 MS/s, bias tee | ✅ 2.44 GHz conducted; 🔴 below 2.17 GHz (this unit 15-30 dB weak there) | ✅ CW, APRS, FSK 1k0-9k6 at 2.44 GHz, -105 dBm ([night report](tools/lab/reports/2026-12-25_mod_night.md)) | ✅ one night, 2.44 GHz | ✅ tuning error measured: +2 ppm, no band dependence | 🔴 |

Lab instruments: Signal Hound VSG60A and BB60C (office). Two HackRF One clones (home): one calibrated against the BB60C as the generator, one as a receiver under test.

## Results at a glance

Chain: Spacewalker LNA 434 MHz -> RTL-SDR Blog V3 -> SatHunterSDR on a Xiaomi Mi 10. Every lab run has a report,
plots and raw data in [measurements/](measurements/README.md); field notes are in [docs/MEASUREMENTS.md](docs/MEASUREMENTS.md).

| | Quantity | Result |
|---|---|---|
| Field | ITUPSAT 1, 70 cm CW, 19° pass, 6-element yagi | callsign decoded at 12 WPM, C/N0 ~41 dB-Hz, Doppler tracked |
| Field | CUBEBUG-2, AFSK1200, IQ recording | 3 of 5 frames with a good CRC, C/N0 ~55 dB-Hz |
| Lab | System noise figure at 436.6 MHz | 2.0 dB |
| Lab | Sensitivity (MDS, 3 dB SNR in 31 Hz) | -154.4 dBm |
| Lab | Keyed CW at 15 WPM | decoded down to -145 dBm (C/N0 29 dB-Hz) |
| Lab | APRS (AFSK1200) | 90 % packets at -122.5 dBm (3 kHz dev.), -123.2 dBm (1 kHz dev., 6 kHz channel) |
| Lab | SSTV Robot 36 / PD120 | clean to -132 dBm, recognisable to -136 dBm ([lab15](measurements/2026-11-06_0941_sstv-robot36-lab15/report.md)); PD120 decoded at -134 dBm ([report](measurements/2026-11-06_0832_sstv-pd120/report.md)) |
| Lab (home, HackRF) | 9600 bd G3RUH | 90 % frames at about -114.8 dBm ([report](measurements/2026-11-07_1829_g3ruh-hackrf/report.md)); SatNOGS passes 23 / 22 and 28 / 29 frames (ours / station's) |
| Lab | Simulated pass, 88°, generator following the Doppler | VFO within ±13 Hz, CW decoded 28 of 29 times at -130 dBm |
| Lab | Replayed LEO pass, 79°, 116 Hz/s | carrier within ±9 Hz (1σ), CW decoded through the closest point |
| Lab | Frequency error (after warm-up) | +0.09 ppm, the same at every sample rate |
| Lab | Decimation alias rejection | > 48-58 dB in the central 84 % of the span |
| Lab | In-band two-tone | no IM3 before ADC clipping (-85 dBm per tone at gain 12.5 dB), ~66 dB spur-free range |
| Lab (home, HackRF) | ESP32-C5 at 2440 MHz, conducted, gain 72 | CW down to -118 / -122 dBm (40 / 36 dB-Hz); 9600 bd G3RUH 50 % at about -103 / -101 dBm (57 / 56.5 dB-Hz), the same C/N0 as the C6; noise figure about 15-16 dB ([night 1](measurements/2026-12-22_c5-conducted-overnight/report.md), [night 2](measurements/2026-12-23_c5-overnight-beta17/report.md)) |
| Lab (home, HackRF) | ESP32-C5 stability | 7 h and 6.6 h soaks with 0 dropped samples; crystal +10.3...+11.6 ppm, ±0.2 ppm per night |
| Lab (home, HackRF) | ESP32-C5 tuning and passband | 2150-2700 and 4825-5975 MHz; flat ±60 kHz of 250 kS/s, image > 45 dB down, CIC aliases only 18-30 dB down |
| Lab | Spacewalker LNA 434 MHz alone | 45-51 dB gain in 425-444 MHz, NF 2-4 dB, > 72 dB out-of-band rejection, OP1dB +16...+21 dBm, IIP3 about -18 dBm, S12 -74...-79 dB, 131 mA at 5 V |

### ESP32-C5 on the phone, conducted overnight

The C5's Wi-Fi radio as a receiver: its RF dump alternates between two half banks, so the I/Q stream has no gaps ([docs/ESP32.md](docs/ESP32.md)). A HackRF drives it through 2 x 30 dB. Levels are nominal, about ±3 dB at 2.4 GHz ([report](measurements/2026-12-22_c5-conducted-overnight/report.md)).

![C5: 9k6 and CW decode vs C/N0](measurements/2026-12-22_c5-conducted-overnight/decode_vs_cn0.png)

![C5: tuning range](measurements/2026-12-22_c5-conducted-overnight/tuning_range.png)

![C5: passband and aliasing](measurements/2026-12-22_c5-conducted-overnight/passband.png)

### The phone in the field: temperature, CPU, memory

23 hours outdoors in December, receiving on its own: the battery stayed under 17 °C, the app used about 115 % of one of
the eight cores and 166 MB of memory on average, and it decoded 562 frames from 34 satellites
([report with the satellite list](measurements/2026-12-28_phone-load-field/report.md)).

![Phone load in the field](measurements/2026-12-28_phone-load-field/load.png)

### A satellite pass, replayed in the lab

A real pass (CAPE-1, 79° over Budapest) played by a Signal Hound VSG60A with the Doppler from an independent
SGP4 written into the waveform; the phone tracks it with its own orbit model
([report](measurements/2026-11-04_1447_fast-pass/report.md)).

![A satellite pass replayed in the lab](docs/img/pass-simulation.png)

### Receive chain: noise figure, sensitivity, CW decode

![Gain sweep and level sweep](measurements/2026-11-02_1028_system-a/plots.png)

![Sensitivity and CW decode](measurements/2026-11-02_1044_system-a2-mds/plots.png)

The keyed CW test signal on the VSG60A (driven over SCPI by `tools/lab/lab.py`):

![VSG60A playing keyed CW](measurements/2026-11-02_1028_system-a/vsg60_keyed_cw.png)

### What the measurements fixed

The frequency error depended on the sample rate (the R820T2's fractional-N PLL residual was not applied) and
the APRS decoder was limited by its FM-discriminator detector; both were fixed and measured again
(all fixes: [summary PDF](docs/report/SatHunterSDR-lab-field-summary.pdf), page 2).

![Before and after](docs/report/fixes.png)

APRS packet success vs level, decoder v2 ([report](measurements/2026-11-03_1554_aprs-lab9-3k/report.md)):

![APRS](measurements/2026-11-03_1554_aprs-lab9-3k/plots.png)

SSTV Robot 36 at the sensitivity limit, with line-sync re-acquisition ([report](measurements/2026-11-06_0941_sstv-robot36-lab15/report.md)):

![SSTV](measurements/2026-11-06_0941_sstv-robot36-lab15/pictures.png)

### Spacewalker LNA 434 MHz

The LNA on its own with a VSG60A and a BB60C: transfer function from a 90-tone comb (200 kHz steps), compression,
two-tone, blocking, harmonics, spurs, noise figure, supply sweep and reverse isolation
([full characterisation](docs/LNA-CHARACTERISATION.md)).

![LNA transfer function](measurements/2026-11-04_1546_lna-comb/transfer.png)

![LNA stability, compression, two-tone, blocking, spurs, NF](measurements/2026-11-04_1556_lna-extra/plots.png)

![LNA supply sweep](measurements/2026-11-05_lna-supply-sweep/plots.png)

![LNA reverse isolation](measurements/2026-11-05_1053_lna-reverse-s12/plots.png)

## Layout

```
core/       Rust: sh-sat, sh-dsp, sh-sources, sh-plugin, sh-engine, sh-android (JNI)
android/    Kotlin + Jetpack Compose app
catalog/    satellite profiles (index.json)
plugins/    decoder plugins (Luau), one folder each
docs/       ARCHITECTURE.md, LAB.md, LNA-CHARACTERISATION.md, MEASUREMENTS.md (field), PLUGINS.md, report/ (summary PDF)
measurements/  lab runs: report.md, plots and raw data per run (index: measurements/README.md)
tools/lab/  lab scripts (phone lab link, VSG60A, BB60C)
```

## Build

```
cd core && cargo test --release --workspace
cargo install cargo-ndk
cd core && cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 -P 26 -o ../android/app/src/main/jniLibs build --release -p sh-android
cd android && ./gradlew assembleRelease
```

CI builds the APK on every push; it is under Actions → Build → artifacts. Tags `v*` make a release.

## License

GPL-3.0-or-later. Satellite data: SatNOGS DB (CC BY-SA 4.0), CelesTrak.
SGP4 by the `sgp4` crate (MIT), FFT by `rustfft` (MIT / Apache-2.0).

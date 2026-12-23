# ESP32-C5 conducted characterization, second night 2026-12-22/23 (app beta17 code)

Board: ESP32-C5 DevKit (u.FL), firmware 2026-12-21 3ab3b65+ (two-bank narrow I/Q, lab build).
It ran on a Xiaomi phone with SatHunterSDR (beta15-c5a), controlled over the lab link.

Generator: HackRF One (home unit) -> 30 dB + 30 dB -> C5 u.FL.

Levels: HackRF nominal output (P0 -48 dBm) through 2 x 30 dB; about +-3 dB at 2.4 GHz, reads high at 5 GHz. Script: `tools/lab/c5_night.py`; this report: `tools/lab/c5_report.py`.

Runs:
- App: SatHunterSDR v0.2.0-beta16-r8c (the same code as beta17: R8, ppm fix, settle-and-reprobe on USB plug-in). Phone and C5 board as on the first night; the C5 firmware was rebuilt on 2026-12-22 from the same source.
- `results_run1.json` and `results_run2.json` (22:00-22:31): gain, linearity, tuning range, passband 250/125 kS/s, spurs and Wi-Fi. At about 22:31 the HackRF server froze: `written_s` stopped and the underruns kept rising. After that the lock caught a spur (+0.8 ppm), so that run's 62.5 kS/s passband, sensitivity and soak are not used.
- `results_run2b.json` (23:54-07:03): a re-run with a HackRF watchdog (it checks `written_s` before every lock and restarts the server if it is stuck) and a spur guard (it rejects a lock that jumps by more than 2.5 ppm). Passband, sensitivity and the 6.6 h soak come from this run. The watchdog was not needed: no restarts.
- The app's message log shows no ESP USB reconnects overnight. The four unplug notes are from the manual reconnect test at 21:50.

## Summary

Second night, compared with the first (`measurements/2026-12-22_c5-conducted-overnight`):

| Second night, 2440 MHz | Result | First night |
|---|---|---|
| CW 15 wpm | decodes down to -122 dBm (36 dB-Hz); fails at -126 dBm | -118 dBm (40 dB-Hz) |
| 9600 bd G3RUH | 99 % at -90 dBm, 100 % at -94, 95 % at -98, 42 % at -102 dBm (55.6 dB-Hz); 50 % at about -101 dBm (about 56.5 dB-Hz) | 50 % at about -103 dBm (57 dB-Hz) |

- **2405 MHz:** 9k6 84 % at -94 dBm (59 dB-Hz), 13 % at -100 dBm; CW down to -112 dBm.
- **5800 MHz:** only 34 dB-Hz at -90 dBm (48 dB-Hz on the first night). The HackRF's 5.8 GHz output was lower this night (the gain sweep SNR at 5800 MHz was 10-12 dB against 18-19 dB), so 5 GHz needs a calibrated generator before any conclusion.
- **Soak, 6.6 h:** 0 dropped samples. Crystal error +10.25..+10.64 ppm against the HackRF (+-0.2 ppm). Floor -48.1..-49.4 dBFS/bin. SNR of a -110 dBm tone 24.6-25.5 dB, about 2.5 dB under the first night, within the nominal level spread.
- **Gain, linearity, range, spurs:** as on the first night (`results_run1.json`).
- **HackRF:** the server froze once again (22:31), the second time in two nights. It recovered by a restart; see the watchdog note above.

## Sensitivity (CW and 9k6 decode, gain 72)

![decode](decode_vs_cn0.png)

| MHz | level dBm | C/N0 dB-Hz | CW | 9k6 frames |
|---|---|---|---|---|
| 2440.3 | -90 | 68.8 | ok | 99 % |
| 2440.3 | -94 | 62.5 | ok | 100 % |
| 2440.3 | -98 | 59.3 | ok | 95 % |
| 2440.3 | -102 | 55.6 | ok | 42 % |
| 2440.3 | -106 | 52.0 | ok | 0 % |
| 2440.3 | -110 | 47.8 | ok | 0 % |
| 2440.3 | -114 | 44.0 | ok | 0 % |
| 2440.3 | -118 | 40.2 | ok | 0 % |
| 2440.3 | -122 | 36.2 | ok | 0 % |
| 2440.3 | -126 | 31.5 | no | 0 % |
| 2440.3 | -130 | 28.8 | no | 0 % |
| 2405.3 | -94 | 59.1 | ok | 84 % |
| 2405.3 | -100 | 53.9 | ok | 13 % |
| 2405.3 | -106 | 48.3 | ok | 0 % |
| 2405.3 | -112 | 42.2 | ok | 0 % |
| 2405.3 | -118 | 36.7 | no | 0 % |
| 2405.3 | -124 | 31.1 | no | 0 % |
| 2405.3 | -130 | 25.1 | no | 0 % |
| 5800.3 | -90 | 33.9 | no | 0 % |
| 5800.3 | -96 | 22.0 | no | 0 % |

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

| centre MHz | peaks (Hz from centre, dB over median) |
|---|---|
| 2399.9 | [[48523, 14.3], [59265, 14.0], [40710, 13.7], [21729, 13.0], [31006, 12.9], [69031, 12.4], [12207, 11.4], [51453, 11.4]] |
| 2404.9 | [[48889, 10.4]] |
| 2409.9 | [] |
| 2414.9 | [] |
| 2419.9 | [] |
| 2424.9 | [[50964, 10.1]] |
| 2429.9 | [] |
| 2434.9 | [[50659, 11.8], [48157, 10.9]] |
| 2439.9 | [[48950, 11.5], [51697, 10.8]] |
| 2444.9 | [[49133, 12.1], [51880, 10.7]] |
| 2449.9 | [[73486, 13.7], [49011, 10.9]] |
| 2454.9 | [[50781, 11.7], [47913, 10.5]] |
| 2459.9 | [[50781, 12.8], [73730, 11.8], [48279, 11.1]] |
| 2464.9 | [[48340, 11.9], [51025, 11.5]] |
| 2469.9 | [[73792, 20.2], [49255, 12.2], [51819, 10.7]] |
| 2474.9 | [[51086, 12.0], [48035, 10.3]] |
| 2479.9 | [[73792, 12.3], [48950, 10.0]] |
| 2484.9 | [[49500, 11.7], [52002, 10.7]] |
| 2489.9 | [[73853, 22.0], [49133, 11.8], [51819, 11.0]] |
| 2494.9 | [[49072, 12.3], [51758, 10.4]] |
| 2499.9 | [[73853, 17.9], [49133, 12.6], [51636, 11.1]] |
| 5179.9 | [] |
| 5499.9 | [] |
| 5799.9 | [[50171, 13.5]] |
| 5899.9 | [] |

## Wi-Fi picked up with no antenna (u.FL to the attenuators)

| MHz | bursts/s | median ms | 99th pct over floor dB | loud % |
|---|---|---|---|---|
| 2412.0 | 14.3 | 3.0 | 12.8 | 4.5 |
| 2437.0 | 14.7 | 3.0 | 11.0 | 4.2 |
| 2440.3 | 12.0 | 1.0 | 6.8 | 1.9 |
| 2462.0 | 3.7 | 1.0 | 2.3 | 0.37 |
| 2484.0 | 12.7 | 1.0 | 9.8 | 1.67 |

## Soak

![soak](soak.png)

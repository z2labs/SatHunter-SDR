# ESP32-C5 conducted characterization, overnight 2026-12-21/22

Board: ESP32-C5 DevKit (u.FL), firmware 2026-12-21 3ab3b65+ (two-bank narrow I/Q, lab build).
It ran on a Xiaomi phone with SatHunterSDR (beta15-c5a), controlled over the lab link.

Generator: HackRF One (home unit) -> 30 dB + 30 dB -> C5 u.FL.

Levels: HackRF nominal output (P0 -48 dBm) through 2 x 30 dB; about +-3 dB at 2.4 GHz, reads high at 5 GHz. Script: `tools/lab/c5_night.py`; this report: `tools/lab/c5_report.py`.

Runs:
- `results_run1.json` (21:08-23:06): its tuning range, spurs and Wi-Fi parts are used here. Its other parts lost the tone because the C5's crystal error drifted outside the measurement window. At 23:02 the HackRF stopped transmitting when a USB hub was replugged.
- `results_run2.json` (23:11-06:57): re-locks the generator to the C5's error per frequency. Gain, linearity, passband, sensitivity and the 7 h soak come from this run.
- `results_ota.json`: the evening's over-the-air sweep, with Wi-Fi around (for comparison).

## Summary

- **Sensitivity at 2440 MHz, gain 72:**
  - The noise floor N0 is about -158.5 dBm/Hz (C/N0 28.5 dB-Hz at -130 dBm), so the noise figure is about 15-16 dB on nominal levels.
  - CW at 15 wpm decodes down to about -118 dBm (40-41 dB-Hz); the soak decoded it 12 of 15 times at -118 dBm.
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
- **Crystal:** +10.65 to +10.96 ppm against the HackRF over the soak, no trend.
- **Soak:** 7 h, 0 dropped samples, floor and SNR within about 1 dB.

## Sensitivity (CW and 9k6 decode, gain 72)

![decode](decode_vs_cn0.png)

| MHz | level dBm | C/N0 dB-Hz | CW | 9k6 frames |
|---|---|---|---|---|
| 2440.3 | -90 | 71.0 | ok | 99 % |
| 2440.3 | -94 | 64.7 | ok | 89 % |
| 2440.3 | -98 | 62.1 | ok | 75 % |
| 2440.3 | -102 | 58.1 | ok | 63 % |
| 2440.3 | -106 | 54.9 | ok | 6 % |
| 2440.3 | -110 | 50.7 | ok | 0 % |
| 2440.3 | -114 | 46.4 | no | 0 % |
| 2440.3 | -118 | 42.4 | ok | 0 % |
| 2440.3 | -122 | 38.5 | no | 0 % |
| 2440.3 | -126 | 35.2 | no | 0 % |
| 2440.3 | -130 | 31.4 | no | 0 % |
| 2405.3 | -94 | 61.9 | ok | 86 % |
| 2405.3 | -100 | 56.7 | no | 50 % |
| 2405.3 | -106 | 51.4 | ok | 0 % |
| 2405.3 | -112 | 45.8 | no | 0 % |
| 2405.3 | -118 | 38.9 | ok | 0 % |
| 2405.3 | -124 | 33.9 | no | 0 % |
| 2405.3 | -130 | 27.9 | no | 0 % |
| 5800.3 | -90 | 48.4 | no | 0 % |
| 5800.3 | -96 | 22.1 | no | 0 % |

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
| 2399.9 | [[48035, 13.8], [31189, 13.6], [59509, 13.3], [21667, 12.7], [40710, 12.6], [68787, 12.2], [12451, 11.8], [51208, 11.3]] |
| 2404.9 | [] |
| 2409.9 | [[76294, 11.1]] |
| 2414.9 | [] |
| 2419.9 | [] |
| 2424.9 | [] |
| 2429.9 | [[76538, 10.0]] |
| 2434.9 | [] |
| 2439.9 | [[51147, 11.8], [48645, 11.3], [76660, 10.7]] |
| 2444.9 | [[49377, 11.6], [52063, 10.6]] |
| 2449.9 | [[76782, 12.2], [50720, 11.2], [47913, 10.4]] |
| 2454.9 | [[48828, 11.4], [51697, 10.1]] |
| 2459.9 | [[50781, 11.2], [48218, 10.1]] |
| 2464.9 | [[51025, 11.1], [48279, 10.8]] |
| 2469.9 | [[49377, 11.4], [77026, 11.3]] |
| 2474.9 | [[48950, 11.4], [52063, 10.3]] |
| 2479.9 | [[48828, 11.4], [51697, 10.2]] |
| 2484.9 | [[49255, 11.7], [51880, 10.3]] |
| 2489.9 | [[77332, 12.4], [50781, 11.5], [47485, 11.1]] |
| 2494.9 | [[50720, 11.5], [48096, 10.8]] |
| 2499.9 | [[51270, 11.7], [48645, 11.5]] |
| 5179.9 | [] |
| 5499.9 | [[51086, 10.2]] |
| 5799.9 | [[50171, 11.3]] |
| 5899.9 | [] |

## Wi-Fi picked up with no antenna (u.FL to the attenuators)

| MHz | bursts/s | median ms | 99th pct over floor dB | loud % |
|---|---|---|---|---|
| 2412.0 | 12.7 | 4.0 | 15.4 | 5.0 |
| 2437.0 | 14.0 | 3.0 | 10.3 | 4.83 |
| 2440.3 | 0.0 | 0 | 3.5 | 0.0 |
| 2462.0 | 6.0 | 2.0 | 6.5 | 1.2 |
| 2484.0 | 11.0 | 1.0 | 7.9 | 1.33 |

## Soak

![soak](soak.png)

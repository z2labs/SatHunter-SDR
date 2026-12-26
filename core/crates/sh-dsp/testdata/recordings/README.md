# Test recordings

## gr-satellites

From Daniel Estévez's [satellite-recordings](https://github.com/daniestevez/satellite-recordings) (released into
the public domain, Unlicense), the test set of [gr-satellites](https://github.com/daniestevez/gr-satellites):
FM-demodulated audio, 48 kHz, 16-bit mono WAV. Tests: [tests/smog.rs](../../tests/smog.rs).

| File | Satellite | What is in it | SatHunterSDR |
|---|---|---|---|
| `atl_1.wav` | ATL-1 (44830), 437.175 MHz, 1250 bd FSK | SMOG-P RA (260, 128) frames and a signalling packet | 6 frames (types 2, 3, 4, 129, 130, 131; the type 4 beacon reads "Hello World! ATL-1 is alive!"), no bit corrected; signalling: next 1250 bd, RX |
| `smog_p_5k.wav` | SMOG-P (44832), 437.15 MHz | a signalling packet announcing 5000 bd, then 5000 bd frames with AO-40 FEC (not decoded here) | the signalling packet (BER 0) |

HUNITY and MRC-100 use the same RA code with their own sync word and CRC ("MRC-100 RA"); no recording of them
was reachable when the decoder was written, so they are covered by synthetic frames in `src/smog.rs`.

## SatHunterSDR recordings (2026-12-25)

Channel IQ clips cut from the app's own IQ recordings (RTL-SDR, Moxon, Budapest), mixed to 0 Hz at the VFO and
resampled: 2 x 16-bit WAV (I left, Q right). Tests: [tests/sathunter_rx.rs](../../tests/sathunter_rx.rs).

| File | Satellite | What is in it | SatHunterSDR |
|---|---|---|---|
| `crimson1_bpsk_2k4.wav` | CRIMSON-1 (100892), 437.125 MHz, 20:30 UTC, 19.2 kS/s | one 3.5 s burst of 2k4 BPSK, AX.25 G3RUH, carrier ~1.7 kHz above the VFO | 5 AX.25 frames 9V1CRM>CQ (`bpsk`) |
| `asrtu1_bpsk_9k6.wav` | ASRTU-1 (61781), 435.400 MHz, 20:35 UTC, 38.4 kS/s | 9k6 BPSK, CCSDS concatenated (differential, conventional RS), carrier ~1.4 kHz below the VFO | 3 TM frames (SCID 50, VC 2), no RS error (`bpsk`, CCSDS-DIFF) |
| `foresail1p_ax100_9k6.wav` | FORESAIL-1p (66778), 437.125 MHz, 20:20 UTC, 48 kS/s | 2.8 s with three 9k6 GMSK bursts near the noise floor, AX100 ASM + Golay, ~3 kHz below the VFO | 2 frames starting with OH2F1S here (4 of 4 from the full recording at the VFO, `examples/burst_iq.rs`) (`FskIqDecoder` + `ax100_asm`) |
| `hors1_38k4.wav` | Hors 1 (57188), 435.300 MHz, 20:10 UTC, 100 kS/s | 0.9 s of the 38k4 FSK downlink, ~8.5 kHz below the VFO (the app's channel cut at its VFO 435.309631 MHz, 130.25 - 131.15 s) | 97-byte frames, CRC-16/ARC ok (`FskIqDecoder` + `hors38k4`, format in `src/geoscan.rs`) |

## USP bursts (SatHunterSDR IQ)

Clips of SatHunterSDR IQ recordings of 2026-12-25 (RTL-SDR + 70 cm Moxon, Budapest, by the project's
author): one burst each, mixed to the carrier and decimated (2 x 16-bit IQ WAV, I left, Q right).
Tests: [tests/usp.rs](../../tests/usp.rs), the format: [docs/USP.md](../../../../../docs/USP.md).

| File | Satellite | Rate | SatHunterSDR |
|---|---|---|---|
| `usp_cubesx_hse3_2k4.wav` | CubeSX-HSE-3 (57178), 12.5 kHz, 2.4 s | 2400 bd (SatNOGS: 4k8) | 1 frame, RS42S-1>R2ANF, 103 B |
| `usp_umka1_9k6.wav` | UmKA-1 (57172), 50 kHz, 0.9 s | 9600 bd | 1 frame, RS40S-1>R3DDF, 103 B |
| `usp_vizard_meteo_9k6.wav` | VIZARD-meteo (57189), 50 kHz, 0.9 s | 9600 bd (SatNOGS: 2k4) | 1 frame, RS38S-1>R4UAB, 105 B, weak: ~100 bits fixed by Viterbi |

## Geoscan 9k6 bursts (SatHunterSDR IQ)

Unattended reception on 2026-12-26 (RTL-SDR + LNA + 70 cm Moxon lying outside, locator JN97), Doppler removed,
50 kS/s, 2 x 16-bit IQ WAV. Weak on purpose: only the sequence detector (`gfsk.rs`) decodes them.
Test: [tests/sathunter_rx.rs](../../tests/sathunter_rx.rs).

| File | Satellite | SatHunterSDR |
|---|---|---|
| `geoscan6_9k6.wav` | Geoscan-6, two bursts | 1 - 2 frames, 72 B |
| `innosat16_9k6.wav` | InnoSat16, one burst | 1 frame, 72 B |

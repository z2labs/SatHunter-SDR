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

## USP bursts (SatHunterSDR IQ)

Clips of SatHunterSDR IQ recordings of 2026-12-25 (RTL-SDR + 70 cm Moxon, Budapest, by the project's
author): one burst each, mixed to the carrier and decimated (2 x 16-bit IQ WAV, I left, Q right).
Tests: [tests/usp.rs](../../tests/usp.rs), the format: [docs/USP.md](../../../../../docs/USP.md).

| File | Satellite | Rate | SatHunterSDR |
|---|---|---|---|
| `usp_cubesx_hse3_2k4.wav` | CubeSX-HSE-3 (57178), 12.5 kHz, 2.4 s | 2400 bd (SatNOGS: 4k8) | 1 frame, RS42S-1>R2ANF, 103 B |
| `usp_umka1_9k6.wav` | UmKA-1 (57172), 50 kHz, 0.9 s | 9600 bd | 1 frame, RS40S-1>R3DDF, 103 B |
| `usp_vizard_meteo_9k6.wav` | VIZARD-meteo (57189), 50 kHz, 0.9 s | 9600 bd (SatNOGS: 2k4) | 1 frame, RS38S-1>R4UAB, 105 B, weak: ~100 bits fixed by Viterbi |

# USP decoder (SPUTNIX / Geoscan GMSK telemetry)

Many Russian university cubesats built on SPUTNIX (OrbiCraft) buses send their telemetry in the
**Unified SPUTNIX Protocol (USP)**: GMSK / FSK at 1200, 2400, 4800 or 9600 bd with CCSDS-style
concatenated coding. SatNOGS lists them as mode "GMSK USP" or with "(USP FEC)" / "(USP)" in the
description. gr-satellites (2026-12-22) has 31 of them: ARCCUBE-1, ARCTICSAT-1, CubeSX-HSE,
CubeSX-Sirius-HSE, CUBESX-HSE-2, CUBESX-HSE-3, CYCLOPS, HYPERVIEW-1G, ISOI, KAI-1, KUZBASS-300,
KUZGTU-1, Luca, MIET-AIS, MONITOR-1/-3/-4, NANOZOND-1, OrbiCraft-Zorkiy, QMR-KWT-2, RESHUCUBE,
SAKHACUBE-CHOLBON, SIREN, SKOLTECH-B1/-B2, SVYATOBOR-1, UmKA-1, UTMN, UTMN-2, VIZARD,
VIZARD-METEO.

## Using it

1. Select the satellite and its USP downlink (auto demod on). The app switches to NFM (at least
   25 kHz wide) and turns this decoder on; Settings → Decoders → "USP" switches it by hand.
2. The receiver panel shows "USP 9k6" (the rate of the last good frame, before that the rate
   SatNOGS lists) and the frames: `[USP 9k6 103 B, 1 bits / 0 RS fixed, SNR 8.9 dB]
   RS40S-1>R3DDF: <text> | <hex>`.
3. The decoder listens at all four rates at once. SatNOGS' rate is often not the one in use: on
   2026-12-25 CubeSX-HSE-3 ("4k8") sent 2k4 and VIZARD-meteo ("2k4") sent 9k6.

Frames join the AX.25 list (modem `usp`, `src` / `dst` callsigns, `raw` = the AX.25 frame in hex,
`corrected` = channel bits the Viterbi decoder fixed, `rs_corrected` = RS bytes), so the field
test log and the lab link `/aprs` have them. Status: `"usp": {on, label, count, bad, rate}`;
command `{"cmd":"usp","on":true}`.

## The frame

From gr-satellites (Daniel Estevez, GPL-3.0): `components/deframers/usp_deframer.py`,
`usp/usp_pls_crop.py`, `usp/usp_ax25_crop.py`, the test frames in `qa_usp_deframer.py`; the
protocol is SPUTNIX's "USP protocol description v1.04".

| Part | |
|---|---|
| Sync word | 64 bits `0x5072F64B2D90B1F5` (up to 12 bit errors accepted, either polarity) |
| PLS | 64 bits: a 7-bit code in a (64, 7) block code, scrambled. Code 0: 48 data bytes, code 1: 223 (the v1.04 document has them swapped; real frames agree with gr-satellites) |
| Payload | (data + 32) bytes, convolutional r = 1/2, k = 7, CCSDS 171 / 133 (second output inverted), no tail: 1280 or 4080 channel bits |
| Scrambler | CCSDS PN (x^8 + x^7 + x^5 + x^3 + 1, seed 0xFF) on the Viterbi output |
| FEC | Reed-Solomon (255, 223) CCSDS, dual basis, shortened to (80, 48) for short frames |
| Data | `08 FF`, a little-endian 16-bit length, then that many bytes of AX.25 (no CRC), zero padding |

A 223-byte frame is 4208 bits on air: 1.75 s at 2k4, 0.44 s at 9k6.

## The receiver (`core/crates/sh-dsp/src/usp.rs`)

Per bit rate: AFC (the mean of an FM discriminator behind a 3 x bit-rate pre-filter; every 16
bits, fast while searching, slow inside a frame), a one-bit moving-sum pre-filter, a one-bit
**differential detector** (the phase turned over a bit, ±π/2 for h = 0.5, modulo 2π, so FM clicks
do not add up), a Gardner-type clock, soft symbols, sync search, PLS decision, soft Viterbi,
descrambler, RS. In the simulation every frame decodes at Eb/N0 = 6 dB (channel bits) at all four
rates; the first version (FM discriminator summed over the bit, wider pre-filter) needed 10 dB.
The AFC pulls in ±3 kHz at 2k4 and ±4 kHz at 9k6 on the real recordings.

## Real frames

SatHunterSDR IQ recordings of 2026-12-25 (RTL-SDR + 70 cm Moxon, Budapest), decoded with
`cargo run --release --example usp_iq -- rec.wav OFFSET_HZ [BAUD]`:

| Satellite | SatNOGS says | Heard | Frames | Callsigns | Viterbi fixed | Symbol SNR |
|---|---|---|---|---|---|---|
| CubeSX-HSE-3 (57178) | GMSK 4k8 (USP FEC) | 2k4, 103-byte AX.25 every 30 s | 3 / 3 bursts | RS42S-1 > R2ANF | 0, 0, 4 bits | 9.2, 9.3, 7.9 dB |
| UmKA-1 (57172) | GMSK 9k6 (USP) | 9k6, 103 B every 30 s | 2 / 2 | RS40S-1 > R3DDF | 1, 0 | 8.9, 9.6 dB |
| VIZARD-meteo (57189) | GMSK 2k4 (USP FEC) | 9k6, 105 B every 30 s | 2 / 2 | RS38S-1 > R4UAB | 3, 94 | 8.8, 6.2 dB |

RS had nothing left to correct in any of them. Clips of one burst of each are in
`core/crates/sh-dsp/testdata/recordings` (`tests/usp.rs`). The payloads are binary telemetry
(they start `46 42 02 00 01 00 19 00`); a parser per satellite would be a plugin.

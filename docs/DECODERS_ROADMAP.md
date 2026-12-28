# Decoder plugins: roadmap

Goal: the popular satellites decode in the app, each through a small Luau plugin
(see PLUGINS.md); the core does the radio chain. Status: the manifest and catalog format exist,
the CW decoder works on recordings (`sh-dsp::cw`, ITUPSAT 1 decoded from a field recording),
the IQ recorder gives real test data. Missing: the Luau runtime, the streaming chains, the
decoder panel in the UI.

## Chains (core, Rust) and who needs them

| Chain | Satellites (popular, check the status in SatNOGS before starting) | Plugin work | Core work |
|---|---|---|---|
| `cw` | FO-29, RS-44 beacons, XW-2 series, CAS-4A/B, ITUPSAT 1, many CubeSat beacons | easy: text, parse telemetry words | streaming CW decoder (now batch), frames = words / lines |
| `afsk1200` + AX.25 | ISS APRS digipeater (145.825), APRS-capable CubeSats | easy (iss-aprs exists) | AFSK demod (Bell 202), NRZI, HDLC, CRC |
| `audio` → SSTV | ISS SSTV events (145.800), classroom favourite | medium: Robot36 / PD120 in Luau or core | audio blocks to the plugin, `show.image` |
| `fsk9600` (G3RUH) + AX.25 | the most common CubeSat telemetry mode on SatNOGS | easy per satellite (field maps) | FSK demod, G3RUH descrambler, clock recovery |
| `lora` | NORBY, NORBY-2, MULE-4T, TRISAT and other LoRa CubeSats (**done 2026-12-25**, see below) | per satellite (telemetry layout) | chirp sync, CFO / timing, Gray, interleaver, Hamming, whitening, CRC |
| `smog` (RA FEC) | HUNITY (437.390 MHz), MRC-100, SMOG-1, SMOG-P, ATL-1 (BME) | headline telemetry fields (format not public for HUNITY) | **done 2026-12-25**: four rates side by side, sync search, RA decoder, CRC, signalling packets ([HUNITY.md](HUNITY.md)) |
| `gmsk` | GRBAlpha and others at 4k8 / 9k6 | easy per satellite | GMSK demod, sync words, often RS / CCSDS; **AX100 ASM + Golay done 2026-12-25** (FORESAIL-1p, see below) |
| `bpsk` + AX.25 G3RUH / CCSDS | CRIMSON-1 (2k4), ASRTU-1 (9k6 CCSDS concatenated) and other amateur BPSK | per satellite (telemetry layout) | **done 2026-12-25**: Costas loop, Gardner clock, G3RUH HDLC or Viterbi + RS (see below) |
| `usp` (CCSDS FEC) | UmKA-1, CubeSX-HSE(-2/-3), VIZARD(-meteo), Monitor, Geoscan / SPUTNIX buses (31 in gr-satellites) | per satellite (binary telemetry) | **done 2026-12-26**: four rates side by side, differential detector, PLS, Viterbi, CCSDS PN, RS (255, 223) ([USP.md](USP.md)) |
| `geoscan` (9k6) | Geoscan-1 .. -6, InnoSat3, 239Alferov and others (CC1125 framing) | **telemetry and pictures done 2026-12-28**: beacon in words, position, 640 x 480 pictures put together over several passes, holes allowed (`sh_dsp::geoscan_tm`, `geoscan_pic`) | burst receiver, sync word, PN9, CRC |
| `geoscan` (38k4) | Hors 1 (435.300 MHz) | **telemetry done 2026-12-26**: CAN messages, block transfer with CRC, clock, radio settings, attitude, temperatures ([HORS.md](HORS.md)) | 38k4 FSK, Viterbi, ASM, CRC |
| `gmsk` | GRBAlpha and others at 4k8 / 9k6 | easy per satellite | GMSK demod, sync words, often RS / CCSDS |
| `bpsk` 1200 (FUNcube) | AO-73, EO-88, JO-97 and other FUNcube-family | medium: telemetry layout | BPSK demod, Viterbi + RS (FUNcube FEC) |
| Fox DUV | AO-91, AO-92 (low-speed telemetry under the FM voice) | medium | 200 bps FSK under voice, 8b/10b |
| `iq` → LRPT | Meteor-M2-3 / M2-4 images (137.9 MHz) | advanced | QPSK 72k, Viterbi, RS, JPEG (heavy: maybe desktop first) |

NOAA APT is not on the list: NOAA-15/18/19 were switched off in 2025.

## Milestones (proposed)

Numbered on from the project milestones (M0 Cubesat Hunter … M6 RTL-SDR in the browser; M7, done
2026-11-01: the field-analysis tools — RF chain simulator, IQ recorder, CW decoder — and the first
AX.25 decode, CUBEBUG-2, from a field recording).

| Milestone | Target | Contents |
|---|---|---|
| **M8 — Plugin runtime + CW** | 2026-11-15, beta 10 | Luau runtime (sandboxed: `show.*`, `bytes.*`), loader for built-in and catalog plugins; streaming CW chain; decoder panel under the waterfall (log, live values); generic `cw-beacon` plugin; ITUPSAT 1 test from the 2026-11-01 recording; CI runs plugin tests |
| **M9 — APRS + SSTV** | 2026-11-29, beta 11 | AFSK1200 / HDLC / AX.25 chain (**native chain done 2026-11-03**: `sh-dsp/src/afsk.rs`, decodes the CUBEBUG-2 test vector; APRS switch in Settings, frame panel on the receiver, lab `/aprs`) (prototype decoded CUBEBUG-2 from a field recording; test vector in sh-dsp/testdata); `iss-aprs` live with map pins; SSTV (Robot36, PD120) for ISS events (**done 2026-11-05/06**, lab: clean to -132 dBm, recognisable to -136 dBm); APRS stations, satellite footprint and ground track on a world map (**done 2026-11-06**); audio test vectors from SatNOGS observations in CI (**done 2026-11-06**, `sh-dsp/testdata/satnogs`: ISS, PCSAT, 68795, RS18S) |
| **M10 — 9k6 telemetry** | 2026-12-13, beta 12 | G3RUH FSK9600 chain (**done 2026-11-07**: 90 % frames at about -114.8 dBm on the phone, two merged detectors tuned on the phone's own discriminator and on SatNOGS audio, CI vectors); generic 9k6 telemetry plugin `hdlc-telemetry` (**done**); GMSK with HDLC framing decodes on the same chain; GMSK with sync words / RS and plugins for the best-heard 9k6 satellites (need their frame formats) **moved to M11** |
| **M11 — FUNcube and Fox** | 2027-01-17, 0.3 | BPSK 1200 with FUNcube FEC; Fox DUV; their telemetry plugins |
| **M12 — Meteor LRPT** | 2027-02-28, 0.4 | QPSK / Viterbi / RS / JPEG; first on the desktop tools, on the phone if the CPU allows |

## BPSK, CCSDS and AX100 (2026-12-25)

Written for and checked on the user's own RTL-SDR recordings of 2026-12-25 (clips and tests:
`sh-dsp/testdata/recordings`, `tests/sathunter_rx.rs`); framings from gr-satellites' satyaml files.

- **BPSK** (`sh-dsp/src/bpsk.rs`, Settings: BPSK, or auto demod for SatNOGS mode BPSK): on the channel
  IQ; carrier found from the line of the squared signal (FFT every 4096 samples, within +-baud of the
  VFO), Costas loop (4 % of the symbol rate), Gardner clock (CRIMSON-1 runs at ~2392 Bd, not 2400:
  the clock loop has to be fast enough to follow that). Framings: `G3RUH` (AX.25 through the 9k6 HDLC
  path; NRZI makes it immune to the phase ambiguity), `CCSDS-DIFF` (ASRTU-1: Viterbi k=7 r=1/2 CCSDS,
  differential, ASM, scrambler, RS(255,223) conventional basis), `CCSDS` (dual basis). Results:
  CRIMSON-1 27 AX.25 frames 9V1CRM>CQ in 106 s (8 bursts); ASRTU-1 12 + 3 TM frames, most without an RS
  correction. Lab: `{"cmd":"bpsk","on":true,"baud":9600,"framing":"CCSDS-DIFF"}`.
- **AX100 ASM + Golay** (`ccsds::AsmGolayDeframer`, `fsk9600::FskIqDecoder`, Settings: AX100, or auto
  demod for FORESAIL-1p / "Skylink" and every "AX.100 Mode 5" downlink): sync word 0x1ACFFC1D
  (FORESAIL-1p) or the radios' factory one, 0x930B51DE (FrontierSat, 39 frames from four 20 s recordings of
  2026-12-26; none before the second word was known), Golay(24,12) length, CCSDS scrambler, RS(255,223).
  FORESAIL-1p's bursts are 0.1-0.3 s long and were 3 kHz off the Doppler prediction, at ~10 dB SNR: the
  burst receiver buffers each burst, measures its frequency, filters it at 1.25 x the bit rate and
  demodulates it (three times, +-0.04 x baud). 3-4 frames of the 4 sent (the NFM path got 0-1).
- **Not done**: TRISAT-R (FSK 1k, CCSDS concatenated with NASA-DSN code and dual basis; the deframer
  exists, the FSK soft-symbol path does not, and the recording had no signal to check it on); the
  ASRTU-1 TM frames' KISS / space-packet contents are shown as hex.

## LoRa

`sh-dsp/src/lora.rs`, switched on in Settings (Decoders, LoRa) or by auto demod when the selected
downlink's SatNOGS mode is LoRa. It has its own channel around the VFO (mixer, /2 decimation to
2-4x the LoRa bandwidth, then one sample per chip by a polyphase interpolator), so the audio mode
does not matter (NFM 50 kHz lets you hear the chirps). Frames join the frame list with modem `lora`
(hex and printable ASCII; the lab `/aprs` endpoint and the field-test log get them too); status
`lora` has the counts, the settings, the last SNR and carrier offset.

- **Settings**: SF 7-12, bandwidth 7.8-500 kHz, explicit header (CR and length from the header),
  payload CRC, LDRO automatic (symbols over 16 ms, as the Semtech chips). Lab command:
  `{"cmd":"lora","on":true,"sf":10,"bw":250000,"cr":1,"sync_word":18}` (sync word 0 = any).
- **From SatNOGS**: the transmitter description is parsed ("Mode U - LoRa (SF:10 CR:5 BW:250)"
  = SF10, CR 4/5, 250 kHz); the baud field (often 250000) is taken as the bandwidth; missing values
  fall back to NORBY's.
- **NORBY-2** (NORAD 57179): LoRa SF10, CR 4/5, BW 250 kHz on 436.500 MHz (SatNOGS DB, transmitter
  "Mode U - LoRa (SF:10 CR:5 BW:250)"; GFSK 9k6 on 436.500 / 436.700). Sync word 0x12 and the
  8-symbol preamble are the usual settings of these satellites, not in the DB: if nothing decodes,
  try sync word 0 (any). NORBY (46494), MULE-4T and TRISAT use the same settings.
- **Receiver needs**: the sample rate must be above the LoRa bandwidth: RTL-SDR (2.4 MS/s) and
  HackRF are fine; the ESP boards are not (the status says so). About 5 % of a desktop core at
  2.4 MS/s (`cargo run --release --example lora_decode`), several times real time on a phone.
- **Synchronisation**: preamble = consecutive dechirped windows with the same FFT peak; the SFD
  down-chirps give the integer carrier and timing offsets (up peak = CFO + STO, down peak =
  CFO - STO); the fractional carrier offset from the phase advance across the preamble, the
  fractional timing from the interpolated up and down peaks. Through the frame two
  decision-directed loops follow the carrier and the timing (the phase step at each symbol's
  frequency wrap). The chip-rate Doppler is taken from the tracker (Doppler / carrier) plus the
  frame's own carrier offset. The coding chain is a port of
  [gr-lora_sdr](https://github.com/tapparelj/gr-lora_sdr) (EPFL, GPL-3.0).
- **Tests** (simulated, `cargo test -p sh-dsp lora`): SF7-12 at 125 and 250 kHz, all coding rates,
  1-255 bytes, LDRO (SF12 / 125 kHz); SF10 / 250 kHz with +-10 kHz carrier offset, 100 Hz/s drift,
  random timing and block sizes at 1, 1.024, 2.4 and 8 MS/s; clock offset +-20 ppm without a hint,
  +-28 ppm with the tracker's Doppler. Frame success (20 frames of 32 bytes): 100 % down to
  -14 dB SNR (in the LoRa bandwidth), 90 % at -15 dB, 60 % at -16 dB (the SX127x datasheet gives
  -15 dB for SF10).
- **Lab test with a HackRF** (to do): `python tools/lab/lora_gen.py lora.cs8 --fs 2e6 --count 50`
  writes numbered NORBY-style packets for `hackrf_transfer -t lora.cs8 -f 436500000 -s 2000000 -x 0`
  into an attenuator chain; the app on 436.500 MHz with LoRa on should count them. The same
  generator writes `.cf32` files (`--snr`, `--offset`) for `lora_decode`. Still open: a real
  satellite recording (NORBY-2 pass, IQ recorder at 2.4 MS/s) and a sensitivity curve in dBm.

## Test data

Every plugin ships `test/` data the CI runs: frames for the easy ones, audio or IQ for the chain
tests. Sources: our own IQ recordings (the red dot in the app; SDR++ compatible WAV with the
satellite and settings inside, see MEASUREMENTS.md) and SatNOGS observation audio / IQ.

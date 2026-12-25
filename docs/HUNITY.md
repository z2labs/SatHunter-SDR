# HUNITY / SMOG decoder (BME satellites, RA FEC)

The Hungarian satellites of BME (Budapest University of Technology and Economics) send FSK with a
repeat-accumulate (RA) code: **HUNITY** (PocketQube, HG1NMHH, 437.390 MHz, NORAD 66670, earlier
98537), **MRC-100** (436.720 MHz), **SMOG-1**, **SMOG-P** and **ATL-1**. HUNITY is the active one in
SatNOGS (2026-12); the others are listed as inactive. An RTL-SDR and a 70 cm antenna are enough to
try it.

## Using it

1. Select HUNITY on the satellite list (auto demod on, the default). The app switches to NFM 31 kHz
   and turns this decoder on (Settings → Decoders → "HUNITY / SMOG" switches it by hand).
2. Wait for the pass. The panel on the receiver screen shows "HUNITY 5k" (the rate of the last good
   frame), the number of frames and each frame: its size, how many bits the FEC corrected, the
   printable text in it, then the bytes in hex.
3. The satellite changes its bit rate during a pass (1250, 2500, 5000, 12500 bd). The decoder listens
   at all four at once, so nothing has to be switched.

Frames are in the same list as the AX.25 frames (modem `smog`, field `raw` = hex), so the field test
log and the lab link `/aprs` have them too. Status: `"smog": {on, variant, count, bad, rate, signals}`;
command `{"cmd":"smog","on":true,"variant":"MRC-100"}` (or `SMOG-1`, `SMOG-P`).

## The signal

From gr-satellites ([satyaml](https://github.com/daniestevez/gr-satellites/tree/main/python/satyaml)
HUNITY.yml, MRC-100.yml, SMOG-1.yml, SMOG-P.yml, ATL-1.yml; deframer `smogp_ra_deframer.py`) and the
libre.space thread [Decoding Hunity](https://community.libre.space/t/decoding-hunity/14124):

| | |
|---|---|
| Modulation | 2-FSK, deviation a quarter of the bit rate (h = 0.5; SatNOGS calls it GMSK) |
| Rates (deviation) | 1250 (312.5 Hz), 2500 (625 Hz), 5000 (1250 Hz), 12500 bd (3125 Hz) |
| Scrambling | none |
| FEC | RA code by Miklos Maroti: rate 1/2, 16-bit words, the data then three punctured passes through LFSR interleavers; soft min-sum decoding, 40 iterations |
| MRC-100 RA (HUNITY, MRC-100) | sync `0xE31C9DAE` (32 bits, up to 4 wrong), 126 data bytes → 252 coded; CRC-16 CCITT-FALSE (0x1021, init 0xFFFF) over byte 0 and bytes 3-125, stored little-endian in bytes 1-2 |
| SMOG-1 RA | sync `0x2DD463C53599` (48 bits, up to 6 wrong), 128 → 260 or 256 → 514 bytes; CRC-16 ARC in the last two bytes |
| SMOG-P RA (SMOG-P, ATL-1) | sync `0x2DD4` (16 bits, exact), 128 → 260 or 256 → 514 bytes; no CRC (the decoded frame is re-encoded and must match the received bits) |
| Signalling (SMOG-P, SMOG-1) | 64-bit sync (`0x2DD497FDD37B0F1F` RX, `0x2DD4A39E1A556BCB` TX), 58 PRBS bytes and 6 flag bytes: the next downlink rate and coding |

Coded bytes are sent MSB first; the RA words are little-endian 16-bit (byte 0 = bits 0-7 of word 0).
The first byte of a SMOG-P / SMOG-1 frame is the packet type (1-3 telemetry, 4 beacon with an
80-character message, 5 spectrum, 6-7 files, 129-131 ATL-1); HUNITY's telemetry layout is not
public, so the app shows the bytes and the text in them.

## Receiver (`core/crates/sh-dsp/src/smog.rs`)

Per bit rate, on the channel IQ: carrier offset correction (AFC from the discriminator mean), a
moving-sum filter (first null at twice the bit rate) so the low rates do not suffer from the
31 kHz channel's noise, FM discriminator, a one-bit moving sum (the matched filter for NRZ FSK),
Gardner clock recovery, soft bits. The sync word is searched with the mean over its length taken
out (a carrier offset or a tone preamble does not matter) in both polarities; the carrier offset
and the level are fitted on the sync word and tracked through the frame; then the RA decoder and
the CRC. The four rates cost about 1.6 % of one desktop core in real time. `process()` takes FM
discriminator audio instead (SatNOGS recordings).

The RA encoder and decoder are a port of Miklos Maroti's radecoder (GPL-3.0-or-later), as used by
smogcli2 (Peter Horvath) and gr-satellites (Daniel Estévez).

## Tests

- `smog::tests`: RA round trip and error correction, CRC check values, synthetic HUNITY frames at
  all four rates with noise (Eb/N0 12 dB), carrier offset, 300 ppm clock error and inverted
  spectrum; a pass that changes rate with a signalling packet; SMOG-1 / SMOG-P framings; noise
  alone gives nothing. Sensitivity (`sweep`, ignored by default): every frame at Eb/N0 8 dB at
  2500-12500 bd, half of them at 1250 bd; none at 6 dB.
- `tests/smog.rs`, real recordings from gr-satellites' test set (`testdata/recordings`): ATL-1's
  six RA frames (the beacon reads "Hello World! ATL-1 is alive!") and its signalling packet, and a
  SMOG-P signalling packet announcing 5000 bd.
- `sh-engine`: HUNITY at each rate through the NFM channel of the receiver; auto selection by NORAD
  id and SatNOGS description; the switch widens NFM.

Not yet tested: a real HUNITY / MRC-100 recording (none was reachable when this was written; the
sample IQ is in the libre.space thread) and a pass on the air.

# gr-satellites test recordings

From Daniel Estévez's [satellite-recordings](https://github.com/daniestevez/satellite-recordings) (released into
the public domain, Unlicense), the test set of [gr-satellites](https://github.com/daniestevez/gr-satellites):
FM-demodulated audio, 48 kHz, 16-bit mono WAV. Tests: [tests/smog.rs](../../tests/smog.rs).

| File | Satellite | What is in it | SatHunterSDR |
|---|---|---|---|
| `atl_1.wav` | ATL-1 (44830), 437.175 MHz, 1250 bd FSK | SMOG-P RA (260, 128) frames and a signalling packet | 6 frames (types 2, 3, 4, 129, 130, 131; the type 4 beacon reads "Hello World! ATL-1 is alive!"), no bit corrected; signalling: next 1250 bd, RX |
| `smog_p_5k.wav` | SMOG-P (44832), 437.15 MHz | a signalling packet announcing 5000 bd, then 5000 bd frames with AO-40 FEC (not decoded here) | the signalling packet (BER 0) |

HUNITY and MRC-100 use the same RA code with their own sync word and CRC ("MRC-100 RA"); no recording of them
was reachable when the decoder was written, so they are covered by synthetic frames in `src/smog.rs`.

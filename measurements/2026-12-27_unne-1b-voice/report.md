# UNNE-1B: voices from its FM repeater

Received by the unattended field reception on 2026-12-27, 09:33 - 09:38 UTC (locator JN97).

| | |
|---|---|
| Satellite | UNNE-1B (NORAD 101101), 436.888 MHz |
| Antenna | hand-made 70 cm Moxon, fixed, pointing up |
| Receiver | LNA, RTL-SDR (R820T), Android phone with SatHunterSDR 0.2.0-beta19-rc6 |
| Pass | up to 78 deg |
| Strongest signal | 16 - 20 dB over the noise |

**Listen: [unne-1b_fm-voice.mp3](unne-1b_fm-voice.mp3)** (2 min 17 s: all the parts with the FM carrier, the gaps
between them are cut out; levels evened out). Several amateur radio stations talk over the repeater. By ear,
"Italy Tango 9" can be made out, the beginning of an IT9 call sign (Sicily); the rest is only fragments.

![Spectrogram](spectrogram.png)

Times below count from the start of the recording:

- 15 - 75 s: 2-FSK data, about 200 baud, tones 1.7 kHz apart. Not decoded.
- 0 - 14, 85 - 134, 157 - 194 and 209 - 242 s: FM repeater. There is a 67 Hz tone under the voice at 85 - 132 s.

## Notes

- The voice was demodulated afterwards from the recorded I/Q. The app had tuned the satellite in USB, so
  live it would not have been intelligible: choose NFM by hand when the repeater is on.
- FM needs a stronger signal than data does: the weaker overs drown in the noise.

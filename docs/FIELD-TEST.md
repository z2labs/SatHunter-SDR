# Field tests: receiving a real pass and getting it analysed

Two ways, both with the app on an Android phone and the SDR on its USB port.

## 1. Without a laptop: the FIELD TEST button

For classes and anyone in the field.

1. Pick a satellite on the Satellites tab (tap it: the receiver tunes, follows the Doppler shift
   and sets the demodulator and decoder from the SatNOGS data).
2. On the Receiver tab press **FIELD TEST** a minute before AOS. The status line turns yellow:
   `◉ FIELD TEST 3:12 · 41 MB IQ · 6 frames · max el 47°`.
3. Press **END TEST** after LOS. The app zips everything into
   `Downloads/SatHunter/field_<UTC date-time>_<satellite>_<NORAD>.zip` and opens the share sheet:
   send it to a Claude chat (or anyone) for the analysis.

What the zip holds (one folder):

| File | Content |
|---|---|
| `meta.json` | app version, SDR, rate, gain, ppm, bias tee, mode, bandwidth, decoders, station, satellite, SatNOGS downlink (mode, baud, observation counts) |
| `log.jsonl` | once a second: VFO, hardware centre, mode, bandwidth, gain, channel level, dropped blocks, tracking and user offset, look angles (az, el, range, range rate), APRS / FSK counters; every decoded frame as it arrives |
| `channel_N.wav` | the demodulator's channel IQ, VFO-centred and Doppler-tracked, at the channel rate (tens of kS/s: about 20-60 MB for a 10-minute pass); a new file when the mode or bandwidth changes the rate. 2 x 16-bit PCM WAV, metadata inside, plays in SDR++ |
| `screen_NNN.jpg` | a screenshot every 30 s |
| `summary.json` | duration, max elevation, peak level, frames per decoder |

The full-band IQ recording (red dot) is still there for wideband captures; it writes the whole
receiver rate (2 MS/s = 8 MB/s), so it is for short captures, not whole passes.

## 2. With a laptop: live measurement over the lab link

For development: Claude (in the Claude desktop app on the laptop) drives the phone and measures
during the pass, as in the home lab.

1. Phone: turn on its Wi-Fi hotspot. Laptop: join it.
2. App: Settings → Debug mode → Lab link on; note the address and PIN it shows (on a hotspot the
   phone is the gateway, e.g. `192.168.43.1:8765` or `10.x.x.1:8765`).
3. Laptop: check with `curl "http://<address>/status?pin=<PIN>"`.
4. Claude reaches the phone through the laptop (Desktop Commander / the device bridge) and uses
   the usual lab endpoints: `/status`, `/measure`, `/spectrum`, `/iq`, `/aprs`, `/screenshot`,
   `/cmd` (also `field_start` / `field_stop` to keep the same files as option 1).

The Claude app on the phone alone cannot do this: a Claude session cannot reach the phone's
local network without a computer in between. Option 1 covers that case: record now, analyse later.

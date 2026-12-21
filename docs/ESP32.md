# ESP32 boards as receivers

SatHunterSDR uses the receiver of an ordinary ESP32 board through the
[ESP-SDR firmware](https://github.com/ESPARGOS/esp-sdr) (ESPARGOS project, GPL-3.0). One protocol
covers the whole family; what the app can do depends on the chip.

| Chip | Firmware | USB port | In the app | Frequencies |
|---|---|---|---|---|
| ESP32-S3 | ESP-SDR `esp32s3` | native USB (Serial/JTAG) | **full receiver**: continuous I/Q at 250 / 125 / 62.5 kS/s, audio, decoders, recording | 2204–2804 MHz |
| ESP32-S31 | ESP-SDR `esp32s31-stream` | **high-speed USB** (USB-A on the Function-CoreBoard) | **full receiver**: continuous I/Q at 4 / 8 / 16 / 20 MS/s, decimation 1/2/4/8 in the app | about 2150–2850 MHz |
| ESP32-C5 | ESP-SDR `esp32c5` + SatHunter patches (experimental) | native USB (Serial/JTAG) | **narrow I/Q** at 250 / 125 / 62.5 kS/s, **also at 5 GHz** ([below](#esp32-c5-gap-free-narrow-iq-with-two-half-banks-experimental)); old firmware: spectrum and waterfall | about 2.2–2.65 GHz and 5.18–5.8 GHz |
| ESP32-C6 | ESP-SDR `esp32c6` + SatHunter patches (experimental) | native USB (Serial/JTAG) | **narrow I/Q**: continuous 250 / 125 / 62.5 kS/s, demodulation and decoders; old firmware: spectrum and waterfall | about 1.95–2.85 GHz |
| C61, C3, S2, H2, S31 (ordinary firmware) | ESP-SDR for the chip | native USB | spectrum and waterfall | around 2.4 GHz (table in ESP-SDR `docs/rx-controls.md`) |

The app asks the board what it is (`INFO`, `CAPS`, `RANGE?`, `LIMITS?`) when it is plugged in, and
shows the chip and firmware in Settings → Receiver.

**Spectrum only** means: the firmware of these chips sends separate snapshots of up to 16380
samples (`CAP16`) with gaps between them. They are fine for looking at a band (Wi-Fi, Bluetooth,
5 GHz, a satellite's S-band beacon), but they can't be demodulated, decoded or recorded, so audio
stays silent. The S3, the S31, and the C6 and C5 with the app's firmware stream without gaps.

The receive range is where the chip's PLL actually locks (ESP-SDR `docs/rx-controls.md`, measured
reception range); outside it the board accepts the frequency but receives nothing useful. The gain
is a PHY table index, not dB.

## Flashing the firmware

### From the app

The app carries ESP-SDR firmware for the ESP32-S3, C3, C5, C6 and C61, built from the upstream
commit pinned in `firmware/esp-sdr.json` (CI: `.github/workflows/esp-firmware.yml`). Plug the
board in, then Settings → Receiver shows its chip, the firmware on it and the one in the app, with
an **Install firmware** button. The install goes over the same USB cable through the chip's ROM
bootloader (as esptool does), checks the chip ID before writing anything and verifies every image
with MD5. The board leaves the bus twice (into the bootloader, then into the new firmware); Android
may ask again for USB permission. A board that hangs in the bootloader can always be flashed again.

### From a computer (S3, C5, C6 and the other Serial/JTAG chips)

1. Open the [ESP-SDR browser installer](https://espargos.net/espsdr/app/flash.html) in Chrome or
   Edge on a computer.
2. Connect the board by its **native USB** connector (on a DevKit the one marked USB, not UART).
3. Pick the chip's firmware and press install.

The ESP32-S3 firmware there already has the I/Q stream (`IQS`). The
[Z2 Web SDR](https://z2labs.github.io/z2-web-sdr/) page installs the S3 firmware over the same
cable too.

Smooth tuning on the S3: firmware that advertises `IQTUNE` (the `iq-smooth` branch of
[zodoczi/esp-sdr](https://github.com/zodoczi/esp-sdr)) retunes inside the running stream with no
gap. With upstream firmware the app restarts the stream on every retune, which is a short gap.

### ESP32-S31 stream firmware

The stream firmware is built from the same repository (`esp32s31-stream`, see its
`docs/s31-streaming.md`):

```sh
idf.py --preview -B build-stream -DIDF_TARGET=esp32s31 \
  -DESP_SDR_STREAMING=ON -DSDKCONFIG=build-stream/sdkconfig \
  -DSDKCONFIG_DEFAULTS=sdkconfig.defaults.esp32s31-stream build
idf.py --preview -B build-stream -p <UART port> -b 115200 flash
```

Flash over the **UART** connector: the stream firmware takes over the USB PHY. Use the ESP-IDF
commit pinned in `firmware-targets.json`.

## Connecting to the phone

- **Serial/JTAG chips (S3, C5, C6 ...)**: USB-C OTG adapter or cable to the board's native USB
  connector. The phone powers the board. Android asks once for permission; the board then starts
  by itself whenever it is plugged in.
- **ESP32-S31 Function-CoreBoard**: its high-speed USB is the **USB-A receptacle**. Use a
  USB-C (phone) to USB-A *male* cable. The board draws more than the phone may give: power it
  through its UART USB-C connector from a charger or power bank, and connect the phone to the
  USB-A port.

The S31 at 8 MS/s moves 16 MB/s over the phone's USB, at 16–20 MS/s 32–40 MB/s, which not every
phone sustains (lost samples show as "blocks dropped" in the status line). 8 MS/s with
decimation /4 (2 MHz span) is a good start. The S31 stream has no digital filter below 16 MS/s:
at 4 and 8 MS/s strong signals up to 6.5 MHz away fold into the band.

## Protocol details

- Serial/JTAG chips: `docs/protocol.md`, `docs/iq-stream.md`, `docs/spectrum.md` in ESP-SDR.
  Source: `core/crates/sh-sources/src/esp.rs`.
- S31 stream: `docs/s31-streaming.md` (USB 303a:4531, vendor interface ff/53/02, JSON control,
  `ESR2` packets). Source: `core/crates/sh-sources/src/esp_s31.rs`.
- On the desktop, [esp-sdr-bridge](https://github.com/z2labs/esp-sdr-bridge) serves an S3 to
  SDR++, SDR# and GNU Radio (SpyServer / rtl_tcp); SoapyESPSDR does the same for the S31.

## ESP32-C5: gap-free narrow I/Q with two half banks (experimental)

The first attempt (2026-12-21, morning) found no way to stream from the C5; the second one (same
evening) found it. Measured with an ESP32-C5 DevKit (chip v1.0, 48 MHz crystal) on a PC, a HackRF
through 60 dB of attenuators as the source, lab scripts in `tools/lab/`.

How the C5 dump works:

- The RF dump block is the C61's: `0x600a9004` control, `0x600a9008` write index and rate (80 MHz
  divided by 1, 2, 4, 8, 10 or 20), `0x600a9018` packing `0x016da658`; the word layout is the C6's
  (I in bits 0–9, Q in 10–19). A circular dump runs at exactly the set rate.
- `0x60095004` is `HP_SYSTEM_SRAM_USAGE_CONF_REG` (ESP-IDF `hp_system_reg.h`): bits 11:8 give whole
  128 KiB SRAM banks to the MAC dump, and `MAC_DUMP_ALLOC` (bit 16) moves the dump into the upper
  64 KiB of the bank. The stock firmware uses bank 1 upper (bit 9 + ALLOC, `0x40830000`).
- While the RF owns a bank the CPU does not see its writes (reads return the bank's old contents),
  and taking the bank back stops the RF's writes. So one bank can never be read while it is written.

The two-bank ring:

- The dump alternates between bank 1 upper (`0x40830000`, bit 9 + ALLOC) and bank 2 lower
  (`0x40840000`, bit 10, no ALLOC). The two are contiguous, so one 128 KiB reservation
  (`0x40830000–0x4084ffff`) covers both; the heap keeps bank 1 lower and bank 2 upper (54 KB free).
- The RF writes one bank for about 8192 pairs (2 ms at 4 MS/s) while the CPU works on the other;
  every switch moves the ring's write position into the other bank, and sentinels show exactly
  where the old bank's data ends.
- While a bank is the RF's, the CPU can't use anything else in it, so the capture's whole working
  set is static in bank 0: the task stack, the DSP state, the USB queue. To make room, the C5's
  24 KB of spectrum buffers moved to the heap. Interrupts are masked during a run.
- Checked: 2000 bank turns (16.4 million pairs, 4.1 s) at 4 MS/s without a missing word; also at
  8, 10 and 20 MS/s; heap blocks in the shared banks keep their contents.

The stream (`IQNCO <Hz>`, `IQS <ms> <dec> 8 5`, IQS1 frames as on the C6):

- 4 MS/s in, LO-leakage removal, an NCO and a third-order CIC down to 250 / 125 / 62.5 kS/s.
  The C5 has about 60 cycles per pair at 4 MS/s; the chain uses about 55 including the USB writes.
- 30 s runs: 250 kS/s and 62.5 kS/s without a gap or a dropped frame. A HackRF tone lands where
  expected, also at 5500 and 5800 MHz.
- This C5 reads about 9.5 ppm high against the HackRF (+22 kHz at 2440 MHz, +51 kHz at 5500 MHz,
  +56 kHz at 5800 MHz), the same at every boot; set the PPM correction to about −9.5.
- The tone drifts by about 1 kHz in the first minute of a stream (warming up).
- Not yet done: sensitivity and decoding on a phone, and a CPU margin above the present ~6 %.

The stock snapshot path (`CAP16`) is separate and unchanged; at code 5 its frequency axis does not
match 4 MS/s (a tone moves 1.67 kHz per kHz), to be looked at upstream.

### C5 on a phone (2026-12-21, over the air)

Xiaomi phone running the app with the bundled firmware (installed by the app), HackRF at
2440.3 MHz over the air, levels nominal (relative only). The app compensates the C5's crystal
error (+26 kHz, +10.7 ppm on this board).

- Gain: the C5 needs about 70 or more. For the same tone, C/N0 was 33 / 42 / 44 / 45 dB-Hz
  at gain 50 / 60 / 70 / 80; below 70 the C5's own noise after the LNA sets the floor. The app
  now starts the C5 at 72 (the C6 stays at 50).
- Sweep at gain 75 (`tools/lab/c6_sens.py`):

| Level (nominal) | C/N0 | CW (15 wpm) | 9600 G3RUH frames |
|---|---|---|---|
| -25 dBm | 75.0 dB-Hz | ok | 99 % |
| -30 dBm | 70.2 dB-Hz | ok | 91 % |
| -35 dBm | 64.4 dB-Hz | ok | 60 % |
| -40 dBm | 58.6 dB-Hz | ok | 31 % |
| -45 dBm | 53.9 dB-Hz | ok | 86 % (outlier) |
| -50 dBm | 52.7 dB-Hz | ok | 21 % |
| -55 dBm | 47.9 dB-Hz | ok | 0 |
| -60 dBm | 43.4 dB-Hz | ok | 0 |
| -65 dBm | 38.1 dB-Hz | one letter wrong | 0 |
| -70 dBm | 33.8 dB-Hz | garbled | 0 |

  The CW threshold is about 38 dB-Hz, a little better than the C6 (44 dB-Hz). The 9k6 threshold
  is about 5 dB worse than the C6's (98 % at 67 dB-Hz, 67 % at 59 dB-Hz). The -45 dBm outlier shows
  that the interference changes over time. No samples were dropped; the residual tone offset
  stayed within 150 Hz.
- Interference (`tools/lab/esp_burst.py`, generator silent, 3 s per frequency, 1 ms slices):
  - 2412 MHz: Wi-Fi bursts, 17 per second, median 4 ms, 13 dB over the floor, flat across the
    passband.
  - 2484 MHz: 10 short bursts per second.
  - 2440, 2462 and 2500 MHz: clean.
  - No steady carrier of the board's own in any passband, so the Wi-Fi comes in from outside:
    the home Wi-Fi and the phone's own link.

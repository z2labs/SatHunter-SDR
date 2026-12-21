# ESP32 boards as receivers

SatHunterSDR uses the receiver of an ordinary ESP32 board through the
[ESP-SDR firmware](https://github.com/ESPARGOS/esp-sdr) (ESPARGOS project, GPL-3.0). One protocol
covers the whole family; what the app can do depends on the chip.

| Chip | Firmware | USB port | In the app | Frequencies |
|---|---|---|---|---|
| ESP32-S3 | ESP-SDR `esp32s3` | native USB (Serial/JTAG) | **full receiver**: continuous I/Q at 250 / 125 / 62.5 kS/s, audio, decoders, recording | 2204–2804 MHz |
| ESP32-S31 | ESP-SDR `esp32s31-stream` | **high-speed USB** (USB-A on the Function-CoreBoard) | **full receiver**: continuous I/Q at 4 / 8 / 16 / 20 MS/s, decimation 1/2/4/8 in the app | about 2150–2850 MHz |
| ESP32-C5 | ESP-SDR `esp32c5` | native USB (Serial/JTAG) | spectrum and waterfall, 4–80 MHz wide, **also at 5 GHz** | about 2.2–2.65 GHz and 5.18–5.8 GHz |
| ESP32-C6 | ESP-SDR `esp32c6` | native USB (Serial/JTAG) | spectrum and waterfall, 16 / 40 / 80 MHz wide | about 1.95–2.85 GHz |
| C61, C3, S2, H2, S31 (ordinary firmware) | ESP-SDR for the chip | native USB | spectrum and waterfall | around 2.4 GHz (table in ESP-SDR `docs/rx-controls.md`) |

The app asks the board what it is (`INFO`, `CAPS`, `RANGE?`, `LIMITS?`) when it is plugged in, and
shows the chip and firmware in Settings → Receiver.

**Spectrum only** means: the firmware of these chips sends separate snapshots of up to 16380
samples (`CAP16`) with gaps between them. They are fine for looking at a band (Wi-Fi, Bluetooth,
5 GHz, a satellite's S-band beacon), but they can't be demodulated, decoded or recorded, so audio
stays silent. The S3 and the S31 stream without gaps.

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

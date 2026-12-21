# ESP32-C5 continuous capture experiment (2026-12-21, first attempt)

Lab-only firmware patches (on top of `firmware/patches-dev/`, upstream ESP-SDR 3ab3b65) used to find
out whether the ESP32-C5 can stream gap-free narrow I/Q like the C6. With one bank it cannot; the
two-bank ring that works is now in `firmware/patches-dev/` (bank 1 upper + bank 2 lower). See
[docs/ESP32.md](../../../docs/ESP32.md#esp32-c5-no-gap-free-stream) for the results.

To repeat a test: copy these patches into `firmware/patches-dev/`, put `esp32c5` into
`firmware/patches-dev/lab-targets` and push; the `esp-firmware-dev` workflow builds the C5 lab image
(and its ELF/map, `esp-fw-dev-elf.zip`) into the `esp-fw-dev` prerelease. Lab commands: `REGS`,
`MCAP <n> <div> <bit>`, `RCAP <ms> <div>`, `LIVECHK <div>`, `LIVECHK2 <div>`, `IQNCO`, `IQS <ms> <dec> 8 5`.
Scripts: `tools/lab/esp_cmd.py`, `c5_regs.py`, `c5_mcap.py`, `c5_find.py`, `c5_cap_tone.py`.

Do not try `MCAP ... 10`: ownership bit 10 hands live RAM (0x40840000) to the RF and the board resets.

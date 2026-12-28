# Lab measurements over the LAN

The phone's receiver becomes a measuring instrument a PC script can drive: a signal generator
puts known signals in, the script reads back what the receiver measured and decoded, and writes
a report. First in the lab (cables, attenuators), later in the field (a real pass).

```
 VSG60 / any generator ──[attenuators]──> RTL-SDR ── phone (SatHunterSDR, debug mode)
        │ USB                                              │ Wi-Fi / USB Ethernet
        └──────────────── PC: tools/lab/lab.py ◄───────────┘  HTTP, port 8765, PIN
```

## On the phone

Settings → Debug → **Debug mode (lab link)**. The **lab console** appears on the receiver screen
(drag it anywhere, tap to fold): the phone's LAN addresses, the **PIN**, the command to type on
the PC, who is connected, the measurement phase with a progress bar and the last log lines.
Debug mode is remembered; switch it off when done (the server listens on the LAN while on).

## On the PC

Same network as the phone, Python 3, no packages:

```
python tools/lab/lab.py --phone <address> --pin <PIN> --gen demo                    # self test
python tools/lab/lab.py --phone <address> --pin <PIN> --gen manual --freq 437.1e6 --atten 80
python tools/lab/lab.py --phone <address> --pin <PIN> --gen vsg60  --freq 437.1e6 --atten 80 \
    --levels=-60,-70,-80,-90,-100,-110,-115,-120,-125,-130 --note "SMA 1 m, 40+40 dB pads"
```

- `demo`: no generator; the phone switches to the demo source and measures its CW beacon.
  Checks the whole chain (LAN, PIN, commands, measurement, CW decode) in a minute.
- `manual`: the script tells you what to set on any generator and waits for Enter.
- `vsg60`: Signal Hound VSG60A through the **VSG software's SCPI server** (TCP, `--vsg
  192.168.1.199:5124` by default), ARB mode, as in the lab's VSG60 guide:
  - VSG software: Edit → Preferences → SCPI enabled, port 5124 (restart after a change), a
    firewall rule for the port, **one** VSG software instance, and no other SCPI client while
    lab.py runs.
  - The script writes its waveforms (`sathunter_cw.cf32`, `sathunter_key_*.cf32`: float32 IQ,
    100 kS/s) into `--vsg-dir` (default `C:\sathunter_lab`) and has the VSG software load them by
    the path the VSG PC sees (`--vsg-path`, default the same): simplest is to run lab.py on the
    VSG PC itself.
  - It sets ARB, Auto Scale ON, **Output Signal Average OFF** (so |IQ| = 1 is the set level),
    sample offset 0 and count = period = file length, continuous trigger; every heavy command is
    followed by `*OPC` / `*ESR?` polling and `:SYSTem:ERRor?` is read until empty; RF is OFF
    while the phone is set up and during the noise floor.
  - The level sweep runs `--passes` times (default 2), each in a random order, and the report
    shows the mean and the spread per level.
  - `tools/lab/mock_vsg.py` answers like the VSG software and logs the commands: a dry run
    without the generator.

`--atten` is everything between the generator and the receiver input (the 3–10 dB pad that
always sits on the VSG60 output, cables, fixed and step attenuators; measure it); all levels in
the report are at the receiver input. The VSG60's absolute level is ±2 dB; warm it up ~30
minutes. Satellite-like levels (−120 … −140 dBm) need good shielding: below about −80 dBm the
leakage from the VSG60's case and USB cable matters; the noise-floor phase (generator OFF) warns
when the test frequency is not clean.

## Phases

1. **connect** — phone, receiver and settings into the report
2. **setup** — frequency, decimation /8, CW mode (gain as set on the phone, or `--gain`)
3. **noise floor** — generator off
4. **frequency accuracy** — CW carrier: offset in Hz and ppm (put the ppm into Settings)
5. **level sweep** — CW carrier at each level: peak level, SNR, C/N0, offset; sensitivity
   (level of 3 dB SNR in one FFT bin)
6. **CW decode** — a keyed message at each level: decoded text, OK / not, speed

## The report

`measurements/<date_time>_<name>/`: `report.md` (tables), `sweep.csv`, `results.json`. Commit and push it
(from the PC, author Zoltan Doczi): that is how the measurement reaches the other machines and
the cloud Claude session, which cannot reach the LAN.

## API (for other scripts)

Port 8765, PIN as `?pin=` or `X-Lab-Pin`: `GET /status`, `POST /cmd` (the app's JSON commands),
`GET /measure?hz=&bw=&secs=`, `GET /cw?secs=`, `GET /iq?secs=` (WAV), `GET /audio?secs=` (demodulated audio, 16-bit WAV, 48 kHz), `GET /stats?hours=&points=` (system statistics: CPU, memory, battery, Wi-Fi signal, link speed, traffic, ping and packet loss, and the issues with start and end; one row a minute, 7 days; `series[name][k]` belongs to `t0 + k * step_s`; the current values and open issues are in `/status` as `load`, `battery`, `device`, `issues`), `GET /files` and `GET /file?path=&offset=&len=` (the field tests and recordings kept on the phone, and nothing else; `tools/lab/fetch_phone.py` downloads them), `GET /aprs?since=` (APRS frames decoded after number `since`; decoder on with `{"cmd":"aprs","on":true}`; the 9k6 and LoRa frames come here too, LoRa on with `{"cmd":"lora","on":true}`), `POST /cmd {"cmd":"update"}` (the app looks for a newer GitHub release and opens the installer; one tap on the phone), `POST /phase`, `POST /log`,
`GET /log`. Without a phone: `cargo run --release -p sh-engine --example lab_demo` runs the engine
with the demo source and the lab link on this computer.

## RF instruments: VSG60A + BB60C (component tests)

For measuring a front-end part on its own (an LNA, a filter, a cable) the phone is replaced by a
Signal Hound BB60C spectrum analyser. All scripts run on the PC that has both instruments (the G7
laptop) and write `measurements/<date_time>_<name>/results.json`; reports and plots are made from that.

```
VSG60A ── 20 dB ── coax ── [DUT] ── bias tee ── 30 dB ── BB60C
                                       │ DC (lab supply)
```

| Script | What it measures |
|---|---|
| `tools/lab/bb60.py` | BB60C through its C API (`bb_api.dll` from the Spike folder, ctypes): `peak()`, `trace()`, `noise()`, `noise_density()` (power-averaged, dBm/Hz). Spike must not run at the same time. |
| `tools/lab/path_cal.py` | Loss of the path without the DUT, 50 MHz - 1 GHz (VSG60 CW in, BB60C reads). Everything else refers levels to the DUT's connectors with it. |
| `tools/lab/lna_char.py` | Gain vs frequency (CW, level stepped up until 25 dB over the floor), P1dB at one frequency, two-tone IIP3 (100 kHz). |
| `tools/lab/comb_sweep.py` + `plot_comb.py` | Fast transfer function: 90 tones at once (Newman phases, 2.5 dB crest factor, half a step off the carrier) from a 40 MS/s ARB, read in one span; 380-490 MHz in 200 kHz steps in about a minute. |
| `tools/lab/lna_extra.py` + `plot_lna_extra.py` | Gain stability over time, P1dB vs frequency (with re-reads of outliers), IIP3 vs tone spacing, close-in blocking (wanted tone + blocker from one ARB), harmonics, spur / oscillation scan 20 MHz - 3 GHz, noise-figure estimate from the output noise hump. `--out-loss` / `--cal-out-loss` when the output pad is changed after the path calibration. |
| `tools/lab/thru_check.py` | Without the DUT: dropout watch and the VSG60A's own two-tone IMD. |
| `tools/lab/plot_supply.py` | Summary of `lna_char.py` runs at several supply voltages. |
| `tools/lab/fast_pass.py` + `plot_pass_explainer.py` | A real satellite pass played to the phone (SGP4 Doppler written into the ARB) and the explainer figure. |

### VSG60A and BB60C notes (learned the hard way)

- **One SCPI client at a time.** Stopping a client mid-session can kill the VSG software's SCPI
  server; restart `VSG.exe` before each script (the `D:\Measurements\*.ps1` wrappers do).
- **Unacknowledged writes crash the VSG software** when sent quickly: pace every write with a query
  (`Vsg60Gen.tune()` writes the frequency and reads it back).
- `*OPC` with an ARB playing completes only at the end of the waveform period (13.5 s for a long
  keyed message): do not use it after a retune.
- Every frequency write interrupts the output for 0.02-0.35 s: for Doppler, write the Doppler into the
  waveform instead of retuning.
- After 2-3 loads of **large** ARB files the VSG software crashes: restart it between big waveforms.
- ARB rates: **20 kS/s plays about 16 % slow**; 25 and 50 kS/s play at the right rate (checked with a
  linear chirp). Small multi-tone files at 1-40 MS/s are fine.
- `:ARB:STATe OFF` then `ON` restarts the waveform at sample 0 (used to start a pass on time).
- The VSG60A's own two-tone IM3 is -53 ... -59 dBc at set levels -12 ... +2 dBm and rises above
  +4 dBm; keep the DUT's IM3 well above that (read IIP3 at the higher drive levels).
- The VSG60A reference is about +0.29 ppm high relative to the BB60C.
- The BB60C has internal spurs at multiples of 80 MHz (seen at 400, 480, 800 MHz and up); they stay
  with the generator off. The scripts flag them.
- Gaps in the generator output can come from CPU load on the PC (a build running): every script
  waits until the CPU is under 70 % (`wait_idle`).

## HackRF generator: freezes and recovery

**Measured 2026-12-25 (hackrf_freeze_test.ps1, Zoltan at the machine):** quit, stop file, the
HackRF's own reset (`hackrf_unstick.py --force`) all PASS. A force-kill while streaming leaves the
python process alive in a terminating state (a WinUSB transfer is pending), still holding the device:
PnP shows it OK, libhackrf lists it as `held`, `pnputil /restart-device` cannot help (and leaves
Windows "pending reboot", which also voided the glitch step of that run). Only a physical replug
ended the process and freed the unit. So: never `Stop-Process -Force` the generator server; stop it
with `hackrf_ctl.py quit` or the stop file. A replug stays the last resort.

`tools/lab/hackrf_server.py` keeps a HackRF One transmitting through SoapySDR (env `hackrf2026`:
libhackrf 2026.01.3, SoapyHackRF 0.3.6, libusb 1.0.30, WinUSB driver). A "freeze" is either the TX
stream no longer taking samples (`written_s` stops, `underruns` rise, I/O errors in the server log)
or, afterwards, `SoapySDR.Device.enumerate('driver=hackrf')` not listing the unit although Device
Manager shows "HackRF One" with Status OK.

### Why it happens (ProBook, 2026-12-21 ... 12-24)

- **libhackrf ends streaming for good after one failed USB transfer.** In
  `hackrf_libusb_transfer_callback` any status other than COMPLETED sets `streaming = false` and
  the transfer is never resubmitted; SoapyHackRF's `writeStream` then times out forever. Only
  `hackrf_stop_tx` + `hackrf_start_tx` (or a reopen) restarts it. A single bus glitch is enough:
  another device plugged in or out on the same controller (the ProBook has one xHCI controller and
  one root hub; both HackRFs and the phone-charging hub hang off it), RF from the transmit chain
  getting into the USB cable.
- **SoapyHackRF hides the errors.** Control-transfer failures (`hackrf_set_freq ... Input/Output
  Error`) are only logged, and `activateStream` reports a failed `hackrf_start_tx` by its return
  code, not an exception. The old `recover()` therefore printed "stream rebuilt" while the stream
  was still dead and never got to the reopen step.
- **The unit drops off the bus.** Kernel-PnP event 1010 ("surprise removed ... missing on the bus")
  for both HackRFs in the same second (2026-12-24 15:32:47) is a hub / bus event, not a firmware
  problem; the server's handle is then dead and only a reopen helps.
- **A killed transmission leaves the device unopenable.** WinUSB allows one handle per device. When
  the server is force-killed with bulk transfers in flight, the next process cannot open it
  (SoapyHackRF's enumerate opens every unit and silently skips the ones that fail, so it returns
  `[]`), or the firmware's control endpoint no longer answers (libusb cannot read it, Windows still
  shows it OK). A replug fixed it every time (2026-12-24 23:27 -> replug 23:33:26).
- Not the cause: USB selective suspend (disabled on AC and DC, no `DeviceIdleEnabled` for the
  HackRF), sleep (no S3 / resume during the runs), battery (on AC).

### What the tools do now

- `hackrf_server.py` escalates when writes stop: 1) restart the TX stream (checking
  `activateStream`'s code), 2) reopen the HackRF, 3) reset it on USB with `hackrf_unstick.py --force`
  and reopen, 4) exit with code 3 (mod_night.ps1 restarts it). More than 20 recoveries in 10 minutes
  also ends in exit 3. `status` shows `recoveries`, `usb_resets` and `last_error`.
- At start-up, when SoapySDR does not find the unit, it runs `hackrf_unstick.py` once.
- It stops cleanly (TX off, gain 0, stream and device closed) on `hackrf_ctl.py quit`, on the stop
  file `~/sathunter_hackrf/hackrf_server.stop`, on Ctrl+C / Ctrl+Break, and at a normal exit.
  `Stop-Process -Force` cannot be caught: do not use it. mod_night.ps1 quits it, then tries the stop
  file, and force-kills only as a last resort, followed by `hackrf_unstick.py`.
- `hackrf_unstick.py <serial suffix> [--force]` (and `--diag`): tells apart *absent* (not on the bus:
  replug), *not_listed* (Windows has it, libusb cannot read it: `pnputil /restart-device`),
  *held* (another process has the handle: lists candidate processes, then `pnputil`), *open_ok*
  (with `--force`: the HackRF RESET vendor request, the MCU reboots and re-enumerates with TX off).
  `pnputil` needs an elevated shell (the ssh session on the ProBook is; a scheduled task must be
  "Run with highest privileges"). With WinUSB `libusb_reset_device` only aborts and resets the
  pipes (no port reset), so it is not used.

### Procedure when it is stuck

```
python tools\lab\hackrf_ctl.py quit                           # if a server still runs
python tools\lab\hackrf_unstick.py --diag                     # state of every HackRF
python tools\lab\hackrf_unstick.py 2240564b                   # fix it if stuck (add --force after a TX freeze)
```

Exit code 0 = it opens again; 1 = replug by hand (the output says why).

Hardware check of all of this (quit, stop file, vendor reset, a USB glitch under a running server,
and a force-kill followed by `hackrf_unstick.py`): `tools\lab\hackrf_freeze_test.ps1` (elevated,
HackRF into a load, about 3 minutes; log in `~/hackrf_freeze_test.out`). Hardware-free tests:
`python -m unittest tools/lab/test_hackrf_freeze.py`.

### Windows settings for the generator laptop

- USB selective suspend: already Disabled in the active plan (AC and DC); keep it so.
- Device Manager -> USB Root Hub (USB 3.0) and the Intel xHCI controller -> Power Management:
  untick "Allow the computer to turn off this device to save power".
- Do not plug or unplug anything on the laptop's USB ports during a long run (charge the phone from
  a wall charger, keep the second HackRF plugged in or out for the whole run).
- Short shielded USB cable with a ferrite, kept away from the transmit chain and attenuators.
- Scheduled tasks that start the server: "Run with highest privileges" (so `pnputil` can work).


## Before every release: decoder regression on real IQ recordings

Any change to a decoder or the DSP chain must pass `tools/lab/iq_regression.py` on the real
recordings before a release (Zoltan's rule, 2026-12-26):

    python3 tools/lab/iq_regression.py <dir with the IQ WAVs>      # all cases must be "ok"
    python3 tools/lab/iq_regression.py <dir> --update               # raise baselines that improved

The cases and their baselines (frames per recording) are in `tools/lab/iq_regression.json`:
HUNITY, CubeSX-HSE-3, UmKA-1, VIZARD-meteo, CRIMSON-1, ASRTU-1, CUBEBUG-2, plus Foresail-1p and
Hors 1 at 0 until their decoders improve. Add every new real recording that decodes as a case.

## How much margin is left: semi-synthetic test

`tools/lab/semisynth.py` makes real recordings worse by a known amount (added noise, frequency offset, fading, a
carrier) and decodes them with the app's decoders. It shows what the regression test cannot: how close a decoder is
to losing frames. Cases are in `semisynth.json`; those marked `hold` are for checking, not for tuning.

    python3 tools/lab/semisynth.py <dir with the IQ WAVs> <out dir> --impair noise,offset,fade,cw --seeds 8

First result (2026-12-28), mean frames of 8 noise runs, burst receiver before / after its gate was made more
sensitive:

| Added noise | FrontierSat | FrontierSat b (hold) | FORESAIL-1p (hold) | Hors 1 |
|---|---|---|---|---|
| none | 19 / 25 | 14 / 15 | 4 / 4 | 41 / 42 |
| 1 dB | 12.2 / 22.5 | 2.6 / 13.2 | 4 / 4 | 32.9 / 32.8 |
| 2 dB | 4.1 / 19.1 | 1.9 / 12.5 | 4 / 3.6 | 28.4 / 28.4 |
| 3 dB | 1.2 / 13.2 | 1.5 / 8.8 | 3.8 / 3.8 | 24.9 / 25.2 |
| 4 dB | 0 / 8.0 | 0.1 / 1.1 | 2.0 / 3.5 | 18.8 / 18.6 |
| 5 dB | 0 / 1.8 | 0 / 0 | 0.2 / 3.4 | 16.0 / 16.1 |

The gate opened at 2.5 times the noise power, in single 1 ms blocks. FrontierSat's transmissions sit right there, so
whether they were decoded at all was luck.

## Unattended reception: `tools/lab/field_smart.py`

`python tools/lab/field_smart.py PHONE_IP PIN 2026-12-27T08:00 OUTDIR` leaves the phone receiving on its own. It sweeps
434.8 - 438.5 MHz, compares the spectrum with the Doppler-corrected frequency of every satellite overhead,
goes to one that is transmitting (or, if none is heard, waits on the most promising one for a minute), and
keeps the IQ clips that hold a signal. `tools/lab/pass_archive.py` then makes the publishable files.
Stop it with a file `OUTDIR/STOP`.

#!/usr/bin/env python3
"""Reference receive measurement with a second HackRF on the PC (SoapySDR / libhackrf), no app.

    python tools/lab/hackrf_pc_rx.py SERIAL_SUFFIX [MHz ...] [--atten 60]

The generator HackRF stays with hackrf_server.py; the receiver is opened by its serial. For each
frequency and gain setting (amp, LNA, VGA): the noise floor with the generator silent, a tone at
-60 and -80 dBm, C/N0 and the noise figure N0 + 174 dBm/Hz. Same FFT layout as the app's
spectrum (4096 bins at 2 MS/s).
"""
import argparse, os, sys, time
import numpy as np
import SoapySDR
from SoapySDR import SOAPY_SDR_RX, SOAPY_SDR_CS8
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from hackrf_gen import HackRfGen  # noqa: E402

ap = argparse.ArgumentParser()
ap.add_argument("serial"); ap.add_argument("mhz", nargs="*", type=float, default=[436.1, 2440.3, 145.9])
ap.add_argument("--atten", type=float, default=60.0)
a = ap.parse_args()
devs = [d for d in SoapySDR.Device.enumerate("driver=hackrf") if dict(d)["serial"].endswith(a.serial)]
if not devs:
    raise SystemExit("no HackRF with serial ..." + a.serial)
rx = SoapySDR.Device(devs[0])
gen = HackRfGen(a.atten, cal=os.path.join(os.path.dirname(os.path.abspath(__file__)), "hackrf_cal.json"))
FS, N = 2e6, 4096
rx.setSampleRate(SOAPY_SDR_RX, 0, FS)
rx.setBandwidth(SOAPY_SDR_RX, 0, 1.75e6)
st = rx.setupStream(SOAPY_SDR_RX, SOAPY_SDR_CS8)
rx.activateStream(st)
buf = np.zeros(2 * 65536, np.int8)


def grab(secs=1.0):
    want = int(secs * FS); got = []
    n = 0
    while n < want:
        sr = rx.readStream(st, [buf], 65536, timeoutUs=1_000_000)
        if sr.ret > 0:
            got.append(buf[:2 * sr.ret].copy()); n += sr.ret
    x = np.concatenate(got).astype(np.float32).view(np.float32)
    x = np.concatenate(got).astype(np.float32)
    return (x[0::2] + 1j * x[1::2]) / 128.0


def spectrum(x):
    m = len(x) // N
    w = np.hanning(N)
    s = np.mean(np.abs(np.fft.fftshift(np.fft.fft(x[:m * N].reshape(m, N) * w, axis=1), axes=1)) ** 2, axis=0)
    return 10 * np.log10(s / (np.sum(w) ** 2) + 1e-20)


def measure(f_tone_off):
    x = grab(1.2)[int(0.2 * FS):]
    x = x - np.mean(x)
    s = spectrum(x)
    k = int(round(f_tone_off / FS * N + N / 2))
    lo, hi = max(0, k - 40), min(N, k + 41)
    pk = lo + int(np.argmax(s[lo:hi]))
    mask = np.ones(N, bool); mask[max(0, pk - 20):pk + 21] = False; mask[N // 2 - 8:N // 2 + 9] = False
    mask[:N // 8] = False; mask[-N // 8:] = False  # filter skirts
    floor = float(np.median(s[mask]))
    p = float(10 * np.log10(np.sum(10 ** (s[pk - 2:pk + 3] / 10))))  # tone power over the window's main lobe
    return p, floor, (pk - N / 2) * FS / N


ENBW = 1.5 * FS / N  # Hann
print(f"receiver {dict(devs[0])['label']}, generator through {a.atten} dB; levels from hackrf_cal.json (calibrated 144-438 MHz, else clamped)")
for mhz in a.mhz:
    F = mhz * 1e6
    LO = F - 300e3  # tone 300 kHz off the receiver's DC spike
    rx.setFrequency(SOAPY_SDR_RX, 0, LO)
    for amp, lna, vga in ((0, 16, 24), (0, 32, 40), (14, 40, 42), (0, 40, 20), (14, 32, 20)):
        rx.setGain(SOAPY_SDR_RX, 0, "AMP", amp); rx.setGain(SOAPY_SDR_RX, 0, "LNA", lna); rx.setGain(SOAPY_SDR_RX, 0, "VGA", vga)
        gen.off(); time.sleep(1.3)
        _, floor0, _ = measure(300e3)
        rows = []
        for lv in (-60, -80):
            gen.cw(F, lv); time.sleep(1.6)
            p, floor, off = measure(300e3)
            cn0 = p - (floor - 10 * np.log10(ENBW))
            rows.append(f"{lv} dBm: tone {p:6.1f} dBFS, C/N0 {cn0:5.1f} dB-Hz, NF {lv - cn0 + 174:5.1f} dB")
        print(f"{mhz:8.1f} MHz amp {amp:2d} LNA {lna:2d} VGA {vga:2d}: floor {floor0:6.1f} dBFS/bin | " + " | ".join(rows), flush=True)
gen.off()
rx.deactivateStream(st); rx.closeStream(st)

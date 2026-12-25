#!/usr/bin/env python3
"""Frequency-offset check of a receiving HackRF on the PC (SoapySDR / libhackrf), no app.

    python tools/lab/hackrf_pc_offset.py SERIAL_SUFFIX [MHz ...] [--atten 60] [--dbm -70]

The generator HackRF (hackrf_server.py) sends a CW tone at F. The receiver is tuned to several
centres around F and several sample rates; for each setting the tone frequency is measured to
about 1 Hz and compared with where it should be. The centres are visited twice (A B C ... A B C)
so that an error that follows the setting (tuning/software) can be told apart from one that
follows time (reference drift).
"""
import argparse, os, sys, time
import numpy as np
import SoapySDR
from SoapySDR import SOAPY_SDR_RX, SOAPY_SDR_CS8
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from hackrf_gen import HackRfGen  # noqa: E402

ap = argparse.ArgumentParser()
ap.add_argument("serial"); ap.add_argument("mhz", nargs="*", type=float, default=[2440.3, 436.1, 145.9])
ap.add_argument("--atten", type=float, default=60.0)
ap.add_argument("--dbm", type=float, default=-70.0)
ap.add_argument("--sweep", type=float, default=0, help="instead of the fixed plan: centres every 125 kHz over +-SWEEP MHz at 8 MS/s")
a = ap.parse_args()
devs = [d for d in SoapySDR.Device.enumerate("driver=hackrf") if dict(d)["serial"].endswith(a.serial)]
if not devs:
    raise SystemExit("no HackRF with serial ..." + a.serial)
rx = SoapySDR.Device(devs[0])
gen = HackRfGen(a.atten, cal=os.path.join(os.path.dirname(os.path.abspath(__file__)), "hackrf_cal.json"))
for g, v in (("AMP", 0), ("LNA", 32), ("VGA", 30)):
    rx.setGain(SOAPY_SDR_RX, 0, g, v)
buf = np.zeros(2 * 65536, np.int8)


def grab(st, fs, secs):
    want = int(secs * fs); got = []; n = 0
    while n < want:
        sr = rx.readStream(st, [buf], 65536, timeoutUs=1_000_000)
        if sr.ret > 0:
            got.append(buf[:2 * sr.ret].copy()); n += sr.ret
    x = np.concatenate(got).astype(np.float32)
    return (x[0::2] + 1j * x[1::2]) / 128.0


def tone_freq(x, fs, f_exp):
    """Tone frequency near f_exp (Hz from the centre), ~0.1 Hz resolution."""
    t = np.arange(len(x)) / fs
    y = x * np.exp(-2j * np.pi * f_exp * t)
    d = int(fs // 20000)
    m = len(y) // d
    y = y[:m * d].reshape(m, d).mean(axis=1)  # 20 kS/s, +-10 kHz window
    n = 1 << 18
    s = np.abs(np.fft.fft(y * np.hanning(m), n)) ** 2
    k = int(np.argmax(s))
    if 0 < k < n - 1:  # parabolic interpolation
        a_, b_, c_ = np.log(s[k - 1] + 1e-30), np.log(s[k] + 1e-30), np.log(s[k + 1] + 1e-30)
        k = k + 0.5 * (a_ - c_) / (a_ - 2 * b_ + c_)
    f = k * (fs / d) / n
    if f > fs / d / 2:
        f -= fs / d
    snr = 10 * np.log10(s.max() / np.median(s))
    return f_exp + f, snr


print(f"receiver {dict(devs[0])['label']}; tone {a.dbm} dBm; err = measured - expected, Hz", flush=True)
for mhz in a.mhz:
    F = mhz * 1e6
    gen.cw(F, a.dbm); time.sleep(1.5)
    plan = [(fs, off) for fs in (2e6, 8e6) for off in (300e3, 200e3, 450e3, 125e3)] + [(fs, 300e3) for fs in (4e6, 10e6, 20e6)]
    plan = plan + plan[:4]  # revisit: setting vs time
    if a.sweep:
        k = int(a.sweep * 8)
        plan = [(8e6, j * 125e3) for j in range(-k, k + 1) if j != 0]
    for fs, off in plan:
        st = rx.setupStream(SOAPY_SDR_RX, SOAPY_SDR_CS8)
        rx.setSampleRate(SOAPY_SDR_RX, 0, fs)
        rx.setBandwidth(SOAPY_SDR_RX, 0, min(0.75 * fs, 15e6))
        rx.setFrequency(SOAPY_SDR_RX, 0, F - off)
        rx.activateStream(st)
        x = grab(st, fs, 0.6)[int(0.2 * fs):]
        rx.deactivateStream(st); rx.closeStream(st)
        f, snr = tone_freq(x - x.mean(), fs, off)
        print(f"{time.strftime('%H:%M:%S')} {mhz:8.1f} MHz fs {fs/1e6:4.0f} MS/s centre {(F-off)/1e6:10.4f}: "
              f"err {f - off:+8.1f} Hz ({(f - off) / F * 1e6:+6.2f} ppm), SNR {snr:4.1f} dB", flush=True)
gen.off()

"""LoRa packet generator for the lab: the same chain as sh-dsp/src/lora.rs `modulate`
(whitening, explicit header, CRC-16, Hamming, diagonal interleaver, Gray, chirps), which is a
port of gr-lora_sdr (EPFL, GPL-3.0).

Writes IQ for a HackRF (hackrf_transfer -t, signed 8-bit) or as complex float32 (cf32) for the
desktop decoder (cargo run --release --example lora_decode -- file.cf32 <rate>).

  python tools/lab/lora_gen.py out.cs8 --fs 2e6 --count 10 --gap 0.5 --text "NORBY-2 test"
  hackrf_transfer -t out.cs8 -f 436650000 -s 2000000 -x 0 -a 0 -R     # into an attenuator!

Defaults: NORBY / NORBY-2 (BW 250 kHz, SF10, CR 4/5, sync word 0x12, preamble 8, CRC on).
The packets are numbered ("<text> 0001") so the lost ones can be counted from the app's log.
"""

import argparse
import math

import numpy as np


def whitening_seq():
    s, r = [], 0xFF
    for _ in range(255):
        s.append(r)
        fb = bin(r & 0xB8).count("1") & 1
        r = ((r << 1) | fb) & 0xFF
    return s


def crc16(data):
    crc = 0
    for b in data:
        for _ in range(8):
            if ((crc & 0x8000) >> 8) ^ (b & 0x80):
                crc = ((crc << 1) ^ 0x1021) & 0xFFFF
            else:
                crc = (crc << 1) & 0xFFFF
            b = (b << 1) & 0xFF
    return crc


def payload_crc(p):
    return crc16(p[:-2]) ^ p[-1] ^ (p[-2] << 8) if len(p) >= 2 else 0


def header_checksum(h):
    b = lambda n, bit: (h[n] >> bit) & 1
    c4 = b(0, 3) ^ b(0, 2) ^ b(0, 1) ^ b(0, 0)
    c3 = b(0, 3) ^ b(1, 3) ^ b(1, 2) ^ b(1, 1) ^ b(2, 0)
    c2 = b(0, 2) ^ b(1, 3) ^ b(1, 0) ^ b(2, 3) ^ b(2, 1)
    c1 = b(0, 1) ^ b(1, 2) ^ b(1, 0) ^ b(2, 2) ^ b(2, 1) ^ b(2, 0)
    c0 = b(0, 0) ^ b(1, 1) ^ b(2, 3) ^ b(2, 2) ^ b(2, 1) ^ b(2, 0)
    return (c4 << 4) | (c3 << 3) | (c2 << 2) | (c1 << 1) | c0


def hamming_enc(nib, cr):
    d = [(nib >> 3) & 1, (nib >> 2) & 1, (nib >> 1) & 1, nib & 1]
    if cr == 1:
        p4 = d[0] ^ d[1] ^ d[2] ^ d[3]
        return d[3] << 4 | d[2] << 3 | d[1] << 2 | d[0] << 1 | p4
    p0 = d[3] ^ d[2] ^ d[1]
    p1 = d[2] ^ d[1] ^ d[0]
    p2 = d[3] ^ d[2] ^ d[0]
    p3 = d[3] ^ d[1] ^ d[0]
    return (d[3] << 7 | d[2] << 6 | d[1] << 5 | d[0] << 4 | p0 << 3 | p1 << 2 | p2 << 1 | p3) >> (4 - cr)


def encode_block(nibs, sf, reduced, cr):
    n = 1 << sf
    sf_app = sf - 2 if reduced else sf
    cw_len = cr + 4
    cws = [hamming_enc(nibs[i] if i < len(nibs) else 0, cr) for i in range(sf_app)]
    out = []
    for i in range(cw_len):
        row = [0] * sf
        for j in range(sf_app):
            row[j] = (cws[(i - j - 1) % sf_app] >> (cw_len - 1 - i)) & 1
        if reduced:
            row[sf_app] = sum(row[:sf_app]) & 1
        v = 0
        for bit in row:
            v = (v << 1) | bit
        g = v
        for j in range(1, sf):
            g ^= v >> j
        out.append((g + 1) % n)
    return out


def encode(payload, sf, cr, has_crc=True, ldro=False):
    ws = whitening_seq()
    ln = len(payload)
    nibs = [ln >> 4, ln & 15, (cr << 1) | int(has_crc)]
    chk = header_checksum(nibs)
    nibs += [chk >> 4, chk & 15]
    for i, b in enumerate(payload):
        w = b ^ ws[i]
        nibs += [w & 15, w >> 4]
    if has_crc:
        c = payload_crc(payload)
        nibs += [(c >> (4 * k)) & 15 for k in range(4)]
    syms = encode_block(nibs[: sf - 2], sf, True, 4)
    rest = nibs[sf - 2:]
    sf_app = sf - 2 if ldro else sf
    while rest:
        syms += encode_block(rest[:sf_app], sf, ldro, cr)
        rest = rest[sf_app:]
    return syms


def modulate(payload, fs, bw=250e3, sf=10, cr=1, sync=0x12, preamble=8, has_crc=True, ldro=None):
    n = 1 << sf
    if ldro is None:
        ldro = n / bw > 0.016
    seg = []  # (start chip, id or None for a down-chirp)
    t = 0.0
    for _ in range(preamble):
        seg.append((t, 0.0))
        t += n
    for v in ((sync >> 4) * 8, (sync & 15) * 8):
        seg.append((t, float(v)))
        t += n
    seg += [(t, None), (t + n, None), (t + 2 * n, None)]
    t += 2.25 * n
    for s in encode(payload, sf, cr, has_crc, ldro):
        seg.append((t, float(s)))
        t += n
    c = np.arange(int(t * fs / bw)) * (bw / fs)  # chip time of each sample
    starts = np.array([s[0] for s in seg])
    k = np.searchsorted(starts, c, side="right") - 1
    u = c - starts[k]
    ids = np.array([np.nan if s[1] is None else s[1] for s in seg])[k]
    up = ~np.isnan(ids)
    idv = np.where(up, ids, 0.0)
    fold = np.where(up & (u >= n - idv), u, 0.0)
    ph_up = 2 * math.pi * (u * u / (2 * n) + (idv / n - 0.5) * u - fold)
    ph_dn = -2 * math.pi * (u * u / (2 * n) - 0.5 * u)
    return np.exp(1j * np.where(up, ph_up, ph_dn)).astype(np.complex64)


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("out", help=".cs8 (HackRF, signed 8-bit) or .cf32 (complex float32)")
    a.add_argument("--fs", type=float, default=2e6, help="sample rate (default 2 MS/s)")
    a.add_argument("--bw", type=float, default=250e3)
    a.add_argument("--sf", type=int, default=10)
    a.add_argument("--cr", type=int, default=1, help="1..4 = 4/5..4/8")
    a.add_argument("--sync", type=lambda s: int(s, 0), default=0x12)
    a.add_argument("--count", type=int, default=10)
    a.add_argument("--gap", type=float, default=0.5, help="silence between packets, s")
    a.add_argument("--offset", type=float, default=0.0, help="shift the signal by this many Hz")
    a.add_argument("--text", default="SatHunterSDR LoRa test")
    a.add_argument("--hex", help="payload as hex instead of the numbered text")
    a.add_argument("--snr", type=float, help="add noise: SNR in the LoRa bandwidth, dB")
    a.add_argument("--level", type=float, default=0.7, help="peak amplitude (0..1) of the cs8 output")
    o = a.parse_args()
    gap = np.zeros(int(o.gap * o.fs), np.complex64)
    parts = [gap]
    for i in range(o.count):
        p = bytes.fromhex(o.hex) if o.hex else f"{o.text} {i + 1:04d}".encode()
        parts += [modulate(p, o.fs, o.bw, o.sf, o.cr, o.sync), gap]
    x = np.concatenate(parts)
    if o.offset:
        x = x * np.exp(2j * math.pi * o.offset / o.fs * np.arange(len(x))).astype(np.complex64)
    if o.snr is not None:
        sigma = math.sqrt((o.fs / o.bw) / 10 ** (o.snr / 10) / 2)
        rng = np.random.default_rng(1)
        x = x + (sigma * (rng.standard_normal(len(x)) + 1j * rng.standard_normal(len(x)))).astype(np.complex64)
    if o.out.endswith(".cf32") or o.out.endswith(".fc32"):
        x.astype(np.complex64).tofile(o.out)
    else:
        peak = max(np.abs(x.real).max(), np.abs(x.imag).max(), 1e-9)
        s = x / peak * o.level * 127
        iq = np.empty(2 * len(s), np.int8)
        iq[0::2] = np.round(s.real).astype(np.int8)
        iq[1::2] = np.round(s.imag).astype(np.int8)
        iq.tofile(o.out)
    print(f"{o.out}: {o.count} packets, {len(x) / o.fs:.2f} s at {o.fs / 1e6:g} MS/s, SF{o.sf} BW {o.bw / 1e3:g} kHz CR 4/{o.cr + 4} sync 0x{o.sync:02x}")


if __name__ == "__main__":
    main()

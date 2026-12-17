# Map tones that stay fixed relative to the C6 LO: raw CAP16 at 16 MS/s, then narrow IQS at several NCO offsets.
import serial, time, struct, zlib, sys
import numpy as np
port = sys.argv[1] if len(sys.argv) > 1 else "COM9"
LO = int(sys.argv[2]) if len(sys.argv) > 2 else 2440
p = serial.Serial(port, 115200, timeout=0.05)
p.dtr = True; p.rts = True; time.sleep(1.0); p.write(b"\n"); time.sleep(0.5); p.reset_input_buffer()
def cmd(c, w=2):
    p.write((c + "\n").encode()); end = time.time() + w; o = b""
    while time.time() < end:
        o += p.read(4096)
        if b"\n" in o: break
    return o.decode(errors="replace").strip()
def peaks(f, db, n=8, excl=None):
    sm = np.median(db); idx = np.argsort(db)[::-1]; out = []
    for i in idx:
        if db[i] < sm + 12: break
        if excl and abs(f[i]) < excl: continue
        if all(abs(f[i] - g) > 3 * (f[1] - f[0]) for g, _ in out): out.append((f[i], db[i] - sm))
        if len(out) >= n: break
    return sorted(out)
print(cmd("SYNC 5"), cmd(f"FREQ {LO}"), cmd("GAIN MANUAL 50"))
# raw snapshots
acc = None; got = 0
for k in range(8):
    p.write(b"CAP16 16380 6\n"); buf = b""; end = time.time() + 3
    while time.time() < end:
        buf += p.read(65536)
        h = buf.find(b"DATA ")
        if h >= 0:
            nl = buf.find(b"\n", h)
            if nl > 0:
                n = int(buf[h:nl].split()[1])
                if len(buf) >= nl + 1 + 2 * n: break
    h = buf.find(b"DATA "); nl = buf.find(b"\n", h); n = int(buf[h:nl].split()[1])
    a = np.frombuffer(buf[nl + 1:nl + 1 + 2 * n], np.int8).astype(float)
    x = a[0::2] + 1j * a[1::2]; x = x[:16384] if len(x) >= 16384 else np.pad(x, (0, 16384 - len(x)))
    x -= x.mean()
    S = np.abs(np.fft.fftshift(np.fft.fft(x * np.hanning(len(x))))) ** 2
    acc = S if acc is None else acc + S; got += 1
f = (np.arange(16384) - 8192) / 16384 * 16e6
db = 10 * np.log10(acc / got + 1e-9)
sel = np.abs(f) < 1.2e6
print("raw CAP16 (as sent, I,Q-negated), tones within +-1.2 MHz of LO [kHz, dB over median]:",
      [(round(a / 1e3, 1), round(b, 1)) for a, b in peaks(f[sel], db[sel], 10, excl=8e3)])
for nco in (0, 100000, 223500, -150000, 400000):
    cmd(f"IQNCO {nco}"); p.write(b"IQS 1500 64 8 6\n"); buf = b""; end = time.time() + 4
    while time.time() < end:
        buf += p.read(65536)
        e = buf.find(b"IQSEND")
        if e >= 0 and buf.find(b"\n", e) > 0: break
    xs = []; pos = 0
    while True:
        k = buf.find(b"IQS1", pos)
        if k < 0 or len(buf) < k + 24: break
        ns = struct.unpack_from("<H", buf, k + 16)[0]; e_ = k + 24 + 2 * ns
        if len(buf) < e_ + 4: break
        if zlib.crc32(buf[k:e_]) == struct.unpack_from("<I", buf, e_)[0]:
            a = np.frombuffer(buf[k + 24:e_], np.int8).astype(float); xs.append(a[0::2] + 1j * a[1::2])
        pos = e_ + 4
    x = np.concatenate(xs); x -= x.mean(); n = 4096; m = len(x) // n
    S = np.mean([np.abs(np.fft.fftshift(np.fft.fft(x[j*n:(j+1)*n] * np.hanning(n)))) ** 2 for j in range(m)], axis=0)
    fo = (np.arange(n) - n // 2) / n * 250e3; dbo = 10 * np.log10(S + 1e-9)
    pk = peaks(fo, dbo, 8, excl=300)
    # raw output is mirrored (the app conjugates): RF offset from LO = nco - f_out
    print(f"IQS nco {nco/1e3:+.1f} kHz: tones (f_out kHz -> LO+ kHz, dB):",
          [(round(a / 1e3, 2), round((nco - a) / 1e3, 2), round(b, 1)) for a, b in pk])

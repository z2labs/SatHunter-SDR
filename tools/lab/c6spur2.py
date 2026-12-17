# Is the 250 kHz comb in the raw samples or made by the narrow I/Q path? Raw CAP16 levels at k*250 kHz,
# then IQS at dec 128 where fs/128 = 125 kHz would show if the comb follows the decimation.
import serial, time, struct, zlib, sys
import numpy as np
port = sys.argv[1] if len(sys.argv) > 1 else "COM9"
LO = 2440
p = serial.Serial(port, 115200, timeout=0.05)
p.dtr = True; p.rts = True; time.sleep(1.0); p.write(b"\n"); time.sleep(0.5); p.reset_input_buffer()
def cmd(c, w=2):
    p.write((c + "\n").encode()); end = time.time() + w; o = b""
    while time.time() < end:
        o += p.read(4096)
        if b"\n" in o: break
    return o.decode(errors="replace").strip()
print(cmd("SYNC 5"), cmd(f"FREQ {LO}"), cmd("GAIN MANUAL 50"))
acc = None
for k in range(16):
    p.write(b"CAP16 16380 6\n"); buf = b""; end = time.time() + 3
    while time.time() < end:
        buf += p.read(65536)
        h = buf.find(b"DATA ")
        if h >= 0:
            nl = buf.find(b"\n", h)
            if nl > 0 and len(buf) >= nl + 1 + 2 * int(buf[h:nl].split()[1]): break
    h = buf.find(b"DATA "); nl = buf.find(b"\n", h); n = int(buf[h:nl].split()[1])
    a = np.frombuffer(buf[nl + 1:nl + 1 + 2 * n], np.int8).astype(float)
    x = (a[0::2] + 1j * a[1::2])[:16380]; x = np.pad(x - x.mean(), (0, 4))
    S = np.abs(np.fft.fftshift(np.fft.fft(x * np.hanning(16384)))) ** 2
    acc = S if acc is None else acc + S
f = (np.arange(16384) - 8192) / 16384 * 16e6; db = 10 * np.log10(acc + 1e-9); med = np.median(db)
print("raw CAP16, peak over median near k*125 kHz (+-2 bins):",
      {k: round(float(db[np.abs(f - k * 125e3) < 2.5e3].max() - med), 1) for k in (-4, -3, -2, -1, 1, 2, 3, 4)})
for dec, nco in ((128, 150000), (128, 250000), (128, -250000), (256, 250000)):
    cmd(f"IQNCO {nco}"); p.write(f"IQS 2000 {dec} 8 6\n".encode()); buf = b""; end = time.time() + 5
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
    x = np.concatenate(xs); x -= x.mean(); n = 4096; m = len(x) // n; fs = 16e6 / dec
    S = np.mean([np.abs(np.fft.fftshift(np.fft.fft(x[j*n:(j+1)*n] * np.hanning(n)))) ** 2 for j in range(m)], axis=0)
    fo = (np.arange(n) - n // 2) / n * fs; dbo = 10 * np.log10(S + 1e-9); md = np.median(dbo)
    top = np.argsort(dbo)[::-1][:40]; out = []
    for i in top:
        if dbo[i] < md + 12 or abs(fo[i]) < 200: continue
        if all(abs(fo[i] - g) > 300 for g, _ in out): out.append((fo[i], dbo[i] - md))
    print(f"dec {dec} nco {nco/1e3:+.0f}k: tones as LO+ kHz (both mirror signs) / dB:",
          [(round((nco - a) / 1e3, 2), round((nco + a) / 1e3, 2), round(float(b), 1)) for a, b in sorted(out)[:8]])

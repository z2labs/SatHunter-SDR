# ESP32-C6 narrow I/Q against a HackRF tone (hackrf_server.py on 127.0.0.1:5125).
# Checks the tuning direction and step, the level, and lists other tones (spurs) per setting.
import json, socket, serial, struct, sys, time, zlib
import numpy as np

port = sys.argv[1] if len(sys.argv) > 1 else "COM9"
vga = int(sys.argv[2]) if len(sys.argv) > 2 else 0
# C6: 16 MS/s (rate code 6, dec 64); C5: 4 MS/s (rate code 5, dec 16)
RATE_CODE = int(sys.argv[3]) if len(sys.argv) > 3 else 6
FS_IN = {6: 16e6, 5: 4e6}[RATE_CODE]
DEC = int(sys.argv[4]) if len(sys.argv) > 4 else (64 if RATE_CODE == 6 else 16)
LO = 2440  # C6 LO, MHz
HLO = 2439.3e6  # HackRF LO (its own DC stays away from the test band)

s = socket.create_connection(("127.0.0.1", 5125), timeout=10); sf = s.makefile("rw")
def gen(**m):
    sf.write(json.dumps(m) + "\n"); sf.flush(); r = json.loads(sf.readline())
    if not r.get("ok"): raise SystemExit(f"generator: {r}")
    return r
gen(cmd="lo", hz=HLO); gen(cmd="gain", vga=vga, amp=False)

p = serial.Serial(port, 115200, timeout=0.05)
p.dtr = True; p.rts = True; time.sleep(1.0); p.write(b"\n"); time.sleep(0.5); p.reset_input_buffer()
def cmd(c, w=2):
    p.write((c + "\n").encode()); end = time.time() + w; o = b""
    while time.time() < end:
        o += p.read(4096)
        if b"\n" in o: break
    return o.decode(errors="replace").strip()
print(cmd("SYNC 5"), cmd(f"FREQ {LO}"), cmd("GAIN MANUAL 40"))

stats = []
def capture(nco, dec=None, ms=1500):
    dec = dec or DEC
    cmd(f"IQNCO {nco}"); p.write(f"IQS {ms} {dec} 8 {RATE_CODE}\n".encode()); buf = b""; end = time.time() + ms / 1000 + 3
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
            a = np.frombuffer(buf[k + 24:e_], np.int8).astype(float); xs.append(a[0::2] - 1j * a[1::2])  # conjugate: RF orientation
        pos = e_ + 4
    e = buf.find(b"IQSEND"); stats.append(buf[e:buf.find(b"\n", e)].decode(errors="replace") if e >= 0 else "no IQSEND")
    if not xs:
        return np.zeros(4096), np.zeros(4096), 0.0
    x = np.concatenate(xs); clip = float(np.mean(np.abs(np.r_[x.real, x.imag]) >= 127))
    x -= x.mean(); n = 4096; m = len(x) // n; fs = FS_IN / dec
    S = np.mean([np.abs(np.fft.fftshift(np.fft.fft(x[j*n:(j+1)*n] * np.hanning(n)))) ** 2 for j in range(m)], axis=0)
    f = (np.arange(n) - n // 2) / n * fs; db = 10 * np.log10(S + 1e-9)
    return f, db, clip

def tones(f, db, n=6):
    md = np.median(db); out = []
    for i in np.argsort(db)[::-1]:
        if db[i] < md + 10 or len(out) >= n: break
        if abs(f[i]) < 150: continue
        if all(abs(f[i] - g) > 400 for g, _ in out): out.append((f[i], db[i] - md))
    return out

print("generator off:")
gen(cmd="silence")
for nco in (37_000, 223_500):
    f, db, c = capture(nco)
    print(f"  nco {nco/1e3:+.1f}k: tones (kHz from centre, dB):", [(round(a/1e3, 2), round(b, 1)) for a, b in tones(f, db)])
print(f"generator on (txvga {vga}):")
for target, off in ((37_000, 0), (37_000, 20_000), (37_000, -20_000), (223_500, 0), (223_500, 30_000), (-311_000, 10_000), (410_000, -15_000)):
    rf = LO * 1e6 + target + off
    gen(cmd="cw", offset=rf - HLO, scale=0.5); time.sleep(1.2)
    f, db, c = capture(target)
    t = tones(f, db, 8)
    main = max(t, key=lambda x: x[1]) if t else (float("nan"), 0)
    others = [(round(a/1e3, 2), round(b - main[1], 1)) for a, b in t if a != main[0]]
    print(f"  tone at centre{off/1e3:+.0f}k (nco {target/1e3:+.1f}k): seen at {main[0]/1e3:+.2f} kHz, {main[1]:.1f} dB over floor,"
          f" clip {c*100:.2f} %; others (kHz, dBc): {others}")
gen(cmd="silence")
print("stream reports:", *stats[:3], sep="\n  ")

# C5 narrow I/Q: stream health per NCO, then sweep a strong HackRF tone across +-400 kHz to find it.
import json, socket, serial, struct, sys, time, zlib
import numpy as np
port = sys.argv[1] if len(sys.argv) > 1 else "COM6"
vga = int(sys.argv[2]) if len(sys.argv) > 2 else 40
LO = 2440
s = socket.create_connection(("127.0.0.1", 5125), timeout=10); sf = s.makefile("rw")
def gen(**m):
    sf.write(json.dumps(m) + "\n"); sf.flush(); return json.loads(sf.readline())
HLO = LO * 1e6 - 700e3
gen(cmd="lo", hz=HLO); gen(cmd="gain", vga=vga, amp=False); gen(cmd="silence")
p = serial.Serial(port, 115200, timeout=0.05, write_timeout=2)
p.dtr = False; p.rts = True; time.sleep(0.1); p.rts = False; time.sleep(2.5); p.reset_input_buffer()
def cmd(c, w=1.0):
    p.write((c + "\n").encode()); end = time.time() + w; o = b""
    while time.time() < end:
        o += p.read(4096)
        if o.endswith(b"\n"): break
    return o.decode(errors="replace").strip()
print(cmd("SYNC 5"), cmd(f"FREQ {LO}"), cmd("GAIN MANUAL 40"))
def capture(nco, ms=800):
    cmd(f"IQNCO {nco}"); p.write(f"IQS {ms} 16 8 5\n".encode()); buf = b""; end = time.time() + ms / 1000 + 3
    while time.time() < end:
        buf += p.read(65536)
        e = buf.find(b"IQSEND")
        if e >= 0 and buf.find(b"\n", e) > 0: break
    e = buf.find(b"IQSEND"); rep = buf[e:buf.find(b"\n", e)].decode(errors="replace") if e >= 0 else "no IQSEND"
    xs = []; pos = 0; gaps = 0; nxt = None
    while True:
        k = buf.find(b"IQS1", pos)
        if k < 0 or len(buf) < k + 24: break
        ns = struct.unpack_from("<H", buf, k + 16)[0]; e_ = k + 24 + 2 * ns
        if len(buf) < e_ + 4: break
        if zlib.crc32(buf[k:e_]) == struct.unpack_from("<I", buf, e_)[0]:
            idx = struct.unpack_from("<Q", buf, k + 8)[0]
            if nxt is not None and idx != nxt: gaps += 1
            nxt = idx + ns
            a = np.frombuffer(buf[k + 24:e_], np.int8).astype(float); xs.append(a[0::2] - 1j * a[1::2])
        pos = e_ + 4
    x = np.concatenate(xs) if xs else np.zeros(8192, complex)
    return x, rep, gaps
def spec(x, fs=250e3, n=4096):
    x = x - x.mean(); m = max(1, len(x) // n)
    S = np.mean([np.abs(np.fft.fftshift(np.fft.fft(x[j*n:(j+1)*n] * np.hanning(n)))) ** 2 for j in range(m)], axis=0)
    return (np.arange(n) - n // 2) / n * fs, 10 * np.log10(S + 1e-9)
def top(f, db, k=5):
    md = np.median(db); out = []
    for i in np.argsort(db)[::-1]:
        if db[i] < md + 10 or len(out) >= k: break
        if all(abs(f[i] - g) > 500 for g, _ in out): out.append((round(f[i] / 1e3, 2), round(db[i] - md, 1)))
    return out
OFFS = [int(v) for v in sys.argv[3].split(",")] if len(sys.argv) > 3 else list(range(-400, 401, 50))
for nco in ((0, 37000, 125000, 223500, -311000) if len(sys.argv) <= 3 else ()):
    x, rep, gaps = capture(nco)
    f, db = spec(x)
    print(f"off nco {nco/1e3:+.1f}k: {len(x)} samples, gaps {gaps}, rms {np.sqrt(np.mean(np.abs(x)**2)):.1f}, tones {top(f, db)}\n   {rep}", flush=True)
print("HackRF tone sweep (stream centred at LO+100k):")
for off in OFFS:
    gen(cmd="cw", offset=LO * 1e6 + 100e3 + off * 1e3 - HLO, scale=0.5); time.sleep(0.6)
    x, rep, gaps = capture(100000, 500)
    f, db = spec(x)
    print(f"  tone at centre{off:+d}k: tones {top(f, db, 3)}", flush=True)
gen(cmd="silence")

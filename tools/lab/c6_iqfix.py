# Same blind I/Q correction as the app (esp.rs IqFix), offline on a C6 capture with a HackRF tone:
# spectrum before / after, to see what the correction removes and whether it adds anything.
import json, socket, serial, struct, sys, time, zlib
import numpy as np
port = sys.argv[1] if len(sys.argv) > 1 else "COM9"
LO, NCO = 2450, -50_000
centre = LO * 1e6 + NCO
s = socket.create_connection(("127.0.0.1", 5125), timeout=10); sf = s.makefile("rw")
def gen(**m):
    sf.write(json.dumps(m) + "\n"); sf.flush(); return json.loads(sf.readline())
HLO = centre - 700e3
gen(cmd="lo", hz=HLO); gen(cmd="gain", vga=25, amp=False)
p = serial.Serial(port, 115200, timeout=0.05)
p.dtr = True; p.rts = True; time.sleep(1.0); p.write(b"\n"); time.sleep(0.5); p.reset_input_buffer()
def cmd(c, w=2):
    p.write((c + "\n").encode()); end = time.time() + w; o = b""
    while time.time() < end:
        o += p.read(4096)
        if b"\n" in o: break
    return o.decode(errors="replace").strip()
print(cmd("SYNC 5"), cmd(f"FREQ {LO}"), cmd("GAIN MANUAL 40"), cmd(f"IQNCO {NCO}"))
def capture(ms=2000):
    p.write(f"IQS {ms} 64 8 6\n".encode()); buf = b""; end = time.time() + ms / 1000 + 3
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
            a = np.frombuffer(buf[k + 24:e_], np.int8).astype(float); xs.append(a[0::2] - 1j * a[1::2])
        pos = e_ + 4
    x = np.concatenate(xs); return x - x.mean()
def iqfix(x, rate, lo_hz):
    rot = np.exp(1j * 2 * np.pi * 2 * lo_hz / rate); ph = 1 + 0j; w = 0j; pw = 0.0
    y = np.empty_like(x)
    for n, v in enumerate(x):
        yy = v + w * np.conj(v) * ph
        pw = 0.999 * pw + 0.001 * abs(yy) ** 2
        if pw > 0: w -= yy * yy * np.conj(ph) * (2e-5 / pw)
        ph *= rot; y[n] = yy
    return y, w
def peaks(x, rate=250e3, n=4096):
    m = len(x) // n; half = m // 2
    S = np.mean([np.abs(np.fft.fftshift(np.fft.fft(x[j*n:(j+1)*n] * np.hanning(n)))) ** 2 for j in range(half, m)], axis=0)
    f = (np.arange(n) - n // 2) / n * rate; db = 10 * np.log10(S + 1e-9); md = np.median(db); out = []
    for i in np.argsort(db)[::-1]:
        if db[i] < md + 10 or len(out) >= 7: break
        if abs(f[i]) < 150: continue
        if all(abs(f[i] - g) > 400 for g, _ in out): out.append((f[i], db[i] - md))
    return [(round(a / 1e3, 2), round(b, 1)) for a, b in out]
for off in (None, 0.0, -30e3, 20e3):
    if off is None: gen(cmd="silence")
    else: gen(cmd="cw", offset=centre + off - HLO, scale=0.5)
    time.sleep(1.2)
    x = capture()
    y, w = iqfix(x, 250e3, -NCO)
    tag = "off" if off is None else f"tone centre{off/1e3:+.0f}k"
    print(f"{tag}: raw {peaks(x)}")
    print(f"{' ' * len(tag)}  fixed {peaks(y)}  w={w:.4f}")
gen(cmd="silence")

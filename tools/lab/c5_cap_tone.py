# C5 snapshots (stock CAP16 path) with a HackRF tone at known offsets: does the tone land where it should?
import json, socket, serial, sys, time
import numpy as np
port = sys.argv[1] if len(sys.argv) > 1 else "COM6"
vga = int(sys.argv[2]) if len(sys.argv) > 2 else 40
LO = 2440
s = socket.create_connection(("127.0.0.1", 5125), timeout=10); sf = s.makefile("rw")
def gen(**m):
    sf.write(json.dumps(m) + "\n"); sf.flush(); return json.loads(sf.readline())
HLO = LO * 1e6 - 700e3
gen(cmd="lo", hz=HLO); gen(cmd="gain", vga=vga, amp=False)
p = serial.Serial(port, 115200, timeout=0.05, write_timeout=2)
p.dtr = False; p.rts = True; time.sleep(0.1); p.rts = False; time.sleep(2.5); p.reset_input_buffer()
def cmd(c, w=1.0):
    p.write((c + "\n").encode()); end = time.time() + w; o = b""
    while time.time() < end:
        o += p.read(4096)
        if o.endswith(b"\n"): break
    return o.decode(errors="replace").strip()
print(cmd("SYNC 5"), cmd(f"FREQ {LO}"), cmd("GAIN MANUAL 40"))
def cap(code="5", fs=4e6):
    p.write(f"CAP16 16380 {code}\n".encode()); buf = b""; end = time.time() + 3
    while time.time() < end:
        buf += p.read(65536)
        h = buf.find(b"DATA ")
        if h >= 0:
            nl = buf.find(b"\n", h)
            if nl > 0 and len(buf) >= nl + 1 + 2 * int(buf[h:nl].split()[1]): break
    h = buf.find(b"DATA "); nl = buf.find(b"\n", h); n = int(buf[h:nl].split()[1])
    a = np.frombuffer(buf[nl + 1:nl + 1 + 2 * n], np.int8).astype(float)
    x = a[0::2] + 1j * a[1::2]; x = x[:16384] - x[:16384].mean()
    S = np.abs(np.fft.fftshift(np.fft.fft(x * np.hanning(len(x))))) ** 2
    f = (np.arange(len(x)) - len(x) // 2) / len(x) * fs; db = 10 * np.log10(S + 1e-9)
    i = int(np.argmax(db)); md = np.median(db)
    j = int(np.argmin(np.abs(f + f[i])))  # mirror bin
    return f[i], db[i] - md, db[j] - md, float(np.sqrt(np.mean(np.abs(x) ** 2)))
gen(cmd="silence"); time.sleep(0.5)
print("off:", [round(v, 1) for v in cap()])
for off in (-1000e3, -500e3, -200e3, 0, 200e3, 500e3, 1000e3):
    gen(cmd="cw", offset=LO * 1e6 + off - HLO if abs(LO * 1e6 + off - HLO) < 1e6 else 0, scale=0.5)
    if abs(LO * 1e6 + off - HLO) >= 1e6:
        gen(cmd="lo", hz=LO * 1e6 + off - 300e3); gen(cmd="cw", offset=300e3, scale=0.5)
    time.sleep(0.6)
    fpk, snr, mirror, rms = cap()
    print(f"tone at LO{off/1e3:+.0f}k: peak at {fpk/1e3:+.1f} kHz, {snr:.1f} dB over median, mirror bin {mirror:.1f} dB, rms {rms:.1f}", flush=True)
    gen(cmd="lo", hz=HLO)
gen(cmd="silence")

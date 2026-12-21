# ESP32-C5 two-bank stream soak: open-ended IQS with a HackRF tone, counts frame gaps and drops and
# checks that the tone's phase runs on without jumps (a lost block of samples shows as a jump).
import json, socket, serial, struct, sys, time, zlib
import numpy as np
port = sys.argv[1] if len(sys.argv) > 1 else "COM6"
secs = float(sys.argv[2]) if len(sys.argv) > 2 else 20
dec = int(sys.argv[3]) if len(sys.argv) > 3 else 16
vga = int(sys.argv[4]) if len(sys.argv) > 4 else 40
LO, NCO = 2440, 100000
fs = 4e6 / dec
s = socket.create_connection(("127.0.0.1", 5125), timeout=10); sf = s.makefile("rw")
def gen(**m):
    sf.write(json.dumps(m) + "\n"); sf.flush(); return json.loads(sf.readline())
HLO = LO * 1e6 - 700e3
gen(cmd="lo", hz=HLO); gen(cmd="gain", vga=vga, amp=False)
gen(cmd="cw", offset=LO * 1e6 + NCO + 20e3 - HLO, scale=0.5)
p = serial.Serial(port, 115200, timeout=0.05, write_timeout=2)
p.dtr = False; p.rts = True; time.sleep(0.1); p.rts = False; time.sleep(2.5); p.reset_input_buffer()
def cmd(c, w=1.0):
    p.write((c + "\n").encode()); end = time.time() + w; o = b""
    while time.time() < end:
        o += p.read(4096)
        if o.endswith(b"\n"): break
    return o.decode(errors="replace").strip()
print(cmd("SYNC 5"), cmd(f"FREQ {LO}"), cmd("GAIN MANUAL 40"), cmd(f"IQNCO {NCO}"))
p.write(f"IQS 0 {dec} 8 5\n".encode())
t0 = time.time(); buf = b""; xs = []; frames = gaps = bad = flagged = 0; nxt = None; start_line = None
while time.time() - t0 < secs:
    buf += p.read(1 << 16)
    if start_line is None and b"\n" in buf[:200]:
        start_line = buf[:buf.find(b"\n")].decode(errors="replace")
    while True:
        k = buf.find(b"IQS1")
        if k < 0 or len(buf) < k + 24: break
        ns = struct.unpack_from("<H", buf, k + 16)[0]; e_ = k + 24 + 2 * ns
        if len(buf) < e_ + 4: break
        if zlib.crc32(buf[k:e_]) != struct.unpack_from("<I", buf, e_)[0]:
            bad += 1; buf = buf[k + 4:]; continue
        idx = struct.unpack_from("<Q", buf, k + 8)[0]; fl = buf[k + 19]
        if fl: flagged += 1
        if nxt is not None and idx != nxt: gaps += 1
        nxt = idx + ns; frames += 1
        a = np.frombuffer(buf[k + 24:e_], np.int8).astype(float); xs.append(a[0::2] - 1j * a[1::2])
        buf = buf[e_ + 4:]
p.write(b"\n"); end = time.time() + 2; tail = b""
while time.time() < end:
    tail += p.read(65536)
    e = tail.find(b"IQSEND")
    if e >= 0 and tail.find(b"\n", e) > 0: break
e = tail.find(b"IQSEND"); endline = tail[e:tail.find(b"\n", e)].decode(errors="replace") if e >= 0 else "no IQSEND"
gen(cmd="silence")
x = np.concatenate(xs) if xs else np.zeros(1, complex)
n = len(x)
print(f"start: {start_line}")
print(f"{secs:.0f} s: {frames} frames, {n} samples ({n / fs / secs * 100:.1f} % of {fs / 1e3:.1f} kS/s), gaps {gaps}, crc errors {bad}, flagged {flagged}")
print(f"end: {endline}")
if n > 8192:
    S = np.abs(np.fft.fftshift(np.fft.fft(x[:65536 if n > 65536 else n // 2 * 2] * np.hanning(min(65536, n // 2 * 2)))))
    f = (np.arange(len(S)) - len(S) // 2) / len(S) * fs
    pk = f[np.argmax(S)]
    # mix the tone to 0, low-pass, and look for phase steps
    t = np.arange(n) / fs
    y = x * np.exp(-2j * np.pi * pk * t)
    m = 64; yy = np.convolve(y, np.ones(m) / m, mode="valid")[::m]
    ph = np.unwrap(np.angle(yy)); dph = np.diff(ph)
    jumps = int(np.sum(np.abs(dph - np.median(dph)) > 0.5))
    drift = (ph[-1] - ph[0]) / (2 * np.pi) / (len(ph) * m / fs)
    print(f"tone at {pk / 1e3:+.2f} kHz, level {20 * np.log10(np.abs(yy).mean() + 1e-9):.1f} dBFS-ish, phase jumps > 0.5 rad: {jumps} of {len(dph)}, residual drift {drift:+.1f} Hz")

# Ask an ESP-SDR board who it is (SYNC, VERSION?, INFO, CAPS, RANGE?, LIMITS?) and take one snapshot.
import serial, sys, time, struct, zlib
import numpy as np
port = sys.argv[1] if len(sys.argv) > 1 else "COM6"
mhz = int(sys.argv[2]) if len(sys.argv) > 2 else 2440
p = serial.Serial(port, 115200, timeout=0.05)
p.dtr = True; p.rts = True; time.sleep(1.0); p.write(b"\n"); time.sleep(0.5); p.reset_input_buffer()
def cmd(c, w=2.0):
    p.write((c + "\n").encode()); end = time.time() + w; o = b""
    while time.time() < end:
        o += p.read(4096)
        if b"\n" in o and time.time() > end - w + 0.3: break
    return o.decode(errors="replace").strip()
for c in ("SYNC 5", "VERSION?", "INFO", "CAPS", "RANGE?", "LIMITS?", f"FREQ {mhz}", "GAIN MANUAL 40"):
    print(f"{c:16s} -> {cmd(c)[:300]}")
code = sys.argv[3] if len(sys.argv) > 3 else "6"
t0 = time.time(); p.write(f"CAP16 16380 {code}\n".encode()); buf = b""; end = time.time() + 4
while time.time() < end:
    buf += p.read(65536)
    h = buf.find(b"DATA ")
    if h >= 0:
        nl = buf.find(b"\n", h)
        if nl > 0 and len(buf) >= nl + 1 + 2 * int(buf[h:nl].split()[1]): break
h = buf.find(b"DATA ")
if h < 0:
    print("CAP16: no DATA:", buf[:200]); sys.exit()
nl = buf.find(b"\n", h); hdr = buf[h:nl].decode(); n = int(hdr.split()[1])
a = np.frombuffer(buf[nl + 1:nl + 1 + 2 * n], np.int8).astype(float)
x = a[0::2] + 1j * a[1::2]
print(f"CAP16 {hdr} in {time.time() - t0:.2f} s, rms {np.sqrt(np.mean(np.abs(x - x.mean()) ** 2)):.1f}, clip {np.mean(np.abs(a) >= 127) * 100:.2f} %")

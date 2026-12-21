# ESP32-C5 lab: RF dump block registers before and after stock captures at several rates (needs REGS).
import serial, sys, time
port = sys.argv[1] if len(sys.argv) > 1 else "COM6"
p = serial.Serial(port, 115200, timeout=0.05)
p.dtr = True; p.rts = True; time.sleep(1.0); p.write(b"\n"); time.sleep(0.5); p.reset_input_buffer()
def cmd(c, w=1.5):
    p.write((c + "\n").encode()); end = time.time() + w; o = b""
    while time.time() < end:
        o += p.read(1 << 16)
        k = o.rfind(b"\n")
        if k >= 0 and (b"REGS" in o or b"OK" in o or b"ERR" in o or b"SYNC" in o or b"VERSION" in o): pass
    return o
def regs(tag):
    o = cmd("REGS").decode(errors="replace")
    line = next((l for l in o.splitlines() if l.startswith("REGS")), o[:200])
    print(f"{tag:14s} {line}", flush=True)
print(cmd("SYNC 5").decode(errors="replace").strip()[:80], cmd("VERSION?").decode(errors="replace").strip()[:160])
cmd("FREQ 2440"); cmd("GAIN MANUAL 40")
regs("idle")
for code in ("5", "4", "3", "2", "1", "0"):
    o = cmd(f"CAP16 16380 {code}", 2.0)
    h = o.find(b"DATA ")
    print(f"CAP16 code {code}: {o[h:o.find(b'\n', h)].decode() if h >= 0 else o[:60]}")
    regs(f"after code {code}")

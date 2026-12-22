# ESP32-C5 lab: which SRAM block does the RF dump write for each ownership bit (MCAP, lab firmware)?
import serial, sys, time
port = sys.argv[1] if len(sys.argv) > 1 else "COM6"
p = serial.Serial(port, 115200, timeout=0.05)
p.dtr = True; p.rts = True; time.sleep(1.0); p.write(b"\n"); time.sleep(0.5); p.reset_input_buffer()
def cmd(c, w=2.0, want=None):
    p.write((c + "\n").encode()); end = time.time() + w; o = b""
    while time.time() < end:
        o += p.read(4096)
        if want and want in o and o.endswith(b"\n"): break
    return o.decode(errors="replace").strip()
print(cmd("SYNC 5", 1.5, b"SYNC"), "|", cmd("VERSION?", 1.5, b"}")[:150])
print(cmd("FREQ 2440", 1, b"OK"), cmd("GAIN MANUAL 40", 1, b"OK"))
for div in (5,):
    for bit in (9, 10, 11, 12, 13, 8):  # risky last: a bit that hands live RAM to the RF crashes the board
        print(cmd(f"MCAP 16380 {div} {bit}", 3.0, b"heap"), flush=True)
print(cmd("MCAP 4096 0 9", 3.0, b"heap"))
print(cmd("CAP16 16380 5", 2.0, b"DATA")[:60])

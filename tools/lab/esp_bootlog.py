# Reset an ESP over USB-Serial/JTAG (RTS) and print what it says for a few seconds.
import serial, sys, time
port = sys.argv[1] if len(sys.argv) > 1 else "COM6"
secs = float(sys.argv[2]) if len(sys.argv) > 2 else 4
p = serial.Serial(port, 115200, timeout=0.1)
p.dtr = False; p.rts = True; time.sleep(0.1); p.rts = False
end = time.time() + secs; o = b""
while time.time() < end:
    o += p.read(4096)
print(o.decode(errors="replace")[-3000:])

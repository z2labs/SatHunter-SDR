# Reset an ESP-SDR board (RTS pulse, DTR low), wait for it, then send each argument as a command and print the replies.
import serial, sys, time
port = sys.argv[1]
p = serial.Serial(port, 115200, timeout=0.1, write_timeout=2)
p.dtr = False; p.rts = True; time.sleep(0.1); p.rts = False
end = time.time() + 3; boot = b""
while time.time() < end:
    boot += p.read(4096)
print("boot:", boot.decode(errors="replace").strip().replace("\r", "")[-400:], flush=True)
for c in sys.argv[2:]:
    w = 9.0 if c.startswith("SWAP") else 4.0 if c.startswith(("MCAP", "CAP")) else 1.5
    try:
        p.write((c + "\n").encode())
    except serial.SerialTimeoutException:
        print(f"{c} -> write timeout (the board does not read USB)", flush=True); break
    end = time.time() + w; o = b""
    while time.time() < end:
        o += p.read(65536)
    txt = o.decode(errors="replace")
    if c.startswith("CAP16"):
        h = txt.find("DATA "); txt = txt[h:txt.find("\n", h)] if h >= 0 else txt[:80]
    print(f"{c} -> {txt.strip()[:int(__import__("os").environ.get("ESP_CMD_MAX", "400"))]}", flush=True)

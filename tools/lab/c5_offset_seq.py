# Does the C5 stream's frequency offset depend on what ran before? One boot, a HackRF tone at a fixed
# place, short IQS runs interleaved with stock snapshots, FREQ re-tunes and gain changes.
import json, socket, serial, struct, sys, time, zlib
import numpy as np
port = sys.argv[1] if len(sys.argv) > 1 else "COM6"
LO = int(sys.argv[2]) if len(sys.argv) > 2 else 2440
NCO, OFF = 100000, 20000
s = socket.create_connection(("127.0.0.1", 5125), timeout=10); sf = s.makefile("rw")
def gen(**m):
    sf.write(json.dumps(m) + "\n"); sf.flush(); return json.loads(sf.readline())
HLO = LO * 1e6 - 700e3
gen(cmd="lo", hz=HLO); gen(cmd="gain", vga=int(sys.argv[3]) if len(sys.argv) > 3 else 40, amp=False); gen(cmd="cw", offset=LO * 1e6 + NCO + OFF - HLO, scale=0.5)
p = serial.Serial(port, 115200, timeout=0.05, write_timeout=2)
p.dtr = False; p.rts = True; time.sleep(0.1); p.rts = False; time.sleep(2.5); p.reset_input_buffer()
def cmd(c, w=1.0, until=b"\n"):
    p.write((c + "\n").encode()); end = time.time() + w; o = b""
    while time.time() < end:
        o += p.read(65536)
        if until in o and o.endswith(b"\n"): break
    return o
def stream(ms=600):
    cmd(f"IQNCO {NCO}"); p.write(f"IQS {ms} 16 8 5\n".encode()); buf = b""; end = time.time() + ms / 1000 + 3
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
    x = np.concatenate(xs); x -= x.mean(); n = 8192; m = len(x) // n
    S = np.mean([np.abs(np.fft.fftshift(np.fft.fft(x[j*n:(j+1)*n] * np.hanning(n)))) ** 2 for j in range(m)], axis=0)
    f = (np.arange(n) - n // 2) / n * 250e3; S[np.abs(f + NCO) < 2000] = 0; S[np.abs(f) < 300] = 0
    i = int(np.argmax(S)); return f[i] / 1e3, 10 * np.log10(S[i] / np.median(S))
def show(tag):
    f, d = stream(); print(f"{tag:28s} tone at {f:+8.2f} kHz ({d:4.1f} dB); expected {OFF / 1e3:+.1f} + C5 error", flush=True)
cmd("SYNC 5"); cmd(f"FREQ {LO}"); cmd("GAIN MANUAL 40")
show("first stream")
show("second stream")
cmd("CAP16 16380 5", 2, b"DATA"); show("after a CAP16 (4 MS/s)")
cmd("CAP16 16380 0", 2, b"DATA"); show("after a CAP16 (80 MS/s)")
cmd(f"FREQ {LO}"); show("after FREQ again")
cmd(f"FREQ {LO + 1}"); cmd(f"FREQ {LO}"); show("after FREQ away and back")
cmd("GAIN MANUAL 30"); show("after GAIN 30")
cmd("GAIN MANUAL 40"); show("after GAIN 40")
show("again")
gen(cmd="silence")

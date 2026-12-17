# Phone + ESP32-C6 over the lab link, HackRF tone on 127.0.0.1:5125: where the tone and the spurs land
# in the phone's own display spectrum.
import json, socket, sys, time, urllib.request
ip, pin = sys.argv[1], sys.argv[2]
vga = int(sys.argv[3]) if len(sys.argv) > 3 else 25
base = f"http://{ip}:8765"
def get(path):
    with urllib.request.urlopen(f"{base}{path}{'&' if '?' in path else '?'}pin={pin}", timeout=30) as r:
        return json.loads(r.read())
st = get("/status")
print({k: st.get(k) for k in ("center_hz", "freq_hz", "rate", "sample_rate", "source", "gain", "ppm", "running", "spectrum_only")})
print("esp:", {k: st.get("esp", {}).get(k) for k in ("chip", "firmware", "stream")})
s = socket.create_connection(("127.0.0.1", 5125), timeout=10); sf = s.makefile("rw")
def gen(**m):
    sf.write(json.dumps(m) + "\n"); sf.flush(); return json.loads(sf.readline())
def spec(tag):
    sp = get("/spectrum")
    keys = list(sp.keys())
    db = sp.get("db") or sp.get("bins") or sp.get("power")
    c = sp.get("center_hz", st.get("center_hz")); r = sp.get("rate") or sp.get("span") or sp.get("sample_rate")
    if not db or not r:
        print(tag, "spectrum keys:", keys); return
    n = len(db); srt = sorted(db); med = srt[n // 2]
    pk = []
    for i in sorted(range(n), key=lambda i: -db[i]):
        if db[i] < med + 8 or len(pk) >= 6: break
        f = (i - n / 2) / n * r
        if all(abs(f - g) > r / 200 for g, _ in pk): pk.append((f, db[i] - med))
    print(tag, f"centre {c/1e6:.6f} MHz, span {r/1e3:.0f} kHz, peaks (kHz from centre, dB):", [(round(f/1e3, 2), round(d, 1)) for f, d in pk])
c = st.get("center_hz")
gen(cmd="silence"); time.sleep(2); spec("generator off:")
HLO = c - 700e3
gen(cmd="lo", hz=HLO); gen(cmd="gain", vga=vga, amp=False)
for off in (0, 20e3, -30e3):
    gen(cmd="cw", offset=c + off - HLO, scale=0.5); time.sleep(2.5); spec(f"tone at centre{off/1e3:+.0f}k (HackRF scale):")
gen(cmd="silence")

#!/usr/bin/env python3
"""Download the phone's own recordings and field tests over the lab link.

    python fetch_phone.py PHONE_IP PIN OUTDIR [WORD ...]     # only paths that hold one of the words
    python fetch_phone.py PHONE_IP PIN --list

Continues a broken download where it stopped. Nothing is deleted on the phone.
"""
import json, os, sys, time, urllib.parse, urllib.request

ip, pin, out = sys.argv[1:4]
words = sys.argv[4:]
BASE = "http://%s:8765" % ip


def get(path, timeout):
    return urllib.request.urlopen("%s%s%spin=%s" % (BASE, path, "&" if "?" in path else "?", pin), timeout=timeout).read()


files = json.loads(get("/files", 60))["files"]
if out == "--list":
    for f in files:
        print("%9.1f MB  %s  %s" % (f["size"] / 1e6, time.strftime("%m-%d %H:%M", time.localtime(f["mtime"])), f["path"]))
    sys.exit()
PART = 4 << 20
for f in files:
    if words and not any(w.lower() in f["path"].lower() for w in words):
        continue
    to = os.path.join(out, *f["path"].split("/"))
    os.makedirs(os.path.dirname(to), exist_ok=True)
    have = os.path.getsize(to) if os.path.exists(to) else 0
    t, start, bad = time.time(), have, 0
    with open(to, "ab") as w:
        while have < f["size"]:
            try:
                b = get("/file?path=%s&offset=%d&len=%d" % (urllib.parse.quote(f["path"], safe="/"), have, PART), 60)
                if not b:
                    break
                w.write(b)
                have += len(b)
                bad = 0
            except Exception as e:  # noqa: BLE001
                bad += 1
                print("  retry %d: %r" % (bad, e), flush=True)
                if bad > 20:
                    sys.exit("link lost, run it again to go on")
                time.sleep(5)
    print("%s  %.1f MB, %.1f MB/s" % (f["path"], have / 1e6, (have - start) / 1e6 / max(time.time() - t, 0.01)), flush=True)

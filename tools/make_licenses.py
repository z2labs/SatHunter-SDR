"""Collect the licences of everything that ships in the app into one text file.

    python tools/make_licenses.py [--out android/app/src/main/assets/licenses.txt]

Run after `cargo fetch` (CI does it before the Android build): it walks the Rust crates that the
Android library (sh-android) depends on, as `cargo metadata` resolves them for an Android target,
and copies each crate's LICENSE / COPYING / NOTICE files from the cargo registry. Identical licence
texts are printed once and referred to. The Android-side libraries and the bundled data are listed
by hand at the end. The app shows the file under Settings -> About -> Open-source licences.
"""
import argparse
import hashlib
import json
import os
import subprocess
import sys

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))

ANDROID_SIDE = """\
Android side (Apache License 2.0; its text is among the crate licence texts below):
  AndroidX Core, Activity, Lifecycle, Jetpack Compose (UI, Foundation, Material 3, Material Icons)
    - The Android Open Source Project, https://developer.android.com/jetpack/androidx
  Kotlin standard library, kotlinx.coroutines - JetBrains s.r.o. and contributors
  Android NDK libc++ (libc++_shared.so) - LLVM Project, Apache-2.0 WITH LLVM-exception

Data shipped with or used by the app:
  Natural Earth 1:110m land polygons - public domain, https://www.naturalearthdata.com
  SatNOGS DB satellite and transmitter data - Libre Space Foundation, CC BY-SA 4.0,
    https://db.satnogs.org
  CelesTrak orbital elements - T.S. Kelso, https://celestrak.org
"""


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--out", default=os.path.join(ROOT, "android/app/src/main/assets/licenses.txt"))
    ap.add_argument("--root-crate", default="sh-android")
    ap.add_argument("--target", default="aarch64-linux-android")
    a = ap.parse_args()
    meta = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--filter-platform", a.target,
         "--manifest-path", os.path.join(ROOT, "core/Cargo.toml")]))
    pkgs = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    ws = set(meta["workspace_members"])
    root = next(i for i in ws if pkgs[i]["name"] == a.root_crate)
    # normal (not dev, not build-only) dependencies reachable from the Android library
    seen, todo = set(), [root]
    while todo:
        i = todo.pop()
        if i in seen:
            continue
        seen.add(i)
        for d in nodes[i]["deps"]:
            if any(k["kind"] in (None, "normal") for k in d["dep_kinds"]):
                todo.append(d["pkg"])
    texts, order, lines = {}, [], []
    for i in sorted(seen - ws, key=lambda i: (pkgs[i]["name"], pkgs[i]["version"])):
        p = pkgs[i]
        d = os.path.dirname(p["manifest_path"])
        files = sorted(f for f in os.listdir(d) if f.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE")))
        refs = []
        for f in files:
            fp = os.path.join(d, f)
            if not os.path.isfile(fp):
                continue
            t = open(fp, encoding="utf-8", errors="replace").read().strip()
            h = hashlib.sha1(t.encode()).hexdigest()[:8]
            if h not in texts:
                texts[h] = t
                order.append(h)
            refs.append("[%s]" % h)
        lines.append("  %s %s - %s%s%s" % (
            p["name"], p["version"], p.get("license") or "see licence file",
            ("  " + p["repository"]) if p.get("repository") else "",
            ("  text: " + " ".join(refs)) if refs else ""))
    out = ["SatHunterSDR - open-source licences", "",
           "SatHunterSDR is free software under the GNU General Public License v3.0 or later;",
           "source: https://github.com/z2labs/SatHunter-SDR", "",
           "Rust crates in the app's native library (%d):" % len(lines)] + lines + ["", ANDROID_SIDE, "",
           "=" * 72, "Licence texts", "=" * 72]
    for h in order:
        out += ["", "[%s]" % h, "-" * 72, texts[h]]
    os.makedirs(os.path.dirname(a.out), exist_ok=True)
    open(a.out, "w", encoding="utf-8").write("\n".join(out) + "\n")
    print("%d crates, %d distinct licence texts -> %s" % (len(lines), len(order), a.out), file=sys.stderr)


if __name__ == "__main__":
    main()

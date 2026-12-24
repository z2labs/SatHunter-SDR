"""Bring a "frozen" HackRF back without a physical replug.

    <env>\\python.exe tools/lab/hackrf_unstick.py 2240564b          diagnose, fix only if stuck
    <env>\\python.exe tools/lab/hackrf_unstick.py 2240564b --force  also reset a unit that opens fine
    <env>\\python.exe tools/lab/hackrf_unstick.py --diag            only print what every HackRF looks like

A serial suffix is enough. Exit code 0 when the unit opens at the end, 1 when it does not (replug it),
2 on bad usage. Run it while nothing has the HackRF open (stop hackrf_server.py first: hackrf_ctl.py quit).

What it looks at (Windows, WinUSB driver from Zadig; libhackrf through ctypes, no SoapySDR needed):
  absent      not on the bus at all (Get-PnpDevice does not list it as present): unplugged or it
              dropped off; nothing to do in software.
  not_listed  Windows has it ("HackRF One", Status OK) but libusb/libhackrf cannot read it: the
              firmware's control endpoint does not answer. Fix: pnputil /restart-device (needs an
              elevated shell, which the ssh session on the ProBook is), i.e. a software replug.
  held        libhackrf lists it but cannot open it: another process still has the WinUSB handle
              (WinUSB is exclusive), typically a killed generator whose USB I/O never finished.
              Its processes are printed; pnputil /restart-device is tried as well.
  open_ok     it opens. With --force it is reset anyway through the HackRF RESET vendor request
              (the MCU reboots and re-enumerates, transmitter off): use it after a TX stream froze.
Escalation per unit: vendor reset (if it opens) -> pnputil /restart-device -> "replug it".
"""
import argparse
import ctypes
import os
import re
import subprocess
import sys
import time

VID_PID = "USB\\VID_1D50&PID_6089"
HACKRF_SUCCESS = 0


def log(msg):
    print(time.strftime("%H:%M:%S ") + msg, flush=True)


class LibHackRF:
    """The few libhackrf calls needed, through ctypes (the same DLL SoapyHackRF uses)."""

    class _List(ctypes.Structure):
        _fields_ = [("serial_numbers", ctypes.POINTER(ctypes.c_char_p)),
                    ("usb_board_ids", ctypes.POINTER(ctypes.c_int)),
                    ("usb_device_index", ctypes.POINTER(ctypes.c_int)),
                    ("devicecount", ctypes.c_int),
                    ("usb_devices", ctypes.POINTER(ctypes.c_void_p)),
                    ("usb_devicecount", ctypes.c_int)]

    def __init__(self, path=None):
        self.lib = ctypes.CDLL(path or self.find())
        L = self.lib
        L.hackrf_device_list.restype = ctypes.POINTER(self._List)
        L.hackrf_device_list_free.argtypes = [ctypes.POINTER(self._List)]
        L.hackrf_open_by_serial.argtypes = [ctypes.c_char_p, ctypes.POINTER(ctypes.c_void_p)]
        L.hackrf_reset.argtypes = [ctypes.c_void_p]
        L.hackrf_close.argtypes = [ctypes.c_void_p]
        L.hackrf_error_name.restype = ctypes.c_char_p
        L.hackrf_error_name.argtypes = [ctypes.c_int]
        r = L.hackrf_init()
        if r != HACKRF_SUCCESS:
            raise RuntimeError("hackrf_init: " + self.err(r))

    @staticmethod
    def find():
        env = os.environ.get("HACKRF_DLL")
        if env:
            return env
        cands = []
        for base in (sys.prefix, os.path.dirname(sys.executable)):
            for name in ("hackrf-0.dll", "hackrf.dll", "libhackrf.dll"):
                cands.append(os.path.join(base, "Library", "bin", name))
        cands += ["/usr/lib/x86_64-linux-gnu/libhackrf.so.0", "/usr/local/lib/libhackrf.so.0",
                  "/usr/lib/libhackrf.so.0", "/opt/homebrew/lib/libhackrf.dylib"]
        for c in cands:
            if os.path.exists(c):
                return c
        raise RuntimeError("libhackrf not found (set HACKRF_DLL); looked in: " + ", ".join(cands[:3]))

    def err(self, r):
        return "%d %s" % (r, (self.lib.hackrf_error_name(r) or b"?").decode(errors="replace"))

    def listed(self):
        """[(serial or None, )] for every HackRF libusb sees; serial None = seen but not openable."""
        p = self.lib.hackrf_device_list()
        if not p:
            return []
        try:
            lst = p.contents
            out = []
            for i in range(lst.devicecount):
                s = lst.serial_numbers[i]
                out.append(s.decode(errors="replace").lower() if s else None)
            return out
        finally:
            self.lib.hackrf_device_list_free(p)

    def open(self, serial):
        h = ctypes.c_void_p()
        r = self.lib.hackrf_open_by_serial(serial.encode(), ctypes.byref(h))
        return r, (h if r == HACKRF_SUCCESS else None)

    def reset(self, h):
        return self.lib.hackrf_reset(h)

    def close(self, h):
        return self.lib.hackrf_close(h)

    def exit(self):
        self.lib.hackrf_exit()


def _ps(cmd, timeout=30):
    r = subprocess.run(["powershell", "-NoProfile", "-NonInteractive", "-Command", cmd],
                       capture_output=True, text=True, timeout=timeout)
    return r.returncode, r.stdout


class WinPnp:
    """Windows device manager side: which HackRFs are present, restart one, who holds it."""

    def present(self):
        """{serial (lower case, full 32 hex): instance id} of the HackRFs Windows has on the bus."""
        rc, out = _ps("Get-PnpDevice -PresentOnly -EA 0 | ? InstanceId -like '%s\\*' | ForEach-Object InstanceId" % VID_PID)
        res = {}
        for line in out.splitlines():
            m = re.search(r"VID_1D50&PID_6089\\([0-9A-Fa-f]+)", line)
            if m:
                res[m.group(1).lower()] = line.strip()
        return res

    def restart(self, instance_id):
        """pnputil /restart-device: stops and restarts the device node (needs admin). (ok, text)"""
        r = subprocess.run(["pnputil", "/restart-device", instance_id], capture_output=True, text=True,
                           timeout=60)
        txt = (r.stdout + r.stderr).strip().replace("\r", "")
        # pnputil exits 0 on success; 3010 = needs a reboot (the device could not be stopped: a handle
        # is still open), anything else = failed (not elevated, ...)
        return r.returncode == 0, "rc %d: %s" % (r.returncode, " / ".join(t for t in txt.splitlines() if t.strip()))

    def holders(self):
        """Processes that look like HackRF users (informational): [(pid, command line)]."""
        rc, out = _ps("Get-CimInstance Win32_Process -EA 0 | ? { $_.CommandLine -match "
                      "'hackrf|SoapySDR|gnuradio|sdrpp|SDR\\+\\+' -and $_.ProcessId -ne %d } | "
                      "ForEach-Object { '' + $_.ProcessId + ' ' + $_.CommandLine }" % os.getpid())
        res = []
        for line in out.splitlines():
            parts = line.strip().split(" ", 1)
            if len(parts) == 2 and parts[0].isdigit() and "hackrf_unstick" not in parts[1]:
                res.append((int(parts[0]), parts[1]))
        return res


class NoPnp:
    """Not Windows: no device manager view; libusb's view only."""

    def present(self):
        return None

    def restart(self, instance_id):
        return False, "not on Windows"

    def holders(self):
        return []


def match(serials, suffix):
    suffix = suffix.lower()
    return [s for s in serials if s and s.endswith(suffix)]


def diagnose(lib, pnp, suffix):
    """(state, details) of the HackRF whose serial ends in suffix; see the module doc."""
    present = pnp.present()
    listed = lib.listed()
    in_pnp = match(present, suffix) if present is not None else None
    in_list = match(listed, suffix)
    d = {"pnp": in_pnp, "listed": in_list, "unnamed": listed.count(None), "all_listed": listed}
    if in_list:
        r, h = lib.open(in_list[0])
        if h is not None:
            lib.close(h)
            return "open_ok", d
        d["open_error"] = lib.err(r)
        return "held", d
    if listed.count(None):
        # libusb sees a HackRF but cannot read its serial: libusb_open failed -> held by someone.
        # (With two units and one of them unnamed we cannot tell which; Windows' view decides.)
        if in_pnp or in_pnp is None:
            return "held", d
    if in_pnp:
        return "not_listed", d
    return "absent", d


def wait_open(lib, pnp, suffix, secs):
    t_end = time.time() + secs
    state, d = diagnose(lib, pnp, suffix)
    while state != "open_ok" and time.time() < t_end:
        time.sleep(0.5)
        state, d = diagnose(lib, pnp, suffix)
    return state, d


def unstick(suffix, force=False, lib=None, pnp=None, wait=15.0, allow_pnp=True):
    """Make the HackRF with this serial suffix openable again. True if it opens at the end."""
    own = lib is None
    lib = lib or LibHackRF()
    pnp = pnp or (WinPnp() if os.name == "nt" else NoPnp())
    try:
        state, d = diagnose(lib, pnp, suffix)
        log("HackRF ...%s: %s %s" % (suffix, state, {k: v for k, v in d.items() if k != "all_listed"}))
        if state == "open_ok" and not force:
            return True
        if state == "absent":
            log("  not on the USB bus: unplugged or dropped off; replug it (or check the cable / hub)")
            return False
        if state == "open_ok":
            r, h = lib.open(match(lib.listed(), suffix)[0])
            if h is not None:
                rr = lib.reset(h)  # the MCU reboots at once: an I/O error here is normal
                log("  vendor RESET sent (%s); waiting for it to come back" % lib.err(rr))
                lib.close(h)
                time.sleep(1.5)
                state, d = wait_open(lib, pnp, suffix, wait)
                log("  after reset: %s" % state)
                if state == "open_ok":
                    return True
        if state == "held":
            for pid, cmd in pnp.holders():
                log("  possible holder: pid %d %s" % (pid, cmd[:160]))
        if allow_pnp and state in ("held", "not_listed", "open_ok"):
            ids = [v for k, v in (pnp.present() or {}).items() if k.endswith(suffix.lower())]
            for iid in ids:
                ok, txt = pnp.restart(iid)
                log("  pnputil /restart-device %s: %s" % (iid, txt))
            if ids:
                time.sleep(2.0)
                state, d = wait_open(lib, pnp, suffix, wait)
                log("  after restart-device: %s" % state)
                if state == "open_ok":
                    return True
        log("  still %s: replug the HackRF by hand%s" % (
            state, " (and end the processes listed above)" if state == "held" else ""))
        return False
    finally:
        if own:
            lib.exit()


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("serial", nargs="?", default="", help="serial suffix, e.g. 2240564b")
    ap.add_argument("--force", action="store_true", help="reset it even if it opens fine")
    ap.add_argument("--diag", action="store_true", help="only print the state of every HackRF")
    ap.add_argument("--no-pnp", action="store_true", help="never run pnputil /restart-device")
    ap.add_argument("--wait", type=float, default=15.0, help="seconds to wait for it to come back")
    a = ap.parse_args(argv)
    lib = LibHackRF()
    pnp = WinPnp() if os.name == "nt" else NoPnp()
    try:
        if a.diag or not a.serial:
            present = pnp.present()
            listed = lib.listed()
            log("Windows present: %s" % (sorted(present) if present is not None else "n/a"))
            log("libhackrf listed: %s" % listed)
            for s in sorted(set((present or {}).keys()) | {x for x in listed if x}):
                state, d = diagnose(lib, pnp, s[-8:])
                log("  ...%s: %s%s" % (s[-8:], state, ("  (" + d["open_error"] + ")") if "open_error" in d else ""))
            if not a.serial:
                return 0
            if a.diag:
                return 0
        ok = unstick(a.serial, force=a.force, lib=lib, pnp=pnp, wait=a.wait, allow_pnp=not a.no_pnp)
        return 0 if ok else 1
    finally:
        lib.exit()


if __name__ == "__main__":
    sys.exit(main())

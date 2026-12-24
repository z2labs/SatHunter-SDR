"""HackRF generator server: keeps the HackRF open and transmitting for the whole session.

    python tools/lab/hackrf_server.py [serial suffix]   (on the PC with the HackRF; leave it running)

Why: on Windows, stopping a HackRF transmission (hackrf_transfer killed, or at EOF) left the
process hung on the USB device, unkillable until the HackRF was replugged (2026-11-07, HackRF One
older than r6, firmware 2026.01.3, libhackrf 2024.02.1). This server opens it once through
SoapySDR, streams continuously (zeros when "off") and changes frequency, gain and waveform live;
it never stops the stream. lab scripts talk to it (hackrf_gen.HackRfGen) over TCP 127.0.0.1:5125,
one JSON object per line:

  {"cmd":"lo","hz":436350000}           LO frequency (the signal sits at LO + its offset)
  {"cmd":"gain","vga":20,"amp":false}   TX VGA 0-47 dB, RF amplifier
  {"cmd":"file","path":"...iq8","scale":0.5}  loop a signed 8-bit IQ file at 2 MS/s, scaled
  {"cmd":"cw","offset":250000,"scale":0.9}  a tone at LO + offset, amplitude 0-1
  {"cmd":"silence"}                     zeros (the stream keeps running)
  {"cmd":"status"}
  {"cmd":"quit"}                        stop the stream properly, close the HackRF and exit

Stopping it: never Stop-Process -Force / kill it while it streams (a killed transmission can leave
the HackRF unopenable until a replug, see docs/LAB.md "HackRF generator: freezes"). Use one of
  python tools/lab/hackrf_ctl.py quit
  New-Item ~/sathunter_hackrf/hackrf_server.stop     (the server polls for it twice a second)
  Ctrl+C / Ctrl+Break in its console
All of them stop TX, set the gain to 0, close the stream and the device, then exit.

Self-healing: when writes stop being taken (libhackrf ends streaming for good after a single failed
USB transfer), it escalates: 1) restart the TX stream, 2) reopen the HackRF, 3) reset it on USB
(tools/lab/hackrf_unstick.py --force: vendor RESET, else pnputil /restart-device), 4) exit with
code 3 so mod_night.ps1 / the caller starts it again. At start-up, when the HackRF is not found it
runs hackrf_unstick.py once before giving up (--no-unstick turns that off).

Run it with libhackrf 2026.01 or newer (radioconda env hackrf2026): with 2024.02.1 even a proper
stop hung the device.
Every reply is one JSON line: {"ok":true,...} or {"ok":false,"error":...}.
"""
import atexit
import gc
import json
import os
import signal
import socketserver
import subprocess
import sys
import threading
import time

import numpy as np

RATE = 2_000_000
PORT = 5125
HERE = os.path.dirname(os.path.abspath(__file__))
STATE_DIR = os.path.join(os.path.expanduser("~"), "sathunter_hackrf")
STOP_FILE = os.path.join(STATE_DIR, "hackrf_server.stop")
PID_FILE = os.path.join(STATE_DIR, "hackrf_server.pid")
FAILS_PER_LEVEL = 3          # failed writes (each waits up to 1 s) before escalating
MAX_RECOVERIES = 20          # in RECOVERY_WINDOW s; more means it will not heal: exit(3)
RECOVERY_WINDOW = 600.0
NO_UNSTICK = "--no-unstick" in sys.argv


def log(msg):
    print(time.strftime("%Y-%m-%d %H:%M:%S ") + msg, flush=True)


def tx_serial():
    """Which HackRF transmits when two are plugged in: argv[1], env HACKRF_TX_SERIAL, or
    ~/sathunter_hackrf/tx_serial.txt (a serial suffix is enough); else the first one."""
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    if args:
        return args[0]
    if os.environ.get("HACKRF_TX_SERIAL"):
        return os.environ["HACKRF_TX_SERIAL"]
    f = os.path.join(STATE_DIR, "tx_serial.txt")
    if os.path.exists(f):
        return open(f).read().strip()
    return ""


def unstick_usb(serial, force):
    """Run hackrf_unstick.py in its own process (its libhackrf/libusb context must not share ours).
    True when the HackRF opens afterwards."""
    if NO_UNSTICK or not serial:
        return False
    cmd = [sys.executable, "-u", os.path.join(HERE, "hackrf_unstick.py"), serial[-8:]]
    if force:
        cmd.append("--force")
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=120)
    except Exception as e:  # noqa: BLE001
        log(f"  hackrf_unstick failed to run: {e!r}")
        return False
    for line in (r.stdout + r.stderr).splitlines():
        if line.strip():
            print("  unstick| " + line, flush=True)
    return r.returncode == 0


def open_tx(SoapySDR, allow_unstick=True):
    """(SoapySDR.Device, serial) of the transmitting HackRF. When SoapySDR does not find it (e.g.
    Windows still shows it, but it cannot be opened), try a USB-level reset once."""
    want = tx_serial()
    for attempt in (1, 2):
        found = SoapySDR.Device.enumerate({"driver": "hackrf"})
        if want:
            found = [d for d in found if dict(d).get("serial", "").endswith(want)]
        if found:
            info = dict(found[0])
            log(f"transmitter: {info.get('label')}")
            return SoapySDR.Device(found[0]), info.get("serial", want)
        if attempt == 1 and allow_unstick and want and not NO_UNSTICK:
            log(f"no HackRF ...{want} found by SoapySDR; trying a USB reset (hackrf_unstick)")
            if not unstick_usb(want, force=False):
                break
    raise SystemExit("no HackRF found by SoapySDR" + (f" with serial ...{want}" if want else ""))


class StreamError(RuntimeError):
    pass


class Tx:
    def __init__(self, soapy=None):
        if soapy is None:
            import SoapySDR as soapy
        self.S, self.TX = soapy, soapy.SOAPY_SDR_TX
        self.dlock = threading.RLock()   # every self.dev / self.stream use outside the writer loop
        self.lock = threading.Lock()     # the waveform buffer
        self.lo = 436.35e6
        self.vga, self.amp = 0, False
        self.dev, self.serial = open_tx(soapy)
        self.stream = None
        try:
            self.setup()
        except StreamError as e:
            # Opens, but TX does not start (seen after a killed transmission): reset it on USB once.
            log(f"TX does not start ({e}); resetting the HackRF on USB")
            self.release()
            if not unstick_usb(self.serial, force=True):
                raise SystemExit("HackRF opens but TX does not start, and the USB reset did not help")
            self.dev, self.serial = open_tx(soapy, allow_unstick=False)
            self.setup()
        self.buf, self.pos = None, 0
        self.zero = np.zeros(2 * 65536, dtype=np.int8)
        self.written = 0
        self.errors = 0
        self.recoveries = 0
        self.usb_resets = 0
        self.level = 0          # escalation level since the last good write
        self.recent = []        # times of the recent recoveries
        self.last_error = ""
        self.desc = "silence"
        self.quit = False
        self.closed = False
        self.scale = 1.0
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()

    # --- device -------------------------------------------------------------------------------
    def setup(self):
        """Sample rate, bandwidth, LO, gain, TX stream started. Raises StreamError if the stream does
        not start (SoapyHackRF only logs control-transfer errors; activateStream's code is checked)."""
        d = self.dev
        d.setSampleRate(self.TX, 0, RATE)
        d.setBandwidth(self.TX, 0, 1.75e6)
        d.setFrequency(self.TX, 0, self.lo)
        d.setGain(self.TX, 0, "VGA", self.vga)
        d.setGain(self.TX, 0, "AMP", 14 if self.amp else 0)
        self.stream = d.setupStream(self.TX, "CS8")
        r = d.activateStream(self.stream)
        if r != 0:
            raise StreamError(f"activateStream returned {r}")

    def stop_stream(self):
        if self.dev is None or self.stream is None:
            return
        try:
            self.dev.deactivateStream(self.stream)   # hackrf_stop_tx: transceiver off
        except Exception as e:  # noqa: BLE001
            log(f"  deactivate: {e!r}")
        try:
            self.dev.closeStream(self.stream)
        except Exception as e:  # noqa: BLE001
            log(f"  close stream: {e!r}")
        self.stream = None

    def release(self):
        """Close the HackRF (SoapyHackRF's destructor calls hackrf_close) so nothing in this process
        holds the WinUSB handle any more."""
        self.stop_stream()
        self.dev = None
        gc.collect()

    # --- writer -------------------------------------------------------------------------------
    def next_chunk(self, n):
        with self.lock:
            buf = self.buf
            if buf is None:
                return self.zero
            if self.pos >= len(buf):
                self.pos = 0
            if len(buf) < 2 * n:
                reps = (2 * n) // len(buf) + 1
                buf = np.tile(np.asarray(buf), reps)
            chunk = buf[self.pos:self.pos + 2 * n]
            if len(chunk) < 2 * n:  # wrap around the loop
                chunk = np.concatenate([chunk, buf[:2 * n - len(chunk)]])
            self.pos = (self.pos + 2 * n) % len(buf)
            scale = self.scale
        if scale != 1.0:
            chunk = np.clip(np.round(chunk.astype(np.float32) * scale), -127, 127).astype(np.int8)
        return np.ascontiguousarray(chunk, dtype=np.int8)

    def run(self):
        n = 65536  # samples per write
        while not self.quit:
            chunk = self.next_chunk(n)
            off = 0
            failed = 0
            while off < n and not self.quit:
                # No lock here: only this thread replaces dev/stream (in recover), and holding a lock
                # across a blocking write would starve the control commands.
                dev, stream = self.dev, self.stream
                if dev is None or stream is None:
                    break
                sr = dev.writeStream(stream, [chunk[2 * off:]], n - off, timeoutUs=1_000_000)
                if sr.ret > 0:
                    off += sr.ret
                    self.written += sr.ret
                    failed = 0
                    self.level = 0
                else:
                    self.errors += 1
                    failed += 1
                    time.sleep(0.01)
                    # The TX stream can stop taking samples for good (2026-12-21 23:02, 2026-12-22
                    # 22:31, 2026-12-24 14:45: written_s frozen, underruns rising): libhackrf ends
                    # streaming after one failed USB transfer and never resubmits. Escalate.
                    if failed >= FAILS_PER_LEVEL:
                        self.recover(sr.ret)
                        failed = 0
            if self.dev is None and not self.quit:
                time.sleep(0.5)

    def recover(self, code):
        """Escalate from self.level: 1 restart the stream, 2 reopen the HackRF, 3 USB reset + reopen,
        then exit(3). A level is skipped if it raises; the level is cleared by the next good write."""
        if self.quit:
            return
        now = time.time()
        self.recent = [t for t in self.recent if now - t < RECOVERY_WINDOW] + [now]
        self.recoveries += 1
        self.level += 1
        log(f"TX stream stuck (writeStream {code}), recovery #{self.recoveries}, level {self.level}")
        if len(self.recent) > MAX_RECOVERIES:
            self.fatal(f"{len(self.recent)} recoveries in {RECOVERY_WINDOW:.0f} s")
        with self.dlock:
            while self.level <= 3 and not self.quit:
                try:
                    if self.level == 1:
                        self.stop_stream()
                        self.setup()
                        log("  stream restarted")
                    elif self.level == 2:
                        self.release()
                        time.sleep(1.0)
                        self.dev, self.serial = open_tx(self.S, allow_unstick=False)
                        self.setup()
                        log("  HackRF reopened")
                    else:
                        self.release()
                        self.usb_resets += 1
                        log("  resetting the HackRF on USB")
                        if not unstick_usb(self.serial or tx_serial(), force=True):
                            raise StreamError("USB reset did not bring it back")
                        self.dev, self.serial = open_tx(self.S, allow_unstick=False)
                        self.setup()
                        log("  HackRF reset and reopened")
                    return
                except (Exception, SystemExit) as e:  # noqa: BLE001
                    self.last_error = f"level {self.level}: {e!r}"
                    log(f"  level {self.level} failed: {e!r}")
                    self.level += 1
            self.fatal("every recovery level failed")

    def fatal(self, why):
        log(f"  {why}; the server exits so it can be started again (replug the HackRF if that fails)")
        self.shutdown("fatal")
        os._exit(3)

    # --- control ------------------------------------------------------------------------------
    def shutdown(self, why=""):
        """Stop TX, gain to 0, close the stream and the HackRF. Safe to call more than once and from
        any thread."""
        with self.lock:
            if self.closed:
                return
            self.closed = True
            self.buf = None
        self.quit = True
        if threading.current_thread() is not self.thread:
            self.thread.join(timeout=3.0)
        with self.dlock:
            if self.dev is not None:
                try:
                    self.dev.setGain(self.TX, 0, "VGA", 0)
                    self.dev.setGain(self.TX, 0, "AMP", 0)
                except Exception:  # noqa: BLE001
                    pass
            self.release()
        log(f"HackRF closed ({why})")

    def set_buf(self, buf, desc, scale=1.0):
        with self.lock:
            self.buf, self.pos, self.desc, self.scale = buf, 0, desc, scale

    def handle(self, m):
        c = m.get("cmd")
        if c == "quit":
            self.shutdown("quit command")
            threading.Thread(target=lambda: (time.sleep(0.3), os._exit(0)), daemon=True).start()
            return {"ok": True, "quit": True}
        if self.closed:
            return {"ok": False, "error": "server is shutting down"}
        if c == "lo":
            self.lo = float(m["hz"])
            with self.dlock:
                self.dev.setFrequency(self.TX, 0, self.lo)
        elif c == "gain":
            self.vga = int(m.get("vga", self.vga))
            self.amp = bool(m.get("amp", self.amp))
            with self.dlock:
                self.dev.setGain(self.TX, 0, "VGA", self.vga)
                self.dev.setGain(self.TX, 0, "AMP", 14 if self.amp else 0)
        elif c == "file":
            scale = float(m.get("scale", 1.0))
            self.set_buf(np.memmap(m["path"], dtype=np.int8, mode="r"),
                         "%s x%.3f" % (os.path.basename(m["path"]), scale), scale)
        elif c == "cw":
            off, k = float(m["offset"]), 127 * float(m.get("scale", 1.0))
            n = RATE  # 1 s loop, whole cycles
            cyc = round(off)
            ph = 2 * np.pi * ((cyc * np.arange(n, dtype=np.int64)) % n) / n
            b = np.empty(2 * n, dtype=np.int8)
            b[0::2] = np.round(k * np.cos(ph))
            b[1::2] = np.round(k * np.sin(ph))
            self.set_buf(b, "cw %+d Hz scale %.3f" % (cyc, k / 127))
        elif c == "silence":
            self.set_buf(None, "silence")
        elif c != "status":
            return {"ok": False, "error": "unknown cmd %r" % c}
        return {"ok": True, "lo": self.lo, "vga": self.vga, "amp": self.amp, "playing": self.desc,
                "written_s": round(self.written / RATE, 1), "underruns": self.errors,
                "recoveries": self.recoveries, "usb_resets": self.usb_resets,
                "last_error": self.last_error}


TX = None


class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        try:
            for line in self.rfile:
                try:
                    r = TX.handle(json.loads(line))
                except Exception as e:  # noqa: BLE001
                    r = {"ok": False, "error": str(e)}
                self.wfile.write((json.dumps(r) + "\n").encode())
        except (ConnectionResetError, ConnectionAbortedError, BrokenPipeError):
            pass  # the client went away (Windows: WinError 10054); nothing to do


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True

    def service_actions(self):
        """Called by serve_forever about twice a second: the stop file means a graceful quit."""
        if os.path.exists(STOP_FILE):
            try:
                os.remove(STOP_FILE)
            except OSError:
                pass
            log("stop file found")
            graceful_exit("stop file")


def graceful_exit(why, code=0):
    if TX is not None:
        TX.shutdown(why)
    try:
        os.remove(PID_FILE)
    except OSError:
        pass
    os._exit(code)


def install_handlers():
    def on_signal(signum, frame):
        graceful_exit(f"signal {signum}")
    for name in ("SIGINT", "SIGTERM", "SIGBREAK"):
        if hasattr(signal, name):
            try:
                signal.signal(getattr(signal, name), on_signal)
            except (ValueError, OSError):
                pass
    atexit.register(lambda: TX is not None and TX.shutdown("exit"))


def main():
    global TX
    os.makedirs(STATE_DIR, exist_ok=True)
    if os.path.exists(STOP_FILE):
        os.remove(STOP_FILE)  # a stale one from an earlier run
    install_handlers()
    TX = Tx()
    with open(PID_FILE, "w") as f:
        f.write(str(os.getpid()))
    log("HackRF open, streaming (silence); listening on 127.0.0.1:%d" % PORT)
    with Server(("127.0.0.1", PORT), Handler) as srv:
        srv.serve_forever(poll_interval=0.5)


if __name__ == "__main__":
    main()

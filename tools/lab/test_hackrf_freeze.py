"""Hardware-free tests of the HackRF freeze handling (hackrf_server.py recovery / shutdown,
hackrf_unstick.py escalation), with fake SoapySDR / libhackrf / Windows PnP.

    python -m unittest tools/lab/test_hackrf_freeze.py      (or: pytest tools/lab/test_hackrf_freeze.py)
"""
import os
import sys
import tempfile
import threading
import time
import types
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hackrf_server as hs  # noqa: E402
import hackrf_unstick as hu  # noqa: E402

SERIAL = "0000000000000000308066e62240564b"


class Exit(Exception):
    pass


class FakeSoapy:
    """Enough of SoapySDR for hackrf_server.Tx. Behaviour is set per test through the attributes."""
    SOAPY_SDR_TX = 0

    def __init__(self):
        self.present = True
        self.opened = 0
        self.devices = []
        self.write_ok = True          # writeStream takes samples
        self.activate_codes = []      # codes returned by successive activateStream calls (then 0)
        soapy = self

        class Device:
            @staticmethod
            def enumerate(args):
                return [{"driver": "hackrf", "serial": SERIAL, "label": "HackRF One #0 " + SERIAL}] if soapy.present else []

            def __init__(self, kw):
                soapy.opened += 1
                soapy.devices.append(self)
                self.calls = []
                self.closed = False

            def __getattr__(self, name):
                def f(*a, **k):
                    self.calls.append((name, a))
                    return 0
                return f

            def setupStream(self, *a):
                self.calls.append(("setupStream", a))
                return object()

            def activateStream(self, st):
                self.calls.append(("activateStream", ()))
                return soapy.activate_codes.pop(0) if soapy.activate_codes else 0

            def writeStream(self, st, bufs, n, timeoutUs=0):
                time.sleep(0.001)
                return types.SimpleNamespace(ret=n if soapy.write_ok else -1)

            def __del__(self):
                self.closed = True

        self.Device = Device


def make_tx(soapy):
    with mock.patch.object(sys, "argv", ["hackrf_server.py", "2240564b"]):
        return hs.Tx(soapy)


def wait_for(cond, secs=5.0):
    t = time.time() + secs
    while time.time() < t:
        if cond():
            return True
        time.sleep(0.01)
    return False


class ServerTests(unittest.TestCase):
    def setUp(self):
        self.p = [mock.patch.object(sys, "argv", ["hackrf_server.py", "2240564b"]),
                  mock.patch.object(hs, "unstick_usb", return_value=True),
                  mock.patch.object(hs.os, "_exit", side_effect=Exit),
                  mock.patch.object(hs, "log", lambda m: None)]
        for p in self.p:
            p.start()
        self.soapy = FakeSoapy()

    def tearDown(self):
        for p in self.p:
            p.stop()

    def stop(self, tx):
        tx.quit = True
        tx.thread.join(3)

    def test_streams_and_status(self):
        tx = make_tx(self.soapy)
        self.assertTrue(wait_for(lambda: tx.written > 0))
        r = tx.handle({"cmd": "cw", "offset": 1000, "scale": 0.5})
        self.assertTrue(r["ok"])
        self.assertEqual(r["recoveries"], 0)
        self.stop(tx)

    def test_level1_restarts_stream(self):
        tx = make_tx(self.soapy)
        self.soapy.write_ok = False
        self.assertTrue(wait_for(lambda: tx.recoveries >= 1))
        self.soapy.write_ok = True
        w = tx.written
        self.assertTrue(wait_for(lambda: tx.written > w))
        self.assertEqual(self.soapy.opened, 1)  # same device, stream restarted
        names = [c[0] for c in self.soapy.devices[0].calls]
        self.assertIn("deactivateStream", names)
        self.assertGreaterEqual(names.count("activateStream"), 2)
        self.assertTrue(wait_for(lambda: tx.level == 0))
        self.stop(tx)

    def test_level2_reopens_when_stream_does_not_start(self):
        tx = make_tx(self.soapy)
        self.soapy.activate_codes = [-2]   # the level-1 restart fails (SOAPY_SDR_STREAM_ERROR)
        self.soapy.write_ok = False
        self.assertTrue(wait_for(lambda: self.soapy.opened >= 2))
        self.soapy.write_ok = True
        w = tx.written
        self.assertTrue(wait_for(lambda: tx.written > w))
        self.assertIn("level 1", tx.last_error)
        hs.unstick_usb.assert_not_called()
        self.stop(tx)

    def test_level3_usb_reset_then_exit(self):
        tx = make_tx(self.soapy)
        self.soapy.write_ok = False
        exited = []
        orig_fatal = tx.fatal

        def fatal(why):
            exited.append(why)
            tx.quit = True
            try:
                orig_fatal(why)
            except Exit:
                pass
        tx.fatal = fatal
        self.soapy.present = False          # reopen fails from now on
        self.assertTrue(wait_for(lambda: exited, 15))
        hs.unstick_usb.assert_called()      # level 3 ran a USB reset
        self.assertTrue(hs.unstick_usb.call_args.kwargs.get("force"))
        self.assertTrue(tx.closed)

    def test_quit_closes_device(self):
        tx = make_tx(self.soapy)
        self.assertTrue(wait_for(lambda: tx.written > 0))
        dev = self.soapy.devices[0]
        with mock.patch.object(hs.threading, "Thread") as T:  # the delayed os._exit
            r = tx.handle({"cmd": "quit"})
        self.assertTrue(r["quit"])
        T.assert_called()
        names = [c[0] for c in dev.calls]
        self.assertIn("deactivateStream", names)
        self.assertIn("closeStream", names)
        self.assertIn(("setGain", (0, 0, "VGA", 0)), dev.calls)
        self.assertIsNone(tx.dev)
        self.assertFalse(tx.thread.is_alive())
        self.assertFalse(tx.handle({"cmd": "status"})["ok"])
        tx.shutdown("again")  # idempotent

    def test_open_unsticks_once_when_not_enumerated(self):
        self.soapy.present = False

        def unstick(serial, force):
            self.soapy.present = True
            return True
        with mock.patch.object(hs, "unstick_usb", side_effect=unstick) as u:
            dev, serial = hs.open_tx(self.soapy)
        u.assert_called_once()
        self.assertFalse(u.call_args.kwargs["force"])
        self.assertEqual(serial, SERIAL)

    def test_open_gives_up_when_unstick_fails(self):
        self.soapy.present = False
        hs.unstick_usb.return_value = False
        with self.assertRaises(SystemExit):
            hs.open_tx(self.soapy)

    def test_stop_file(self):
        with tempfile.TemporaryDirectory() as d:
            stop = os.path.join(d, "stop")
            open(stop, "w").close()
            srv = types.SimpleNamespace()
            with mock.patch.object(hs, "STOP_FILE", stop), mock.patch.object(hs, "graceful_exit") as g:
                hs.Server.service_actions(srv)
            g.assert_called_once()
            self.assertFalse(os.path.exists(stop))


class FakeLib:
    def __init__(self):
        self.listed_v = [SERIAL]
        self.open_ok = True
        self.resets = 0
        self.after_reset = None

    def listed(self):
        return list(self.listed_v)

    def open(self, serial):
        return (0, object()) if self.open_ok else (-1000, None)

    def reset(self, h):
        self.resets += 1
        if self.after_reset:
            self.after_reset()
        return -1000

    def close(self, h):
        return 0

    def err(self, r):
        return str(r)


class FakePnp:
    def __init__(self, present=True):
        self.p = {SERIAL: "USB\\VID_1D50&PID_6089\\" + SERIAL.upper()} if present else {}
        self.restarts = []
        self.on_restart = None

    def present(self):
        return dict(self.p)

    def restart(self, iid):
        self.restarts.append(iid)
        if self.on_restart:
            self.on_restart()
        return True, "rc 0"

    def holders(self):
        return [(1234, "python hackrf_server.py")]


class UnstickTests(unittest.TestCase):
    def setUp(self):
        self.p = [mock.patch.object(hu, "log", lambda m: None), mock.patch.object(hu.time, "sleep", lambda s: None)]
        for p in self.p:
            p.start()

    def tearDown(self):
        for p in self.p:
            p.stop()

    def test_states(self):
        lib, pnp = FakeLib(), FakePnp()
        self.assertEqual(hu.diagnose(lib, pnp, "2240564b")[0], "open_ok")
        lib.open_ok = False
        self.assertEqual(hu.diagnose(lib, pnp, "2240564b")[0], "held")
        lib.listed_v = [None]
        self.assertEqual(hu.diagnose(lib, pnp, "2240564b")[0], "held")
        lib.listed_v = []
        self.assertEqual(hu.diagnose(lib, pnp, "2240564b")[0], "not_listed")
        self.assertEqual(hu.diagnose(lib, FakePnp(present=False), "2240564b")[0], "absent")

    def test_ok_without_force_does_nothing(self):
        lib, pnp = FakeLib(), FakePnp()
        self.assertTrue(hu.unstick("2240564b", lib=lib, pnp=pnp, wait=0.1))
        self.assertEqual(lib.resets, 0)
        self.assertEqual(pnp.restarts, [])

    def test_force_uses_vendor_reset(self):
        lib, pnp = FakeLib(), FakePnp()
        self.assertTrue(hu.unstick("2240564b", force=True, lib=lib, pnp=pnp, wait=0.1))
        self.assertEqual(lib.resets, 1)
        self.assertEqual(pnp.restarts, [])

    def test_not_listed_uses_pnputil(self):
        lib, pnp = FakeLib(), FakePnp()
        lib.listed_v = []
        pnp.on_restart = lambda: setattr(lib, "listed_v", [SERIAL])
        self.assertTrue(hu.unstick("2240564b", lib=lib, pnp=pnp, wait=0.1))
        self.assertEqual(len(pnp.restarts), 1)

    def test_held_still_held_fails(self):
        lib, pnp = FakeLib(), FakePnp()
        lib.open_ok = False
        self.assertFalse(hu.unstick("2240564b", lib=lib, pnp=pnp, wait=0.1))
        self.assertEqual(len(pnp.restarts), 1)

    def test_absent_fails_without_touching(self):
        lib, pnp = FakeLib(), FakePnp(present=False)
        lib.listed_v = []
        self.assertFalse(hu.unstick("2240564b", force=True, lib=lib, pnp=pnp, wait=0.1))
        self.assertEqual(pnp.restarts, [])
        self.assertEqual(lib.resets, 0)

    def test_other_unit_not_reset(self):
        lib, pnp = FakeLib(), FakePnp()
        lib.listed_v = [SERIAL, "0000000000000000308066e622c0464b"]
        hu.unstick("2240564b", force=True, lib=lib, pnp=pnp, wait=0.1)
        self.assertTrue(all(i.endswith("2240564B") for i in pnp.restarts))


if __name__ == "__main__":
    threading.stack_size(0)
    unittest.main()

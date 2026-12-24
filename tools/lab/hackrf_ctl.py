"""Send one command to hackrf_server.py:  python tools/lab/hackrf_ctl.py status|quit|silence

"quit" is the way to stop the server (it stops TX and closes the HackRF before exiting); never
force-kill it while it transmits. Exit code 1 when no server is listening."""
import json
import socket
import sys

try:
    c = socket.create_connection(("127.0.0.1", 5125), timeout=10)
except OSError as e:
    print(json.dumps({"ok": False, "error": "hackrf_server.py not reachable: %s" % e}))
    sys.exit(1)
c.sendall((json.dumps({"cmd": sys.argv[1] if len(sys.argv) > 1 else "status"}) + "\n").encode())
print(c.makefile("r").readline().strip())

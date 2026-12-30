#!/usr/bin/env python3
"""Stands in for the Discord app and prints what it is told to show.

    . tools/harness.sh
    python3 tools/fake-discord.py "$XDG_RUNTIME_DIR/discord-ipc-0" &
    $MX discord id 123456789012345678
"""
import json, os, socket, struct, sys, time

path = sys.argv[1]
if os.path.exists(path):
    sys.exit(f"{path} exists; is that the real Discord?")
server = socket.socket(socket.AF_UNIX)
server.bind(path)
server.listen()


def send(c, v):
    d = json.dumps(v).encode()
    c.sendall(struct.pack("<II", 1, len(d)) + d)


try:
    while True:
        c, _ = server.accept()
        f = c.makefile("rb")
        while len(h := f.read(8)) == 8:
            op, n = struct.unpack("<II", h)
            m = json.loads(f.read(n))
            if op == 0:
                print("hello", m, flush=True)
                send(c, {"cmd": "DISPATCH", "evt": "READY", "data": {}})
                continue
            a = m["args"]["activity"]
            if a:
                t = a["timestamps"]
                t["now at"] = f"{time.time() - t['start'] / 1000:.1f}s of {(t.get('end', 0) - t['start']) / 1000:.0f}s"
            print("show", json.dumps(a, ensure_ascii=False), flush=True)
            send(c, {"cmd": "SET_ACTIVITY", "evt": None, "nonce": m["nonce"]})
        print("bye", flush=True)
finally:
    os.unlink(path)

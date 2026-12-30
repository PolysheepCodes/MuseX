#!/usr/bin/env python3
"""Show what a Cast device is doing, without changing anything.

    tools/cast-status.py "Living room TV"

Run it before testing on a real device, to be sure nobody is using it.
"""
import json, os, socket, ssl, struct, subprocess, sys

if len(sys.argv) != 2:
    sys.exit(__doc__)
name = sys.argv[1]
root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
listing = subprocess.run([os.path.join(root, "target/release/musex"), "cast"], capture_output=True, text=True).stdout
# Lines look like: Name  (Model, address:port)
found = [l for l in listing.splitlines() if l.startswith(name + "  (")]
if len(found) != 1:
    sys.exit(f"{len(found)} devices are called exactly {name!r}")
ip, port = found[0].rsplit(", ", 1)[1].rstrip(")").split(":")
# Cast devices have self-signed certificates.
tls = ssl._create_unverified_context().wrap_socket(socket.create_connection((ip, int(port)), 5))
tls.settimeout(5)


def send(to, ns, body):
    def field(n, s):
        s = s.encode()
        assert len(s) < 128
        return bytes([n << 3 | 2, len(s)]) + s

    m = b"\x08\0" + field(2, "sender-0") + field(3, to) + field(4, "urn:x-cast:com.google.cast." + ns) + b"\x28\0" + field(6, json.dumps(body))
    tls.sendall(struct.pack(">I", len(m)) + m)


def exactly(n):
    b = b""
    while len(b) < n:
        part = tls.recv(n - len(b))
        if not part:
            sys.exit("the device closed the connection")
        b += part
    return b


def receive(kind):
    while True:
        m = exactly(struct.unpack(">I", exactly(4))[0])
        # The JSON is the last field of the message.
        text = m[m.index(b'{"') :].decode(errors="replace") if b'{"' in m else "{}"
        v = json.loads(text)
        if v.get("type") == kind:
            return v["status"]


send("receiver-0", "tp.connection", {"type": "CONNECT"})
send("receiver-0", "receiver", {"type": "GET_STATUS", "requestId": 1})
s = receive("RECEIVER_STATUS")
print("volume:", s.get("volume"))
apps = s.get("applications", [])
if not apps:
    print("idle, no app is running")
for a in apps:
    print("app:", a.get("displayName"), "|", a.get("statusText"), "| idle screen" if a.get("isIdleScreen") else "")
    if any(n["name"].endswith("cast.media") for n in a.get("namespaces", [])):
        send(a["transportId"], "tp.connection", {"type": "CONNECT"})
        send(a["transportId"], "media", {"type": "GET_STATUS", "requestId": 2})
        for m in receive("MEDIA_STATUS"):
            title = m.get("media", {}).get("metadata", {}).get("title")
            print("media:", m["playerState"], round(m.get("currentTime", 0), 1), "s |", title, "| player volume", m.get("volume"))

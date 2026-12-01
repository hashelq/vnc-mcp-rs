#!/usr/bin/env python3
"""Click in the xterm on the test display, type into it, save the proof screenshot."""
import base64, json, subprocess, sys, time

port = int(sys.argv[1]) if len(sys.argv) > 1 else 5998
p = subprocess.Popen(["../target/debug/vnc-mcp"], stdin=-1, stdout=-1, stderr=open("/tmp/vnc-mcp.log", "w"), text=True, bufsize=1)


def send(m):
    p.stdin.write(json.dumps(m) + "\n")
    p.stdin.flush()


def recv(i):
    while True:
        r = json.loads(p.stdout.readline())
        if r.get("id") == i:
            return r


def call(i, name, args=None):
    send({"jsonrpc": "2.0", "id": i, "method": "tools/call", "params": {"name": name, "arguments": args or {}}})
    return recv(i)["result"].get("content")


send({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
    "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "x", "version": "0"}}})
recv(0)
send({"jsonrpc": "2.0", "method": "notifications/initialized"})

seq = [
    ("connect", {"host": "127.0.0.1", "port": port}),
    ("mouse", {"x": 200, "y": 200, "button": "left"}),
    ("type_text", {"text": "echo typed-into-xterm-42\n"}),
    ("screenshot", {}),
    ("disconnect", {}),
]
for i, (name, args) in enumerate(seq, 2):
    time.sleep(0.3)
    out = call(i, name, args)
    for c in out:
        if c["type"] == "image":
            open("/tmp/interact.png", "wb").write(base64.b64decode(c["data"]))
            print("saved /tmp/interact.png")
        else:
            print(name, "->", c["text"])

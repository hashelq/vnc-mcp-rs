#!/usr/bin/env python3
"""Probe the remote side for real effects: does typed case survive, and does lit_mouse aim at words?

Clears the terminal first so the words it looks for are the only ones on screen.
Screenshots land in /tmp/probe-<n>.png for a human to eyeball.
"""
import base64, collections, json, re, subprocess, sys, time

port = int(sys.argv[1]) if len(sys.argv) > 1 else 5998
p = subprocess.Popen(["../target/debug/vnc-mcp"], stdin=-1, stdout=-1,
                     stderr=open("/tmp/vnc-mcp-probe.log", "w"), text=True, bufsize=1)


def send(m):
    p.stdin.write(json.dumps(m) + "\n")
    p.stdin.flush()


def recv(i):
    while True:
        r = json.loads(p.stdout.readline())
        if r.get("id") == i:
            return r


dur, calls = 0.0, []


def call(i, name, args=None):
    global dur
    t0 = time.time()
    send({"jsonrpc": "2.0", "id": i, "method": "tools/call",
          "params": {"name": name, "arguments": args or {}}})
    r = recv(i)
    dur = time.time() - t0
    calls.append((f"{name} {args or {}}"[:52], dur))
    if "error" in r:
        return "ERR " + r["error"]["message"]
    for c in r["result"]["content"]:
        if c["type"] == "image":
            open(f"/tmp/probe-{i}.png", "wb").write(base64.b64decode(c["data"]))
            return f"PNG /tmp/probe-{i}.png"
        return c["text"]


send({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
    "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "x", "version": "0"}}})
recv(0)
send({"jsonrpc": "2.0", "method": "notifications/initialized"})

i = 2
for label, name, args in [
    ("connect", "connect", {"host": "127.0.0.1", "port": port}),
    ("click to focus", "mouse", {"x": 250, "y": 250, "button": "left"}),
    ("clear", "type_text", {"text": "clear\n"}),
    ("type line A", "type_text", {"text": "echo Kicker-42 XyZ\n"}),
    ("type line B", "type_text", {"text": "echo kicker | rev\n"}),
    ("type line C", "type_text", {"text": "echo punchline | rev\n"}),
]:
    out = call(i, name, args)
    print(f"{i:>2} {label:20} {dur:5.2f}s {out}")
    i += 1

rows = json.loads(call(i, "lit_shot", {"mode": "full"}))["present"]
print(f"{'':>5} {dur:5.2f}s labels         : {rows}")
i += 1
labels = [r[0] for r in rows]
count = lambda w: sum(w.lower() in l.lower() for l in labels)
# `echo kicker | rev` prints letters that were never typed, so they are one of a kind
checks = {
    "digits survived": any("42" in l for l in labels),
    "case survived": any(re.search(r"[A-Z][a-z]", l) and re.search(r"[A-Z][a-zA-Z]*[a-z]", l) for l in labels),
    "rekcik unique": count("rekcik") == 1,
    "enilhcnup unique": count("enilhcnup") == 1,
}
print(f"{'':>5} checks            : {checks}")

if all(checks.values()):
    for label, name, args in [
        ("down on rekcik", "lit_mouse", {"label_pattern": "rekcik", "button": "left", "action": "down"}),
        ("move to enilhcnup", "lit_mouse", {"label_pattern": "enilhcnup", "action": "move"}),
        ("up on enilhcnup", "lit_mouse", {"label_pattern": "enilhcnup", "button": "left", "action": "up"}),
        ("drag screenshot", "screenshot", {}),
        ("wheel_down rekcik", "lit_mouse", {"label_pattern": "rekcik", "button": "wheel_down"}),
        ("disconnect", "disconnect", {}),
    ]:
        out = call(i, name, args)
        print(f"{i:>2} {label:20} {dur:5.2f}s {out}")
        i += 1
else:
    print("skip gestures: screen is not in the expected shape")
    out = call(i, "disconnect")
    print(f"{i:>2} {'disconnect':20} {dur:5.2f}s {out}")
    i += 1

print(f"{'':>5} slowest calls      : {sorted(calls, key=lambda c: -c[1])[:3]}")

#!/usr/bin/env python3
"""Drive the MCP server over stdio against a local VNC server. usage: smoke.py [port]"""
import base64, json, subprocess, sys, time

port = int(sys.argv[1]) if len(sys.argv) > 1 else 5998
BIN = "../target/debug/vnc-mcp"
p = subprocess.Popen(BIN.split(), stdin=-1, stdout=-1, stderr=open("/tmp/vnc-mcp.log", "w"), text=True, bufsize=1)


def send(m):
    p.stdin.write(json.dumps(m) + "\n")
    p.stdin.flush()


def recv():
    while True:
        line = p.stdout.readline()
        if not line:
            sys.exit("server died; see /tmp/vnc-mcp.log")
        m = json.loads(line)
        if "id" in m:
            return m


def rpc(i, method, params=None):
    send({"jsonrpc": "2.0", "id": i, "method": method, "params": params or {}})
    r = recv()
    if "error" in r:
        return {"ERR": r["error"]["message"]}
    return r["result"]


def call(i, name, args=None):
    r = rpc(i, "tools/call", {"name": name, "arguments": args or {}})
    if "ERR" in r:
        return r
    out = []
    for c in r["content"]:
        if c["type"] == "text":
            out.append(c["text"])
        elif c["type"] == "image":
            png = base64.b64decode(c["data"])
            w = int.from_bytes(png[16:20], "big")
            h = int.from_bytes(png[20:24], "big")
            path = f"/tmp/shot-{i}.png"
            open(path, "wb").write(png)
            out.append(f"image {w}x{h} {len(png)}B -> {path}")
    return {"text": " | ".join(out), "isError": r.get("isError", False)}


send({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
    "protocolVersion": "2025-06-18", "capabilities": {},
    "clientInfo": {"name": "smoke", "version": "0"}}})
init = recv()
assert init["result"]["serverInfo"]["name"], init
print("server:", init["result"]["serverInfo"], "| tools only:",
      sorted(init["result"]["capabilities"]))
send({"jsonrpc": "2.0", "method": "notifications/initialized"})

tools = rpc(1, "tools/list")["tools"]
print("tools:", [t["name"] for t in tools])
missing = [t["name"] for t in tools if not t.get("description") or "inputSchema" not in t]
print("tools missing schema/description:", missing)

i = 2
checks = [
    ("status before connect", "status", {}),
    ("connect", "connect", {"host": "127.0.0.1", "port": port}),
    ("connect twice", "connect", {"host": "127.0.0.1", "port": port}),
    ("status", "status", {}),
    ("screenshot", "screenshot", {}),
    ("screenshot incremental", "screenshot", {"incremental": True}),
    ("mouse move", "mouse", {"x": 300, "y": 200, "action": "move"}),
    ("mouse click without button", "mouse", {"x": 10, "y": 10, "action": "click"}),
    ("mouse click", "mouse", {"x": 120, "y": 60, "button": "left"}),
    ("key empty", "key", {"keys": []}),
    ("key shift+c chord", "key", {"keys": [65504, 99]}),
    ("type_text", "type_text", {"text": "Hello VNC 123!"}),
    ("type_text unicode", "type_text", {"text": "ok\u2014no"}),
    ("clipboard", "clipboard", {"text": "copied"}),
    ("scroll", "mouse", {"x": 400, "y": 300, "button": "wheel_down"}),
    ("key chord ctrl+c", "key", {"keys": [0xFFE3, 0x63]}),
    ("screenshot after input", "screenshot", {}),
    ("mouse hold+release", "mouse", {"x": 5, "y": 5, "button": "right", "action": "down"}),
    ("status held", "status", {}),
    ("mouse up", "mouse", {"x": 5, "y": 5, "button": "right", "action": "up"}),
    ("disconnect", "disconnect", {}),
    ("screenshot after disconnect", "screenshot", {}),
    ("reconnect", "connect", {"host": "127.0.0.1", "port": port}),
    ("screenshot new session", "screenshot", {}),
    ("disconnect 2", "disconnect", {}),
    ("bad host", "connect", {"host": "127.0.0.1", "port": 1}),
    ("connect after bad host", "connect", {"host": "127.0.0.1", "port": port}),
    ("status after recovery", "status", {}),
    ("disconnect 3", "disconnect", {}),
]
for label, name, args in checks:
    t0 = time.time()
    r = call(i, name, args)
    print(f"{i:>2} {label:32} {time.time()-t0:5.2f}s {r}")
    i += 1

p.stdin.close()
p.wait(timeout=5)

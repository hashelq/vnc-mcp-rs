#!/usr/bin/env python3
"""lit tools: text reading, deltas, clicking a label, and hiding the tools when lit is absent."""
import base64, json, os, re, subprocess, sys

port = int(sys.argv[1]) if len(sys.argv) > 1 else 5998
BIN = "../target/debug/vnc-mcp"


def spawn(env=None):
    e = dict(os.environ, **(env or {}))
    return subprocess.Popen([BIN], stdin=-1, stdout=-1, stderr=open("/tmp/vnc-mcp-lit.log", "w"), text=True, bufsize=1, env=e)


def connect(p):
    p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "x", "version": "0"}}}) + "\n")
    p.stdin.flush()
    while "serverInfo" not in (line := p.stdout.readline()):
        pass
    return json.loads(line)["result"]


def call(p, i, name, args=None):
    p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": i, "method": "tools/call",
                              "params": {"name": name, "arguments": args or {}}}) + "\n")
    p.stdin.flush()
    while True:
        r = json.loads(p.stdout.readline())
        if r.get("id") == i:
            if "error" in r:
                return "ERR " + r["error"]["message"]
            out = []
            for c in r["result"]["content"]:
                if c["type"] == "image":
                    open("/tmp/lit-shot.png", "wb").write(base64.b64decode(c["data"]))
                    out.append("PNG -> /tmp/lit-shot.png")
                else:
                    out.append(c["text"])
            return "\n     ".join(out)


def tools(p, i=1):
    p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": i, "method": "tools/list", "params": {}}) + "\n")
    p.stdin.flush()
    while True:
        r = json.loads(p.stdout.readline())
        if r.get("id") == i:
            return sorted(t["name"] for t in r["result"]["tools"])


print("== lit present ==")
p = spawn()
connect(p)
p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
print("tools:", tools(p))
i = 2
for label, name, args in [
    ("lit_shot without session", "lit_shot", {}),
    ("connect", "connect", {"host": "127.0.0.1", "port": port}),
    ("lit_mouse before any scan", "lit_mouse", {"label_pattern": "anything"}),
    ("lit_shot first (full of labels)", "lit_shot", {}),
    ("lit_shot mode=full", "lit_shot", {"mode": "full", "incremental": True}),
    ("lit_shot delta, unchanged", "lit_shot", {"incremental": True}),
    ("click into the window", "mouse", {"x": 250, "y": 250, "button": "left"}),
    ("type a new line", "type_text", {"text": "LITDELTA-777\n"}),
    ("lit_shot delta, after typing", "lit_shot", {"incremental": True}),
    ("lit_mouse ambiguous", "lit_mouse", {"label_pattern": "e"}),
    ("lit_mouse no match", "lit_mouse", {"label_pattern": "zzzz"}),
    ("disconnect", "disconnect", {}),
]:
    print(f"{label:34} {call(p, i, name, args)}")
    i += 1

print("\n== lit_mouse aims at the word, not the line ==")
for label, name, args in [
    ("connect again", "connect", {"host": "127.0.0.1", "port": port}),
    ("click to focus", "mouse", {"x": 250, "y": 250, "button": "left"}),
    ("clear the screen", "type_text", {"text": "clear\n"}),
    ("type a unique word", "type_text", {"text": "litclicktarget"}),
]:
    print(f"{label:34} {call(p, i, name, args)}")
    i += 1
# full capture: `incremental` is allowed to answer with the last known frame
rows = json.loads(call(p, i, "lit_shot", {"mode": "full"}))["present"]
i += 1
part, word = "click", "litclicktarget"
found = [r for r in rows if word in r[0]]
uniq = [r for r in rows if part in r[0].lower()]
print(f"{'labels':34} {rows}")
print(f"{'labels with the word / part':34} {len(found)} / {len(uniq)}")
if len(uniq) == 1:
    text, x, w = uniq[0][0], uniq[0][1], uniq[0][3]
    per = w / len(text)
    want = x + (text.lower().find(part) + len(part) / 2) * per
    hit = call(p, i, "lit_mouse", {"label_pattern": part})
    i += 1
    print(f"{'lit_mouse ' + part:34} {hit}")
    got = float(re.search(r"\((-?\d+),", hit).group(1))
    print(f"{'expected x / got x':34} want {want:.0f} (line x={x} w={w} per_char={per:.1f}) got {got:.0f}")
    print(f"{'assert within 3px':34} {'ok' if abs(got - want) <= 3 else 'FAILED'}")
    for label, name, args in [
        ("screenshot: cursor on word", "screenshot", {}),
        ("abandon the line", "key", {"keys": [0xFFE3, 0x63]}),
        ("disconnect", "disconnect", {}),
    ]:
        print(f"{label:34} {call(p, i, name, args)}")
        i += 1
else:
    print("skip: the test word was not uniquely on screen")
    call(p, i, "disconnect")
p.terminate()

print("\n== lit hidden from PATH ==")
q = spawn({"PATH": "/nonexistent"})
info = connect(q)
q.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
visible = tools(q)
print("tools:", visible)
print("call lit_shot anyway:", call(q, 9, "lit_shot", {}))
q.terminate()

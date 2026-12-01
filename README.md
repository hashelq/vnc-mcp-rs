# vnc-mcp

MCP server that drives a remote desktop over VNC. One stdio binary, one session at a time.
Built on [vnc-rs](https://docs.rs/vnc-rs) (protocol) + [rmcp](https://github.com/modelcontextprotocol/rust-sdk) (MCP).

## Tools

| tool | what it does |
| --- | --- |
| `connect` | `{host, port=5900, password=""}` — opens the session, fails if one is already open |
| `lit_shot` | `{mode=delta/full, incremental=false}` — read the screen as **text**: `{"present":[["text",x,y,w,h,confidence],...],"removed":[...]}` |
| `lit_mouse` | `{label_pattern, button=left, action=click}` — act on a label from `lit_shot`, aimed at the middle of the matched word |
| `screenshot` | `{incremental=false}` — PNG of the desktop as image content |
| `mouse` | `{x, y, button=left/middle/right/wheel_up/wheel_down, action=click/down/up/move}` |
| `key` | `{keys: [keysyms…], action=tap/down/up}` — chords, modifiers first, e.g. `[0xffe3, 0x63]` = Ctrl+C |
| `type_text` | `{text}` — ASCII text, either case, `\n` and `\t` work |
| `clipboard` | `{text}` — pushes text to the remote clipboard (Latin-1), paste with Ctrl+V |
| `status` | host, image size, update counter, held mouse buttons |
| `disconnect` | closes the session |

`lit_shot` / `lit_mouse` only exist when the [`lit`](https://github.com/run-llama/liteparse) CLI is on `PATH`
(checkable with `lit --version`); the server probes it at startup and hides both tools otherwise, so
nothing dangles. They are the cheap way to work: one scan is ~1.4 s and costs text instead of a
screenshot, and the labels it returns are directly clickable, so a model can loop
`lit_shot → lit_mouse → lit_shot` without ever handling pixels.

## How it works

* The server keeps its own RGBA framebuffer (ZRLE/TRLE/CopyRect/Raw), fed by a background pump task.
* `screenshot` / `lit_shot` ask the server for a full (or incremental) update and answer once the
  pixels stop changing, so what you get is a settled frame, not a half-drawn one.
* `lit_shot` writes that frame to a temp PNG, runs `lit parse --format json`, and rescales the
  reported text boxes from `lit`'s page units into desktop pixels. `delta` compares label identity
  (text plus a position quantised to 8 px) against the previous scan of this session.
* `lit_mouse` narrows a whole-line label down to the matched span (proportional character advance)
  before clicking, so a click on a word inside a line lands on the word.
* If the connection drops, the pump drops the session and the tools go back to
  "no VNC session; call connect first".

## Build

```sh
cargo build --release      # -> target/release/vnc-mcp, ~1.8 MB
```

## Run

```json
{ "mcpServers": { "vnc": { "command": "/path/to/target/release/vnc-mcp" } } }
```

## Test

Any VNC server works; `Xvnc` (TigerVNC) runs headless:

```sh
Xvnc :98 -geometry 800x600 -depth 24 -SecurityTypes None   # listens on tcp/5998
DISPLAY=:98 xterm &                                       # a real window to point at
cd test && python3 smoke.py 5998 && python3 lit.py 5998 && python3 probe.py 5998
```

4.6 s + 6.9 s + 3 s. They cover, in order:

* `smoke.py` — every tool, every button and action, protocol handshake and schemas, no-session
  errors, connect-twice, held-button tracking, disconnect, reconnect, unreachable host.
* `lit.py` — lit tools listed when `lit` is on `PATH` and hidden when it is not (and then
  "tool not found"), delta vs full, ambiguous/unmatched patterns, and that a `lit_mouse` click
  lands on the word: it recomputes the expected x from the scanned line and asserts ±3 px.
* `probe.py` — real remote effects: cleared terminal, types `Kicker-42 XyZ` and checks OCR sees the
  digits and the case, then presses on one unique word, moves, releases, and leaves a screenshot.
* `interact.py` — the 30-second demo: click into the xterm, type `echo typed-into-xterm-42` and
  Enter, screenshot, and you will see the command run.

Screenshots land in `/tmp/{shot,lit-shot,probe}-*.png` and can be opened to eyeball aim and typing.

## Limits

* One session per process (invariant: never two connections pumping the same desktop).
* Typing is ASCII, sent as the keysym of the character itself (`Q`, not Shift+`q` — the latter is
  ignored by keysym-mapping servers). Anything else is refused with a pointer to `key`/`clipboard`.
* OCR is noisy: the same prompt line may read as `custom-mcp` once and `custom-ncp` the next, which
  shows up in a delta as one removal plus one addition. Deltas are for "something changed here",
  not for exact diffs. Confidence is reported per label; below ~0.8 treat it as suspect.
* `lit_shot` needs `lit`, and a first `lit` run needs its OCR model (`lit models pull ocria-nano`).
* Tight/JPEG is not negotiated, so every encoding arrives as decodable pixels.
* Press → move → release is sent as real pointer events, but whether the remote app turns that into
  a drag (text selection, slider) is the app's call: on the Xvnc test desktop, aiming was exact —
  the cursor landed on the middle character of the target word — while xterm did not extend a
  selection. Right-click, wheel and click are unaffected.

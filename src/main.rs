use {
    base64::{Engine as _, engine::general_purpose::STANDARD as B64},
    rmcp::{
        ErrorData as McpError, ServerHandler,
        handler::server::{router::tool::ToolRouter, wrapper::Parameters},
        model::{CallToolResult, ContentBlock},
        tool, tool_handler, tool_router,
    },
    schemars::JsonSchema,
    serde::Deserialize,
    std::{
        collections::HashSet,
        sync::{
            Arc, Mutex,
            atomic::{AtomicU8, Ordering::SeqCst},
        },
    },
    tokio::{net::TcpStream, time::Duration},
    vnc::{PixelFormat, Rect, VncClient, VncConnector, VncEncoding, VncEvent, X11Event},
};

type Res = Result<CallToolResult, McpError>;
type Err = McpError;

#[derive(Default)]
struct Frame {
    w: u16,
    h: u16,
    px: Vec<u8>,
    seq: u64,
}

impl Frame {
    fn resize(&mut self, w: u16, h: u16) {
        if (w, h) != (self.w, self.h) {
            self.w = w;
            self.h = h;
            self.px = vec![0; w as usize * h as usize * 4];
        }
    }

    fn span(&self, off: usize, len: usize) -> Option<(usize, usize)> {
        (off < self.px.len() && off + len <= self.px.len()).then_some((off, off + len))
    }

    fn blend(&mut self, r: Rect, d: &[u8]) {
        let (w, h) = (self.w as usize, self.h as usize);
        if r.x as usize >= w || self.px.len() < w * h * 4 {
            return;
        }
        let n = (w - r.x as usize).min(r.width as usize) * 4;
        for y in 0..r.height as usize {
            let (ss, dy) = (y * r.width as usize * 4, r.y as usize + y);
            if ss + n > d.len() || dy >= h {
                break;
            }
            if let Some((ds, de)) = self.span(dy * w * 4 + r.x as usize * 4, n) {
                self.px[ds..de].copy_from_slice(&d[ss..ss + n]);
            }
        }
        self.seq += 1;
    }

    fn copy(&mut self, dst: Rect, src: Rect) {
        let (w, h) = (self.w as usize, self.h as usize);
        if self.px.len() < w * h * 4 {
            return;
        }
        let sn = (w - src.x as usize).min(src.width as usize) * 4;
        let mut tmp = Vec::new();
        for y in 0..src.height as usize {
            if src.x as usize >= w || src.y as usize + y >= h {
                break;
            }
            if let Some((s, e)) = self.span((src.y as usize + y) * w * 4 + src.x as usize * 4, sn)
            {
                tmp.extend_from_slice(&self.px[s..e]);
            }
        }
        let dn = (w - dst.x as usize).min(dst.width as usize) * 4;
        for (i, y) in (0..dst.height as usize).enumerate() {
            if dst.x as usize >= w || dst.y as usize + y >= h || (i + 1) * dn > tmp.len() {
                break;
            }
            if let Some((s, e)) = self.span((dst.y as usize + y) * w * 4 + dst.x as usize * 4, dn)
            {
                self.px[s..e].copy_from_slice(&tmp[i * dn..(i + 1) * dn]);
            }
        }
        self.seq += 1;
    }
}

fn png(w: u16, h: u16, px: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    if let Ok(mut w) = enc.write_header() {
        let _ = w.write_image_data(px);
    }
    out
}

/// One piece of on-screen text: label, box in desktop pixels, OCR confidence.
#[derive(Clone)]
struct Label {
    t: String,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    c: f64,
}

impl Label {
    fn cx(&self) -> u32 {
        self.x + self.w / 2
    }

    fn cy(&self) -> u32 {
        self.y + self.h / 2
    }

    fn key(&self) -> (String, u32, u32) {
        (self.t.to_lowercase(), self.cx() / 8, self.cy() / 8)
    }

    /// Box of `needle` inside this label, estimated from the average character advance,
    /// so a click on a word inside a long line lands on the word.
    fn span(&self, needle: &str) -> Label {
        let hay = self.t.to_lowercase();
        let Some(off) = hay.find(&needle.to_lowercase()) else {
            return self.clone();
        };
        let per = self.w as f64 / self.t.chars().count().max(1) as f64;
        let before = hay[..off].chars().count() as f64;
        Label {
            t: needle.to_owned(),
            x: self.x + (before * per) as u32,
            w: (needle.chars().count() as f64 * per) as u32,
            c: self.c,
            ..self.clone()
        }
    }

    fn row(&self) -> rmcp::serde_json::Value {
        let c = (self.c * 100.0).round() / 100.0;
        rmcp::serde_json::json!([self.t, self.x, self.y, self.w, self.h, c])
    }
}

/// `lit parse --format json` text items, scaled from page units to desktop pixels.
fn labels(raw: &str, w: u16, h: u16) -> Vec<Label> {
    let doc: rmcp::serde_json::Value = match rmcp::serde_json::from_str(raw) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let page = &doc["pages"][0];
    let (pw, ph) = (
        page["width"].as_f64().unwrap_or_default(),
        page["height"].as_f64().unwrap_or_default(),
    );
    if pw <= 0.0 || ph <= 0.0 {
        return Vec::new();
    }
    let (sx, sy) = (f64::from(w) / pw, f64::from(h) / ph);
    let mut seen = HashSet::new();
    page["text_items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|i| {
                    let t = i["text"].as_str()?.trim();
                    if t.is_empty() {
                        return None;
                    }
                    let l = Label {
                        t: t.to_owned(),
                        x: (i["x"].as_f64()? * sx) as u32,
                        y: (i["y"].as_f64()? * sy) as u32,
                        w: (i["width"].as_f64()? * sx) as u32,
                        h: (i["height"].as_f64()? * sy) as u32,
                        c: i["confidence"].as_f64().unwrap_or_default(),
                    };
                    seen.insert(l.key()).then_some(l)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn diff(prev: &[Label], now: &[Label]) -> (Vec<rmcp::serde_json::Value>, Vec<rmcp::serde_json::Value>) {
    let at: HashSet<_> = prev.iter().map(Label::key).collect();
    let bt: HashSet<_> = now.iter().map(Label::key).collect();
    (
        now.iter().filter(|l| !at.contains(&l.key())).map(Label::row).collect(),
        prev.iter().filter(|l| !bt.contains(&l.key())).map(Label::row).collect(),
    )
}

#[derive(Clone)]
struct Live {
    host: Arc<str>,
    client: VncClient,
    frame: Arc<Mutex<Frame>>,
    held: Arc<AtomicU8>,
    scan: Arc<Mutex<Vec<Label>>>,
}

impl Live {
    async fn ptr(&self, x: u16, y: u16, mask: u8) -> Result<(), Err> {
        self.client
            .input(X11Event::PointerEvent((x, y, mask).into()))
            .await
            .map_err(die)
    }

    async fn key(&self, keysym: u32, down: bool) -> Result<(), Err> {
        self.client
            .input(X11Event::KeyEvent((keysym, down).into()))
            .await
            .map_err(die)
    }
}

#[derive(Default)]
struct State {
    epoch: u64,
    live: Option<Live>,
}

#[derive(Default)]
struct Vnc {
    state: Arc<Mutex<State>>,
    router: ToolRouter<Vnc>,
}

impl Vnc {
    /// `lit` on PATH decides whether the text-reading tools are offered at all.
    async fn new() -> Self {
        let found = tokio::process::Command::new("lit")
            .arg("--version")
            .output()
            .await
            .map(|o| o.status.success())
            .unwrap_or(false);
        let mut router = Self::tool_router();
        if !found {
            router.disable_route("lit_shot");
            router.disable_route("lit_mouse");
        }
        Self {
            state: Arc::default(),
            router,
        }
    }
}

fn die(e: impl std::fmt::Display) -> McpError {
    McpError::internal_error(format!("{e}"), None)
}

fn say(s: impl Into<String>) -> Res {
    Ok(CallToolResult::success(vec![ContentBlock::text(s.into())]))
}

fn show(png: Vec<u8>) -> Res {
    Ok(CallToolResult::success(vec![ContentBlock::image(
        B64.encode(png),
        "image/png",
    )]))
}

/// The keysym of the character itself: RFB wants `Q`, not Shift + `q`.
fn keysym(c: char) -> Option<u32> {
    Some(match c {
        '\n' | '\r' => 0xff0d,
        '\t' => 0xff09,
        c if c.is_ascii_graphic() || c == ' ' => c as u32,
        _ => return None,
    })
}

#[derive(Deserialize, JsonSchema)]
struct Connect {
    #[schemars(description = "host or IP of the VNC server")]
    host: String,
    #[serde(default)]
    #[schemars(description = "TCP port, default 5900; display :N is 5900 + N")]
    port: u16,
    #[serde(default)]
    #[schemars(description = "VNC password, empty when the server needs none")]
    password: String,
}

#[derive(Deserialize, JsonSchema)]
struct Shot {
    #[serde(default)]
    #[schemars(description = "reuse the current image and only wait for new pixels: much cheaper, may be stale")]
    incremental: bool,
}

#[derive(Debug, Deserialize, JsonSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Button {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
}

impl Button {
    fn bits(&self) -> (&'static str, u8) {
        match self {
            Button::Left => ("left", 1),
            Button::Middle => ("middle", 2),
            Button::Right => ("right", 4),
            Button::WheelUp => ("wheel_up", 8),
            Button::WheelDown => ("wheel_down", 16),
        }
    }
}

#[derive(Debug, Default, Deserialize, JsonSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Action {
    Down,
    Up,
    Move,
    #[default]
    Click,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum KeyAction {
    Down,
    Up,
    #[default]
    Tap,
}

#[derive(Deserialize, JsonSchema)]
struct Mouse {
    x: u16,
    y: u16,
    #[serde(default)]
    button: Option<Button>,
    #[serde(default)]
    action: Action,
}

#[derive(Deserialize, JsonSchema)]
struct Key {
    #[schemars(description = "one or more X11 keysyms, modifiers first; e.g. [0xffe3, 0x63] = Ctrl+C")]
    keys: Vec<u32>,
    #[serde(default)]
    action: KeyAction,
}

#[derive(Deserialize, JsonSchema)]
struct Text {
    text: String,
}

#[derive(Deserialize, JsonSchema)]
struct LitMouse {
    #[schemars(description = "text as reported by lit_shot; case-insensitive substring, an exact match wins")]
    label_pattern: String,
    #[serde(default)]
    button: Option<Button>,
    #[serde(default)]
    action: Action,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Mode {
    #[default]
    Delta,
    Full,
}

#[derive(Deserialize, JsonSchema)]
struct Lit {
    #[serde(default)]
    #[schemars(description = "delta = only what appeared/disappeared since the previous call, full = every label now on screen")]
    mode: Mode,
    #[serde(default)]
    #[schemars(description = "reuse the current image and only wait for new pixels")]
    incremental: bool,
}

impl Vnc {
    fn live(&self) -> Result<Live, McpError> {
        self.state
            .lock()
            .unwrap()
            .live
            .clone()
            .ok_or_else(|| McpError::invalid_request("no VNC session; call connect first", None))
    }

    async fn tap(&self, l: &Live, keysym: u32) -> Result<(), Err> {
        for down in [true, false] {
            l.key(keysym, down).await?;
            tokio::time::sleep(Duration::from_millis(12)).await;
        }
        Ok(())
    }

    /// One pointer gesture at x,y, in words shared by `mouse` and `lit_mouse`.
    async fn act(
        &self,
        l: &Live,
        x: u16,
        y: u16,
        button: Option<Button>,
        action: Action,
    ) -> Result<String, Err> {
        let held = l.held.load(SeqCst);
        let (name, bit) = match &button {
            Some(b) => b.bits(),
            None if action != Action::Move => {
                return Err(McpError::invalid_request(
                    "button is required for this action",
                    None,
                ))
            }
            None => ("none", 0),
        };
        match action {
            Action::Move => l.ptr(x, y, held).await?,
            Action::Down => {
                l.held.store(held | bit, SeqCst);
                l.ptr(x, y, held | bit).await?
            }
            Action::Up => {
                // move while still held, then let go: apps only see a drag this way
                l.ptr(x, y, held).await?;
                l.ptr(x, y, held & !bit).await?;
                l.held.store(held & !bit, SeqCst);
            }
            Action::Click => {
                l.ptr(x, y, held | bit).await?;
                tokio::time::sleep(Duration::from_millis(40)).await;
                l.ptr(x, y, held).await?
            }
        }
        Ok(match action {
            Action::Move => "move to".to_owned(),
            _ => format!("{} {} at", format!("{action:?}").to_lowercase(), name),
        })
    }

    /// Ask the server for pixels and hand back a settled frame.
    async fn grab(&self, l: &Live, full: bool) -> Result<(u16, u16, Vec<u8>), String> {
        let want = if full {
            X11Event::FullRefresh
        } else {
            X11Event::Refresh
        };
        let mut prev = l.frame.lock().unwrap().seq;
        l.client.input(want).await.map_err(|e| format!("{e}"))?;
        let (t0, budget) = (
            std::time::Instant::now(),
            Duration::from_secs(if full { 20 } else { 3 }),
        );
        loop {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let f = l.frame.lock().unwrap();
            let done = t0.elapsed() > budget;
            if f.seq > 0 && (f.seq == prev || done) {
                return Ok((f.w, f.h, f.px.clone()));
            }
            if f.seq == 0 && done {
                return Err("no frame received from the server yet".to_owned());
            }
            prev = f.seq;
        }
    }

    /// Run `lit` over the frame and return the labels it reads, in desktop pixels.
    async fn read(&self, w: u16, h: u16, px: &[u8]) -> Result<Vec<Label>, Err> {
        let path = std::env::temp_dir().join(format!("vnc-mcp-{}.png", std::process::id()));
        tokio::fs::write(&path, png(w, h, px))
            .await
            .map_err(|e| die(format!("cannot write {}: {e}", path.display())))?;
        let run = tokio::process::Command::new("lit")
            .arg("parse")
            .arg(&path)
            .args(["--format", "json", "-q"])
            .output();
        let out = tokio::time::timeout(Duration::from_secs(120), run)
            .await
            .map_err(|_| die("lit parse timed out"))?
            .map_err(|e| die(format!("cannot run lit: {e}")))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(die(format!(
                "lit parse failed: {}",
                err.trim().lines().last().unwrap_or("no stderr")
            )));
        }
        Ok(labels(&String::from_utf8_lossy(&out.stdout), w, h))
    }
}

#[tool_router]
impl Vnc {
    #[tool(description = "Connect to a VNC server and open a session; fails if one is already open.")]
    async fn connect(
        &self,
        Parameters(Connect {
            host,
            port,
            password,
        }): Parameters<Connect>,
    ) -> Res {
        if let Some(open) = self.state.lock().unwrap().live.as_ref() {
            return say(format!(
                "session already open to {}; call disconnect first",
                open.host
            ));
        }
        let addr = format!("{host}:{}", if port == 0 { 5900 } else { port });
        let tcp = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(&addr))
            .await
            .map_err(|_| die(format!("TCP connect to {addr} timed out")))?
            .map_err(|e| die(format!("cannot reach {addr}: {e}")))?;
        let handshake = VncConnector::new(tcp)
            .set_auth_method(async move { Ok(password) })
            .set_pixel_format(PixelFormat::rgba())
            .add_encoding(VncEncoding::Zrle)
            .add_encoding(VncEncoding::Trle)
            .add_encoding(VncEncoding::CopyRect)
            .add_encoding(VncEncoding::Raw)
            .allow_shared(true)
            .build()
            .map_err(die)?
            .try_start();
        let state = tokio::time::timeout(Duration::from_secs(15), handshake)
            .await
            .map_err(|_| die("VNC handshake timed out"))?
            .map_err(die)?;
        let client = state.finish().map_err(die)?;
        let name = client.server_name().to_owned();

        let mut st = self.state.lock().unwrap();
        if let Some(open) = &st.live {
            return say(format!(
                "session already open to {}; call disconnect first",
                open.host
            ));
        }
        st.epoch += 1;
        let live = Live {
            host: addr.clone().into(),
            client: client.clone(),
            frame: Arc::default(),
            held: Arc::default(),
            scan: Arc::default(),
        };
        st.live = Some(live.clone());
        let (epoch, state) = (st.epoch, self.state.clone());
        drop(st);

        let frame = live.frame.clone();
        tokio::spawn(async move {
            loop {
                match client.poll_event().await {
                    Ok(Some(e)) => paint(&mut *frame.lock().unwrap(), e),
                    Ok(None) => tokio::time::sleep(Duration::from_millis(10)).await,
                    Err(_) => break,
                }
            }
            let mut st = state.lock().unwrap();
            if st.epoch == epoch {
                st.live = None;
            }
        });
        say(format!("connected to {addr} ({name})"))
    }

    #[tool(description = "Close the VNC session.")]
    async fn disconnect(&self) -> Res {
        let live = self.live()?;
        let _ = live.client.close().await;
        self.state.lock().unwrap().live = None;
        say("disconnected")
    }

    #[tool(description = "Report the session: host, image size, update counter, held mouse buttons.")]
    async fn status(&self) -> Res {
        let l = self.live()?;
        let f = l.frame.lock().unwrap();
        say(format!(
            "{host} {w}x{h}, {seq} updates, held buttons {held:#06b}",
            host = l.host,
            w = f.w,
            h = f.h,
            seq = f.seq,
            held = l.held.load(SeqCst)
        ))
    }

    #[tool(description = "Capture the remote screen as a PNG image. If `lit_shot` is in the tool list, prefer it for reading what is on screen: it costs a fraction of an image and gives label positions.")]
    async fn screenshot(&self, Parameters(Shot { incremental }): Parameters<Shot>) -> Res {
        let l = self.live()?;
        match self.grab(&l, !incremental).await {
            Ok((w, h, px)) => show(png(w, h, &px)),
            Err(e) => say(e),
        }
    }

    #[tool(description = "Look at the desktop as text instead of pixels: runs `lit` OCR on the current frame. Prefer this over `screenshot` whenever you only need to know what is on screen - it is far cheaper, and `lit_mouse` acts on the labels it returns. The answer is one JSON object: {\"present\":[[..],..],\"removed\":[[..],..]} (mode=delta, the default) or {\"present\":[[..],..]} (mode=full), and every [..] entry is exactly [\"text\",x,y,w,h,confidence] - text as read, top-left corner x,y, width w, height h, all in desktop pixels (the same pixel space `mouse` uses), and OCR confidence 0.0-1.0 (beware below 0.8). delta reports only what appeared and what disappeared since the previous call, so the first call lists everything; full always lists every label. Reach for `screenshot` when colours, pictures or exact layout matter.")]
    async fn lit_shot(&self, Parameters(Lit { mode, incremental }): Parameters<Lit>) -> Res {
        let l = self.live()?;
        let (w, h, px) = self.grab(&l, !incremental).await.map_err(die)?;
        let now = self.read(w, h, &px).await?;
        let before = std::mem::replace(&mut *l.scan.lock().unwrap(), now.clone());
        let json = match mode {
            Mode::Full => rmcp::serde_json::json!({ "present": now.iter().map(Label::row).collect::<Vec<_>>() }),
            Mode::Delta => {
                let (present, removed) = diff(&before, &now);
                rmcp::serde_json::json!({ "present": present, "removed": removed })
            }
        };
        say(format!("{json}"))
    }

    #[tool(description = "Act on an on-screen text label that `lit_shot` read, aiming at the middle of the matched word - prefer it over `mouse` whenever you know what you want to hit, since you never guess coordinates. Same button/action vocabulary as `mouse` (left/middle/right/wheel_up/wheel_down; click, down, up, move), defaulting to a left click: right-click opens context menus, wheel buttons scroll at that label, and down / move / up across labels presses, drags and releases there. Ambiguous patterns are reported with their candidates and nothing is clicked.")]
    async fn lit_mouse(
        &self,
        Parameters(LitMouse {
            label_pattern,
            button,
            action,
        }): Parameters<LitMouse>,
    ) -> Res {
        let l = self.live()?;
        let scan = l.scan.lock().unwrap().clone();
        if scan.is_empty() {
            return say("nothing scanned yet; call lit_shot first");
        }
        // the label is the hard part, so left is a safe default; `mouse` stays explicit
        let button = button.or((action != Action::Move).then(|| Button::Left));
        let want = label_pattern.to_lowercase();
        let all: Vec<Label> = scan
            .iter()
            .filter(|i| i.t.to_lowercase().contains(&want))
            .map(|i| i.span(&label_pattern))
            .collect();
        let exact: Vec<Label> = scan
            .iter()
            .filter(|i| i.t.eq_ignore_ascii_case(&label_pattern))
            .map(|i| i.span(&label_pattern))
            .collect();
        let hits = if exact.len() == 1 { &exact } else { &all };
        match hits.len() {
            0 => say(format!("no label contains {label_pattern:?}; call lit_shot again")),
            1 => {
                let t = &hits[0];
                let (x, y) = (t.cx() as u16, t.cy() as u16);
                let what = self.act(&l, x, y, button, action).await?;
                say(format!("{what} {label_pattern:?} ({x},{y}) confidence {:.2}", t.c))
            }
            n => {
                let list = hits
                    .iter()
                    .map(|i| format!("{:?} @ {},{}", i.t, i.cx(), i.cy()))
                    .collect::<Vec<_>>()
                    .join(", ");
                say(format!("{n} labels match {label_pattern:?}: {list}; narrow it down"))
            }
        }
    }

    #[tool(description = "Point at x,y: move the cursor, or hold/release/click a button. wheel_up or wheel_down with click scrolls one notch. If you know the text you want to hit, `lit_mouse` is easier when it is in the tool list.")]
    async fn mouse(
        &self,
        Parameters(Mouse {
            x,
            y,
            button,
            action,
        }): Parameters<Mouse>,
    ) -> Res {
        let l = self.live()?;
        let what = self.act(&l, x, y, button, action).await?;
        say(format!("{what} {x},{y}"))
    }

    #[tool(description = "Press a keysym chord (modifiers first) as tap (default), down or up. Keysyms: BackSpace ff08, Tab ff09, Return ff0d, Escape ff1b, Delete ffff, space 20, arrows ff51-ff54, Home ff50, End ff57, PgUp ff55, PgDn ff56, F1-F12 ffbe-ffc9, Ctrl ffe3, Shift ffe1, Alt ffe9, Super ffeb.")]
    async fn key(&self, Parameters(Key { keys, action }): Parameters<Key>) -> Res {
        let l = self.live()?;
        if keys.is_empty() {
            return say("keys must not be empty");
        }
        let taps: Vec<(u32, bool)> = match action {
            KeyAction::Down => keys.iter().map(|k| (*k, true)).collect(),
            KeyAction::Up => keys.iter().rev().map(|k| (*k, false)).collect(),
            KeyAction::Tap => keys
                .iter()
                .map(|k| (*k, true))
                .chain(keys.iter().rev().map(|k| (*k, false)))
                .collect(),
        };
        for (k, down) in taps {
            l.key(k, down).await?;
            tokio::time::sleep(Duration::from_millis(12)).await;
        }
        let hex = keys
            .iter()
            .map(|k| format!("{k:x}"))
            .collect::<Vec<_>>()
            .join("+");
        say(format!(
            "{} {hex}",
            format!("{action:?}").to_lowercase()
        ))
    }

    #[tool(description = "Type ASCII text (a word or a sentence at a time): letters in either case, digits, punctuation, newline and tab. Each character is sent as its own keysym, so no modifier handling is needed.")]
    async fn type_text(&self, Parameters(Text { text }): Parameters<Text>) -> Res {
        let l = self.live()?;
        for c in text.chars() {
            let Some(k) = keysym(c) else {
                return say(format!(
                    "cannot type {c:?} at char {}; rest of text not sent",
                    text.chars().take_while(|x| *x != c).count()
                ));
            };
            self.tap(&l, k).await?;
        }
        say(format!("typed {} chars", text.chars().count()))
    }

    #[tool(description = "Send text to the remote clipboard (Latin-1 only); paste it with Ctrl+V.")]
    async fn clipboard(&self, Parameters(Text { text }): Parameters<Text>) -> Res {
        let l = self.live()?;
        l.client
            .input(X11Event::CopyText(text.clone()))
            .await
            .map_err(die)?;
        say(format!("clipboard set to {} bytes", text.len()))
    }
}

fn paint(f: &mut Frame, ev: VncEvent) {
    match ev {
        VncEvent::SetResolution(s) => f.resize(s.width, s.height),
        VncEvent::RawImage(r, d) => f.blend(r, &d),
        VncEvent::Copy(dst, src) => f.copy(dst, src),
        VncEvent::Error(e) => eprintln!("vnc error: {e}"),
        _ => {}
    }
}

#[tool_handler(router = self.router, instructions = "Drive a remote desktop over VNC. Start with `connect`. Then read the screen with `lit_shot` when it is available (text labels + pixel bounds, cheap) or `screenshot` (PNG) otherwise, act with `lit_mouse` / `mouse` / `key` / `type_text` / `clipboard`, and read the screen again to check the result. Coordinates are absolute pixels of the last thing you were shown. Chords go through `key` with modifiers first, e.g. [0xffe3, 0x76] for Ctrl+V. `status` reports the session, `disconnect` ends it.")]
impl ServerHandler for Vnc {}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    rmcp::serve_server(Vnc::new().await, rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}

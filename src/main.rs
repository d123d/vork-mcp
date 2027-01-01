//! Rust Vork MCP server (stdio JSON-RPC 2.0), modelled on
//! https://github.com/EL4CTEO/rust-blender-mcp (single native binary, typed
//! tool table, no addon/bridge): the warm worker is `vork session` itself,
//! driven over its public JSON-lines stdin/stdout contract. No Python.
//!
//! Tools: vork_status, vork_check, vork_ask, vork_render,
//! vork_session_close, vork_help.

use serde_json::{json, Map, Value};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SERVER_INFO: (&str, &str) = ("vork-mcp", "1.0.0");
const PROTOCOL_VERSION: &str = "2024-11-05";
const MAX_INLINE_BYTES: usize = 4 * 1024 * 1024;
const HEAVY_WAIT_SECS: u64 = 120;

fn ai_root() -> PathBuf {
    std::env::var_os("AI_ROOT").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:/AI"))
}

fn vork_exe() -> PathBuf {
    if let Ok(v) = std::env::var("VORK_BIN") {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local).join("Programs").join("vork").join("vork.exe");
        if p.exists() {
            return p;
        }
    }
    PathBuf::from("vork")
}

fn lavapipe_icd() -> PathBuf {
    ai_root().join("tools").join("mesa-lavapipe").join("lvp_icd.x86_64.json")
}

fn idle_close_sec() -> f64 {
    std::env::var("VORK_MCP_IDLE_SEC").ok().and_then(|v| v.parse().ok()).unwrap_or(600.0)
}

fn port_open(port: u16) -> bool {
    TcpStream::connect_timeout(&format!("127.0.0.1:{port}").parse().unwrap(), Duration::from_millis(200)).is_ok()
}

fn gpu_busy_reason() -> Option<&'static str> {
    if port_open(8010) {
        Some("Muse Glimmer serving on :8010")
    } else if port_open(8005) {
        Some("Seppia serving on :8005")
    } else {
        None
    }
}

fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn run_cli(args: &[&str], stdin_text: Option<&str>, timeout_secs: u64) -> Result<Value, String> {
    let mut cmd = Command::new(vork_exe());
    cmd.args(args)
        .stdin(if stdin_text.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    no_window(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("failed to spawn vork: {e}"))?;
    if let Some(text) = stdin_text {
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
        }
    }
    // Poll instead of wait_with_output so a hung CLI hits the timeout.
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => {
                let mut out = String::new();
                let mut err = String::new();
                if let Some(mut s) = child.stdout.take() {
                    let _ = s.read_to_string(&mut out);
                }
                if let Some(mut s) = child.stderr.take() {
                    let _ = s.read_to_string(&mut err);
                }
                return Ok(json!({
                    "returncode": status.code().unwrap_or(-1),
                    "stdout": out.trim(),
                    "stderr": err.trim(),
                }));
            }
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    return Err(format!("vork {:?} timed out after {timeout_secs}s", args.first().copied().unwrap_or("")));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Minimal `heavy_job` lock (C:\AI\state\heavy-job.lock, JSON pid/owner/since):
/// create-new claim, stale-pid takeover, bounded wait. The full Python lock
/// (queue ranking, pause, memory guard) is not replicated; GPU renders also
/// gate on the :8010/:8005 busy check, as before.
struct HeavyGuard(PathBuf);
impl Drop for HeavyGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn pid_alive(pid: i64) -> bool {
    #[cfg(windows)]
    {
        let out = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output();
        match out {
            Ok(o) => String::from_utf8_lossy(&o.stdout).contains(&format!("\"{pid}\"")),
            Err(_) => false,
        }
    }
    #[cfg(unix)]
    {
        unsafe { libc_kill(pid, 0) == 0 }
    }
}

#[cfg(unix)]
extern "C" {
    fn kill(pid: i64, sig: i32) -> i32;
}
#[cfg(unix)]
unsafe fn libc_kill(pid: i64, sig: i32) -> i32 {
    unsafe { kill(pid, sig) }
}

fn heavy_hold(owner: &str) -> Result<HeavyGuard, String> {
    let lock = ai_root().join("state").join("heavy-job.lock");
    let start = Instant::now();
    loop {
        match OpenOptions::new().write(true).create_new(true).open(&lock) {
            Ok(mut f) => {
                let pid = std::process::id();
                let since = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                let _ = f.write_all(json!({"pid": pid, "owner": owner, "since": since}).to_string().as_bytes());
                return Ok(HeavyGuard(lock));
            }
            Err(_) => {
                let holder_pid = std::fs::read_to_string(&lock)
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .and_then(|v| v.get("pid")?.as_i64());
                match holder_pid {
                    Some(pid) if pid_alive(pid) => {
                        if start.elapsed() >= Duration::from_secs(HEAVY_WAIT_SECS) {
                            return Err(format!("heavy-job lock held by pid {pid} after {HEAVY_WAIT_SECS}s"));
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                    _ => {
                        let _ = std::fs::remove_file(&lock); // stale
                    }
                }
            }
        }
    }
}

/// Warm `vork session` worker. Single-threaded MCP loop, so no lock needed.
struct Warm {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    next_id: i64,
    mode: String,
    scene: Option<String>,
    revision: Option<Value>,
    last_used: Instant,
}

impl Warm {
    fn spawn(mode: &str) -> Result<Self, String> {
        let mut cmd = Command::new(vork_exe());
        cmd.arg("session").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        if mode == "cpu" {
            if let Some(icd) = lavapipe_icd().exists().then(|| lavapipe_icd()) {
                cmd.env("VK_ICD_FILENAMES", &icd).env("VK_DRIVER_FILES", &icd);
            }
            cmd.env("VORK_GPU", "cpu");
            cmd.env("LP_NUM_THREADS", std::env::var("LP_NUM_THREADS").unwrap_or_else(|_| "12".into()));
        }
        no_window(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| format!("failed to spawn vork session: {e}"))?;
        let stdin = child.stdin.take().ok_or("vork session: no stdin")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("vork session: no stdout")?);
        let mut w = Warm { child, stdin, stdout, next_id: 1, mode: mode.to_string(), scene: None, revision: None, last_used: Instant::now() };
        // Handshake: check protocol, not version.
        let hello = w.request(json!({"op": "hello"}))?;
        if hello.get("protocol").and_then(Value::as_i64).unwrap_or(0) < 1 {
            return Err(format!("unsupported vork session protocol: {hello}"));
        }
        Ok(w)
    }

    fn request(&mut self, mut body: Value) -> Result<Value, String> {
        self.last_used = Instant::now();
        let id = self.next_id;
        self.next_id += 1;
        if let Some(obj) = body.as_object_mut() {
            obj.insert("id".into(), json!(id));
        }
        let mut line = serde_json::to_string(&body).map_err(|e| e.to_string())?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).map_err(|e| format!("vork session write failed: {e}"))?;
        self.stdin.flush().map_err(|e| e.to_string())?;
        let mut reply_line = String::new();
        if self.stdout.read_line(&mut reply_line).map_err(|e| e.to_string())? == 0 {
            return Err(format!("vork session ended before replying to {}", body.get("op").and_then(Value::as_str).unwrap_or("?")));
        }
        let reply: Value = serde_json::from_str(reply_line.trim()).map_err(|e| format!("bad vork session reply: {e}"))?;
        if reply.get("id") != Some(&json!(id)) && reply.get("terminal_error").is_none() {
            return Err(format!("vork session replied out of order (expected {id}, got {})", reply.get("id").map(|v| v.to_string()).unwrap_or_default()));
        }
        if reply.get("ok") != Some(&Value::Bool(true)) {
            if let Some(te) = reply.get("terminal_error") {
                return Err(format!("device: {te}"));
            }
            return Err(format!("{}: {}", reply.get("kind").and_then(Value::as_str).unwrap_or("error"), reply.get("error").and_then(Value::as_str).unwrap_or("")));
        }
        Ok(reply)
    }

    fn open(&mut self, scene: &str) -> Result<Value, String> {
        let r = self.request(json!({"op": "open", "scene": scene}))?;
        self.scene = Some(scene.to_string());
        self.revision = r.get("revision").cloned();
        Ok(json!({"revision": r.get("revision"), "reuse": r.get("reuse"), "changed": r.get("changed")}))
    }

    fn ask(&mut self, questions: &Value) -> Result<Value, String> {
        let r = self.request(json!({"op": "ask", "questions": questions}))?;
        Ok(r.get("answers").cloned().unwrap_or(Value::Null))
    }

    fn render(&mut self, out: &str, args: &Map<String, Value>) -> Result<Value, String> {
        let mut body = Map::new();
        body.insert("op".into(), json!("render"));
        body.insert("out".into(), json!([out]));
        for (key, target) in [("at", "at"), ("profile", "profile"), ("set", "set")] {
            if let Some(v) = args.get(key) {
                if !v.is_null() {
                    body.insert(target.into(), v.clone());
                }
            }
        }
        if args.get("provisional").and_then(Value::as_bool).unwrap_or(false) {
            body.insert("provisional".into(), json!(true));
        }
        let r = self.request(Value::Object(body))?;
        let result = r.get("result").cloned().unwrap_or(Value::Null);
        Ok(json!({
            "warnings": result.get("warnings"),
            "exposure": result.get("exposure"),
            "revision": r.get("revision"),
            "reuse": r.get("reuse"),
            "installs": r.get("installs"),
            "provisional": r.get("provisional").and_then(Value::as_bool).unwrap_or(false),
        }))
    }

    fn close(&mut self) {
        let _ = self.request(json!({"op": "close"}));
        let _ = self.child.wait();
        self.scene = None;
        self.revision = None;
    }
}

struct State {
    warm: Option<Warm>,
}

impl State {
    fn maybe_idle_close(&mut self) {
        let idle = idle_close_sec();
        if idle > 0.0 {
            if let Some(w) = &self.warm {
                if w.last_used.elapsed().as_secs_f64() >= idle {
                    if let Some(mut w) = self.warm.take() {
                        w.close();
                    }
                }
            }
        }
    }

    fn ensure(&mut self, mode: &str) -> Result<(), String> {
        if self.warm.as_ref().map(|w| w.mode.as_str()) == Some(mode) {
            return Ok(());
        }
        if let Some(mut w) = self.warm.take() {
            w.close();
        }
        self.warm = Some(Warm::spawn(mode)?);
        Ok(())
    }
}

fn text_content(text: String) -> Value {
    json!([{"type": "text", "text": text}])
}

fn tool_status(state: &State) -> Result<Value, String> {
    let ver = run_cli(&["--version"], None, 15)?;
    let busy = gpu_busy_reason();
    let info = json!({
        "vork_exe": vork_exe().to_string_lossy(),
        "version": ver.get("stdout").and_then(Value::as_str).unwrap_or("")
            .trim().trim_start_matches("vork ").to_string(),
        "session_open": state.warm.is_some(),
        "session_mode": state.warm.as_ref().map(|w| w.mode.clone()),
        "session_scene": state.warm.as_ref().and_then(|w| w.scene.clone()),
        "session_revision": state.warm.as_ref().and_then(|w| w.revision.clone()),
        "gpu_available_for_vork": busy.is_none(),
        "gpu_busy_reason": busy,
        "lavapipe_available": lavapipe_icd().exists(),
    });
    Ok(text_content(serde_json::to_string_pretty(&info).unwrap()))
}

fn tool_check(args: &Map<String, Value>) -> Result<Value, String> {
    let scene = args.get("scene").and_then(Value::as_str).ok_or("scene is required")?;
    let mut cmd: Vec<&str> = vec!["check", scene];
    if let Some(p) = args.get("profile").and_then(Value::as_str) {
        cmd.extend([ "--profile", p ]);
    }
    let res = run_cli(&cmd, None, 120)?;
    Ok(text_content(serde_json::to_string_pretty(&res).unwrap()))
}

fn tool_ask(state: &mut State, args: &Map<String, Value>) -> Result<Value, String> {
    let questions = args.get("questions").cloned().ok_or("questions is required")?;
    if let Some(w) = &mut state.warm {
        let answers = w.ask(&questions)?;
        return Ok(text_content(serde_json::to_string_pretty(&json!({"source": "session", "answers": answers})).unwrap()));
    }
    let scene = args.get("scene").and_then(Value::as_str).ok_or("scene path required when no session is open")?;
    let res = run_cli(&["ask", scene, "-"], Some(&serde_json::to_string(&questions).unwrap()), 120)?;
    if res.get("returncode").and_then(Value::as_i64).unwrap_or(-1) != 0 {
        return Err(res.get("stderr").and_then(Value::as_str).unwrap_or("").to_string()
            .if_empty_or(res.get("stdout").and_then(Value::as_str).unwrap_or("").to_string()));
    }
    Ok(text_content(res.get("stdout").and_then(Value::as_str).unwrap_or("").to_string()))
}

trait IfEmptyOr {
    fn if_empty_or(self, other: String) -> String;
}
impl IfEmptyOr for String {
    fn if_empty_or(self, other: String) -> String {
        if self.is_empty() { other } else { self }
    }
}

fn tool_render(state: &mut State, args: &Map<String, Value>) -> Result<Value, String> {
    let scene = PathBuf::from(args.get("scene").and_then(Value::as_str).ok_or("scene is required")?)
        .canonicalize().map_err(|e| e.to_string())?;
    let scene = scene.to_string_lossy().to_string();
    let req_gpu = args.get("gpu").and_then(Value::as_str).unwrap_or("auto").to_lowercase();
    let busy = gpu_busy_reason();
    let mode = match req_gpu.as_str() {
        "cpu" => "cpu",
        "gpu" => {
            if let Some(b) = busy {
                return Err(format!("GPU requested but busy: {b}. Stop the model or pass gpu='cpu'."));
            }
            "gpu"
        }
        _ => if busy.is_some() { "cpu" } else { "gpu" },
    };
    let out_path = args.get("out").and_then(Value::as_str).map(|s| s.to_string())
        .unwrap_or_else(|| format!("{}\\vork_mcp_{}.png", std::env::temp_dir().display(), std::process::id()));
    let out_resolved = PathBuf::from(&out_path).canonicalize().unwrap_or_else(|_| PathBuf::from(&out_path))
        .to_string_lossy().to_string();
    let do_render = |state: &mut State| -> Result<Value, String> {
        state.ensure(mode)?;
        let open = {
            let w = state.warm.as_mut().ok_or("session not started")?;
            w.open(&scene)?
        };
        let render = {
            let w = state.warm.as_mut().ok_or("session not started")?;
            w.render(&out_resolved, args)?
        };
        Ok(json!({"mode": mode, "gpu_busy_reason": busy, "out": out_resolved, "open": open, "render": render}))
    };
    let meta = if mode == "gpu" {
        let _guard = heavy_hold(&format!("vork-mcp {}", Path::new(&scene).file_name().and_then(|n| n.to_str()).unwrap_or("scene")))?;
        do_render(state)?
    } else {
        do_render(state)?
    };
    let mut content = vec![json!({"type": "text", "text": serde_json::to_string_pretty(&meta).unwrap()})];
    if args.get("return_image").and_then(Value::as_bool).unwrap_or(true) {
        let p = PathBuf::from(&out_resolved);
        if p.is_file() && p.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("png")).unwrap_or(false) {
            let bytes = std::fs::read(&p).map_err(|e| e.to_string())?;
            if bytes.len() <= MAX_INLINE_BYTES {
                content.push(json!({"type": "image", "data": base64_encode(&bytes), "mimeType": "image/png"}));
            }
        }
    }
    Ok(Value::Array(content))
}

fn tool_session_close(state: &mut State) -> Result<Value, String> {
    let was_open = state.warm.is_some();
    if let Some(mut w) = state.warm.take() {
        w.close();
    }
    Ok(text_content(json!({"closed": was_open}).to_string()))
}

fn tool_help(args: &Map<String, Value>) -> Result<Value, String> {
    let mut cmd: Vec<&str> = vec!["help"];
    if let Some(t) = args.get("topic").and_then(Value::as_str) {
        cmd.push(t);
    }
    if args.get("all").and_then(Value::as_bool).unwrap_or(false) {
        cmd.push("--all");
    }
    let res = run_cli(&cmd, None, 30)?;
    if res.get("returncode").and_then(Value::as_i64).unwrap_or(-1) != 0 {
        return Err(res.get("stderr").and_then(Value::as_str).unwrap_or("").to_string()
            .if_empty_or(res.get("stdout").and_then(Value::as_str).unwrap_or("").to_string()));
    }
    Ok(text_content(res.get("stdout").and_then(Value::as_str).unwrap_or("").to_string()))
}

/// Minimal base64 (no external crate) for inline PNG return.
fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { ALPHABET[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { ALPHABET[n as usize & 63] as char } else { '=' });
    }
    out
}

fn tools() -> Value {
    json!([
        {"name": "vork_status", "description": "Report Vork version, warm session state, and whether RTX 4090 is free or busy (Muse/Seppia).", "inputSchema": {"type": "object", "properties": {}}},
        {"name": "vork_check", "description": "Validate a Vork scene.json (CPU-only, no GPU lock needed).", "inputSchema": {"type": "object", "properties": {"scene": {"type": "string", "description": "Path to scene.json"}, "profile": {"type": "string", "description": "Optional profile, e.g. std/previs or std/final"}}, "required": ["scene"]}},
        {"name": "vork_ask", "description": "Query screen bounds, node transforms, or properties from a Vork scene without rendering.", "inputSchema": {"type": "object", "properties": {"scene": {"type": "string", "description": "Path to scene.json (optional if warm session is open)"}, "questions": {"type": "array", "items": {"type": "object"}, "description": "Array of Vork ask queries, e.g. [{\"node\":\"blue\",\"read\":\"screen\"}]"}}, "required": ["questions"]}},
        {"name": "vork_render", "description": "Open/update scene in a persistent warm Vork session, render to PNG/MP4, auto-fallback to CPU lavapipe if Muse/Seppia holds the RTX 4090, and return PNG inline.", "inputSchema": {"type": "object", "properties": {"scene": {"type": "string", "description": "Path to scene.json"}, "out": {"type": "string", "description": "Output file path (defaults to temp PNG)"}, "profile": {"type": "string", "description": "Render profile (e.g. std/previs, std/path, std/final)"}, "at": {"description": "Optional time (seconds) or frame"}, "set": {"type": "object", "description": "Optional render-call overrides (e.g. {\"camera\":\"main\"})"}, "gpu": {"type": "string", "enum": ["auto", "gpu", "cpu"], "default": "auto"}, "provisional": {"type": "boolean", "default": false}, "return_image": {"type": "boolean", "default": true}}, "required": ["scene"]}},
        {"name": "vork_session_close", "description": "Close the persistent warm Vork session and release GPU/RAM.", "inputSchema": {"type": "object", "properties": {}}},
        {"name": "vork_help", "description": "Query Vork built-in CLI help for a topic (e.g. 'render', 'materials', 'geo/terrain', 'sim/rigid').", "inputSchema": {"type": "object", "properties": {"topic": {"type": "string", "description": "Optional help topic"}, "all": {"type": "boolean", "default": false, "description": "Include full schema (--all)"}}}},
    ])
}

fn dispatch(state: &mut State, name: &str, args: Map<String, Value>) -> Result<Value, String> {
    match name {
        "vork_status" => tool_status(state),
        "vork_check" => tool_check(&args),
        "vork_ask" => tool_ask(state, &args),
        "vork_render" => tool_render(state, &args),
        "vork_session_close" => tool_session_close(state),
        "vork_help" => tool_help(&args),
        other => Err(format!("Unknown tool: {other}")),
    }
}

fn send(obj: Value) {
    println!("{}", serde_json::to_string(&obj).unwrap());
}

fn main() {
    let mut state = State { warm: None };
    let stdin = std::io::stdin();
    for raw in stdin.lock().lines() {
        let raw = match raw { Ok(l) => l, Err(_) => break };
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        state.maybe_idle_close();
        let msg: Value = match serde_json::from_str(raw) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        match method {
            "initialize" => send(json!({"jsonrpc": "2.0", "id": id, "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": SERVER_INFO.0, "version": SERVER_INFO.1},
            }})),
            "notifications/initialized" => {}
            "ping" => send(json!({"jsonrpc": "2.0", "id": id, "result": {}})),
            "tools/list" => send(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools()}})),
            "tools/call" => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").and_then(Value::as_object).cloned().unwrap_or_default();
                match dispatch(&mut state, name, args) {
                    Ok(content) => send(json!({"jsonrpc": "2.0", "id": id, "result": {"content": content, "isError": false}})),
                    Err(e) => send(json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": format!("error: {e}")}], "isError": true}})),
                }
            }
            _ if id.is_null() => {}
            _ => send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("Unknown method: {method}")}})),
        }
    }
    if let Some(mut w) = state.warm.take() {
        w.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_match_python_server() {
        let tool_list = tools();
        let names: Vec<&str> = tool_list.as_array().unwrap().iter()
            .map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["vork_status", "vork_check", "vork_ask", "vork_render", "vork_session_close", "vork_help"]);
    }

    #[test]
    fn base64_roundtrip_known_vector() {
        assert_eq!(base64_encode(b"Hello, world!"), "SGVsbG8sIHdvcmxkIQ==");
        assert_eq!(base64_encode(b""), "");
    }

    #[test]
    fn unknown_tool_errors() {
        let mut state = State { warm: None };
        assert!(dispatch(&mut state, "nope", Map::new()).is_err());
    }
}

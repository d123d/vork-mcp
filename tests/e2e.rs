//! End-to-end stdio smoke test against a real `vork` binary.
//! Skips when vork is missing or a local model holds the GPU (render test).

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

fn vork_cmd() -> Option<String> {
    std::env::var("VORK_BIN").ok().filter(|v| !v.is_empty()).or_else(|| {
        std::env::var("LOCALAPPDATA").ok().map(|l| format!("{l}\\Programs\\vork\\vork.exe"))
            .filter(|p| std::path::Path::new(p).exists())
    })
}

fn gpu_busy() -> bool {
    [8010u16, 8005].iter().any(|p| {
        TcpStream::connect_timeout(&format!("127.0.0.1:{p}").parse().unwrap(), Duration::from_millis(200)).is_ok()
    })
}

#[test]
fn end_to_end() {
    let Some(vork) = vork_cmd() else {
        eprintln!("skip: vork not found");
        return;
    };
    if gpu_busy() {
        eprintln!("skip: local model holds the GPU");
        return;
    }
    let dir = std::env::temp_dir().join(format!("vork_mcp_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shot = dir.join("shot");
    let status = Command::new(&vork).args(["init", shot.to_str().unwrap()]).status().unwrap();
    assert!(status.success(), "vork init failed");
    let scene = shot.join("scene.json").to_string_lossy().to_string();
    let out_png = dir.join("out.png").to_string_lossy().to_string();

    let mut child = Command::new(env!("CARGO_BIN_EXE_vork-mcp"))
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut rpc = |id: i64, req: serde_json::Value| -> serde_json::Value {
        let full = serde_json::json!({"jsonrpc": "2.0", "id": id, "method": req["method"], "params": req.get("params").cloned().unwrap_or(serde_json::json!({}))});
        writeln!(stdin, "{full}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(line.trim()).unwrap()
    };

    let r1 = rpc(1, serde_json::json!({"method": "initialize", "params": {}}));
    assert_eq!(r1["result"]["serverInfo"]["name"], "vork-mcp");
    let r2 = rpc(2, serde_json::json!({"method": "tools/list"}));
    let names: Vec<&str> = r2["result"]["tools"].as_array().unwrap().iter()
        .map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["vork_status", "vork_check", "vork_ask", "vork_render", "vork_session_close", "vork_help"]);
    let r3 = rpc(3, serde_json::json!({"method": "tools/call", "params": {"name": "vork_status", "arguments": {}}}));
    assert_eq!(r3["result"]["isError"], false);
    let r4 = rpc(4, serde_json::json!({"method": "tools/call", "params": {"name": "vork_help", "arguments": {"topic": "session"}}}));
    assert_eq!(r4["result"]["isError"], false);
    assert!(r4["result"]["content"][0]["text"].as_str().unwrap().contains("SESSION"));
    let r5 = rpc(5, serde_json::json!({"method": "tools/call", "params": {"name": "vork_check", "arguments": {"scene": scene, "profile": "std/previs"}}}));
    assert_eq!(r5["result"]["isError"], false);
    let r6 = rpc(6, serde_json::json!({"method": "tools/call", "params": {"name": "vork_ask", "arguments": {"scene": scene, "questions": [{"node": "blue", "read": "screen"}]}}}));
    assert_eq!(r6["result"]["isError"], false);
    let r7 = rpc(7, serde_json::json!({"method": "tools/call", "params": {"name": "vork_render", "arguments": {"scene": scene, "out": out_png, "profile": "std/previs", "return_image": true}}}));
    assert_eq!(r7["result"]["isError"], false, "{r7}");
    let types: Vec<&str> = r7["result"]["content"].as_array().unwrap().iter()
        .map(|c| c["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["text", "image"]);
    assert!(std::fs::metadata(&out_png).unwrap().len() > 1000);
    let r8 = rpc(8, serde_json::json!({"method": "tools/call", "params": {"name": "vork_session_close", "arguments": {}}}));
    assert_eq!(r8["result"]["isError"], false);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&r8["result"]["content"][0]["text"].as_str().unwrap().to_string()).unwrap()["closed"], true);

    drop(stdin);
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
    let _ = PathBuf::from(&out_png);
}

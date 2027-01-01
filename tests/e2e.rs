//! End-to-end stdio test against a real `vork` binary.
//! Renders on CPU (lavapipe) so it runs even while a local model holds the
//! GPU; skips only when vork is missing.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

fn vork_cmd() -> Option<String> {
    std::env::var("VORK_BIN")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            std::env::var("LOCALAPPDATA")
                .ok()
                .map(|l| format!("{l}\\Programs\\vork\\vork.exe"))
                .filter(|p| std::path::Path::new(p).exists())
        })
}

#[test]
fn end_to_end() {
    let Some(vork) = vork_cmd() else {
        eprintln!("skip: vork not found");
        return;
    };
    let dir = std::env::temp_dir().join(format!("vork_mcp_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let shot = dir.join("shot");
    assert!(
        Command::new(&vork)
            .args(["init", shot.to_str().unwrap()])
            .status()
            .unwrap()
            .success(),
        "vork init failed"
    );
    let scene = shot.join("scene.json").to_string_lossy().to_string();
    let out_png = dir.join("out.png").to_string_lossy().to_string();
    let out_png2 = dir.join("out2.png").to_string_lossy().to_string();

    let mut child = Command::new(env!("CARGO_BIN_EXE_vork-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    macro_rules! rpc {
        ($id:expr, $req:expr) => {{
            let req: serde_json::Value = $req;
            let full = serde_json::json!({"jsonrpc": "2.0", "id": $id, "method": req["method"], "params": req.get("params").cloned().unwrap_or(serde_json::json!({}))});
            writeln!(stdin, "{full}").unwrap();
            stdin.flush().unwrap();
            let mut line = String::new();
            stdout.read_line(&mut line).unwrap();
            let v: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            v
        }};
    }
    macro_rules! call {
        ($id:expr, $name:expr, $args:expr $(,)?) => {
            rpc!($id, serde_json::json!({"method": "tools/call", "params": {"name": $name, "arguments": $args}}))
        };
    }

    // Protocol: initialize, ping, unknown method, unknown tool.
    let r = rpc!(1, serde_json::json!({"method": "initialize", "params": {}}));
    assert_eq!(r["result"]["serverInfo"]["name"], "vork-mcp");
    let r = rpc!(2, serde_json::json!({"method": "ping"}));
    assert_eq!(r["result"], serde_json::json!({}));
    let r = rpc!(3, serde_json::json!({"method": "nope"}));
    assert_eq!(r["error"]["code"], -32601);
    let r = call!(4, "nope", serde_json::json!({}));
    assert_eq!(r["result"]["isError"], true);

    let r2 = rpc!(5, serde_json::json!({"method": "tools/list"}));
    let names: Vec<&str> = r2["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "vork_status",
            "vork_check",
            "vork_ask",
            "vork_render",
            "vork_session_close",
            "vork_help",
            "vork_audit",
            "vork_motion",
            "vork_camera_move",
            "vork_light_rig",
            "vork_gait",
            "vork_photo_camera",
            "vork_compare"
        ]
    );

    // Ported tools: each reads or writes the starter scene through vork.
    let mut id = 100;
    let mut ok = |name: &str, args: serde_json::Value| -> serde_json::Value {
        id += 1;
        let r = call!(id, name, args);
        let text = r["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(r["result"]["isError"], false, "{name}: {text}");
        serde_json::from_str(text).unwrap()
    };
    let before = std::fs::read(&scene).unwrap();
    let r = ok("vork_audit", serde_json::json!({"scene": scene}));
    assert_eq!((&r["pass"], &r["parts"]), (&true.into(), &3.into()));
    let cam = ok(
        "vork_camera_move",
        serde_json::json!({"scene": scene, "subject": ["blue", "coral"], "move": "turntable"}),
    );
    assert_eq!(cam["subject_inside_min"], 1.0);
    let moved = cam["out"].as_str().unwrap();
    let r = ok(
        "vork_motion",
        serde_json::json!({"scene": moved, "nodes": "kit_cam", "loop": true}),
    );
    assert_eq!(r["pass"], true, "{r}");
    let r = ok(
        "vork_light_rig",
        serde_json::json!({"scene": moved, "subject": "blue", "replace": true}),
    );
    assert_eq!(
        (r["lights"].as_array().unwrap().len(), &r["lights_removed"]),
        (3, &2.into())
    );
    assert_eq!(
        std::fs::read(&scene).unwrap(),
        before,
        "source scene changed"
    );
    let r = call!(
        99,
        "vork_camera_move",
        serde_json::json!({"scene": scene, "subject": "blue", "out": scene})
    );
    assert_eq!(r["result"]["isError"], true);

    assert_eq!(
        call!(6, "vork_status", serde_json::json!({}))["result"]["isError"],
        false
    );
    let r = call!(7, "vork_help", serde_json::json!({"topic": "session"}));
    assert_eq!(r["result"]["isError"], false);
    assert!(r["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("SESSION"));
    // Bad help topic must surface as an error, not a silent empty success.
    assert_eq!(
        call!(
            8,
            "vork_help",
            serde_json::json!({"topic": "definitely-not-a-topic-xyz"})
        )["result"]["isError"],
        true
    );
    assert_eq!(
        call!(
            9,
            "vork_check",
            serde_json::json!({"scene": scene, "profile": "std/previs"})
        )["result"]["isError"],
        false
    );
    assert_eq!(
        call!(
            10,
            "vork_check",
            serde_json::json!({"scene": dir.join("missing.json").to_string_lossy().to_string()})
        )["result"]["isError"],
        true
    );
    assert_eq!(
        call!(
            11,
            "vork_ask",
            serde_json::json!({"scene": scene, "questions": [{"node": "blue", "read": "screen"}]})
        )["result"]["isError"],
        false
    );
    // Invalid gpu value rejected before any session is spawned.
    assert_eq!(
        call!(
            12,
            "vork_render",
            serde_json::json!({"scene": scene, "gpu": "tpu"})
        )["result"]["isError"],
        true
    );

    // First CPU render opens the warm session and returns an inline PNG.
    let r = call!(
        13,
        "vork_render",
        serde_json::json!({"scene": scene, "out": out_png, "profile": "std/previs", "gpu": "cpu", "return_image": true}),
    );
    assert_eq!(r["result"]["isError"], false, "{r}");
    let types: Vec<&str> = r["result"]["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, ["text", "image"]);
    assert!(std::fs::metadata(&out_png).unwrap().len() > 1000);
    // Second render reuses the warm session (revision stays, reuse != first).
    let r = call!(
        14,
        "vork_render",
        serde_json::json!({"scene": scene, "out": out_png2, "profile": "std/previs", "gpu": "cpu", "return_image": false}),
    );
    assert_eq!(r["result"]["isError"], false, "{r}");
    let meta: serde_json::Value =
        serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(meta["mode"], "cpu");
    // Ask without a scene uses the warm session.
    let r = call!(
        15,
        "vork_ask",
        serde_json::json!({"questions": [{"node": "blue", "read": "screen"}]}),
    );
    assert_eq!(r["result"]["isError"], false, "{r}");
    assert!(r["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("\"source\": \"session\""));

    let r = call!(16, "vork_session_close", serde_json::json!({}));
    assert_eq!(r["result"]["isError"], false);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(
            r["result"]["content"][0]["text"].as_str().unwrap()
        )
        .unwrap()["closed"],
        true
    );
    // Closing again reports closed:false, not an error.
    let r = call!(17, "vork_session_close", serde_json::json!({}));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(
            r["result"]["content"][0]["text"].as_str().unwrap()
        )
        .unwrap()["closed"],
        false
    );

    drop(stdin);
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

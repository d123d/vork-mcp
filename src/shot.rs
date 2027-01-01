//! Shot tools that read a scene through `vork ask` and write a new scene file:
//! `vork_camera_move`, `vork_light_rig`, `vork_gait`, and the read-only
//! `vork_motion`. Ideas from motion.py (amirmushichge, no licence: rewritten
//! from the concept only), gait_planner.py and motion_path.py (remi-kailli,
//! MIT), ported to vork's Y-up scene JSON.

use crate::math::*;
use crate::{run_cli, text};
use serde_json::{json, Map, Value};
use std::f64::consts::PI;
use std::path::{Path, PathBuf};

const UP: V3 = [0.0, 1.0, 0.0];

type Args = Map<String, Value>;

fn num(a: &Args, k: &str, default: f64) -> Result<f64, String> {
    match a.get(k) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_f64()
            .filter(|x| x.is_finite())
            .ok_or(format!("{k} must be a number")),
    }
}
fn st<'a>(a: &'a Args, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str)
}
/// A string or a list of strings.
fn names(a: &Args, k: &str) -> Vec<String> {
    match a.get(k) {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(v)) => v
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect(),
        _ => vec![],
    }
}

fn ask(scene: &str, q: Value) -> Result<Vec<Value>, String> {
    let res = run_cli(&["ask", scene, "-"], Some(&q.to_string()), 300)?;
    if res["returncode"] != 0 {
        return Err(format!(
            "vork ask failed: {}",
            res["stderr"].as_str().unwrap_or("")
        ));
    }
    serde_json::from_str(res["stdout"].as_str().unwrap_or(""))
        .map_err(|e| format!("vork ask reply: {e}"))
}

struct Clip {
    fps: f64,
    frames: usize,
    aspect: f64,
}
fn clip(v: &Value) -> Result<Clip, String> {
    let rate = |v: &Value| -> Option<f64> {
        v.as_f64().or_else(|| {
            let (a, b) = v.as_str()?.split_once('/')?;
            Some(a.parse::<f64>().ok()? / b.parse::<f64>().ok()?)
        })
    };
    let res = |i: usize| v["resolution"][i].as_f64();
    Ok(Clip {
        fps: rate(&v["fps"]).ok_or("clip info has no fps")?,
        frames: v["frame_count"]
            .as_u64()
            .ok_or("clip info has no frame_count")? as usize,
        aspect: res(0)
            .zip(res(1))
            .map(|(w, h)| w / h)
            .ok_or("clip info has no resolution")?,
    })
}

fn vec3(v: &Value) -> Option<V3> {
    let a = v.as_array().filter(|a| a.len() == 3)?;
    Some([a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?])
}
fn mat(v: &Value) -> Result<[f64; 16], String> {
    v.as_array()
        .map(|a| a.iter().filter_map(Value::as_f64).collect::<Vec<_>>())
        .and_then(|a| a.try_into().ok())
        .ok_or(format!("expected a 4x4 transform, got {v}"))
}

/// World bounds over all named nodes: (centre, half diagonal, low y).
fn subject(scene: &str, nodes: &[String]) -> Result<(V3, f64, f64, Clip), String> {
    if nodes.is_empty() {
        return Err("subject is required: a node name or a list of names".into());
    }
    let mut q: Vec<Value> = nodes
        .iter()
        .map(|n| json!({"node": n, "read": "bounds"}))
        .collect();
    q.push(json!({"clip": "info"}));
    let a = ask(scene, json!(q))?;
    let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for (n, b) in nodes.iter().zip(&a) {
        let (l, h) = vec3(&b[0])
            .zip(vec3(&b[1]))
            .ok_or(format!("{n} has no bounds"))?;
        for i in 0..3 {
            lo[i] = lo[i].min(l[i]);
            hi[i] = hi[i].max(h[i]);
        }
    }
    let rad = len(sub(hi, lo)) / 2.0;
    if rad < 1e-6 {
        return Err("subject has no size".into());
    }
    Ok((mul(add(lo, hi), 0.5), rad, lo[1], clip(&a[nodes.len()])?))
}

fn load(scene: &str) -> Result<Value, String> {
    let s = std::fs::read_to_string(scene).map_err(|e| format!("{scene}: {e}"))?;
    let v: Value = serde_json::from_str(s.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("{scene}: {e}"))?;
    if !v["nodes"].is_array() {
        return Err("scene needs a top-level nodes list".into());
    }
    Ok(v)
}

/// Add nodes and one animation layer, replacing those of the same name.
fn patch(scene: &mut Value, layer: &str, nodes: Vec<Value>, tracks: Vec<Value>) {
    let list = scene["nodes"].as_array_mut().unwrap();
    list.retain(|n| !nodes.iter().any(|m| m["name"] == n["name"]));
    list.extend(nodes);
    if !scene["animation"].is_array() {
        scene["animation"] = json!([]);
    }
    let layers = scene["animation"].as_array_mut().unwrap();
    layers.retain(|l| l["name"] != layer);
    if !tracks.is_empty() {
        layers.push(json!({"name": layer, "tracks": tracks}));
    }
}

/// Write next to the source so relative asset paths keep working, then check.
fn save(v: &Value, args: &Args, scene: &str, suffix: &str) -> Result<(String, Value), String> {
    let src = Path::new(scene);
    let out = match st(args, "out") {
        Some(o) => PathBuf::from(o),
        None => {
            let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("scene");
            src.with_file_name(format!("{stem}.kit-{suffix}.json"))
        }
    };
    let same = |p: &Path| std::fs::canonicalize(p).ok();
    if same(&out).is_some() && same(&out) == same(src) {
        return Err("out is the source scene; choose another file".into());
    }
    std::fs::write(&out, serde_json::to_string_pretty(v).unwrap())
        .map_err(|e| format!("{}: {e}", out.display()))?;
    let out = out.to_string_lossy().to_string();
    let c = run_cli(
        &[
            "check",
            &out,
            "--profile",
            st(args, "profile").unwrap_or("std/previs"),
        ],
        None,
        300,
    )?;
    if c["returncode"] != 0 {
        return Err(format!(
            "wrote {out}, but vork check refuses it: {}",
            c["stderr"].as_str().unwrap_or("")
        ));
    }
    Ok((out, c["stderr"].clone()))
}

fn dir(yaw: f64, pitch: f64) -> V3 {
    let (y, p) = (yaw.to_radians(), pitch.to_radians());
    [y.sin() * p.cos(), p.sin(), y.cos() * p.cos()]
}

pub fn camera_move(args: &Args) -> Result<Value, String> {
    let scene = st(args, "scene").ok_or("scene is required")?;
    let mv = st(args, "move").unwrap_or("orbit");
    let who = names(args, "subject");
    let (c, rad, low, info) = subject(scene, &who)?;
    let c = add(c, args.get("aim_offset").and_then(vec3).unwrap_or([0.0; 3]));
    let lens = num(args, "lens", 50.0)?;
    let (yaw, pitch) = (num(args, "yaw", 30.0)?, num(args, "pitch", 12.0)?);
    if lens <= 0.0 || pitch.abs() > 85.0 {
        return Err("lens must be positive and pitch within 85 degrees".into());
    }
    // Sensor is 36 mm across the longer side, as std/camera's auto fit.
    let short = 36.0 * info.aspect.min(1.0 / info.aspect);
    let fit = rad / (short / 2.0 / lens).atan().sin();
    let dist = num(args, "distance", fit * num(args, "margin", 1.05)?)?;
    let amount = |d: f64| num(args, "amount", d);
    let amt = match mv {
        "static" => 0.0,
        "orbit" => amount(60.0)?,
        "turntable" => amount(360.0)?,
        "push_in" | "pull_out" => amount(0.35)?,
        "crane" => amount(30.0)?,
        "truck" => amount(0.5)?,
        "dolly_zoom" => amount(0.8)?,
        m => return Err(format!("unknown move {m:?}: static, orbit, turntable, push_in, pull_out, crane, truck, dolly_zoom")),
    };
    let looped = mv == "turntable";
    let shake = num(args, "shake", 0.0)?;
    let n = info.frames.max(2);
    let name = st(args, "name").unwrap_or("kit_cam");
    let mat_name = format!("{name}_optics");
    let (mut eyes, mut aims, mut lenses) = (vec![], vec![], vec![]);
    for f in 0..n {
        // A loop ends one frame before its start repeats.
        let p = f as f64 / if looped { n } else { n - 1 } as f64;
        let u = if looped { p } else { smooth(p) };
        let (mut y, mut pt, mut d, mut aim, mut l) = (yaw, pitch, dist, c, lens);
        match mv {
            "orbit" => y += amt * (u - 0.5),
            "turntable" => y += amt * u,
            "push_in" => d *= 1.0 + amt * (1.0 - u),
            "pull_out" => d *= 1.0 + amt * u,
            "crane" => pt = (pt + amt * u).clamp(-85.0, 85.0),
            "truck" => aim = add(aim, mul(dir(yaw + 90.0, 0.0), amt * rad * 2.0 * (u - 0.5))),
            "dolly_zoom" => {
                d *= 1.0 + amt * u;
                l *= 1.0 + amt * u;
            }
            _ => {}
        }
        let mut eye = add(aim, mul(dir(y, pt), d));
        // Whole numbers of cycles, so a shaken loop still closes.
        let secs = n as f64 / info.fps;
        for (i, e) in eye.iter_mut().enumerate() {
            for (k, hz) in [0.7, 1.9, 4.3].iter().enumerate() {
                let cycles = (hz * secs).round().max(1.0);
                *e += shake / (k + 1) as f64
                    * (2.0 * PI * (cycles * p + 0.37 * (i * 3 + k) as f64)).sin();
            }
        }
        let t = r(f as f64 / info.fps, 6);
        eyes.push(json!([t, r3(eye)]));
        aims.push(json!([t, r3(aim)]));
        lenses.push(json!([t, r(l, 4)]));
    }
    let mut v = load(scene)?;
    if v["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n["name"] == name && n["type"] != "camera")
    {
        return Err(format!(
            "{name} is already a node that is not a camera; pass another name"
        ));
    }
    let cuts = v["animation"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|l| l["tracks"].as_array().into_iter().flatten())
        .any(|t| t["path"] == json!(["render", "camera"]));
    let mut optics = json!({"lens": lens});
    if let Some(stop) = args.get("fstop").and_then(Value::as_f64) {
        optics["use_dof"] = json!(true);
        optics["aperture_fstop"] = json!(stop);
    }
    if !v["materials"].is_object() {
        v["materials"] = json!({});
    }
    v["materials"][&mat_name] = json!({"program": "std/camera", "inputs": optics});
    let mut cam = json!({"type": "camera", "name": name, "translation": eyes[0][1], "target": aims[0][1], "material": mat_name});
    let mut nodes = vec![];
    if args.contains_key("fstop") {
        cam["focus_object"] = json!(format!("{name}_focus"));
        nodes.push(json!({"type": "node", "name": format!("{name}_focus"), "translation": r3(c)}));
    }
    nodes.push(cam);
    let mut tracks = vec![];
    if mv != "static" || shake > 0.0 {
        tracks.push(json!({"path": ["nodes", name, "translation"], "keys": eyes}));
    }
    if mv == "truck" {
        tracks.push(json!({"path": ["nodes", name, "target"], "keys": aims}));
    }
    if mv == "dolly_zoom" {
        tracks.push(json!({"path": ["materials", mat_name, "inputs", "lens"], "keys": lenses}));
    }
    patch(&mut v, name, nodes, tracks);
    if !v["render"].is_object() {
        v["render"] = json!({});
    }
    v["render"]["camera"] = json!(name);
    let (out, warnings) = save(&v, args, scene, mv)?;
    // Measure the framing that was actually written.
    let times: Vec<f64> = (0..5)
        .map(|i| ((n - 1) * i / 4) as f64 / info.fps)
        .collect();
    let q: Vec<Value> = who
        .iter()
        .map(|s| json!({"node": s, "read": "screen", "camera": name, "at": times}))
        .collect();
    let mut inside = 1f64;
    for a in ask(&out, json!(q))? {
        for s in a.as_array().into_iter().flatten() {
            inside = inside.min(s["inside"].as_f64().unwrap_or(0.0));
        }
    }
    let lowest = eyes
        .iter()
        .filter_map(|k| k[1][1].as_f64())
        .fold(f64::INFINITY, f64::min);
    Ok(text(&json!({
        "out": out, "camera": name, "move": mv, "frames": n, "distance": r(dist, 4),
        "subject_inside_min": inside, "camera_below_subject_base": lowest < low,
        "existing_camera_cuts_override": cuts, "check_warnings": warnings,
        "note": "inside ignores occlusion; render a still to check what blocks the view",
    })))
}

pub fn light_rig(args: &Args) -> Result<Value, String> {
    let scene = st(args, "scene").ok_or("scene is required")?;
    let rig = st(args, "rig").unwrap_or("three_point");
    let (c, rad, _, _) = subject(scene, &names(args, "subject"))?;
    // (name, yaw from camera, pitch, relative power, size in radii, colour)
    type L = (&'static str, f64, f64, f64, f64, V3);
    const WARM: V3 = [1.0, 0.9, 0.78];
    const COOL: V3 = [0.72, 0.84, 1.0];
    const WHITE: V3 = [1.0; 3];
    let lights: Vec<L> = match rig {
        "three_point" => vec![
            ("key", 45.0, 35.0, 1.0, 1.2, WARM),
            ("fill", -50.0, 15.0, 0.25, 2.0, COOL),
            ("rim", 155.0, 45.0, 0.9, 0.8, WHITE),
        ],
        "rembrandt" => vec![
            ("key", 50.0, 48.0, 1.0, 0.7, WARM),
            ("fill", -45.0, 10.0, 0.08, 2.0, COOL),
        ],
        "butterfly" => vec![
            ("key", 0.0, 55.0, 1.0, 1.0, WHITE),
            ("fill", 0.0, 5.0, 0.15, 1.5, WHITE),
        ],
        "rim" => vec![
            ("rim_l", 145.0, 30.0, 1.0, 0.6, COOL),
            ("rim_r", -145.0, 30.0, 1.0, 0.6, WARM),
        ],
        "product" => vec![
            ("top", 180.0, 75.0, 0.8, 2.2, WHITE),
            ("side_l", 80.0, 15.0, 0.5, 1.6, WHITE),
            ("side_r", -80.0, 15.0, 0.5, 1.6, WHITE),
        ],
        r => {
            return Err(format!(
                "unknown rig {r:?}: three_point, rembrandt, butterfly, rim, product"
            ))
        }
    };
    let side = if st(args, "key_side") == Some("left") {
        -1.0
    } else {
        1.0
    };
    let mut v = load(scene)?;
    let cam = st(args, "camera")
        .map(String::from)
        .or_else(|| v["render"]["camera"].as_str().map(String::from))
        .or_else(|| {
            v["nodes"]
                .as_array()?
                .iter()
                .find(|n| n["type"] == "camera")?["name"]
                .as_str()
                .map(String::from)
        });
    let yaw = match (args.get("yaw").and_then(Value::as_f64), &cam) {
        (Some(y), _) => y,
        (None, Some(n)) => {
            let d = sub(
                m_pos(&mat(&ask(
                    scene,
                    json!([{"node": n, "read": "transform"}]),
                )?[0])?),
                c,
            );
            d[0].atan2(d[2]).to_degrees()
        }
        _ => return Err("no named camera found: pass camera or yaw (degrees from +Z)".into()),
    };
    let d = num(args, "distance", rad * 3.5)?;
    // Received light falls with distance squared, so power grows with it.
    let base = num(args, "intensity", 1.0)? * 24.0 * d * d;
    let nodes: Vec<Value> = lights
        .iter()
        .map(|(n, y, p, e, s, col)| {
            json!({"type": "light", "shape": "rectangle", "name": format!("kit_light_{n}"),
                "translation": r3(add(c, mul(dir(yaw + side * y, *p), d))), "target": r3(c),
                "energy": r(base * e, 2), "size": r(rad * s, 4), "color": col})
        })
        .collect();
    // Lights of an earlier rig always go; others only on request.
    v["nodes"].as_array_mut().unwrap().retain(|n| {
        !n["name"]
            .as_str()
            .is_some_and(|s| s.starts_with("kit_light_"))
    });
    let mut removed = 0;
    if args
        .get("replace")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let list = v["nodes"].as_array_mut().unwrap();
        let before = list.len();
        list.retain(|n| n["type"] != "light" || n["shape"] == "environment");
        removed = before - list.len();
    }
    patch(&mut v, "kit_light", nodes.clone(), vec![]);
    let (out, warnings) = save(&v, args, scene, rig)?;
    Ok(text(
        &json!({"out": out, "rig": rig, "lights": nodes, "lights_removed": removed, "check_warnings": warnings}),
    ))
}

// ---------------------------------------------------------------- motion audit

/// Findings for one sampled point. `contact`: height tolerance for a planted
/// point, or None when the node is not a contact.
fn motion_report(
    pos: &[V3],
    rot: &[Q],
    fps: f64,
    contact: Option<f64>,
    ground: Option<f64>,
    looped: bool,
) -> Value {
    let step: Vec<f64> = pos.windows(2).map(|w| len(sub(w[1], w[0]))).collect();
    let turn: Vec<f64> = rot.windows(2).map(|w| q_angle(w[0], w[1])).collect();
    let mut f = vec![];
    // A pop is one step far larger than both neighbours; fast motion is not.
    for (s, kind, min, unit) in [
        (&step, "pop", 0.01, "m"),
        (&turn, "rotation_pop", 6.0, "deg"),
    ] {
        // The first and last step have one neighbour: a start, not a pop.
        for i in 1..s.len().saturating_sub(1) {
            let near = s[i - 1].max(s[i + 1]);
            if s[i] > min && s[i] > 4.0 * near {
                f.push(json!({"kind": kind, "frame": i + 1, "step": r(s[i], 4), "unit": unit}));
            }
        }
    }
    if let Some(tol) = contact {
        let floor = ground.unwrap_or(pos.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min));
        let down: Vec<bool> = pos.iter().map(|p| p[1] <= floor + tol).collect();
        let (mut i, mut plants) = (0, vec![]);
        while i < pos.len() {
            let mut j = i;
            while j < pos.len() && down[j] {
                j += 1;
            }
            if j - i >= 3 {
                let slide = pos[i..j]
                    .iter()
                    .map(|p| (p[0] - pos[i][0]).hypot(p[2] - pos[i][2]))
                    .fold(0.0, f64::max);
                plants.push(json!([i, j - 1]));
                if slide > 0.01 {
                    f.push(
                        json!({"kind": "foot_slide", "frames": [i, j - 1], "slide_m": r(slide, 4)}),
                    );
                }
            }
            i = j.max(i + 1);
        }
        if let Some(y) = ground {
            let low = pos
                .iter()
                .map(|p| y - p[1])
                .fold(f64::NEG_INFINITY, f64::max);
            if low > 0.01 {
                f.push(json!({"kind": "below_ground", "depth_m": r(low, 4)}));
            }
        }
        if plants.is_empty() {
            f.push(json!({"kind": "never_planted"}));
        }
    }
    if looped && pos.len() > 3 {
        let n = pos.len();
        let seam = len(sub(pos[0], pos[n - 1]));
        let near = step[0].max(step[n - 2]);
        if seam > 2.0 * near + 0.002 {
            f.push(json!({"kind": "loop_jump", "gap_m": r(seam, 4), "step_m": r(near, 4)}));
        } else if near > 0.002 && seam < 0.1 * near && q_angle(rot[0], rot[n - 1]) < 0.05 {
            f.push(json!({"kind": "loop_repeats_first_frame"}));
        }
        let (seam, near) = (q_angle(rot[0], rot[n - 1]), turn[0].max(turn[n - 2]));
        if seam > 2.0 * near + 0.5 {
            f.push(json!({"kind": "loop_rotation_jump", "gap_deg": r(seam, 3), "step_deg": r(near, 3)}));
        }
    }
    let (peak, top) = step
        .iter()
        .enumerate()
        .fold((0, 0.0), |m, (i, &s)| if s > m.1 { (i + 1, s) } else { m });
    json!({"path_m": r(step.iter().sum(), 4), "peak_speed_mps": r(top * fps, 3), "peak_frame": peak, "findings": f})
}

/// Gravity measured on airborne frames by fitting y = a + bt + ct².
fn fitted_gravity(y: &[f64], fps: f64) -> Option<f64> {
    let mid = (y.len() - 1) as f64 / 2.0;
    let (mut a, mut b) = (vec![vec![0.0; 3]; 3], vec![0.0; 3]);
    for (i, &v) in y.iter().enumerate() {
        let t = (i as f64 - mid) / fps;
        let row = [1.0, t, t * t];
        for j in 0..3 {
            b[j] += row[j] * v;
            for k in 0..3 {
                a[j][k] += row[j] * row[k];
            }
        }
    }
    solve(a, b).map(|s| -2.0 * s[2])
}

pub fn motion(args: &Args) -> Result<Value, String> {
    let scene = st(args, "scene").ok_or("scene is required")?;
    let contacts = names(args, "contacts");
    let mut nodes = names(args, "nodes");
    nodes.extend(
        contacts
            .iter()
            .filter(|c| !nodes.contains(c))
            .cloned()
            .collect::<Vec<_>>(),
    );
    if nodes.is_empty() {
        return Err("nodes or contacts is required".into());
    }
    let info = clip(&ask(scene, json!([{"clip": "info"}]))?[0])?;
    let from = num(args, "from", 0.0)? as usize;
    let to =
        (num(args, "to", info.frames as f64 - 1.0)? as usize).min(info.frames.saturating_sub(1));
    if to < from + 2 {
        return Err("need at least three frames".into());
    }
    let times: Vec<f64> = (from..=to).map(|f| f as f64 / info.fps).collect();
    let q: Vec<Value> = nodes
        .iter()
        .map(|n| json!({"node": n, "read": "transform", "at": times}))
        .collect();
    let tol = num(args, "contact_tol", 0.01)?;
    let ground = args.get("ground").and_then(Value::as_f64);
    let looped = args.get("loop").and_then(Value::as_bool).unwrap_or(false);
    let mut out = Map::new();
    let mut total = 0;
    for (n, a) in nodes.iter().zip(ask(scene, json!(q))?) {
        let ms = a
            .as_array()
            .ok_or("unexpected ask reply")?
            .iter()
            .map(mat)
            .collect::<Result<Vec<_>, _>>()?;
        let pos: Vec<V3> = ms.iter().map(m_pos).collect();
        let rot: Vec<Q> = ms.iter().map(m_quat).collect();
        let mut rep = motion_report(
            &pos,
            &rot,
            info.fps,
            contacts.contains(n).then_some(tol),
            ground,
            looped,
        );
        if let Some(air) = args
            .get("air")
            .and_then(Value::as_array)
            .filter(|a| a.len() == 2)
        {
            let g = |i: usize| {
                air[i]
                    .as_u64()
                    .map(|f| f as usize)
                    .filter(|f| (from..=to).contains(f))
            };
            let (a, b) = g(0)
                .zip(g(1))
                .filter(|(a, b)| b > &(a + 2))
                .ok_or("air must be [first, last] airborne frames, 4 or more")?;
            let y: Vec<f64> = pos[a - from..=b - from].iter().map(|p| p[1]).collect();
            rep["fitted_gravity_mps2"] = json!(fitted_gravity(&y, info.fps).map(|g| r(g, 3)));
        }
        for f in rep["findings"].as_array_mut().unwrap() {
            // Report clip frames, not sample numbers.
            if let Some(k) = f["frame"].as_u64() {
                f["frame"] = json!(k as usize + from);
            }
            if let Some(w) = f["frames"].as_array() {
                f["frames"] = json!(w
                    .iter()
                    .filter_map(Value::as_u64)
                    .map(|k| k as usize + from)
                    .collect::<Vec<_>>());
            }
            total += 1;
        }
        rep["peak_frame"] = json!(rep["peak_frame"].as_u64().unwrap_or(0) as usize + from);
        out.insert(n.clone(), rep);
    }
    Ok(text(
        &json!({"pass": total == 0, "fps": info.fps, "frames": [from, to], "nodes": out}),
    ))
}

// ---------------------------------------------------------------- gait planner

pub struct Morph {
    leg: f64,
    hip_h: f64,
    /// (forward, up) pivots relative to the ankle.
    heel: [f64; 2],
    ball: [f64; 2],
}

#[derive(Clone)]
pub struct Foot {
    /// Ankle offset from rest: (forward, up), foot roll included.
    at: [f64; 2],
    pitch: f64,
    /// World pitch of the toes: flat while the heel peels off.
    toe: f64,
    air: bool,
}
pub struct Plan {
    feet: [Vec<Foot>; 2],
    /// Body offset (left, forward, up).
    body: Vec<V3>,
    yaw: Vec<f64>,
    roll: Vec<f64>,
    lean: Vec<f64>,
    swing: [Vec<f64>; 2],
    bend: [Vec<f64>; 2],
}

/// Ankle position after pitching the foot about a ground pivot.
fn pivot(off: [f64; 2], pitch: f64) -> [f64; 2] {
    let (s, c) = pitch.to_radians().sin_cos();
    let (f, u) = (-off[0], -off[1]);
    [off[0] + f * c + u * s, off[1] - f * s + u * c]
}

fn blur(x: &[f64], k: usize) -> Vec<f64> {
    let n = x.len() as isize;
    let k = k as isize;
    (0..n)
        .map(|i| {
            (i - k..=i + k)
                .map(|j| x[j.clamp(0, n - 1) as usize])
                .sum::<f64>()
                / (2 * k + 1) as f64
        })
        .collect()
}

/// Keep each leg shorter than 97% of its length: lower the body over planted
/// feet, pull airborne feet toward the hip.
fn fix_extension(p: &mut Plan, m: &Morph, fps: f64) {
    let reach = 0.97 * m.leg;
    let n = p.body.len();
    let mut need = vec![0f64; n];
    for foot in &p.feet {
        for (i, f) in foot.iter().enumerate().filter(|(_, f)| !f.air) {
            let (b, flat) = (p.body[i], (p.body[i][0]).hypot(p.body[i][1] - f.at[0]));
            let dz = m.hip_h + b[2] - f.at[1];
            need[i] = need[i].max(dz - (reach * reach - flat * flat).max(0.0).sqrt());
        }
    }
    let k = ((0.08 * fps) as usize).max(1);
    let wide: Vec<f64> = (0..n)
        .map(|i| {
            need[i.saturating_sub(k)..(i + k + 1).min(n)]
                .iter()
                .fold(0f64, |a, &b| a.max(b))
        })
        .collect();
    for (b, d) in p.body.iter_mut().zip(blur(&wide, k)) {
        b[2] -= d;
    }
    for foot in &mut p.feet {
        for (f, b) in foot.iter_mut().zip(&p.body).filter(|(f, _)| f.air) {
            let hip = [b[1], m.hip_h + b[2]];
            let (df, du) = (f.at[0] - hip[0], f.at[1] - hip[1]);
            let l = (df * df + du * du + b[0] * b[0]).sqrt();
            if l > reach {
                f.at = [hip[0] + df / l * reach, hip[1] + du / l * reach];
            }
        }
    }
}

struct Gait {
    step: f64,
    step_s: f64,
    duty: f64,
    lift: f64,
    strike: f64,
    toe_off: f64,
    flat_in: f64,
    peel: f64,
    bob: f64,
    bob_low: f64,
    sway: f64,
    roll: f64,
    yaw: f64,
    lean: f64,
    arm: f64,
    elbow: [f64; 2],
    lead: f64,
}
const WALK: Gait = Gait {
    step: 0.75,
    step_s: 0.55,
    duty: 0.60,
    lift: 0.10,
    strike: -18.0,
    toe_off: 35.0,
    flat_in: 0.12,
    peel: 0.20,
    bob: 0.022,
    bob_low: 0.10,
    sway: 0.035,
    roll: -3.0,
    yaw: 5.0,
    lean: 3.0,
    arm: 18.0,
    elbow: [15.0, 25.0],
    lead: 0.5,
};
const RUN: Gait = Gait {
    step: 1.20,
    step_s: 0.33,
    duty: 0.36,
    lift: 0.30,
    strike: -4.0,
    toe_off: 30.0,
    flat_in: 0.15,
    peel: 0.30,
    bob: 0.045,
    bob_low: 0.18,
    sway: 0.015,
    roll: -2.0,
    yaw: 8.0,
    lean: 12.0,
    arm: 32.0,
    elbow: [80.0, 15.0],
    lead: 0.22,
};

fn locomotion(g: &Gait, m: &Morph, n: usize, fps: f64, start: f64) -> Plan {
    let l = m.leg;
    let step = g.step * l;
    // Froude scaling: short legs step faster.
    let per = (g.step_s * fps * (l / 0.9).sqrt()).round().max(4.0);
    let cyc = 2.0 * per;
    let swing = cyc - (g.duty * cyc).round();
    let v = step / per;
    let mut body_f = vec![0.0; n];
    for i in 1..n {
        body_f[i] = body_f[i - 1] + v * smooth((i as f64 - start) / (per * 1.5));
    }
    let body_at = |t: f64| -> f64 {
        let last = (n - 1) as f64;
        if t >= last {
            return body_f[n - 1] + v * (t - last);
        }
        let i = t.max(0.0) as usize;
        body_f[i] + (body_f[i + 1] - body_f[i]) * (t - i as f64)
    };
    // (lift frame, strike frame, from, to) per foot; the right foot goes first.
    let mut swings: [Vec<[f64; 4]>; 2] = [vec![], vec![]];
    let (mut last, mut k) = ([0.0; 2], 0);
    while start + k as f64 * per < n as f64 + cyc {
        let (a, side) = (start + k as f64 * per, 1 - k % 2);
        let to = body_at(a + swing) + g.lead * step;
        swings[side].push([a, a + swing, last[side], to]);
        last[side] = to;
        k += 1;
    }
    let mut dist = [vec![0.0; n], vec![0.0; n]];
    let feet = [0, 1].map(|s| {
        (0..n)
            .map(|i| {
                let t = i as f64;
                if let Some([a, b, d0, d1]) = swings[s].iter().find(|w| w[0] <= t && t <= w[1]) {
                    let u = (t - a) / (b - a);
                    let us = 0.5 - 0.5 * (PI * u).cos();
                    let (p0, p1) = (pivot(m.ball, g.toe_off), pivot(m.heel, g.strike));
                    let (f0, f1) = (p0[0] + d0, p1[0] + d1);
                    dist[s][i] = d0 + (d1 - d0) * us;
                    let lift = g.lift * l * (PI * (u * 1.1).min(1.0)).sin().max(0.0).powf(1.3);
                    let pitch = g.toe_off + (g.strike - g.toe_off) * smooth(u);
                    return Foot {
                        at: [f0 + (f1 - f0) * us, p0[1] + (p1[1] - p0[1]) * us + lift],
                        pitch,
                        toe: pitch
                            * if pitch > 0.0 {
                                (u / 0.45).min(1.0)
                            } else {
                                1.0
                            },
                        air: true,
                    };
                }
                let prev = swings[s].iter().rev().find(|w| w[1] <= t);
                let next = swings[s].iter().find(|w| w[0] > t).map_or(1e9, |w| w[0]);
                let d = prev.map_or(0.0, |w| w[3]);
                dist[s][i] = d;
                let (since, left) = (prev.map_or(1e9, |w| t - w[1]), next - t);
                let mut roll = 0.0;
                if since < g.flat_in * cyc {
                    roll = g.strike * (1.0 - since / (g.flat_in * cyc));
                }
                if left < g.peel * cyc {
                    roll = g.toe_off * (1.0 - left / (g.peel * cyc)).powf(1.5);
                }
                let q = pivot(if roll > 0.0 { m.ball } else { m.heel }, roll);
                Foot {
                    at: [d + q[0], q[1]],
                    pitch: roll,
                    toe: roll.min(0.0),
                    air: false,
                }
            })
            .collect::<Vec<_>>()
    });
    let on = |s: usize, i: usize| if feet[s][i].air { 0.0 } else { 1.0 };
    let stance = blur(&(0..n).map(|i| on(0, i) - on(1, i)).collect::<Vec<_>>(), 3);
    let mut strikes: Vec<f64> = swings.iter().flatten().map(|w| w[1]).collect();
    strikes.sort_by(f64::total_cmp);
    let (mut body, mut yaw, mut roll, mut lean) = (vec![], vec![], vec![], vec![]);
    let (mut sw, mut bend) = ([vec![], vec![]], [vec![], vec![]]);
    for i in 0..n {
        let t = i as f64;
        let w = smooth((t - (start - 4.0)) / (per * 1.2));
        let since = t - strikes
            .iter()
            .rev()
            .find(|&&x| x <= t)
            .copied()
            .unwrap_or(t - per / 2.0);
        let phase = (since / per).rem_euclid(1.0);
        let st = stance[(i + 2).min(n - 1)];
        let sep = ((dist[1][i] - dist[0][i]) / step).clamp(-1.0, 1.0) * w;
        body.push([
            g.sway * l * st,
            body_f[i],
            -g.bob * l * (2.0 * PI * (phase - g.bob_low)).cos() * w,
        ]);
        yaw.push(g.yaw * sep);
        roll.push(g.roll * st * w);
        lean.push(g.lean * w);
        for (s, sign) in [(0, 1.0), (1, -1.0)] {
            let a = g.arm * sep * sign;
            sw[s].push(a);
            bend[s].push(g.elbow[0] * w + g.elbow[1] * (a / g.arm).clamp(0.0, 1.0));
        }
    }
    Plan {
        feet,
        body,
        yaw,
        roll,
        lean,
        swing: sw,
        bend,
    }
}

/// One two-footed jump: crouch, push, ballistic flight, absorb, recover.
fn jump(m: &Morph, n: usize, fps: f64, start: f64, dist: f64, apex: f64) -> Plan {
    let (l, g) = (m.leg, 9.81);
    let (crouch, rise, land, toe, heel) = (0.28 * l, 0.05 * l, 0.30 * l, 35.0, -8.0);
    let (d, h) = (dist * l, apex * l);
    let flight = (2.0 * (2.0 * h / g).sqrt() * fps).round().max(2.0);
    let v0 = g * flight / fps / 2.0;
    let b = start + (0.35 * fps).round();
    let c = b + (0.12 * fps).round().max(1.0);
    let down = c + flight;
    let e = down + (0.18 * fps).round().max(1.0);
    let end = e + (0.45 * fps).round().max(1.0);
    let (off, on) = (pivot(m.ball, toe), pivot(m.heel, heel));
    let (mut feet, mut body, mut lean, mut arm) = (vec![], vec![], vec![], vec![]);
    for i in 0..n {
        let t = i as f64;
        let planted = |at: f64, roll: f64| {
            let q = pivot(if roll > 0.0 { m.ball } else { m.heel }, roll);
            Foot {
                at: [at + q[0], q[1]],
                pitch: roll,
                toe: roll.min(0.0),
                air: false,
            }
        };
        let (bo, ln, ar, ft) = if t < b {
            let u = smooth((t - start) / (b - start));
            (
                [0.0, 0.0, -crouch * u],
                18.0 * u,
                -45.0 * u,
                planted(0.0, 0.0),
            )
        } else if t < c {
            let u = (t - b) / (c - b);
            (
                [0.0, 0.1 * d * u, -crouch + (crouch + rise) * smooth(u)],
                18.0 * (1.0 - 0.3 * u),
                -45.0 + 165.0 * smooth(u),
                planted(0.0, toe * u.powf(1.5)),
            )
        } else if t < down {
            let (u, s) = ((t - c) / flight, (t - c) / fps);
            let z = v0 * s - 0.5 * g * s * s;
            let us = 0.5 - 0.5 * (PI * u).cos();
            let (f0, f1) = (off[0], d + on[0]);
            let at = [
                f0 + (f1 - f0) * us,
                off[1] + (on[1] - off[1]) * us + z + 0.25 * l * (PI * u).sin(),
            ];
            (
                [0.0, 0.1 * d + 0.8 * d * u, rise + z],
                12.6 * (1.0 - u) + 4.0 * u,
                120.0 * (1.0 - 0.6 * u),
                {
                    let pitch = toe + (heel - toe) * smooth(u);
                    Foot {
                        at,
                        pitch,
                        toe: pitch * if pitch > 0.0 { (u / 0.4).min(1.0) } else { 1.0 },
                        air: true,
                    }
                },
            )
        } else if t < e {
            let u = (t - down) / (e - down);
            let z = rise * (1.0 - smooth(u * 2.0)) - land * (PI / 2.0 * (u * 1.5).min(1.0)).sin();
            (
                [0.0, 0.9 * d + 0.1 * d * smooth(u), z],
                6.0 + 8.0 * u,
                48.0 * (1.0 - u) + 20.0 * u,
                planted(d, heel * (1.0 - u * 3.0).max(0.0)),
            )
        } else {
            let u = smooth((t - e) / (end - e));
            (
                [0.0, d, -land * (1.0 - u)],
                14.0 * (1.0 - u),
                20.0 * (1.0 - u),
                planted(d, 0.0),
            )
        };
        feet.push(ft);
        body.push(bo);
        lean.push(ln);
        arm.push(ar);
    }
    let bend: Vec<f64> = arm.iter().map(|a: &f64| 10.0 + a.abs() * 0.3).collect();
    Plan {
        feet: [feet.clone(), feet],
        body,
        yaw: vec![0.0; n],
        roll: vec![0.0; n],
        lean,
        swing: [arm.clone(), arm],
        bend: [bend.clone(), bend],
    }
}

/// Shortest rotation taking direction `a` to `b`.
fn between(a: V3, b: V3) -> Q {
    let (a, b) = (norm(a), norm(b));
    let c = cross(a, b);
    if len(c) < 1e-9 {
        return if dot(a, b) > 0.0 {
            [0.0, 0.0, 0.0, 1.0]
        } else {
            q_axis(
                cross(
                    a,
                    if a[0].abs() < 0.9 {
                        [1.0, 0.0, 0.0]
                    } else {
                        UP
                    },
                ),
                PI,
            )
        };
    }
    q_axis(c, len(c).atan2(dot(a, b)))
}

pub fn gait(args: &Args) -> Result<Value, String> {
    let scene = st(args, "scene").ok_or("scene is required")?;
    let actor = st(args, "actor").ok_or("actor is required: the asset node holding the rig")?;
    let kind = st(args, "gait").unwrap_or("walk");
    let mut v = load(scene)?;
    // The plan drives the actor node in world space, so it must be a root.
    let node = v["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .position(|n| n["name"] == actor)
        .ok_or(format!("{actor} is not a top-level node"))?;
    if !v["nodes"][node]["parent"].is_null() {
        return Err(format!(
            "{actor} has a parent; the planner needs a root node"
        ));
    }
    // thigh, shin, ankle, toe, then upper arm, forearm, hand, shoulder (optional).
    let side = |s: &str| -> Vec<String> {
        let given = args
            .get("joints")
            .and_then(|j| j.get(s))
            .and_then(Value::as_array);
        match given {
            Some(a) => a
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
            None => {
                let n = if s == "left" { "Left" } else { "Right" };
                [
                    "UpLeg", "Leg", "Foot", "ToeBase", "Arm", "ForeArm", "Hand", "Shoulder",
                ]
                .iter()
                .map(|j| format!("mixamorig:{n}{j}"))
                .collect()
            }
        }
    };
    let joints = [side("left"), side("right")];
    if joints.iter().any(|j| j.len() != 4 && j.len() != 8) {
        return Err("joints.left and joints.right need [thigh, shin, ankle, toe] or those plus [upper arm, forearm, hand, shoulder]".into());
    }
    let mut q = vec![
        json!({"node": actor, "read": "transform"}),
        json!({"clip": "info"}),
    ];
    q.extend(
        joints
            .iter()
            .flatten()
            .map(|j| json!({"node": format!("{actor}/{j}"), "read": "transform"})),
    );
    let a = ask(scene, json!(q)).map_err(|e| {
        format!("{e}\nName the rig's joints with `joints` if it is not a Mixamo rig.")
    })?;
    let m0 = mat(&a[0])?;
    let info = clip(&a[1])?;
    let (p0, a0) = (m_pos(&m0), m_quat(&m0));
    let rest: Vec<[f64; 16]> = a[2..].iter().map(mat).collect::<Result<_, _>>()?;
    let (left, right) = rest.split_at(joints[0].len());
    let limb = [left, right];

    let turn = num(args, "heading", 0.0)?.to_radians();
    let f = q_rot(q_mul(q_axis(UP, turn), a0), [0.0, 0.0, 1.0]);
    let fwd = norm([f[0], 0.0, f[2]]);
    if len(fwd) < 0.5 {
        return Err("actor's +Z points up; pass heading or stand the actor upright".into());
    }
    let lat = cross(UP, fwd);
    let pos = |s: usize, j: usize| m_pos(&limb[s][j]);
    if dot(sub(pos(0, 0), pos(1, 0)), lat) <= 0.0 {
        return Err(
            "left thigh is on the right of the heading: swap the joints or pass heading 180".into(),
        );
    }
    let leg = (0..2)
        .map(|s| len(sub(pos(s, 0), pos(s, 1))) + len(sub(pos(s, 1), pos(s, 2))))
        .sum::<f64>()
        / 2.0;
    let ankle_h = (pos(0, 2)[1] + pos(1, 2)[1]) / 2.0 - p0[1];
    let hip_h = (pos(0, 0)[1] + pos(1, 0)[1]) / 2.0 - p0[1] - ankle_h;
    if !(leg > 1e-4 && ankle_h > 0.0 && hip_h > 0.3 * leg) {
        return Err(format!("the rest pose is not standing on the actor origin (leg {leg:.3}, ankle height {ankle_h:.3}, hip height {hip_h:.3})"));
    }
    // The heel peels about the toe joint, while the toes stay flat.
    let toe = mul(
        add(sub(pos(0, 3), pos(0, 2)), sub(pos(1, 3), pos(1, 2))),
        0.5,
    );
    let ball = dot(toe, fwd);
    if ball <= 0.0 {
        return Err("the toes point away from the heading: pass heading 180".into());
    }
    let m = Morph {
        leg,
        hip_h,
        heel: [-0.5 * ball, -ankle_h],
        ball: [ball, toe[1]],
    };
    let n = info.frames;
    if n < 8 {
        return Err("the clip needs 8 frames or more: set render.duration".into());
    }
    let start = num(args, "start", 10.0)?;
    let mut plan = match kind {
        "walk" | "run" => {
            let mut g = if kind == "walk" { WALK } else { RUN };
            g.step = num(args, "step", g.step)?;
            g.step_s = num(args, "step_seconds", g.step_s)?;
            g.lift = num(args, "lift", g.lift)?;
            g.lean = num(args, "lean", g.lean)?;
            g.arm = num(args, "arm", g.arm)?.max(1e-6);
            if g.step <= 0.0 || g.step_s <= 0.0 {
                return Err("step and step_seconds must be positive".into());
            }
            locomotion(&g, &m, n, info.fps, start)
        }
        "jump" => jump(
            &m,
            n,
            info.fps,
            start,
            num(args, "distance", 0.9)?,
            num(args, "apex", 0.45)?.max(0.01),
        ),
        k => return Err(format!("unknown gait {k:?}: walk, run, jump")),
    };
    fix_extension(&mut plan, &m, info.fps);

    let prefix = format!("{actor}_gait");
    let mut keys: Vec<(Vec<Value>, Vec<Value>)> = vec![];
    let mut put = |path: Vec<Value>, t: f64, val: Value| match keys.iter_mut().find(|k| k.0 == path)
    {
        Some(k) => k.1.push(json!([t, val])),
        None => keys.push((path, vec![json!([t, val])])),
    };
    let node_path = |n: &str, prop: &str| vec![json!("nodes"), json!(n), json!(prop)];
    let joint_path = |j: &str| {
        vec![
            json!("nodes"),
            json!(actor),
            json!("nodes"),
            json!(j),
            json!("rotation"),
        ]
    };
    let rq = |q: Q| json!(q.map(|c| r(c, 7)));
    for i in 0..n {
        let t = r(i as f64 / info.fps, 6);
        // Lean, roll and yaw turn the body about the hips, not the floor.
        let turned = q_mul(
            q_axis(UP, plan.yaw[i].to_radians()),
            q_mul(
                q_axis(fwd, -plan.roll[i].to_radians()),
                q_axis(lat, plan.lean[i].to_radians()),
            ),
        );
        let hip = mul(UP, hip_h + ankle_h);
        let b = plan.body[i];
        let travel = add(add(mul(lat, b[0]), mul(fwd, b[1])), mul(UP, b[2]));
        put(
            node_path(actor, "translation"),
            t,
            json!(r3(add(add(p0, travel), sub(hip, q_rot(turned, hip))))),
        );
        put(node_path(actor, "rotation"), t, rq(q_mul(turned, a0)));
        for s in 0..2 {
            let name = ["l", "r"][s];
            let ft = &plan.feet[s][i];
            let goal = add(pos(s, 2), add(mul(fwd, ft.at[0]), mul(UP, ft.at[1])));
            put(
                node_path(&format!("{prefix}_{name}"), "translation"),
                t,
                json!(r3(goal)),
            );
            let knee = add(add(pos(s, 1), travel), mul(fwd, 2.0 * leg));
            put(
                node_path(&format!("{prefix}_{name}_knee"), "translation"),
                t,
                json!(r3(knee)),
            );
            // IK keeps the incoming world rotation of the ankle, so key the
            // local rotation that gives the planned foot pitch.
            let shin = q_mul(turned, m_quat(&limb[s][1]));
            let foot = q_mul(q_axis(lat, ft.pitch.to_radians()), m_quat(&limb[s][2]));
            put(joint_path(&joints[s][2]), t, rq(q_mul(q_inv(shin), foot)));
            let toe = q_mul(q_axis(lat, ft.toe.to_radians()), m_quat(&limb[s][3]));
            put(joint_path(&joints[s][3]), t, rq(q_mul(q_inv(foot), toe)));
            if limb[s].len() == 8 {
                let out = if s == 0 { lat } else { mul(lat, -1.0) };
                let hang = |deg: f64| {
                    let (sn, c) = deg.to_radians().sin_cos();
                    norm(add(add(mul(UP, -c), mul(fwd, sn)), mul(out, 0.14)))
                };
                let (sw, be) = (plan.swing[s][i], plan.bend[s][i]);
                let arm = q_mul(
                    between(sub(pos(s, 5), pos(s, 4)), hang(sw)),
                    m_quat(&limb[s][4]),
                );
                let fore = q_mul(
                    between(sub(pos(s, 6), pos(s, 5)), hang(sw + be)),
                    m_quat(&limb[s][5]),
                );
                put(
                    joint_path(&joints[s][4]),
                    t,
                    rq(q_mul(q_inv(m_quat(&limb[s][7])), arm)),
                );
                put(joint_path(&joints[s][5]), t, rq(q_mul(q_inv(arm), fore)));
            }
        }
    }
    let mut nodes = vec![];
    let mut rig: Vec<Value> = v["nodes"][node]["rig"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    rig.retain(|x| !x["name"].as_str().is_some_and(|n| n.starts_with("gait_")));
    for s in 0..2 {
        let name = ["l", "r"][s];
        for k in ["", "_knee"] {
            nodes.push(json!({"type": "node", "name": format!("{prefix}_{name}{k}"), "translation": r3(pos(s, 2))}));
        }
        rig.push(json!({"name": format!("gait_{name}"), "ik": joints[s][..3], "target": format!("{prefix}_{name}"), "pole": format!("{prefix}_{name}_knee")}));
    }
    v["nodes"][node]["rig"] = json!(rig);
    let tracks = keys
        .into_iter()
        .map(|(path, keys)| json!({"path": path, "keys": keys}))
        .collect();
    patch(&mut v, &prefix, nodes, tracks);
    let (out, warnings) = save(&v, args, scene, kind)?;
    let times: Vec<f64> = (0..n).map(|i| i as f64 / info.fps).collect();
    let solved = ask(&out, json!([{"node": actor, "read": "rig", "at": times}]))?;
    let mut miss = 0f64;
    for rec in solved[0]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|x| x.as_array().into_iter().flatten())
    {
        if rec["name"].as_str().is_some_and(|n| n.starts_with("gait_")) {
            miss = miss.max(rec["miss_distance"].as_f64().unwrap_or(f64::INFINITY));
        }
    }
    let travel = plan.body[n - 1][1];
    Ok(text(&json!({
        "out": out, "gait": kind, "frames": n, "leg_m": r(leg, 4), "travel_m": r(travel, 3),
        "ik_max_miss_m": r(miss, 5), "feet_reach_goals": miss < 0.005, "check_warnings": warnings,
        "next": format!("vork_motion with contacts [\"{actor}/{}\", \"{actor}/{}\"]", joints[0][3], joints[1][3]),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: Q = [0.0, 0.0, 0.0, 1.0];
    fn human() -> Morph {
        Morph {
            leg: 0.9,
            hip_h: 0.89,
            heel: [-0.08, -0.08],
            ball: [0.12, -0.08],
        }
    }
    fn kinds(v: &Value) -> Vec<String> {
        v["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["kind"].as_str().unwrap().into())
            .collect()
    }

    #[test]
    fn planted_feet_do_not_slide_and_legs_reach() {
        for (g, name) in [(WALK, "walk"), (RUN, "run")] {
            let m = human();
            let mut p = locomotion(&g, &m, 120, 24.0, 10.0);
            fix_extension(&mut p, &m, 24.0);
            assert!(p.body[119][1] > 2.0, "{name} does not travel");
            for foot in &p.feet {
                let mut planted = 0;
                for i in 0..120 {
                    let (f, b) = (&foot[i], p.body[i]);
                    let l = (b[0].powi(2)
                        + (b[1] - f.at[0]).powi(2)
                        + (m.hip_h + b[2] - f.at[1]).powi(2))
                    .sqrt();
                    assert!(l <= m.leg, "{name} frame {i}: leg {l}");
                    // The ground pivot stays fixed while the foot rolls.
                    if i > 0
                        && !f.air
                        && !foot[i - 1].air
                        && (f.pitch >= 0.0) == (foot[i - 1].pitch >= 0.0)
                    {
                        let contact = |f: &Foot| {
                            let o = if f.pitch > 0.0 { m.ball } else { m.heel };
                            let q = pivot(o, f.pitch);
                            f.at[0] - q[0]
                        };
                        assert!(
                            (contact(f) - contact(&foot[i - 1])).abs() < 1e-9,
                            "{name} slides at {i}"
                        );
                        planted += 1;
                    }
                }
                assert!(planted > 20, "{name}: {planted} planted frames");
            }
        }
    }

    #[test]
    fn jump_is_ballistic() {
        let p = jump(&human(), 72, 24.0, 10.0, 0.9, 0.45);
        let air: Vec<f64> = (0..72)
            .filter(|&i| p.feet[0][i].air)
            .map(|i| p.body[i][2])
            .collect();
        assert!((fitted_gravity(&air, 24.0).unwrap() - 9.81).abs() < 0.01);
        assert!((p.body[71][1] - 0.81).abs() < 1e-6);
    }

    #[test]
    fn motion_findings() {
        let line = |f: &dyn Fn(f64) -> V3| (0..24).map(|i| f(i as f64)).collect::<Vec<_>>();
        let rot = vec![ID; 24];
        let clean = line(&|t| [t * 0.05, 1.0, 0.0]);
        assert!(kinds(&motion_report(&clean, &rot, 24.0, None, None, false)).is_empty());
        let pop = line(&|t| [t * 0.01 + if t > 11.0 { 0.5 } else { 0.0 }, 1.0, 0.0]);
        let rep = motion_report(&pop, &rot, 24.0, None, None, false);
        assert_eq!(kinds(&rep), ["pop"]);
        assert_eq!(rep["findings"][0]["frame"], 12);
        let skate = line(&|t| [t * 0.02, 0.1, 0.0]);
        assert_eq!(
            kinds(&motion_report(&skate, &rot, 24.0, Some(0.02), None, false)),
            ["foot_slide"]
        );
        let ring =
            |n: f64| line(&move |t| [(t / n * 2.0 * PI).cos(), 0.0, (t / n * 2.0 * PI).sin()]);
        assert!(kinds(&motion_report(&ring(24.0), &rot, 24.0, None, None, true)).is_empty());
        assert_eq!(
            kinds(&motion_report(&ring(23.0), &rot, 24.0, None, None, true)),
            ["loop_repeats_first_frame"]
        );
        assert_eq!(
            kinds(&motion_report(&ring(30.0), &rot, 24.0, None, None, true)),
            ["loop_jump"]
        );
    }
}

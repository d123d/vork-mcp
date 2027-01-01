//! `vork_photo_camera` and `vork_compare`: match a vork shot to a photo.
//! Single-view counterpart of solve_scene.py, measure.py and compare.py
//! (TiElixir/blender-anything, MIT). Multi-frame video solving is not here.

use crate::math::*;
use crate::text;
use image::{imageops, RgbImage};
use serde_json::{json, Map, Value};

struct Mark {
    world: V3,
    px: [f64; 2],
}

/// Parameters: position, yaw, pitch, roll (radians), ln(focal pixels).
type P = [f64; 7];

/// Camera right, up, forward in world space. Yaw 0 looks along -Z.
fn axes(p: &P) -> [V3; 3] {
    let q = q_mul(
        q_axis([0.0, 1.0, 0.0], p[3]),
        q_mul(q_axis([1.0, 0.0, 0.0], p[4]), q_axis([0.0, 0.0, 1.0], p[5])),
    );
    [
        q_rot(q, [1.0, 0.0, 0.0]),
        q_rot(q, [0.0, 1.0, 0.0]),
        q_rot(q, [0.0, 0.0, -1.0]),
    ]
}
fn project(p: &P, size: [f64; 2], x: V3) -> ([f64; 2], f64) {
    let [rt, up, fw] = axes(p);
    let d = sub(x, [p[0], p[1], p[2]]);
    let (f, z) = (p[6].exp(), dot(d, fw));
    let zc = z.max(1e-6);
    (
        [
            size[0] / 2.0 + f * dot(d, rt) / zc,
            size[1] / 2.0 - f * dot(d, up) / zc,
        ],
        z,
    )
}
fn ray(p: &P, size: [f64; 2], px: [f64; 2]) -> V3 {
    let [rt, up, fw] = axes(p);
    let f = p[6].exp();
    norm(add(
        fw,
        add(
            mul(rt, (px[0] - size[0] / 2.0) / f),
            mul(up, (size[1] / 2.0 - px[1]) / f),
        ),
    ))
}
fn residuals(p: &P, size: [f64; 2], marks: &[Mark]) -> Vec<f64> {
    marks
        .iter()
        .flat_map(|m| {
            let (q, z) = project(p, size, m.world);
            // Points behind the camera must cost more than any visible miss.
            let bad = if z <= 1e-6 {
                10.0 * (size[0] + size[1])
            } else {
                0.0
            };
            [q[0] - m.px[0] + bad, q[1] - m.px[1] + bad]
        })
        .collect()
}
fn cost(r: &[f64]) -> f64 {
    r.iter().map(|x| x * x).sum()
}

/// Best position for a fixed rotation and focal: each pixel ray must pass
/// through its point, which is linear in the position.
fn place(p: &mut P, size: [f64; 2], marks: &[Mark]) -> bool {
    let (mut a, mut b) = (vec![vec![0.0; 3]; 3], vec![0.0; 3]);
    for m in marks {
        let d = ray(p, size, m.px);
        for i in 0..3 {
            for j in 0..3 {
                let w = if i == j { 1.0 } else { 0.0 } - d[i] * d[j];
                a[i][j] += w;
                b[i] += w * m.world[j];
            }
        }
    }
    solve(a, b).map(|s| p[..3].copy_from_slice(&s)).is_some()
}

fn normal(p: &P, size: [f64; 2], marks: &[Mark], free: usize) -> (Vec<Vec<f64>>, Vec<f64>) {
    let r0 = residuals(p, size, marks);
    let cols: Vec<Vec<f64>> = (0..free)
        .map(|k| {
            let (mut hi, mut lo) = (*p, *p);
            let h = 1e-6 * p[k].abs().max(1.0);
            hi[k] += h;
            lo[k] -= h;
            let (a, b) = (residuals(&hi, size, marks), residuals(&lo, size, marks));
            a.iter().zip(&b).map(|(x, y)| (x - y) / (2.0 * h)).collect()
        })
        .collect();
    let inner = |x: &[f64], y: &[f64]| x.iter().zip(y).map(|(a, b)| a * b).sum::<f64>();
    (
        cols.iter()
            .map(|a| cols.iter().map(|b| inner(a, b)).collect())
            .collect(),
        cols.iter().map(|a| -inner(a, &r0)).collect(),
    )
}

fn refine(mut p: P, size: [f64; 2], marks: &[Mark], free: usize) -> (P, f64) {
    let (mut c, mut lam) = (cost(&residuals(&p, size, marks)), 1e-3);
    for _ in 0..200 {
        let (h, g) = normal(&p, size, marks, free);
        let mut better = false;
        while lam < 1e12 {
            let mut a = h.clone();
            (0..free).for_each(|i| a[i][i] += lam * h[i][i].max(1e-9));
            if let Some(s) = solve(a, g.clone()) {
                let mut q = p;
                (0..free).for_each(|i| q[i] += s[i]);
                let c2 = cost(&residuals(&q, size, marks));
                if c2 < c {
                    better = c - c2 > 1e-12 * c;
                    (p, c, lam) = (q, c2, (lam / 5.0).max(1e-12));
                    break;
                }
            }
            lam *= 6.0;
        }
        if !better {
            break;
        }
    }
    (p, c)
}

/// Returns the camera and its summed squared pixel error.
fn resect(size: [f64; 2], marks: &[Mark], focal: Option<f64>) -> Option<(P, f64)> {
    let long = size[0].max(size[1]);
    let focals = focal.map_or(vec![0.6 * long, 1.0 * long, 1.8 * long], |f| vec![f]);
    let mut starts: Vec<(f64, P)> = vec![];
    for f in focals {
        for y in 0..24 {
            for x in -5..=5 {
                let mut p = [
                    0.0,
                    0.0,
                    0.0,
                    (y as f64 * 15.0).to_radians(),
                    (x as f64 * 15.0).to_radians(),
                    0.0,
                    f.ln(),
                ];
                if place(&mut p, size, marks) {
                    starts.push((cost(&residuals(&p, size, marks)), p));
                }
            }
        }
    }
    starts.sort_by(|a, b| a.0.total_cmp(&b.0));
    let free = if focal.is_some() { 6 } else { 7 };
    starts
        .iter()
        .take(16)
        .map(|s| refine(s.1, size, marks, free))
        .filter(|(p, _)| marks.iter().all(|m| project(p, size, m.world).1 > 0.0))
        .min_by(|a, b| a.1.total_cmp(&b.1))
}

fn pair(v: &Value) -> Option<[f64; 2]> {
    let a = v.as_array().filter(|a| a.len() == 2)?;
    Some([a[0].as_f64()?, a[1].as_f64()?])
}

pub fn camera(args: &Map<String, Value>) -> Result<Value, String> {
    let size = match args.get("image").and_then(Value::as_str) {
        Some(p) => image::image_dimensions(p)
            .map(|(w, h)| [w as f64, h as f64])
            .map_err(|e| format!("{p}: {e}"))?,
        None => args
            .get("image_size")
            .and_then(pair)
            .ok_or("image or image_size [w, h] is required")?,
    };
    let marks = args
        .get("points")
        .and_then(Value::as_array)
        .ok_or("points is required: [{\"world\": [x, y, z], \"px\": [u, v]}]")?
        .iter()
        .map(|m| {
            let w = m["world"].as_array().filter(|a| a.len() == 3)?;
            Some(Mark {
                world: [w[0].as_f64()?, w[1].as_f64()?, w[2].as_f64()?],
                px: pair(&m["px"])?,
            })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or("each point needs world [x, y, z] in metres and px [u, v] from the top left")?;
    if marks.len() < 4 {
        return Err("need 4 points or more; 6 spread over two planes is better".into());
    }
    let long = size[0].max(size[1]);
    let focal = match (
        args.get("lens").and_then(Value::as_f64),
        args.get("focal_px").and_then(Value::as_f64),
    ) {
        (Some(mm), _) => Some(mm / 36.0 * long),
        (_, f) => f,
    };
    if focal.is_some_and(|f| f <= 0.0) {
        return Err("lens and focal_px must be positive".into());
    }
    let (p, c) = resect(size, &marks, focal)
        .ok_or("no camera sees all points: check the pixel order and the point layout")?;
    let free = if focal.is_some() { 6 } else { 7 };
    let dof = 2 * marks.len() - free;
    // One-sigma position error, assuming at least one pixel of marking noise.
    let sigma2 = (c / dof as f64).max(1.0);
    let (h, _) = normal(&p, size, &marks, free);
    let se = (0..3)
        .map(|i| {
            solve(
                h.clone(),
                (0..free).map(|k| f64::from(u8::from(k == i))).collect(),
            )
            .map(|s| (s[i] * sigma2).sqrt())
        })
        .collect::<Option<Vec<_>>>();
    let [rt, up, fw] = axes(&p);
    let bk = mul(fw, -1.0);
    let q = m_quat(&[
        rt[0], rt[1], rt[2], 0.0, up[0], up[1], up[2], 0.0, bk[0], bk[1], bk[2], 0.0, 0.0, 0.0,
        0.0, 1.0,
    ]);
    let lens = p[6].exp() / size[0] * 36.0;
    let eye = [p[0], p[1], p[2]];
    let errors: Vec<f64> = residuals(&p, size, &marks)
        .chunks(2)
        .map(|e| r(e[0].hypot(e[1]), 2))
        .collect();
    let worst = errors.iter().fold(0f64, |a, &b| a.max(b));
    let on_plane = |px: [f64; 2], y: f64| -> Option<V3> {
        let d = ray(&p, size, px);
        let t = (y - eye[1]) / d[1];
        (t.is_finite() && t > 0.0).then(|| add(eye, mul(d, t)))
    };
    let mut measured = vec![];
    for m in args
        .get("measure")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let y = m["plane_y"].as_f64().unwrap_or(0.0);
        let at = pair(&m["px"])
            .ok_or("measure needs px [u, v] on a horizontal plane (plane_y, default 0)")?;
        let base = on_plane(at, y);
        let mut o = json!({"px": at, "world": base.map(r3)});
        // Height of something standing on that point, from the pixel of its top.
        if let (Some(b), Some(top)) = (base, pair(&m["top_px"])) {
            let d = ray(&p, size, top);
            let (e, k) = (sub(eye, b), d[1]);
            let den = 1.0 - k * k;
            o["height_m"] = json!(r(e[1] - k * (dot(e, d) - e[1] * k) / den, 4));
        }
        measured.push(o);
    }
    Ok(text(&json!({
        "camera": {"type": "camera", "name": "photo_cam", "translation": r3(eye), "rotation": q.map(|c| r(c, 7)),
            "material": {"program": "std/camera", "inputs": {"fit": "horizontal", "sensor_width": 36, "lens": r(lens, 4)}}},
        "resolution": size, "pixel_errors": errors, "trusted": dof > 0 && worst < 0.01 * long,
        "position_error_m": se.map(|s| s.iter().map(|x| r(*x, 4)).collect::<Vec<_>>()),
        "measured": measured,
        "note": "assumes an uncropped photo without lens distortion; spare points are what make pixel_errors meaningful",
    })))
}

fn linear(c: u8) -> f64 {
    let x = c as f64 / 255.0;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}
fn mean_linear(im: &RgbImage, b: [u32; 4]) -> V3 {
    let (mut s, mut n) = ([0.0; 3], 0.0);
    for y in b[1]..b[3] {
        for x in b[0]..b[2] {
            let p = im.get_pixel(x, y).0;
            s = add(s, [linear(p[0]), linear(p[1]), linear(p[2])]);
            n += 1.0;
        }
    }
    mul(s, 1.0 / n)
}
fn luma(c: V3) -> f64 {
    dot(c, [0.2126, 0.7152, 0.0722])
}

pub fn compare(args: &Map<String, Value>) -> Result<Value, String> {
    let open = |k: &str| -> Result<RgbImage, String> {
        let p = args
            .get(k)
            .and_then(Value::as_str)
            .ok_or(format!("{k} is required"))?;
        image::open(p)
            .map(|i| i.to_rgb8())
            .map_err(|e| format!("{p}: {e}"))
    };
    let (reference, render) = (open("reference")?, open("render")?);
    let (w, h) = reference.dimensions();
    let (rw, rh) = render.dimensions();
    if (w as f64 / h as f64 / (rw as f64 / rh as f64) - 1.0).abs() > 0.02 {
        return Err(format!(
            "aspect differs: reference {w}x{h}, render {rw}x{rh}"
        ));
    }
    let render = if (w, h) == (rw, rh) {
        render
    } else {
        imageops::resize(&render, w, h, imageops::FilterType::Triangle)
    };
    let stats = |b: [u32; 4]| {
        let (a, c) = (mean_linear(&reference, b), mean_linear(&render, b));
        let (la, lc) = (luma(a).max(1e-6), luma(c).max(1e-6));
        // Hue and brightness apart: tint keeps luminance, stops carry it.
        let tint = [0, 1, 2].map(|i| r((a[i] / la) / (c[i] / lc).max(1e-6), 3));
        json!({"render_needs_stops": r((la / lc).log2(), 3), "render_needs_tint": tint,
            "reference_linear": a.map(|x| r(x, 4)), "render_linear": c.map(|x| r(x, 4))})
    };
    let mut patches = Map::new();
    for (name, b) in args
        .get("patches")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let b: Vec<u32> = b
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .map(|x| x.min(u32::MAX as u64) as u32)
            .collect();
        match b[..] {
            [x0, y0, x1, y1] if x0 < x1 && y0 < y1 && x1 <= w && y1 <= h => {
                patches.insert(name.clone(), stats([x0, y0, x1, y1]))
            }
            _ => {
                return Err(format!(
                    "patch {name}: need [x0, y0, x1, y1] inside {w}x{h} reference pixels"
                ))
            }
        };
    }
    let (mut sum, mut over) = (0u64, 0u64);
    for (a, b) in reference.pixels().zip(render.pixels()) {
        let d = (0..3).map(|i| a.0[i].abs_diff(b.0[i])).max().unwrap();
        sum += d as u64;
        over += u64::from(d > 20);
    }
    let n = (w as u64 * h as u64) as f64;
    let mut rep = json!({
        "whole": stats([0, 0, w, h]), "patches": patches,
        "mean_difference_8bit": r(sum as f64 / n, 3), "pixels_over_20": r(over as f64 / n, 5),
    });
    if let Some(out) = args.get("sheet").and_then(Value::as_str) {
        let mut s = RgbImage::new(w * 2 + 8, h);
        imageops::replace(&mut s, &reference, 0, 0);
        imageops::replace(&mut s, &render, w as i64 + 8, 0);
        s.save(out).map_err(|e| format!("{out}: {e}"))?;
        rep["sheet"] = json!(out);
    }
    Ok(text(&rep))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_a_known_camera() {
        let size = [1600.0, 900.0];
        let world = [
            [-1.0, 0.0, 1.0],
            [1.2, 0.0, 0.8],
            [1.0, 0.0, -1.0],
            [-1.1, 0.0, -1.3],
            [0.9, 2.1, -1.0],
            [-1.0, 1.4, -1.2],
        ];
        for truth in [
            [3.0, 1.7, 4.0, 0.64, -0.2, 0.02, 1500f64.ln()],
            [-4.0, 2.5, -3.0, -2.2, -0.3, 0.0, 1100f64.ln()],
        ] {
            let marks: Vec<Mark> = world
                .iter()
                .map(|&w| Mark {
                    world: w,
                    px: project(&truth, size, w).0,
                })
                .collect();
            assert!(world.iter().all(|&w| project(&truth, size, w).1 > 0.0));
            for focal in [None, Some(truth[6].exp())] {
                let (p, c) = resect(size, &marks, focal).unwrap();
                assert!(c < 1e-6, "cost {c}");
                assert!((0..3).all(|i| (p[i] - truth[i]).abs() < 1e-3), "{p:?}");
            }
        }
    }
}

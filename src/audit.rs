//! `vork_audit`: geometry and assembly audit of an evaluated scene.
//! Ideas from blender_scene_audit.py (remi-kailli, MIT), scene_audit.py
//! (digitalkeed, MIT) and inspect_blender_scene.py (Newzil, MIT), rewritten
//! for vork: `vork export` evaluates the scene, this file reads the GLB.

use crate::math::*;
use crate::{run_cli, text};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

const IDENTITY: [f64; 16] = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];
/// Triangle-pair tests allowed per scene before the coplanar pass stops.
const PAIR_BUDGET: u64 = 20_000_000;

#[derive(Clone)]
pub struct Part {
    pub name: String,
    pub tris: Vec<[V3; 3]>,
    pub skinned: bool,
    pub missing_uv: bool,
    pub mirrored: bool,
    /// Copies of this mesh in the scene; `repeat` marks all but the first.
    pub copies: u64,
    pub repeat: bool,
}

struct Glb {
    j: Value,
    buffers: Vec<Vec<u8>>,
}

impl Glb {
    fn read(path: &Path) -> Result<Glb, String> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        if ext != "glb" && ext != "gltf" {
            return Err(format!(
                "only .glb and .gltf can be read, not {}",
                path.display()
            ));
        }
        let b = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let word = |o: usize| -> Result<usize, String> {
            Ok(
                u32::from_le_bytes(b.get(o..o + 4).ok_or("truncated GLB")?.try_into().unwrap())
                    as usize,
            )
        };
        let (json, mut embedded) = if b.get(..4) == Some(b"glTF") {
            let n = word(12)?;
            let chunk = b.get(20..20 + n).ok_or("truncated GLB")?;
            (chunk, Some(b.get(28 + n..).unwrap_or(&[]).to_vec()))
        } else {
            (&b[..], None)
        };
        let j: Value =
            serde_json::from_slice(json).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut buffers = vec![];
        for d in j["buffers"].as_array().into_iter().flatten() {
            buffers.push(match d["uri"].as_str() {
                None => embedded.take().ok_or("buffer without data")?,
                Some(u) if u.starts_with("data:") => {
                    return Err("data URI buffers not supported".into())
                }
                Some(u) => {
                    let f = path.with_file_name(u.replace("%20", " "));
                    std::fs::read(&f).map_err(|e| format!("{}: {e}", f.display()))?
                }
            });
        }
        Ok(Glb { j, buffers })
    }

    /// Accessor as rows of f64. Sparse accessors are refused, not misread.
    fn accessor(&self, i: usize) -> Result<Vec<Vec<f64>>, String> {
        let a = &self.j["accessors"][i];
        if !a["sparse"].is_null() {
            return Err("sparse accessor not supported".into());
        }
        let v = &self.j["bufferViews"]
            [a["bufferView"].as_u64().ok_or("accessor without data")? as usize];
        let comps = match a["type"].as_str() {
            Some("SCALAR") => 1,
            Some("VEC2") => 2,
            Some("VEC3") => 3,
            Some("VEC4") => 4,
            t => return Err(format!("accessor type {t:?}")),
        };
        let ct = a["componentType"].as_u64().unwrap_or(0);
        let size = match ct {
            5120 | 5121 => 1,
            5122 | 5123 => 2,
            5125 | 5126 => 4,
            _ => return Err(format!("component type {ct}")),
        };
        let bin = self
            .buffers
            .get(v["buffer"].as_u64().unwrap_or(0) as usize)
            .ok_or("missing buffer")?;
        let base = (v["byteOffset"].as_u64().unwrap_or(0) + a["byteOffset"].as_u64().unwrap_or(0))
            as usize;
        let stride = v["byteStride"]
            .as_u64()
            .map_or(comps * size, |s| s as usize);
        let normalized = a["normalized"] == true;
        let mut out = Vec::new();
        for k in 0..a["count"].as_u64().unwrap_or(0) as usize {
            let mut row = Vec::with_capacity(comps);
            for c in 0..comps {
                let o = base + k * stride + c * size;
                let s = bin.get(o..o + size).ok_or("accessor outside buffer")?;
                let (x, max) = match ct {
                    5120 => (s[0] as i8 as f64, 127.0),
                    5121 => (s[0] as f64, 255.0),
                    5122 => (i16::from_le_bytes([s[0], s[1]]) as f64, 32767.0),
                    5123 => (u16::from_le_bytes([s[0], s[1]]) as f64, 65535.0),
                    5125 => (u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64, 1.0),
                    _ => (f32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64, 1.0),
                };
                row.push(if normalized { (x / max).max(-1.0) } else { x });
            }
            out.push(row);
        }
        Ok(out)
    }

    fn local(n: &Value) -> [f64; 16] {
        let nums = |k: &str| -> Option<Vec<f64>> {
            n[k].as_array()
                .map(|a| a.iter().filter_map(Value::as_f64).collect())
        };
        if let Some(m) = nums("matrix").filter(|m| m.len() == 16) {
            return m.try_into().unwrap();
        }
        let t = nums("translation").unwrap_or(vec![0.0; 3]);
        let q = nums("rotation").unwrap_or(vec![0.0, 0.0, 0.0, 1.0]);
        let s = nums("scale").unwrap_or(vec![1.0; 3]);
        let q = [q[0], q[1], q[2], q[3]];
        let mut m = IDENTITY;
        for c in 0..3 {
            let mut axis = [0.0; 3];
            axis[c] = s[c];
            let v = q_rot(q, axis);
            m[c * 4..c * 4 + 3].copy_from_slice(&v);
        }
        m[12..15].copy_from_slice(&t);
        m
    }

    fn parts(&self) -> Result<(Vec<Part>, Vec<String>), String> {
        let (mut parts, mut notes) = (Vec::new(), Vec::new());
        let scene = self.j["scene"].as_u64().unwrap_or(0) as usize;
        let mut stack: Vec<(usize, [f64; 16])> = self.j["scenes"][scene]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .map(|i| (i as usize, IDENTITY))
            .collect();
        stack.reverse();
        let mut seen = HashSet::new();
        while let Some((i, parent)) = stack.pop() {
            if !seen.insert(i) {
                return Err(format!("node {i} has two parents or a cycle"));
            }
            let n = &self.j["nodes"][i];
            let w = m_mul(&parent, &Self::local(n));
            for c in n["children"].as_array().into_iter().flatten().rev() {
                stack.push((c.as_u64().unwrap_or(0) as usize, w));
            }
            let Some(mi) = n["mesh"].as_u64() else {
                continue;
            };
            let name = n["name"].as_str().map_or(format!("#{i}"), String::from);
            if !n["extensions"]["EXT_mesh_gpu_instancing"].is_null() {
                notes.push(format!("{name}: instances not expanded, first copy only"));
            }
            // glTF places skinned vertices by their joints, not by the node.
            let w = if n["skin"].is_null() { w } else { IDENTITY };
            let mut p = Part {
                name,
                tris: vec![],
                skinned: !n["skin"].is_null(),
                copies: 1,
                repeat: false,
                missing_uv: false,
                mirrored: m_det(&w) < 0.0,
            };
            for prim in self.j["meshes"][mi as usize]["primitives"]
                .as_array()
                .into_iter()
                .flatten()
            {
                if prim["mode"].as_u64().unwrap_or(4) != 4 {
                    notes.push(format!("{}: non-triangle primitive skipped", p.name));
                    continue;
                }
                let attr = &prim["attributes"];
                let pos: Vec<V3> = self
                    .accessor(
                        attr["POSITION"]
                            .as_u64()
                            .ok_or("primitive without POSITION")? as usize,
                    )?
                    .iter()
                    .map(|v| m_point(&w, [v[0], v[1], v[2]]))
                    .collect();
                let idx: Vec<usize> = match prim["indices"].as_u64() {
                    Some(a) => self
                        .accessor(a as usize)?
                        .iter()
                        .map(|v| v[0] as usize)
                        .collect(),
                    None => (0..pos.len()).collect(),
                };
                let textured = prim["material"].as_u64().is_some_and(|m| {
                    self.j["materials"][m as usize]
                        .to_string()
                        .contains("\"index\"")
                });
                p.missing_uv |= textured && attr["TEXCOORD_0"].is_null();
                for t in idx.as_chunks::<3>().0 {
                    let get = |k: usize| pos.get(k).copied().ok_or("index outside POSITION");
                    p.tris.push([get(t[0])?, get(t[1])?, get(t[2])?]);
                }
            }
            if !p.tris.is_empty() {
                parts.push(p);
            }
        }
        Ok((parts, notes))
    }
}

#[derive(Clone, Copy)]
struct Box3 {
    lo: V3,
    hi: V3,
}
impl Box3 {
    const EMPTY: Box3 = Box3 {
        lo: [f64::INFINITY; 3],
        hi: [f64::NEG_INFINITY; 3],
    };
    fn grow(&mut self, p: V3) {
        for i in 0..3 {
            self.lo[i] = self.lo[i].min(p[i]);
            self.hi[i] = self.hi[i].max(p[i]);
        }
    }
    fn of(tris: &[[V3; 3]]) -> Box3 {
        let mut b = Box3::EMPTY;
        tris.iter().flatten().for_each(|&p| b.grow(p));
        b
    }
    fn near(&self, o: &Box3, tol: f64) -> bool {
        (0..3).all(|i| self.lo[i] <= o.hi[i] + tol && o.lo[i] <= self.hi[i] + tol)
    }
}

struct BvhNode {
    b: Box3,
    start: usize,
    end: usize,
    /// Index of the right child; the left child is the next node. 0 = leaf.
    right: usize,
}
struct Bvh {
    nodes: Vec<BvhNode>,
    tris: Vec<[V3; 3]>,
}
impl Bvh {
    fn new(tris: &[[V3; 3]]) -> Bvh {
        let mut t = Bvh {
            nodes: vec![],
            tris: tris.to_vec(),
        };
        t.build(0, tris.len());
        t
    }
    fn build(&mut self, start: usize, end: usize) {
        let b = Box3::of(&self.tris[start..end]);
        let me = self.nodes.len();
        self.nodes.push(BvhNode {
            b,
            start,
            end,
            right: 0,
        });
        if end - start <= 4 {
            return;
        }
        let ext = sub(b.hi, b.lo);
        let ax = (0..3).max_by(|&i, &j| ext[i].total_cmp(&ext[j])).unwrap();
        let mid = (start + end) / 2;
        self.tris[start..end].select_nth_unstable_by(mid - start, |a, b| {
            let c = |t: &[V3; 3]| t[0][ax] + t[1][ax] + t[2][ax];
            c(a).total_cmp(&c(b))
        });
        self.build(start, mid);
        self.nodes[me].right = self.nodes.len();
        self.build(mid, end);
    }
    /// Visit triangle pairs whose boxes are within `tol`; stop when `f` is true.
    fn pairs(&self, o: &Bvh, tol: f64, f: &mut dyn FnMut(&[V3; 3], &[V3; 3]) -> bool) -> bool {
        let mut stack = vec![(0usize, 0usize)];
        while let Some((a, b)) = stack.pop() {
            let (na, nb) = (&self.nodes[a], &o.nodes[b]);
            if !na.b.near(&nb.b, tol) {
                continue;
            }
            match (na.right, nb.right) {
                (0, 0) => {
                    for ta in &self.tris[na.start..na.end] {
                        for tb in &o.tris[nb.start..nb.end] {
                            if Box3::of(&[*ta]).near(&Box3::of(&[*tb]), tol) && f(ta, tb) {
                                return true;
                            }
                        }
                    }
                }
                (ra, rb) if rb == 0 || (ra != 0 && na.end - na.start >= nb.end - nb.start) => {
                    stack.push((a + 1, b));
                    stack.push((ra, b));
                }
                (_, rb) => {
                    stack.push((a, b + 1));
                    stack.push((a, rb));
                }
            }
        }
        false
    }
}

fn tri_normal(t: &[V3; 3]) -> V3 {
    cross(sub(t[1], t[0]), sub(t[2], t[0]))
}

fn point_tri(p: V3, t: &[V3; 3]) -> f64 {
    let n = norm(tri_normal(t));
    let h = dot(sub(p, t[0]), n);
    let q = sub(p, mul(n, h));
    if len(n) > 0.0 && (0..3).all(|i| dot(cross(sub(t[(i + 1) % 3], t[i]), sub(q, t[i])), n) >= 0.0)
    {
        return h.abs();
    }
    (0..3)
        .map(|i| {
            let (a, e) = (t[i], sub(t[(i + 1) % 3], t[i]));
            let u = (dot(sub(p, a), e) / dot(e, e).max(1e-30)).clamp(0.0, 1.0);
            len(sub(p, add(a, mul(e, u))))
        })
        .fold(f64::INFINITY, f64::min)
}

fn seg_hits_tri(a: V3, b: V3, t: &[V3; 3]) -> bool {
    let n = tri_normal(t);
    let (da, db) = (dot(sub(a, t[0]), n), dot(sub(b, t[0]), n));
    if da * db > 0.0 || (da - db).abs() < 1e-30 {
        return false;
    }
    let p = add(a, mul(sub(b, a), da / (da - db)));
    (0..3).all(|i| dot(cross(sub(t[(i + 1) % 3], t[i]), sub(p, t[i])), n) >= 0.0)
}

fn seg_seg(p: V3, p2: V3, q: V3, q2: V3) -> f64 {
    let (d1, d2, w) = (sub(p2, p), sub(q2, q), sub(p, q));
    let (a, e, f) = (dot(d1, d1).max(1e-30), dot(d2, d2).max(1e-30), dot(d2, w));
    let (b, c) = (dot(d1, d2), dot(d1, w));
    let den = a * e - b * b;
    let mut s = if den > 1e-18 * a * e {
        ((b * f - c * e) / den).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let t = ((b * s + f) / e).clamp(0.0, 1.0);
    s = ((b * t - c) / a).clamp(0.0, 1.0);
    len(sub(add(p, mul(d1, s)), add(q, mul(d2, t))))
}

fn touching(a: &[V3; 3], b: &[V3; 3], tol: f64) -> bool {
    a.iter().any(|&p| point_tri(p, b) <= tol)
        || b.iter().any(|&p| point_tri(p, a) <= tol)
        || (0..3).any(|i| {
            let (p, p2) = (a[i], a[(i + 1) % 3]);
            seg_hits_tri(p, p2, b)
                || seg_hits_tri(b[i], b[(i + 1) % 3], a)
                || (0..3).any(|k| seg_seg(p, p2, b[k], b[(k + 1) % 3]) <= tol)
        })
}

/// Overlap area of two coplanar triangles facing the same way (visible
/// z-fighting); 0 when they are not coplanar within `tol`.
fn coplanar_overlap(a: &[V3; 3], b: &[V3; 3], tol: f64) -> f64 {
    let (na, nb) = (norm(tri_normal(a)), norm(tri_normal(b)));
    if dot(na, nb) < 0.99999 || b.iter().any(|&p| dot(sub(p, a[0]), na).abs() > tol) {
        return 0.0;
    }
    // Clip b against a's edges, then take the polygon area.
    let mut poly = b.to_vec();
    for i in 0..3 {
        let inward = cross(na, sub(a[(i + 1) % 3], a[i]));
        let side = |p: V3| dot(sub(p, a[i]), inward);
        let mut out = vec![];
        for k in 0..poly.len() {
            let (p, q) = (poly[k], poly[(k + 1) % poly.len()]);
            let (sp, sq) = (side(p), side(q));
            if sp >= 0.0 {
                out.push(p);
            }
            if sp * sq < 0.0 {
                out.push(add(p, mul(sub(q, p), sp / (sp - sq))));
            }
        }
        poly = out;
        if poly.len() < 3 {
            return 0.0;
        }
    }
    let s = (1..poly.len() - 1).fold([0.0; 3], |s, i| {
        add(s, cross(sub(poly[i], poly[0]), sub(poly[i + 1], poly[0])))
    });
    len(s) / 2.0
}

struct Topology {
    degenerate: usize,
    open_edges: usize,
    nonmanifold_edges: usize,
    flipped_edges: usize,
    inside_out: bool,
}

fn topology(p: &Part, size: f64) -> Topology {
    // Weld by position: split normals and UV seams are not holes.
    let q = (size * 1e-6).max(1e-9);
    let mut ids: HashMap<[i64; 3], u32> = HashMap::new();
    let mut edges: HashMap<(u32, u32), (u32, u32)> = HashMap::new();
    let (mut degenerate, mut volume, mut area) = (0, 0.0, 0.0);
    let c = p.tris[0][0];
    for t in &p.tris {
        let id = t.map(|v| {
            let next = ids.len() as u32;
            *ids.entry(v.map(|x| (x / q).round() as i64)).or_insert(next)
        });
        if id[0] == id[1] || id[1] == id[2] || id[0] == id[2] {
            degenerate += 1;
            continue;
        }
        volume += dot(sub(t[0], c), cross(sub(t[1], c), sub(t[2], c))) / 6.0;
        area += len(tri_normal(t)) / 2.0;
        for k in 0..3 {
            let (a, b) = (id[k], id[(k + 1) % 3]);
            let e = edges.entry((a.min(b), a.max(b))).or_default();
            if a < b {
                e.0 += 1
            } else {
                e.1 += 1
            }
        }
    }
    let count = |f: &dyn Fn(u32, u32) -> bool| edges.values().filter(|e| f(e.0, e.1)).count();
    let open_edges = count(&|a, b| a + b == 1);
    Topology {
        degenerate,
        open_edges,
        nonmanifold_edges: count(&|a, b| a + b > 2),
        flipped_edges: count(&|a, b| a + b == 2 && a != b),
        // A mirrored node flips winding in the file; renderers flip it back.
        // Two-sided sheets (leaves, painted signs) close around no volume and have no inside.
        inside_out: open_edges == 0
            && volume.abs() > 1e-4 * area.powf(1.5)
            && (volume < 0.0) != p.mirrored,
    }
}

fn root(g: &mut [usize], mut i: usize) -> usize {
    while g[i] != i {
        g[i] = g[g[i]];
        i = g[i];
    }
    i
}

/// Audit evaluated parts. `ground`: height of an implied floor, if any.
pub fn audit(
    parts: &[Part],
    instanced: &[(Part, u64)],
    tol: f64,
    ground: Option<f64>,
    max_tris: Option<u64>,
) -> Value {
    let boxes: Vec<Box3> = parts.iter().map(|p| Box3::of(&p.tris)).collect();
    let mut findings: Vec<Value> = vec![];
    let mut add_f = |kind: &str, sev: &str, node: &str, detail: Value| {
        findings.push(json!({"kind": kind, "severity": sev, "node": node, "detail": detail}));
    };
    let mut nodes = vec![];
    let protos = instanced.iter().map(|(p, c)| (p, Box3::of(&p.tris), *c));
    for (p, b, copies) in parts
        .iter()
        .zip(boxes.iter().copied())
        .filter(|(p, _)| !p.repeat)
        .map(|(p, b)| (p, b, p.copies))
        .chain(protos)
    {
        let ext = sub(b.hi, b.lo);
        if p.tris.iter().flatten().flatten().any(|x| !x.is_finite()) {
            add_f(
                "non_finite",
                "error",
                &p.name,
                json!("NaN or infinite positions"),
            );
            continue;
        }
        let t = topology(p, len(ext));
        if t.degenerate > 0 {
            add_f("degenerate_triangles", "warn", &p.name, json!(t.degenerate));
        }
        if t.nonmanifold_edges > 0 {
            add_f(
                "nonmanifold_edges",
                "warn",
                &p.name,
                json!(t.nonmanifold_edges),
            );
        }
        if t.flipped_edges > 0 {
            add_f(
                "inconsistent_winding",
                "warn",
                &p.name,
                json!(t.flipped_edges),
            );
        }
        if t.inside_out {
            add_f(
                "inside_out",
                "error",
                &p.name,
                json!("closed mesh with inward normals"),
            );
        }
        if t.open_edges > 0 {
            add_f("open_edges", "info", &p.name, json!(t.open_edges));
        }
        if p.missing_uv {
            add_f(
                "missing_uv",
                "error",
                &p.name,
                json!("textured material without TEXCOORD_0"),
            );
        }
        nodes.push(json!({"name": p.name, "triangles": p.tris.len(), "min": r3(b.lo), "max": r3(b.hi), "skinned": p.skinned, "copies": copies}));
    }
    let single: usize = parts.iter().map(|p| p.tris.len()).sum();
    let contacts = single <= CONTACT_LIMIT;

    // Skinned parts are in bind pose here, so they take no part in contact tests.
    let mut order: Vec<usize> = (0..parts.len())
        .filter(|&i| {
            contacts
                && !parts[i].skinned
                && boxes[i]
                    .lo
                    .iter()
                    .chain(&boxes[i].hi)
                    .all(|x| x.is_finite())
        })
        .collect();
    order.sort_by(|&a, &b| boxes[a].lo[0].total_cmp(&boxes[b].lo[0]));
    let mut bvh: BTreeMap<usize, Bvh> = BTreeMap::new();
    for &i in &order {
        bvh.insert(i, Bvh::new(&parts[i].tris));
    }
    let mut group: Vec<usize> = (0..parts.len()).collect();
    let mut tested = 0u64;
    for (k, &a) in order.iter().enumerate() {
        for &b in order[k + 1..]
            .iter()
            .take_while(|&&b| boxes[b].lo[0] <= boxes[a].hi[0] + tol)
        {
            if !boxes[a].near(&boxes[b], tol) {
                continue;
            }
            let same = parts[a].tris.len() == parts[b].tris.len()
                && (0..3).all(|i| {
                    (boxes[a].lo[i] - boxes[b].lo[i]).abs() < 1e-5
                        && (boxes[a].hi[i] - boxes[b].hi[i]).abs() < 1e-5
                });
            let (ra, rb) = (root(&mut group, a), root(&mut group, b));
            if same {
                add_f(
                    "duplicate",
                    "error",
                    &parts[a].name,
                    json!({"same_place_as": parts[b].name}),
                );
                group[ra] = rb;
                continue;
            }
            if ra != rb && bvh[&a].pairs(&bvh[&b], tol, &mut |x, y| touching(x, y, tol)) {
                group[ra] = rb;
            }
            if tested < PAIR_BUDGET {
                let (mut area, mut worst, mut spot) = (0.0, 0.0, [0.0; 3]);
                bvh[&a].pairs(&bvh[&b], 2e-4, &mut |x, y| {
                    let o = coplanar_overlap(x, y, 2e-4);
                    area += o;
                    if o > worst {
                        // Centre of the smaller triangle: it lies in or near the overlap.
                        let t = if len(tri_normal(x)) < len(tri_normal(y)) {
                            x
                        } else {
                            y
                        };
                        (worst, spot) = (o, mul(add(add(t[0], t[1]), t[2]), 1.0 / 3.0));
                    }
                    tested += 1;
                    tested >= PAIR_BUDGET
                });
                if area > 1e-5 {
                    add_f(
                        "z_fighting",
                        "error",
                        &parts[a].name,
                        json!({"with": parts[b].name, "area_m2": r(area, 5), "worst_at": r3(spot), "worst_m2": r(worst, 5)}),
                    );
                }
            }
        }
    }
    let footprint = |i: usize| {
        let e = sub(boxes[i].hi, boxes[i].lo);
        e[0] * e[2]
    };
    if let Some(&base) = order
        .iter()
        .max_by(|&&a, &&b| footprint(a).total_cmp(&footprint(b)))
    {
        let anchor = root(&mut group, base);
        let mut islands: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for &i in &order {
            islands.entry(root(&mut group, i)).or_default().push(i);
        }
        // Copies of one mesh that float alone make one finding, not one each.
        let mut alone: BTreeMap<&str, Vec<(f64, usize)>> = BTreeMap::new();
        for (g, members) in islands {
            let low = members
                .iter()
                .map(|&i| boxes[i].lo[1])
                .fold(f64::INFINITY, f64::min);
            if g == anchor || ground.is_some_and(|y| low <= y + tol) {
                continue;
            }
            let first = &parts[members[0]];
            if members.len() == 1 && first.copies > 1 {
                let mesh = first.name.rsplit_once('[').map_or("", |n| n.0);
                alone.entry(mesh).or_default().push((low, members[0]));
                continue;
            }
            let names: Vec<&str> = members
                .iter()
                .take(12)
                .map(|&i| parts[i].name.as_str())
                .collect();
            add_f(
                "floating",
                "warn",
                names[0],
                json!({"lowest_y": r(low, 4), "parts": members.len(), "names": names}),
            );
        }
        for (mesh, all) in alone {
            let &(low, i) = all.iter().min_by(|a, b| a.0.total_cmp(&b.0)).unwrap();
            add_f(
                "floating",
                "warn",
                mesh,
                json!({"lowest_y": r(low, 4), "copies_floating": all.len(), "copies": parts[i].copies, "lowest_copy": parts[i].name}),
            );
        }
    }
    let total = single as u64
        + instanced
            .iter()
            .map(|(p, c)| p.tris.len() as u64 * c)
            .sum::<u64>();
    if let Some(m) = max_tris.filter(|&m| total > m) {
        add_f(
            "over_budget",
            "error",
            "scene",
            json!({"triangles": total, "max": m}),
        );
    }
    let rank = |v: &Value| match v["severity"].as_str() {
        Some("error") => 0,
        Some("warn") => 1,
        _ => 2,
    };
    findings.sort_by_key(rank);
    nodes.sort_by_key(|n| std::cmp::Reverse(n["triangles"].as_u64()));
    json!({
        "pass": !findings.iter().any(|f| f["severity"] == "error"),
        "triangles": total,
        "parts": parts.len(),
        "instanced_parts": instanced.len(),
        "contact_pass": contacts,
        "coplanar_pass_complete": contacts && tested < PAIR_BUDGET,
        "findings": findings,
        "nodes": nodes,
    })
}

/// Triangles above which the contact and coplanar passes are skipped.
const CONTACT_LIMIT: usize = 12_000_000;

/// An instanced node and the local transforms of its copies.
type Copies = Option<(String, Vec<[f64; 16]>)>;

struct Found {
    name: String,
    /// Asset file, or None for a native mesh node.
    file: Option<String>,
    geometry: Value,
    skinned: bool,
    copies: u64,
    /// The instanced node and its copies' local transforms, when few enough to place.
    placed: Copies,
    /// Instanced, but the copies' places are unknown.
    hidden_offset: bool,
}

/// Nodes with up to this many copies take part in the contact tests.
const PLACE_LIMIT: u64 = 64;

/// Local transforms of fixed instances; None when they are animated, computed or not plain files.
fn placements(inst: &Value, count: u64) -> Option<Vec<[f64; 16]>> {
    if count == 0
        || count > PLACE_LIMIT
        || ["count", "take", "output"]
            .iter()
            .any(|k| !inst[*k].is_null())
    {
        return None;
    }
    let column = |key: &str, ty: &str, n: usize| -> Option<Vec<Vec<f64>>> {
        let b = &inst["attributes"][key];
        if b.is_null() {
            return Some(vec![]);
        }
        if b["type"] != ty || !b["stride"].is_null() {
            return None;
        }
        let body = std::fs::read(b["file"].as_str()?).ok()?;
        let at = b["offset"].as_u64().unwrap_or(0) as usize;
        let raw = body.get(at..at + count as usize * n * 4)?;
        let num = |c: &[u8; 4]| f32::from_le_bytes(*c) as f64;
        let all: Vec<f64> = raw.as_chunks::<4>().0.iter().map(num).collect();
        Some(all.chunks(n).map(<[f64]>::to_vec).collect())
    };
    let (t, q, s) = (
        column("TRANSLATION", "vec3", 3)?,
        column("ROTATION", "vec4", 4)?,
        column("SCALE", "vec3", 3)?,
    );
    let row = |i: usize| {
        let mut n = json!({});
        for (k, c) in [("translation", &t), ("rotation", &q), ("scale", &s)] {
            if let Some(v) = c.get(i) {
                n[k] = json!(v);
            }
        }
        Glb::local(&n)
    };
    Some((0..count as usize).map(row).collect())
}

/// Visible mesh and asset nodes, naming unnamed ones so `vork ask` can find them.
fn collect(
    nodes: &mut Value,
    (copies, placed, unknown): (u64, &Copies, bool),
    count: &mut usize,
    out: &mut Vec<Found>,
) {
    for n in nodes.as_array_mut().into_iter().flatten() {
        *count += 1;
        if n["visible"] == false || n["active"] == false {
            continue;
        }
        if n["name"].is_null() {
            n["name"] = json!(format!("unnamed_{count}"));
        }
        let col = n["instances"]["attributes"]
            .as_object()
            .and_then(|a| a.values().next())
            .cloned();
        let name = n["name"].as_str().unwrap_or("").to_string();
        let own = col.and_then(|c| c["count"].as_u64()).unwrap_or(0);
        let (copies, placed, unknown) = if n["instances"].is_null() {
            (copies, placed.clone(), unknown)
        } else if placed.is_none() && !unknown {
            let p = placements(&n["instances"], own);
            let lost = p.is_none();
            (own, p.map(|p| (name.clone(), p)), lost)
        } else {
            (copies * own, None, true) // instances inside instances: mesh checks only
        };
        let (kind, skinned) = (n["type"].as_str().unwrap_or(""), !n["skin"].is_null());
        let found = |file, geometry| Found {
            name,
            file,
            geometry,
            skinned,
            copies,
            hidden_offset: unknown,
            placed: placed.clone(),
        };
        if kind == "asset" {
            out.push(found(n["file"].as_str().map(String::from), Value::Null));
        } else if !n["geometry"].is_null() {
            out.push(found(None, n["geometry"].clone()));
        }
        if !n["children"].is_null() {
            collect(&mut n["children"], (copies, &placed, unknown), count, out);
        }
    }
}

/// Instance columns may name an entry of the scene's buffer table.
fn inline_counts(nodes: &mut Value, buffers: &Value) {
    for n in nodes.as_array_mut().into_iter().flatten() {
        // Indexing a mutable value would insert the missing keys.
        if let Some(a) = n
            .pointer_mut("/instances/attributes")
            .and_then(Value::as_object_mut)
        {
            for v in a.values_mut() {
                if let Some(b) = v.as_str().map(|k| buffers[k].clone()) {
                    *v = b;
                }
            }
        }
        if !n["children"].is_null() {
            inline_counts(&mut n["children"], buffers);
        }
    }
}

/// Relative paths must survive the move to a temporary folder.
fn absolute_files(v: &mut Value, dir: &Path) {
    match v {
        Value::Object(o) => {
            for (k, x) in o.iter_mut() {
                match x.as_str() {
                    Some(f) if k == "file" && Path::new(f).is_relative() => *x = json!(dir.join(f)),
                    Some(_) => {}
                    None => absolute_files(x, dir),
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| absolute_files(x, dir)),
        _ => {}
    }
}

fn vork_json(cmd: &[&str], stdin: Option<&str>) -> Result<Value, String> {
    let res = run_cli(cmd, stdin, 600)?;
    if res["returncode"] != 0 {
        return Err(format!(
            "vork {} failed: {}",
            cmd[0],
            res["stderr"].as_str().unwrap_or("")
        ));
    }
    Ok(serde_json::from_str(res["stdout"].as_str().unwrap_or("")).unwrap_or(Value::Null))
}

fn placed(p: Part, m: &[f64; 16], name: String) -> Part {
    Part {
        name,
        tris: p.tris.iter().map(|t| t.map(|v| m_point(m, v))).collect(),
        mirrored: p.mirrored != (m_det(m) < 0.0),
        ..p
    }
}

/// Everything visible, in world space. Native geometry is built by vork: each
/// mesh is repeated without material or transform under one group, and only
/// that group is exported, so textures, lights and assets cannot refuse it.
/// Instanced parts come back separately as (part, copies).
type Scene = (Vec<Part>, Vec<(Part, u64)>, Vec<String>);
fn read_scene(scene: &str, tmp: &Path, at: f64, only: Option<&str>) -> Result<Scene, String> {
    const GROUP: &str = "vork_audit_group";
    let src = std::fs::canonicalize(scene).map_err(|e| format!("{scene}: {e}"))?;
    let body = std::fs::read_to_string(&src).map_err(|e| format!("{scene}: {e}"))?;
    let mut v: Value = serde_json::from_str(body.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("{scene}: {e}"))?;
    let dir = src.parent().unwrap_or(Path::new("."));
    // vork and GLTF readers want plain paths, not \\?\ ones.
    let dir = dir
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();
    absolute_files(&mut v, Path::new(&dir));
    let buffers = v["buffers"].clone();
    inline_counts(&mut v["nodes"], &buffers);
    let mut found = vec![];
    collect(&mut v["nodes"], (1, &None, false), &mut 0, &mut found);
    if let Some(n) = only {
        found.retain(|f| f.name == n);
    }
    if found.is_empty() {
        return Err("no visible mesh or asset nodes to audit".into());
    }
    let mut group = vec![];
    for (i, f) in found.iter().enumerate().filter(|(_, f)| f.file.is_none()) {
        group.push(json!({"type": "mesh", "name": format!("{GROUP}_{i}"), "geometry": f.geometry}));
    }
    let native = !group.is_empty();
    v["nodes"]
        .as_array_mut()
        .ok_or("scene needs a top-level nodes list")?
        .push(json!({"type": "node", "name": GROUP, "children": group}));
    let file = tmp.join("scene.json").to_string_lossy().to_string();
    std::fs::write(&file, v.to_string()).map_err(|e| e.to_string())?;
    let ask = |n: &str| json!({"node": n, "read": "transform", "at": at});
    // One transform per node, then one for the instanced node above it.
    let q: Vec<Value> = found
        .iter()
        .map(|f| ask(&f.name))
        .chain(
            found
                .iter()
                .map(|f| ask(f.placed.as_ref().map_or(&f.name, |p| &p.0))),
        )
        .collect();
    let world = vork_json(&["ask", &file, "-"], Some(&json!(q).to_string()))?;
    let glb = tmp.join("scene.glb");
    let mut meshes: HashMap<String, Part> = HashMap::new();
    let (mut parts, mut instanced, mut notes) = (vec![], vec![], vec![]);
    if native {
        vork_json(
            &[
                "export",
                &file,
                "--out",
                &glb.to_string_lossy(),
                "--root",
                GROUP,
                "--at",
                &at.to_string(),
            ],
            None,
        )?;
        let (p, n) = Glb::read(&glb)?.parts()?;
        meshes.extend(p.into_iter().map(|p| (p.name.clone(), p)));
        notes.extend(n);
    }
    for (i, f) in found.iter().enumerate() {
        let matrix = |i: usize| -> Result<[f64; 16], String> {
            world[i]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_f64).collect::<Vec<_>>())
                .and_then(|a| a.try_into().ok())
                .ok_or(format!("no world transform for {}", f.name))
        };
        let m = matrix(i)?;
        let own = match &f.file {
            None => match meshes.remove(&format!("{GROUP}_{i}")) {
                Some(p) => vec![placed(
                    Part {
                        skinned: f.skinned,
                        ..p
                    },
                    &m,
                    f.name.clone(),
                )],
                None => {
                    notes.push(format!(
                        "{}: exported without triangles, not audited",
                        f.name
                    ));
                    vec![]
                }
            },
            Some(a) => match Glb::read(Path::new(a)).and_then(|g| g.parts()) {
                Ok((p, n)) => {
                    notes.extend(n.iter().map(|n| format!("{}/{n}", f.name)));
                    p.into_iter()
                        .map(|p| {
                            let name = format!("{}/{}", f.name, p.name);
                            placed(p, &m, name)
                        })
                        .collect()
                }
                Err(e) => {
                    notes.push(format!("{}: not audited, {e}", f.name));
                    vec![]
                }
            },
        };
        // `own` sits where the node would be without instances: move it to each copy.
        let parent = matrix(found.len() + i)?;
        let moves = f
            .placed
            .as_ref()
            .zip(m_inv(&parent))
            .map(|((_, all), inv)| {
                all.iter()
                    .map(|c| m_mul(&m_mul(&parent, c), &inv))
                    .collect::<Vec<_>>()
            });
        if let Some(moves) = moves {
            for p in own {
                for (k, c) in moves.iter().enumerate() {
                    let name = if f.copies == 1 {
                        p.name.clone()
                    } else {
                        format!("{}[{k}]", p.name)
                    };
                    let mut q = placed(p.clone(), c, name);
                    (q.copies, q.repeat) = (f.copies, k > 0);
                    parts.push(q);
                }
            }
        } else if f.copies == 1 && !f.hidden_offset {
            parts.extend(own);
        } else {
            instanced.extend(own.into_iter().map(|p| (p, f.copies)));
        }
    }
    Ok((parts, instanced, notes))
}

pub fn tool(args: &Map<String, Value>) -> Result<Value, String> {
    let scene = args
        .get("scene")
        .and_then(Value::as_str)
        .ok_or("scene is required")?;
    let tol = args
        .get("contact_tol")
        .and_then(Value::as_f64)
        .unwrap_or(0.005);
    if !(0.0..=1.0).contains(&tol) {
        return Err("contact_tol must be 0 to 1 metres".into());
    }
    let lower = scene.to_lowercase();
    let (parts, instanced, notes) = if lower.ends_with(".glb") || lower.ends_with(".gltf") {
        let (p, n) = Glb::read(Path::new(scene))?.parts()?;
        (p, vec![], n)
    } else {
        static RUN: AtomicU32 = AtomicU32::new(0);
        let id = RUN.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("vork_audit_{}_{id}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let at = args.get("at").and_then(Value::as_f64).unwrap_or(0.0);
        let res = read_scene(scene, &dir, at, args.get("node").and_then(Value::as_str));
        let _ = std::fs::remove_dir_all(&dir);
        res?
    };
    let mut rep = audit(
        &parts,
        &instanced,
        tol,
        args.get("ground").and_then(Value::as_f64),
        args.get("max_triangles").and_then(Value::as_u64),
    );
    rep["notes"] = json!(notes);
    if let Some(b) = args.get("baseline").and_then(Value::as_str) {
        let old: Value =
            serde_json::from_str(&std::fs::read_to_string(b).map_err(|e| format!("{b}: {e}"))?)
                .map_err(|e| format!("{b}: {e}"))?;
        let key = |f: &Value| format!("{}|{}", f["kind"], f["node"]);
        let list = |v: &Value| v["findings"].as_array().cloned().unwrap_or_default();
        let (o, n) = (list(&old), list(&rep));
        let miss = |a: &[Value], b: &[Value]| -> Vec<Value> {
            a.iter()
                .filter(|f| !b.iter().any(|g| key(g) == key(f)))
                .cloned()
                .collect()
        };
        rep["baseline"] = json!({
            "triangles_before": old["triangles"], "parts_before": old["parts"],
            "new_findings": miss(&n, &o), "fixed_findings": miss(&o, &n),
        });
    }
    if let Some(p) = args.get("report").and_then(Value::as_str) {
        std::fs::write(p, serde_json::to_string_pretty(&rep).unwrap())
            .map_err(|e| format!("{p}: {e}"))?;
    }
    // The reply stays short; the report file holds everything.
    for k in ["findings", "nodes"] {
        let a = rep[k].as_array_mut().unwrap();
        let (n, cap) = (a.len(), if k == "nodes" { 20 } else { 60 });
        if n > cap {
            a.truncate(cap);
            rep[format!("{k}_total")] = json!(n);
        }
    }
    Ok(text(&rep))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube(name: &str, c: V3, s: V3) -> Part {
        let v =
            |i: usize| [0, 1, 2].map(|k| c[k] + s[k] * if i >> k & 1 == 1 { 0.5 } else { -0.5 });
        let quads = [
            [0, 4, 6, 2],
            [1, 3, 7, 5],
            [0, 1, 5, 4],
            [2, 6, 7, 3],
            [0, 2, 3, 1],
            [4, 5, 7, 6],
        ];
        let tris = quads
            .iter()
            .flat_map(|q| [[v(q[0]), v(q[1]), v(q[2])], [v(q[0]), v(q[2]), v(q[3])]])
            .collect();
        Part {
            name: name.into(),
            tris,
            skinned: false,
            missing_uv: false,
            copies: 1,
            repeat: false,
            mirrored: false,
        }
    }
    fn kinds(v: &Value) -> Vec<(String, String)> {
        v["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                (
                    f["kind"].as_str().unwrap().into(),
                    f["node"].as_str().unwrap().into(),
                )
            })
            .collect()
    }

    #[test]
    fn clean_stack_passes() {
        let floor = cube("floor", [0.0, -0.5, 0.0], [10.0, 1.0, 10.0]);
        let v = audit(
            &[
                floor,
                cube("a", [0.0, 0.5, 0.0], [1.0; 3]),
                cube("b", [0.2, 1.5, 0.0], [1.0; 3]),
            ],
            &[],
            0.005,
            None,
            None,
        );
        assert_eq!(kinds(&v), vec![], "{v}");
        assert_eq!(v["pass"], true);
    }

    #[test]
    fn finds_defects() {
        let floor = cube("floor", [0.0, -0.5, 0.0], [10.0, 1.0, 10.0]);
        let hover = cube("hover", [3.0, 0.6, 0.0], [1.0; 3]);
        let (a, b) = (
            cube("a", [0.0, 0.5, 0.0], [1.0; 3]),
            cube("b", [0.0, 0.5, 0.0], [1.0; 3]),
        );
        let sunk = cube("sunk", [-3.0, -0.5, 0.0], [1.0; 3]); // top face level with the floor
        let mut inv = cube("inv", [0.0, 0.5, 3.0], [1.0; 3]);
        inv.tris.iter_mut().for_each(|t| t.swap(0, 1));
        // A leaf drawn from both sides, rounded so that it holds a sliver of negative volume.
        let mut leaf = cube("leaf", [0.0, 0.5, 4.5], [1.0, 1.0, 1e-6]);
        leaf.tris.iter_mut().for_each(|t| t.swap(0, 1));
        let mut open = cube("open", [0.0, 0.5, -3.0], [1.0; 3]);
        open.tris.pop();
        let k = kinds(&audit(
            &[floor, hover, a, b, sunk, inv, leaf, open],
            &[],
            0.005,
            None,
            Some(10),
        ));
        for want in [
            ("floating", "hover"),
            ("inside_out", "inv"),
            ("open_edges", "open"),
            ("over_budget", "scene"),
        ] {
            assert!(
                k.contains(&(want.0.into(), want.1.into())),
                "{want:?} missing in {k:?}"
            );
        }
        assert_eq!(k.iter().filter(|f| f.0 == "inside_out").count(), 1, "{k:?}");
        assert!(k.iter().any(|f| f.0 == "duplicate"));
        assert!(k.iter().any(|f| f.0 == "z_fighting"));
        assert_eq!(k.iter().filter(|f| f.0 == "floating").count(), 1, "{k:?}");
    }

    #[test]
    fn instances_stand_where_their_buffers_say() {
        let dir = std::env::temp_dir().join(format!("vork_audit_inst_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("t.bin");
        let raw: Vec<u8> = [5.0f32, 0.0, 0.0, 9.0, 1.0, 0.0]
            .iter()
            .flat_map(|x| x.to_le_bytes())
            .collect();
        std::fs::write(&file, raw).unwrap();
        let column = json!({"file": file, "offset": 0, "type": "vec3", "count": 2});
        let mut nodes = json!([{"name": "i", "instances": {"attributes": {"TRANSLATION": column}},
            "children": [{"name": "c", "type": "asset", "file": "x.glb"}]},
            {"name": "sim", "instances": {"take": "t", "attributes": {}},
            "children": [{"name": "d", "type": "asset", "file": "x.glb"}]}]);
        let mut out = vec![];
        collect(&mut nodes, (1, &None, false), &mut 0, &mut out);
        let (name, all) = out[0].placed.clone().unwrap();
        assert_eq!((name.as_str(), all.len(), out[0].copies), ("i", 2, 2));
        assert_eq!(m_pos(&all[1]), [9.0, 1.0, 0.0]);
        assert!(out[1].placed.is_none() && out[1].hidden_offset);
        let back = m_mul(&all[1], &m_inv(&all[1]).unwrap());
        assert!(back.iter().zip(IDENTITY).all(|(a, b)| (a - b).abs() < 1e-9));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

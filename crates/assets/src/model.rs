//! Block model files -> quads in pixel units (0..16), with element rotation, variant rotation and uvlock.
use crate::source::{asset_path, full_id, Reader, Sources};
use rayon::prelude::*;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use vc_core::Dir;

/// A quad before texture layers exist. pos and uv in pixels (0..16).
#[derive(Clone, Debug)]
pub struct Quad {
    pub pos: [[f32; 3]; 4],
    pub uv: [[f32; 2]; 4],
    pub tex: String,
    pub tintindex: Option<i32>,
    pub cull: Option<Dir>,
    pub face: Dir,
    pub shade: bool,
}

pub struct Model { elements: Vec<Value>, textures: HashMap<String, String> }

/// Loads the named models and all their parents.
pub fn load_models(src: &Sources, roots: HashSet<String>) -> HashMap<String, Model> {
    let mut raw: HashMap<String, Value> = HashMap::new();
    let mut wave: Vec<String> = roots.iter().cloned().collect();
    while !wave.is_empty() {
        let got: Vec<(String, Value)> = wave.par_iter()
            .map_init(|| src.reader(), |r: &mut Reader, id| (id.clone(), r.json(&asset_path(id, "models", ".json")).unwrap_or(Value::Null)))
            .collect();
        let mut next = HashSet::new();
        for (id, v) in got {
            if let Some(p) = v.get("parent").and_then(|p| p.as_str()) {
                if !p.starts_with("builtin/") { next.insert(full_id(p)); }
            }
            raw.insert(id, v);
        }
        wave = next.into_iter().filter(|m| !raw.contains_key(m)).collect();
    }
    roots.into_iter().map(|id| {
        let mut textures = HashMap::new();
        let mut elements = Vec::new();
        let mut cur = Some(id.clone());
        let mut depth = 0;
        while let Some(c) = cur.take() {
            let Some(v) = raw.get(&c) else { break };
            if let Some(t) = v.get("textures").and_then(|t| t.as_object()) {
                for (k, val) in t {
                    let s = val.as_str().or_else(|| val.get("sprite").and_then(|s| s.as_str()));
                    if let Some(s) = s { textures.entry(k.clone()).or_insert_with(|| s.to_string()); }
                }
            }
            if elements.is_empty() {
                if let Some(e) = v.get("elements").and_then(|e| e.as_array()) { elements = e.clone(); }
            }
            depth += 1;
            if depth < 32 { cur = v.get("parent").and_then(|p| p.as_str()).map(full_id); }
        }
        (id, Model { elements, textures })
    }).collect()
}

impl Model {
    fn texture<'a>(&'a self, mut key: &'a str) -> String {
        for _ in 0..16 {
            let k = key.strip_prefix('#').unwrap_or(key);
            match self.textures.get(k) {
                Some(v) if v.starts_with('#') => key = v,
                Some(v) => return full_id(v),
                None => break,
            }
        }
        "missing".into()
    }
}

pub fn parse_dir(s: &str) -> Option<Dir> {
    Some(match s { "down" | "bottom" => Dir::Down, "up" => Dir::Up, "north" => Dir::North, "south" => Dir::South, "west" => Dir::West, "east" => Dir::East, _ => return None })
}

/// The four corners of a box side, seen from outside: top left, bottom left, bottom right, top right.
pub fn corners(d: Dir, f: [f32; 3], t: [f32; 3]) -> [[f32; 3]; 4] {
    let ([x0, y0, z0], [x1, y1, z1]) = (f, t);
    match d {
        Dir::North => [[x1, y1, z0], [x1, y0, z0], [x0, y0, z0], [x0, y1, z0]],
        Dir::South => [[x0, y1, z1], [x0, y0, z1], [x1, y0, z1], [x1, y1, z1]],
        Dir::West => [[x0, y1, z0], [x0, y0, z0], [x0, y0, z1], [x0, y1, z1]],
        Dir::East => [[x1, y1, z1], [x1, y0, z1], [x1, y0, z0], [x1, y1, z0]],
        Dir::Up => [[x0, y1, z0], [x0, y1, z1], [x1, y1, z1], [x1, y1, z0]],
        Dir::Down => [[x0, y0, z1], [x0, y0, z0], [x1, y0, z0], [x1, y0, z1]],
    }
}

/// Minecraft's default cube uv of a point on the side `d`.
fn def_uv(d: Dir, p: [f32; 3]) -> [f32; 2] {
    let [x, y, z] = p;
    match d {
        Dir::Down => [x, 16. - z], Dir::Up => [x, z],
        Dir::North => [16. - x, 16. - y], Dir::South => [x, 16. - y],
        Dir::West => [z, 16. - y], Dir::East => [16. - z, 16. - y],
    }
}
fn def_point(d: Dir, [u, v]: [f32; 2]) -> [f32; 3] {
    match d {
        Dir::Down => [u, 0., 16. - v], Dir::Up => [u, 16., v],
        Dir::North => [16. - u, 16. - v, 0.], Dir::South => [u, 16. - v, 16.],
        Dir::West => [0., 16. - v, u], Dir::East => [16., 16. - v, 16. - u],
    }
}

fn vec3(v: Option<&Value>, or: [f32; 3]) -> [f32; 3] {
    let mut o = or;
    if let Some(a) = v.and_then(|v| v.as_array()) {
        for i in 0..3 { if let Some(n) = a.get(i).and_then(|n| n.as_f64()) { o[i] = n as f32; } }
    }
    o
}

/// Right handed rotation of `p` about `axis` (0 x, 1 y, 2 z) through `o`.
fn turn(p: [f32; 3], o: [f32; 3], axis: usize, sin: f32, cos: f32) -> [f32; 3] {
    let (a, b) = ((axis + 1) % 3, (axis + 2) % 3);
    let (u, v) = (p[a] - o[a], p[b] - o[b]);
    let mut q = p;
    q[a] = o[a] + u * cos - v * sin;
    q[b] = o[b] + u * sin + v * cos;
    q
}

pub fn normal(p: &[[f32; 3]; 4]) -> [f32; 3] {
    let e = |i: usize, j: usize| [p[j][0] - p[i][0], p[j][1] - p[i][1], p[j][2] - p[i][2]];
    // diagonals: also right for quads with two corners touching
    let (a, b) = (e(0, 2), e(1, 3));
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
pub fn nearest_dir(n: [f32; 3]) -> Dir {
    let mut best = (Dir::Up, f32::MIN);
    for d in [Dir::Down, Dir::Up, Dir::North, Dir::South, Dir::West, Dir::East] {
        let v = d.normal();
        let s = n[0] * v[0] as f32 + n[1] * v[1] as f32 + n[2] * v[2] as f32;
        if s > best.1 + 1e-4 { best = (d, s); }
    }
    best.0
}

/// Rotate the start corner of an axis aligned quad to the canonical top left of its side.
fn canonical(q: &mut Quad) {
    let n = normal(&q.pos);
    let axis = match q.face { Dir::Down | Dir::Up => 1, Dir::North | Dir::South => 2, _ => 0 };
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if len < 1e-6 || n[axis].abs() < len * 0.999 { return; }
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in &q.pos { for i in 0..3 { lo[i] = lo[i].min(p[i]); hi[i] = hi[i].max(p[i]); } }
    let first = corners(q.face, lo, hi)[0];
    if let Some(k) = q.pos.iter().position(|p| (0..3).all(|i| (p[i] - first[i]).abs() < 1e-3)) {
        q.pos.rotate_left(k);
        q.uv.rotate_left(k);
    }
}

/// Quads of one model turned by a blockstate variant (degrees, multiples of 90).
pub fn bake(m: &Model, rx: i32, ry: i32, rz: i32, uvlock: bool) -> Vec<Quad> {
    let mut out = Vec::new();
    for e in &m.elements {
        let from = vec3(e.get("from"), [0.; 3]);
        let to = vec3(e.get("to"), [16.; 3]);
        let shade = e.get("shade").and_then(|s| s.as_bool()).unwrap_or(true);
        let Some(faces) = e.get("faces").and_then(|f| f.as_object()) else { continue };
        // element rotation: one axis + angle, or (newer format) x / y / z
        let mut turns: Vec<(usize, f32)> = Vec::new();
        let (mut origin, mut rescale) = ([8.0f32; 3], false);
        if let Some(r) = e.get("rotation") {
            origin = vec3(r.get("origin"), origin);
            rescale = r.get("rescale").and_then(|v| v.as_bool()).unwrap_or(false);
            if let Some(a) = r.get("axis").and_then(|a| a.as_str()) {
                let axis = match a { "x" => 0, "y" => 1, _ => 2 };
                turns.push((axis, r.get("angle").and_then(|a| a.as_f64()).unwrap_or(0.) as f32));
            } else {
                for (axis, k) in ["x", "y", "z"].iter().enumerate() {
                    if let Some(a) = r.get(*k).and_then(|a| a.as_f64()) { turns.push((axis, a as f32)); }
                }
            }
        }
        for d in Dir::ALL {
            let key = ["down", "up", "north", "south", "west", "east"][d as usize];
            let Some(f) = faces.get(key).or_else(|| if d == Dir::Down { faces.get("bottom") } else { None }) else { continue };
            let mut pos = corners(d, from, to);
            // a side with no area (flat element seen edge on) draws nothing
            let n = normal(&pos);
            if n.iter().all(|c| c.abs() < 1e-6) { continue; }
            let [u1, v1, u2, v2] = match f.get("uv").and_then(|u| u.as_array()) {
                Some(a) if a.len() == 4 => std::array::from_fn(|i| a[i].as_f64().unwrap_or(0.) as f32),
                _ => {
                    let a = def_uv(d, corners(d, from, to)[0]);
                    let b = def_uv(d, corners(d, from, to)[2]);
                    [a[0], a[1], b[0], b[1]]
                }
            };
            let rect = [[u1, v1], [u1, v2], [u2, v2], [u2, v1]];
            let r = (f.get("rotation").and_then(|r| r.as_i64()).unwrap_or(0) / 90).rem_euclid(4) as usize;
            let mut uv: [[f32; 2]; 4] = std::array::from_fn(|i| rect[(i + r) % 4]);

            for &(axis, deg) in &turns {
                let (s, c) = deg.to_radians().sin_cos();
                for p in &mut pos {
                    *p = turn(*p, origin, axis, s, c);
                    if rescale {
                        let k = 1.0 / s.abs().max(c.abs());
                        for i in 0..3 { if i != axis { p[i] = origin[i] + (p[i] - origin[i]) * k; } }
                    }
                }
            }
            if uvlock && (rx | ry | rz) != 0 {
                let nd = spin_dir(d, rx, ry, rz);
                for t in &mut uv { *t = def_uv(nd, spin_point(def_point(d, *t), rx, ry, rz)); }
            }
            for p in &mut pos { *p = spin_point(*p, rx, ry, rz); }
            let cull = f.get("cullface").and_then(|c| c.as_str()).and_then(parse_dir).map(|d| spin_dir(d, rx, ry, rz));
            let mut q = Quad {
                pos, uv,
                tex: m.texture(f.get("texture").and_then(|t| t.as_str()).unwrap_or("missing")),
                tintindex: f.get("tintindex").and_then(|t| t.as_i64()).filter(|&t| t >= 0).map(|t| t as i32),
                cull, face: nearest_dir(normal(&pos)), shade,
            };
            canonical(&mut q);
            out.push(q);
        }
    }
    out
}

/// A quad set as cube sides: (turns | mirror << 2) per Dir, or None if it is not exactly a full textured cube.
pub fn as_cube(quads: &[Quad]) -> Option<[(usize, u8); 6]> {
    if quads.len() != 6 { return None; }
    let mut out = [None; 6];
    const BASE: [[f32; 2]; 4] = [[0., 0.], [0., 16.], [16., 16.], [16., 0.]];
    for (qi, q) in quads.iter().enumerate() {
        if !q.shade || q.cull.is_some_and(|c| c != q.face) { return None; }
        let want = corners(q.face, [0.; 3], [16.; 3]);
        if (0..4).any(|i| (0..3).any(|k| (q.pos[i][k] - want[i][k]).abs() > 1e-3)) { return None; }
        let rot = (0..8u8).find(|r| (0..4).all(|i| {
            let mut b = BASE[(i + (*r & 3) as usize) % 4];
            if r & 4 != 0 { b[0] = 16. - b[0]; }
            (b[0] - q.uv[i][0]).abs() < 1e-3 && (b[1] - q.uv[i][1]).abs() < 1e-3
        }))?;
        if out[q.face as usize].replace((qi, rot)).is_some() { return None; }
    }
    Some(std::array::from_fn(|i| out[i].unwrap()))
}

/// Variant rotation, x then y then z, in quarter turns given as degrees: y turns north to east, x turns up to north.
fn spin_point(mut p: [f32; 3], rx: i32, ry: i32, rz: i32) -> [f32; 3] {
    for (axis, deg) in [(0, rx), (1, ry), (2, rz)] {
        if deg != 0 {
            let (s, c) = (-(deg as f32)).to_radians().sin_cos();
            p = turn(p, [8.; 3], axis, s.round(), c.round());
        }
    }
    p
}
fn spin_dir(d: Dir, rx: i32, ry: i32, rz: i32) -> Dir {
    let v = d.normal();
    let p = spin_point([8. + v[0] as f32, 8. + v[1] as f32, 8. + v[2] as f32], rx, ry, rz);
    nearest_dir([p[0] - 8., p[1] - 8., p[2] - 8.])
}
/// Turn finished quads like a blockstate variant does.
pub fn spin(q: &mut [Quad], rx: i32, ry: i32) {
    for quad in q {
        for p in &mut quad.pos { *p = spin_point(*p, rx, ry, 0); }
        quad.face = nearest_dir(normal(&quad.pos));
        canonical(quad);
    }
}

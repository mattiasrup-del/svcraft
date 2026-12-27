//! Texture layers: PNG decode, resample to 16x16, animation, alpha-aware mips.
use crate::source::{asset_path, Reader, Sources};
use rayon::prelude::*;
use std::collections::HashMap;
use vc_core::{Animation, Layer, TextureSet};

pub struct Image { pub w: usize, pub h: usize, pub px: Vec<u8> }

impl Image {
    pub fn decode(bytes: &[u8]) -> Option<Image> {
        let mut d = png::Decoder::new(std::io::Cursor::new(bytes));
        d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut r = d.read_info().ok()?;
        let mut buf = vec![0; r.output_buffer_size()?];
        let info = r.next_frame(&mut buf).ok()?;
        buf.truncate(info.buffer_size());
        let px = match info.color_type {
            png::ColorType::Rgba => buf,
            png::ColorType::Rgb => buf.chunks_exact(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
            png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::GrayscaleAlpha => buf.chunks_exact(2).flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
            png::ColorType::Indexed => return None,
        };
        Some(Image { w: info.width as usize, h: info.height as usize, px })
    }
    pub fn get(&self, x: usize, y: usize) -> [u8; 4] {
        let i = (y.min(self.h - 1) * self.w + x.min(self.w - 1)) * 4;
        self.px[i..i + 4].try_into().unwrap()
    }
    pub fn crop(&self, x: usize, y: usize, w: usize, h: usize) -> Image {
        let mut px = Vec::with_capacity(w * h * 4);
        for j in 0..h { for i in 0..w { px.extend_from_slice(&self.get(x + i, y + j)); } }
        Image { w, h, px }
    }
    /// To 16x16: box filter down, nearest up.
    pub fn to16(&self) -> Vec<u8> {
        if self.w == 16 && self.h == 16 { return self.px.clone(); }
        let mut out = Vec::with_capacity(1024);
        for y in 0..16 {
            for x in 0..16 {
                let (x0, y0) = (x * self.w / 16, y * self.h / 16);
                let (x1, y1) = (((x + 1) * self.w / 16).max(x0 + 1), ((y + 1) * self.h / 16).max(y0 + 1));
                let mut block = Vec::new();
                for j in y0..y1 { for i in x0..x1 { block.push(self.get(i, j)); } }
                out.extend_from_slice(&average(&block));
            }
        }
        out
    }
}

/// Mean colour in linear light, weighted by alpha so clear texels do not darken the edges.
fn average(px: &[[u8; 4]]) -> [u8; 4] {
    let lin = |c: u8| { let c = c as f32 / 255.; c * c };
    let (mut rgb, mut plain, mut a) = ([0f32; 3], [0f32; 3], 0f32);
    for p in px {
        let w = p[3] as f32 / 255.;
        for k in 0..3 { rgb[k] += lin(p[k]) * w; plain[k] += lin(p[k]); }
        a += w;
    }
    let n = px.len() as f32;
    let out = |k: usize| ((if a > 0. { rgb[k] / a } else { plain[k] / n }).sqrt() * 255. + 0.5) as u8;
    [out(0), out(1), out(2), (a / n * 255. + 0.5) as u8]
}

/// Level 0 plus 8, 4, 2, 1. For cutout textures the alpha of each level is rescaled so that the share of texels
/// passing a 0.5 alpha test stays that of level 0 (leaves do not thin out in the distance).
pub fn mips(base: &[u8], cutout: bool) -> [Vec<u8>; 5] {
    let cover = base.chunks_exact(4).filter(|p| p[3] >= 128).count() as f32 / 256.;
    let mut out: [Vec<u8>; 5] = Default::default();
    out[0] = base.to_vec();
    let mut raw: Vec<u8> = base.to_vec(); // unscaled chain
    let mut size = 16;
    for level in 1..5 {
        let half = size / 2;
        let mut next = Vec::with_capacity(half * half * 4);
        for y in 0..half {
            for x in 0..half {
                let at = |i: usize, j: usize| -> [u8; 4] { let o = (j * size + i) * 4; raw[o..o + 4].try_into().unwrap() };
                next.extend_from_slice(&average(&[at(2 * x, 2 * y), at(2 * x + 1, 2 * y), at(2 * x, 2 * y + 1), at(2 * x + 1, 2 * y + 1)]));
            }
        }
        let mut scaled = next.clone();
        if cutout {
            let n = half * half;
            let mut k = (cover * n as f32).round() as usize;
            if k == 0 && cover > 0.3 { k = 1; }
            // the k most opaque texels pass the test; equal alphas are picked in a scattered order
            let mut order: Vec<usize> = (0..n).collect();
            order.sort_by_key(|&i| (255 - next[i * 4 + 3], (i as u32 + 1).wrapping_mul(0x9E37_79B9)));
            for (rank, &i) in order.iter().enumerate() {
                let a = &mut scaled[i * 4 + 3];
                *a = if rank < k { (*a).max(128) } else { (*a).min(127) };
            }
        }
        out[level] = scaled;
        raw = next;
        size = half;
    }
    out
}

pub fn classify(frames: &[Vec<u8>]) -> Layer {
    let mut l = Layer::Solid;
    for p in frames.iter().flat_map(|f| f.chunks_exact(4)) {
        match p[3] { 255 => {} 0 => l = Layer::Cutout, _ => return Layer::Translucent }
    }
    l
}

/// A rectangle of an entity texture used as one side of a box: "gen:<texture id>|x,y,w,h|<op>|<base width>".
/// op: 0 none, 1 flip v, 2 flip u, 3 half turn, 4 quarter clockwise, 5 quarter counter clockwise.
pub fn gen_name(src: &str, r: [usize; 4], op: u8, base_w: usize) -> String {
    format!("gen:{src}|{},{},{},{}|{op}|{base_w}", r[0], r[1], r[2], r[3])
}
/// Pixel size of a generated side after `op`.
pub fn gen_size(r: [usize; 4], op: u8) -> (usize, usize) { if op >= 4 { (r[3], r[2]) } else { (r[2], r[3]) } }

fn cut(r: &mut Reader, spec: &str) -> Option<Vec<u8>> {
    let mut parts = spec.split('|');
    let parse = |s: &str| s.parse::<usize>().ok();
    let srcs = parts.next()?;
    let rect: Vec<usize> = parts.next()?.split(',').filter_map(parse).collect();
    let op: u8 = parts.next()?.parse().ok()?;
    let base_w = parse(parts.next()?)?;
    // "a+b" composites b (with its own rect) over a, for the shulker sides
    if srcs == "shulker" { return None; }
    let img = Image::decode(&r.get(&asset_path(srcs, "textures", ".png"))?)?;
    let s = img.w as f32 / base_w as f32;
    let sc = |v: usize| (v as f32 * s).round() as usize;
    let c = img.crop(sc(rect[0]), sc(rect[1]), sc(rect[2]).max(1), sc(rect[3]).max(1));
    let (w, h) = if op >= 4 { (c.h, c.w) } else { (c.w, c.h) };
    let mut px = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let (sx, sy) = match op {
                1 => (x, c.h - 1 - y), 2 => (c.w - 1 - x, y), 3 => (c.w - 1 - x, c.h - 1 - y),
                4 => (y, c.h - 1 - x), 5 => (c.w - 1 - y, x), _ => (x, y),
            };
            px.extend_from_slice(&c.get(sx, sy));
        }
    }
    let t = Image { w, h, px };
    let unit = (16. * s).round() as usize;
    if t.w <= unit && t.h <= unit {
        // top left of a 16x16 layer, the rest repeats the edge so it stays opaque if the side is
        Some(t.crop(0, 0, unit, unit).to16())
    } else {
        Some(t.to16())
    }
}

/// Closed shulker box side: the base below, the lid drawn over it.
fn shulker_side(r: &mut Reader, src: &str) -> Option<Vec<u8>> {
    let img = Image::decode(&r.get(&asset_path(src, "textures", ".png"))?)?;
    let s = img.w / 64;
    let mut out = vec![0u8; (16 * s) * (16 * s) * 4];
    for (sy, h, dy) in [(44usize, 8usize, 8usize), (16, 12, 0)] {
        for y in 0..h * s {
            for x in 0..16 * s {
                let p = img.get(x, sy * s + y);
                if p[3] > 0 { let o = ((dy * s + y) * 16 * s + x) * 4; out[o..o + 4].copy_from_slice(&p); }
            }
        }
    }
    Some(Image { w: 16 * s, h: 16 * s, px: out }.to16())
}

/// `tiles` x `tiles` layers per texture; frames[tile][frame].
struct Loaded { tiles: usize, frames: Vec<Vec<Vec<u8>>>, order: Vec<(u16, u16)>, interpolate: bool, note: Option<String>, missing: bool }
/// Largest texture kept texel for texel (as tiles): 64 px.
const MAX_TILES: usize = 4;

fn missing() -> Vec<u8> {
    (0..256).flat_map(|i| if (i % 16 < 8) ^ (i / 16 < 8) { [248, 0, 248, 255] } else { [0, 0, 0, 255] }).collect()
}

fn load_one(r: &mut Reader, name: &str) -> Loaded {
    let still = |f: Vec<u8>| Loaded { tiles: 1, frames: vec![vec![f]], order: vec![], interpolate: false, note: None, missing: false };
    let none = || Loaded { missing: true, ..still(missing()) };
    if let Some(src) = name.strip_prefix("shulker:") { return shulker_side(r, src).map(still).unwrap_or_else(none); }
    if let Some(spec) = name.strip_prefix("gen:") { return cut(r, spec).map(still).unwrap_or_else(none); }
    if name == "missing" { return still(missing()); }
    let path = asset_path(name, "textures", ".png");
    let Some(img) = r.get(&path).and_then(|b| Image::decode(&b)) else { return none() };
    // a .mcmeta from below the pack that replaced the picture does not apply to it
    let mcmeta = path.clone() + ".mcmeta";
    let meta = if r.layer(&mcmeta) >= r.layer(&path) { r.json(&mcmeta).and_then(|m| m.get("animation").cloned()) } else { None };
    let (mut fw, mut fh) = (img.w, img.h);
    if let Some(a) = &meta {
        fw = a.get("width").and_then(|v| v.as_u64()).map_or(img.w.min(img.h), |v| v as usize);
        fh = a.get("height").and_then(|v| v.as_u64()).map_or(fw, |v| v as usize);
        (fw, fh) = (fw.clamp(1, img.w), fh.clamp(1, img.h));
    }
    let mut note = None;
    // flowing fluids are drawn with half of a double width sprite: keep that half at full detail
    let crop = if name.ends_with("_flow") && (name.contains("water") || name.contains("lava")) { 2 } else { 1 };
    let (cw, ch) = (fw / crop, fh / crop);
    let tiles = if cw == ch && cw % 16 == 0 && (1..=MAX_TILES).contains(&(cw / 16)) { cw / 16 } else { 1 };
    if (cw, ch) != (16 * tiles, 16 * tiles) { note = Some(format!("{name}: {fw}x{fh} resampled to 16x16")); }
    else if crop == 2 { note = Some(format!("{name}: top left {cw}x{ch} of {fw}x{fh} used")); }
    let count = (img.w / fw) * (img.h / fh);
    if count == 0 { return none(); }
    let frames: Vec<Vec<Vec<u8>>> = (0..tiles * tiles).map(|t| {
        let (tw, th) = (cw / tiles, ch / tiles);
        (0..count).map(|f| {
            let (x, y) = (f % (img.w / fw) * fw, f / (img.w / fw) * fh);
            img.crop(x + t % tiles * tw, y + t / tiles * th, tw, th).to16()
        }).collect()
    }).collect();
    let (mut order, mut interpolate) = (Vec::new(), false);
    if let Some(a) = &meta {
        let time = a.get("frametime").and_then(|v| v.as_u64()).unwrap_or(1).max(1) as u16;
        interpolate = a.get("interpolate").and_then(|v| v.as_bool()).unwrap_or(false);
        match a.get("frames").and_then(|v| v.as_array()) {
            Some(list) => for f in list {
                let (i, t) = match f.as_u64() {
                    Some(i) => (i as u16, time),
                    None => (f.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as u16,
                             f.get("time").and_then(|v| v.as_u64()).map_or(time, |v| v as u16)),
                };
                if (i as usize) < count { order.push((i, t)); }
            },
            None => order = (0..count as u16).map(|i| (i, time)).collect(),
        }
    }
    if order.len() < 2 { order.clear(); }
    Loaded { tiles, frames, order, interpolate, note, missing: false }
}

pub struct Textures {
    pub set: TextureSet,
    /// layer class per texture
    pub class: Vec<Layer>,
    pub resampled: Vec<String>,
    pub missing: Vec<String>,
    /// first layer of a tiled texture -> all its layers, row by row
    pub tile_layers: HashMap<u16, Vec<u16>>,
}
impl Textures {
    pub fn tiles(&self, layer: u16) -> usize { self.tile_layers.get(&layer).map_or(1, |t| if t.len() == 16 { 4 } else if t.len() == 9 { 3 } else { 2 }) }
}

/// Layer i gets names[i]; the further tiles of large textures are appended as "name#x,y".
pub fn load(src: &Sources, names: Vec<String>) -> Textures {
    let mut loaded: Vec<Loaded> = names.par_iter().map_init(|| src.reader(), |r, n| load_one(r, n)).collect();
    let mut t = Textures { set: TextureSet { names, mips: Default::default(), animated: Vec::new() }, class: Vec::new(), resampled: Vec::new(), missing: Vec::new(), tile_layers: HashMap::new() };
    // one entry per layer
    let mut layers: Vec<(Vec<Vec<u8>>, usize)> = Vec::new();
    let mut extra: Vec<(Vec<Vec<u8>>, usize)> = Vec::new();
    for (i, l) in loaded.iter_mut().enumerate() {
        t.resampled.extend(l.note.take());
        if l.missing { t.missing.push(t.set.names[i].clone()); }
        let mut tiles = std::mem::take(&mut l.frames).into_iter();
        layers.push((tiles.next().unwrap(), i));
        if l.tiles > 1 {
            let mut ids = vec![i as u16];
            for (k, frames) in tiles.enumerate() {
                let k = k + 1;
                ids.push(t.set.names.len() as u16);
                let name = format!("{}#{},{}", t.set.names[i], k % l.tiles, k / l.tiles);
                t.set.names.push(name);
                extra.push((frames, i));
            }
            t.tile_layers.insert(i as u16, ids);
        }
    }
    layers.extend(extra);
    let done: Vec<(Layer, [Vec<u8>; 5])> = layers.par_iter().map(|(frames, src)| {
        let class = classify(frames);
        let first = loaded[*src].order.first().map_or(0, |o| o.0 as usize);
        (class, mips(&frames[first], class == Layer::Cutout))
    }).collect();
    for (i, ((frames, from), (class, m))) in layers.into_iter().zip(done).enumerate() {
        for k in 0..5 { t.set.mips[k].extend_from_slice(&m[k]); }
        t.class.push(class);
        let l = &loaded[from];
        if !l.order.is_empty() {
            t.set.animated.push(Animation { layer: i as u16, frames, order: l.order.clone(), interpolate: l.interpolate });
        }
    }
    t
}

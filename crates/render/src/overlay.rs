//! What is drawn on top of the world this frame: 2D quads and text in pixels, markers and lines in the world, moving lights.
//! Colours are 0xAABBGGRR (use `rgba`). Clear it and fill it again every frame; it keeps its memory.
use bytemuck::{Pod, Zeroable};
use glam::DVec3;

pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> u32 { u32::from_le_bytes([r, g, b, a]) }
pub const WHITE: u32 = 0xffff_ffff;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct Quad { a: [f32; 2], u: [f32; 2], v: [f32; 2], uv0: [f32; 2], uv1: [f32; 2], radius: f32, color: u32, clip: [f32; 4], mode: u32, lo: u32, hi: u32, pad: u32 }
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct WQuad { p0: [f32; 3], color: u32, p1: [f32; 3], layer: u32, p2: [f32; 3], kind: u32, p3: [f32; 3], width: f32 }

#[derive(Clone, Copy, Debug)]
pub enum Paint {
    Plain,
    /// Layer of the block TextureSet; corners in texture units (0..1).
    Block { layer: u16, uv0: [f32; 2], uv1: [f32; 2] },
    /// Layer of the canvas texture, see `Renderer::update_canvas`.
    Canvas { layer: u16, uv0: [f32; 2], uv1: [f32; 2] },
}

#[derive(Clone, Copy)]
struct World { p: [DVec3; 4], color: u32, layer: u32, kind: u32, width: f32 }

pub struct Overlay {
    pub(crate) quads: Vec<Quad>,
    world: Vec<World>,
    world_through: Vec<World>,
    pub(crate) lights: Vec<(DVec3, f32)>,
    clip: [f32; 4],
}
const NO_CLIP: [f32; 4] = [-1e9, -1e9, 1e9, 1e9];
impl Default for Overlay {
    fn default() -> Self { Overlay { quads: vec![], world: vec![], world_through: vec![], lights: vec![], clip: NO_CLIP } }
}

impl Overlay {
    pub fn clear(&mut self) {
        self.quads.clear();
        self.world.clear();
        self.world_through.clear();
        self.lights.clear();
        self.clip = NO_CLIP;
    }
    /// Everything 2D added afterwards is cut to this rectangle (x, y, width, height); None = whole screen.
    pub fn clip(&mut self, r: Option<[f32; 4]>) { self.clip = r.map_or(NO_CLIP, |[x, y, w, h]| [x, y, x + w, y + h]); }
    fn push(&mut self, a: [f32; 2], u: [f32; 2], v: [f32; 2], color: u32, radius: f32, paint: Paint) {
        let (mode, lo, uv0, uv1) = match paint {
            Paint::Plain => (0, 0, [0.0; 2], [0.0; 2]),
            Paint::Block { layer, uv0, uv1 } => (2, layer as u32, uv0, uv1),
            Paint::Canvas { layer, uv0, uv1 } => (3, layer as u32, uv0, uv1),
        };
        self.quads.push(Quad { a, u, v, uv0, uv1, radius, color, clip: self.clip, mode, lo, hi: 0, pad: 0 });
    }
    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: u32) { self.push([x, y], [w, 0.0], [0.0, h], color, 0.0, Paint::Plain); }
    /// Rounded corners (radius in pixels, half the size = circle), optionally textured; the colour multiplies the texture.
    pub fn quad(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: u32, paint: Paint) { self.push([x, y], [w, 0.0], [0.0, h], color, radius, paint); }
    /// Any parallelogram: corner and two edges, for turned map markers.
    pub fn turned(&mut self, a: [f32; 2], u: [f32; 2], v: [f32; 2], color: u32, paint: Paint) { self.push(a, u, v, color, 0.0, paint); }
    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: u32) {
        let (dx, dy) = (x1 - x0, y1 - y0);
        let s = width / dx.hypot(dy).max(1e-6);
        let (nx, ny) = (-dy * s, dx * s);
        self.push([x0 - nx * 0.5, y0 - ny * 0.5], [dx, dy], [nx, ny], color, 0.0, Paint::Plain);
    }
    /// 5x7 pixel letters, `scale` screen pixels per dot, 6 dots per letter, 9 per line. ASCII only.
    pub fn text(&mut self, x: f32, y: f32, scale: f32, color: u32, s: &str) {
        let (mut cx, mut cy) = (x, y);
        for c in s.chars() {
            if c == '\n' { cx = x; cy += 9.0 * scale; continue; }
            let bits = glyph(c);
            if bits != 0 {
                self.quads.push(Quad { a: [cx, cy], u: [5.0 * scale, 0.0], v: [0.0, 7.0 * scale], uv0: [0.0; 2], uv1: [0.0; 2], radius: 0.0, color, clip: self.clip, mode: 1, lo: bits as u32, hi: (bits >> 32) as u32, pad: 0 });
            }
            cx += 6.0 * scale;
        }
    }
    pub fn text_width(s: &str, scale: f32) -> f32 { s.lines().map(|l| l.chars().count()).max().unwrap_or(0) as f32 * 6.0 * scale }

    fn world(&mut self, w: World, through_walls: bool) { if through_walls { self.world_through.push(w) } else { self.world.push(w) } }
    /// Line in the world, width in pixels.
    pub fn world_line(&mut self, a: DVec3, b: DVec3, width: f32, color: u32, through_walls: bool) {
        self.world(World { p: [a, b, a, b], color, layer: u32::MAX, kind: 1, width }, through_walls);
    }
    /// Quad in the world, seen from both sides; corners in the order of docs/CONTRACT.md. `layer` = block texture. Drawn in the order given.
    pub fn world_quad(&mut self, p: [DVec3; 4], color: u32, layer: Option<u16>, through_walls: bool) {
        self.world(World { p, color, layer: layer.map_or(u32::MAX, u32::from), kind: 0, width: 0.0 }, through_walls);
    }
    pub fn world_box(&mut self, min: DVec3, max: DVec3, width: f32, color: u32, through_walls: bool) {
        let c = |i: usize| DVec3::new(if i & 1 == 0 { min.x } else { max.x }, if i & 2 == 0 { min.y } else { max.y }, if i & 4 == 0 { min.z } else { max.z });
        for i in 0..8 { for b in [1, 2, 4] { if i & b == 0 { self.world_line(c(i), c(i | b), width, color, through_walls); } } }
    }
    /// Held torch and the like: level 0..15 at the source, one less per block. The nearest 8 count.
    pub fn light(&mut self, pos: DVec3, level: f32) { self.lights.push((pos, level)); }

    /// World quads relative to the camera; returns how many are depth tested (they come first).
    pub(crate) fn world_quads(&self, cam: DVec3, out: &mut Vec<WQuad>) -> u32 {
        out.clear();
        for w in self.world.iter().chain(&self.world_through) {
            let [p0, p1, p2, p3] = w.p.map(|p| (p - cam).as_vec3().to_array());
            out.push(WQuad { p0, p1, p2, p3, color: w.color, layer: w.layer, kind: w.kind, width: w.width });
        }
        self.world.len() as u32
    }
}

/// 35 bits, row by row from the top left.
fn glyph(c: char) -> u64 {
    let i = (c as usize).wrapping_sub(33);
    let Some(rows) = FONT.get(i) else { return if c == ' ' { 0 } else { 0x7_ffff_ffff } };
    rows.iter().enumerate().fold(0, |b, (y, r)| b | (0..5).filter(|x| r >> (4 - x) & 1 == 1).fold(0u64, |b, x| b | 1 << (y * 5 + x)))
}

/// '!'..='~', 7 rows of 5 bits, leftmost dot = highest bit. Drawn for this project.
#[rustfmt::skip]
const FONT: [[u8; 7]; 94] = [
    [4,4,4,4,4,0,4],[10,10,10,0,0,0,0],[10,10,31,10,31,10,10],[4,15,20,14,5,30,4],[24,25,2,4,8,19,3],[12,18,20,8,21,18,13],[4,4,8,0,0,0,0],
    [2,4,8,8,8,4,2],[8,4,2,2,2,4,8],[0,4,21,14,21,4,0],[0,4,4,31,4,4,0],[0,0,0,0,4,4,8],[0,0,0,31,0,0,0],[0,0,0,0,0,12,12],[0,1,2,4,8,16,0],
    [14,17,19,21,25,17,14],[4,12,4,4,4,4,14],[14,17,1,2,4,8,31],[31,2,4,2,1,17,14],[2,6,10,18,31,2,2],[31,16,30,1,1,17,14],[6,8,16,30,17,17,14],[31,1,2,4,8,8,8],[14,17,17,14,17,17,14],[14,17,17,15,1,2,12],
    [0,12,12,0,12,12,0],[0,12,12,0,12,4,8],[2,4,8,16,8,4,2],[0,0,31,0,31,0,0],[8,4,2,1,2,4,8],[14,17,1,2,4,0,4],[14,17,1,13,21,21,14],
    [14,17,17,17,31,17,17],[30,17,17,30,17,17,30],[14,17,16,16,16,17,14],[28,18,17,17,17,18,28],[31,16,16,30,16,16,31],[31,16,16,30,16,16,16],[14,17,16,23,17,17,15],[17,17,17,31,17,17,17],[14,4,4,4,4,4,14],[7,2,2,2,2,18,12],[17,18,20,24,20,18,17],[16,16,16,16,16,16,31],[17,27,21,21,17,17,17],
    [17,17,25,21,19,17,17],[14,17,17,17,17,17,14],[30,17,17,30,16,16,16],[14,17,17,17,21,18,13],[30,17,17,30,20,18,17],[15,16,16,14,1,1,30],[31,4,4,4,4,4,4],[17,17,17,17,17,17,14],[17,17,17,17,17,10,4],[17,17,17,21,21,21,10],[17,17,10,4,10,17,17],[17,17,17,10,4,4,4],[31,1,2,4,8,16,31],
    [14,8,8,8,8,8,14],[0,16,8,4,2,1,0],[14,2,2,2,2,2,14],[4,10,17,0,0,0,0],[0,0,0,0,0,0,31],[8,4,2,0,0,0,0],
    [0,0,14,1,15,17,15],[16,16,22,25,17,17,30],[0,0,14,16,16,17,14],[1,1,13,19,17,17,15],[0,0,14,17,31,16,14],[6,9,8,28,8,8,8],[0,15,17,17,15,1,14],[16,16,22,25,17,17,17],[4,0,12,4,4,4,14],[2,0,6,2,2,18,12],[16,16,18,20,24,20,18],[12,4,4,4,4,4,14],[0,0,26,21,21,17,17],
    [0,0,22,25,17,17,17],[0,0,14,17,17,17,14],[0,0,30,17,30,16,16],[0,0,13,19,15,1,1],[0,0,22,25,16,16,16],[0,0,14,16,14,1,30],[8,8,28,8,8,9,6],[0,0,17,17,17,19,13],[0,0,17,17,17,10,4],[0,0,17,17,21,21,10],[0,0,17,10,4,10,17],[0,0,17,17,15,1,14],[0,0,31,2,4,8,31],
    [2,4,4,8,4,4,2],[4,4,4,4,4,4,4],[8,4,4,2,4,4,8],[0,0,8,21,2,0,0],
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gpu_sizes() { assert_eq!((size_of::<Quad>(), size_of::<WQuad>()), (80, 64)); }
    #[test]
    fn letters() {
        assert_eq!(glyph(' '), 0);
        assert_eq!(glyph('-'), 0b11111 << 15);
        assert_eq!(glyph('L') & 31, 1); // leftmost dot of the top row
        assert_eq!(glyph('~') >> 35, 0);
    }
}

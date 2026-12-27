//! Snapshot -> MeshOutput. Full cubes go through row bitmasks; models and fluids are per block.
//! Nothing allocates per block: `Scratch` is reused and only the finished output is copied out.
mod pool;
mod rules;
pub use pool::{MeshPool, PoolConfig, Source};
pub use rules::{FaceContext, FaceRules, Rules};

use vc_core::*;

// Per-state flags; bits 0..6 are `StateInfo::occludes`.
const CUBE: u16 = 1 << 6;
const AO: u16 = 1 << 7;
const CULL_SAME: u16 = 1 << 8;
const MODEL: u16 = 1 << 9;
const FLUID: u16 = 1 << 10;
const TRANSLUCENT: u16 = 1 << 11;
const EMISSIVE: u16 = 1 << 12;
/// Covers all six sides: blocks sight and counts as solid for smooth light.
pub(crate) const OPAQUE: u16 = 1 << 13;
const CUTOUT: u16 = 1 << 14;
/// Its faces are passed to `rules.rs` (connected textures, better grass).
const RULE: u16 = 1 << 15;

const CELLS: usize = PAD * PAD * PAD;
const ROWS: usize = PAD * PAD;
/// x in 1..=16 of a padded row.
const INNER: u32 = 0x1_FFFE;
const ALL_SIDES: u64 = (1 << 36) - 1;

const STRIDE: [usize; 3] = [1, PAD * PAD, PAD]; // x, y, z
/// Index step towards each `Dir`.
const OFF: [isize; 6] = [-(324), 324, -18, 18, -1, 1];
const SHADE: [f32; 6] = [0.5, 1.0, 0.8, 0.8, 0.6, 0.6];
const AO_BRIGHT: [f32; 4] = [0.4, 0.6, 0.8, 1.0];

/// Corners of each face in the contract's order (uv 00, 01, 11, 10).
const CORNERS: [[[u8; 3]; 4]; 6] = vc_world::devtable::CORNERS;
/// The two axes lying in each face (0 = x, 1 = y, 2 = z).
const TANGENT: [[usize; 2]; 6] = [[0, 2], [0, 2], [0, 1], [0, 1], [2, 1], [2, 1]];

/// For each face and corner: indices into the 3x3 plane of (side 1, side 2, diagonal).
const CORNER_SAMPLES: [[[usize; 3]; 4]; 6] = {
    let mut out = [[[0; 3]; 4]; 6];
    let mut d = 0;
    while d < 6 {
        let mut k = 0;
        while k < 4 {
            let a = CORNERS[d][k][TANGENT[d][0]] as usize * 2;
            let b = CORNERS[d][k][TANGENT[d][1]] as usize * 2;
            out[d][k] = [3 + a, b * 3 + 1, b * 3 + a];
            k += 1;
        }
        d += 1;
    }
    out
};
/// Offsets of the 3x3 plane around the cell in front of each face.
const PLANE: [[isize; 9]; 6] = {
    let mut out = [[0; 9]; 6];
    let mut d = 0;
    while d < 6 {
        let mut n = 0;
        while n < 9 {
            out[d][n] = (n as isize % 3 - 1) * STRIDE[TANGENT[d][0]] as isize + (n as isize / 3 - 1) * STRIDE[TANGENT[d][1]] as isize;
            n += 1;
        }
        d += 1;
    }
    out
};

/// Texture layers of the fluids (find them by name in `TextureSet::names`).
#[derive(Clone, Copy, Debug, Default)]
pub struct FluidLayers {
    pub water_still: u16,
    pub water_flow: u16,
    pub lava_still: u16,
    pub lava_flow: u16,
}

/// Reusable per-thread buffers.
pub struct Scratch {
    fluids: FluidLayers,
    rules: Rules,
    /// Which table `flags` was built from (address and length).
    table_key: (usize, usize),
    flags: Vec<u16>,
    cell: Box<[u16; CELLS]>,
    cube: [u32; ROWS],
    occ: [[u32; ROWS]; 6],
    model: [u32; ROWS],
    fluid: [u32; ROWS],
    out: MeshOutput,
    stack: Vec<(u16, u16)>,
}

impl Default for Scratch {
    fn default() -> Self {
        Self::new()
    }
}

impl Scratch {
    pub fn new() -> Scratch {
        Scratch {
            fluids: FluidLayers::default(),
            rules: Rules::default(),
            table_key: (0, 0),
            flags: Vec::new(),
            cell: vec![0; CELLS].into_boxed_slice().try_into().unwrap(),
            cube: [0; ROWS],
            occ: [[0; ROWS]; 6],
            model: [0; ROWS],
            fluid: [0; ROWS],
            out: MeshOutput::default(),
            stack: Vec::new(),
        }
    }
    pub fn set_fluid_layers(&mut self, f: FluidLayers) {
        self.fluids = f;
    }
    /// Connected textures and better grass; off by default.
    pub fn set_rules(&mut self, rules: Rules) {
        self.rules = rules;
        self.forget_table();
    }
    /// Call if a `BlockTable` was changed in place or replaced at the same address.
    pub fn forget_table(&mut self) {
        self.table_key = (0, 0);
    }
    fn prepare(&mut self, table: &BlockTable) {
        let key = (table.states.as_ptr() as usize, table.states.len());
        if key == self.table_key {
            return;
        }
        self.table_key = key;
        self.flags.clear();
        self.flags.resize(1 << 16, 0);
        for (id, (f, s)) in self.flags.iter_mut().zip(&table.states).enumerate() {
            let mut v = (s.occludes & 0x3f) as u16;
            v |= match s.shape {
                Shape::Empty => 0,
                Shape::Cube(_) => CUBE,
                Shape::Model(_) => MODEL,
                Shape::Fluid { .. } => FLUID,
            };
            if s.waterlogged {
                v |= FLUID;
            }
            for (on, bit) in [
                (s.ao, AO),
                (s.cull_same, CULL_SAME),
                (s.layer == Layer::Translucent, TRANSLUCENT),
                (s.layer == Layer::Cutout, CUTOUT),
                (s.emission > 0, EMISSIVE),
                (s.occludes & 0x3f == 0x3f, OPAQUE),
            ] {
                if on {
                    v |= bit;
                }
            }
            if self.rules.applies(table, id as StateId) {
                v |= RULE;
            }
            *f = v;
        }
    }
}

/// The game's position seed (see the contract).
#[inline]
pub fn position_seed(x: i32, y: i32, z: i32) -> i64 {
    let s = (x.wrapping_mul(3129871) as i64) ^ (z as i64).wrapping_mul(116129781) ^ y as i64;
    s.wrapping_mul(s).wrapping_mul(42317861).wrapping_add(s.wrapping_mul(11)) >> 16
}
/// Java's `nextInt(bound)` on the first draw of a generator seeded with the position seed:
/// which entry of an expanded weighted variant list is shown at a block.
pub fn variant_index(x: i32, y: i32, z: i32, bound: u32) -> u32 {
    const MUL: u64 = 0x5DEECE66D;
    const MASK: u64 = (1 << 48) - 1;
    let mut s = (position_seed(x, y, z) as u64 ^ MUL) & MASK;
    let mut next31 = || {
        s = s.wrapping_mul(MUL).wrapping_add(11) & MASK;
        (s >> 17) as u32
    };
    if bound.is_power_of_two() {
        return ((bound as u64 * next31() as u64) >> 31) as u32;
    }
    loop {
        let v = next31();
        let m = v % bound;
        if (v - m).wrapping_add(bound - 1) < 1 << 31 {
            return m;
        }
    }
}

#[inline]
fn rgb565(c: [u8; 3]) -> u16 {
    ((c[0] as u16 >> 3) << 11) | ((c[1] as u16 >> 2) << 5) | (c[2] as u16 >> 3)
}

/// Smooth light and ambient occlusion of the four corners of a face whose front cell is `front`.
#[inline]
fn corners(cell: &[u16; CELLS], light: &[u8; CELLS], front: usize, d: usize) -> ([u8; 4], [u8; 4]) {
    let mut l = [0u8; 9];
    let mut f = [0u16; 9];
    let centre = light[front];
    let (mut any, mut differ) = (0u16, 0u8);
    for n in 0..9 {
        let i = (front as isize + PLANE[d][n]) as usize;
        // a dark sample (inside a solid block) takes the light in front of the face
        l[n] = if light[i] == 0 { centre } else { light[i] };
        differ |= l[n] ^ centre;
        f[n] = cell[i];
        if n != 4 {
            any |= f[n];
        }
    }
    if differ == 0 && any & AO == 0 {
        return ([centre; 4], [3; 4]);
    }
    // block light in the low half, sky in the high half, so four can be added at once
    let wide = |v: u8| (v as u32 & 0x0f) | ((v as u32 & 0xf0) << 12);
    let mut out_l = [0u8; 4];
    let mut out_ao = [0u8; 4];
    for k in 0..4 {
        let [a, b, c] = CORNER_SAMPLES[d][k];
        let (s1, s2) = (f[a] & AO != 0, f[b] & AO != 0);
        // two solid sides hide the diagonal block
        let shut = f[a] & f[b] & OPAQUE != 0;
        let diag = if shut { l[a] } else { l[c] };
        let dark = if s1 && s2 { true } else { f[c] & AO != 0 };
        out_ao[k] = 3 - (s1 as u8 + s2 as u8 + dark as u8);
        let sum = wide(l[a]) + wide(l[b]) + wide(diag) + wide(l[4]) + 0x0002_0002;
        out_l[k] = ((sum >> 2) & 0x0f) as u8 | (((sum >> 18) & 0x0f) as u8) << 4;
    }
    (out_l, out_ao)
}

/// Whether the quad diagonal should run 1-3 instead of 0-2 (through the brighter pair).
#[inline]
fn flip(light: [u8; 4], ao: [u8; 4]) -> bool {
    let w: [u32; 4] = std::array::from_fn(|k| (ao[k] as u32 + 2) * ((light[k] & 15).max(light[k] >> 4) as u32 + 1));
    w[0] + w[2] < w[1] + w[3]
}

struct Vert {
    pos: [f32; 3],
    uv: [f32; 2],
    color: [u8; 3],
    /// block, sky in 0..=15
    light: [f32; 2],
}
fn push_quad(out: &mut Vec<ModelVertex>, layer: u16, verts: &[Vert; 4], flip: bool) {
    for k in 0..4 {
        let v = &verts[(k + flip as usize) & 3];
        out.push(ModelVertex {
            pos: v.pos.map(|p| ((p + 8.0) * 2048.0 + 0.5).clamp(0.0, 65535.0) as u16),
            layer,
            uv: v.uv.map(|u| (u * 65535.0 + 0.5).clamp(0.0, 65535.0) as u16),
            color: rgb565(v.color),
            light: (v.light[0] * 16.0 + 0.5) as u16 | ((v.light[1] * 16.0 + 0.5) as u16) << 8,
        });
    }
}

#[inline]
fn tint_of(snap: &Snapshot, tint: Tint, fixed: [u8; 3], x: usize, z: usize) -> Option<[u8; 3]> {
    let column = &snap.tints[z << 4 | x];
    match tint {
        Tint::None => None,
        Tint::Grass => Some(column[0]),
        Tint::Foliage => Some(column[1]),
        Tint::Water => Some(column[2]),
        Tint::Fixed => Some(fixed),
    }
}

fn world_pos(snap: &Snapshot, x: usize, y: usize, z: usize) -> [i32; 3] {
    [snap.pos.x * 16 + x as i32, snap.pos.y * 16 + y as i32, snap.pos.z * 16 + z as i32]
}

/// Builds the mesh of one section.
pub fn mesh(snap: &Snapshot, table: &BlockTable, s: &mut Scratch) -> MeshOutput {
    // Nothing but air inside: no faces, sight passes everywhere.
    let mut any = 0;
    for y in 1..17 {
        for z in 1..17 {
            let row = idx18(1, y, z);
            any |= snap.blocks[row..row + 16].iter().fold(0, |a, &b| a | b);
        }
    }
    if any == AIR {
        return MeshOutput { see_through: ALL_SIDES, ..Default::default() };
    }
    s.prepare(table);
    s.out.cubes.clear();
    s.out.models.clear();
    s.out.translucent.clear();
    s.out.cube_counts = [0; 6];
    classify(snap, s);
    cubes(snap, table, s);
    others(snap, table, s);
    s.out.see_through = see_through(s);
    s.out.clone()
}

fn classify(snap: &Snapshot, s: &mut Scratch) {
    let flags: &[u16; 1 << 16] = s.flags.as_slice().try_into().unwrap();
    for (c, &b) in s.cell.iter_mut().zip(snap.blocks.iter()) {
        *c = flags[b as usize];
    }
    for (r, row) in s.cell.chunks_exact(PAD).enumerate() {
        let mask = |bit: u32| row.iter().enumerate().fold(0u32, |m, (x, &f)| m | (((f >> bit) & 1) as u32) << x);
        let all = row.iter().fold(0, |a, &f| a | f);
        let get = |bit: u32| if all >> bit & 1 == 0 { 0 } else { mask(bit) };
        s.cube[r] = get(6);
        s.model[r] = get(9);
        s.fluid[r] = get(10);
        for d in 0..6 {
            s.occ[d][r] = get(d as u32);
        }
    }
}

fn cubes(snap: &Snapshot, table: &BlockTable, s: &mut Scratch) {
    let Scratch { cell, cube, occ, out, rules, .. } = s;
    for d in 0..6 {
        let before = out.cubes.len();
        for y in 1..17 {
            for z in 1..17 {
                let r = y * PAD + z;
                if cube[r] & INNER == 0 {
                    continue;
                }
                // bit x set: the neighbour in direction d covers the side facing us
                let covered = match d {
                    0 => occ[1][r - PAD],
                    1 => occ[0][r + PAD],
                    2 => occ[3][r - 1],
                    3 => occ[2][r + 1],
                    4 => occ[5][r] << 1,
                    _ => occ[4][r] >> 1,
                };
                let mut visible = cube[r] & !covered & INNER;
                while visible != 0 {
                    let x = visible.trailing_zeros() as usize;
                    visible &= visible - 1;
                    let i = r * PAD + x;
                    let front = (i as isize + OFF[d]) as usize;
                    let flags = cell[i];
                    let state = &table.states[snap.blocks[i] as usize];
                    if flags & CULL_SAME != 0 {
                        let other = snap.blocks[front];
                        if cell[front] & CUBE != 0 && table.states[other as usize].block == state.block {
                            continue;
                        }
                    }
                    let Shape::Cube(variants) = &state.shape else { continue };
                    let (lx, ly, lz) = (x - 1, y - 1, z - 1);
                    let v = if variants.len() > 1 {
                        let [wx, wy, wz] = world_pos(snap, lx, ly, lz);
                        variant_index(wx, wy, wz, variants.len() as u32) as usize
                    } else {
                        0
                    };
                    let mut side = variants[v][d];
                    if flags & RULE != 0 {
                        rules.cube_face(snap, table, i, Dir::ALL[d], &variants[v], &mut side);
                    }
                    let (light, ao) = if flags & EMISSIVE != 0 {
                        let l = snap.light[front];
                        ([(l & 0xf0) | (l & 15).max(state.emission.min(15)); 4], [3; 4])
                    } else {
                        corners(cell, &snap.light, front, d)
                    };
                    let flipped = flip(light, ao);
                    let tint = tint_of(snap, side.tint, side.fixed, lx, lz);
                    if flags & TRANSLUCENT != 0 {
                        let shade = SHADE[d];
                        let uvs = face_uv(side.rot);
                        let verts = std::array::from_fn(|k| {
                            let c = CORNERS[d][k];
                            let bright = shade * AO_BRIGHT[ao[k] as usize];
                            Vert {
                                pos: [lx as f32 + c[0] as f32, ly as f32 + c[1] as f32, lz as f32 + c[2] as f32],
                                uv: uvs[k],
                                color: tint.unwrap_or([255; 3]).map(|v| (v as f32 * bright) as u8),
                                light: [(light[k] & 15) as f32, (light[k] >> 4) as f32],
                            }
                        });
                        push_quad(&mut out.translucent, side.layer, &verts, flipped);
                        continue;
                    }
                    out.cubes.push(CubeFace {
                        pos: lx as u32
                            | (ly as u32) << 4
                            | (lz as u32) << 8
                            | (d as u32) << 12
                            | ((side.rot & 7) as u32) << 15
                            | (flipped as u32) << 18
                            | ((flags & CUTOUT != 0) as u32) << 19,
                        tex: side.layer as u32 | (tint.map_or(0xffff, rgb565) as u32) << 16,
                        light: u32::from_le_bytes(light),
                        ao: ao[0] as u32 | (ao[1] as u32) << 2 | (ao[2] as u32) << 4 | (ao[3] as u32) << 6,
                    });
                }
            }
        }
        out.cube_counts[d] = (out.cubes.len() - before) as u32;
    }
}

/// uv of the four corners for a `CubeSide::rot` (turns | mirror << 2).
pub fn face_uv(rot: u8) -> [[f32; 2]; 4] {
    const B: [[f32; 2]; 4] = [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]];
    std::array::from_fn(|k| {
        let [u, v] = B[(k + (rot & 3) as usize) & 3];
        [if rot & 4 != 0 { 1.0 - u } else { u }, v]
    })
}

/// Model blocks and fluids.
fn others(snap: &Snapshot, table: &BlockTable, s: &mut Scratch) {
    let Scratch { cell, model, fluid, out, fluids, rules, flags, .. } = s;
    for y in 1..17 {
        for z in 1..17 {
            let r = y * PAD + z;
            for (mask, is_fluid) in [(model[r], false), (fluid[r], true)] {
                let mut bits = mask & INNER;
                while bits != 0 {
                    let x = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let at = (x - 1, y - 1, z - 1);
                    if is_fluid {
                        fluid_block(snap, table, cell, *fluids, at, out);
                    } else {
                        let i = idx18(x, y, z);
                        model_block(snap, table, cell, rules, at, snap.blocks[i], cell[i], out);
                        if cell[i] & RULE != 0 {
                            if let Some(layer) = rules.snow_under(snap, table, &cell[..], i) {
                                model_block(snap, table, cell, rules, at, layer, flags[layer as usize] & !RULE, out);
                            }
                        }
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn model_block(
    snap: &Snapshot,
    table: &BlockTable,
    cell: &[u16; CELLS],
    rules: &Rules,
    (x, y, z): (usize, usize, usize),
    // usually the block at that place; snow drawn under a plant is another one
    drawn: StateId,
    flags: u16,
    out: &mut MeshOutput,
) {
    let i = idx18(x + 1, y + 1, z + 1);
    let state = &table.states[drawn as usize];
    let Shape::Model(variants) = &state.shape else { return };
    if variants.is_empty() {
        return;
    }
    let v = if variants.len() > 1 {
        let [wx, wy, wz] = world_pos(snap, x, y, z);
        variant_index(wx, wy, wz, variants.len() as u32) as usize
    } else {
        0
    };
    let target = if flags & TRANSLUCENT != 0 { &mut out.translucent } else { &mut out.models };
    // Sides that better grass replaces: their own quads (and overlays) go, the top quads of the
    // look are laid onto them instead, so tiled high-resolution tops work too.
    let mut tops: [Option<(&[ModelQuad], f32)>; 6] = [None; 6];
    if flags & RULE != 0 {
        for d in [Dir::North, Dir::South, Dir::West, Dir::East] {
            if let Some(look) = rules.better_grass_top(snap, table, i, d, &variants[v]) {
                let height = variants[v].iter().filter(|q| q.face == d).flat_map(|q| q.pos).map(|p| p[1]).fold(0.0, f32::max);
                tops[d as usize] = Some((look, height.min(1.0)));
            }
        }
    }
    let kept = variants[v].iter().filter(|q| tops[q.face as usize].is_none()).cloned();
    let laid = Dir::ALL.into_iter().filter_map(|d| tops[d as usize].map(|t| (d, t))).flat_map(|(d, (look, height))| {
        look.iter().filter(|q| q.face == Dir::Up).map(move |q| onto_side(q, d, height))
    });
    for q in kept.chain(laid) {
        let layer = if flags & RULE != 0 { rules.layer(snap, table, i, q.face, q.layer) } else { q.layer };
        if let Some(c) = q.cull {
            let n = (i as isize + OFF[c as usize]) as usize;
            if cell[n] >> c.opposite() as u8 & 1 != 0 || (flags & CULL_SAME != 0 && table.states[snap.blocks[n] as usize].block == state.block) {
                continue;
            }
        }
        let d = q.face as usize;
        let axis = 3 - TANGENT[d][0] - TANGENT[d][1];
        let positive = OFF[d] > 0;
        let edge = if positive { 1.0 - 1e-3 } else { 1e-3 };
        let on_side = q.pos.iter().all(|p| if positive { p[axis] >= edge } else { p[axis] <= edge });
        // An inset face is lit from its own cell, unless that cell is dark (a solid partial block).
        let front = if on_side || (q.shade && snap.light[i] == 0) { (i as isize + OFF[d]) as usize } else { i };
        let smooth = q.shade && flags & EMISSIVE == 0;
        let (light, ao) = if smooth {
            corners(cell, &snap.light, front, d)
        } else {
            let l = snap.light[front];
            ([(l & 0xf0) | (l & 15).max(state.emission.min(15)); 4], [3; 4])
        };
        let shade = if q.shade { SHADE[d] } else { 1.0 };
        let tint = tint_of(snap, q.tint, q.fixed, x, z).unwrap_or([255; 3]);
        let verts = std::array::from_fn(|k| {
            let p = q.pos[k];
            // bilinear over the four corners of the face
            let (a, b) = (p[TANGENT[d][0]].clamp(0.0, 1.0), p[TANGENT[d][1]].clamp(0.0, 1.0));
            let (mut bright, mut bl, mut sl) = (0.0, 0.0, 0.0);
            for (j, c) in CORNERS[d].iter().enumerate() {
                let w = (if c[TANGENT[d][0]] != 0 { a } else { 1.0 - a }) * (if c[TANGENT[d][1]] != 0 { b } else { 1.0 - b });
                bright += w * AO_BRIGHT[ao[j] as usize];
                bl += w * (light[j] & 15) as f32;
                sl += w * (light[j] >> 4) as f32;
            }
            Vert {
                pos: [x as f32 + p[0], y as f32 + p[1], z as f32 + p[2]],
                uv: q.uv[k],
                color: tint.map(|v| (v as f32 * shade * bright + 0.5) as u8),
                light: [bl, sl],
            }
        });
        // flip the diagonal the same way as for cubes
        let weight = |v: &Vert| v.color.iter().map(|&c| c as f32).sum::<f32>() * (1.0 + v.light[0].max(v.light[1]));
        let flipped = smooth && weight(&verts[0]) + weight(&verts[2]) < weight(&verts[1]) + weight(&verts[3]);
        push_quad(target, layer, &verts, flipped);
    }
}

/// A top quad moved onto side `d`, which reaches from 0 to `height`.
fn onto_side(q: &ModelQuad, d: Dir, height: f32) -> ModelQuad {
    let c = CORNERS[d as usize];
    // the Up face has u along x and v along z; on a side u runs corner 0 -> 3 and v 0 -> 1
    let pos = q.pos.map(|p| {
        let mut out: [f32; 3] = std::array::from_fn(|a| c[0][a] as f32 + p[0] * (c[3][a] as f32 - c[0][a] as f32) + p[2] * (c[1][a] as f32 - c[0][a] as f32));
        out[1] *= height;
        out
    });
    ModelQuad { pos, face: d, cull: Some(d), shade: true, ..q.clone() }
}

/// (water, amount 1..=8) of a state.
#[inline]
fn fluid_of(table: &BlockTable, state: StateId) -> Option<(bool, u8)> {
    let s = &table.states[state as usize];
    match s.shape {
        Shape::Fluid { water, level } => Some((water, level.clamp(1, 8))),
        _ if s.waterlogged => Some((true, 8)),
        _ => None,
    }
}

struct FluidView<'a> {
    snap: &'a Snapshot,
    table: &'a BlockTable,
    water: bool,
}
impl FluidView<'_> {
    fn amount(&self, i: usize) -> Option<u8> {
        fluid_of(self.table, self.snap.blocks[i]).filter(|f| f.0 == self.water).map(|f| f.1)
    }
    fn solid(&self, i: usize) -> bool {
        !self.table.states[self.snap.blocks[i] as usize].collision.is_empty()
    }
    /// Surface height seen from a neighbour: fluid height, 0 for open space, -1 for solid.
    /// `i` must be in the middle or lower layers of the snapshot.
    fn height(&self, i: usize) -> f32 {
        match self.amount(i) {
            Some(_) if self.amount(i + PAD * PAD).is_some() => 1.0,
            Some(a) => a as f32 / 9.0,
            None if self.solid(i) => -1.0,
            None => 0.0,
        }
    }
    /// Surface height at the corner shared by a cell, two side neighbours and the diagonal one.
    fn corner(&self, own: f32, s1: f32, s2: f32, diag: usize) -> f32 {
        if own >= 1.0 || s1 >= 1.0 || s2 >= 1.0 {
            return 1.0;
        }
        let (mut sum, mut weight) = (0.0, 0.0);
        let mut add = |h: f32| {
            let w = if h >= 0.8 { 10.0 } else if h >= 0.0 { 1.0 } else { 0.0 };
            sum += h * w;
            weight += w;
        };
        if s1 > 0.0 || s2 > 0.0 {
            let d = self.height(diag);
            if d >= 1.0 {
                return 1.0;
            }
            add(d);
        }
        add(own);
        add(s1);
        add(s2);
        sum / weight
    }
}

fn fluid_block(snap: &Snapshot, table: &BlockTable, cell: &[u16; CELLS], layers: FluidLayers, (x, y, z): (usize, usize, usize), out: &mut MeshOutput) {
    let i = idx18(x + 1, y + 1, z + 1);
    let Some((water, amount)) = fluid_of(table, snap.blocks[i]) else { return };
    let view = FluidView { snap, table, water };
    let up = i + PAD * PAD;
    let is_fluid_state = matches!(table.states[snap.blocks[i] as usize].shape, Shape::Fluid { .. });
    // sides of a waterlogged block that the block itself covers
    let own_cover = if is_fluid_state { 0 } else { cell[i] & 0x3f };
    // Dir order: down, up, north, south, west, east
    let open: [bool; 6] = std::array::from_fn(|d| {
        let n = (i as isize + OFF[d]) as usize;
        let covered = cell[n] >> Dir::ALL[d].opposite() as u8 & 1 != 0;
        view.amount(n).is_none() && own_cover >> d & 1 == 0 && (d == 1 || !covered)
    });
    // corners in the Up face's order: NW, SW, SE, NE
    let own = view.height(i);
    let h: [f32; 4] = if own >= 1.0 {
        [1.0; 4]
    } else {
        let (n, s, w, e) = (view.height(i - PAD), view.height(i + PAD), view.height(i - 1), view.height(i + 1));
        [
            view.corner(own, n, w, i - PAD - 1),
            view.corner(own, s, w, i + PAD - 1),
            view.corner(own, s, e, i + PAD + 1),
            view.corner(own, n, e, i - PAD + 1),
        ]
    };
    let top = open[1] && !(h.iter().all(|&v| v >= 1.0) && cell[up] & 1 != 0);
    if !top && !open.iter().enumerate().any(|(d, &o)| o && d != 1) {
        return;
    }
    let (a, b) = (snap.light[i], snap.light[up]);
    let emission = if water { 0 } else { 15 };
    let light = [(a & 15).max(b & 15).max(emission) as f32, (a >> 4).max(b >> 4) as f32];
    let tint = if water { snap.tints[z << 4 | x][2] } else { [255; 3] };
    let (still, flow) = if water { (layers.water_still, layers.water_flow) } else { (layers.lava_still, layers.lava_flow) };
    let target = if water { &mut out.translucent } else { &mut out.models };
    let vert = |d: usize, p: [f32; 3], uv: [f32; 2]| Vert {
        pos: [x as f32 + p[0], y as f32 + p[1], z as f32 + p[2]],
        uv,
        color: tint.map(|v| (v as f32 * if water || d == 1 { SHADE[d] } else { 1.0 }) as u8),
        light,
    };
    if top {
        // which way the surface runs: towards lower neighbours
        let mut push = [0.0f32; 2];
        for (off, dir) in [(-(PAD as isize), [0.0, -1.0]), (PAD as isize, [0.0, 1.0]), (-1, [-1.0, 0.0]), (1, [1.0, 0.0])] {
            let n = (i as isize + off) as usize;
            let fall = match view.amount(n) {
                Some(a) => (amount as f32 - a as f32) / 9.0,
                None if !view.solid(n) => view.amount(n - PAD * PAD).map_or(0.0, |a| (amount as f32 - a as f32 + 8.0) / 9.0),
                None => 0.0,
            };
            push[0] += dir[0] * fall;
            push[1] += dir[1] * fall;
        }
        let len = (push[0] * push[0] + push[1] * push[1]).sqrt();
        let (layer, uv): (u16, [[f32; 2]; 4]) = if len < 1e-4 {
            (still, face_uv(0))
        } else {
            let f = [push[0] / len, push[1] / len];
            (
                flow,
                std::array::from_fn(|k| {
                    let o = [CORNERS[1][k][0] as f32 - 0.5, CORNERS[1][k][2] as f32 - 0.5];
                    [0.5 + 0.5 * (o[0] * f[1] - o[1] * f[0]), 0.5 + 0.5 * (o[0] * f[0] + o[1] * f[1])]
                }),
            )
        };
        let mut verts: [Vert; 4] = std::array::from_fn(|k| {
            let c = CORNERS[1][k];
            vert(1, [c[0] as f32, h[k] - 0.001, c[2] as f32], uv[k])
        });
        push_quad(target, layer, &verts, false);
        // seen from below
        if water && cell[up] & OPAQUE == 0 {
            verts.swap(1, 3);
            push_quad(target, layer, &verts, false);
        }
    }
    for d in [0, 2, 3, 4, 5] {
        if !open[d] {
            continue;
        }
        let mut verts: [Vert; 4] = std::array::from_fn(|k| {
            let c = CORNERS[d][k];
            if d == 0 {
                return vert(0, [c[0] as f32, 0.001, c[2] as f32], face_uv(0)[k]);
            }
            let height = if c[1] == 0 { 0.0 } else { h[match (c[0], c[2]) { (0, 0) => 0, (0, 1) => 1, (1, 1) => 2, _ => 3 }] };
            let u = if k < 2 { 0.0 } else { 0.5 };
            // pulled in a hair so it does not fight with glass
            let n = Dir::ALL[d].normal();
            let p = [c[0] as f32 - n[0] as f32 * 0.001, height, c[2] as f32 - n[2] as f32 * 0.001];
            vert(d, p, [u, (1.0 - height) * 0.5])
        });
        push_quad(target, if d == 0 { still } else { flow }, &verts, false);
        // seen from inside the water, unless a block stands there
        if water && d > 1 {
            let n = (i as isize + [0, 0, -(PAD as isize), PAD as isize, -1, 1][d]) as usize;
            if cell[n] == 0 {
                verts.swap(1, 3);
                push_quad(target, flow, &verts, false);
            }
        }
    }
}

/// Flood fill through everything that does not block sight, on 16-bit rows (y << 4 | z).
fn see_through(s: &mut Scratch) -> u64 {
    let mut open = [0u16; 256];
    let mut solid = 0;
    for y in 0..16 {
        for z in 0..16 {
            let row = idx18(1, y + 1, z + 1);
            let mut bits = 0u16;
            for x in 0..16 {
                bits |= (((s.cell[row + x] & OPAQUE) != 0) as u16) << x;
            }
            solid += bits.count_ones();
            open[y << 4 | z] = !bits;
        }
    }
    // fewer solid blocks than one full layer cannot separate two sides
    if solid < 256 {
        return ALL_SIDES;
    }
    if solid == 4096 {
        return 0;
    }
    let mut result = 0u64;
    let stack = &mut s.stack;
    for start in 0..256 {
        let (y, z) = (start >> 4, start & 15);
        // only fills that start on the outside matter
        let border: u16 = if y == 0 || y == 15 || z == 0 || z == 15 { 0xffff } else { 0x8001 };
        while open[start] & border != 0 {
            let first = open[start] & border;
            stack.clear();
            stack.push((start as u16, first & first.wrapping_neg()));
            let mut sides = 0u64;
            while let Some((r, seed)) = stack.pop() {
                let r = r as usize;
                let mut bits = seed & open[r];
                if bits == 0 {
                    continue;
                }
                loop {
                    let grown = (bits | bits << 1 | bits >> 1) & open[r];
                    if grown == bits {
                        break;
                    }
                    bits = grown;
                }
                open[r] &= !bits;
                let (y, z) = (r >> 4, r & 15);
                for (touch, side) in [(y == 0, 0), (y == 15, 1), (z == 0, 2), (z == 15, 3), (bits & 1 != 0, 4), (bits >> 15 != 0, 5)] {
                    sides |= (touch as u64) << side;
                }
                for (ok, n) in [(y > 0, r.wrapping_sub(16)), (y < 15, r + 16), (z > 0, r.wrapping_sub(1)), (z < 15, r + 1)] {
                    if ok && open[n] & bits != 0 {
                        stack.push((n as u16, bits));
                    }
                }
            }
            for a in 0..6 {
                if sides >> a & 1 != 0 {
                    result |= sides << (a * 6);
                }
            }
        }
    }
    result
}

//! SectionMesh -> the exact words the GPU reads: solid faces by direction, cutout faces by direction, model quads, translucent quads.
use bytemuck::{Pod, Zeroable};
use vc_core::{MeshOutput, SectionPos};

/// Longest single draw: the shared index buffer covers this many quads.
pub const MAX_QUADS: usize = 1 << 18;

/// `Section` in shaders/common.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug, PartialEq)]
pub struct Record {
    pub pos: [i32; 3],
    pub base: u32,
    pub bounds: [u16; 6],
    pub models: u32,
    /// solid | cutout << 16
    pub counts: [u32; 6],
    pub trans: u32,
    pub flags: u32,
}
/// `Write` in shaders/update.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Write { pub slot: u32, pub pad: [u32; 3], pub rec: Record }

pub const NEEDS_SORT: u32 = 1;
pub const NEW_OWNER: u32 = 2;

fn fix(v: i32) -> u16 { ((v + 8) * 2048).clamp(0, 65535) as u16 }

/// Fills `out` and returns the record (base still 0).
pub fn pack(pos: SectionPos, m: &MeshOutput, out: &mut Vec<[u32; 4]>, cut: &mut Vec<[u32; 4]>) -> Record {
    out.clear();
    cut.clear();
    debug_assert_eq!(m.cube_counts.iter().sum::<u32>() as usize, m.cubes.len());
    let (mut lo, mut hi) = ([u16::MAX; 3], [0u16; 3]);
    let mut counts = [0u32; 6];
    let mut at = 0;
    for d in 0..6 {
        let (mut a, mut b) = ([16i32; 3], [-1i32; 3]);
        let n = (m.cube_counts[d] as usize).min(m.cubes.len() - at);
        for f in &m.cubes[at..at + n] {
            let w: [u32; 4] = bytemuck::cast(*f);
            if f.pos >> 19 & 1 == 0 { out.push(w); counts[d] += 1; } else { cut.push(w); counts[d] += 1 << 16; }
            for i in 0..3 {
                let v = (f.pos >> (4 * i) & 15) as i32;
                a[i] = a[i].min(v);
                b[i] = b[i].max(v);
            }
        }
        at += n;
        if n == 0 { continue; }
        // a face is flat: only the plane it lies in counts along its own axis
        let axis = [1, 1, 2, 2, 0, 0][d];
        for i in 0..3 {
            let (mut p, mut q) = (a[i], b[i] + 1);
            if i == axis { if d % 2 == 1 { p += 1; } else { q -= 1; } }
            lo[i] = lo[i].min(fix(p));
            hi[i] = hi[i].max(fix(q));
        }
    }
    out.extend_from_slice(cut);
    let models = (m.models.len() / 4).min(MAX_QUADS);
    let trans = (m.translucent.len() / 4).min(MAX_QUADS);
    for v in m.models[..models * 4].iter().chain(&m.translucent[..trans * 4]) {
        for i in 0..3 { lo[i] = lo[i].min(v.pos[i]); hi[i] = hi[i].max(v.pos[i]); }
        out.push(bytemuck::cast(*v));
    }
    // All quads in one plane (still water): they never cover each other, so no sorting.
    let t = &m.translucent[..trans * 4];
    let flat = t.is_empty() || (0..3).any(|i| t.iter().all(|v| v.pos[i] == t[0].pos[i]));
    if out.is_empty() { lo = [0; 3]; }
    Record {
        pos: [pos.x, pos.y, pos.z], base: 0, bounds: [lo[0], lo[1], lo[2], hi[0], hi[1], hi[2]],
        models: models as u32, counts, trans: trans as u32, flags: if flat { 0 } else { NEEDS_SORT },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vc_core::{CubeFace, ModelVertex};
    fn face(x: u32, y: u32, z: u32, d: u32, cut: bool) -> CubeFace {
        CubeFace { pos: x | y << 4 | z << 8 | d << 12 | (cut as u32) << 19, tex: 7, light: 0, ao: 0xff }
    }
    fn vert(p: [f32; 3]) -> ModelVertex {
        ModelVertex { pos: p.map(|v| ((v + 8.0) * 2048.0) as u16), layer: 0, uv: [0; 2], color: 0xffff, light: 0 }
    }
    const P: SectionPos = SectionPos { x: 1, y: -2, z: 3 };

    #[test]
    fn sizes_match_the_shaders() { assert_eq!((size_of::<Record>(), size_of::<Write>()), (64, 80)); }
    #[test]
    fn splits_solid_and_cutout_and_keeps_direction_order() {
        let m = MeshOutput {
            cubes: vec![face(1, 2, 3, 1, true), face(4, 2, 3, 1, false), face(5, 9, 3, 1, false), face(0, 2, 7, 4, true)],
            cube_counts: [0, 3, 0, 0, 1, 0], ..Default::default()
        };
        let (mut o, mut c) = (vec![], vec![]);
        let r = pack(P, &m, &mut o, &mut c);
        assert_eq!(r.counts, [0, 2 | 1 << 16, 0, 0, 1 << 16, 0]);
        let want: Vec<[u32; 4]> = [1, 2, 0, 3].iter().map(|&i| bytemuck::cast(m.cubes[i])).collect();
        assert_eq!(o, want);
        // up faces lie on top of blocks 2..=9: planes 3..=10; the west face spans y 2..3
        assert_eq!(r.bounds, [fix(0), fix(2), fix(3), fix(6), fix(10), fix(8)]);
    }
    #[test]
    fn flat_water_is_not_sorted_but_stairs_of_water_are() {
        let q = |y: f32| [[0., y, 0.], [0., y, 1.], [1., y, 1.], [1., y, 0.]].map(vert);
        let mut m = MeshOutput { translucent: [q(3.), q(3.)].concat(), ..Default::default() };
        let (mut o, mut c) = (vec![], vec![]);
        assert_eq!(pack(P, &m, &mut o, &mut c).flags & NEEDS_SORT, 0);
        m.translucent.extend(q(4.));
        let r = pack(P, &m, &mut o, &mut c);
        assert_eq!((r.flags & NEEDS_SORT, r.trans, o.len()), (NEEDS_SORT, 3, 12));
    }
    #[test]
    fn empty_mesh() { let (mut o, mut c) = (vec![], vec![]); let r = pack(P, &MeshOutput::default(), &mut o, &mut c); assert!(o.is_empty() && r.bounds == [0; 6]); }
}

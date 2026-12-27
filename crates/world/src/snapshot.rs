//! Padded section snapshots and biome tint blending.
use std::sync::Arc;
use vc_core::*;

/// [grass, foliage, water] rgb of one biome.
pub type BiomeTint = [[u8; 3]; 3];
/// Plains.
pub const DEFAULT_TINT: BiomeTint = [[0x91, 0xbd, 0x59], [0x77, 0xab, 0x2f], [0x3f, 0x76, 0xe4]];
/// Biome blend radius (the game's default "5x5").
const BLEND: usize = 2;

/// Colours of a biome at a column. The assets crate's colours depend on the position (swamp noise),
/// so the app implements this over `BiomeColors`.
pub trait BiomeTinter: Send + Sync {
    fn tint(&self, biome: u16, x: i32, z: i32) -> BiomeTint;
    /// False lets a section of one biome call `tint` once.
    fn positional(&self, _biome: u16) -> bool {
        true
    }
}
/// Fixed colours by biome id; ids past the end are `DEFAULT_TINT`.
impl BiomeTinter for Vec<BiomeTint> {
    fn tint(&self, biome: u16, _x: i32, _z: i32) -> BiomeTint {
        *self.get(biome as usize).unwrap_or(&DEFAULT_TINT)
    }
    fn positional(&self, _biome: u16) -> bool {
        false
    }
}

#[inline]
pub(crate) fn n27(dx: i32, dy: i32, dz: i32) -> usize {
    (((dy + 1) * 3 + dz + 1) * 3 + dx + 1) as usize
}

/// The 3x3x3 sections around one section, held by `Arc`: a snapshot not yet copied out.
pub struct Neighborhood {
    pub pos: SectionPos,
    pub version: u64,
    pub(crate) secs: [Option<Arc<Section>>; 27],
    pub(crate) tints: Arc<dyn BiomeTinter>,
    pub(crate) above_sky: bool,
}

pub fn empty_snapshot() -> Snapshot {
    Snapshot {
        pos: SectionPos { x: 0, y: 0, z: 0 },
        blocks: vec![AIR; PAD * PAD * PAD].into_boxed_slice().try_into().unwrap(),
        light: vec![0; PAD * PAD * PAD].into_boxed_slice().try_into().unwrap(),
        tints: vec![DEFAULT_TINT; 256].into_boxed_slice().try_into().unwrap(),
        version: 0,
    }
}

impl Neighborhood {
    /// Copies the 18x18x18 blocks and light and blends the tints into `out`.
    pub fn fill(&self, out: &mut Snapshot) {
        out.pos = self.pos;
        out.version = self.version;
        // (source start, destination start, length) for the three neighbours along one axis
        const SPAN: [(usize, usize, usize); 3] = [(15, 0, 1), (0, 1, 16), (0, 17, 1)];
        for (dy, &(sy, ty, ny)) in SPAN.iter().enumerate() {
            // Missing neighbours are air: open sky above the world, dark otherwise.
            let missing = if dy == 2 && self.above_sky { 0xf0 } else { 0 };
            for (dz, &(sz, tz, nz)) in SPAN.iter().enumerate() {
                for (dx, &(sx, tx, nx)) in SPAN.iter().enumerate() {
                    let sec = self.secs[(dy * 3 + dz) * 3 + dx].as_deref();
                    for y in 0..ny {
                        for z in 0..nz {
                            let d = idx18(tx, ty + y, tz + z);
                            match sec {
                                Some(s) if nx == 16 => {
                                    let a = idx16(0, sy + y, sz + z);
                                    let b: &mut [u16; 16] = (&mut out.blocks[d..d + 16]).try_into().unwrap();
                                    *b = s.blocks[a..a + 16].try_into().unwrap();
                                    let l: &mut [u8; 16] = (&mut out.light[d..d + 16]).try_into().unwrap();
                                    *l = s.light[a..a + 16].try_into().unwrap();
                                }
                                Some(s) => {
                                    let a = idx16(sx, sy + y, sz + z);
                                    out.blocks[d] = s.blocks[a];
                                    out.light[d] = s.light[a];
                                }
                                None => {
                                    out.blocks[d..d + nx].fill(AIR);
                                    out.light[d..d + nx].fill(missing);
                                }
                            }
                        }
                    }
                }
            }
        }
        self.fill_tints(&mut out.tints);
    }

    fn fill_tints(&self, out: &mut [BiomeTint; 256]) {
        // Biome of a 4x4 cell of the 3x3 chunks, taken at this section's middle height.
        let biome = |cx: usize, cz: usize| -> Option<u16> {
            let s = self.secs[n27(cx as i32 / 4 - 1, 0, cz as i32 / 4 - 1)].as_deref()?;
            Some(s.biomes[2 << 4 | (cz & 3) << 2 | (cx & 3)])
        };
        let own = biome(4, 4).unwrap_or(0);
        let (bx, bz) = (self.pos.x * 16, self.pos.z * 16);
        // Cells -1..=4 of the middle chunk cover the blend radius.
        let mut cells = [0u16; 36];
        let mut same = true;
        for cz in 0..6 {
            for cx in 0..6 {
                let b = biome(cx + 3, cz + 3).unwrap_or(own);
                same &= b == own;
                cells[cz * 6 + cx] = b;
            }
        }
        if same && !self.tints.positional(own) {
            out.fill(self.tints.tint(own, bx, bz));
            return;
        }
        const W: usize = 16 + 2 * BLEND;
        let mut grid = [[[0u16; 3]; 3]; W * W];
        for z in 0..W {
            for x in 0..W {
                let b = cells[((z + 4 - BLEND) / 4) * 6 + (x + 4 - BLEND) / 4];
                let c = self.tints.tint(b, bx + x as i32 - BLEND as i32, bz + z as i32 - BLEND as i32);
                grid[z * W + x] = c.map(|rgb| rgb.map(u16::from));
            }
        }
        // Box filter, one axis at a time.
        const N: usize = 2 * BLEND + 1;
        let mut rows = [[[0u16; 3]; 3]; W * 16];
        for z in 0..W {
            for x in 0..16 {
                for k in 0..3 {
                    for c in 0..3 {
                        rows[z * 16 + x][k][c] = (0..N).map(|d| grid[z * W + x + d][k][c]).sum();
                    }
                }
            }
        }
        for z in 0..16 {
            for x in 0..16 {
                for k in 0..3 {
                    for c in 0..3 {
                        let sum: u16 = (0..N).map(|d| rows[(z + d) * 16 + x][k][c]).sum();
                        out[z << 4 | x][k][c] = (sum / (N * N) as u16) as u8;
                    }
                }
            }
        }
    }
}

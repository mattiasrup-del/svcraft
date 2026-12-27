//! The chunk store. Owned by the world thread; other threads only ever see `Arc<Section>`s.
use crate::{anvil::LoadedChunk, snapshot::*};
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;
use vc_core::*;

/// Small multiply-rotate hasher for position keys.
#[derive(Default)]
pub struct FastHasher(u64);
impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 29)
    }
    #[inline]
    fn write(&mut self, b: &[u8]) {
        for &c in b {
            self.add(c as u64);
        }
    }
    #[inline]
    fn write_i32(&mut self, v: i32) {
        self.add(v as u32 as u64);
    }
}
impl FastHasher {
    #[inline]
    fn add(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}
pub type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;
pub type FastSet<K> = HashSet<K, BuildHasherDefault<FastHasher>>;

pub(crate) struct Column {
    /// One per section of the world height, never missing.
    pub secs: Vec<Arc<Section>>,
    pub versions: Vec<u64>,
}

pub struct World {
    pub table: Arc<BlockTable>,
    pub min_section: i32,
    pub height_sections: usize,
    pub has_sky: bool,
    pub(crate) chunks: FastMap<ChunkPos, Column>,
    pub(crate) dirty: FastSet<SectionPos>,
    /// Chunks unloaded since the last `take_unloaded`.
    unloaded: Vec<ChunkPos>,
    version: u64,
    biome_tints: Arc<dyn BiomeTinter>,
}

pub fn blank_section(sky: u8) -> Arc<Section> {
    Arc::new(Section {
        blocks: vec![AIR; 4096].into_boxed_slice().try_into().unwrap(),
        light: vec![sky << 4; 4096].into_boxed_slice().try_into().unwrap(),
        biomes: [0; 64],
        non_air: 0,
    })
}

impl World {
    /// Overworld height (sections -4..=19); `Login` changes it.
    pub fn new(table: Arc<BlockTable>) -> World {
        World {
            table,
            min_section: -4,
            height_sections: 24,
            has_sky: true,
            chunks: FastMap::default(),
            dirty: FastSet::default(),
            unloaded: Vec::new(),
            version: 0,
            biome_tints: Arc::new(Vec::<BiomeTint>::new()),
        }
    }
    /// Where the biome colours come from (default: plains everywhere).
    pub fn set_biome_tinter(&mut self, tinter: Arc<dyn BiomeTinter>) {
        self.biome_tints = tinter;
        let all: Vec<SectionPos> = self.sections().collect();
        for p in all {
            self.dirty.insert(p);
        }
        self.bump_dirty();
    }

    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }
    pub fn is_loaded(&self, c: ChunkPos) -> bool {
        self.chunks.contains_key(&c)
    }
    /// Every loaded section position.
    pub fn sections(&self) -> impl Iterator<Item = SectionPos> + '_ {
        let (min, n) = (self.min_section, self.height_sections as i32);
        self.chunks.keys().flat_map(move |c| (min..min + n).map(move |y| SectionPos { x: c.x, y, z: c.z }))
    }
    pub fn section(&self, p: SectionPos) -> Option<&Arc<Section>> {
        let i = usize::try_from(p.y - self.min_section).ok()?;
        self.chunks.get(&ChunkPos { x: p.x, z: p.z })?.secs.get(i)
    }
    /// A section can be meshed well once the eight chunks around it are there.
    pub fn is_ready(&self, p: SectionPos) -> bool {
        (-1..=1).all(|dx| (-1..=1).all(|dz| self.chunks.contains_key(&ChunkPos { x: p.x + dx, z: p.z + dz })))
    }
    /// Air outside the loaded world.
    pub fn block(&self, p: BlockPos) -> StateId {
        self.section(p.section()).map_or(AIR, |s| s.blocks[local(p)])
    }
    /// Packed light (block | sky << 4).
    pub fn light(&self, p: BlockPos) -> u8 {
        let outside = if p.y >= (self.min_section + self.height_sections as i32) * 16 && self.has_sky { 0xf0 } else { 0 };
        self.section(p.section()).map_or(outside, |s| s.light[local(p)])
    }

    /// Cheap (27 `Arc` clones): the worker thread turns it into the padded arrays. None if not loaded.
    pub fn neighborhood(&self, pos: SectionPos) -> Option<Neighborhood> {
        let i = usize::try_from(pos.y - self.min_section).ok()?;
        let version = *self.chunks.get(&ChunkPos { x: pos.x, z: pos.z })?.versions.get(i)?;
        let mut secs: [Option<Arc<Section>>; 27] = Default::default();
        for dz in -1..=1i32 {
            for dx in -1..=1i32 {
                let Some(col) = self.chunks.get(&ChunkPos { x: pos.x + dx, z: pos.z + dz }) else { continue };
                for dy in -1..=1i32 {
                    let y = i as i32 + dy;
                    if y >= 0 {
                        secs[n27(dx, dy, dz)] = col.secs.get(y as usize).cloned();
                    }
                }
            }
        }
        let top = self.min_section + self.height_sections as i32;
        let above_sky = self.has_sky && pos.y + 1 >= top;
        Some(Neighborhood { pos, version, secs, tints: self.biome_tints.clone(), above_sky })
    }
    /// The padded snapshot, built on the calling thread.
    pub fn snapshot(&self, pos: SectionPos) -> Option<Snapshot> {
        let n = self.neighborhood(pos)?;
        let mut s = empty_snapshot();
        n.fill(&mut s);
        Some(s)
    }

    /// Loaded sections changed since the last call, each once.
    pub fn take_dirty(&mut self) -> Vec<SectionPos> {
        std::mem::take(&mut self.dirty).into_iter().filter(|p| self.section(*p).is_some()).collect()
    }
    pub fn take_unloaded(&mut self) -> Vec<ChunkPos> {
        std::mem::take(&mut self.unloaded)
    }

    /// New versions for everything currently dirty.
    fn bump_dirty(&mut self) {
        self.version += 1;
        let (v, min) = (self.version, self.min_section);
        for p in &self.dirty {
            if let Some(c) = self.chunks.get_mut(&ChunkPos { x: p.x, z: p.z }) {
                if let Some(slot) = usize::try_from(p.y - min).ok().and_then(|i| c.versions.get_mut(i)) {
                    *slot = v;
                }
            }
        }
    }
    /// Marks every section whose snapshot holds this block (borders and diagonals included).
    #[inline]
    pub(crate) fn mark(&mut self, p: BlockPos) {
        let s = p.section();
        let range = |v: i32| match v & 15 {
            0 => (-1, 0),
            15 => (0, 1),
            _ => (0, 0),
        };
        let ((x0, x1), (y0, y1), (z0, z1)) = (range(p.x), range(p.y), range(p.z));
        for dx in x0..=x1 {
            for dy in y0..=y1 {
                for dz in z0..=z1 {
                    self.dirty.insert(SectionPos { x: s.x + dx, y: s.y + dy, z: s.z + dz });
                }
            }
        }
    }
    fn mark_chunk_area(&mut self, c: ChunkPos) {
        let (min, n) = (self.min_section, self.height_sections as i32);
        for dx in -1..=1 {
            for dz in -1..=1 {
                if self.chunks.contains_key(&ChunkPos { x: c.x + dx, z: c.z + dz }) {
                    for y in min..min + n {
                        self.dirty.insert(SectionPos { x: c.x + dx, y, z: c.z + dz });
                    }
                }
            }
        }
    }

    /// Puts a column in. `sections[0]` is section `min_section`; None = air.
    /// Missing air sections get full sky light above the highest given one and darkness below it.
    pub fn insert_chunk(&mut self, pos: ChunkPos, min_section: i32, sections: &[Option<Arc<Section>>]) {
        let top = sections.iter().rposition(|s| s.is_some()).map_or(i32::MIN, |i| min_section + i as i32);
        let (dark, lit) = (blank_section(0), blank_section(if self.has_sky { 15 } else { 0 }));
        let secs: Vec<_> = (self.min_section..self.min_section + self.height_sections as i32)
            .map(|y| {
                let given = usize::try_from(y - min_section).ok().and_then(|i| sections.get(i)).cloned().flatten();
                given.unwrap_or_else(|| if y > top { lit.clone() } else { dark.clone() })
            })
            .collect();
        let versions = vec![0; secs.len()];
        self.chunks.insert(pos, Column { secs, versions });
        self.mark_chunk_area(pos);
        self.bump_dirty();
    }
    /// Inserts chunks from the Anvil reader and computes light for those saved without it.
    pub fn load(&mut self, chunks: Vec<LoadedChunk>) {
        let mut unlit = Vec::new();
        for c in chunks {
            if !c.has_light {
                unlit.push(c.pos);
            }
            self.insert_chunk(c.pos, c.min_section, &c.sections);
        }
        if !unlit.is_empty() {
            self.compute_light(&unlit);
        }
    }
    pub fn unload(&mut self, pos: ChunkPos) {
        if self.chunks.remove(&pos).is_some() {
            self.unloaded.push(pos);
            self.mark_chunk_area(pos);
            self.bump_dirty();
        }
    }

    /// Sets a block and updates light. Returns false if not loaded or unchanged.
    pub fn set_block(&mut self, p: BlockPos, state: StateId) -> bool {
        let changed = self.put_block(p, state);
        if changed {
            self.update_light(&[p]);
            self.bump_dirty();
        }
        changed
    }
    fn put_block(&mut self, p: BlockPos, state: StateId) -> bool {
        let Ok(i) = usize::try_from((p.y >> 4) - self.min_section) else { return false };
        let Some(c) = self.chunks.get_mut(&ChunkPos { x: p.x >> 4, z: p.z >> 4 }) else { return false };
        let Some(sec) = c.secs.get_mut(i) else { return false };
        let at = local(p);
        let old = sec.blocks[at];
        if old == state || state as usize >= self.table.states.len() {
            return false;
        }
        let s = Arc::make_mut(sec);
        s.blocks[at] = state;
        s.non_air = s.non_air + (state != AIR) as u16 - (old != AIR) as u16;
        self.mark(p);
        true
    }

    pub fn apply(&mut self, ev: WorldEvent) {
        match ev {
            WorldEvent::Login { dimension, min_y, height, .. } => {
                let old: Vec<_> = self.chunks.keys().copied().collect();
                self.unloaded.extend(old);
                self.chunks.clear();
                self.dirty.clear();
                self.min_section = min_y >> 4;
                self.height_sections = (height >> 4).max(0) as usize;
                self.has_sky = !dimension.ends_with("the_nether") && !dimension.ends_with("the_end");
            }
            WorldEvent::Chunk { pos, min_section, sections } => self.insert_chunk(pos, min_section, &sections),
            WorldEvent::Light { pos, min_section, light } => {
                let min = self.min_section;
                if let Some(c) = self.chunks.get_mut(&pos) {
                    for (i, l) in light.into_iter().enumerate() {
                        let k = min_section + i as i32 - min;
                        if let (Some(l), Some(sec)) = (l, usize::try_from(k).ok().and_then(|k| c.secs.get_mut(k))) {
                            Arc::make_mut(sec).light = l;
                        }
                    }
                    self.mark_chunk_area(pos);
                    self.bump_dirty();
                }
            }
            WorldEvent::Unload(c) => self.unload(c),
            WorldEvent::Block(p, s) => {
                self.set_block(p, s);
            }
            WorldEvent::Blocks(list) => {
                let changed: Vec<BlockPos> = list.into_iter().filter(|&(p, s)| self.put_block(p, s)).map(|(p, _)| p).collect();
                if !changed.is_empty() {
                    self.update_light(&changed);
                    self.bump_dirty();
                }
            }
            _ => {}
        }
    }
}

#[inline(always)]
pub(crate) fn local(p: BlockPos) -> usize {
    idx16((p.x & 15) as usize, (p.y & 15) as usize, (p.z & 15) as usize)
}

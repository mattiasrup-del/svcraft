//! Sky and block light: full computation for new columns and incremental updates.
//! A step costs max(1, opacity of the entered block); sky light 15 falls without loss through clear blocks.
//! A side that a partly see-through block fully covers (slab, stair) stops light.
use crate::store::{local, World};
use std::collections::VecDeque;
use std::sync::Arc;
use vc_core::*;

#[derive(Clone, Copy, PartialEq)]
enum Channel {
    Block,
    Sky,
}
impl Channel {
    #[inline]
    fn shift(self) -> u32 {
        if self == Channel::Sky {
            4
        } else {
            0
        }
    }
}

#[inline]
fn step(p: BlockPos, d: Dir) -> BlockPos {
    let n = d.normal();
    BlockPos { x: p.x + n[0], y: p.y + n[1], z: p.z + n[2] }
}

impl World {
    #[inline]
    fn get_light(&self, p: BlockPos, ch: Channel) -> Option<u8> {
        self.section(p.section()).map(|s| (s.light[local(p)] >> ch.shift()) & 15)
    }
    #[inline]
    fn put_light(&mut self, p: BlockPos, ch: Channel, v: u8) {
        let i = ((p.y >> 4) - self.min_section) as usize;
        let c = self.chunks.get_mut(&ChunkPos { x: p.x >> 4, z: p.z >> 4 }).expect("lit block is loaded");
        let s = Arc::make_mut(&mut c.secs[i]);
        let at = local(p);
        let new = s.light[at] & !(15 << ch.shift()) | v << ch.shift();
        if new != s.light[at] {
            s.light[at] = new;
            self.mark(p);
        }
    }
    #[inline]
    fn info(&self, p: BlockPos) -> &StateInfo {
        &self.table.states[self.block(p) as usize]
    }
    /// Light arriving at `to` from a neighbour holding `v`; `d` points from the neighbour to `to`.
    /// `from` is None for the open sky above the world.
    #[inline]
    fn arriving(&self, v: u8, from: Option<BlockPos>, to: BlockPos, d: Dir, ch: Channel) -> u8 {
        let t = self.info(to);
        let covers = |s: &StateInfo, side: Dir| s.opacity < 15 && s.occludes >> side as u8 & 1 != 0;
        if covers(t, d.opposite()) || from.is_some_and(|f| covers(self.info(f), d)) {
            return 0;
        }
        if ch == Channel::Sky && d == Dir::Down && v == 15 && t.opacity == 0 {
            return 15;
        }
        v.saturating_sub(t.opacity.max(1))
    }
    fn top_y(&self) -> i32 {
        (self.min_section + self.height_sections as i32) * 16 - 1
    }
    /// What a block has without any neighbour: its own emission, or the sky for the top layer.
    fn source(&self, p: BlockPos, ch: Channel) -> u8 {
        match ch {
            Channel::Block => self.info(p).emission.min(15),
            Channel::Sky if p.y == self.top_y() && self.has_sky => self.arriving(15, None, p, Dir::Down, ch),
            Channel::Sky => 0,
        }
    }

    fn spread(&mut self, queue: &mut VecDeque<BlockPos>, ch: Channel) {
        while let Some(p) = queue.pop_front() {
            let Some(v) = self.get_light(p, ch) else { continue };
            if v <= 1 {
                continue;
            }
            for d in Dir::ALL {
                let n = step(p, d);
                let Some(have) = self.get_light(n, ch) else { continue };
                if have >= v {
                    continue;
                }
                let new = self.arriving(v, Some(p), n, d, ch);
                if new > have {
                    self.put_light(n, ch, new);
                    queue.push_back(n);
                }
            }
        }
    }

    /// Incremental update after the blocks at `changed` were replaced.
    pub(crate) fn update_light(&mut self, changed: &[BlockPos]) {
        for ch in [Channel::Block, Channel::Sky] {
            if ch == Channel::Sky && !self.has_sky {
                continue;
            }
            // Take away everything that may have come through the changed blocks, then let it flow back.
            let mut remove = VecDeque::new();
            let mut add = VecDeque::new();
            let mut reseed = Vec::new();
            for &p in changed {
                let Some(v) = self.get_light(p, ch) else { continue };
                self.put_light(p, ch, 0);
                remove.push_back((p, v));
                reseed.push(p);
                add.extend(Dir::ALL.map(|d| step(p, d)));
            }
            while let Some((p, v)) = remove.pop_front() {
                for d in Dir::ALL {
                    let n = step(p, d);
                    let Some(have) = self.get_light(n, ch) else { continue };
                    if have == 0 {
                        continue;
                    }
                    if have < v || (ch == Channel::Sky && d == Dir::Down && v == 15 && have == 15) {
                        self.put_light(n, ch, 0);
                        remove.push_back((n, have));
                        reseed.push(n);
                    } else {
                        add.push_back(n);
                    }
                }
            }
            for p in reseed {
                let s = self.source(p, ch);
                if s > self.get_light(p, ch).unwrap_or(15) {
                    self.put_light(p, ch, s);
                    add.push_back(p);
                }
            }
            self.spread(&mut add, ch);
        }
    }

    /// Computes light from scratch for these loaded columns, taking in what their lit neighbours send over.
    pub fn compute_light(&mut self, columns: &[ChunkPos]) {
        let columns: Vec<ChunkPos> = columns.iter().copied().filter(|c| self.is_loaded(*c)).collect();
        let set: crate::FastSet<ChunkPos> = columns.iter().copied().collect();
        for &c in &columns {
            for s in &mut self.chunks.get_mut(&c).unwrap().secs {
                if s.light.iter().any(|&l| l != 0) {
                    Arc::make_mut(s).light.fill(0);
                }
            }
        }
        let (y0, y1) = (self.min_section * 16, self.top_y());
        let mut block_q = VecDeque::new();
        let mut sky_q = VecDeque::new();
        for &c in &columns {
            let (bx, bz) = (c.x * 16, c.z * 16);
            for k in 0..self.height_sections {
                let sec = self.chunks[&c].secs[k].clone();
                if sec.non_air == 0 {
                    continue;
                }
                let base = (self.min_section + k as i32) * 16;
                for (i, &b) in sec.blocks.iter().enumerate() {
                    let e = self.table.states[b as usize].emission.min(15);
                    if e > 0 {
                        let p = BlockPos { x: bx + (i & 15) as i32, y: base + (i >> 8) as i32, z: bz + (i >> 4 & 15) as i32 };
                        self.put_light(p, Channel::Block, e);
                        block_q.push_back(p);
                    }
                }
            }
            // Straight-down sky light first; only its edges need the flood.
            if self.has_sky {
                let mut floor = [[y1 + 1; 16]; 16];
                for z in 0..16 {
                    for x in 0..16 {
                        let mut above = None;
                        let mut y = y1;
                        while y >= y0 {
                            let p = BlockPos { x: bx + x, y, z: bz + z };
                            if self.arriving(15, above, p, Dir::Down, Channel::Sky) != 15 {
                                break;
                            }
                            self.put_light(p, Channel::Sky, 15);
                            above = Some(p);
                            floor[z as usize][x as usize] = y;
                            y -= 1;
                        }
                        // The first block under the open part (leaves, water) still gets light from above.
                        if y >= y0 {
                            let p = BlockPos { x: bx + x, y, z: bz + z };
                            let v = self.arriving(15, above, p, Dir::Down, Channel::Sky);
                            if v > 0 {
                                self.put_light(p, Channel::Sky, v);
                                sky_q.push_back(p);
                            }
                        }
                    }
                }
                for z in 0..16usize {
                    for x in 0..16usize {
                        let mut reach = floor[z][x];
                        for (nx, nz) in [(x.wrapping_sub(1), z), (x + 1, z), (x, z.wrapping_sub(1)), (x, z + 1)] {
                            // Across the chunk border we do not know the floor: seed the whole column.
                            reach = reach.max(if nx < 16 && nz < 16 { floor[nz][nx] } else { y1 + 1 });
                        }
                        let own = floor[z][x];
                        for y in own..reach.max(own + 1).min(y1 + 1) {
                            sky_q.push_back(BlockPos { x: bx + x as i32, y, z: bz + z as i32 });
                        }
                    }
                }
            }
            // Light coming in from lit neighbours.
            for d in [Dir::West, Dir::East, Dir::North, Dir::South] {
                let n = d.normal();
                let other = ChunkPos { x: c.x + n[0], z: c.z + n[2] };
                if set.contains(&other) || !self.is_loaded(other) {
                    continue;
                }
                for y in y0..=y1 {
                    for t in 0..16 {
                        let p = match d {
                            Dir::West => BlockPos { x: bx - 1, y, z: bz + t },
                            Dir::East => BlockPos { x: bx + 16, y, z: bz + t },
                            Dir::North => BlockPos { x: bx + t, y, z: bz - 1 },
                            _ => BlockPos { x: bx + t, y, z: bz + 16 },
                        };
                        let l = self.light(p);
                        if l & 15 > 1 {
                            block_q.push_back(p);
                        }
                        if l >> 4 > 1 {
                            sky_q.push_back(p);
                        }
                    }
                }
            }
        }
        self.spread(&mut block_q, Channel::Block);
        self.spread(&mut sky_q, Channel::Sky);
        for c in columns {
            let (min, n) = (self.min_section, self.height_sections as i32);
            self.dirty.extend((min..min + n).map(|y| SectionPos { x: c.x, y, z: c.z }));
        }
    }
}

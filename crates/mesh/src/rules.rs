//! Per-face texture choices that depend on the neighbours. Only states flagged when the table
//! is first seen are asked, so blocks without rules cost one bit test.
use crate::{OFF, OPAQUE};
use std::sync::Arc;
use vc_core::*;
use vc_world::States;

/// What a connected-texture rule may look at: the face and the blocks within one of it.
pub struct FaceContext<'a> {
    pub snap: &'a Snapshot,
    pub table: &'a BlockTable,
    /// `idx18` of the block.
    pub cell: usize,
    pub face: Dir,
}
impl FaceContext<'_> {
    pub fn state(&self) -> StateId {
        self.snap.blocks[self.cell]
    }
    /// The block at an offset of -1..=1 on each axis.
    pub fn neighbour(&self, dx: i32, dy: i32, dz: i32) -> StateId {
        let step = (dy as isize * PAD as isize + dz as isize) * PAD as isize + dx as isize;
        self.snap.blocks[(self.cell as isize + step) as usize]
    }
    /// World position of the block (for repeating and random rules).
    pub fn pos(&self) -> [i32; 3] {
        let (x, y, z) = (self.cell % PAD, self.cell / (PAD * PAD), self.cell / PAD % PAD);
        let p = self.snap.pos;
        [p.x * 16 + x as i32 - 1, p.y * 16 + y as i32 - 1, p.z * 16 + z as i32 - 1]
    }
}

/// The connected-texture hook.
pub trait FaceRules: Send + Sync {
    /// Asked once per state; only these states reach `layer`.
    fn has_rule(&self, state: StateId) -> bool;
    /// Texture layer for this face; return `layer` to leave it.
    fn layer(&self, face: &FaceContext, layer: u16) -> u16;
}

#[derive(Clone, Default)]
pub struct Rules {
    pub connected: Option<Arc<dyn FaceRules>>,
    /// Block ids (`StateInfo::block`) whose sides take the top texture where the block in front
    /// and one lower is the same block.
    pub better_grass: Vec<u16>,
    /// States of those blocks that are snow covered: their sides join only each other and take
    /// the look of `snow[0]`.
    pub snowy: Vec<StateId>,
    /// Thin layers (snow, moss carpet, ...) that are also drawn under a model block next to them.
    pub snow: Vec<StateId>,
    /// Model states that never get a layer drawn under them.
    pub no_snow: Vec<StateId>,
}

impl Rules {
    /// Better Grass and Better Snow as set in LambdaBetterGrass's `bettergrass.json`
    /// (FANCY grass, any better snow mode but OFF). None if the text is not JSON.
    pub fn from_bettergrass(json: &str, states: &States, table: &BlockTable) -> Option<Rules> {
        let v: serde_json::Value = serde_json::from_str(json).ok()?;
        let mut r = Rules::default();
        let full = |n: &str| if n.contains(':') { n.to_string() } else { format!("minecraft:{n}") };
        let block = |n: &str| states.default_id(&full(n)).map(|id| table.states[id as usize].block);
        let general = &v["general"];
        if general["betterGrassMode"].as_str() != Some("OFF") {
            let on = &general["blocks"];
            for (key, name) in [
                ("grassBlocks", "grass_block"),
                ("dirtPaths", "dirt_path"),
                ("farmLands", "farmland"),
                ("podzol", "podzol"),
                ("mycelium", "mycelium"),
                ("crimsonNylium", "crimson_nylium"),
                ("warpedNylium", "warped_nylium"),
            ] {
                if on[key].as_bool() == Some(true) {
                    r.better_grass.extend(block(name));
                }
            }
            for n in on["moreBlocks"].as_array().into_iter().flatten().filter_map(|n| n.as_str()) {
                r.better_grass.extend(block(n));
            }
            if on["snowy"].as_bool() == Some(true) {
                for name in ["grass_block", "podzol", "mycelium"] {
                    r.snowy.extend(states.id(&full(name), &mut [("snowy", "true")]));
                }
            }
        }
        let snow = &v["betterSnow"];
        let names = |k: &str| snow[k].as_array().into_iter().flatten().filter_map(|n| n.as_str()).collect::<Vec<_>>();
        // snowy sides need the snow look even with better snow off
        r.snow.extend(states.default_id("minecraft:snow"));
        if snow["betterSnowMode"].as_str() != Some("OFF") {
            r.snow = names("snowLayers").iter().filter_map(|n| states.default_id(&full(n))).collect();
            for entry in names("excludedBlocks") {
                match entry.split_once('[') {
                    None => {
                        // every state of the block
                        let Some(b) = block(entry) else { continue };
                        r.no_snow.extend((0..table.states.len()).filter(|&i| table.states[i].block == b).map(|i| i as StateId));
                    }
                    Some((name, prop)) => {
                        let prop = prop.trim_end_matches(']');
                        let (key, value) = prop.split_once('=').unwrap_or((prop, "true"));
                        for wet in ["false", "true"] {
                            r.no_snow.extend(states.id(&full(name), &mut [(key, value), ("waterlogged", wet)]));
                        }
                        r.no_snow.extend(states.id(&full(name), &mut [(key, value)]));
                    }
                }
            }
        } else {
            // layers stay known for the snowy sides, but nothing is drawn under anything
            r.no_snow = (0..table.states.len()).map(|i| i as StateId).collect();
        }
        Some(r)
    }

    fn takes_snow(&self, table: &BlockTable, state: StateId) -> bool {
        let s = &table.states[state as usize];
        !self.snow.is_empty()
            && matches!(s.shape, Shape::Model(_))
            && s.occludes & 0x3f != 0x3f
            && !self.no_snow.contains(&state)
            && !self.snow.iter().any(|&l| table.states[l as usize].block == s.block)
    }
    pub(crate) fn applies(&self, table: &BlockTable, state: StateId) -> bool {
        self.better_grass.contains(&table.states[state as usize].block)
            || self.connected.as_ref().is_some_and(|c| c.has_rule(state))
            || self.takes_snow(table, state)
    }
    /// The layer to draw in the cell of a model block: one stands beside it and it rests on a
    /// full block.
    pub(crate) fn snow_under(&self, snap: &Snapshot, table: &BlockTable, cells: &[u16], cell: usize) -> Option<StateId> {
        if !self.takes_snow(table, snap.blocks[cell]) || cells[cell - PAD * PAD] & OPAQUE == 0 {
            return None;
        }
        [cell - 1, cell + 1, cell - PAD, cell + PAD].into_iter().find_map(|n| {
            let block = table.states[snap.blocks[n] as usize].block;
            self.snow.iter().copied().find(|&l| table.states[l as usize].block == block)
        })
    }
    /// None if the side stays as it is, else the state whose top it shows.
    fn grass_step(&self, snap: &Snapshot, table: &BlockTable, cell: usize, face: Dir) -> Option<bool> {
        if matches!(face, Dir::Up | Dir::Down) {
            return None;
        }
        let here = snap.blocks[cell];
        let block = table.states[here as usize].block;
        if !self.better_grass.contains(&block) {
            return None;
        }
        let other = snap.blocks[(cell as isize + OFF[face as usize]) as usize - PAD * PAD];
        let snowy = self.snowy.contains(&here);
        (table.states[other as usize].block == block && self.snowy.contains(&other) == snowy).then_some(snowy)
    }
    pub(crate) fn layer(&self, snap: &Snapshot, table: &BlockTable, cell: usize, face: Dir, layer: u16) -> u16 {
        match &self.connected {
            Some(c) if c.has_rule(snap.blocks[cell]) => c.layer(&FaceContext { snap, table, cell, face }, layer),
            _ => layer,
        }
    }
    /// The first snow layer's model or cube.
    fn snow_shape<'t>(&self, table: &'t BlockTable) -> Option<&'t Shape> {
        Some(&table.states[*self.snow.first()? as usize].shape)
    }
    fn snow_look(&self, table: &BlockTable) -> Option<(u16, Tint, [u8; 3])> {
        match self.snow_shape(table)? {
            Shape::Model(v) => v.first()?.iter().find(|q| q.face == Dir::Up).map(|q| (q.layer, q.tint, q.fixed)),
            Shape::Cube(v) => v.first().map(|c| (c[1].layer, c[1].tint, c[1].fixed)),
            _ => None,
        }
    }
    pub(crate) fn cube_face(&self, snap: &Snapshot, table: &BlockTable, cell: usize, face: Dir, all: &[CubeSide; 6], side: &mut CubeSide) {
        match self.grass_step(snap, table, cell, face) {
            Some(false) => *side = all[Dir::Up as usize],
            Some(true) => {
                if let Some((layer, tint, fixed)) = self.snow_look(table) {
                    *side = CubeSide { layer, tint, fixed, rot: 0 };
                }
            }
            None => side.layer = self.layer(snap, table, cell, face, side.layer),
        }
    }
    /// The quads whose tops this side of a model block is to show, if it changes.
    pub(crate) fn better_grass_top<'q>(&self, snap: &Snapshot, table: &'q BlockTable, cell: usize, face: Dir, own: &'q [ModelQuad]) -> Option<&'q [ModelQuad]> {
        if !self.grass_step(snap, table, cell, face)? {
            return Some(own);
        }
        match self.snow_shape(table)? {
            Shape::Model(v) => v.first().map(|q| q.as_slice()),
            _ => None,
        }
    }
}

//! A rough stand-in BlockTable guessed from blocks.json, for tests and benchmarks until the
//! assets crate is wired in. Shapes are approximate; texture layer = block number.
use std::io;
use std::path::Path;
use std::sync::Arc;
use vc_core::*;

fn box_quads(min: [f32; 3], max: [f32; 3], layer: u16) -> Vec<ModelQuad> {
    Dir::ALL
        .iter()
        .map(|&d| {
            let c = CORNERS[d as usize].map(|c| std::array::from_fn(|a| if c[a] == 0 { min[a] } else { max[a] }));
            let edge = match d {
                Dir::Down => min[1] <= 0.0,
                Dir::Up => max[1] >= 1.0,
                Dir::North => min[2] <= 0.0,
                Dir::South => max[2] >= 1.0,
                Dir::West => min[0] <= 0.0,
                Dir::East => max[0] >= 1.0,
            };
            ModelQuad {
                pos: c,
                uv: [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]],
                layer,
                tint: Tint::None,
                fixed: [255; 3],
                cull: edge.then_some(d),
                face: d,
                shade: true,
            }
        })
        .collect()
}

/// Unit cube corners per face, in the contract's order (uv 00, 01, 11, 10).
pub const CORNERS: [[[u8; 3]; 4]; 6] = [
    [[0, 0, 1], [0, 0, 0], [1, 0, 0], [1, 0, 1]],
    [[0, 1, 0], [0, 1, 1], [1, 1, 1], [1, 1, 0]],
    [[1, 1, 0], [1, 0, 0], [0, 0, 0], [0, 1, 0]],
    [[0, 1, 1], [0, 0, 1], [1, 0, 1], [1, 1, 1]],
    [[0, 1, 0], [0, 0, 0], [0, 0, 1], [0, 1, 1]],
    [[1, 1, 1], [1, 0, 1], [1, 0, 0], [1, 1, 0]],
];

pub fn air_info() -> StateInfo {
    StateInfo {
        shape: Shape::Empty,
        layer: Layer::Solid,
        occludes: 0,
        waterlogged: false,
        emission: 0,
        opacity: 0,
        ao: false,
        cull_same: false,
        collision: Vec::new(),
        block: 0,
    }
}
pub fn cube_info(layer: u16) -> StateInfo {
    StateInfo {
        shape: Shape::Cube(vec![[CubeSide { layer, rot: 0, tint: Tint::None, fixed: [255; 3] }; 6]]),
        occludes: 0x3f,
        opacity: 15,
        ao: true,
        collision: vec![Aabb { min: [0.0; 3], max: [1.0; 3] }],
        ..air_info()
    }
}
/// A box smaller than the block (slab, carpet, snow).
pub fn box_info(min: [f32; 3], max: [f32; 3], layer: u16) -> StateInfo {
    let mut occludes = 0;
    let full = |a: usize, b: usize| min[a] <= 0.0 && max[a] >= 1.0 && min[b] <= 0.0 && max[b] >= 1.0;
    if full(0, 2) && min[1] <= 0.0 {
        occludes |= 1 << Dir::Down as u8;
    }
    if full(0, 2) && max[1] >= 1.0 {
        occludes |= 1 << Dir::Up as u8;
    }
    StateInfo {
        shape: Shape::Model(vec![Arc::new(box_quads(min, max, layer))]),
        occludes,
        collision: vec![Aabb { min, max }],
        ..air_info()
    }
}
fn cross_info(layer: u16) -> StateInfo {
    let quad = |a: [f32; 2], b: [f32; 2]| ModelQuad {
        pos: [[a[0], 1.0, a[1]], [a[0], 0.0, a[1]], [b[0], 0.0, b[1]], [b[0], 1.0, b[1]]],
        uv: [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]],
        layer,
        tint: Tint::None,
        fixed: [255; 3],
        cull: None,
        face: Dir::Up,
        shade: false,
    };
    let (l, h) = (0.15, 0.85);
    let q = vec![quad([l, l], [h, h]), quad([h, h], [l, l]), quad([l, h], [h, l]), quad([h, l], [l, h])];
    StateInfo { shape: Shape::Model(vec![Arc::new(q)]), layer: Layer::Cutout, ..air_info() }
}

pub fn dev_table(blocks_json: &Path) -> io::Result<BlockTable> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(blocks_json)?)?;
    let mut states: Vec<StateInfo> = Vec::new();
    let mut names = Vec::new();
    for (block, (name, def)) in v.as_object().into_iter().flatten().enumerate() {
        names.push(name.clone());
        let n = name.trim_start_matches("minecraft:");
        let kind = def["definition"]["type"].as_str().unwrap_or("").trim_start_matches("minecraft:");
        let layer = block as u16;
        for st in def["states"].as_array().into_iter().flatten() {
            let id = st["id"].as_u64().unwrap_or(0) as usize;
            let prop = |k: &str| st["properties"][k].as_str().unwrap_or("");
            let plant = ["flower", "tall_grass", "sapling", "bush", "mushroom", "dry_vegetation", "crop", "roots", "double_plant", "sugar_cane", "torch"]
                .iter()
                .any(|p| kind.contains(p))
                || ["short_grass", "fern", "tall_grass", "large_fern", "dead_bush", "seagrass", "tall_seagrass", "kelp", "kelp_plant", "vine"]
                    .contains(&n);
            let mut s = if kind.contains("air") && !n.contains("stair") {
                air_info()
            } else if kind == "liquid" {
                let water = n == "water";
                let level: u8 = prop("level").parse().unwrap_or(0);
                StateInfo {
                    // the state's level 0 = source; core's level is the amount, 8 = source or falling
                    shape: Shape::Fluid { water, level: if level == 0 || level >= 8 { 8 } else { 8 - level } },
                    layer: if water { Layer::Translucent } else { Layer::Solid },
                    emission: if water { 0 } else { 15 },
                    opacity: 1,
                    ..air_info()
                }
            } else if plant {
                let mut s = cross_info(layer);
                s.emission = if n.contains("torch") { 14 } else { 0 };
                s
            } else if kind.contains("slab") && prop("type") != "double" {
                let (a, b) = if prop("type") == "top" { (0.5, 1.0) } else { (0.0, 0.5) };
                box_info([0.0, a, 0.0], [1.0, b, 1.0], layer)
            } else if kind.contains("snow_layer") {
                let h = prop("layers").parse::<f32>().unwrap_or(1.0) / 8.0;
                box_info([0.0; 3], [1.0, h, 1.0], layer)
            } else if kind.contains("carpet") {
                box_info([0.0; 3], [1.0, 0.0625, 1.0], layer)
            } else if kind.contains("leaves") {
                StateInfo { layer: Layer::Cutout, occludes: 0, opacity: 1, ..cube_info(layer) }
            } else if n.contains("glass") || n == "ice" {
                let see = if n.contains("stained") || n == "ice" { Layer::Translucent } else { Layer::Cutout };
                StateInfo { layer: see, occludes: 0, opacity: if n == "ice" { 1 } else { 0 }, ao: false, cull_same: true, ..cube_info(layer) }
            } else {
                let mut s = cube_info(layer);
                if ["glowstone", "sea_lantern", "shroomlight", "jack_o_lantern"].contains(&n) {
                    s.emission = 15;
                }
                s
            };
            s.waterlogged = prop("waterlogged") == "true" || ["seagrass", "tall_seagrass", "kelp", "kelp_plant"].contains(&n);
            s.block = block as u16;
            if states.len() <= id {
                states.resize(id + 1, air_info());
            }
            states[id] = s;
        }
    }
    Ok(BlockTable { states, names })
}

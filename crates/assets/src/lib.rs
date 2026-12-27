//! Block states, models, textures and biome colours from the user's own jar and resource packs.
//! Conventions that vc-core leaves open:
//! - `ModelQuad`: pos in block units (0..1 is the cell), uv 0..1 with v down, corners counter clockwise from outside.
//! - `CubeSide::rot` = quarter turns clockwise (bits 0..1) | mirror u (bit 2): uv of corner i is
//!   B[(i + turns) % 4] with B = [(0,0),(0,1),(1,1),(1,0)], then u = 1 - u if mirrored. So `rot << 15` is CubeFace's field.
//! - `Shape::Fluid::level` is the fluid amount: source and falling 8, flowing 1..7.
//! - Texture names are full ids ("minecraft:block/stone"); layer 0 is the missing checkerboard.
mod biome;
mod model;
mod physics;
mod source;
mod special;
mod textures;

pub use biome::{Biome, BiomeColors, Modifier};
/// The jar and packs as one tree with the vanilla pack rules, for other crates' textures (sky, gui, entities).
pub use source::{Reader, Sources};

use model::Quad;
use rayon::prelude::*;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use vc_core::*;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// What could not be done exactly.
#[derive(Default, Debug)]
pub struct Report {
    /// false: collision, light and occlusion are guesses (run dumper/run.sh).
    pub physics_measured: bool,
    pub missing_textures: Vec<String>,
    pub resampled: Vec<String>,
    /// Block entity blocks drawn as simple boxes.
    pub approximate: Vec<String>,
    /// States the game draws with a random horizontal offset (core has no field for it).
    pub offset_states: Vec<StateId>,
}

pub fn load(jar: &Path, packs: &[PathBuf], data_dir: &Path) -> Result<(BlockTable, TextureSet, BiomeColors)> { load_shapes(jar, packs, data_dir, true) }
/// `shapes` false: chests, signs, beds and the like get no shape of ours, because somebody else draws them.
pub fn load_shapes(jar: &Path, packs: &[PathBuf], data_dir: &Path, shapes: bool) -> Result<(BlockTable, TextureSet, BiomeColors)> {
    let (b, t, c, r) = read_all(jar, packs, data_dir, shapes)?;
    if !r.physics_measured { eprintln!("vc-assets: FALLBACK block physics (no valid physics.bin in {})", data_dir.display()); }
    if !r.missing_textures.is_empty() { eprintln!("vc-assets: missing textures: {:?}", r.missing_textures); }
    Ok((b, t, c))
}

type Props = BTreeMap<String, String>;

#[derive(serde::Deserialize)]
struct BlockJson { definition: Value, states: Vec<StateJson> }
#[derive(serde::Deserialize)]
struct StateJson { id: StateId, #[serde(default)] properties: Props }

/// One model placed by a blockstate file.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Part { model: String, x: i32, y: i32, z: i32, uvlock: bool }

fn parts(v: &Value) -> Vec<(Part, u32)> {
    let one = |v: &Value| {
        let int = |k: &str| v.get(k).and_then(|n| n.as_i64()).unwrap_or(0) as i32;
        let part = Part {
            model: source::full_id(v.get("model").and_then(|m| m.as_str()).unwrap_or("missing")),
            x: int("x"), y: int("y"), z: int("z"), uvlock: v.get("uvlock").and_then(|b| b.as_bool()).unwrap_or(false),
        };
        (part, v.get("weight").and_then(|w| w.as_u64()).unwrap_or(1).clamp(1, 1000) as u32)
    };
    match v.as_array() { Some(a) => a.iter().map(one).collect(), None => vec![one(v)] }
}

/// The weighted choices expanded: index = the game's nextInt(total weight).
fn expand(list: &[(Part, u32)]) -> Vec<&Part> {
    list.iter().flat_map(|(p, w)| std::iter::repeat_n(p, *w as usize)).collect()
}

fn when(w: &Value, p: &Props) -> bool {
    let Some(o) = w.as_object() else { return false };
    o.iter().all(|(k, v)| match k.as_str() {
        "OR" => v.as_array().is_some_and(|a| a.iter().any(|w| when(w, p))),
        "AND" => v.as_array().is_some_and(|a| a.iter().all(|w| when(w, p))),
        _ => {
            let text = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
            let (not, text) = match text.strip_prefix('!') { Some(t) => (true, t), None => (false, text.as_str()) };
            p.get(k).is_some_and(|have| text.split('|').any(|t| t == have)) != not
        }
    })
}

/// For each random variant of a state, the models that make it up.
fn choose(blockstate: &Value, p: &Props) -> Vec<Vec<Part>> {
    if let Some(vars) = blockstate.get("variants").and_then(|v| v.as_object()) {
        let hit = vars.iter().find(|(k, _)| k.split(',').filter(|c| !c.is_empty()).all(|c| {
            c.split_once('=').is_some_and(|(k, v)| p.get(k).is_some_and(|h| h == v))
        }));
        return match hit {
            Some((_, v)) => expand(&parts(v)).into_iter().map(|p| vec![p.clone()]).collect(),
            None => vec![],
        };
    }
    let Some(multi) = blockstate.get("multipart").and_then(|v| v.as_array()) else { return vec![] };
    let lists: Vec<Vec<(Part, u32)>> = multi.iter()
        .filter(|m| m.get("when").is_none_or(|w| when(w, p)))
        .filter_map(|m| m.get("apply").map(parts)).collect();
    if lists.is_empty() { return vec![]; }
    let expanded: Vec<Vec<&Part>> = lists.iter().map(|l| expand(l)).collect();
    // parts with the same total weight pick the same index from the same seed, as here
    let n = expanded.iter().map(|e| e.len()).max().unwrap_or(1);
    (0..n).map(|i| expanded.iter().map(|e| e[i % e.len()].clone()).collect()).collect()
}

/// Tint of quads with a tint index.
fn tint(name: &str, p: &Props, index: i32) -> (Tint, [u8; 3]) {
    let fixed = |c: u32| (Tint::Fixed, biome::rgb(c));
    let num = |k: &str| p.get(k).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    let none = (Tint::None, [255; 3]);
    if name.ends_with("_banner") {
        return special::DYES.iter().find(|d| name.starts_with(&format!("{}_", d.0))).map_or(none, |d| fixed(d.1));
    }
    match name {
        "grass_block" | "short_grass" | "tall_grass" | "fern" | "large_fern" | "potted_fern" | "sugar_cane" | "bush" => (Tint::Grass, [255; 3]),
        "pink_petals" | "wildflowers" if index != 0 => (Tint::Grass, [255; 3]),
        "oak_leaves" | "jungle_leaves" | "acacia_leaves" | "dark_oak_leaves" | "mangrove_leaves" | "vine" => (Tint::Foliage, [255; 3]),
        // core has no dry foliage tint: the default brown
        "leaf_litter" => fixed(0x7B5334),
        "spruce_leaves" => fixed(0x619961),
        "birch_leaves" => fixed(0x80A755),
        "lily_pad" => fixed(0x208030),
        "water" | "water_cauldron" | "bubble_column" => (Tint::Water, [255; 3]),
        "attached_melon_stem" | "attached_pumpkin_stem" => fixed(0xE0C71C),
        "melon_stem" | "pumpkin_stem" => { let a = num("age").min(7); fixed((a * 32) << 16 | (255 - a * 8) << 8 | a * 4) }
        "redstone_wire" => {
            let f = num("power") as f32 / 15.;
            let r = f * 0.6 + if f > 0. { 0.4 } else { 0.3 };
            let g = (f * f * 0.7 - 0.5).clamp(0., 1.);
            let b = (f * f * 0.6 - 0.7).clamp(0., 1.);
            (Tint::Fixed, [(r * 255.) as u8, (g * 255.) as u8, (b * 255.) as u8])
        }
        "end_portal" | "end_gateway" => fixed(0x7FD4E0),
        _ => none,
    }
}

const WET: [&str; 4] = ["kelp", "kelp_plant", "seagrass", "tall_seagrass"];
const FLUIDS: [&str; 4] = ["minecraft:block/water_still", "minecraft:block/water_flow", "minecraft:block/lava_still", "minecraft:block/lava_flow"];

struct Block { name: String, kind: String, states: Vec<(StateId, Props, Vec<Vec<Part>>, Option<Vec<Quad>>)> }

pub fn load_with_report(jar: &Path, packs: &[PathBuf], data_dir: &Path) -> Result<(BlockTable, TextureSet, BiomeColors, Report)> { read_all(jar, packs, data_dir, true) }
fn read_all(jar: &Path, packs: &[PathBuf], data_dir: &Path, shapes: bool) -> Result<(BlockTable, TextureSet, BiomeColors, Report)> {
    let src = source::Sources::open(jar, packs)?;
    let blocks_path = data_dir.join("blocks.json");
    let text = std::fs::read(&blocks_path).map_err(|e| format!("{}: {e}", blocks_path.display()))?;
    let json: HashMap<String, BlockJson> = serde_json::from_slice(&text)?;
    let mut list: Vec<(String, BlockJson)> = json.into_iter().collect();
    list.sort_by_key(|(_, b)| b.states.iter().map(|s| s.id).min());
    let total: usize = list.iter().map(|(_, b)| b.states.len()).sum();
    let mut seen = vec![false; total];
    for s in list.iter().flat_map(|(_, b)| &b.states) {
        match seen.get_mut(s.id as usize) { Some(v) if !*v => *v = true, _ => return Err("state ids in blocks.json are not 0..n".into()) }
    }

    // which models each state uses
    let blocks: Vec<Block> = list.into_par_iter().map_init(|| src.reader(), |r, (name, b)| {
        let short = name.split_once(':').map_or(name.as_str(), |s| s.1);
        let files = r.json_stack(&source::asset_path(&name, "blockstates", ".json"));
        let states = b.states.into_iter().map(|s| {
            // the highest pack that says something about this state wins
            let variants = files.iter().rev().map(|f| choose(f, &s.properties)).find(|v| !v.is_empty()).unwrap_or_default();
            let extra = if shapes { special::build(short, &s.properties) } else { None };
            (s.id, s.properties, variants, extra)
        }).collect();
        let kind = b.definition.get("type").and_then(|t| t.as_str()).unwrap_or("").trim_start_matches("minecraft:").to_string();
        Block { name, kind, states }
    }).collect();

    // bake every distinct placement once
    let used: HashSet<Part> = blocks.iter().flat_map(|b| &b.states).flat_map(|s| s.2.iter().flatten()).cloned().collect();
    let models = model::load_models(&src, used.iter().map(|p| p.model.clone()).collect());
    let baked: HashMap<Part, Vec<Quad>> = used.into_par_iter().map(|p| {
        let q = models.get(&p.model).map(|m| model::bake(m, p.x, p.y, p.z, p.uvlock)).unwrap_or_default();
        (p, q)
    }).collect();

    // every texture referenced, layer 0 = missing
    let mut names: HashSet<&str> = baked.values().flatten().map(|q| q.tex.as_str()).collect();
    names.extend(blocks.iter().flat_map(|b| &b.states).filter_map(|s| s.3.as_ref()).flatten().map(|q| q.tex.as_str()));
    names.extend(FLUIDS);
    names.remove("missing");
    let mut names: Vec<String> = names.into_iter().map(str::to_string).collect();
    names.sort();
    names.insert(0, "missing".into());
    if names.len() > u16::MAX as usize { return Err("too many textures".into()); }
    let biomes_src = &src;
    let (tex, biomes) = rayon::join(|| textures::load(&src, names), || biome::load(biomes_src));
    let biomes = biomes?;
    let layer_of: HashMap<&str, u16> = tex.set.names.iter().enumerate().map(|(i, n)| (n.as_str(), i as u16)).collect();

    let dumped = std::fs::read(data_dir.join("physics.bin")).ok().and_then(|b| physics::read(&b, total));
    let mut report = Report { physics_measured: dumped.is_some(), missing_textures: tex.missing.clone(), resampled: tex.resampled.clone(), ..Default::default() };
    report.approximate = blocks.iter().filter(|b| b.states.iter().any(|s| s.3.is_some())).map(|b| b.name.clone()).collect();

    let built: Vec<Vec<(StateId, StateInfo, bool)>> = blocks.par_iter().enumerate().map(|(bi, b)| {
        let short = b.name.split_once(':').map_or(b.name.as_str(), |s| s.1);
        let mut shared: HashMap<(Vec<Part>, Vec<(u8, [u8; 3])>), Arc<Vec<ModelQuad>>> = HashMap::new();
        b.states.iter().map(|(id, p, variants, extra)| {
            let tints: Vec<(Tint, [u8; 3])> = (0..3).map(|i| tint(short, p, i)).collect();
            let tint_of = |t: Option<i32>| t.map_or((Tint::None, [255; 3]), |i| tints[(i as usize).min(2)]);
            let mut sets: Vec<Vec<&Quad>> = variants.iter().map(|v| v.iter().flat_map(|part| &baked[part]).collect()).collect();
            if sets.is_empty() { sets.push(Vec::new()); }
            if let Some(extra) = extra { for s in &mut sets { s.extend(extra); } }

            let mut class = Layer::Solid;
            for q in sets.iter().flatten() {
                let c = tex.class[layer_of.get(q.tex.as_str()).copied().unwrap_or(0) as usize];
                if c as u8 > class as u8 { class = c; }
            }
            let level = p.get("level").and_then(|l| l.parse::<u8>().ok()).unwrap_or(0);
            let fluid = match short {
                "water" | "lava" => Some(Shape::Fluid { water: short == "water", level: if level == 0 || level >= 8 { 8 } else { 8 - level } }),
                "bubble_column" => Some(Shape::Fluid { water: true, level: 8 }),
                _ => None,
            };
            let tiled = sets.iter().flatten().any(|q| tex.tiles(layer_of.get(q.tex.as_str()).copied().unwrap_or(0)) > 1);
            let cubes: Option<Vec<[(usize, u8); 6]>> = sets.iter().map(|s| {
                if tiled { return None; }
                let owned: Vec<Quad> = s.iter().map(|q| (*q).clone()).collect();
                model::as_cube(&owned)
            }).collect();
            let is_cube = fluid.is_none() && cubes.is_some();
            let shape = if let Some(f) = fluid {
                class = if short == "lava" { Layer::Solid } else { Layer::Translucent };
                f
            } else if sets.iter().all(|s| s.is_empty()) {
                Shape::Empty
            } else if let Some(cubes) = cubes {
                Shape::Cube(cubes.iter().zip(&sets).map(|(sides, quads)| sides.map(|(qi, rot)| {
                    let q = quads[qi];
                    let (tint, fixed) = tint_of(q.tintindex);
                    CubeSide { layer: layer_of.get(q.tex.as_str()).copied().unwrap_or(0), rot, tint, fixed }
                })).collect())
            } else {
                Shape::Model(sets.iter().enumerate().map(|(i, quads)| {
                    let mut key = variants.get(i).cloned().unwrap_or_default();
                    // block entity geometry depends on the state itself
                    if extra.is_some() { key.push(Part { model: format!("#{id}"), x: 0, y: 0, z: 0, uvlock: false }); }
                    shared.entry((key, tints.iter().map(|t| (t.0 as u8, t.1)).collect())).or_insert_with(|| Arc::new(finish(quads, &tex, &layer_of, &tint_of))).clone()
                }).collect())
            };

            let ph = match &dumped {
                Some(d) => d[*id as usize].clone(),
                None => {
                    let full = is_cube && !matches!(shape, Shape::Empty);
                    let boxes = if full { vec![Aabb { min: [0.; 3], max: [1.; 3] }] } else { bounds(&sets[0]) };
                    physics::guess(short, p.get("lit").is_some_and(|l| l == "true"), full && class == Layer::Solid, full, boxes)
                }
            };
            // glass panes and bars only hide against a neighbour in some directions, blocks against all
            let cull_same = ph.same_culls == 63 || ((b.kind.ends_with("pane") || b.kind.ends_with("bars")) && ph.same_culls & 2 != 0)
                || matches!(shape, Shape::Fluid { .. });
            let info = StateInfo {
                shape, layer: class, occludes: ph.occludes,
                waterlogged: p.get("waterlogged").is_some_and(|w| w == "true") || WET.contains(&short),
                emission: ph.emission, opacity: ph.opacity.min(15), ao: ph.ao, cull_same, collision: ph.collision, block: bi as u16,
            };
            (*id, info, ph.offset)
        }).collect()
    }).collect();

    let mut slots: Vec<Option<StateInfo>> = (0..total).map(|_| None).collect();
    for (id, info, offset) in built.into_iter().flatten() {
        if offset { report.offset_states.push(id); }
        slots[id as usize] = Some(info);
    }
    report.offset_states.sort();
    let table = BlockTable { states: slots.into_iter().map(|s| s.unwrap()).collect(), names: blocks.into_iter().map(|b| b.name).collect() };
    Ok((table, tex.set, biomes, report))
}

/// To block units; quads lying exactly on an earlier one (grass side overlay) are lifted a hair off it.
fn finish(quads: &[&Quad], tex: &textures::Textures, layer_of: &HashMap<&str, u16>, tint_of: &dyn Fn(Option<i32>) -> (Tint, [u8; 3])) -> Vec<ModelQuad> {
    let same = |a: &Quad, b: &Quad| a.face == b.face && a.pos.iter().all(|p| b.pos.iter().any(|q| (0..3).all(|i| (p[i] - q[i]).abs() < 1e-3)));
    quads.iter().enumerate().flat_map(|(i, q)| {
        let under = quads[..i].iter().filter(|o| same(q, o)).count() as f32;
        let n = model::normal(&q.pos);
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-9);
        let lift = under / 1024. / len;
        let (tint, fixed) = tint_of(q.tintindex);
        let layer = layer_of.get(q.tex.as_str()).copied().unwrap_or(0);
        split(ModelQuad {
            pos: q.pos.map(|p| std::array::from_fn(|k| p[k] / 16. + n[k] * lift)),
            uv: q.uv.map(|t| [t[0] / 16., t[1] / 16.]),
            layer, tint, fixed, cull: q.cull, face: q.face, shade: q.shade,
        }, tex.tiles(layer), tex.tile_layers.get(&layer))
    }).collect()
}

/// A texture of n x n tiles (32 px and up) keeps every texel: the quad is cut along the tile borders and each
/// piece uses its own 16 px layer. `layers` holds the tiles row by row.
fn split(q: ModelQuad, n: usize, layers: Option<&Vec<u16>>) -> Vec<ModelQuad> {
    let Some(layers) = layers else { return vec![q] };
    // parameters along the edges 0->3 (s) and 0->1 (t) where u or v crosses a tile border
    let cuts = |to: usize| {
        let mut c = vec![0f32, 1.];
        for k in 0..2 {
            let (a, d) = (q.uv[0][k], q.uv[to][k] - q.uv[0][k]);
            if d.abs() > 1e-6 { c.extend((1..n).map(|i| (i as f32 / n as f32 - a) / d).filter(|t| *t > 1e-4 && *t < 1. - 1e-4)); }
        }
        c.sort_by(f32::total_cmp);
        c
    };
    let (ss, ts) = (cuts(3), cuts(1));
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let pos = |s: f32, t: f32| -> [f32; 3] { std::array::from_fn(|k| mix(mix(q.pos[0][k], q.pos[3][k], s), mix(q.pos[1][k], q.pos[2][k], s), t)) };
    let uv = |s: f32, t: f32| -> [f32; 2] { std::array::from_fn(|k| mix(mix(q.uv[0][k], q.uv[3][k], s), mix(q.uv[1][k], q.uv[2][k], s), t)) };
    let mut out = Vec::new();
    for s in ss.windows(2) {
        for t in ts.windows(2) {
            let at = [(s[0], t[0]), (s[0], t[1]), (s[1], t[1]), (s[1], t[0])];
            let mid = uv((s[0] + s[1]) / 2., (t[0] + t[1]) / 2.);
            let tile: [usize; 2] = std::array::from_fn(|k| ((mid[k] * n as f32).floor().max(0.) as usize).min(n - 1));
            out.push(ModelQuad {
                pos: at.map(|(s, t)| pos(s, t)),
                uv: at.map(|(s, t)| { let u = uv(s, t); std::array::from_fn(|k| (u[k] * n as f32 - tile[k] as f32).clamp(0., 1.)) }),
                layer: layers[tile[1] * n + tile[0]],
                ..q.clone()
            });
        }
    }
    out
}

/// Bounding boxes of the model's thick parts (fallback collision only).
fn bounds(quads: &[&Quad]) -> Vec<Aabb> {
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for q in quads { for p in &q.pos { for i in 0..3 { lo[i] = lo[i].min(p[i] / 16.); hi[i] = hi[i].max(p[i] / 16.); } } }
    let diagonal = quads.iter().all(|q| model::normal(&q.pos).iter().filter(|c| c.abs() > 1e-3).count() > 1);
    if quads.is_empty() || diagonal { vec![] } else { vec![Aabb { min: lo, max: hi }] }
}

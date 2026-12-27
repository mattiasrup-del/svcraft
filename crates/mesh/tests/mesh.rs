use std::sync::Arc;
use vc_core::*;
use vc_mesh::*;
use vc_world::devtable::*;
use vc_world::empty_snapshot;

const STONE: u16 = 1;
const GLASS: u16 = 2;
const LEAVES: u16 = 3;
const SLAB: u16 = 4;
const GLOW: u16 = 5;
const WATER: u16 = 6;
const WETSLAB: u16 = 7;

fn table() -> BlockTable {
    let glass = StateInfo { occludes: 0, opacity: 0, ao: false, cull_same: true, layer: Layer::Cutout, block: 2, ..cube_info(2) };
    let leaves = StateInfo { occludes: 0, opacity: 1, layer: Layer::Cutout, block: 3, ..cube_info(3) };
    let slab = StateInfo { block: 4, ..box_info([0.0; 3], [1.0, 0.5, 1.0], 4) };
    let glow = StateInfo { emission: 15, block: 5, ..cube_info(5) };
    let water = StateInfo { shape: Shape::Fluid { water: true, level: 8 }, layer: Layer::Translucent, block: 6, ..air_info() };
    let wet = StateInfo { waterlogged: true, ..slab.clone() };
    let stone = StateInfo { block: 1, ..cube_info(1) };
    BlockTable { states: vec![air_info(), stone, glass, leaves, slab, glow, water, wet], names: Vec::new() }
}
/// Blocks in section coordinates (-1..=16), everything else air, full sky light.
fn snap(blocks: &[(i32, i32, i32, u16)]) -> Snapshot {
    let mut s = empty_snapshot();
    s.light.fill(0xf0);
    for &(x, y, z, b) in blocks {
        s.blocks[idx18((x + 1) as usize, (y + 1) as usize, (z + 1) as usize)] = b;
    }
    s
}
fn run(blocks: &[(i32, i32, i32, u16)]) -> MeshOutput {
    mesh(&snap(blocks), &table(), &mut Scratch::new())
}
fn face(m: &MeshOutput, x: u32, y: u32, z: u32, d: Dir) -> Option<CubeFace> {
    m.cubes.iter().copied().find(|f| f.pos & 0x7fff == x | y << 4 | z << 8 | (d as u32) << 12)
}
fn ao(f: CubeFace) -> [u32; 4] {
    std::array::from_fn(|k| f.ao >> (2 * k) & 3)
}
fn all_of(range: std::ops::Range<i32>, b: u16) -> Vec<(i32, i32, i32, u16)> {
    let mut v = Vec::new();
    for x in range.clone() {
        for y in range.clone() {
            for z in range.clone() {
                v.push((x, y, z, b));
            }
        }
    }
    v
}

#[test]
fn counted_by_hand() {
    let one = run(&[(5, 5, 5, STONE)]);
    assert_eq!((one.cubes.len(), one.cube_counts), (6, [1; 6]));
    assert_eq!(run(&[(5, 5, 5, STONE), (6, 5, 5, STONE)]).cubes.len(), 10);
    assert_eq!(run(&[(5, 5, 5, GLASS), (6, 5, 5, GLASS)]).cubes.len(), 10);
    assert_eq!(run(&[(5, 5, 5, LEAVES), (6, 5, 5, LEAVES)]).cubes.len(), 12);
    // full section: only the shell if the neighbours are air, nothing if they are solid
    let shell = run(&all_of(0..16, STONE));
    assert_eq!((shell.cubes.len(), shell.see_through), (1536, 0));
    assert_eq!(run(&all_of(-1..17, STONE)).cubes.len(), 0);
    // a block at the border is hidden by one in the next section
    assert_eq!(run(&[(0, 5, 5, STONE), (-1, 5, 5, STONE)]).cubes.len(), 5);
    let empty = run(&[]);
    assert_eq!((empty.cubes.len(), empty.see_through), (0, (1 << 36) - 1));
}

#[test]
fn slab_on_stone() {
    let m = run(&[(5, 5, 5, STONE), (5, 6, 5, SLAB)]);
    assert_eq!(m.cubes.len(), 5);
    assert!(face(&m, 5, 5, 5, Dir::Up).is_none());
    // the slab's underside is culled by the stone; its top and four sides remain
    assert_eq!(m.models.len(), 5 * 4);
    let top = m.models.iter().map(|v| v.pos[1]).max().unwrap() as f32 / 2048.0 - 8.0;
    assert_eq!(top, 6.5);
}

#[test]
fn partial_blocks_are_not_black() {
    // a solid partial block stores no light of its own: its inset top is lit from above
    let mut s = snap(&[(5, 5, 5, SLAB)]);
    s.light[idx18(6, 6, 6)] = 0;
    let m = mesh(&s, &table(), &mut Scratch::new());
    assert!(m.models.iter().all(|v| v.light >> 8 > 200), "{:?}", m.models.iter().map(|v| v.light >> 8).collect::<Vec<_>>());
}

#[test]
fn corner_ambient_occlusion() {
    let base = (5, 5, 5, STONE);
    let open = run(&[base]);
    assert_eq!(ao(face(&open, 5, 5, 5, Dir::Up).unwrap()), [3; 4]);
    // Up corners: 0 = (x0,z0), 1 = (x0,z1), 2 = (x1,z1), 3 = (x1,z0)
    let east = run(&[base, (6, 6, 5, STONE)]);
    assert_eq!(ao(face(&east, 5, 5, 5, Dir::Up).unwrap()), [3, 3, 2, 2]);
    let both = run(&[base, (6, 6, 5, STONE), (5, 6, 6, STONE)]);
    let f = face(&both, 5, 5, 5, Dir::Up).unwrap();
    assert_eq!(ao(f), [3, 2, 0, 2]);
    assert_eq!(f.pos >> 18 & 1, 1, "diagonal flipped away from the dark corner");
    let diag = run(&[base, (6, 6, 6, STONE)]);
    assert_eq!(ao(face(&diag, 5, 5, 5, Dir::Up).unwrap()), [3, 3, 2, 3]);
}

#[test]
fn smooth_light_averages_the_four_cells() {
    let mut s = snap(&[(5, 5, 5, STONE)]);
    // cell in front of the top face 12, its west neighbour 4, the rest 15 sky
    s.light[idx18(6, 7, 6)] = 0xc0;
    s.light[idx18(5, 7, 6)] = 0x40;
    let f = face(&mesh(&s, &table(), &mut Scratch::new()), 5, 5, 5, Dir::Up).unwrap();
    let sky: Vec<u8> = f.light.to_le_bytes().iter().map(|l| l >> 4).collect();
    // corner 0 and 1 touch the west cell: (4 + 15 + 15 + 12) / 4 = 11.5; others (15+15+15+12)/4 = 14.25
    assert_eq!(sky, [12, 12, 14, 14]);
    // a glowing block is lit flat
    let g = face(&run(&[(5, 5, 5, GLOW), (6, 6, 5, STONE)]), 5, 5, 5, Dir::Up).unwrap();
    assert_eq!((g.light, ao(g)), (0xffff_ffff, [3; 4]));
}

#[test]
fn water() {
    let m = run(&[(5, 5, 5, WATER)]);
    // top and four sides from both sides, bottom
    assert_eq!(m.translucent.len(), 11 * 4);
    // alone, the corners slope down: (8/9 * 10) / 12
    let top = m.translucent[0].pos[1] as f32 / 2048.0 - 8.0 - 5.0;
    assert!((top - (80.0 / 9.0 / 12.0 - 0.001)).abs() < 1e-3, "{top}");
    // two together share no face; deep water has full height
    assert_eq!(run(&[(5, 5, 5, WATER), (6, 5, 5, WATER)]).translucent.len(), 18 * 4);
    let deep = run(&[(5, 5, 5, WATER), (5, 6, 5, WATER)]);
    assert!(deep.translucent.iter().any(|v| v.pos[1] == 14 * 2048));
    let wet = run(&[(5, 5, 5, WETSLAB)]);
    assert!(!wet.translucent.is_empty() && !wet.models.is_empty());
}

#[test]
fn sight_through() {
    let layer: Vec<_> = (0..16).flat_map(|x| (0..16).map(move |z| (x, 8, z, STONE))).collect();
    let m = run(&layer);
    let sees = |a: Dir, b: Dir| m.see_through >> (a as u32 * 6 + b as u32) & 1 == 1;
    assert!(!sees(Dir::Up, Dir::Down) && !sees(Dir::Down, Dir::Up));
    assert!(sees(Dir::West, Dir::East) && sees(Dir::Up, Dir::North) && sees(Dir::Down, Dir::South));
}

#[test]
fn position_variants_match_the_running_game() {
    // (x, y, z, Mth seed, nextInt(4), nextInt(16)): printed by the game's own classes
    for (x, y, z, seed, v4, v16) in [
        (-9, 216, 27, -60925437509187, 0, 0),
        (26, 135, -30, 34593781762746, 3, 15),
        (-12, 242, -17, -29883217915575, 0, 0),
        (-30, 157, 31, 48031412259892, 0, 0),
        (-4, -42, 8, -123637908692919, 3, 15),
        (-25, 163, 27, 65554494353465, 0, 0),
        (-6323471, 264, 28222005, -124056049948067, 0, 2),
        (9667512, 184, -315549, 2679699300872, 2, 11),
        (25283385, 101, 10018501, 119947051335610, 3, 12),
        (14530248, 120, -13740120, -123048155609341, 0, 1),
        (-27511259, -49, 623830, 89318366268375, 0, 2),
        (-28092055, 60, 24859963, -55772691136239, 2, 11)
    ] {
        assert_eq!((position_seed(x, y, z), variant_index(x, y, z, 4), variant_index(x, y, z, 16)), (seed, v4, v16));
    }
}

struct Glassy;
impl FaceRules for Glassy {
    fn has_rule(&self, state: u16) -> bool {
        state == GLASS
    }
    fn layer(&self, f: &FaceContext, layer: u16) -> u16 {
        assert_eq!(f.state(), GLASS);
        // a toy rule: joined to the east
        if f.neighbour(1, 0, 0) == GLASS { 100 } else { layer }
    }
}

#[test]
fn connected_texture_hook() {
    let mut s = Scratch::new();
    s.set_rules(Rules { connected: Some(Arc::new(Glassy)), ..Default::default() });
    let m = mesh(&snap(&[(5, 5, 5, GLASS), (6, 5, 5, GLASS), (1, 1, 1, STONE)]), &table(), &mut s);
    let layer = |x, d| face(&m, x, 5, 5, d).unwrap().tex & 0xffff;
    assert_eq!((layer(5, Dir::Up), layer(6, Dir::Up)), (100, 2));
    assert_eq!(face(&m, 1, 1, 1, Dir::Up).unwrap().tex & 0xffff, 1);
}

#[test]
fn better_grass() {
    // grass as a cube and as a model with an overlay quad on each side
    let mut t = table();
    let side = |layer| CubeSide { layer, rot: 0, tint: Tint::None, fixed: [255; 3] };
    let grass = StateInfo {
        shape: Shape::Cube(vec![[side(20), side(21), side(22), side(22), side(22), side(22)]]),
        block: 8,
        ..cube_info(0)
    };
    let Shape::Model(q) = box_info([0.0; 3], [1.0, 0.9375, 1.0], 30).shape else { unreachable!() };
    let mut quads = q[0].as_ref().clone();
    quads[Dir::Up as usize].layer = 31;
    quads.push(ModelQuad { layer: 32, ..quads[Dir::East as usize].clone() });
    let path = StateInfo { shape: Shape::Model(vec![Arc::new(quads)]), block: 9, ..air_info() };
    t.states.extend([grass, path]);
    let (g, p) = (8u16, 9u16);
    let mut s = Scratch::new();
    s.set_rules(Rules { better_grass: vec![8, 9], ..Default::default() });
    let m = mesh(&snap(&[(5, 5, 5, g), (6, 4, 5, g), (5, 9, 5, p), (6, 8, 5, p)]), &t, &mut s);
    assert_eq!(face(&m, 5, 5, 5, Dir::East).unwrap().tex & 0xffff, 21);
    assert_eq!(face(&m, 5, 5, 5, Dir::West).unwrap().tex & 0xffff, 22);
    let east: Vec<u16> = m.models.chunks(4).filter(|q| q.iter().all(|v| v.pos[0] == 14 * 2048 && v.pos[1] >= 17 * 2048)).map(|q| q[0].layer).collect();
    assert_eq!(east, [31]);
}

#[test]
fn better_grass_lays_tiled_tops_onto_the_side() {
    // a high-resolution top split into two tiles: the side shows both, filling the same square
    let mut t = table();
    let Shape::Model(q) = box_info([0.0; 3], [1.0; 3], 30).shape else { unreachable!() };
    let mut quads: Vec<ModelQuad> = q[0].iter().filter(|q| q.face != Dir::Up).cloned().collect();
    let top = q[0][Dir::Up as usize].clone();
    for (layer, x0) in [(31, 0.0), (32, 0.5)] {
        let pos = top.pos.map(|p| [x0 + p[0] * 0.5, p[1], p[2]]);
        quads.push(ModelQuad { pos, layer, ..top.clone() });
    }
    t.states.push(StateInfo { shape: Shape::Model(vec![Arc::new(quads)]), block: 8, ..air_info() });
    let mut s = Scratch::new();
    s.set_rules(Rules { better_grass: vec![8], ..Default::default() });
    let m = mesh(&snap(&[(5, 5, 5, 8), (6, 4, 5, 8)]), &t, &mut s);
    // quads lying in the upper block's east plane
    let east: Vec<_> = m.models.chunks(4).filter(|q| q.iter().all(|v| v.pos[0] == 14 * 2048 && v.pos[1] >= 13 * 2048)).collect();
    assert_eq!(east.iter().map(|q| q[0].layer).collect::<Vec<_>>(), [31, 32]);
    let z: Vec<u16> = east.iter().flat_map(|q| q.iter().map(|v| v.pos[2])).collect();
    assert_eq!((z.iter().min(), z.iter().max()), (Some(&(13 * 2048)), Some(&(14 * 2048))));
}

#[test]
fn flat_ground_of_partial_blocks_is_evenly_lit() {
    let mut t = table();
    let mut path = box_info([0.0; 3], [1.0, 0.9375, 1.0], 40);
    path.block = 8;
    t.states.push(path);
    // the path cells themselves hold no light, the air above is full sky
    let mut s = empty_snapshot();
    s.light.fill(0xf0);
    for z in 0..18 {
        for x in 0..18 {
            s.blocks[idx18(x, 6, z)] = 8;
            s.light[idx18(x, 6, z)] = 0;
        }
    }
    let m = mesh(&s, &t, &mut Scratch::new());
    let y = 13 * 2048 + 1920;
    let tops: Vec<_> = m.models.chunks(4).filter(|q| q.iter().all(|v| v.pos[1] == y)).flatten().collect();
    assert_eq!(tops.len(), 1024);
    assert!(tops.iter().all(|v| v.light == 0xf000 && v.color == 0xffff), "{:?}", &tops[..4].iter().map(|v| (v.light, v.color)).collect::<Vec<_>>());
}

#[test]
fn snow_is_drawn_under_a_plant_beside_snow() {
    let mut t = table();
    let snow = StateInfo { block: 8, ..box_info([0.0; 3], [1.0, 0.125, 1.0], 50) };
    let post = StateInfo { block: 9, ..box_info([0.4, 0.0, 0.4], [0.6, 1.0, 0.6], 60) };
    t.states.extend([snow, post]);
    let mut s = Scratch::new();
    s.set_rules(Rules { snow: vec![8], ..Default::default() });
    let snow_quads = |m: &MeshOutput| m.models.chunks(4).filter(|q| q[0].layer == 50 && q.iter().all(|v| v.pos[0] >= 13 * 2048 && v.pos[0] <= 14 * 2048)).count();
    let beside = [(5, 4, 5, STONE), (5, 5, 5, 9), (6, 4, 5, STONE), (6, 5, 5, 8)];
    assert!(snow_quads(&mesh(&snap(&beside), &t, &mut s)) >= 5);
    // nothing without snow beside it, or without ground under it
    assert_eq!(snow_quads(&mesh(&snap(&beside[..2]), &t, &mut s)), 0);
    let floating = mesh(&snap(&[(5, 5, 5, 9), (6, 5, 5, 8)]), &t, &mut s);
    assert_eq!(floating.models.chunks(4).filter(|q| q[0].layer == 50 && q.iter().all(|v| v.pos[0] < 14 * 2048)).count(), 0);
}

#[test]
fn reads_the_users_bettergrass_settings() {
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let Ok(json) = std::fs::read_to_string(data.join("config/bettergrass.json")) else {
        eprintln!("SKIPPED: no data/config/bettergrass.json");
        return;
    };
    let states = vc_world::States::load(&data.join("blocks.json")).unwrap();
    let t = dev_table(&data.join("blocks.json")).unwrap();
    let r = Rules::from_bettergrass(&json, &states, &t).unwrap();
    assert_eq!((r.better_grass.len(), r.snowy.len(), r.snow.len()), (7, 3, 6));
    assert!(!r.no_snow.is_empty());
}

// ---- the fast mesher against a plain one ----

/// Straight from the rules, cell by cell, with coordinates instead of masks and offsets.
fn naive(s: &Snapshot, t: &BlockTable) -> (Vec<(u32, u32, u32, u32)>, u64) {
    let get = |p: [i32; 3]| s.blocks[idx18((p[0] + 1) as usize, (p[1] + 1) as usize, (p[2] + 1) as usize)];
    let lit = |p: [i32; 3]| s.light[idx18((p[0] + 1) as usize, (p[1] + 1) as usize, (p[2] + 1) as usize)];
    let info = |p| &t.states[get(p) as usize];
    let opaque = |p| info(p).occludes == 0x3f;
    let mut out = Vec::new();
    for d in Dir::ALL {
        for y in 0..16 {
            for z in 0..16 {
                for x in 0..16 {
                    let here = [x, y, z];
                    let me = info(here);
                    if !matches!(me.shape, Shape::Cube(_)) {
                        continue;
                    }
                    let n = d.normal();
                    let front = [x + n[0], y + n[1], z + n[2]];
                    let other = info(front);
                    if other.occludes >> d.opposite() as u8 & 1 != 0 || me.cull_same && matches!(other.shape, Shape::Cube(_)) && other.block == me.block {
                        continue;
                    }
                    let (mut light, mut ao) = (0u32, 0u32);
                    for k in 0..4 {
                        let c = CORNERS[d as usize][k];
                        // x faces take z first: that picks which side stands in for a hidden diagonal
                        let axes = match d { Dir::West | Dir::East => [2, 1], Dir::Down | Dir::Up => [0, 2], _ => [0, 1] };
                        let toward = |a: usize, mut p: [i32; 3]| {
                            p[a] += c[a] as i32 * 2 - 1;
                            p
                        };
                        let (s1, s2) = (toward(axes[0], front), toward(axes[1], front));
                        let mut diag = toward(axes[1], s1);
                        let dark = |p| info(p).ao;
                        let level = if dark(s1) && dark(s2) { 0 } else { 3 - (dark(s1) as u32 + dark(s2) as u32 + dark(diag) as u32) };
                        if opaque(s1) && opaque(s2) {
                            diag = s1;
                        }
                        let centre = lit(front);
                        let v = [s1, s2, diag, front].map(|p| if lit(p) == 0 { centre } else { lit(p) });
                        let avg = |shift: u8| (v.iter().map(|&l| (l >> shift & 15) as u32).sum::<u32>() + 2) / 4;
                        let mut byte = avg(0) | avg(4) << 4;
                        let mut level = level;
                        if me.emission > 0 {
                            byte = (centre & 0xf0) as u32 | (centre & 15).max(me.emission) as u32;
                            level = 3;
                        }
                        light |= byte << (8 * k);
                        ao |= level << (2 * k);
                    }
                    out.push((x as u32 | (y as u32) << 4 | (z as u32) << 8 | (d as u32) << 12, light, ao, get(here) as u32));
                }
            }
        }
    }
    // sight: flood every open region and join the sides it touches
    let mut seen = [false; 4096];
    let mut sight = 0u64;
    let solid = (0..4096).filter(|&i| opaque([(i & 15) as i32, (i >> 8) as i32, (i >> 4 & 15) as i32])).count();
    for start in 0..4096usize {
        let p = |i: usize| [(i & 15) as i32, (i >> 8) as i32, (i >> 4 & 15) as i32];
        if seen[start] || opaque(p(start)) {
            continue;
        }
        let mut todo = vec![p(start)];
        seen[start] = true;
        let mut sides = 0u64;
        while let Some(q) = todo.pop() {
            for d in Dir::ALL {
                let n = d.normal();
                let r = [q[0] + n[0], q[1] + n[1], q[2] + n[2]];
                if r.iter().any(|&v| !(0..16).contains(&v)) {
                    sides |= 1 << d as u8;
                    continue;
                }
                let j = idx16(r[0] as usize, r[1] as usize, r[2] as usize);
                if !seen[j] && !opaque(r) {
                    seen[j] = true;
                    todo.push(r);
                }
            }
        }
        for a in 0..6 {
            if sides >> a & 1 != 0 {
                sight |= sides << (a * 6);
            }
        }
    }
    (out, if solid < 256 { (1 << 36) - 1 } else { sight })
}

#[test]
fn fast_matches_naive_on_random_sections() {
    let t = table();
    let mut scratch = Scratch::new();
    let mut seed = 99u64;
    let mut rnd = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for round in 0..60 {
        let mut s = empty_snapshot();
        let solid = round % 10; // 0 = mostly air, 9 = mostly stone
        for (b, l) in s.blocks.iter_mut().zip(s.light.iter_mut()) {
            *b = if rnd(10) < solid { STONE } else { [AIR, AIR, AIR, STONE, GLASS, LEAVES, SLAB, GLOW][rnd(8) as usize] };
            *l = if rnd(4) == 0 { 0 } else { rnd(256) as u8 };
        }
        let m = mesh(&s, &t, &mut scratch);
        let (want, sight) = naive(&s, &t);
        let got: Vec<_> = m.cubes.iter().map(|f| (f.pos & 0x7fff, f.light, f.ao, f.tex & 0xffff)).collect();
        assert_eq!(got.len(), want.len(), "round {round}");
        for (g, w) in got.iter().zip(&want) {
            assert_eq!(g, w, "round {round}");
        }
        assert_eq!(m.cube_counts.iter().sum::<u32>() as usize, m.cubes.len());
        assert_eq!(m.see_through, sight, "round {round}");
    }
}

#[test]
fn pool_neither_loses_nor_repeats_sections() {
    let t = Arc::new(table());
    let pool: MeshPool<Snapshot> = MeshPool::new(t, PoolConfig { threads: 6, max_ready: 8, ..Default::default() });
    let job = |p: SectionPos, version: u64| {
        let mut s = snap(&[(1, 1, 1, STONE), ((version % 14) as i32, 3, 3, STONE)]);
        s.pos = p;
        s.version = version;
        s
    };
    let pos = |i: u64| SectionPos { x: (i % 20) as i32 - 10, y: (i / 20 % 5) as i32, z: (i / 100) as i32 };
    let mut latest = std::collections::HashMap::new();
    let mut got = std::collections::HashMap::new();
    let removed = pos(7);
    let take = |m: SectionMesh, got: &mut std::collections::HashMap<SectionPos, u64>| {
        let before = got.insert(m.pos, m.version);
        assert!(before.is_none_or(|v| v < m.version), "repeated or older: {:?} {before:?} {}", m.pos, m.version);
    };
    for version in 1..=20_000u64 {
        let p = pos(version * 7919 % 600);
        pool.submit(job(p, version), version % 97 == 0);
        latest.insert(p, version);
        if version % 500 == 0 {
            pool.set_camera(glam::DVec3::new((version % 300) as f64, 0.0, 0.0), glam::Vec3::X);
        }
        if version % 3 == 0 {
            if let Some(m) = pool.try_recv() {
                take(m, &mut got);
            }
        }
    }
    pool.remove(removed);
    latest.remove(&removed);
    got.remove(&removed);
    while let Some(m) = pool.recv_timeout(std::time::Duration::from_millis(300)) {
        assert!(m.pos != removed);
        // back-pressure: apart from urgent ones, no more than the limit wait at once
        assert!(pool.load().2 <= 8 + 200);
        take(m, &mut got);
    }
    assert_eq!(pool.load(), (0, 0, 0));
    assert_eq!(got, latest);
}

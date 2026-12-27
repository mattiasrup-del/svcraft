use glam::DVec3;
use std::path::PathBuf;
use std::sync::Arc;
use vc_core::*;
use vc_world::devtable::*;
use vc_world::*;

const STONE: StateId = 1;
const GLOW: StateId = 2;
const SLAB: StateId = 3;
const LEAVES: StateId = 4;

fn table() -> Arc<BlockTable> {
    let mut slab = box_info([0.0; 3], [1.0, 0.5, 1.0], 1);
    slab.opacity = 0;
    let mut glow = cube_info(2);
    glow.emission = 15;
    let leaves = StateInfo { occludes: 0, opacity: 1, ..cube_info(3) };
    Arc::new(BlockTable { states: vec![air_info(), cube_info(1), glow, slab, leaves], names: vec!["minecraft:air".into(); 5] })
}
fn p(x: i32, y: i32, z: i32) -> BlockPos {
    BlockPos { x, y, z }
}
/// 3x3 chunks, sections 0..2, empty.
fn small() -> World {
    let mut w = World::new(table());
    w.apply(WorldEvent::Login { entity: 0, dimension: "minecraft:overworld".into(), min_y: 0, height: 48 });
    for x in -1..=1 {
        for z in -1..=1 {
            w.insert_chunk(ChunkPos { x, z }, 0, &[]);
        }
    }
    let all: Vec<ChunkPos> = (-1..=1).flat_map(|x| (-1..=1).map(move |z| ChunkPos { x, z })).collect();
    w.compute_light(&all);
    w
}
fn flat(w: &mut World, y: i32) {
    let mut v = Vec::new();
    for x in -16..32 {
        for z in -16..32 {
            v.push((p(x, y, z), STONE));
        }
    }
    w.apply(WorldEvent::Blocks(v));
}

#[test]
fn border_changes_dirty_neighbours() {
    let mut w = small();
    w.take_dirty();
    w.set_block(p(5, 20, 5), STONE);
    let mid = SectionPos { x: 0, y: 1, z: 0 };
    let d = w.take_dirty();
    assert!(d.contains(&mid));
    // corner block: the eight sections sharing that corner
    w.set_block(p(0, 16, 0), STONE);
    let d = w.take_dirty();
    for dx in -1..=0 {
        for dy in 0..=1 {
            for dz in -1..=0 {
                assert!(d.contains(&SectionPos { x: dx, y: dy, z: dz }), "{dx} {dy} {dz}");
            }
        }
    }
}

#[test]
fn snapshot_borders_come_from_neighbours() {
    let mut w = small();
    // one block just outside each corner of section (0,1,0) and one inside at each
    for (x, y, z) in [(-1, 15, -1), (16, 32, 16), (0, 16, 0), (15, 31, 15), (-1, 20, 5), (16, 20, 5), (5, 15, 5), (5, 32, 5)] {
        w.set_block(p(x, y, z), STONE);
    }
    let s = w.snapshot(SectionPos { x: 0, y: 1, z: 0 }).unwrap();
    for (x, y, z) in [(0, 0, 0), (17, 17, 17), (1, 1, 1), (16, 16, 16), (0, 5, 6), (17, 5, 6), (6, 0, 6), (6, 17, 6)] {
        assert_eq!(s.blocks[idx18(x, y, z)], STONE, "{x} {y} {z}");
    }
    assert_eq!(s.blocks.iter().filter(|&&b| b != AIR).count(), 8);
    // every cell agrees with the store
    for y in 0..18 {
        for z in 0..18 {
            for x in 0..18 {
                let q = p(x as i32 - 1, 16 + y as i32 - 1, z as i32 - 1);
                assert_eq!(s.blocks[idx18(x, y, z)], w.block(q));
                assert_eq!(s.light[idx18(x, y, z)], w.light(q));
            }
        }
    }
    let v = s.version;
    w.set_block(p(3, 20, 3), STONE);
    assert!(w.snapshot(SectionPos { x: 0, y: 1, z: 0 }).unwrap().version > v);
}

/// Light by plain relaxation until nothing changes: the reference.
fn brute(w: &World) -> Vec<u8> {
    let (x0, x1, y1) = (-16i32, 32i32, 48i32);
    let n = (x1 - x0) as usize;
    let at = |x: i32, y: i32, z: i32| (y as usize * n + (z - x0) as usize) * n + (x - x0) as usize;
    let mut light = vec![0u8; n * n * y1 as usize];
    let t = &w.table;
    let covers = |s: &StateInfo, d: Dir| s.opacity < 15 && s.occludes >> d as u8 & 1 != 0;
    loop {
        let mut changed = false;
        for y in (0..y1).rev() {
            for z in x0..x1 {
                for x in x0..x1 {
                    let me = &t.states[w.block(p(x, y, z)) as usize];
                    let mut b = me.emission;
                    let mut s = 0u8;
                    for d in Dir::ALL {
                        // light moving in direction d arrives from the cell behind
                        let o = d.normal();
                        let (fx, fy, fz) = (x - o[0], y - o[1], z - o[2]);
                        let (vb, vs, from) = if fy == y1 {
                            (0, 15, None)
                        } else if fy < 0 || fx < x0 || fx >= x1 || fz < x0 || fz >= x1 {
                            continue;
                        } else {
                            let l = light[at(fx, fy, fz)];
                            (l & 15, l >> 4, Some(&t.states[w.block(p(fx, fy, fz)) as usize]))
                        };
                        if covers(me, d.opposite()) || from.is_some_and(|f| covers(f, d)) {
                            continue;
                        }
                        let step = me.opacity.max(1);
                        b = b.max(vb.saturating_sub(step));
                        s = s.max(if d == Dir::Down && vs == 15 && me.opacity == 0 { 15 } else { vs.saturating_sub(step) });
                    }
                    let new = b | s << 4;
                    if new != light[at(x, y, z)] {
                        light[at(x, y, z)] = new;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            return light;
        }
    }
}
fn check(w: &World, what: &str) {
    let want = brute(w);
    let mut i = 0;
    for y in 0..48 {
        for z in -16..32 {
            for x in -16..32 {
                assert_eq!(w.light(p(x, y, z)), want[i], "{what} at {x} {y} {z} (block {})", w.block(p(x, y, z)));
                i += 1;
            }
        }
    }
}

#[test]
fn light_matches_brute_force() {
    let mut seed = 0x1234_5678u64;
    let mut rnd = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut w = small();
    flat(&mut w, 20);
    check(&w, "floor");
    // full recompute of one column next to already lit ones
    w.compute_light(&[ChunkPos { x: 0, z: 0 }]);
    check(&w, "recompute");
    for round in 0..8 {
        let mut list = Vec::new();
        for _ in 0..400 {
            let q = p(rnd(48) as i32 - 16, rnd(20) as i32 + 12, rnd(48) as i32 - 16);
            let s = [AIR, AIR, STONE, STONE, STONE, GLOW, SLAB, LEAVES][rnd(8) as usize];
            list.push((q, s));
        }
        if round % 2 == 0 {
            w.apply(WorldEvent::Blocks(list));
        } else {
            for (q, s) in list.into_iter().take(60) {
                w.set_block(q, s);
            }
        }
        check(&w, &format!("round {round}"));
    }
}

fn run(w: &World, pl: &mut Player, i: Input, ticks: u32) {
    for _ in 0..ticks {
        pl.tick(&i, w, None);
    }
}
fn speed(w: &World, i: Input) -> f64 {
    let mut pl = Player::new(DVec3::new(0.5, 2.0, -12.5));
    run(w, &mut pl, Input::default(), 20);
    run(w, &mut pl, i, 20);
    let z = pl.pos.z;
    run(w, &mut pl, i, 20);
    pl.pos.z - z
}

#[test]
fn walk_jump_step_and_fly_match_the_documented_values() {
    let mut w = small();
    flat(&mut w, 1);
    let fwd = Input { forward: 1.0, ..Default::default() };
    assert!((speed(&w, fwd) - 4.317).abs() < 0.01, "walk {}", speed(&w, fwd));
    let v = speed(&w, Input { sprint: true, ..fwd });
    assert!((v - 5.612).abs() < 0.01, "sprint {v}");
    let v = speed(&w, Input { sneak: true, ..fwd });
    assert!((v - 1.295).abs() < 0.01, "sneak {v}");

    let mut pl = Player::new(DVec3::new(0.5, 2.0, 0.5));
    run(&w, &mut pl, Input::default(), 5);
    assert!(pl.on_ground && (pl.pos.y - 2.0).abs() < 1e-6);
    let mut top: f64 = 0.0;
    for t in 0..20 {
        pl.tick(&Input { jump: t == 0, ..Default::default() }, &w, None);
        top = top.max(pl.pos.y - 2.0);
    }
    assert!((top - 1.252).abs() < 0.005, "jump {top}");
    assert!(pl.on_ground);

    // a slab is stepped up, a full block is not
    for x in -2..3 {
        w.set_block(p(x, 2, 4), SLAB);
        w.set_block(p(x, 2, 8), STONE);
    }
    let mut pl = Player::new(DVec3::new(0.5, 2.0, 0.5));
    let mut highest: f64 = 0.0;
    for _ in 0..80 {
        pl.tick(&fwd, &w, None);
        highest = highest.max(pl.pos.y);
    }
    assert_eq!(highest, 2.5);
    assert!((pl.pos.z - 7.7).abs() < 1e-6, "stopped by the block: {}", pl.pos.z);

    let mut pl = Player::new(DVec3::new(0.5, 30.0, -12.5));
    pl.flying = true;
    run(&w, &mut pl, fwd, 60);
    let z = pl.pos.z;
    run(&w, &mut pl, fwd, 20);
    assert!((pl.pos.z - z - 10.89).abs() < 0.05, "fly {}", pl.pos.z - z);
    assert!((pl.pos.y - 30.0).abs() < 0.2);
}

#[test]
fn sneaking_keeps_you_on_the_edge() {
    let mut w = small();
    for x in -2..3 {
        for z in -2..3 {
            w.set_block(p(x, 10, z), STONE);
        }
    }
    let mut pl = Player::new(DVec3::new(0.5, 11.0, 0.5));
    run(&w, &mut pl, Input::default(), 3);
    run(&w, &mut pl, Input { forward: 1.0, sneak: true, ..Default::default() }, 200);
    assert!(pl.pos.y == 11.0 && pl.pos.z > 3.0 && pl.pos.z < 3.3, "{:?}", pl.pos);
    run(&w, &mut pl, Input { forward: 1.0, ..Default::default() }, 40);
    assert!(pl.pos.y < 11.0);
}

#[test]
fn reads_the_copied_world() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data");
    if !root.join("world/r.0.0.mca").exists() {
        eprintln!("SKIPPED: no copied world in data/world");
        return;
    }
    let states = States::load(&root.join("blocks.json")).unwrap();
    let biomes = BiomeRegistry::default();
    let anvil = Anvil::new(&root.join("world"), &states, &biomes);
    let (mut n, mut unknown, mut unlit, mut bad) = (0, 0, 0, 0);
    let mut versions = std::collections::BTreeSet::new();
    for (rx, rz) in anvil.regions().unwrap() {
        let r = anvil.region(rx, rz).unwrap();
        for i in 0..1024 {
            match anvil.chunk(&r, i) {
                Ok(Some(c)) => {
                    n += 1;
                    unknown += c.unknown;
                    unlit += (!c.has_light) as u32;
                    versions.insert(c.data_version);
                }
                Ok(None) => {}
                Err(e) => {
                    bad += 1;
                    eprintln!("chunk {i} of r.{rx}.{rz}: {e}");
                }
            }
        }
    }
    eprintln!("{n} full chunks, {unknown} unknown palette entries, {unlit} unlit, data versions {versions:?}, {} biomes", biomes.names().len());
    assert!(n > 100 && unknown == 0 && bad == 0);
}

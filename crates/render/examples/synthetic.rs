//! Generated terrain and a scripted flight: measures the renderer without any other crate.
//! --seconds N  --radius 32  --size 3440x1440  --shot out.png  --validate  --headless  --still (camera does not move)
//! --stream (rebuilds sections all the time)  --no-occlusion  --vsync  --borderless  --resizes  --scene uv  --at N (seconds into the flight)
//! For comparing pictures: --plain (no text, no moving textures)  --jump (camera leaps to a new place every frame)
//! --night (with a torch in the hand)  --gamma 0.5  --fps-cap N
use glam::DVec3;
use std::sync::{atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed}, mpsc, Arc};
use std::time::{Duration, Instant};
use vc_core::*;
use vc_render::*;
use winit::{application::ApplicationHandler, dpi::PhysicalSize, event::WindowEvent as WE, event_loop::{ActiveEventLoop, EventLoop}, window::{Window, WindowId}};

const STONE: u16 = 0; const DIRT: u16 = 1; const GRASS_TOP: u16 = 2; const GRASS_SIDE: u16 = 3; const SAND: u16 = 4; const LOG: u16 = 5;
const LEAVES: u16 = 6; const FLOWER: u16 = 7; const WATER: u16 = 8; const GLASS: u16 = 9; const LETTER: u16 = 10;

fn hash(x: i32, y: i32, z: i32) -> u32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77) ^ (z as u32).wrapping_mul(0xC2B2_AE3D);
    h ^= h >> 15; h = h.wrapping_mul(0x2C1B_3C6D); h ^= h >> 12; h = h.wrapping_mul(0x297A_2D39); h ^ h >> 15
}
/// Smooth noise 0..1 on a lattice of `s` blocks.
fn noise(x: i32, y: i32, z: i32, s: i32) -> f32 {
    let f = |v: i32| { let t = v.rem_euclid(s) as f32 / s as f32; t * t * (3.0 - 2.0 * t) };
    let (a, b, c) = (x.div_euclid(s), y.div_euclid(s), z.div_euclid(s));
    let (u, v, w) = (f(x), f(y), f(z));
    let p = |i, j, k| (hash(a + i, b + j, c + k) & 0xffff) as f32 / 65535.0;
    let l = |p: f32, q: f32, t: f32| p + (q - p) * t;
    l(l(l(p(0, 0, 0), p(1, 0, 0), u), l(p(0, 1, 0), p(1, 1, 0), u), v), l(l(p(0, 0, 1), p(1, 0, 1), u), l(p(0, 1, 1), p(1, 1, 1), u), v), w)
}
fn height(x: i32, z: i32) -> i32 {
    let hills = noise(x, 7, z, 160) * 90.0 + noise(x, 8, z, 48) * 24.0 + noise(x, 9, z, 12) * 5.0;
    30 + hills as i32
}
const SEA: i32 = 72;

/// Texture for the block here, or None for air. 100 + layer = plant.
fn block(x: i32, y: i32, z: i32, h: i32) -> Option<u16> {
    if y <= h {
        if y < h - 6 && y > -60 { // caves
            let c = (noise(x, y * 2, z, 24) - 0.5).abs() + (noise(x + 999, y * 2, z, 20) - 0.5).abs();
            if c < 0.09 { return None; }
        }
        return Some(if y < h - 3 { STONE } else if h <= SEA + 1 { SAND } else if y < h { DIRT } else { GRASS_TOP });
    }
    if y <= SEA { return Some(WATER); }
    None
}
struct Tree { x: i32, z: i32, y: i32 }

fn mesh(p: SectionPos, version: u64) -> SectionMesh {
    let (ox, oy, oz) = (p.x * 16, p.y * 16, p.z * 16);
    let mut m = MeshOutput::default();
    let done = |m| SectionMesh { pos: p, version, mesh: m };
    let mut hs = [[0i32; 18]; 18];
    for z in 0..18 { for x in 0..18 { hs[z][x] = height(ox + x as i32 - 1, oz + z as i32 - 1); } }
    let top = hs.iter().flatten().max().unwrap() + 12;
    if oy > top.max(SEA) || oy < -64 { return done(m); }
    let mut b = vec![None; 18 * 18 * 18];
    for y in 0..18 { for z in 0..18 { for x in 0..18 { b[idx18(x, y, z)] = block(ox + x as i32 - 1, oy + y as i32 - 1, oz + z as i32 - 1, hs[z][x]); } } }
    // trees and flowers
    let mut plants = vec![];
    for tz in -4..20 { for tx in -4..20 {
        let (x, z) = (ox + tx, oz + tz);
        let r = hash(x, 77, z);
        if r % 97 != 0 && r % 9 != 1 { continue; }
        let h = height(x, z);
        if h <= SEA + 1 { continue; }
        if r % 97 == 0 {
            let t = Tree { x, z, y: h + 1 };
            for y in 0..18i32 { for z in 0..18i32 { for x in 0..18i32 {
                let (dx, dy, dz) = (ox + x - 1 - t.x, oy + y - 1 - t.y, oz + z - 1 - t.z);
                let c = &mut b[idx18(x as usize, y as usize, z as usize)];
                if dx == 0 && dz == 0 && (0..6).contains(&dy) { *c = Some(LOG); }
                else if c.is_none() && (3..8).contains(&dy) && dx * dx + dz * dz + (dy - 5) * (dy - 5) < 10 { *c = Some(if t.x % 7 == 0 { GLASS } else { LEAVES }); }
            } } }
        } else { plants.push((tx, h + 1 - oy, tz)); }
    } }
    let solid = |c: Option<u16>| matches!(c, Some(t) if t != WATER && t != LEAVES && t != GLASS);
    let light = |x: usize, y: usize, z: usize| -> u32 {
        let depth = hs[z][x] - (oy + y as i32 - 1);
        let sky = if depth < 0 { 15 } else { 0 };
        let glow = (noise(ox + x as i32, oy + y as i32, oz + z as i32, 14) * 30.0 - 15.0).clamp(0.0, 14.0) as u32;
        sky << 4 | if depth < 0 { 0 } else { glow }
    };
    for d in Dir::ALL {
        let n = d.normal();
        let before = m.cubes.len();
        for y in 1..17usize { for z in 1..17usize { for x in 1..17usize {
            let Some(t) = b[idx18(x, y, z)] else { continue };
            let (nx, ny, nz) = ((x as i32 + n[0]) as usize, (y as i32 + n[1]) as usize, (z as i32 + n[2]) as usize);
            let o = b[idx18(nx, ny, nz)];
            if solid(o) || (o == Some(t) && t != LEAVES) { continue; }
            if t == WATER && d != Dir::Up { continue; }
            let l = light(nx, ny, nz);
            if t == WATER || t == GLASS {
                let c = corners(d);
                for (i, c) in c.iter().enumerate() {
                    let q = [x as f32 - 1.0 + c[0], y as f32 - 1.0 + c[1] * if t == WATER { 0.875 } else { 1.0 }, z as f32 - 1.0 + c[2]];
                    m.translucent.push(vert(q, i, t, if t == WATER { 0x3c1f | 0x0300 } else { 0xffff }, l));
                }
                continue;
            }
            let layer = if t == GRASS_TOP && d != Dir::Up { if d == Dir::Down { DIRT } else { GRASS_SIDE } } else { t };
            let mut ao = 0;
            for (i, c) in corners(d).iter().enumerate() {
                let s = [c[0] as i32 * 2 - 1, c[1] as i32 * 2 - 1, c[2] as i32 * 2 - 1];
                let at = |mask: [i32; 3]| { let e = |k: usize| if n[k] != 0 { 0 } else { s[k] * mask[k] }; solid(b[idx18((nx as i32 + e(0)) as usize, (ny as i32 + e(1)) as usize, (nz as i32 + e(2)) as usize)]) as u32 };
                let (u, v) = match d { Dir::Up | Dir::Down => ([1, 0, 0], [0, 0, 1]), Dir::North | Dir::South => ([1, 0, 0], [0, 1, 0]), _ => ([0, 0, 1], [0, 1, 0]) };
                let (a, bb, c) = (at(u), at(v), at([1, 1, 1]));
                ao |= (3 - if a + bb == 2 { 3 } else { a + bb + c }) << (2 * i);
            }
            let k = |i: u32| ao >> (2 * i) & 3;
            let flip = (k(0) + k(2) < k(1) + k(3)) as u32;
            let tint = match layer { GRASS_TOP => 0x5de9u32, LEAVES => 0x4d66, _ => 0xffff };
            m.cubes.push(CubeFace { pos: (x as u32 - 1) | (y as u32 - 1) << 4 | (z as u32 - 1) << 8 | (d as u32) << 12 | flip << 18 | ((t == LEAVES) as u32) << 19, tex: layer as u32 | tint << 16, light: l * 0x0101_0101, ao });
        } } }
        m.cube_counts[d as usize] = (m.cubes.len() - before) as u32;
    }
    for (x, y, z) in plants {
        if !(0..16).contains(&x) || !(0..16).contains(&y) || !(0..16).contains(&z) || b[idx18(x as usize + 1, y as usize + 1, z as usize + 1)].is_some() { continue; }
        for (a, c) in [([0.15, 0.15], [0.85, 0.85]), ([0.85, 0.85], [0.15, 0.15]), ([0.15, 0.85], [0.85, 0.15]), ([0.85, 0.15], [0.15, 0.85])] {
            for (i, (p, h)) in [(a, 1.0), (a, 0.0), (c, 0.0), (c, 1.0)].iter().enumerate() { m.models.push(vert([x as f32 + p[0], y as f32 + h, z as f32 + p[1]], i, FLOWER, 0xffff, 0xf0)); }
        }
    }
    done(m)
}
fn corners(d: Dir) -> [[f32; 3]; 4] {
    match d {
        Dir::Down => [[0., 0., 1.], [0., 0., 0.], [1., 0., 0.], [1., 0., 1.]], Dir::Up => [[0., 1., 0.], [0., 1., 1.], [1., 1., 1.], [1., 1., 0.]],
        Dir::North => [[1., 1., 0.], [1., 0., 0.], [0., 0., 0.], [0., 1., 0.]], Dir::South => [[0., 1., 1.], [0., 0., 1.], [1., 0., 1.], [1., 1., 1.]],
        Dir::West => [[0., 1., 0.], [0., 0., 0.], [0., 0., 1.], [0., 1., 1.]], Dir::East => [[1., 1., 1.], [1., 0., 1.], [1., 0., 0.], [1., 1., 0.]],
    }
}
fn vert(p: [f32; 3], corner: usize, layer: u16, color: u16, light: u32) -> ModelVertex {
    ModelVertex { pos: p.map(|v| ((v + 8.0) * 2048.0) as u16), layer, uv: [[0, 0], [0, 65535], [65535, 65535], [65535, 0]][corner], color, light: ((light & 15) * 16 | (light >> 4) * 16 << 8) as u16 }
}

fn textures() -> TextureSet {
    let pic = |t: u16, frame: i32| -> Vec<u8> {
        let mut o = vec![];
        for y in 0..16i32 { for x in 0..16i32 {
            let r = (hash(x, y + 31 * t as i32, 5) % 40) as i32 - 20;
            let c = |r0: i32, g: i32, b: i32, a: i32| [(r0 + r).clamp(0, 255) as u8, (g + r).clamp(0, 255) as u8, (b + r).clamp(0, 255) as u8, a as u8];
            o.extend(match t {
                STONE => c(125, 125, 128, 255), DIRT => c(134, 96, 67, 255), GRASS_TOP => c(200, 200, 200, 255), SAND => c(219, 207, 163, 255),
                GRASS_SIDE => if y < 3 + (hash(x, 1, 1) % 3) as i32 { c(100, 160, 70, 255) } else { c(134, 96, 67, 255) },
                LOG => { let k = (x % 4 == 0) as i32 * -25; c(105 + k, 82 + k, 50 + k, 255) }
                LEAVES => if hash(x, y, 3) % 4 == 0 { [90, 130, 60, 0] } else { c(190, 190, 190, 255) },
                FLOWER => if (x - 7).abs() + (y - 4).abs() < 4 { c(220, 60, 60, 255) } else if x == 7 && y > 4 { c(60, 140, 50, 255) } else { [60, 140, 50, 0] },
                WATER => { let w = (((x + y * 2 + frame) as f32 * 0.7).sin() * 18.0) as i32; [(150 + w) as u8, (165 + w) as u8, (215 + w) as u8, 170] }
                GLASS => if x == 0 || y == 0 || x == 15 || y == 15 { [220, 120, 60, 220] } else { [230, 140, 70, 110] },
                // an F with a red dot in the top left corner: shows turning and mirroring
                _ => if x < 3 && y < 3 { [255, 0, 0, 255] } else if (x == 5 && (3..13).contains(&y)) || (y == 3 && (5..12).contains(&x)) || (y == 7 && (5..10).contains(&x)) { [0, 0, 0, 255] } else { [235, 235, 235, 255] },
            });
        } }
        o
    };
    let names: Vec<String> = (0..11).map(|i| format!("t{i}")).collect();
    let mut mips: [Vec<u8>; 5] = Default::default();
    for t in 0..11u16 {
        let mut p = pic(t, 0);
        let mut n = 16usize;
        for m in &mut mips {
            m.extend(&p);
            let h = (n / 2).max(1);
            let mut q = vec![];
            if n > 1 { for y in 0..h { for x in 0..h { for c in 0..4 {
                let v = [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(a, b)| p[((y * 2 + b) * n + x * 2 + a) * 4 + c] as u32);
                q.push(if c == 3 && t == LEAVES { 255 } else { (v.iter().sum::<u32>() / 4) as u8 });
            } } } }
            p = q;
            n = h;
        }
    }
    let animated = vec![Animation { layer: WATER, frames: (0..9).map(|f| pic(WATER, f)).collect(), order: (0..9).map(|f| (f, 3)).collect(), interpolate: true }];
    TextureSet { names, mips, animated: if has("--plain") { vec![] } else { animated } }
}

/// Letters on all sides: row z=0 plain, then turned by 1, 2, 3 quarter turns, then mirrored; a glass stack behind for sorting.
fn uv_scene(up: &Uploader) {
    let mut m = MeshOutput::default();
    for d in Dir::ALL {
        for k in 0..5u32 {
            let (rot, mirror) = if k < 4 { (k, 0) } else { (0, 1) };
            m.cubes.push(CubeFace { pos: (1 + k * 3) | 4 << 4 | 4 << 8 | (d as u32) << 12 | rot << 15 | mirror << 17 | (k & 1) << 18, tex: LETTER as u32 | 0xffff << 16, light: 0xf0f0_f0f0, ao: 0xff });
        }
        m.cube_counts[d as usize] = 5;
    }
    for z in [3, 0, 2, 1] { for i in 0..4 { m.translucent.push(vert({ let c = corners(Dir::South)[i]; [2.0 + z as f32 + c[0] * 8.0, 8.0 + z as f32 * 0.7 + c[1] * 4.0, 1.0 + z as f32 * 2.0 + c[2]] }, i, GLASS, [0xf800, 0x07e0, 0x001f, 0xffff][z], 0xf0)); } }
    up.upload(SectionMesh { pos: SectionPos { x: 0, y: 4, z: 0 }, version: 1, mesh: m });
}

fn arg(n: &str) -> Option<String> { let a: Vec<_> = std::env::args().collect(); a.iter().position(|x| x == n).and_then(|i| a.get(i + 1).cloned()) }
fn has(n: &str) -> bool { std::env::args().any(|x| x == n) }

fn camera(t: f64) -> Camera {
    let a = t * 0.12;
    Camera { pos: DVec3::new(a.cos() * 90.0, 128.0 + (t * 0.5).sin() * 14.0, a.sin() * 90.0), yaw: (t * 28.0) as f32, pitch: 12.0 + 14.0 * (t * 0.7).sin() as f32, fov_y: 70.0 }
}

fn drive(mut r: Renderer, rx: mpsc::Receiver<(u32, u32)>, stop: Arc<AtomicBool>, load: Arc<Load>) {
    let seconds: f64 = arg("--seconds").map_or(10.0, |s| s.parse().unwrap());
    let shot = arg("--shot");
    let uv = arg("--scene").is_some();
    let base: f64 = arg("--at").map_or(0.0, |s| s.parse().unwrap());
    let radius = load.radius as f32 * 16.0;
    println!("{}", r.describe());
    r.set_fps_cap(arg("--fps-cap").map(|s| s.parse().unwrap()));
    let night = has("--night");
    let mut env = Environment { time_of_day: 0.25, sky: [0.47, 0.65, 1.0], fog: [0.75, 0.85, 1.0], fog_start: radius * 0.85, fog_end: radius, sky_light: 1.0, gamma: arg("--gamma").map_or(0.5, |s| s.parse().unwrap()), ambient: 0.0, flat_shade: false };
    if night { env.sky = [0.01, 0.01, 0.03]; env.fog = [0.03, 0.04, 0.07]; env.sky_light = 0.12; }
    let mut ov = Overlay::default();
    let checker: Vec<u8> = (0..64 * 64).flat_map(|i| [(i % 64 * 4) as u8, (i / 64 * 4) as u8, 80, 255]).collect();
    r.update_canvas(0, 0, 0, 64, 64, &checker);
    let first = Instant::now();
    let up = r.uploader();
    let mut frame = |r: &mut Renderer, t: f64, text: &str| -> FrameStats {
        while let Ok((w, h)) = rx.try_recv() { r.resize(w, h); }
        ov.clear();
        ov.quad(4.0, 4.0, 560.0, 50.0, 8.0, rgba(0, 0, 0, 150), Paint::Plain);
        ov.text(12.0, 10.0, 2.0, WHITE, text);
        ov.quad(12.0, 70.0, 96.0, 96.0, 48.0, WHITE, Paint::Canvas { layer: 0, uv0: [0.0; 2], uv1: [0.0625; 2] });
        ov.quad(120.0, 70.0, 48.0, 48.0, 0.0, WHITE, Paint::Block { layer: GRASS_SIDE, uv0: [0.0; 2], uv1: [1.0; 2] });
        ov.line(120.0, 130.0, 200.0, 160.0, 3.0, rgba(255, 200, 0, 255));
        let cam = if uv { Camera { pos: DVec3::new(8.0 + (t * 0.8).sin() * 9.0 , 71.5 + (t * 0.5).cos() * 3.0, 17.0), yaw: 180.0 + (t * 0.8).sin() as f32 * 38.0, pitch: 4.0, fov_y: 70.0 } } else { camera(t) };
        if uv {
            ov.world_box(DVec3::new(0.99, 67.99, 3.99), DVec3::new(2.01, 69.01, 5.01), 3.0, rgba(0, 0, 0, 255), false);
            ov.world_box(DVec3::new(4.0, 68.0, 1.0), DVec3::new(5.0, 69.0, 2.0), 2.0, rgba(255, 0, 255, 255), true);
        }
        if has("--plain") && !uv { ov.clear(); }
        let mut cam = cam;
        if night && !uv { cam.pos.y = height(cam.pos.x as i32, cam.pos.z as i32) as f64 + 3.0; ov.light(cam.pos, 14.0); }
        r.render(&cam, &env, &ov).unwrap_or_else(|e| { eprintln!("render: {e}"); std::process::exit(3) })
    };
    // fill: frames keep running while sections stream in
    let mut worst = 0.0f32;
    let mut n = 0;
    loop {
        let t = Instant::now();
        frame(&mut r, base, "loading");
        n += 1;
        if n > 5 { worst = worst.max(t.elapsed().as_secs_f32() * 1000.0); }
        if load.left.load(Relaxed) == 0 && up.waiting() == 0 { break; }
        if stop.load(Relaxed) { return; }
    }
    for _ in 0..8 { frame(&mut r, base, "loading"); }
    println!("loaded {} sections in {:.2} s while drawing {n} frames, longest {worst:.1} ms, geometry {} MB", load.sent.load(Relaxed), first.elapsed().as_secs_f32(), r.geometry_used() >> 20);

    let start = Instant::now();
    let mut last = start;
    let (mut times, mut sum, mut tm) = (vec![], FrameStats::default(), Times::default());
    let mut text = String::new();
    let mut said = start;
    load.stream.store(has("--stream"), Relaxed);
    while !stop.load(Relaxed) {
        let t = (last - start).as_secs_f64();
        if t > seconds { break; }
        let s = frame(&mut r, if has("--still") { base } else if has("--jump") { (hash(times.len() as i32, 4, 4) % 1000) as f64 } else { base + t }, &text);
        let now = Instant::now();
        times.push((now - last).as_secs_f32() * 1000.0);
        last = now;
        let x = r.times();
        sum.cpu_ms += s.cpu_ms; sum.gpu_ms += s.gpu_ms; sum.sections_drawn += s.sections_drawn; sum.quads += s.quads; sum.vram_mb = s.vram_mb; sum.sections_total = s.sections_total;
        tm.wait += x.wait; tm.acquire += x.acquire; tm.record += x.record; tm.submit += x.submit; tm.present += x.present;
        for i in 0..5 { tm.gpu[i] += x.gpu[i]; }
        tm.overflow = tm.overflow.max(x.overflow); tm.occluded = x.occluded; tm.trans_sections = x.trans_sections;
        if (now - said).as_secs_f32() > 0.25 { said = now; text = format!("{:.0} fps  cpu {:.3}  gpu {:.3} ms\n{} of {} sections, {} quads", 1000.0 / times.last().unwrap(), s.cpu_ms, s.gpu_ms, s.sections_drawn, s.sections_total, s.quads); }
    }
    let el = start.elapsed().as_secs_f32();
    let n = times.len().max(1) as f32;
    times.sort_by(|a, b| b.total_cmp(a));
    let k = (times.len() / 100).max(1);
    let low = 1000.0 / (times.iter().take(k).sum::<f32>() / k as f32);
    println!("average {:.0} fps | 1% low {low:.0} fps | longest {:.2} ms | {} frames in {el:.1} s", n / el, times.first().unwrap_or(&0.0), times.len());
    println!("cpu {:.3} ms (record {:.3}, submit {:.3}, present {:.3}; waiting: gpu {:.3}, image {:.3})", sum.cpu_ms / n, tm.record / n, tm.submit / n, tm.present / n, tm.wait / n, tm.acquire / n);
    println!("gpu {:.3} ms (cull {:.3}, draw {:.3}, pyramid {:.3}, cull+sort {:.3}, draw+sky+water {:.3})", sum.gpu_ms / n, tm.gpu[0] / n, tm.gpu[1] / n, tm.gpu[2] / n, tm.gpu[3] / n, tm.gpu[4] / n);
    println!("sections drawn {:.0} of {}, occluded {}, translucent {}, quads {:.0}, dropped draws {}, vram {:.0} MB, geometry {:.1} MB{}", sum.sections_drawn as f32 / n, sum.sections_total, tm.occluded, tm.trans_sections, sum.quads as f32 / n, tm.overflow, sum.vram_mb, r.geometry_used() as f32 / 1048576.0, if up.is_full() { " FULL" } else { "" });
    if has("--stream") { println!("rebuilt {} sections during the run", load.sent.load(Relaxed) - load.total); }
    load.stream.store(false, Relaxed);
    if has("--stream") { // let the last rebuilds arrive, so the picture is the same as without them
        let t = Instant::now();
        while t.elapsed().as_millis() < 700 || up.waiting() > 0 { frame(&mut r, base, &text); }
        let s = frame(&mut r, base, &text);
        println!("after the rebuilding: {} sections, geometry {:.1} MB, full {}", s.sections_total, r.geometry_used() as f32 / 1048576.0, up.is_full());
    }
    if let Some(p) = shot {
        r.screenshot(p.as_ref());
        frame(&mut r, if has("--still") { base } else { base + seconds }, &text);
        println!("screenshot {p}");
    }
    up.clear();
    drop(r);
    println!("validation messages: {}", VALIDATION_MESSAGES.load(Relaxed));
}

struct Load { left: AtomicUsize, next: AtomicUsize, sent: AtomicU64, total: u64, stream: AtomicBool, radius: i32 }
fn load(up: Uploader) -> Arc<Load> {
    let radius: i32 = arg("--radius").map_or(32, |s| s.parse().unwrap());
    if arg("--scene").is_some() { uv_scene(&up); return Arc::new(Load { left: 0.into(), next: 0.into(), sent: 1.into(), total: 1, stream: false.into(), radius: 32 }); }
    let mut list = vec![];
    for x in -radius..=radius { for z in -radius..=radius { for y in -4..12 { list.push(SectionPos { x, y, z }); } } }
    list.sort_by_key(|p| p.x * p.x + p.z * p.z);
    let l = Arc::new(Load { left: list.len().into(), next: 0.into(), sent: 0.into(), total: list.len() as u64, stream: false.into(), radius });
    let list = Arc::new(list);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().saturating_sub(3).clamp(2, 12));
    for t in 0..threads {
        let (l, list, up) = (l.clone(), list.clone(), up.clone());
        std::thread::spawn(move || {
            loop {
                let i = l.next.fetch_add(1, Relaxed);
                if i >= list.len() { break; }
                while up.waiting() > 4000 { std::thread::sleep(Duration::from_millis(1)); }
                up.upload(mesh(list[i], 1));
                l.sent.fetch_add(1, Relaxed);
                l.left.fetch_sub(1, Relaxed);
            }
            // --stream: like walking and building, over and over; some sections vanish and come back
            let mut k = t as u32;
            loop {
                if !l.stream.load(Relaxed) { std::thread::sleep(Duration::from_millis(5)); continue; }
                if up.waiting() > 500 { std::thread::sleep(Duration::from_millis(1)); continue; }
                k += threads as u32;
                let p = list[hash(k as i32, 1, 2) as usize % list.len()];
                if k % 5 == 0 { up.remove(p); }
                up.upload(mesh(p, 1 + k as u64));
                l.sent.fetch_add(1, Relaxed);
            }
        });
    }
    l
}

struct App { thread: Option<std::thread::JoinHandle<()>>, tx: Option<mpsc::Sender<(u32, u32)>>, stop: Arc<AtomicBool>, window: Option<Arc<Window>>, began: Instant, step: u32 }
impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() { return; }
        let (w, h) = size();
        let win = Arc::new(el.create_window(Window::default_attributes().with_title("SVCraft render test").with_inner_size(PhysicalSize::new(w, h)).with_active(false)).unwrap());
        if has("--borderless") { set_borderless(&win, true); }
        let r = Renderer::new(win.clone(), &textures(), options()).unwrap_or_else(|e| { eprintln!("start: {e}"); std::process::exit(2) });
        let (tx, rx) = mpsc::channel();
        let l = load(r.uploader());
        let stop = self.stop.clone();
        self.window = Some(win);
        self.tx = Some(tx);
        self.thread = Some(std::thread::Builder::new().name("render".into()).spawn(move || drive(r, rx, stop, l)).unwrap());
    }
    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, e: WE) {
        match e {
            WE::CloseRequested => self.stop.store(true, Relaxed),
            WE::Resized(s) => { if let Some(t) = &self.tx { let _ = t.send((s.width, s.height)); } }
            _ => {}
        }
    }
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if self.thread.as_ref().is_some_and(|t| t.is_finished()) {
            if self.thread.take().unwrap().join().is_err() { std::process::exit(4); }
            el.exit();
            return;
        }
        // --resizes: sizes, minimise and back, twice a second
        if has("--resizes") && self.began.elapsed().as_millis() as u32 / 500 > self.step {
            self.step += 1;
            let w = self.window.as_ref().unwrap();
            match self.step % 5 { 0 => { let _ = w.request_inner_size(PhysicalSize::new(640, 401)); } 1 => { let _ = w.request_inner_size(PhysicalSize::new(1001, 333)); } 2 => w.set_minimized(true), 3 => w.set_minimized(false), _ => { let _ = w.request_inner_size(PhysicalSize::new(200, 700)); } }
        }
        el.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(20)));
    }
}
fn size() -> (u32, u32) { arg("--size").map_or((1280, 720), |s| { let (w, h) = s.split_once('x').unwrap(); (w.parse().unwrap(), h.parse().unwrap()) }) }
fn options() -> Options { Options { validate: has("--validate"), occlusion: !has("--no-occlusion"), present: if has("--vsync") { Present::Vsync } else { Present::Uncapped }, geometry_mb: arg("--geometry-mb").map_or(2048, |s| s.parse().unwrap()), ..Default::default() } }

fn main() {
    if has("--headless") {
        let r = Renderer::headless(size(), &textures(), options()).unwrap_or_else(|e| { eprintln!("start: {e}"); std::process::exit(2) });
        if has("--validate") && r.describe().contains("validation off") { println!("the validation layer is not installed here"); }
        let l = load(r.uploader());
        return drive(r, mpsc::channel().1, Arc::new(AtomicBool::new(false)), l);
    }
    let el = EventLoop::new().unwrap();
    el.run_app(&mut App { thread: None, tx: None, stop: Arc::new(AtomicBool::new(false)), window: None, began: Instant::now(), step: 0 }).unwrap();
}

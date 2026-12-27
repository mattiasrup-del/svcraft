//! The world thread: owns the chunks and the player, 20 ticks a second, feeds the mesh pool.
use crate::{raycast::cast, Args, Res};
use glam::{DVec3, Vec3};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, AtomicUsize, Ordering::*};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use vc_core::*;
use vc_mesh::{FluidLayers, MeshPool, PoolConfig, Rules};
use vc_render::Uploader;
use vc_world::{Anvil, BiomeRegistry, BiomeTint, BiomeTinter, Input, LoadedChunk, Player, States, World};
use winit::keyboard::KeyCode;

const TICK: Duration = Duration::from_millis(50);

pub struct Assets { pub table: Arc<BlockTable>, pub textures: TextureSet, colors: Arc<vc_assets::BiomeColors>, states: States, rules: Rules }
impl Assets {
    pub fn load(a: &Args) -> Res<Assets> {
        let t = Instant::now();
        let (table, textures, colors) = vc_assets::load_shapes(&a.jar.clone().unwrap_or_else(|| a.data.join("client.jar")), &a.packs, &a.data, !a.bridge || a.shapes).map_err(|e| format!("block data in {}: {e}", a.data.display()))?;
        let states = States::load(&a.data.join("blocks.json"))?;
        let rules = std::fs::read_to_string(a.data.join("config/bettergrass.json")).ok().and_then(|j| Rules::from_bettergrass(&j, &states, &table)).unwrap_or_default();
        println!("assets: {} states, {} textures, {:.0} ms", table.states.len(), textures.names.len(), t.elapsed().as_secs_f64() * 1e3);
        Ok(Assets { table: Arc::new(table), textures, colors: Arc::new(colors), states, rules })
    }
    fn fluids(&self) -> FluidLayers {
        let l = |n: &str| self.textures.names.iter().position(|x| x.strip_prefix("minecraft:block/") == Some(n)).unwrap_or(0) as u16;
        FluidLayers { water_still: l("water_still"), water_flow: l("water_flow"), lava_still: l("lava_still"), lava_flow: l("lava_flow") }
    }
}
/// Colours by biome number; the numbers are the server's own order, `ids` leads to ours.
struct Colors(Arc<vc_assets::BiomeColors>, Option<Vec<u16>>);
impl Colors { fn id(&self, b: u16) -> u16 { self.1.as_ref().map_or(b, |m| m.get(b as usize).copied().unwrap_or(0)) } }
impl Assets {
    /// For a world whose biomes are numbered in this order.
    pub fn tinter(&self, names: &[String]) -> Arc<dyn BiomeTinter> { Arc::new(Colors(self.colors.clone(), Some(names.iter().map(|n| self.colors.id(n).unwrap_or(0)).collect()))) }
}
impl BiomeTinter for Colors {
    fn positional(&self, b: u16) -> bool { let b = self.id(b); self.0.names.get(b as usize).is_some_and(|n| n.ends_with(":swamp") || n.ends_with(":mangrove_swamp")) }
    fn tint(&self, b: u16, x: i32, z: i32) -> BiomeTint { let b = self.id(b); [self.0.grass(b, x, z), self.0.foliage(b, x, z), self.0.water(b, x, z)] }
}

#[derive(Default)]
pub struct Keys(AtomicU32);
impl Keys {
    fn bit(k: KeyCode) -> u32 {
        match k {
            KeyCode::KeyW => 1, KeyCode::KeyS => 2, KeyCode::KeyA => 4, KeyCode::KeyD => 8, KeyCode::Space => 16,
            KeyCode::ShiftLeft => 32, KeyCode::ControlLeft => 64, KeyCode::KeyC => 128, _ => 0,
        }
    }
    pub fn set(&self, k: KeyCode, on: bool) { let b = Self::bit(k); if on { self.0.fetch_or(b, Relaxed); } else { self.0.fetch_and(!b, Relaxed); } }
    pub fn release_all(&self) { self.0.store(0, Relaxed) }
    pub fn zoom(&self) -> bool { self.0.load(Relaxed) & 128 != 0 }
    fn input(&self) -> Input {
        let k = self.0.load(Relaxed);
        let d = |b: u32| (k & b != 0) as i32 as f32;
        Input { forward: d(1) - d(2), left: d(4) - d(8), jump: k & 16 != 0, sneak: k & 32 != 0, sprint: k & 64 != 0 }
    }
}

/// What the render thread needs to place the camera. Copied out under a lock held for nanoseconds.
#[derive(Clone, Copy)]
pub struct Pose { pub player: Player, /// eye at the last two ticks
    pub eye: [DVec3; 2], pub at: Instant, pub target: Option<BlockPos> }

pub struct Shared {
    pub keys: Keys,
    /// yaw, pitch as f32 bits; written by the window thread, read every frame
    look: [AtomicU32; 2],
    clicks: Mutex<Vec<bool>>,
    fly: AtomicBool,
    pub pose: Mutex<Option<Pose>>,
    pub uploader: OnceLock<Uploader>,
    /// benchmark flight: middle, radius and height for every degree
    pub course: OnceLock<Course>,
    /// chunks read, sections handed to the renderer
    pub chunks: AtomicUsize,
    pub meshed: AtomicUsize,
    /// everything in reach is loaded, meshed and handed over
    pub complete: AtomicBool,
    /// 0 overworld, 1 Nether, 2 End: picks sky, fog and light
    pub dimension: AtomicU8,
}
impl Shared {
    pub fn new(look: [f32; 2]) -> Shared {
        Shared {
            keys: Keys::default(), look: look.map(|v| AtomicU32::new(v.to_bits())), clicks: Mutex::default(), fly: AtomicBool::new(true), pose: Mutex::new(None),
            uploader: OnceLock::new(), course: OnceLock::new(), chunks: AtomicUsize::new(0), meshed: AtomicUsize::new(0), complete: AtomicBool::new(false), dimension: AtomicU8::new(0),
        }
    }
    pub fn look(&self) -> [f32; 2] { [0, 1].map(|i| f32::from_bits(self.look[i].load(Relaxed))) }
    pub fn set_look(&self, yaw: f32, pitch: f32) { self.look[0].store(yaw.to_bits(), Relaxed); self.look[1].store(pitch.clamp(-90.0, 90.0).to_bits(), Relaxed); }
    /// Mouse counts; 0.15 degrees each is the game's default sensitivity.
    pub fn turn(&self, dx: f32, dy: f32) { let [y, p] = self.look(); self.set_look((y + dx * 0.15).rem_euclid(360.0), p + dy * 0.15); }
    pub fn click(&self, dig: bool) { self.clicks.lock().unwrap().push(dig); }
    pub fn toggle_fly(&self) { self.fly.fetch_xor(true, Relaxed); }
}
pub fn forward(yaw: f32, pitch: f32) -> Vec3 {
    let ((sy, cy), (sp, cp)) = (yaw.to_radians().sin_cos(), pitch.to_radians().sin_cos());
    Vec3::new(-sy * cp, -sp, cy * cp)
}

pub struct Course { pub mid: DVec3, pub radius: f64, pub height: Vec<f64> }
impl Course {
    /// Above everything within 12 blocks of the way, then smoothed without ever going below that.
    fn new(w: &World, mid: DVec3, radius: f64) -> Course {
        let top: Vec<f64> = (0..360).map(|d| {
            let a = (d as f64).to_radians();
            (-12..=12).step_by(3).flat_map(|i| (-12..=12).step_by(3).map(move |j| (i, j)))
                .map(|(i, j)| ground(w, (mid.x + a.cos() * radius) as i32 + i, (mid.z + a.sin() * radius) as i32 + j)).fold(f64::MIN, f64::max) + 4.0
        }).collect();
        Course { mid, radius, height: smooth(&top) }
    }
    pub fn at(&self, degrees: f64) -> f64 {
        let d = degrees.rem_euclid(360.0);
        let (i, f) = (d as usize % 360, d.fract());
        self.height[i] * (1.0 - f) + self.height[(i + 1) % 360] * f
    }
}
/// Widest maximum first, then the mean over the same window: never below the input.
fn smooth(top: &[f64]) -> Vec<f64> {
    const W: usize = 10;
    let n = top.len();
    let near = |v: &[f64], i: usize| (0..=2 * W).map(|k| v[(i + n + k - W) % n]).collect::<Vec<_>>();
    let wide: Vec<f64> = (0..n).map(|i| near(top, i).into_iter().fold(f64::MIN, f64::max)).collect();
    (0..n).map(|i| near(&wide, i).iter().sum::<f64>() / (2 * W + 1) as f64).collect()
}

/// Reads the chunks around `centre`, nearest region first, on a few threads.
fn read_world(a: &Args, x: &Assets, centre: ChunkPos, tx: mpsc::Sender<Vec<LoadedChunk>>, stop: &AtomicBool) -> Res<()> {
    let biomes = BiomeRegistry::new(x.colors.names.clone());
    let anvil = Anvil::new(&a.world, &x.states, &biomes);
    let far = |lo: i32, hi: i32, c: i32| (lo - c).max(c - hi).max(0);
    let mut regions: Vec<(i32, (i32, i32))> = anvil.regions()?.into_iter()
        .map(|(rx, rz)| (far(rx * 32, rx * 32 + 31, centre.x).max(far(rz * 32, rz * 32 + 31, centre.z)), (rx, rz))).filter(|r| r.0 <= a.view).collect();
    regions.sort();
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get() / 2).clamp(1, 8);
    for (_, (rx, rz)) in regions {
        let region = anvil.region(rx, rz)?;
        let mut todo: Vec<(i32, usize)> = (0..1024usize)
            .map(|i| ((rx * 32 + (i & 31) as i32 - centre.x).abs().max((rz * 32 + (i >> 5) as i32 - centre.z).abs()), i)).filter(|c| c.0 <= a.view).collect();
        todo.sort();
        let next = AtomicUsize::new(0);
        let (anvil, region, todo, next) = (&anvil, &region, &todo, &next);
        std::thread::scope(|s| {
            for _ in 0..threads {
                let tx = tx.clone();
                s.spawn(move || loop {
                    let from = next.fetch_add(8, Relaxed);
                    if from >= todo.len() || stop.load(Relaxed) { return; }
                    let got: Vec<LoadedChunk> = todo[from..(from + 8).min(todo.len())].iter().filter_map(|(_, i)| match anvil.chunk(region, *i) {
                        Ok(c) => c,
                        Err(e) => { eprintln!("chunk {i} of region {rx},{rz}: {e}"); None }
                    }).collect();
                    if tx.send(got).is_err() { return; }
                });
            }
        });
    }
    Ok(())
}

/// Feet position on top of the highest block of this column.
fn ground(w: &World, x: i32, z: i32) -> f64 { (-64..320).rev().find(|y| w.block(BlockPos { x, y: *y, z }) != AIR).map_or(100.0, |y| y as f64 + 1.0) }

/// Waits for the renderer; None when the program ends first.
pub fn uploader(g: &Shared, stop: &AtomicBool) -> Option<Uploader> {
    while !stop.load(Relaxed) {
        if let Some(u) = g.uploader.get() { return Some(u.clone()); }
        std::thread::sleep(Duration::from_millis(1));
    }
    None
}
/// The mesh threads and the one that hands their work to the renderer.
pub fn pool(a: &Args, x: &Assets, g: &Arc<Shared>, up: Uploader, stop: &Arc<AtomicBool>) -> Res<(Arc<MeshPool>, std::thread::JoinHandle<()>)> {
    let pool = Arc::new(MeshPool::new(x.table.clone(), PoolConfig { threads: a.threads, fluids: x.fluids(), rules: x.rules.clone(), ..Default::default() }));
    let (p, g, stop) = (pool.clone(), g.clone(), stop.clone());
    let mover = std::thread::Builder::new().name("handover".into()).spawn(move || while !stop.load(Relaxed) {
        // leave work with the pool while the card is behind: it keeps the nearest first
        if up.waiting() > 512 { std::thread::sleep(Duration::from_millis(1)); continue; }
        if let Some(m) = p.recv_timeout(Duration::from_millis(20)) { up.upload(m); g.meshed.fetch_add(1, Relaxed); }
    })?;
    Ok((pool, mover))
}

pub fn run(a: Args, x: Arc<Assets>, g: Arc<Shared>, stop: Arc<AtomicBool>) -> Res<()> {
    let Some(up) = uploader(&g, &stop) else { return Ok(()) };
    let began = Instant::now();
    let (pool, mover) = pool(&a, &x, &g, up, &stop)?;
    let mut world = World::new(x.table.clone());
    world.set_biome_tinter(Arc::new(Colors(x.colors.clone(), None)));
    let start = a.at.unwrap_or([0.5, 0.0, 0.5]);
    let centre = ChunkPos { x: (start[0] / 16.0).floor() as i32, z: (start[2] / 16.0).floor() as i32 };

    let (tx, rx) = mpsc::channel();
    let reader = {
        let (a, x, stop) = (a.clone(), x.clone(), stop.clone());
        std::thread::Builder::new().name("disk".into()).spawn(move || read_world(&a, &x, centre, tx, &stop))?
    };

    let stone = x.states.default_id("minecraft:stone").unwrap_or(1);
    let mut player: Option<Player> = None;
    let mut waiting: HashSet<SectionPos> = HashSet::new();
    let (mut reading, mut submitted) = (true, 0usize);
    let mut next_tick = Instant::now();
    let result = loop {
        if stop.load(Relaxed) { break Ok(()); }
        // new chunks until the next tick is due
        let mut got = Vec::new();
        while reading {
            match rx.recv_timeout(next_tick.saturating_duration_since(Instant::now()).min(Duration::from_millis(5))) {
                Ok(c) => { got.extend(c); if got.len() >= 64 { break; } }
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => reading = false,
            }
        }
        if !got.is_empty() { g.chunks.fetch_add(got.len(), Relaxed); world.load(got); }
        let [yaw, pitch] = g.look();
        if player.is_none() && (world.is_loaded(centre) || !reading) {
            if world.chunk_count() == 0 { break Err(format!("no chunks around {start:?} in {}", a.world.display()).into()); }
            let y = if a.at.is_some() { start[1] } else { ground(&world, start[0].floor() as i32, start[2].floor() as i32) + 12.0 };
            player = Some(Player::new(DVec3::new(start[0], y, start[2])));
        }
        let mut urgent = false;
        if let Some(p) = &mut player {
            if Instant::now() >= next_tick {
                next_tick = (next_tick + TICK).max(Instant::now() - TICK);
                for dig in g.clicks.lock().unwrap().drain(..).collect::<Vec<_>>() {
                    if let Some((hit, before)) = target(&world, p.eye_at(1.0), yaw, pitch) {
                        urgent |= if dig { world.set_block(hit, AIR) } else if free(p, before) { world.set_block(before, stone) } else { false };
                    }
                }
                p.yaw = yaw;
                p.flying = g.fly.load(Relaxed);
                p.tick(&g.keys.input(), &world, Some(&x.table.names));
                *g.pose.lock().unwrap() = Some(Pose { player: *p, eye: [p.eye_at(0.0), p.eye_at(1.0)], at: Instant::now(), target: target(&world, p.eye_at(1.0), yaw, pitch).map(|t| t.0) });
            }
            if !a.bench { pool.set_camera(p.eye_at(1.0), forward(yaw, pitch)); }
        }
        for c in world.take_unloaded() { pool.remove_chunk(c); }
        waiting.extend(world.take_dirty());
        waiting.retain(|p| {
            if !world.is_ready(*p) { return true; }
            if let Some(n) = world.neighborhood(*p) { pool.submit(n, urgent); submitted += 1; }
            false
        });
        // what still waits now lies at the edge of the loaded area
        if !reading && !g.complete.load(Relaxed) && pool.load() == (0, 0, 0) && g.uploader.get().is_some_and(|u| u.waiting() == 0) {
            println!("world: {} chunks, {submitted} sections meshed and on the card after {:.2} s ({} mesh threads)", world.chunk_count(), began.elapsed().as_secs_f64(), pool.threads());
            if let (true, Some(p)) = (a.bench, &player) { let _ = g.course.set(Course::new(&world, p.pos, ((a.view - 1) as f64 * 6.4).min(180.0))); }
            g.complete.store(true, Release);
        }
        if !reading { std::thread::sleep(next_tick.saturating_duration_since(Instant::now()).clamp(Duration::from_micros(200), Duration::from_millis(5))); }
    };
    stop.store(true, Relaxed);
    let _ = mover.join();
    match reader.join() { Ok(r) => r?, Err(_) => return Err("the disk thread crashed".into()) }
    result
}
fn target(w: &World, eye: DVec3, yaw: f32, pitch: f32) -> Option<(BlockPos, BlockPos)> {
    cast(eye, forward(yaw, pitch).as_dvec3(), 4.5, |p| !matches!(w.table.states[w.block(p) as usize].shape, Shape::Empty | Shape::Fluid { .. }))
}
/// A block put here would not be inside the player.
fn free(p: &Player, b: BlockPos) -> bool {
    let lo = DVec3::new(b.x as f64, b.y as f64, b.z as f64);
    let (min, max) = (p.pos - DVec3::new(0.3, 0.0, 0.3), p.pos + DVec3::new(0.3, p.height(), 0.3));
    !((0..3).all(|a| min[a] < lo[a] + 1.0 && max[a] > lo[a]))
}

#[cfg(test)]
mod tests {
    #[test]
    fn course_stays_above_the_ground() {
        let top: Vec<f64> = (0..360).map(|i| if i % 50 == 0 { 200.0 } else { 70.0 + (i % 7) as f64 }).collect();
        let h = super::smooth(&top);
        assert!(h.iter().zip(&top).all(|(h, t)| h >= t));
        assert!((0..360).all(|i| (h[i] - h[(i + 1) % 360]).abs() < 15.0));
    }
}

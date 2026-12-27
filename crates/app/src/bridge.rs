//! Minecraft itself runs next to us, without drawing its world: it plays, we draw. See bridge/ (the mod) for the other half.
//! World data: the mod speaks the normal protocol on localhost. Its picture (other mods, hand, HUD, menus): shared images. The rest: 8 KB of shared memory, layout as in Shared.java.
use crate::{game::{self, Assets, Pose, Shared}, Args, Res};
use glam::DVec3;
use std::collections::HashSet;
use std::sync::atomic::{fence, AtomicBool, AtomicU32, Ordering::*};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vc_core::*;
use vc_render::{Air, Renderer, Shown};
use vc_world::{Player, World};
use winit::keyboard::KeyCode;

pub const ADDRESS: &str = "127.0.0.1:25599";
const MAGIC: u32 = 0x3142_5653;
const RINGS: u32 = 128;
const BYTES: usize = 8192;
/// Minecraft's light picture, how often it was written, and every slot's sky and fog.
const LIGHT: usize = 4096;
const LIT: usize = 1052;
const AIR: usize = 5120;

/// What Minecraft reports 20 times a second.
#[derive(Clone, Copy, Debug)]
pub struct Tick { pub eye: [DVec3; 2], pub yaw: f32, pub pitch: f32, pub world: bool, pub screen: bool, pub number: u32 }

pub struct Link { map: memmap2::MmapRaw, writer: Mutex<()> }
impl Link {
    pub fn open(a: &Args) -> Res<Link> {
        let p = a.data.join("../bridge.bin");
        let f = std::fs::OpenOptions::new().read(true).write(true).open(&p).map_err(|e| format!("{}: {e}. Start Minecraft with the bridge mod first", p.display()))?;
        let l = Link { map: memmap2::MmapRaw::map_raw(&f)?, writer: Mutex::new(()) };
        if l.map.len() < BYTES || l.get(0) != MAGIC { return Err("bridge.bin is not from the bridge mod".into()); }
        l.set(1036, 0);
        Ok(l)
    }
    fn at(&self, o: usize) -> &AtomicU32 { assert!(o + 4 <= BYTES && o % 4 == 0); unsafe { &*(self.map.as_ptr().add(o) as *const AtomicU32) } }
    fn get(&self, o: usize) -> u32 { self.at(o).load(Relaxed) }
    fn set(&self, o: usize, v: u32) { self.at(o).store(v, Relaxed) }
    fn f32(&self, o: usize) -> f32 { f32::from_bits(self.get(o)) }
    fn f64(&self, o: usize) -> f64 { f64::from_bits(self.get(o) as u64 | (self.get(o + 4) as u64) << 32) }
    fn vec(&self, o: usize) -> DVec3 { DVec3::new(self.f64(o), self.f64(o + 8), self.f64(o + 16)) }

    pub fn tick(&self) -> Option<Tick> {
        for _ in 0..100 {
            let n = self.at(320).load(Acquire);
            if n & 1 == 1 { std::hint::spin_loop(); continue; }
            let f = self.get(384);
            let t = Tick { eye: [self.vec(328), self.vec(352)], yaw: self.f32(376), pitch: self.f32(380), world: f & 1 != 0, screen: f & 2 != 0, number: n };
            fence(Acquire);
            if self.get(320) == n { return Some(t); }
        }
        None
    }
    fn event(&self, e: [u32; 4]) {
        let _one = self.writer.lock().unwrap();
        let head = self.get(1040);
        for (i, v) in e.into_iter().enumerate() { self.set(2048 + (head % RINGS) as usize * 16 + i * 4, v); }
        self.at(1040).store(head.wrapping_add(1), Release);
    }
    pub fn key(&self, k: KeyCode, action: u32, mods: u32) { if let Some(k) = glfw(k) { self.event([1, k, action, mods]); } }
    pub fn text(&self, t: &str, mods: u32) { for c in t.chars().filter(|c| !c.is_control()) { self.event([2, c as u32, 0, mods]); } }
    pub fn button(&self, b: u32, down: bool, mods: u32) { self.event([3, b, down as u32, mods]); }
    /// 0..1 over the window
    pub fn cursor(&self, x: f32, y: f32) { self.event([4, x.to_bits(), y.to_bits(), 0]); }
    pub fn scroll(&self, y: f32) { self.event([5, y.to_bits(), 0, 0]); }
    pub fn look(&self, yaw: f32, pitch: f32) { self.set(1028, yaw.to_bits()); self.set(1032, pitch.to_bits()); self.at(1036).store(1, Release); }
}

/// The render thread's side.
pub struct Overlay { link: Arc<Link>, size: (u32, u32), generation: u32, seq: u32, beat: Instant, shown: Option<Shown>, pub fov: f32, pub frames: u32, failed: bool,
    /// Minecraft's camera is not in the player's eyes (F5, spectating): we look from there too
    pub outside: Option<Camera> }
impl Overlay {
    pub fn new(link: Arc<Link>) -> Overlay {
        // a new name every time: the old images may still be open on the other side
        let generation = std::time::SystemTime::UNIX_EPOCH.elapsed().map_or(1, |t| t.as_secs() as u32 & 0x3fff_ffff) << 1;
        Overlay { seq: link.get(64), link, size: (0, 0), generation, beat: Instant::now(), shown: None, fov: 70.0, frames: 0, failed: false, outside: None }
    }
    /// Once per frame, a few loads when nothing is new.
    pub fn update(&mut self, r: &mut Renderer) {
        let l = &self.link;
        if self.beat.elapsed() > Duration::from_millis(50) { l.at(1024).fetch_add(1, Relaxed); self.beat = Instant::now(); }
        let want = r.size();                                  // Minecraft makes its window this size, so its picture fits ours
        l.set(1044, want.0); l.set(1048, want.1);
        let size = (l.get(48), l.get(52));
        if size != self.size && size.0 > 0 && size.1 > 0 && !self.failed {
            self.generation += 1;
            l.set(4, 0);
            match r.share_layers(size, self.generation) {
                Ok(bytes) => {
                    l.set(8, size.0); l.set(12, size.1); for (i, b) in bytes.into_iter().enumerate() { l.set(16 + i * 8, b as u32); l.set(20 + i * 8, (b >> 32) as u32); }
                    println!("bridge: sharing {}x{} layers", size.0, size.1);
                    self.seq = l.get(64);
                    (self.shown, self.size) = (None, size);
                }
                Err(e) => { eprintln!("bridge: {e}"); self.failed = true; }
            }
        }
        let seq = l.at(64).load(Acquire);
        if self.failed || self.size == (0, 0) || seq == self.seq && self.shown.is_some() { return; }
        if seq != self.seq {
            self.frames += seq.wrapping_sub(self.seq);
            self.seq = seq;
            let slot = (seq as i32).rem_euclid(3) as usize;
            let p = 128 + slot * 64;
            self.fov = l.f32(p + 32);
            self.shown = Some(Shown { slot, camera: (l.get(p + 36) != 0).then(|| Camera { pos: l.vec(p), yaw: l.f32(p + 24), pitch: l.f32(p + 28), fov_y: l.f32(p + 32) }) });
            r.show_layers(self.shown);
            self.outside = self.shown.and_then(|s| s.camera).filter(|_| l.get(p + 36) & 2 != 0);
            if l.get(LIT) != 0 && l.get(p + 36) != 0 {
                let a = AIR + slot * 32;
                let c = |o: usize| l.get(o).to_le_bytes().map(|b| b as f32 / 255.0);
                let [r0, g0, b0, _] = c(a);
                let f: [f32; 5] = std::array::from_fn(|i| l.f32(a + 8 + i * 4));
                r.set_air(Some(Air { sky: [r0, g0, b0], fog: c(a + 4), near: [f[0], f[1]], far: [f[2], f[3]], sky_end: f[4], light: std::array::from_fn(|i| l.get(LIGHT + i * 4)) }));
            }
        } else { l.at(4).store(self.generation, Release); }
    }
}

/// The world thread when Minecraft plays: it applies what arrives, nothing else.
pub fn run(a: Args, x: Arc<Assets>, g: Arc<Shared>, link: Arc<Link>, stop: Arc<AtomicBool>) -> Res<()> {
    let Some(up) = game::uploader(&g, &stop) else { return Ok(()) };
    let (pool, mover) = game::pool(&a, &x, &g, up, &stop)?;
    let mut world = World::new(x.table.clone());
    let began = Instant::now();
    let (client, events) = loop {
        if stop.load(Relaxed) { return Ok(()); }
        match vc_net::connect(vc_net::Config { address: ADDRESS.into(), view_distance: 32, events_capacity: 4096, ..Default::default() }) {
            Ok(c) => break c,
            Err(e) if began.elapsed() > Duration::from_secs(30) => return Err(format!("no world from Minecraft: {e}").into()),
            Err(_) => std::thread::sleep(Duration::from_millis(300)),
        }
    };
    let mut waiting: HashSet<SectionPos> = HashSet::new();
    let (mut last, mut quiet, mut dead) = (0, Instant::now(), false);
    while !stop.load(Relaxed) {
        let mut urgent = false;
        let mut n = 0;
        let mut next = events.recv_timeout(Duration::from_millis(2)).ok();
        while let Some(e) = next {
            match e {
                WorldEvent::Login { ref dimension, .. } => {
                    g.dimension.store(if dimension.ends_with("the_nether") { 1 } else if dimension.ends_with("the_end") { 2 } else { 0 }, Relaxed);
                    for c in world.sections().map(|p| ChunkPos { x: p.x, z: p.z }).collect::<HashSet<_>>() { world.unload(c); }
                    waiting.clear();
                    world.set_biome_tinter(x.tinter(&client.biomes()));
                    world.apply(e);
                }
                WorldEvent::Disconnected(why) => { eprintln!("bridge: world feed ended: {why}"); dead = true; }
                WorldEvent::Chunk { .. } => { g.chunks.fetch_add(1, Relaxed); quiet = Instant::now(); world.apply(e); }
                WorldEvent::Block(..) | WorldEvent::Blocks(..) => { urgent = true; world.apply(e); }
                e => world.apply(e),
            }
            n += 1;
            next = if n < 256 { events.try_recv().ok() } else { None };
        }
        if dead { stop.store(true, Relaxed); break; }
        if let Some(t) = link.tick().filter(|t| t.world && t.number != last) {
            if last == 0 && !a.bench { g.set_look(t.yaw, t.pitch); }
            last = t.number;
            *g.pose.lock().unwrap() = Some(Pose { player: Player::new(t.eye[1]), eye: t.eye, at: Instant::now(), target: None });
            let [yaw, pitch] = g.look();
            pool.set_camera(t.eye[1], game::forward(yaw, pitch));
        }
        let gone = world.take_unloaded();
        if !gone.is_empty() {
            let up = g.uploader.get().unwrap();
            for c in &gone { pool.remove_chunk(*c); for y in -4..20 { up.remove(SectionPos { x: c.x, y, z: c.z }); } }
            waiting.retain(|p| !gone.contains(&ChunkPos { x: p.x, z: p.z }));
        }
        waiting.extend(world.take_dirty());
        waiting.retain(|p| {
            if !world.is_ready(*p) { return true; }
            if let Some(n) = world.neighborhood(*p) { pool.submit(n, urgent); }
            false
        });
        if !g.complete.load(Relaxed) && world.chunk_count() > 0 && quiet.elapsed() > Duration::from_secs(1) && pool.load() == (0, 0, 0) {
            println!("bridge: {} chunks from Minecraft, all on the card after {:.1} s, {} packets not understood", world.chunk_count(), began.elapsed().as_secs_f64() - 1.0, client.skipped());
            g.complete.store(true, Release);
        }
    }
    client.disconnect();
    let _ = mover.join();
    Ok(())
}

/// GLFW's number for a key, as Minecraft and its mods expect it.
fn glfw(k: KeyCode) -> Option<u32> {
    use KeyCode::*;
    const LETTERS: [KeyCode; 26] = [KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO, KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ];
    const DIGITS: [KeyCode; 10] = [Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9];
    const F: [KeyCode; 12] = [F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12];
    const PAD: [KeyCode; 10] = [Numpad0, Numpad1, Numpad2, Numpad3, Numpad4, Numpad5, Numpad6, Numpad7, Numpad8, Numpad9];
    let find = |t: &[KeyCode], base: u32| t.iter().position(|x| *x == k).map(|i| base + i as u32);
    find(&LETTERS, 65).or_else(|| find(&DIGITS, 48)).or_else(|| find(&F, 290)).or_else(|| find(&PAD, 320)).or_else(|| Some(match k {
        Space => 32, Quote => 39, Comma => 44, Minus => 45, Period => 46, Slash => 47, Semicolon => 59, Equal => 61, BracketLeft => 91, Backslash => 92, BracketRight => 93, Backquote => 96,
        Escape => 256, Enter => 257, Tab => 258, Backspace => 259, Insert => 260, Delete => 261, ArrowRight => 262, ArrowLeft => 263, ArrowDown => 264, ArrowUp => 265, PageUp => 266, PageDown => 267, Home => 268, End => 269,
        CapsLock => 280, ScrollLock => 281, NumLock => 282, PrintScreen => 283, Pause => 284,
        NumpadDecimal => 330, NumpadDivide => 331, NumpadMultiply => 332, NumpadSubtract => 333, NumpadAdd => 334, NumpadEnter => 335,
        ShiftLeft => 340, ControlLeft => 341, AltLeft => 342, SuperLeft => 343, ShiftRight => 344, ControlRight => 345, AltRight => 346, SuperRight => 347,
        _ => return None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn link() -> (Link, std::path::PathBuf) {
        let d = std::env::temp_dir().join(format!("svbridge_{}_{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(d.join("data")).unwrap();
        let mut b = vec![0u8; BYTES];
        b[..4].copy_from_slice(&MAGIC.to_le_bytes());
        std::fs::write(d.join("bridge.bin"), b).unwrap();
        let mut a = Args::parse(std::iter::empty()).unwrap();
        a.data = d.join("data");
        (Link::open(&a).unwrap(), d)
    }
    #[test]
    fn shared_memory_layout() {
        let (l, d) = link();
        l.key(KeyCode::KeyW, 1, 0);
        l.scroll(-1.0);
        l.look(90.0, -5.0);
        let b = std::fs::read(d.join("bridge.bin")).unwrap();
        let u = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        assert_eq!((u(1040), u(2048), u(2052), u(2056), u(2064), u(2068)), (2, 1, 87, 1, 5, (-1.0f32).to_bits()));
        assert_eq!((u(1028), u(1036)), (90f32.to_bits(), 1));
        assert!(l.tick().is_some_and(|t| !t.world));
        l.set(320, 3); // being written
        assert!(l.tick().is_none());
        for i in 0..300 { l.button(i, true, 0); }
        assert_eq!(l.get(1040), 302);
        let _ = std::fs::remove_dir_all(d);
    }
    #[test]
    fn keys() { assert_eq!([KeyCode::KeyA, KeyCode::Digit9, KeyCode::F3, KeyCode::ShiftRight, KeyCode::Escape].map(glfw), [Some(65), Some(57), Some(292), Some(344), Some(256)]); }
}

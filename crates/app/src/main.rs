//! SVCraft. M1/M2: a copy of a saved world from disk, fly or walk through it, `--bench` measures fps.
//! --world DIR (region files)  --data DIR  --pack FILE (repeat, lowest first)  --view N (chunks)  --at x,y,z  --look yaw,pitch
//! --bench [--seconds N]  --headless  --size WxH  --borderless  --vsync  --validate  --shot out.png  --threads N
//! --jar FILE (Minecraft's own jar, else client.jar in the data folder)  --shapes (with --bridge: chests, signs, beds in simple shapes of ours, for when a mod keeps Minecraft from drawing them)
//! --bridge: Minecraft with the bridge mod plays (its mods, HUD and menus are laid over our picture), F10 = numbers
//! Keys: WASD, space, shift, ctrl = sprint, F = fly/walk, C = zoom, F3 = numbers, F11 = fullscreen, Esc = free the mouse, clicks = break/place.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // no console window next to the game; output still goes where it is sent
mod bridge;
mod game;
mod raycast;
mod view;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use vc_render::{set_borderless, Options, Present, Renderer};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{DeviceEvent, DeviceId, ElementState, MouseButton, WindowEvent as WE};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{CursorGrabMode, Window, WindowId};

pub type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone)]
pub struct Args {
    pub world: PathBuf, pub data: PathBuf, pub packs: Vec<PathBuf>, pub view: i32,
    pub at: Option<[f64; 3]>, pub look: [f32; 2], pub bench: bool, pub seconds: f32,
    pub headless: bool, pub size: (u32, u32), pub borderless: bool, pub vsync: bool, pub validate: bool,
    pub shot: Option<PathBuf>, pub threads: usize, pub bridge: bool, pub jar: Option<PathBuf>, pub shapes: bool,
}
fn numbers<T: std::str::FromStr, const N: usize>(s: &str, sep: char) -> Option<[T; N]> {
    s.split(sep).map(|v| v.trim().parse().ok()).collect::<Option<Vec<T>>>()?.try_into().ok()
}
impl Args {
    fn parse(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
        // next to the program, else the source tree
        let near = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join("data"))).filter(|p| p.exists());
        let mut a = Args {
            world: PathBuf::new(), data: near.unwrap_or_else(|| PathBuf::from("data")), packs: vec![], view: 32, at: None, look: [0.0, 10.0], bench: false, seconds: 20.0,
            headless: false, size: (1280, 720), borderless: false, vsync: false, validate: false, shot: None, threads: 0, bridge: false, jar: None, shapes: false,
        };
        while let Some(k) = it.next() {
            let mut v = || it.next().ok_or(format!("{k} needs a value"));
            let bad = |s: &str| format!("{k}: cannot read {s:?}");
            match k.as_str() {
                "--world" => a.world = v()?.into(),
                "--data" => a.data = v()?.into(),
                "--pack" => a.packs.push(v()?.into()),
                "--view" => { let s = v()?; a.view = s.parse().ok().filter(|n| (2..=128).contains(n)).ok_or(bad(&s))? }
                "--threads" => { let s = v()?; a.threads = s.parse().map_err(|_| bad(&s))? }
                "--seconds" => { let s = v()?; a.seconds = s.parse().ok().filter(|n| *n > 0.0).ok_or(bad(&s))? }
                "--at" => { let s = v()?; a.at = Some(numbers(&s, ',').ok_or(bad(&s))?) }
                "--look" => { let s = v()?; a.look = numbers(&s, ',').ok_or(bad(&s))? }
                "--size" => { let s = v()?; let [w, h] = numbers(&s, 'x').ok_or(bad(&s))?; a.size = (w, h) }
                "--shot" => a.shot = Some(v()?.into()),
                "--bench" => a.bench = true,
                "--jar" => a.jar = Some(v()?.into()),
                "--shapes" => a.shapes = true,
                "--bridge" => a.bridge = true,
                "--headless" => a.headless = true,
                "--borderless" => a.borderless = true,
                "--vsync" => a.vsync = true,
                "--validate" => a.validate = true,
                _ => return Err(format!("unknown option {k}")),
            }
        }
        if a.world.as_os_str().is_empty() { a.world = a.data.join("world"); }
        Ok(a)
    }
    fn options(&self) -> Options {
        Options { validate: self.validate, present: if self.vsync { Present::Vsync } else { Present::Uncapped }, ..Default::default() }
    }
}

/// From the window to the render and game threads.
#[derive(Clone, Copy, Debug)]
pub enum Event { Resize(u32, u32), Focus(bool), Numbers }

struct App {
    args: Args,
    game: Arc<game::Shared>,
    assets: Arc<game::Assets>,
    stop: Arc<AtomicBool>,
    render: Option<JoinHandle<Res<()>>>,
    tx: Option<mpsc::Sender<Event>>,
    window: Option<Arc<Window>>,
    grabbed: bool,
    full: bool,
    failed: bool,
    link: Option<Arc<bridge::Link>>,
    mods: u32,
    held: Vec<KeyCode>,
    screen: bool,
    cursor: (f32, f32),
}
impl App {
    fn grab(&mut self, on: bool) {
        let Some(w) = &self.window else { return };
        if on {
            if w.set_cursor_grab(CursorGrabMode::Locked).or_else(|_| w.set_cursor_grab(CursorGrabMode::Confined)).is_err() { return; }
        } else {
            let _ = w.set_cursor_grab(CursorGrabMode::None);
            self.game.keys.release_all();
        }
        w.set_cursor_visible(!on);
        self.grabbed = on;
    }
    /// Input for Minecraft. True: handled here.
    fn forward(&mut self, e: &WE) -> bool {
        let l = self.link.clone().unwrap();
        match e {
            WE::Focused(false) => { for k in self.held.drain(..) { l.key(k, 0, 0); } for b in 0..3 { l.button(b, false, 0); } false }
            WE::Focused(true) => { if !self.screen { self.grab(true); } false }
            WE::ModifiersChanged(m) => {
                let s = m.state();
                self.mods = s.shift_key() as u32 | (s.control_key() as u32) << 1 | (s.alt_key() as u32) << 2 | (s.super_key() as u32) << 3;
                true
            }
            WE::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(k) = event.physical_key else { return true };
                let down = event.state == ElementState::Pressed;
                match k { KeyCode::F11 => return false, KeyCode::F10 => { if down && !event.repeat { self.send(Event::Numbers); } return true; } _ => {} }
                l.key(k, if !down { 0 } else if event.repeat { 2 } else { 1 }, self.mods);
                self.held.retain(|h| *h != k);
                if down { self.held.push(k); if self.mods & 0b1010 == 0 { if let Some(t) = &event.text { l.text(t, self.mods); } } }
                true
            }
            WE::MouseInput { state, button, .. } => {
                if !self.screen && !self.grabbed { self.grab(true); return true; }
                let b = match button { MouseButton::Left => 0, MouseButton::Right => 1, MouseButton::Middle => 2, MouseButton::Back => 3, MouseButton::Forward => 4, MouseButton::Other(_) => return true };
                l.button(b, *state == ElementState::Pressed, self.mods);
                true
            }
            WE::MouseWheel { delta, .. } => {
                l.scroll(match delta { winit::event::MouseScrollDelta::LineDelta(_, y) => *y, winit::event::MouseScrollDelta::PixelDelta(p) => p.y as f32 / 40.0 });
                true
            }
            WE::CursorMoved { position, .. } => {
                let s = self.window.as_ref().unwrap().inner_size();
                self.cursor = (position.x as f32 / s.width.max(1) as f32, position.y as f32 / s.height.max(1) as f32);
                if self.screen { l.cursor(self.cursor.0, self.cursor.1); }
                true
            }
            _ => false,
        }
    }
    /// Menus need a free mouse, playing a caught one.
    fn follow(&mut self) {
        let Some(t) = self.link.as_ref().and_then(|l| l.tick()) else { return };
        let screen = t.screen || !t.world;
        if screen != self.screen { self.screen = screen; self.grab(!screen && self.window.as_ref().is_some_and(|w| w.has_focus())); }
    }
    fn send(&self, e: Event) { if let Some(t) = &self.tx { let _ = t.send(e); } }
}
impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() { return; }
        let attr = Window::default_attributes().with_title("SVCraft").with_inner_size(PhysicalSize::new(self.args.size.0, self.args.size.1));
        let start = || -> Res<_> {
            let win = Arc::new(el.create_window(attr)?);
            if self.args.borderless { set_borderless(&win, true); }
            let r = Renderer::new(win.clone(), &self.assets.textures, self.args.options()).map_err(|e| e.to_string())?;
            Ok((win, r))
        };
        let (win, r) = match start() {
            Ok(v) => v,
            Err(e) => { eprintln!("cannot start: {e}"); self.failed = true; el.exit(); return; }
        };
        let (tx, rx) = mpsc::channel();
        let (args, game, stop, link) = (self.args.clone(), self.game.clone(), self.stop.clone(), self.link.clone());
        self.full = args.borderless;
        self.window = Some(win);
        self.tx = Some(tx);
        self.render = Some(std::thread::Builder::new().name("render".into()).spawn(move || view::run(r, rx, game, stop, args, link)).expect("render thread"));
    }
    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, e: DeviceEvent) {
        if let (true, DeviceEvent::MouseMotion { delta }) = (self.grabbed, e) { self.game.turn(delta.0 as f32, delta.1 as f32); }
    }
    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, e: WE) {
        if self.link.is_some() && self.forward(&e) { return; }
        match e {
            WE::CloseRequested => self.stop.store(true, Relaxed),
            WE::Resized(s) => self.send(Event::Resize(s.width, s.height)),
            WE::Focused(on) => { if !on { self.grab(false); } self.send(Event::Focus(on)); }
            WE::MouseInput { state: ElementState::Pressed, button, .. } if !self.args.bench => {
                if !self.grabbed { self.grab(true); } else if button == MouseButton::Left { self.game.click(true); } else if button == MouseButton::Right { self.game.click(false); }
            }
            WE::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(k) = event.physical_key else { return };
                let down = event.state == ElementState::Pressed;
                if down && !event.repeat {
                    match k {
                        KeyCode::Escape => self.grab(false),
                        KeyCode::F3 => self.send(Event::Numbers),
                        KeyCode::KeyF if self.grabbed => self.game.toggle_fly(),
                        KeyCode::F11 => { self.full = !self.full; set_borderless(self.window.as_ref().unwrap(), self.full); }
                        _ => {}
                    }
                }
                if self.grabbed || !down { self.game.keys.set(k, down); }
            }
            _ => {}
        }
    }
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if !self.args.bench { self.follow(); }
        if self.render.as_ref().is_some_and(|t| t.is_finished()) {
            match self.render.take().unwrap().join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => { eprintln!("render: {e}"); self.failed = true; }
                Err(_) => self.failed = true,
            }
            el.exit();
            return;
        }
        el.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(20)));
    }
}

fn start() -> Res<bool> {
    let args = Args::parse(std::env::args().skip(1))?;
    let assets = Arc::new(game::Assets::load(&args)?);
    let link = if args.bridge { Some(Arc::new(bridge::Link::open(&args)?)) } else { None };
    let stop = Arc::new(AtomicBool::new(false));
    let shared = Arc::new(game::Shared::new(args.look));
    let world = {
        let (a, g, s, x) = (args.clone(), shared.clone(), stop.clone(), assets.clone());
        let l = link.clone();
        std::thread::Builder::new().name("world".into()).spawn(move || {
            let s2 = s.clone();
            let r = match l { Some(l) => bridge::run(a, x, g, l, s), None => game::run(a, x, g, s) };
            if r.is_err() { s2.store(true, Relaxed); } // nothing to show without a world
            r
        })?
    };
    let ok = if args.headless {
        let r = Renderer::headless(args.size, &assets.textures, args.options()).map_err(|e| e.to_string())?;
        view::run(r, mpsc::channel().1, shared, stop.clone(), args, link)?;
        true
    } else {
        let mut app = App { args, game: shared, assets, stop: stop.clone(), render: None, tx: None, window: None, grabbed: false, full: false, failed: false, link, mods: 0, held: vec![], screen: false, cursor: (0.5, 0.5) };
        EventLoop::new()?.run_app(&mut app)?;
        stop.store(true, Relaxed);
        if let Some(t) = app.render.take() { let _ = t.join(); }
        !app.failed
    };
    stop.store(true, Relaxed);
    world.join().map_err(|_| "the world thread crashed")??;
    Ok(ok)
}
fn main() {
    match start() {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(e) => { eprintln!("SVCraft: {e}"); std::process::exit(1) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p(s: &str) -> Result<Args, String> { Args::parse(s.split_whitespace().map(String::from)) }
    #[test]
    fn options() {
        let a = p("--at 1,-2.5,3 --look 90,-5 --size 3440x1440 --bench --data d").unwrap();
        assert_eq!((a.at, a.look, a.size, a.bench, a.world), (Some([1.0, -2.5, 3.0]), [90.0, -5.0], (3440, 1440), true, PathBuf::from("d/world")));
        assert!(p("--view 1").is_err() && p("--at 1,2").is_err() && p("--what").is_err() && p("--size").is_err());
    }
}

//! The render thread: camera, on-screen numbers, benchmark.
use crate::{bridge::{Link, Overlay as Companion}, game::{Course, Shared}, Args, Event, Res};
use glam::DVec3;
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use vc_core::*;
use vc_render::{ease_fov, rgba, Overlay, Renderer};

const FOV: f32 = 70.0;

/// The same flight every time: a circle just above the ground, looking ahead and slowly from side to side.
fn bench_camera(c: &Course, t: f64) -> Camera {
    let a = t * 40.0 / c.radius; // 40 blocks a second
    let mut pos = c.mid + DVec3::new(a.cos() * c.radius, 0.0, a.sin() * c.radius);
    pos.y = c.at(a.to_degrees());
    let yaw = a.to_degrees() + 40.0 * (t * 0.5).sin();
    Camera { pos, yaw: (yaw as f32).rem_euclid(360.0), pitch: 12.0 + 8.0 * (t * 0.9).sin() as f32, fov_y: FOV }
}

fn quantile(sorted: &[f32], q: f32) -> f32 { sorted[((sorted.len() - 1) as f32 * q) as usize] }
/// Average fps of the slowest hundredth of the frames.
fn low(sorted: &[f32], share: usize) -> f32 { let n = (sorted.len() / share).max(1); 1000.0 * n as f32 / sorted[sorted.len() - n..].iter().sum::<f32>() }

pub fn run(mut r: Renderer, rx: mpsc::Receiver<Event>, g: Arc<Shared>, stop: Arc<AtomicBool>, a: Args, link: Option<Arc<Link>>) -> Res<()> {
    let _ = g.uploader.set(r.uploader());
    println!("card: {}", r.describe());
    let end = (a.view as f32 - 1.0) * 16.0;
    let (mut env, mut dim) = (Environment::of("minecraft:overworld", end), 0u8);
    let mut ov = Overlay::default();
    let (mut fov, mut numbers, mut last) = (FOV, link.is_none(), Instant::now());
    let (mut shown, mut frames, mut since) = (String::new(), 0u32, Instant::now());
    // benchmark: start time, frame times, sums of cpu, gpu and the parts
    let mut bench: Option<Instant> = None;
    let (mut times, mut cpu, mut gpu, mut drawn, mut quads) = (Vec::<f32>::with_capacity(1 << 20), 0f64, 0f64, 0u64, 0u64);
    let mut parts = [0f64; 10];
    let mut comp = link.clone().map(Companion::new);
    let mut comp_frames = 0;
    let mut shot_left = a.shot.is_some();
    while !stop.load(Relaxed) {
        for e in rx.try_iter() {
            match e {
                Event::Resize(w, h) => r.resize(w, h),
                Event::Focus(on) => r.set_fps_cap(if on || a.bench { None } else { Some(30.0) }),
                Event::Numbers => numbers = !numbers,
            }
        }
        if let Some(c) = &mut comp { c.update(&mut r); }
        let pose = *g.pose.lock().unwrap();
        let Some(pose) = pose else { std::thread::sleep(Duration::from_millis(1)); continue };
        let now = Instant::now();
        let dt = now - last;
        last = now;
        let ready = g.complete.load(Acquire);
        let mut ending = false;
        let cam = if a.bench {
            // with Minecraft next to us there is no flight: we stand where it stands and look around faster than it can draw
            let course = g.course.get().filter(|_| ready);
            if !(ready && (course.is_some() || comp.is_some())) { std::thread::sleep(Duration::from_millis(5)); continue }
            let t = bench.map_or(0.0, |b| b.elapsed().as_secs_f64()).min(a.seconds as f64); // so the last picture is always from the same place
            ending = t >= a.seconds as f64;
            if bench.is_some() { times.push(dt.as_secs_f32() * 1e3); }
            if bench.is_none() && frames > 200 { bench = Some(now); comp_frames = comp.as_ref().map_or(0, |c| c.frames); }
            match course {
                Some(c) => bench_camera(c, t),
                None => {
                    let (yaw, pitch) = (g.look()[0] + 60.0 * (t * 1.3).sin() as f32, 10.0 * (t * 0.9).sin() as f32);
                    link.as_ref().unwrap().look(yaw, pitch);
                    Camera { pos: pose.eye[0].lerp(pose.eye[1], (pose.at.elapsed().as_secs_f64() * 20.0).min(1.0)), yaw, pitch, fov_y: comp.as_ref().unwrap().fov }
                }
            }
        } else {
            fov = ease_fov(fov, comp.as_ref().map_or(if g.keys.zoom() { FOV / 4.0 } else { FOV }, |c| c.fov), dt.as_secs_f32(), 12.0);
            let [yaw, pitch] = g.look();
            if let Some(l) = &link { l.look(yaw, pitch); }
            comp.as_ref().and_then(|c| c.outside).unwrap_or(Camera { pos: pose.eye[0].lerp(pose.eye[1], (pose.at.elapsed().as_secs_f64() * 20.0).min(1.0)), yaw, pitch, fov_y: fov })
        };
        ov.clear();
        if !a.bench {
            if let Some(b) = pose.target {
                let lo = DVec3::new(b.x as f64, b.y as f64, b.z as f64);
                ov.world_box(lo - 0.002, lo + 1.002, 2.0, rgba(0, 0, 0, 140), false);
            }
            if numbers { ov.text(8.0, 8.0, 2.0, rgba(255, 255, 255, 255), &shown); }
        }
        // the picture is taken once everything is there; a benchmark takes it on its last frame
        let snap = shot_left && ready && (!a.bench || ending) && comp.as_ref().is_none_or(|c| c.frames > 200);
        if snap { r.screenshot(a.shot.as_ref().unwrap()); shot_left = false; }
        let d = g.dimension.load(Relaxed);
        if d != dim { dim = d; env = Environment::of(["minecraft:overworld", "minecraft:the_nether", "minecraft:the_end"][d.min(2) as usize], end); }
        let s = r.render(&cam, &env, &ov).map_err(|e| e.to_string())?;
        frames += 1;
        if a.bench && bench.is_some() {
            let t = r.times();
            cpu += s.cpu_ms as f64; gpu += s.gpu_ms as f64; drawn += s.sections_drawn as u64; quads += s.quads;
            for (p, v) in parts.iter_mut().zip([t.wait, t.acquire, t.record, t.submit, t.present].into_iter().chain(t.gpu)) { *p += v as f64; }
        }
        if ending {
            let n = times.len() as f64;
            let total: f64 = times.iter().map(|t| *t as f64).sum();
            times.sort_by(f32::total_cmp);
            println!("bench: {:.0} fps average over {:.1} s ({} frames), 1% low {:.0}, 0.1% low {:.0}, median {:.3} ms, longest {:.2} ms", n * 1000.0 / total, total / 1e3, times.len(), low(&times, 100), low(&times, 1000), quantile(&times, 0.5), quantile(&times, 1.0));
            println!("  cpu {:.3} ms, gpu {:.3} ms, {:.0} of {} sections, {:.2} M quads a frame, {:.0} MB on the card", cpu / n, gpu / n, drawn as f64 / n, s.sections_total, quads as f64 / n / 1e6, s.vram_mb);
            if let Some(c) = &comp { println!("  Minecraft drew {:.0} pictures a second next to it", (c.frames - comp_frames) as f64 * 1e3 / total); }
            let p = parts.map(|v| v / n);
            println!("  wait {:.3} acquire {:.3} record {:.3} submit {:.3} present {:.3} | gpu cull {:.3} draw {:.3} pyramid {:.3} cull {:.3} rest {:.3}", p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7], p[8], p[9]);
            break;
        }
        if snap && a.headless { break; }
        if since.elapsed() >= Duration::from_millis(250) && !a.bench {
            let p = pose.player.pos;
            shown.clear();
            let _ = write!(shown, "{:.0} fps  cpu {:.2} ms  gpu {:.2} ms\nsections {} / {}  quads {:.2} M  {:.0} MB\nchunks {}  meshed {}\n{:.1} {:.1} {:.1}  yaw {:.0} pitch {:.0}  {}",
                frames as f32 / since.elapsed().as_secs_f32(), s.cpu_ms, s.gpu_ms, s.sections_drawn, s.sections_total, s.quads as f64 / 1e6, s.vram_mb,
                g.chunks.load(Relaxed), g.meshed.load(Relaxed), p.x, p.y, p.z, cam.yaw, cam.pitch, if pose.player.flying { "flying" } else { "walking" });
            frames = 0;
            since = Instant::now();
        }
    }
    stop.store(true, Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lows() {
        let mut v = vec![1.0f32; 99];
        v.push(10.0);
        assert_eq!(low(&v, 100), 100.0);
        assert_eq!(quantile(&v, 0.5), 1.0);
    }
    #[test]
    fn bench_path_looks_ahead() {
        let c = Course { mid: DVec3::ZERO, radius: 100.0, height: vec![90.0; 360] };
        let (p, q) = (bench_camera(&c, 0.0), bench_camera(&c, 0.01));
        let f = crate::game::forward(p.yaw, 0.0).as_dvec3();
        assert!(((q.pos - p.pos) * DVec3::new(1.0, 0.0, 1.0)).normalize().dot(f) > 0.99);
    }
}

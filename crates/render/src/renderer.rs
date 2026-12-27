//! One frame: table updates, cull what was visible last time, draw it, depth pyramid, cull the rest against it, draw
//! that, sky, translucent sections back to front, overlay. See shaders/cull.wgsl for the culling.
use crate::companion::{Air, Companion, Shown};
use crate::gpu::{make_surface, Buffer, Ctx, Gpu, Image, Place, Res};
use crate::math::{hiz_size, view, NEAR};
use crate::overlay::{Overlay, WQuad};
use crate::pack::{Write, MAX_QUADS};
use crate::textures::Anim;
use crate::upload::{Batch, Msg, Shared, Uploader, Worker};
use ash::vk::{self, AccessFlags2 as A, PipelineStageFlags2 as S};
use bytemuck::{Pod, Zeroable};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{atomic::Ordering::Relaxed, mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use vc_core::{Camera, Environment, FrameStats, TextureSet};

const FRAMES: usize = 2;
const BINS: u32 = 4;
const REGIONS: u32 = 24;
const COUNTS: u64 = (64 + 512) * 4;
const MAX_WRITES: usize = 8192;
const TRANS: u64 = 24 * 4;
const QUERIES: u32 = 7;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Present { /// no limit: IMMEDIATE, else MAILBOX
    Uncapped, /// newest finished frame at each refresh, no tearing: MAILBOX, else IMMEDIATE
    Mailbox, Vsync }

#[derive(Clone, Debug)]
pub struct Options {
    pub present: Present,
    pub validate: bool,
    /// Size of the geometry buffer; made smaller if the card allows less.
    pub geometry_mb: u32,
    pub staging_mb: u32,
    pub max_sections: u32,
    pub occlusion: bool,
    /// Layers of 1024x1024 RGBA8 the CPU can write to (map, HUD).
    pub canvas_layers: u32,
}
impl Default for Options {
    fn default() -> Self { Options { present: Present::Uncapped, validate: false, geometry_mb: 2048, staging_mb: 64, max_sections: 1 << 17, occlusion: true, canvas_layers: 4 } }
}

/// Where the time of the last frame went, in milliseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct Times {
    /// waiting for the GPU to finish the frame before the last one, and for a swapchain image
    pub wait: f32, pub acquire: f32,
    pub record: f32, pub submit: f32, pub present: f32,
    /// GPU: update + first cull, first draw, pyramid, second cull + sort, second draw + sky + translucent + overlay
    pub gpu: [f32; 5],
    pub occluded: u32, pub overflow: u32, pub trans_sections: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Frame {
    view_proj: [f32; 16], planes: [[f32; 4]; 4], right: [f32; 4], up: [f32; 4], fwd: [f32; 4],
    cam_sec: [i32; 4], cam_frac: [f32; 4], sky: [f32; 4], fog: [f32; 4], screen: [f32; 4], hiz: [u32; 4], caps: [u32; 4],
    lights: [[f32; 4]; 8], misc: [u32; 4], near: [f32; 4], table: [u32; 256],
}

struct Per {
    pool: vk::CommandPool, cmd: vk::CommandBuffer, acquired: vk::Semaphore, queries: vk::QueryPool, set: vk::DescriptorSet,
    uniform: Buffer, writes: Buffer, quads: Buffer, wquads: Buffer, staging: Buffer, back: Buffer,
    /// timeline value of the last frame recorded here
    value: u64,
    submitted: bool,
}
struct Swap { raw: vk::SwapchainKHR, images: Vec<(vk::Image, vk::ImageView)>, done: Vec<vk::Semaphore>, own: Option<Image> }
struct Sized { depth: Image, hiz: Image, mips: Vec<vk::ImageView>, dims: (u32, u32, u32), sets: Vec<vk::DescriptorSet>, fresh: bool }
struct CanvasEdit { layer: u32, rect: [u32; 4], at: usize }

pub struct Renderer {
    gpu: Arc<Gpu>,
    opt: Options,
    surface: vk::SurfaceKHR,
    format: vk::SurfaceFormatKHR,
    mode: vk::PresentModeKHR,
    size: (u32, u32),
    swap: Option<Swap>,
    sized: Option<Sized>,
    stale: bool,
    per: Vec<Per>,
    n: u64,
    frames: vk::Semaphore,
    copies: vk::Semaphore,
    copied: u64,
    set_layouts: [vk::DescriptorSetLayout; 2],
    layout: vk::PipelineLayout,
    pools: [vk::DescriptorPool; 2],
    pipes: Pipes,
    geometry: Buffer, sections: Buffer, vis: Buffer, cmds: Buffer, counts: Buffer, tlist: Buffer, tcmds: Buffer, sorted: Buffer, jobs: Buffer, index: Buffer,
    tex: Image, canvas: Image, sampler: vk::Sampler,
    tile: u32,
    anims: Vec<Anim>,
    start: Instant,
    tick: u64,
    edits: Vec<CanvasEdit>,
    edit_data: Vec<u8>,
    anim_data: Vec<u8>,
    rx: mpsc::Receiver<Batch>,
    queued: VecDeque<Batch>,
    pending: Vec<Write>,
    stamp: Vec<(u64, u32)>,
    high: u32,
    caps: [u32; 4],
    wq: Vec<WQuad>,
    uploader: Uploader,
    worker: Option<JoinHandle<()>>,
    companion: Option<Companion>,
    shown: Option<Shown>, air: Option<Air>,
    shot: Option<PathBuf>,
    cap: Option<Duration>,
    last_start: Instant,
    vram: (Instant, f32),
    stats: FrameStats,
    times: Times,
    _window: Option<Arc<winit::window::Window>>,
}
unsafe impl Send for Renderer {}

struct Pipes { update: vk::Pipeline, cull: vk::Pipeline, hiz: vk::Pipeline, prefix: vk::Pipeline, scatter: vk::Pipeline, sort: vk::Pipeline,
    solid: vk::Pipeline, cutout: vk::Pipeline, model: vk::Pipeline, trans: vk::Pipeline, sky: vk::Pipeline, world: vk::Pipeline, world_through: vk::Pipeline, overlay: vk::Pipeline }
impl Pipes { fn all(&self) -> [vk::Pipeline; 14] { [self.update, self.cull, self.hiz, self.prefix, self.scatter, self.sort, self.solid, self.cutout, self.model, self.trans, self.sky, self.world, self.world_through, self.overlay] } }

macro_rules! spv { ($n:literal) => { include_bytes!(concat!(env!("OUT_DIR"), "/", $n, ".spv")) } }

fn ms(a: Instant, b: Instant) -> f32 { (b - a).as_secs_f32() * 1000.0 }

impl Renderer {
    /// Call on the thread that owns the window; the renderer may move to another thread afterwards.
    pub fn new(window: Arc<winit::window::Window>, tex: &TextureSet, opt: Options) -> Res<Renderer> {
        let d = window.display_handle().ctx("display")?.as_raw();
        let w = window.window_handle().ctx("window")?.as_raw();
        let s = window.inner_size();
        let (gpu, surface) = Gpu::new(Some(d), |e, i| make_surface(e, i, d, w), opt.validate)?;
        Self::build(gpu, surface, (s.width, s.height), tex, opt, Some(window))
    }
    /// Without a window: draws into an image, for tests and screenshots.
    pub fn headless(size: (u32, u32), tex: &TextureSet, opt: Options) -> Res<Renderer> {
        let (gpu, surface) = Gpu::new(None, |_, _| Ok(vk::SurfaceKHR::null()), opt.validate)?;
        Self::build(gpu, surface, size, tex, opt, None)
    }

    fn build(gpu: Gpu, surface: vk::SurfaceKHR, size: (u32, u32), tex: &TextureSet, opt: Options, window: Option<Arc<winit::window::Window>>) -> Res<Renderer> {
        use vk::BufferUsageFlags as U;
        let gpu = Arc::new(gpu);
        let d = &gpu.dev;
        let (mut format, mut mode) = (vk::SurfaceFormatKHR { format: vk::Format::B8G8R8A8_UNORM, color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR }, vk::PresentModeKHR::FIFO);
        if surface != vk::SurfaceKHR::null() {
            let f = unsafe { gpu.surface_fn.get_physical_device_surface_formats(gpu.phys, surface) }.ctx("surface formats")?;
            format = *f.iter().find(|f| matches!(f.format, vk::Format::B8G8R8A8_UNORM | vk::Format::R8G8B8A8_UNORM) && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR)
                .ok_or(format!("no 8-bit surface format: {f:?}"))?;
            let m = unsafe { gpu.surface_fn.get_physical_device_surface_present_modes(gpu.phys, surface) }.ctx("present modes")?;
            use vk::PresentModeKHR as P;
            let want: &[P] = match opt.present { Present::Uncapped => &[P::IMMEDIATE, P::MAILBOX], Present::Mailbox => &[P::MAILBOX, P::IMMEDIATE], Present::Vsync => &[] };
            mode = want.iter().copied().find(|p| m.contains(p)).unwrap_or(P::FIFO);
        }

        let units = ((opt.geometry_mb as u64) << 20).min(gpu.limits.max_storage_buffer_range as u64) / 16;
        // Vertex numbers are signed 32 bit in indirect draws: 2^29 units (8 GB) is the end, far above the range limit.
        let mut units = units.clamp(1 << 16, 1 << 28);
        let geometry = loop {
            match gpu.buffer(units * 16, U::STORAGE_BUFFER | U::TRANSFER_DST, Place::Device, true) {
                Ok(b) => break b,
                Err(e) if units < 1 << 23 => return Err(e),
                Err(_) => units /= 2,
            }
        };
        // Without a GPU-side draw count (only seen on macOS) every slot of a region is walked, so keep them short.
        let caps = if gpu.draw_count { [65536, 32768, 1 << 20, 16384] } else { [4096, 2048, 1 << 18, 2048] };
        let st = U::STORAGE_BUFFER;
        let max = opt.max_sections as u64;
        let dev = |size: u64, u: U| gpu.buffer(size, u, Place::Device, false);
        let sections = dev(max * 64, st | U::TRANSFER_DST)?;
        let vis = dev(max * 4, st | U::TRANSFER_DST)?;
        let cmds = dev(REGIONS as u64 * caps[0] as u64 * 20, st | U::INDIRECT_BUFFER | U::TRANSFER_DST)?;
        let counts = dev(COUNTS, st | U::INDIRECT_BUFFER | U::TRANSFER_DST | U::TRANSFER_SRC)?;
        let tlist = dev(caps[1] as u64 * 8, st)?;
        let tcmds = dev(caps[1] as u64 * 20, st | U::INDIRECT_BUFFER | U::TRANSFER_DST)?;
        let sorted = dev(caps[2] as u64 * 4, st)?;
        let jobs = dev(caps[3] as u64 * 16, st)?;
        let index = dev(MAX_QUADS as u64 * 24, U::INDEX_BUFFER | U::TRANSFER_DST)?;

        let layers = (tex.mips[0].len().min(tex.names.len().max(1) * 4 * 65536) > 0).then_some(tex.names.len()).unwrap_or(0) as u32;
        let tile = if layers == 0 { 16 } else { ((tex.mips[0].len() / layers as usize / 4) as f64).sqrt() as u32 };
        if tile < 16 || !tile.is_power_of_two() { return Err(format!("textures must be square with a power of two side from 16 up, got {tile}")); }
        if layers > gpu.limits.max_image_array_layers { return Err(format!("{layers} textures, the card allows {}", gpu.limits.max_image_array_layers)); }
        let iu = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST;
        let timg = gpu.image(vk::Format::R8G8B8A8_UNORM, tile, tile, 5, Some(layers.max(1)), iu)?;
        let canvas = gpu.image(vk::Format::R8G8B8A8_UNORM, 1024, 1024, 1, Some(opt.canvas_layers.max(1)), iu)?;

        unsafe {
            let sampler = d.create_sampler(&vk::SamplerCreateInfo::default().mag_filter(vk::Filter::NEAREST).min_filter(vk::Filter::NEAREST).mipmap_mode(vk::SamplerMipmapMode::LINEAR)
                .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE).address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE).max_lod(vk::LOD_CLAMP_NONE), None).ctx("sampler")?;
            use vk::DescriptorType as T;
            let kind = |i: u32| match i { 0 => T::UNIFORM_BUFFER, 11 | 14 | 15 => T::SAMPLED_IMAGE, 12 => T::SAMPLER, _ => T::STORAGE_BUFFER };
            let b: Vec<_> = (0..17).map(|i| vk::DescriptorSetLayoutBinding::default().binding(i).descriptor_count(1).descriptor_type(kind(i))
                .stage_flags(vk::ShaderStageFlags::COMPUTE | vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)).collect();
            let l0 = d.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&b), None).ctx("set layout")?;
            let b: Vec<_> = (0..5).map(|i| vk::DescriptorSetLayoutBinding::default().binding(i).descriptor_count(1)
                .descriptor_type(if i == 0 { T::SAMPLED_IMAGE } else { T::STORAGE_IMAGE }).stage_flags(vk::ShaderStageFlags::COMPUTE)).collect();
            let l1 = d.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&b), None).ctx("set layout")?;
            let set_layouts = [l0, l1];
            let pc = [vk::PushConstantRange { stage_flags: vk::ShaderStageFlags::COMPUTE, offset: 0, size: 16 }];
            let layout = d.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts).push_constant_ranges(&pc), None).ctx("pipeline layout")?;
            let ps = |t, n| vk::DescriptorPoolSize { ty: t, descriptor_count: n };
            let f = FRAMES as u32;
            let p0 = [ps(T::UNIFORM_BUFFER, f), ps(T::STORAGE_BUFFER, 12 * f), ps(T::SAMPLED_IMAGE, 3 * f), ps(T::SAMPLER, f)];
            let p1 = [ps(T::SAMPLED_IMAGE, 4), ps(T::STORAGE_IMAGE, 16)];
            let pools = [
                d.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(f).pool_sizes(&p0), None).ctx("descriptor pool")?,
                d.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(4).pool_sizes(&p1), None).ctx("descriptor pool")?,
            ];
            let pipes = pipelines(d, layout, format.format)?;
            let frames = gpu.timeline()?;
            let copies = gpu.timeline()?;

            let mut per = vec![];
            for _ in 0..FRAMES {
                let pool = d.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(gpu.gfx.family), None).ctx("pool")?;
                let cmd = d.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1)).ctx("command buffer")?[0];
                let set = d.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(pools[0]).set_layouts(&set_layouts[..1])).ctx("set")?[0];
                let p = Per {
                    pool, cmd, set,
                    acquired: d.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).ctx("semaphore")?,
                    queries: d.create_query_pool(&vk::QueryPoolCreateInfo::default().query_type(vk::QueryType::TIMESTAMP).query_count(QUERIES), None).ctx("queries")?,
                    uniform: gpu.buffer(size_of::<Frame>() as u64, U::UNIFORM_BUFFER, Place::Upload, false)?,
                    writes: gpu.buffer((MAX_WRITES * size_of::<Write>()) as u64, st, Place::Upload, false)?,
                    quads: gpu.buffer(4096 * 80, st, Place::Upload, false)?,
                    wquads: gpu.buffer(1024 * 64, st, Place::Upload, false)?,
                    staging: gpu.buffer(1 << 20, U::TRANSFER_SRC, Place::Staging, false)?,
                    back: gpu.buffer(256, U::TRANSFER_DST, Place::Readback, false)?,
                    value: 0, submitted: false,
                };
                let bufs = [(0, &p.uniform), (1, &geometry), (2, &sections), (3, &vis), (4, &cmds), (5, &counts), (6, &tlist), (7, &tcmds), (8, &sorted), (9, &p.writes), (10, &jobs), (13, &p.quads), (16, &p.wquads)];
                for (i, b) in bufs { bind_buffer(d, set, i, kind(i), b); }
                bind_image(d, set, 11, T::SAMPLED_IMAGE, timg.view, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
                bind_image(d, set, 15, T::SAMPLED_IMAGE, canvas.view, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
                let s = [vk::DescriptorImageInfo::default().sampler(sampler)];
                d.update_descriptor_sets(&[vk::WriteDescriptorSet::default().dst_set(set).dst_binding(12).descriptor_type(T::SAMPLER).image_info(&s)], &[]);
                per.push(p);
            }

            first_fill(&gpu, &per[0], &index, &sections, &vis, &timg, &canvas, tex, tile, layers, opt.canvas_layers.max(1))?;

            let shared = Arc::new(Shared::default());
            let (tx, mrx) = mpsc::channel();
            let (btx, rx) = mpsc::channel();
            let staging = gpu.buffer((opt.staging_mb.max(4) as u64) << 20, U::TRANSFER_SRC, Place::Staging, false)?;
            let w = Worker::new(gpu.clone(), geometry.raw, units as u32, staging, copies, frames, btx, shared.clone(), opt.max_sections)?;
            let worker = std::thread::Builder::new().name("upload".into()).spawn(move || w.run(mrx)).ctx("upload thread")?;
            let anims = tex.animated.iter().filter(|a| (a.layer as u32) < layers).filter_map(|a| Anim::new(a, tile as usize)).collect();
            let now = Instant::now();
            Ok(Renderer {
                stamp: vec![(0, 0); opt.max_sections as usize],
                gpu: gpu.clone(), opt, surface, format, mode, size, swap: None, sized: None, stale: true, per, n: 0, frames, copies, copied: 0, set_layouts, layout, pools, pipes,
                geometry, sections, vis, cmds, counts, tlist, tcmds, sorted, jobs, index, tex: timg, canvas, sampler, tile, anims, start: now, tick: u64::MAX,
                edits: vec![], edit_data: vec![], anim_data: vec![], rx, queued: VecDeque::new(), pending: vec![], high: 0, caps, wq: vec![],
                uploader: Uploader { tx, shared }, worker: Some(worker), companion: None, shown: None, air: None, shot: None, cap: None, last_start: now, vram: (now, 0.0), stats: FrameStats::default(), times: Times::default(), _window: window,
            })
        }
    }

    /// Makes the images another program draws its layers into; it finds them by the generation's name. Returns the size in bytes of a layer and of a distance image.
    pub fn share_layers(&mut self, size: (u32, u32), generation: u32) -> Res<[u64; 2]> {
        self.idle()?;
        if let Some(c) = self.companion.take() { unsafe { c.free(&self.gpu.dev) }; }
        self.shown = None;
        let c = Companion::new(&self.gpu, self.set_layouts[0], self.format.format, size, generation)?;
        let bytes = c.bytes;
        self.companion = Some(c);
        Ok(bytes)
    }
    /// Which finished layers to lay over the next frames; None = none.
    pub fn show_layers(&mut self, s: Option<Shown>) { self.shown = s; }
    /// Instead of the environment's own sky, fog and light.
    pub fn set_air(&mut self, a: Option<Air>) { self.air = a; }
    pub fn uploader(&self) -> Uploader { self.uploader.clone() }
    /// Card, copy queue, present mode and the features in use, for the debug screen.
    pub fn describe(&self) -> String {
        let q = if Arc::ptr_eq(&self.gpu.gfx.raw, &self.gpu.transfer.raw) { "copies share the graphics queue" } else if self.gpu.gfx.family == self.gpu.transfer.family { "copies on a second graphics queue" } else { "copies on the transfer queue" };
        format!("{} | {q} | {:?} | draw count {} | geometry {} MB | validation {}", self.gpu.name, self.mode, if self.gpu.draw_count { "on GPU" } else { "emulated" }, self.geometry.size >> 20, if self.gpu.validating { "on" } else { "off" })
    }
    pub fn times(&self) -> Times { self.times }
    /// Bytes of geometry in use.
    pub fn geometry_used(&self) -> u64 { self.uploader.shared.geometry_used.load(Relaxed) }
    /// Tell the renderer the new size in pixels; 0 = minimised (frames are skipped).
    pub fn size(&self) -> (u32, u32) { self.size }
    pub fn resize(&mut self, w: u32, h: u32) { if (w, h) != self.size { self.size = (w, h); self.stale = true; } }
    /// The next frame is also written to this PNG file (that frame waits for the GPU).
    pub fn screenshot(&mut self, path: &Path) { self.shot = Some(path.to_owned()); }
    /// For example 30 while the window has no focus; None = no limit.
    pub fn set_fps_cap(&mut self, fps: Option<f32>) { self.cap = fps.filter(|f| *f > 0.0).map(|f| Duration::from_secs_f32(1.0 / f)); }
    pub fn set_occlusion(&mut self, on: bool) { self.opt.occlusion = on; }
    /// RGBA8 pixels into a part of a canvas layer (1024x1024), shown from the next frame on.
    pub fn update_canvas(&mut self, layer: u32, x: u32, y: u32, w: u32, h: u32, rgba: &[u8]) {
        assert!(layer < self.opt.canvas_layers && x + w <= 1024 && y + h <= 1024 && rgba.len() == (w * h * 4) as usize, "canvas update out of range");
        if w * h == 0 { return; }
        self.edits.push(CanvasEdit { layer, rect: [x, y, w, h], at: self.edit_data.len() });
        self.edit_data.extend_from_slice(rgba);
    }

    fn drain_uploads(&mut self) {
        self.queued.extend(self.rx.try_iter());
        self.pending.clear();
        if self.queued.is_empty() { return; }
        let done = self.gpu.reached(self.copies);
        while self.queued.front().is_some_and(|b| b.ready_at <= done && self.pending.len() + b.writes.len() <= MAX_WRITES) {
            let b = self.queued.pop_front().unwrap();
            for w in b.writes {
                // the same slot twice in one frame: the later write wins (but stays marked as a new owner)
                let s = &mut self.stamp[w.slot as usize];
                if s.0 == self.n {
                    let old = &mut self.pending[s.1 as usize];
                    let keep = old.rec.flags & crate::pack::NEW_OWNER;
                    *old = w;
                    old.rec.flags |= keep;
                } else {
                    *s = (self.n, self.pending.len() as u32);
                    self.pending.push(w);
                }
            }
            self.high = self.high.max(b.high);
            self.copied = self.copied.max(b.ready_at);
            let _ = self.uploader.tx.send(Msg::Used { frame: self.n, retire: b.retire, slots: b.slots });
        }
    }

    pub fn render(&mut self, cam: &Camera, env: &Environment, overlay: &Overlay) -> Res<FrameStats> {
        if let Some(gap) = self.cap {
            let next = self.last_start + gap;
            let now = Instant::now();
            if next > now { std::thread::sleep(next - now); }
        }
        self.last_start = Instant::now();
        if self.size.0 == 0 || self.size.1 == 0 {
            std::thread::sleep(Duration::from_millis(10));
            return Ok(self.stats);
        }
        if self.stale { self.rebuild()?; }
        if self.swap.is_none() { return Ok(self.stats); }
        let gpu = self.gpu.clone();
        let d = &gpu.dev;
        let t0 = Instant::now();
        let slot = (self.n + 1) as usize % FRAMES;
        gpu.wait(self.frames, self.per[slot].value)?;
        if self.per[slot].submitted { self.read_back(slot); }
        let t1 = Instant::now();
        let mut image = 0;
        if self.surface != vk::SurfaceKHR::null() {
            match unsafe { gpu.swap_fn.acquire_next_image(self.swap.as_ref().unwrap().raw, 5_000_000_000, self.per[slot].acquired, vk::Fence::null()) } {
                Ok((i, _)) => image = i as usize,
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => { self.stale = true; return Ok(self.stats); }
                Err(e) => return Err(format!("acquire: {e:?}")),
            }
        }
        let t2 = Instant::now();
        self.n += 1;
        self.drain_uploads();
        let shot = self.shot.take();
        let shot_buf = if shot.is_some() { Some(gpu.buffer(self.size.0 as u64 * self.size.1 as u64 * 4, vk::BufferUsageFlags::TRANSFER_DST, Place::Readback, false)?) } else { None };
        self.record(slot, image, cam, env, overlay, shot_buf.as_ref())?;
        let t3 = Instant::now();

        let per = &mut self.per[slot];
        let swap = self.swap.as_ref().unwrap();
        let windowed = self.surface != vk::SurfaceKHR::null();
        let si = |s, v, m| vk::SemaphoreSubmitInfo::default().semaphore(s).value(v).stage_mask(m);
        let mut waits = vec![si(self.copies, self.copied, S::VERTEX_SHADER | S::COMPUTE_SHADER)];
        let mut sigs = vec![si(self.frames, self.n, S::ALL_COMMANDS)];
        if windowed {
            waits.push(si(per.acquired, 0, S::COLOR_ATTACHMENT_OUTPUT));
            sigs.push(si(swap.done[image], 0, S::ALL_COMMANDS));
        }
        let cb = [vk::CommandBufferSubmitInfo::default().command_buffer(per.cmd)];
        let sub = [vk::SubmitInfo2::default().wait_semaphore_infos(&waits).signal_semaphore_infos(&sigs).command_buffer_infos(&cb)];
        per.value = self.n;
        per.submitted = true;
        let q = gpu.gfx.raw.lock().unwrap();
        unsafe { d.queue_submit2(*q, &sub, vk::Fence::null()) }.ctx("submit")?;
        let t4 = Instant::now();
        if windowed {
            let (w, s, i) = ([swap.done[image]], [swap.raw], [image as u32]);
            match unsafe { gpu.swap_fn.queue_present(*q, &vk::PresentInfoKHR::default().wait_semaphores(&w).swapchains(&s).image_indices(&i)) } {
                Ok(_) => {}
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => self.stale = true,
                Err(e) => return Err(format!("present: {e:?}")),
            }
        }
        drop(q);
        let t5 = Instant::now();
        if let (Some(path), Some(b)) = (shot, shot_buf) {
            gpu.wait(self.frames, self.n)?;
            let r = self.save(&path, &b);
            unsafe { gpu.drop_buffer(&b) };
            r?;
        }
        if t0 - self.vram.0 > Duration::from_millis(500) || self.vram.1 == 0.0 { self.vram = (t0, gpu.vram_mb()); }
        self.times = Times { wait: ms(t0, t1), acquire: ms(t1, t2), record: ms(t2, t3), submit: ms(t3, t4), present: ms(t4, t5), ..self.times };
        self.stats.cpu_ms = ms(t2, t5);
        self.stats.vram_mb = self.vram.1;
        Ok(self.stats)
    }

    fn read_back(&mut self, slot: usize) {
        let p = &self.per[slot];
        let mut t = [0u64; QUERIES as usize];
        unsafe {
            if self.gpu.dev.get_query_pool_results(p.queries, 0, &mut t, vk::QueryResultFlags::TYPE_64).is_ok() {
                let d = |a: usize, b: usize| t[b].saturating_sub(t[a]) as f32 * self.gpu.limits.timestamp_period * 1e-6;
                self.times.gpu = [d(0, 1), d(1, 2), d(2, 3), d(3, 4), d(4, 5)];
                self.stats.gpu_ms = d(0, 6);
            }
            let c = &*(p.back.ptr as *const [u32; 16]);
            self.stats.sections_drawn = c[4];
            self.stats.quads = c[5] as u64;
            self.stats.sections_total = c[6];
            self.times.occluded = c[7];
            self.times.overflow = c[3];
            self.times.trans_sections = c[0];
        }
    }

    fn save(&self, path: &Path, b: &Buffer) -> Res<()> {
        let mut px = unsafe { std::slice::from_raw_parts(b.ptr, (self.size.0 * self.size.1 * 4) as usize) }.to_vec();
        let swap = self.format.format == vk::Format::B8G8R8A8_UNORM;
        for p in px.chunks_exact_mut(4) { if swap { p.swap(0, 2); } p[3] = 255; }
        let mut e = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(path).ctx("screenshot file")?), self.size.0, self.size.1);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        e.write_header().ctx("png")?.write_image_data(&px).ctx("png")
    }

    fn idle(&self) -> Res<()> {
        self.gpu.wait(self.frames, self.n)?;
        let q = self.gpu.gfx.raw.lock().unwrap();
        unsafe { self.gpu.dev.queue_wait_idle(*q) }.ctx("wait idle") // presents are not covered by the timeline
    }

    unsafe fn drop_sized(&mut self, keep_swap: bool) -> vk::SwapchainKHR {
        let (g, d) = (&self.gpu, &self.gpu.dev);
        if let Some(s) = self.sized.take() {
            for v in s.mips { d.destroy_image_view(v, None); }
            g.drop_image(&s.depth);
            g.drop_image(&s.hiz);
        }
        let Some(s) = self.swap.take() else { return vk::SwapchainKHR::null() };
        for x in s.done { d.destroy_semaphore(x, None); }
        if let Some(i) = s.own { g.drop_image(&i); return vk::SwapchainKHR::null(); }
        for i in s.images { d.destroy_image_view(i.1, None); }
        if !keep_swap { g.swap_fn.destroy_swapchain(s.raw, None); return vk::SwapchainKHR::null(); }
        s.raw
    }

    fn rebuild(&mut self) -> Res<()> {
        self.idle()?;
        let gpu = self.gpu.clone();
        let d = &gpu.dev;
        unsafe {
            let old = self.drop_sized(true);
            let fmt = self.format.format;
            let cu = vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC;
            if self.surface == vk::SurfaceKHR::null() {
                let i = gpu.image(fmt, self.size.0, self.size.1, 1, None, cu)?;
                self.swap = Some(Swap { raw: vk::SwapchainKHR::null(), images: vec![(i.raw, i.view)], done: vec![], own: Some(i) });
            } else {
                let c = gpu.surface_fn.get_physical_device_surface_capabilities(gpu.phys, self.surface).ctx("surface")?;
                let e = if c.current_extent.width != u32::MAX { c.current_extent } else {
                    vk::Extent2D { width: self.size.0.clamp(c.min_image_extent.width, c.max_image_extent.width), height: self.size.1.clamp(c.min_image_extent.height, c.max_image_extent.height) }
                };
                if e.width == 0 || e.height == 0 {
                    // minimised, but nobody has told us yet: try again next frame
                    if old != vk::SwapchainKHR::null() { gpu.swap_fn.destroy_swapchain(old, None); }
                    std::thread::sleep(Duration::from_millis(10));
                    return Ok(());
                }
                self.size = (e.width, e.height);
                let n = (c.min_image_count + 1).max(3).min(if c.max_image_count == 0 { u32::MAX } else { c.max_image_count });
                let ci = vk::SwapchainCreateInfoKHR::default().surface(self.surface).min_image_count(n).image_format(fmt).image_color_space(self.format.color_space).image_extent(e).image_array_layers(1)
                    .image_usage(cu).pre_transform(c.current_transform).composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE).present_mode(self.mode).clipped(true).old_swapchain(old);
                let raw = gpu.swap_fn.create_swapchain(&ci, None);
                if old != vk::SwapchainKHR::null() { gpu.swap_fn.destroy_swapchain(old, None); }
                let raw = raw.ctx("swapchain")?;
                let mut images = vec![];
                let mut done = vec![];
                for i in gpu.swap_fn.get_swapchain_images(raw).ctx("swapchain images")? {
                    images.push((i, gpu.view(i, fmt, 0, 1, None)?));
                    done.push(d.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).ctx("semaphore")?);
                }
                self.swap = Some(Swap { raw, images, done, own: None });
            }

            use vk::{DescriptorType as T, ImageLayout as L, ImageUsageFlags as U};
            let (w, h) = self.size;
            let depth = gpu.image(vk::Format::D32_SFLOAT, w, h, 1, None, U::DEPTH_STENCIL_ATTACHMENT | U::SAMPLED)?;
            let dims = hiz_size(w, h);
            let hiz = gpu.image(vk::Format::R32_SFLOAT, dims.0, dims.1, dims.2, None, U::STORAGE | U::SAMPLED)?;
            let mips: Vec<_> = (0..dims.2).map(|i| gpu.view(hiz.raw, hiz.format, i, 1, None)).collect::<Res<_>>()?;
            d.reset_descriptor_pool(self.pools[1], vk::DescriptorPoolResetFlags::empty()).ctx("descriptors")?;
            let groups = dims.2.div_ceil(4);
            let ls = vec![self.set_layouts[1]; groups as usize];
            let sets = d.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(self.pools[1]).set_layouts(&ls)).ctx("sets")?;
            for (g, &set) in sets.iter().enumerate() {
                if g == 0 { bind_image(d, set, 0, T::SAMPLED_IMAGE, depth.view, L::DEPTH_READ_ONLY_OPTIMAL); } else { bind_image(d, set, 0, T::SAMPLED_IMAGE, mips[g * 4 - 1], L::GENERAL); }
                for i in 0..4 { bind_image(d, set, 1 + i as u32, T::STORAGE_IMAGE, mips[(g * 4 + i).min(mips.len() - 1)], L::GENERAL); }
            }
            for p in &self.per { bind_image(d, p.set, 14, T::SAMPLED_IMAGE, hiz.view, L::GENERAL); }
            self.sized = Some(Sized { depth, hiz, mips, dims, sets, fresh: true });
        }
        self.stale = false;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn record(&mut self, slot: usize, image: usize, cam: &Camera, env: &Environment, ov: &Overlay, shot: Option<&Buffer>) -> Res<()> {
        let gpu = self.gpu.clone();
        let d = &gpu.dev;
        let (w, h) = self.size;
        let v = view(cam, w, h);
        let sized = self.sized.as_mut().unwrap();
        let v4 = |v: glam::Vec3, w: f32| [v.x, v.y, v.z, w];
        let c4 = |c: [f32; 3], w: f32| [c[0], c[1], c[2], w];

        // nearest 8 lights
        let mut lights = [[0.0; 4]; 8];
        let mut l: Vec<_> = ov.lights.iter().map(|(p, lv)| (*p - cam.pos, *lv)).collect();
        l.sort_by(|a, b| a.0.length_squared().total_cmp(&b.0.length_squared()));
        l.truncate(8);
        for (o, (p, lv)) in lights.iter_mut().zip(&l) { *o = v4(p.as_vec3(), *lv); }

        let fog_end = env.fog_end.min(1e9);
        let mut f = Frame {
            view_proj: v.view_proj.to_cols_array(), planes: v.planes.map(|p| p.to_array()),
            right: v4(v.right * v.tan[0], env.fog_start.min(1e9)), up: v4(v.up * v.tan[1], fog_end), fwd: v4(v.fwd, NEAR),
            cam_sec: [v.cam_sec[0], v.cam_sec[1], v.cam_sec[2], self.high as i32], cam_frac: v4(v.cam_frac, env.gamma),
            sky: c4(env.sky, env.sky_light), fog: c4(env.fog, env.ambient), screen: [w as f32, h as f32, 1.0 / w as f32, 1.0 / h as f32],
            hiz: [sized.dims.0, sized.dims.1, sized.dims.2, self.opt.occlusion as u32], caps: self.caps, lights, misc: [l.len() as u32, env.flat_shade as u32, 0, 0], near: [0.0; 4], table: [0; 256],
        };
        if let Some(a) = &self.air {
            (f.right[3], f.up[3]) = (a.far[0].min(1e9), a.far[1].min(1e9));
            f.sky = c4(a.sky, 1.0);
            f.fog = c4([a.fog[0], a.fog[1], a.fog[2]], 0.0);
            f.near = [a.near[0].min(1e9), a.near[1].min(1e9), a.sky_end.min(1e9), a.fog[3]];
            f.table = a.light;
            f.misc[2] = 1;
        }
        let depth_tested = ov.world_quads(cam.pos, &mut self.wq);

        // moving pictures, 20 steps a second
        let tick = (self.start.elapsed().as_secs_f64() * 20.0) as u64;
        self.anim_data.clear();
        let mut frames = vec![];
        if tick != self.tick {
            self.tick = tick;
            for a in &mut self.anims { let at = self.anim_data.len(); if let Some(l) = a.step(tick, &mut self.anim_data) { frames.push((l as u32, at)); debug_assert_eq!(self.anim_data.len() - at, a.bytes()); } }
        }

        unsafe {
            let p = &mut self.per[slot];
            use vk::BufferUsageFlags as U;
            grow(&gpu, p.set, 13, &mut p.quads, size_of_val(&ov.quads[..]) as u64, U::STORAGE_BUFFER, Place::Upload)?;
            grow(&gpu, p.set, 16, &mut p.wquads, size_of_val(&self.wq[..]) as u64, U::STORAGE_BUFFER, Place::Upload)?;
            grow(&gpu, p.set, u32::MAX, &mut p.staging, (self.anim_data.len() + self.edit_data.len()) as u64, U::TRANSFER_SRC, Place::Staging)?;
            p.uniform.write(0, &[f]);
            p.writes.write(0, &self.pending);
            p.quads.write(0, &ov.quads);
            p.wquads.write(0, &self.wq);
            p.staging.write(0, &self.anim_data);
            p.staging.write(self.anim_data.len() as u64, &self.edit_data);

            let p = &self.per[slot];
            let c = p.cmd;
            d.reset_command_pool(p.pool, vk::CommandPoolResetFlags::empty()).ctx("reset")?;
            d.begin_command_buffer(c, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)).ctx("begin")?;
            d.cmd_reset_query_pool(c, p.queries, 0, QUERIES);
            let stamp = |i: u32| d.cmd_write_timestamp2(c, S::ALL_COMMANDS, p.queries, i);
            stamp(0);
            let (cs, gs) = (vk::PipelineBindPoint::COMPUTE, vk::PipelineBindPoint::GRAPHICS);
            d.cmd_bind_descriptor_sets(c, cs, self.layout, 0, &[p.set], &[]);
            d.cmd_bind_descriptor_sets(c, gs, self.layout, 0, &[p.set], &[]);
            let push = |v: [u32; 4]| d.cmd_push_constants(c, self.layout, vk::ShaderStageFlags::COMPUTE, 0, bytemuck::bytes_of(&v));
            let run = |pipe| d.cmd_bind_pipeline(c, cs, pipe);
            let rw = A::SHADER_STORAGE_READ | A::SHADER_STORAGE_WRITE;
            let fence = |ss, sa, ds, da| {
                let b = [vk::MemoryBarrier2::default().src_stage_mask(ss).src_access_mask(sa).dst_stage_mask(ds).dst_access_mask(da)];
                d.cmd_pipeline_barrier2(c, &vk::DependencyInfo::default().memory_barriers(&b));
            };
            let trans = |img: vk::Image, asp, from, to, ss, sa, ds, da| {
                let b = [vk::ImageMemoryBarrier2::default().image(img).old_layout(from).new_layout(to).src_stage_mask(ss).src_access_mask(sa).dst_stage_mask(ds).dst_access_mask(da)
                    .subresource_range(vk::ImageSubresourceRange { aspect_mask: asp, base_mip_level: 0, level_count: vk::REMAINING_MIP_LEVELS, base_array_layer: 0, layer_count: vk::REMAINING_ARRAY_LAYERS })];
                d.cmd_pipeline_barrier2(c, &vk::DependencyInfo::default().image_memory_barriers(&b));
            };
            use vk::ImageLayout as L;
            let (col, dep) = (vk::ImageAspectFlags::COLOR, vk::ImageAspectFlags::DEPTH);

            // The previous frame may still read or write the shared tables.
            fence(S::VERTEX_SHADER | S::COMPUTE_SHADER | S::DRAW_INDIRECT | S::ALL_TRANSFER, A::SHADER_STORAGE_WRITE | A::TRANSFER_WRITE, S::COMPUTE_SHADER | S::ALL_TRANSFER, rw | A::TRANSFER_WRITE);
            d.cmd_fill_buffer(c, self.counts.raw, 0, vk::WHOLE_SIZE, 0);
            if !gpu.draw_count {
                d.cmd_fill_buffer(c, self.cmds.raw, 0, vk::WHOLE_SIZE, 0);
                d.cmd_fill_buffer(c, self.tcmds.raw, 0, vk::WHOLE_SIZE, 0);
            }
            let sub = |mip, layer| vk::ImageSubresourceLayers { aspect_mask: col, mip_level: mip, base_array_layer: layer, layer_count: 1 };
            let copy_into = |img: vk::Image, r: &[vk::BufferImageCopy]| {
                trans(img, col, L::SHADER_READ_ONLY_OPTIMAL, L::TRANSFER_DST_OPTIMAL, S::FRAGMENT_SHADER, A::NONE, S::COPY, A::TRANSFER_WRITE);
                d.cmd_copy_buffer_to_image(c, p.staging.raw, img, L::TRANSFER_DST_OPTIMAL, r);
                trans(img, col, L::TRANSFER_DST_OPTIMAL, L::SHADER_READ_ONLY_OPTIMAL, S::COPY, A::TRANSFER_WRITE, S::FRAGMENT_SHADER, A::SHADER_SAMPLED_READ);
            };
            if !frames.is_empty() {
                let mut r = vec![];
                for (l, mut at) in frames {
                    for m in 0..5 {
                        let s = self.tile >> m;
                        r.push(vk::BufferImageCopy::default().buffer_offset(at as u64).image_subresource(sub(m, l)).image_extent(vk::Extent3D { width: s, height: s, depth: 1 }));
                        at += (s * s * 4) as usize;
                    }
                }
                copy_into(self.tex.raw, &r);
            }
            if !self.edits.is_empty() {
                let base = self.anim_data.len();
                // edits of the same place must stay in order: one copy command each
                for e in &self.edits {
                    let [x, y, w, h] = e.rect;
                    copy_into(self.canvas.raw, &[vk::BufferImageCopy::default().buffer_offset((base + e.at) as u64).image_subresource(sub(0, e.layer))
                        .image_offset(vk::Offset3D { x: x as i32, y: y as i32, z: 0 }).image_extent(vk::Extent3D { width: w, height: h, depth: 1 })]);
                }
            }
            if !self.pending.is_empty() {
                run(self.pipes.update);
                push([self.pending.len() as u32, 0, 0, 0]);
                d.cmd_dispatch(c, (self.pending.len() as u32).div_ceil(64), 1, 1);
            }
            fence(S::ALL_TRANSFER | S::COMPUTE_SHADER, A::TRANSFER_WRITE | A::SHADER_STORAGE_WRITE, S::COMPUTE_SHADER, rw);
            if sized.fresh {
                sized.fresh = false;
                trans(sized.hiz.raw, col, L::UNDEFINED, L::GENERAL, S::NONE, A::NONE, S::COMPUTE_SHADER, A::SHADER_SAMPLED_READ | A::SHADER_STORAGE_WRITE);
            }
            if let Some(o) = &mut self.companion { o.prepare(d, c); }
            let to_draw = || fence(S::COMPUTE_SHADER, A::SHADER_STORAGE_WRITE, S::DRAW_INDIRECT | S::VERTEX_SHADER | S::COMPUTE_SHADER, A::INDIRECT_COMMAND_READ | rw);
            let groups = self.high.div_ceil(64);
            run(self.pipes.cull);
            push([0; 4]);
            d.cmd_dispatch(c, groups, 1, 1);
            to_draw();
            stamp(1);

            let target = self.swap.as_ref().unwrap().images[image];
            let late = S::EARLY_FRAGMENT_TESTS | S::LATE_FRAGMENT_TESTS;
            let da = A::DEPTH_STENCIL_ATTACHMENT_READ | A::DEPTH_STENCIL_ATTACHMENT_WRITE;
            let ca = A::COLOR_ATTACHMENT_READ | A::COLOR_ATTACHMENT_WRITE;
            trans(sized.depth.raw, dep, L::UNDEFINED, L::DEPTH_ATTACHMENT_OPTIMAL, late | S::COMPUTE_SHADER, A::DEPTH_STENCIL_ATTACHMENT_WRITE, late, da);
            trans(target.0, col, L::UNDEFINED, L::COLOR_ATTACHMENT_OPTIMAL, S::COLOR_ATTACHMENT_OUTPUT | S::COPY, A::COLOR_ATTACHMENT_WRITE, S::COLOR_ATTACHMENT_OUTPUT, ca);

            let begin = |first: bool| {
                // the first pass clears; every pixel it leaves open is sky later
                let ops = if first { vk::AttachmentLoadOp::CLEAR } else { vk::AttachmentLoadOp::LOAD };
                let ci = [vk::RenderingAttachmentInfo::default().image_view(target.1).image_layout(L::COLOR_ATTACHMENT_OPTIMAL).load_op(if first { vk::AttachmentLoadOp::DONT_CARE } else { ops }).store_op(vk::AttachmentStoreOp::STORE)];
                let di = vk::RenderingAttachmentInfo::default().image_view(sized.depth.view).image_layout(L::DEPTH_ATTACHMENT_OPTIMAL).load_op(ops)
                    .store_op(if first { vk::AttachmentStoreOp::STORE } else { vk::AttachmentStoreOp::DONT_CARE });
                let area = vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width: w, height: h } };
                d.cmd_begin_rendering(c, &vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&ci).depth_attachment(&di));
                // upside down viewport: y up like in the maths, and counter-clockwise stays counter-clockwise
                d.cmd_set_viewport(c, 0, &[vk::Viewport { x: 0.0, y: h as f32, width: w as f32, height: -(h as f32), min_depth: 0.0, max_depth: 1.0 }]);
                d.cmd_set_scissor(c, 0, &[area]);
                d.cmd_bind_index_buffer(c, self.index.raw, 0, vk::IndexType::UINT32);
            };
            let many = |buf: vk::Buffer, at: u64, count_at: u64, max: u32| {
                if gpu.draw_count { d.cmd_draw_indexed_indirect_count(c, buf, at, self.counts.raw, count_at, max, 20); } else { d.cmd_draw_indexed_indirect(c, buf, at, max, 20); }
            };
            let opaque = |phase: u32| {
                for (kind, pipe) in [self.pipes.solid, self.pipes.cutout, self.pipes.model].into_iter().enumerate() {
                    d.cmd_bind_pipeline(c, gs, pipe);
                    for bin in 0..BINS {
                        let r = (phase * 12 + kind as u32 * BINS + bin) as u64;
                        many(self.cmds.raw, r * self.caps[0] as u64 * 20, r * 4, self.caps[0]);
                    }
                }
            };
            begin(true);
            opaque(0);
            d.cmd_end_rendering(c);
            stamp(2);

            // depth pyramid
            trans(sized.depth.raw, dep, L::DEPTH_ATTACHMENT_OPTIMAL, L::DEPTH_READ_ONLY_OPTIMAL, late, A::DEPTH_STENCIL_ATTACHMENT_WRITE, S::COMPUTE_SHADER, A::SHADER_SAMPLED_READ);
            if self.opt.occlusion {
                run(self.pipes.hiz);
                for (g, set) in sized.sets.iter().enumerate() {
                    let g = g as u32;
                    d.cmd_bind_descriptor_sets(c, cs, self.layout, 1, &[*set], &[]);
                    let src = if g == 0 { (w, h) } else { ((sized.dims.0 >> (g * 4 - 1)).max(1), (sized.dims.1 >> (g * 4 - 1)).max(1)) };
                    push([src.0, src.1, sized.dims.2 - g * 4, 0]);
                    let out = ((sized.dims.0 >> (g * 4)).max(1), (sized.dims.1 >> (g * 4)).max(1));
                    d.cmd_dispatch(c, out.0.div_ceil(8), out.1.div_ceil(8), 1);
                    fence(S::COMPUTE_SHADER, A::SHADER_STORAGE_WRITE, S::COMPUTE_SHADER, A::SHADER_SAMPLED_READ | A::SHADER_STORAGE_WRITE);
                }
            }
            stamp(3);

            run(self.pipes.cull);
            push([1, 0, 0, 0]);
            d.cmd_dispatch(c, groups, 1, 1);
            let step = || fence(S::COMPUTE_SHADER, A::SHADER_STORAGE_WRITE, S::COMPUTE_SHADER | S::DRAW_INDIRECT, rw | A::INDIRECT_COMMAND_READ);
            step();
            run(self.pipes.prefix);
            d.cmd_dispatch(c, 1, 1, 1);
            step();
            run(self.pipes.scatter);
            d.cmd_dispatch_indirect(c, self.counts.raw, 32 * 4);
            step();
            run(self.pipes.sort);
            d.cmd_dispatch_indirect(c, self.counts.raw, 36 * 4);
            to_draw();
            stamp(4);

            trans(sized.depth.raw, dep, L::DEPTH_READ_ONLY_OPTIMAL, L::DEPTH_ATTACHMENT_OPTIMAL, S::COMPUTE_SHADER, A::NONE, late, da);
            fence(S::COLOR_ATTACHMENT_OUTPUT, A::COLOR_ATTACHMENT_WRITE, S::COLOR_ATTACHMENT_OUTPUT, ca);
            begin(false);
            opaque(1);
            d.cmd_bind_pipeline(c, gs, self.pipes.sky);
            d.cmd_draw(c, 3, 1, 0, 0);
            if let (Some(o), Some(s)) = (&self.companion, self.shown) {
                o.draw(d, c, p.set, s, true);
                d.cmd_bind_descriptor_sets(c, gs, self.layout, 0, &[p.set], &[]);
            }
            d.cmd_bind_pipeline(c, gs, self.pipes.trans);
            many(self.tcmds.raw, 0, TRANS, self.caps[1]);
            if depth_tested > 0 {
                d.cmd_bind_pipeline(c, gs, self.pipes.world);
                d.cmd_draw(c, depth_tested * 6, 1, 0, 0);
            }
            if self.wq.len() as u32 > depth_tested {
                d.cmd_bind_pipeline(c, gs, self.pipes.world_through);
                d.cmd_draw(c, (self.wq.len() as u32 - depth_tested) * 6, 1, depth_tested * 6, 0);
            }
            if !ov.quads.is_empty() {
                d.cmd_bind_pipeline(c, gs, self.pipes.overlay);
                d.cmd_draw(c, ov.quads.len() as u32 * 6, 1, 0, 0);
            }
            if let (Some(o), Some(s)) = (&self.companion, self.shown) { o.draw(d, c, p.set, s, false); }
            d.cmd_end_rendering(c);
            stamp(5);

            let last = if self.surface != vk::SurfaceKHR::null() { L::PRESENT_SRC_KHR } else { L::TRANSFER_SRC_OPTIMAL };
            if let Some(b) = shot {
                trans(target.0, col, L::COLOR_ATTACHMENT_OPTIMAL, L::TRANSFER_SRC_OPTIMAL, S::COLOR_ATTACHMENT_OUTPUT, A::COLOR_ATTACHMENT_WRITE, S::COPY, A::TRANSFER_READ);
                d.cmd_copy_image_to_buffer(c, target.0, L::TRANSFER_SRC_OPTIMAL, b.raw, &[vk::BufferImageCopy::default().image_subresource(sub(0, 0)).image_extent(vk::Extent3D { width: w, height: h, depth: 1 })]);
                if last != L::TRANSFER_SRC_OPTIMAL { trans(target.0, col, L::TRANSFER_SRC_OPTIMAL, last, S::COPY, A::NONE, S::NONE, A::NONE); }
            } else {
                trans(target.0, col, L::COLOR_ATTACHMENT_OPTIMAL, last, S::COLOR_ATTACHMENT_OUTPUT, A::COLOR_ATTACHMENT_WRITE, S::NONE, A::NONE);
            }
            fence(S::COMPUTE_SHADER, A::SHADER_STORAGE_WRITE, S::COPY, A::TRANSFER_READ);
            d.cmd_copy_buffer(c, self.counts.raw, p.back.raw, &[vk::BufferCopy { src_offset: 24 * 4, dst_offset: 0, size: 64 }]);
            fence(S::COPY, A::TRANSFER_WRITE, S::HOST, A::HOST_READ);
            stamp(6);
            d.end_command_buffer(c).ctx("end")?;
        }
        self.edits.clear();
        self.edit_data.clear();
        Ok(())
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        let _ = self.uploader.tx.send(Msg::Quit);
        if let Some(w) = self.worker.take() { let _ = w.join(); }
        let _ = self.idle();
        unsafe {
            self.drop_sized(false);
            let g = &self.gpu;
            let d = &g.dev;
            if let Some(c) = self.companion.take() { c.free(d); }
            for p in &self.per {
                d.destroy_command_pool(p.pool, None);
                d.destroy_semaphore(p.acquired, None);
                d.destroy_query_pool(p.queries, None);
                for b in [&p.uniform, &p.writes, &p.quads, &p.wquads, &p.staging, &p.back] { g.drop_buffer(b); }
            }
            for b in [&self.geometry, &self.sections, &self.vis, &self.cmds, &self.counts, &self.tlist, &self.tcmds, &self.sorted, &self.jobs, &self.index] { g.drop_buffer(b); }
            g.drop_image(&self.tex);
            g.drop_image(&self.canvas);
            d.destroy_sampler(self.sampler, None);
            for p in self.pipes.all() { d.destroy_pipeline(p, None); }
            d.destroy_pipeline_layout(self.layout, None);
            for p in self.pools { d.destroy_descriptor_pool(p, None); }
            for l in self.set_layouts { d.destroy_descriptor_set_layout(l, None); }
            d.destroy_semaphore(self.frames, None);
            d.destroy_semaphore(self.copies, None);
            if self.surface != vk::SurfaceKHR::null() { g.surface_fn.destroy_surface(self.surface, None); }
        }
    }
}

unsafe fn bind_buffer(d: &ash::Device, set: vk::DescriptorSet, at: u32, t: vk::DescriptorType, b: &Buffer) {
    let i = [vk::DescriptorBufferInfo { buffer: b.raw, offset: 0, range: vk::WHOLE_SIZE }];
    d.update_descriptor_sets(&[vk::WriteDescriptorSet::default().dst_set(set).dst_binding(at).descriptor_type(t).buffer_info(&i)], &[]);
}
unsafe fn bind_image(d: &ash::Device, set: vk::DescriptorSet, at: u32, t: vk::DescriptorType, view: vk::ImageView, layout: vk::ImageLayout) {
    let i = [vk::DescriptorImageInfo::default().image_view(view).image_layout(layout)];
    d.update_descriptor_sets(&[vk::WriteDescriptorSet::default().dst_set(set).dst_binding(at).descriptor_type(t).image_info(&i)], &[]);
}
/// Makes a buffer of this frame larger; the frame is not in flight here.
unsafe fn grow(g: &Gpu, set: vk::DescriptorSet, at: u32, b: &mut Buffer, need: u64, u: vk::BufferUsageFlags, place: Place) -> Res<()> {
    if need <= b.size { return Ok(()); }
    let n = g.buffer(need.next_power_of_two(), u, place, false)?;
    g.drop_buffer(b);
    *b = n;
    if at != u32::MAX { bind_buffer(&g.dev, set, at, vk::DescriptorType::STORAGE_BUFFER, b); }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
unsafe fn first_fill(g: &Gpu, p: &Per, index: &Buffer, sections: &Buffer, vis: &Buffer, tex: &Image, canvas: &Image, set: &TextureSet, tile: u32, layers: u32, canvas_layers: u32) -> Res<()> {
    let d = &g.dev;
    let idx: Vec<u32> = (0..MAX_QUADS as u32).flat_map(|q| [0, 1, 2, 0, 2, 3].map(|c| q * 4 + c)).collect();
    let ib = (idx.len() * 4) as u64;
    let bytes: usize = set.mips.iter().map(|m| m.len()).sum();
    let s = g.buffer(ib + bytes as u64, vk::BufferUsageFlags::TRANSFER_SRC, Place::Staging, false)?;
    s.write(0, &idx);
    let c = p.cmd;
    d.begin_command_buffer(c, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)).ctx("begin")?;
    d.cmd_copy_buffer(c, s.raw, index.raw, &[vk::BufferCopy { src_offset: 0, dst_offset: 0, size: ib }]);
    d.cmd_fill_buffer(c, sections.raw, 0, vk::WHOLE_SIZE, 0);
    d.cmd_fill_buffer(c, vis.raw, 0, vk::WHOLE_SIZE, 0);
    use vk::ImageLayout as L;
    let range = vk::ImageSubresourceRange { aspect_mask: vk::ImageAspectFlags::COLOR, base_mip_level: 0, level_count: vk::REMAINING_MIP_LEVELS, base_array_layer: 0, layer_count: vk::REMAINING_ARRAY_LAYERS };
    let turn = |from, to, ss, sa, ds, da| {
        let b = [tex.raw, canvas.raw].map(|i| vk::ImageMemoryBarrier2::default().image(i).old_layout(from).new_layout(to).src_stage_mask(ss).src_access_mask(sa).dst_stage_mask(ds).dst_access_mask(da).subresource_range(range));
        d.cmd_pipeline_barrier2(c, &vk::DependencyInfo::default().image_memory_barriers(&b));
    };
    turn(L::UNDEFINED, L::TRANSFER_DST_OPTIMAL, S::NONE, A::NONE, S::ALL_TRANSFER, A::TRANSFER_WRITE);
    d.cmd_clear_color_image(c, canvas.raw, L::TRANSFER_DST_OPTIMAL, &vk::ClearColorValue::default(), &[vk::ImageSubresourceRange { layer_count: canvas_layers, level_count: 1, ..range }]);
    if layers == 0 { d.cmd_clear_color_image(c, tex.raw, L::TRANSFER_DST_OPTIMAL, &vk::ClearColorValue { float32: [1.0; 4] }, &[range]); }
    let mut at = ib;
    for (m, data) in set.mips.iter().enumerate() {
        if layers == 0 { break; }
        let side = tile >> m;
        let want = (side * side * 4 * layers) as usize;
        if data.len() != want { return Err(format!("texture size {side}: {} bytes, expected {want}", data.len())); }
        s.write(at, data);
        let sub = vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::COLOR, mip_level: m as u32, base_array_layer: 0, layer_count: layers };
        d.cmd_copy_buffer_to_image(c, s.raw, tex.raw, L::TRANSFER_DST_OPTIMAL, &[vk::BufferImageCopy::default().buffer_offset(at).image_subresource(sub).image_extent(vk::Extent3D { width: side, height: side, depth: 1 })]);
        at += want as u64;
    }
    turn(L::TRANSFER_DST_OPTIMAL, L::SHADER_READ_ONLY_OPTIMAL, S::ALL_TRANSFER, A::TRANSFER_WRITE, S::FRAGMENT_SHADER, A::SHADER_SAMPLED_READ);
    let b = [vk::MemoryBarrier2::default().src_stage_mask(S::ALL_TRANSFER).src_access_mask(A::TRANSFER_WRITE).dst_stage_mask(S::ALL_COMMANDS).dst_access_mask(A::MEMORY_READ | A::MEMORY_WRITE)];
    d.cmd_pipeline_barrier2(c, &vk::DependencyInfo::default().memory_barriers(&b));
    d.end_command_buffer(c).ctx("end")?;
    let cb = [vk::CommandBufferSubmitInfo::default().command_buffer(c)];
    let q = g.gfx.raw.lock().unwrap();
    d.queue_submit2(*q, &[vk::SubmitInfo2::default().command_buffer_infos(&cb)], vk::Fence::null()).ctx("first submit")?;
    d.queue_wait_idle(*q).ctx("first submit")?;
    g.drop_buffer(&s);
    Ok(())
}

unsafe fn pipelines(d: &ash::Device, layout: vk::PipelineLayout, format: vk::Format) -> Res<Pipes> {
    let module = |b: &[u8]| -> Res<vk::ShaderModule> {
        let w = ash::util::read_spv(&mut std::io::Cursor::new(b)).ctx("shader")?;
        d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&w), None).ctx("shader module")
    };
    let m = [module(spv!("update"))?, module(spv!("cull"))?, module(spv!("hiz"))?, module(spv!("trans"))?, module(spv!("sort"))?, module(spv!("world"))?, module(spv!("sky"))?, module(spv!("overlay"))?];
    let [update, cull, hiz, trans, sort, world, sky, over] = m;
    let compute = |m, entry| -> Res<vk::Pipeline> {
        let s = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(m).name(entry);
        d.create_compute_pipelines(vk::PipelineCache::null(), &[vk::ComputePipelineCreateInfo::default().stage(s).layout(layout)], None).map(|p| p[0]).map_err(|e| format!("compute pipeline: {:?}", e.1))
    };
    #[derive(Clone, Copy)]
    struct G { cull: bool, test: vk::CompareOp, write: bool, blend: bool }
    let graphics = |m, vs, fs, g: G| -> Res<vk::Pipeline> {
        let stages = [vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(m).name(vs), vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(m).name(fs)];
        let vi = vk::PipelineVertexInputStateCreateInfo::default();
        let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let vp = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
        let rs = vk::PipelineRasterizationStateCreateInfo::default().polygon_mode(vk::PolygonMode::FILL).line_width(1.0).front_face(vk::FrontFace::COUNTER_CLOCKWISE)
            .cull_mode(if g.cull { vk::CullModeFlags::BACK } else { vk::CullModeFlags::NONE });
        let ms = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let ds = vk::PipelineDepthStencilStateCreateInfo::default().depth_test_enable(true).depth_write_enable(g.write).depth_compare_op(g.test);
        let mut a = vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA);
        if g.blend {
            a = a.blend_enable(true).src_color_blend_factor(vk::BlendFactor::SRC_ALPHA).dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .src_alpha_blend_factor(vk::BlendFactor::ONE).dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA);
        }
        let a = [a];
        let cb = vk::PipelineColorBlendStateCreateInfo::default().attachments(&a);
        let dy = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dy = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dy);
        let f = [format];
        let mut r = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&f).depth_attachment_format(vk::Format::D32_SFLOAT);
        let ci = vk::GraphicsPipelineCreateInfo::default().stages(&stages).vertex_input_state(&vi).input_assembly_state(&ia).viewport_state(&vp).rasterization_state(&rs).multisample_state(&ms)
            .depth_stencil_state(&ds).color_blend_state(&cb).dynamic_state(&dy).layout(layout).push_next(&mut r);
        d.create_graphics_pipelines(vk::PipelineCache::null(), &[ci], None).map(|p| p[0]).map_err(|e| format!("pipeline: {:?}", e.1))
    };
    use vk::CompareOp as O;
    let opaque = G { cull: true, test: O::GREATER_OR_EQUAL, write: true, blend: false };
    let glass = G { write: false, blend: true, ..opaque };
    let top = G { cull: false, test: O::ALWAYS, write: false, blend: true };
    let p = Pipes {
        update: compute(update, c"main")?, cull: compute(cull, c"main")?, hiz: compute(hiz, c"main")?, prefix: compute(trans, c"prefix")?, scatter: compute(trans, c"scatter")?, sort: compute(sort, c"main")?,
        solid: graphics(world, c"vs_cube", c"fs_solid", opaque)?,
        cutout: graphics(world, c"vs_cube", c"fs_cutout", opaque)?,
        model: graphics(world, c"vs_model", c"fs_cutout", opaque)?,
        trans: graphics(world, c"vs_trans", c"fs_trans", glass)?,
        // only where the depth is still 0 (nothing drawn)
        sky: graphics(sky, c"vs", c"fs", G { cull: false, write: false, ..opaque })?,
        world: graphics(over, c"vs_world", c"fs_world", G { cull: false, ..glass })?,
        world_through: graphics(over, c"vs_world", c"fs_world", top)?,
        overlay: graphics(over, c"vs", c"fs", top)?,
    };
    for m in m { d.destroy_shader_module(m, None); }
    Ok(p)
}

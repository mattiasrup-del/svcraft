//! Device, queues, memory: the thin layer over ash that both the render and the upload thread use.
use ash::{khr, vk};
use std::ffi::{c_void, CStr};
use std::sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex};

pub type Res<T> = Result<T, String>;
pub trait Ctx<T> { fn ctx(self, what: &str) -> Res<T>; }
impl<T, E: std::fmt::Debug> Ctx<T> for Result<T, E> { fn ctx(self, what: &str) -> Res<T> { self.map_err(|e| format!("{what}: {e:?}")) } }

/// A queue may be shared by two threads when the card has only one, so submits go through a lock (never contended otherwise).
#[derive(Clone)]
pub struct Queue { pub family: u32, pub raw: Arc<Mutex<vk::Queue>> }

pub struct Gpu {
    /// keeps the driver library loaded
    _entry: ash::Entry,
    pub instance: ash::Instance,
    pub phys: vk::PhysicalDevice,
    pub dev: ash::Device,
    pub surface_fn: khr::surface::Instance,
    pub swap_fn: khr::swapchain::Device,
    pub gfx: Queue,
    pub transfer: Queue,
    pub mem: vk::PhysicalDeviceMemoryProperties,
    pub limits: vk::PhysicalDeviceLimits,
    pub name: String,
    pub draw_count: bool,
    pub budget: bool,
    /// images can be shared with another program
    pub share: bool,
    pub validating: bool,
    pub allocated: AtomicU64,
    debug: Option<(ash::ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
}

/// Validation messages (warnings and errors) seen so far in this process.
pub static VALIDATION_MESSAGES: AtomicU64 = AtomicU64::new(0);

unsafe extern "system" fn on_debug(_: vk::DebugUtilsMessageSeverityFlagsEXT, _: vk::DebugUtilsMessageTypeFlagsEXT, data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>, _: *mut c_void) -> vk::Bool32 {
    if VALIDATION_MESSAGES.fetch_add(1, Ordering::Relaxed) < 40 {
        eprintln!("[validation] {}", CStr::from_ptr((*data).p_message).to_string_lossy());
    }
    vk::FALSE
}

pub struct Buffer { pub raw: vk::Buffer, pub mem: vk::DeviceMemory, pub size: u64, pub ptr: *mut u8 }
unsafe impl Send for Buffer {}
impl Buffer {
    /// # Safety: in range, not read by the GPU right now, host visible.
    pub unsafe fn write<T: bytemuck::Pod>(&self, at: u64, data: &[T]) {
        debug_assert!(!self.ptr.is_null() && at + size_of_val(data) as u64 <= self.size);
        std::ptr::copy_nonoverlapping(data.as_ptr() as *const u8, self.ptr.add(at as usize), size_of_val(data));
    }
}
pub struct Image { pub raw: vk::Image, pub mem: vk::DeviceMemory, pub view: vk::ImageView, pub format: vk::Format }

#[derive(Clone, Copy, PartialEq)]
pub enum Place { Device, /// written by the CPU, read once by the GPU: device memory if it can be mapped
    Upload, Staging, Readback }

impl Gpu {
    pub fn new(display: Option<raw_window_handle::RawDisplayHandle>, make_surface: impl FnOnce(&ash::Entry, &ash::Instance) -> Res<vk::SurfaceKHR>, validate: bool) -> Res<(Gpu, vk::SurfaceKHR)> {
        unsafe {
            let entry = match std::env::var("SVC_VULKAN_LIB") { Ok(p) => ash::Entry::load_from(p), Err(_) => ash::Entry::load() }.ctx("no Vulkan driver")?;
            let have = entry.enumerate_instance_extension_properties(None).ctx("instance extensions")?;
            let has = |n: &CStr| have.iter().any(|e| e.extension_name_as_c_str() == Ok(n));
            let mut ext: Vec<*const i8> = vec![];
            if let Some(d) = display { ext.extend(surface_extensions(d)?); }
            let mut flags = vk::InstanceCreateFlags::empty();
            if has(khr::portability_enumeration::NAME) { ext.push(khr::portability_enumeration::NAME.as_ptr()); flags |= vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR; }
            let layer = c"VK_LAYER_KHRONOS_validation";
            let validating = validate && entry.enumerate_instance_layer_properties().ctx("layers")?.iter().any(|l| l.layer_name_as_c_str() == Ok(layer));
            let layers = if validating { vec![layer.as_ptr()] } else { vec![] };
            if validating { ext.push(ash::ext::debug_utils::NAME.as_ptr()); }
            let app = vk::ApplicationInfo::default().application_name(c"SVCraft").api_version(vk::API_VERSION_1_3);
            let on = [vk::ValidationFeatureEnableEXT::SYNCHRONIZATION_VALIDATION];
            let mut vf = vk::ValidationFeaturesEXT::default().enabled_validation_features(&on);
            let mut ci = vk::InstanceCreateInfo::default().application_info(&app).enabled_extension_names(&ext).enabled_layer_names(&layers).flags(flags);
            if validating { ci = ci.push_next(&mut vf); }
            let instance = entry.create_instance(&ci, None).ctx("vkCreateInstance")?;
            let debug = if validating {
                let f = ash::ext::debug_utils::Instance::new(&entry, &instance);
                let ci = vk::DebugUtilsMessengerCreateInfoEXT::default()
                    .message_severity(vk::DebugUtilsMessageSeverityFlagsEXT::WARNING | vk::DebugUtilsMessageSeverityFlagsEXT::ERROR)
                    .message_type(vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION | vk::DebugUtilsMessageTypeFlagsEXT::PERFORMANCE)
                    .pfn_user_callback(Some(on_debug));
                let m = f.create_debug_utils_messenger(&ci, None).ctx("debug messenger")?;
                Some((f, m))
            } else { None };
            let surface = make_surface(&entry, &instance)?;
            let surface_fn = khr::surface::Instance::new(&entry, &instance);

            let mut best = None;
            let mut why = String::new();
            for p in instance.enumerate_physical_devices().ctx("devices")? {
                let props = instance.get_physical_device_properties(p);
                let name = props.device_name_as_c_str().unwrap_or(c"?").to_string_lossy().into_owned();
                let fam = instance.get_physical_device_queue_family_properties(p);
                let g = fam.iter().enumerate().position(|(i, f)| f.queue_flags.contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
                    && (surface == vk::SurfaceKHR::null() || surface_fn.get_physical_device_surface_support(p, i as u32, surface).unwrap_or(false)));
                let (mut f12, mut f13) = (vk::PhysicalDeviceVulkan12Features::default(), vk::PhysicalDeviceVulkan13Features::default());
                let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut f12).push_next(&mut f13);
                if props.api_version < vk::API_VERSION_1_3 { why += &format!("{name}: no Vulkan 1.3. "); continue; }
                instance.get_physical_device_features2(p, &mut f2);
                let f = f2.features;
                let ok = f.multi_draw_indirect & f.draw_indirect_first_instance & f12.timeline_semaphore & f13.dynamic_rendering & f13.synchronization2 == vk::TRUE;
                let (Some(g), true) = (g, ok) else { why += &format!("{name}: missing features. "); continue; };
                let score = match props.device_type { vk::PhysicalDeviceType::DISCRETE_GPU => 2, vk::PhysicalDeviceType::INTEGRATED_GPU => 1, _ => 0 };
                if best.as_ref().is_none_or(|b: &(i32, _, _, _, _, _, _)| score > b.0) { best = Some((score, p, g as u32, fam, name, props.limits, f12.draw_indirect_count == vk::TRUE)); }
            }
            let (_, phys, gf, fam, name, limits, draw_count) = best.ok_or(format!("no usable graphics card. {why}"))?;
            // Copy-only family first (its own DMA engine), then any second queue, then the graphics queue itself.
            let other = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE;
            let tf = (0..fam.len() as u32)
                .filter(|&i| fam[i as usize].queue_flags.contains(vk::QueueFlags::TRANSFER) && !fam[i as usize].queue_flags.intersects(other))
                .min_by_key(|&i| fam[i as usize].queue_flags.as_raw().count_ones())
                .unwrap_or(gf);
            let second = tf == gf && fam[gf as usize].queue_count > 1;
            let prio = [1.0f32, 0.5];
            let mut qi = vec![vk::DeviceQueueCreateInfo::default().queue_family_index(gf).queue_priorities(if second { &prio } else { &prio[..1] })];
            if tf != gf { qi.push(vk::DeviceQueueCreateInfo::default().queue_family_index(tf).queue_priorities(&prio[1..])); }
            let have = instance.enumerate_device_extension_properties(phys).ctx("device extensions")?;
            let has = |n: &CStr| have.iter().any(|e| e.extension_name_as_c_str() == Ok(n));
            let mut ext = vec![];
            if surface != vk::SurfaceKHR::null() { ext.push(khr::swapchain::NAME.as_ptr()); }
            if has(khr::portability_subset::NAME) { ext.push(khr::portability_subset::NAME.as_ptr()); }
            let budget = has(ash::ext::memory_budget::NAME);
            if budget { ext.push(ash::ext::memory_budget::NAME.as_ptr()); }
            let share = has(khr::external_memory_win32::NAME);
            if share { ext.push(khr::external_memory_win32::NAME.as_ptr()); }
            let f = vk::PhysicalDeviceFeatures::default().multi_draw_indirect(true).draw_indirect_first_instance(true);
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default().timeline_semaphore(true).draw_indirect_count(draw_count);
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(true).synchronization2(true);
            let ci = vk::DeviceCreateInfo::default().queue_create_infos(&qi).enabled_extension_names(&ext).enabled_features(&f).push_next(&mut f12).push_next(&mut f13);
            let dev = instance.create_device(phys, &ci, None).ctx("vkCreateDevice")?;
            let gfx = Queue { family: gf, raw: Arc::new(Mutex::new(dev.get_device_queue(gf, 0))) };
            let transfer = if tf != gf { Queue { family: tf, raw: Arc::new(Mutex::new(dev.get_device_queue(tf, 0))) } }
                else if second { Queue { family: gf, raw: Arc::new(Mutex::new(dev.get_device_queue(gf, 1))) } } else { gfx.clone() };
            let swap_fn = khr::swapchain::Device::new(&instance, &dev);
            let mem = instance.get_physical_device_memory_properties(phys);
            Ok((Gpu { _entry: entry, instance, phys, dev, surface_fn, swap_fn, gfx, transfer, mem, limits, name, draw_count, budget, share, validating, allocated: AtomicU64::new(0), debug }, surface))
        }
    }

    fn alloc(&self, req: vk::MemoryRequirements, place: Place) -> Res<(vk::DeviceMemory, vk::MemoryPropertyFlags)> {
        use vk::MemoryPropertyFlags as F;
        let host = F::HOST_VISIBLE | F::HOST_COHERENT;
        let tries: &[F] = match place {
            Place::Device => &[F::DEVICE_LOCAL],
            Place::Upload => &[F::from_raw(host.as_raw() | F::DEVICE_LOCAL.as_raw()), host],
            Place::Staging => &[host],
            Place::Readback => &[F::from_raw(host.as_raw() | F::HOST_CACHED.as_raw()), host],
        };
        for want in tries {
            for i in 0..self.mem.memory_type_count {
                let f = self.mem.memory_types[i as usize].property_flags;
                if req.memory_type_bits >> i & 1 == 1 && f.contains(*want) {
                    let ai = vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(i);
                    if let Ok(m) = unsafe { self.dev.allocate_memory(&ai, None) } {
                        if f.contains(F::DEVICE_LOCAL) { self.allocated.fetch_add(req.size, Ordering::Relaxed); }
                        return Ok((m, f));
                    }
                }
            }
        }
        Err(format!("out of memory: {} MB {}", req.size >> 20, if place == Place::Device { "on the card" } else { "for transfers" }))
    }

    /// Buffers seen by both queues use CONCURRENT sharing, so no ownership transfer is ever needed.
    pub fn buffer(&self, size: u64, usage: vk::BufferUsageFlags, place: Place, both_queues: bool) -> Res<Buffer> {
        let fam = [self.gfx.family, self.transfer.family];
        let mut ci = vk::BufferCreateInfo::default().size(size.max(16)).usage(usage);
        if both_queues && fam[0] != fam[1] { ci = ci.sharing_mode(vk::SharingMode::CONCURRENT).queue_family_indices(&fam); }
        unsafe {
            let raw = self.dev.create_buffer(&ci, None).ctx("vkCreateBuffer")?;
            let (mem, _) = self.alloc(self.dev.get_buffer_memory_requirements(raw), place).inspect_err(|_| self.dev.destroy_buffer(raw, None))?;
            self.dev.bind_buffer_memory(raw, mem, 0).ctx("bind buffer")?;
            let ptr = if place == Place::Device { std::ptr::null_mut() } else { self.dev.map_memory(mem, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).ctx("map")? as *mut u8 };
            Ok(Buffer { raw, mem, size: size.max(16), ptr })
        }
    }
    pub fn image(&self, format: vk::Format, w: u32, h: u32, mips: u32, layers: Option<u32>, usage: vk::ImageUsageFlags) -> Res<Image> {
        let ci = vk::ImageCreateInfo::default().image_type(vk::ImageType::TYPE_2D).format(format).extent(vk::Extent3D { width: w, height: h, depth: 1 })
            .mip_levels(mips).array_layers(layers.unwrap_or(1)).samples(vk::SampleCountFlags::TYPE_1).tiling(vk::ImageTiling::OPTIMAL).usage(usage);
        unsafe {
            let raw = self.dev.create_image(&ci, None).ctx("vkCreateImage")?;
            let (mem, _) = self.alloc(self.dev.get_image_memory_requirements(raw), Place::Device).inspect_err(|_| self.dev.destroy_image(raw, None))?;
            self.dev.bind_image_memory(raw, mem, 0).ctx("bind image")?;
            let view = self.view(raw, format, 0, mips, layers)?;
            Ok(Image { raw, mem, view, format })
        }
    }
    pub fn view(&self, raw: vk::Image, format: vk::Format, base: u32, mips: u32, layers: Option<u32>) -> Res<vk::ImageView> {
        let ci = vk::ImageViewCreateInfo::default().image(raw).format(format)
            .view_type(if layers.is_some() { vk::ImageViewType::TYPE_2D_ARRAY } else { vk::ImageViewType::TYPE_2D })
            .subresource_range(vk::ImageSubresourceRange { aspect_mask: aspect(format), base_mip_level: base, level_count: mips, base_array_layer: 0, layer_count: layers.unwrap_or(1) });
        unsafe { self.dev.create_image_view(&ci, None).ctx("image view") }
    }
    /// # Safety: the GPU no longer uses it.
    pub unsafe fn drop_image(&self, i: &Image) {
        self.allocated.fetch_sub(self.dev.get_image_memory_requirements(i.raw).size, Ordering::Relaxed);
        self.dev.destroy_image_view(i.view, None);
        self.dev.destroy_image(i.raw, None);
        self.dev.free_memory(i.mem, None);
    }
    /// # Safety: the GPU no longer uses it.
    pub unsafe fn drop_buffer(&self, b: &Buffer) { self.dev.destroy_buffer(b.raw, None); self.dev.free_memory(b.mem, None); }

    pub fn timeline(&self) -> Res<vk::Semaphore> {
        let mut t = vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
        unsafe { self.dev.create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut t), None).ctx("semaphore") }
    }
    pub fn reached(&self, s: vk::Semaphore) -> u64 { unsafe { self.dev.get_semaphore_counter_value(s).unwrap_or(0) } }
    pub fn wait(&self, s: vk::Semaphore, value: u64) -> Res<()> {
        let (s, v) = ([s], [value]);
        unsafe { self.dev.wait_semaphores(&vk::SemaphoreWaitInfo::default().semaphores(&s).values(&v), 5_000_000_000).ctx("the graphics card does not answer") }
    }
    /// Video memory used by this process in MB; without VK_EXT_memory_budget what this renderer allocated.
    pub fn vram_mb(&self) -> f32 {
        if !self.budget { return self.allocated.load(Ordering::Relaxed) as f32 / 1048576.0; }
        let mut b = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        let mut p = vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut b);
        unsafe { self.instance.get_physical_device_memory_properties2(self.phys, &mut p) };
        (0..self.mem.memory_heap_count as usize).filter(|&i| self.mem.memory_heaps[i].flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL)).map(|i| b.heap_usage[i]).sum::<u64>() as f32 / 1048576.0
    }
}
impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            self.dev.destroy_device(None);
            if let Some((f, m)) = &self.debug { f.destroy_debug_utils_messenger(*m, None); }
            self.instance.destroy_instance(None);
        }
    }
}

pub fn aspect(f: vk::Format) -> vk::ImageAspectFlags { if f == vk::Format::D32_SFLOAT { vk::ImageAspectFlags::DEPTH } else { vk::ImageAspectFlags::COLOR } }

fn surface_extensions(d: raw_window_handle::RawDisplayHandle) -> Res<Vec<*const i8>> {
    use raw_window_handle::RawDisplayHandle as D;
    Ok(vec![khr::surface::NAME.as_ptr(), match d {
        D::Windows(_) => khr::win32_surface::NAME.as_ptr(),
        D::Xlib(_) => khr::xlib_surface::NAME.as_ptr(),
        D::Wayland(_) => khr::wayland_surface::NAME.as_ptr(),
        D::AppKit(_) => ash::ext::metal_surface::NAME.as_ptr(),
        o => return Err(format!("window system not supported: {o:?}")),
    }])
}

pub fn make_surface(entry: &ash::Entry, inst: &ash::Instance, d: raw_window_handle::RawDisplayHandle, w: raw_window_handle::RawWindowHandle) -> Res<vk::SurfaceKHR> {
    use raw_window_handle::{RawDisplayHandle as D, RawWindowHandle as W};
    unsafe {
        match (d, w) {
            (D::Windows(_), W::Win32(w)) => khr::win32_surface::Instance::new(entry, inst)
                .create_win32_surface(&vk::Win32SurfaceCreateInfoKHR::default().hinstance(w.hinstance.map_or(0, |h| h.get())).hwnd(w.hwnd.get()), None),
            (D::Xlib(d), W::Xlib(w)) => khr::xlib_surface::Instance::new(entry, inst)
                .create_xlib_surface(&vk::XlibSurfaceCreateInfoKHR::default().dpy(d.display.map_or(std::ptr::null_mut(), |p| p.as_ptr() as *mut _)).window(w.window), None),
            (D::Wayland(d), W::Wayland(w)) => khr::wayland_surface::Instance::new(entry, inst)
                .create_wayland_surface(&vk::WaylandSurfaceCreateInfoKHR::default().display(d.display.as_ptr()).surface(w.surface.as_ptr()), None),
            #[cfg(target_os = "macos")]
            (D::AppKit(_), W::AppKit(w)) => {
                let layer = raw_window_metal::Layer::from_ns_view(w.ns_view).into_raw();
                ash::ext::metal_surface::Instance::new(entry, inst).create_metal_surface(&vk::MetalSurfaceCreateInfoEXT::default().layer(layer.as_ptr() as *const _), None)
            }
            (_, w) => return Err(format!("window system not supported: {w:?}")),
        }.ctx("surface")
    }
}

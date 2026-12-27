//! Images another program draws into, shown on top of ours. They live on the card and are shared by name (Windows only).
use crate::gpu::{Ctx, Gpu, Res};
use crate::math::view;
use ash::vk;
use vc_core::Camera;

/// Two layers and the distance of layer 0, three of each: one being drawn, one finished, one maybe still on screen.
/// Images 0..6 = slot * 2 + layer (RGBA8), 6..9 = the slot's distances (R32F, 1 / distance in blocks along the view, 0 = nothing or drawn through walls on purpose).
pub const SLOTS: usize = 3;
pub const NAME: &str = "Local\\svcraft_";

#[derive(Clone, Copy, Debug)]
pub struct Shown { pub slot: usize, /// camera of layer 0; None: that layer is empty
    pub camera: Option<Camera> }

/// Minecraft's own sky, fog and light. far = fog by distance over the ground, near = around the eye (water, lava, blindness), light = sky * 16 + block, RGBA8.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Air { pub sky: [f32; 3], pub fog: [f32; 4], pub near: [f32; 2], pub far: [f32; 2], pub sky_end: f32, pub light: [u32; 256] }

pub(crate) struct Companion {
    images: Vec<(vk::Image, vk::DeviceMemory, vk::ImageView)>,
    handles: Vec<vk::HANDLE>,
    pub size: (u32, u32),
    /// of a layer and of a distance image
    pub bytes: [u64; 2],
    sampler: vk::Sampler, set_layout: vk::DescriptorSetLayout, layout: vk::PipelineLayout, pool: vk::DescriptorPool, sets: Vec<vk::DescriptorSet>, pipe: vk::Pipeline, inside: vk::Pipeline,
    fresh: bool,
}

impl Companion {
    pub fn new(g: &Gpu, frame: vk::DescriptorSetLayout, format: vk::Format, (w, h): (u32, u32), generation: u32) -> Res<Companion> {
        if !g.share { return Err("this card or system cannot share images with another program".into()); }
        let d = &g.dev;
        let ty = vk::ExternalMemoryHandleTypeFlags::OPAQUE_WIN32;
        let win = ash::khr::external_memory_win32::Device::new(&g.instance, d);
        unsafe {
            let (mut images, mut handles, mut bytes) = (vec![], vec![], [0; 2]);
            for i in 0..SLOTS * 3 {
                let format = if i < SLOTS * 2 { vk::Format::R8G8B8A8_UNORM } else { vk::Format::R32_SFLOAT };
                let mut ext = vk::ExternalMemoryImageCreateInfo::default().handle_types(ty);
                let ci = vk::ImageCreateInfo::default().image_type(vk::ImageType::TYPE_2D).format(format).extent(vk::Extent3D { width: w, height: h, depth: 1 }).mip_levels(1).array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1).tiling(vk::ImageTiling::OPTIMAL)
                    // what OpenGL may do with it
                    .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::STORAGE).push_next(&mut ext);
                let raw = d.create_image(&ci, None).ctx("shared image")?;
                let req = d.get_image_memory_requirements(raw);
                let kind = (0..g.mem.memory_type_count).find(|&t| req.memory_type_bits >> t & 1 == 1 && g.mem.memory_types[t as usize].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)).ok_or("no memory for shared images")?;
                let name: Vec<u16> = format!("{NAME}{generation}_{i}\0").encode_utf16().collect();
                let mut nt = vk::ExportMemoryWin32HandleInfoKHR { dw_access: 0x1000_0000, name: name.as_ptr(), ..Default::default() };
                let mut ex = vk::ExportMemoryAllocateInfo::default().handle_types(ty);
                let mut own = vk::MemoryDedicatedAllocateInfo::default().image(raw);
                let mem = d.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(kind).push_next(&mut nt).push_next(&mut ex).push_next(&mut own), None).ctx("shared memory")?;
                d.bind_image_memory(raw, mem, 0).ctx("shared image")?;
                handles.push(win.get_memory_win32_handle(&vk::MemoryGetWin32HandleInfoKHR::default().memory(mem).handle_type(ty)).ctx("share handle")?);
                images.push((raw, mem, g.view(raw, format, 0, 1, None)?));
                bytes[i / (SLOTS * 2)] = req.size;
            }
            let sampler = d.create_sampler(&vk::SamplerCreateInfo::default().mag_filter(vk::Filter::LINEAR).min_filter(vk::Filter::LINEAR).address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE).address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE), None).ctx("sampler")?;
            use vk::DescriptorType as T;
            let kind = [T::SAMPLED_IMAGE, T::SAMPLED_IMAGE, T::SAMPLER, T::SAMPLED_IMAGE];
            let b: Vec<_> = (0..4).map(|i| vk::DescriptorSetLayoutBinding::default().binding(i as u32).descriptor_count(1).descriptor_type(kind[i]).stage_flags(vk::ShaderStageFlags::FRAGMENT)).collect();
            let set_layout = d.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&b), None).ctx("set layout")?;
            let pc = [vk::PushConstantRange { stage_flags: vk::ShaderStageFlags::FRAGMENT, offset: 0, size: 48 }];
            let layout = d.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&[frame, set_layout]).push_constant_ranges(&pc), None).ctx("pipeline layout")?;
            let n = SLOTS as u32;
            let sizes = [vk::DescriptorPoolSize { ty: T::SAMPLED_IMAGE, descriptor_count: 3 * n }, vk::DescriptorPoolSize { ty: T::SAMPLER, descriptor_count: n }];
            let pool = d.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(n).pool_sizes(&sizes), None).ctx("descriptor pool")?;
            let sets = d.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&[set_layout; SLOTS])).ctx("sets")?;
            for (s, set) in sets.iter().enumerate() {
                let i = [s * 2, s * 2 + 1, SLOTS * 2 + s].map(|n| [vk::DescriptorImageInfo::default().image_view(images[n].2).image_layout(vk::ImageLayout::GENERAL)]);
                let sm = [vk::DescriptorImageInfo::default().sampler(sampler)];
                let wr = |b: u32, i| vk::WriteDescriptorSet::default().dst_set(*set).dst_binding(b).descriptor_type(kind[b as usize]).image_info(i);
                d.update_descriptor_sets(&[wr(0, &i[0]), wr(1, &i[1]), wr(2, &sm), wr(3, &i[2])], &[]);
            }
            let pipe = pipeline(d, layout, format, c"fs", false)?;
            let inside = pipeline(d, layout, format, c"fs_inside", true)?;
            Ok(Companion { images, handles, size: (w, h), bytes, sampler, set_layout, layout, pool, sets, pipe, inside, fresh: true })
        }
    }

    /// Once, outside of rendering: empty images in the layout both programs use.
    pub unsafe fn prepare(&mut self, d: &ash::Device, c: vk::CommandBuffer) {
        if !std::mem::take(&mut self.fresh) { return; }
        let range = vk::ImageSubresourceRange { aspect_mask: vk::ImageAspectFlags::COLOR, base_mip_level: 0, level_count: 1, base_array_layer: 0, layer_count: 1 };
        let b: Vec<_> = self.images.iter().map(|i| vk::ImageMemoryBarrier2::default().image(i.0).old_layout(vk::ImageLayout::UNDEFINED).new_layout(vk::ImageLayout::GENERAL)
            .src_stage_mask(vk::PipelineStageFlags2::NONE).dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS).dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE).subresource_range(range)).collect();
        d.cmd_pipeline_barrier2(c, &vk::DependencyInfo::default().image_memory_barriers(&b));
        for i in &self.images { d.cmd_clear_color_image(c, i.0, vk::ImageLayout::GENERAL, &vk::ClearColorValue::default(), &[range]); }
        let m = [vk::MemoryBarrier2::default().src_stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER).src_access_mask(vk::AccessFlags2::TRANSFER_WRITE).dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER).dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)];
        d.cmd_pipeline_barrier2(c, &vk::DependencyInfo::default().memory_barriers(&m));
    }
    /// `inside`: what stands in the world (mobs, chests, particles), tested against our depth, before water and glass.
    /// Otherwise the rest, last thing in the frame's rendering.
    pub unsafe fn draw(&self, d: &ash::Device, c: vk::CommandBuffer, frame: vk::DescriptorSet, s: Shown, inside: bool) {
        if inside && s.camera.is_none() { return; }
        let mut then = [[0f32; 4]; 3];
        if let Some(cam) = s.camera {
            let v = view(&cam, self.size.0, self.size.1);
            then = [(v.right / v.tan[0]).extend(0.0).into(), (v.up / v.tan[1]).extend(0.0).into(), v.fwd.extend(1.0).into()];
        }
        d.cmd_bind_pipeline(c, vk::PipelineBindPoint::GRAPHICS, if inside { self.inside } else { self.pipe });
        d.cmd_bind_descriptor_sets(c, vk::PipelineBindPoint::GRAPHICS, self.layout, 0, &[frame, self.sets[s.slot % SLOTS]], &[]);
        d.cmd_push_constants(c, self.layout, vk::ShaderStageFlags::FRAGMENT, 0, bytemuck::cast_slice(&then));
        d.cmd_draw(c, 3, 1, 0, 0);
    }
    /// # Safety: the GPU no longer uses it.
    pub unsafe fn free(&self, d: &ash::Device) {
        d.destroy_pipeline(self.pipe, None);
        d.destroy_pipeline(self.inside, None);
        d.destroy_descriptor_pool(self.pool, None);
        d.destroy_pipeline_layout(self.layout, None);
        d.destroy_descriptor_set_layout(self.set_layout, None);
        d.destroy_sampler(self.sampler, None);
        for i in &self.images { d.destroy_image_view(i.2, None); d.destroy_image(i.0, None); d.free_memory(i.1, None); }
        for h in &self.handles { close(*h); }
    }
}
#[cfg(windows)]
unsafe fn close(h: vk::HANDLE) {
    #[link(name = "kernel32")]
    extern "system" { fn CloseHandle(h: isize) -> i32; }
    CloseHandle(h);
}
#[cfg(not(windows))]
unsafe fn close(_: vk::HANDLE) {}

unsafe fn pipeline(d: &ash::Device, layout: vk::PipelineLayout, format: vk::Format, fs: &std::ffi::CStr, inside: bool) -> Res<vk::Pipeline> {
    let code = ash::util::read_spv(&mut std::io::Cursor::new(&include_bytes!(concat!(env!("OUT_DIR"), "/companion.spv"))[..])).ctx("shader")?;
    let m = d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None).ctx("shader module")?;
    let stages = [(vk::ShaderStageFlags::VERTEX, c"vs"), (vk::ShaderStageFlags::FRAGMENT, fs)].map(|(s, n)| vk::PipelineShaderStageCreateInfo::default().stage(s).module(m).name(n));
    let vi = vk::PipelineVertexInputStateCreateInfo::default();
    let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let vp = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
    let rs = vk::PipelineRasterizationStateCreateInfo::default().polygon_mode(vk::PolygonMode::FILL).line_width(1.0).cull_mode(vk::CullModeFlags::NONE);
    let ms = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let ds = vk::PipelineDepthStencilStateCreateInfo::default().depth_test_enable(inside).depth_write_enable(inside).depth_compare_op(vk::CompareOp::GREATER_OR_EQUAL);
    let f = vk::BlendFactor::ONE_MINUS_SRC_ALPHA;
    let a = [vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA).blend_enable(true)
        .src_color_blend_factor(vk::BlendFactor::ONE).dst_color_blend_factor(f).src_alpha_blend_factor(vk::BlendFactor::ONE).dst_alpha_blend_factor(f)];
    let cb = vk::PipelineColorBlendStateCreateInfo::default().attachments(&a);
    let dy = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dy = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dy);
    let fs = [format];
    let mut r = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&fs).depth_attachment_format(vk::Format::D32_SFLOAT);
    let ci = vk::GraphicsPipelineCreateInfo::default().stages(&stages).vertex_input_state(&vi).input_assembly_state(&ia).viewport_state(&vp).rasterization_state(&rs).multisample_state(&ms)
        .depth_stencil_state(&ds).color_blend_state(&cb).dynamic_state(&dy).layout(layout).push_next(&mut r);
    let p = d.create_graphics_pipelines(vk::PipelineCache::null(), &[ci], None).map(|p| p[0]).map_err(|e| format!("companion pipeline: {:?}", e.1));
    d.destroy_shader_module(m, None);
    p
}

//! Raw Vulkan renderer. The GPU decides what is drawn: the CPU cost of a frame does not depend on the number of sections.
//! Conventions: camera angles in degrees like Minecraft, colours in display (gamma) space like Minecraft.
mod alloc;
mod companion;
mod gpu;
mod math;
mod overlay;
mod pack;
mod renderer;
mod textures;
mod upload;

pub use companion::{Air, Shown};
pub use gpu::VALIDATION_MESSAGES;
pub use math::NEAR;
pub use overlay::{rgba, Overlay, Paint, WHITE};
pub use renderer::{Options, Present, Renderer, Times};
pub use upload::Uploader;

/// Borderless fullscreen on the monitor the window is on.
pub fn set_borderless(w: &winit::window::Window, on: bool) {
    w.set_fullscreen(on.then_some(winit::window::Fullscreen::Borderless(None)));
}
/// Smooth zoom: call every frame with the field of view you want to reach; `speed` ~ 12 settles in a quarter of a second.
pub fn ease_fov(now: f32, target: f32, seconds: f32, speed: f32) -> f32 { target + (now - target) * (-speed * seconds).exp() }

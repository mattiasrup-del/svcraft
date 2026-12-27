struct Frame {
    view_proj: mat4x4<f32>,
    planes: array<vec4<f32>, 4>,
    right: vec4<f32>,      // w: fog start
    up: vec4<f32>,         // w: fog end
    fwd: vec4<f32>,        // w: near plane
    cam_sec: vec4<i32>,    // w: number of section slots in use
    cam_frac: vec4<f32>,   // w: gamma
    sky: vec4<f32>,        // w: sky light 0..1
    fog: vec4<f32>,        // w: ambient light (the Nether 0.1)
    screen: vec4<f32>,     // width, height, 1/width, 1/height
    hiz: vec4<u32>,        // width, height, levels, flags (1 = occlusion on)
    caps: vec4<u32>,       // draws per region, translucent sections, sorted quads, sort jobs
    lights: array<vec4<f32>, 8>, // relative to the camera; w: level 0..15
    misc: vec4<u32>,       // number of lights, flat shading (the Nether), 1 = near, light_table and sky_end come from Minecraft
    near: vec4<f32>,       // fog around the eye (water, lava, blindness): start, end; where the sky is all fog; how strong fog gets
    table: array<vec4<u32>, 64>, // Minecraft's own light picture, sky * 16 + block, RGBA8
};
struct Section {
    pos: vec3<i32>,
    base: u32,                 // first 16-byte unit in the geometry buffer
    b0: u32, b1: u32, b2: u32, // bounds, 6 x u16, 1/2048 block, minus 8: min x,y | min z, max x | max y,z
    models: u32,               // quads
    c0: vec4<u32>, c1: vec2<u32>, // faces per direction: solid in the low half, cutout in the high half
    trans: u32,                // quads
    flags: u32,                // 1 = translucent quads need sorting, 2 = slot has a new owner
};
@group(0) @binding(0) var<uniform> frame: Frame;

fn bounds_min(s: Section) -> vec3<f32> {
    return vec3<f32>(f32(s.b0 & 0xffffu), f32(s.b0 >> 16u), f32(s.b1 & 0xffffu)) / 2048.0 - 8.0;
}
fn bounds_max(s: Section) -> vec3<f32> {
    return vec3<f32>(f32(s.b1 >> 16u), f32(s.b2 & 0xffffu), f32(s.b2 >> 16u)) / 2048.0 - 8.0;
}
// Section corner relative to the camera.
fn origin(s: Section) -> vec3<f32> {
    return vec3<f32>((s.pos - frame.cam_sec.xyz) * 16) - frame.cam_frac.xyz;
}
fn faces(s: Section, d: u32) -> u32 { return select(s.c1[d & 1u], s.c0[d & 3u], d < 4u); }
fn trans_base(s: Section) -> u32 {
    var n = 0u;
    for (var d = 0u; d < 6u; d++) { let c = faces(s, d); n += (c & 0xffffu) + (c >> 16u); }
    return s.base + n + s.models * 4u;
}

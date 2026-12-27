// The picture of a second program (Minecraft with its mods) over ours: layer 0 was drawn into the world and turns with the camera, layer 1 is hand, HUD and menus.
struct Then { right: vec4<f32>, up: vec4<f32>, fwd: vec4<f32> }; // the camera layer 0 was drawn with; right and up divided by the half width and height; fwd.w: 1 = layer 0 is there
var<immediate> then: Then;
@group(1) @binding(0) var world: texture_2d<f32>;
@group(1) @binding(1) var hud: texture_2d<f32>;
@group(1) @binding(2) var smooth_: sampler;
@group(1) @binding(3) var near_: texture_2d<f32>; // 1 / distance along the view, 0 = no distance
struct V { @builtin(position) pos: vec4<f32>, @location(0) dir: vec3<f32>, @location(1) uv: vec2<f32> };
@vertex
fn vs(@builtin(vertex_index) i: u32) -> V {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    var o: V;
    o.pos = vec4<f32>(p, 0.0, 1.0);
    o.dir = frame.fwd.xyz + frame.right.xyz * p.x + frame.up.xyz * p.y;
    o.uv = p * 0.5 + 0.5; // OpenGL images start at the bottom
    return o;
}
/// xy = place in layer 0, z = how long the ray is along the old view direction; z = 0: not in the picture.
fn before(dir: vec3<f32>) -> vec3<f32> {
    let z = dot(then.fwd.xyz, dir);
    let q = vec2<f32>(dot(then.right.xyz, dir), dot(then.up.xyz, dir)) / max(z, 1e-4) * 0.5 + 0.5;
    let inside = z > 0.0 && all(q >= vec2<f32>(0.0)) && all(q <= vec2<f32>(1.0)) && then.fwd.w > 0.5;
    return vec3<f32>(q, select(0.0, z, inside));
}
/// The nearest of the four pixels the smoothed colour is made of. Any pixel with a colour from something with a distance has one here,
/// so nothing that belongs behind a wall can leak out at its edges.
fn nearest(q: vec2<f32>) -> f32 {
    let size = vec2<i32>(textureDimensions(near_));
    let p = vec2<i32>(floor(q * vec2<f32>(size) - 0.5));
    let top = size - 1;
    let zero = vec2<i32>(0);
    let a = textureLoad(near_, clamp(p, zero, top), 0).r;
    let b = textureLoad(near_, clamp(p + vec2<i32>(1, 0), zero, top), 0).r;
    let c = textureLoad(near_, clamp(p + vec2<i32>(0, 1), zero, top), 0).r;
    let d = textureLoad(near_, clamp(p + vec2<i32>(1, 1), zero, top), 0).r;
    return max(max(a, b), max(c, d));
}
struct Inside { @location(0) color: vec4<f32>, @builtin(frag_depth) depth: f32 };
/// What stands in the world, with its distance.
@fragment
fn fs_inside(v: V) -> Inside {
    let q = before(v.dir);
    var o: Inside;
    let n = select(0.0, nearest(q.xy), q.z > 0.0);
    o.color = textureSampleLevel(world, smooth_, q.xy, 0.0);
    if n <= 0.0 || o.color.a < 0.004 { discard; }
    // v.dir is one block long along today's view direction. 3 cm nearer: outlines, cracks and frames lie flat on our blocks.
    let distance = max(1.0 / (n * q.z) - 0.03, 0.05);
    o.depth = 0.05 / distance; // NEAR / distance, as in math.rs
    return o;
}
/// The rest: what Minecraft itself draws through walls (some name tags, mods' markers), then hand, HUD and menus.
@fragment
fn fs(v: V) -> @location(0) vec4<f32> {
    let q = before(v.dir);
    let through = q.z > 0.0 && nearest(q.xy) <= 0.0;
    let a = select(vec4<f32>(0.0), textureSampleLevel(world, smooth_, q.xy, 0.0), through);
    let b = textureSampleLevel(hud, smooth_, v.uv, 0.0);
    return b + a * (1.0 - b.a); // colours already multiplied by alpha
}

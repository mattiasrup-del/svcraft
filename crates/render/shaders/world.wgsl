@group(0) @binding(1) var<storage, read> geo: array<vec4<u32>>;
@group(0) @binding(2) var<storage, read> sections: array<Section>;
@group(0) @binding(8) var<storage, read> sorted: array<u32>;
@group(0) @binding(11) var tex: texture_2d_array<f32>;
@group(0) @binding(12) var samp: sampler;

struct V {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>, // w: fog amount
    @location(2) @interpolate(flat) layer: u32,
};

fn rgb565(c: u32) -> vec3<f32> {
    return vec3<f32>(f32(c >> 11u) / 31.0, f32((c >> 5u) & 63u) / 63.0, f32(c & 31u) / 31.0);
}
fn entry(block: u32, sky: u32) -> vec3<f32> {
    let i = sky * 16u + block;
    return unpack4x8unorm(frame.table[i >> 2u][i & 3u]).rgb;
}
/// Minecraft's own answer: time of day, gamma, night vision, darkness, dimension are all in it.
fn from_table(block: f32, sky: f32) -> vec3<f32> {
    let b = clamp(block, 0.0, 1.0) * 15.0; let s = clamp(sky, 0.0, 1.0) * 15.0;
    let b0 = u32(b); let s0 = u32(s); let b1 = min(b0 + 1u, 15u); let s1 = min(s0 + 1u, 15u);
    return mix(mix(entry(b0, s0), entry(b1, s0), fract(b)), mix(entry(b0, s1), entry(b1, s1), fract(b)), fract(s));
}
// block and sky light 0..1 -> colour
fn light(baked: f32, sky: f32, p: vec3<f32>) -> vec3<f32> {
    var block = baked;
    for (var i = 0u; i < frame.misc.x; i++) {
        let s = frame.lights[i];
        block = max(block, (s.w - distance(p, s.xyz)) / 15.0); // one level less per block, like placed lights
    }
    if (frame.misc.z != 0u) { return from_table(block, sky); }
    let b0 = block / (4.0 - 3.0 * block);
    let b = b0 + frame.fog.w * (1.0 - b0); // the dimension's ambient light, as the game mixes it in
    let s = sky / (4.0 - 3.0 * sky) * frame.sky.w;
    let torch = b * vec3<f32>(1.0, mix(0.72, 1.0, b), mix(0.45, 1.0, b * b));
    let day = s * mix(vec3<f32>(0.62, 0.68, 1.0), vec3<f32>(1.0), frame.sky.w);
    let c = clamp((torch * 1.4 + day) * 0.96 + 0.04, vec3<f32>(0.0), vec3<f32>(1.0));
    let inv = 1.0 - c;
    // gamma above 1 keeps going up to full brightness everywhere ("fullbright")
    return clamp(mix(c, 1.0 - inv * inv * inv * inv, frame.cam_frac.w), vec3<f32>(0.0), vec3<f32>(1.0));
}
fn fog(p: vec3<f32>) -> f32 {
    let d = max(length(p.xz), abs(p.y));
    let far = clamp((d - frame.right.w) / max(frame.up.w - frame.right.w, 0.001), 0.0, 1.0);
    if (frame.misc.z == 0u) { return far; }
    return max(far, clamp((length(p) - frame.near.x) / max(frame.near.y - frame.near.x, 0.001), 0.0, 1.0)) * frame.near.w;
}

@vertex
fn vs_cube(@builtin(vertex_index) vi: u32, @builtin(instance_index) slot: u32) -> V {
    let f = geo[vi >> 2u];
    let c = (vi + ((f.x >> 18u) & 1u)) & 3u;
    let dir = (f.x >> 12u) & 7u;
    // 3 bits (x, y, z) for each of the 4 corners; order from docs/CONTRACT.md
    var table = array<u32, 8>(
        (4u) | (0u << 3u) | (1u << 6u) | (5u << 9u),
        (2u) | (6u << 3u) | (7u << 6u) | (3u << 9u),
        (3u) | (1u << 3u) | (0u << 6u) | (2u << 9u),
        (6u) | (4u << 3u) | (5u << 6u) | (7u << 9u),
        (2u) | (0u << 3u) | (4u << 6u) | (6u << 9u),
        (7u) | (5u << 3u) | (1u << 6u) | (3u << 9u), 0u, 0u);
    let bits = table[dir] >> (c * 3u);
    let cell = vec3<u32>((f.x & 15u) + (bits & 1u), ((f.x >> 4u) & 15u) + ((bits >> 1u) & 1u), ((f.x >> 8u) & 15u) + ((bits >> 2u) & 1u));
    // whole numbers until the last step: neighbouring sections land on the same float, no pinholes
    let p = vec3<f32>((sections[slot].pos - frame.cam_sec.xyz) * 16 + vec3<i32>(cell)) - frame.cam_frac.xyz;

    let uc = (c + ((f.x >> 15u) & 3u)) & 3u;
    var uv = vec2<f32>(f32(uc >> 1u), f32((uc ^ (uc >> 1u)) & 1u));
    if (((f.x >> 17u) & 1u) != 0u) { uv.x = 1.0 - uv.x; }

    var shades = array<f32, 6>(0.5, 1.0, 0.8, 0.8, 0.6, 0.6);
    if (frame.misc.y != 0u) { shades[0] = 0.9; shades[1] = 0.9; }
    let ao = 0.4 + 0.2 * f32((f.w >> (c * 2u)) & 3u);
    let l = f.z >> (c * 8u);
    let tint = f.y >> 16u;
    var col = light(f32(l & 15u) / 15.0, f32((l >> 4u) & 15u) / 15.0, p) * shades[dir] * ao;
    if (tint != 0xffffu) { col *= rgb565(tint); }
    var o: V;
    o.pos = frame.view_proj * vec4<f32>(p, 1.0);
    o.uv = uv;
    o.color = vec4<f32>(col, fog(p));
    o.layer = f.y & 0xffffu;
    return o;
}

fn model(at: u32, slot: u32) -> V {
    let v = geo[at];
    let q = vec3<f32>(f32(v.x & 0xffffu), f32(v.x >> 16u), f32(v.y & 0xffffu)) / 2048.0 - 8.0;
    let p = vec3<f32>((sections[slot].pos - frame.cam_sec.xyz) * 16) + q - frame.cam_frac.xyz;
    let l = v.w >> 16u;
    var o: V;
    o.pos = frame.view_proj * vec4<f32>(p, 1.0);
    o.uv = vec2<f32>(f32(v.z & 0xffffu), f32(v.z >> 16u)) / 65535.0;
    o.color = vec4<f32>(rgb565(v.w & 0xffffu) * light(min(f32(l & 255u) / 240.0, 1.0), min(f32(l >> 8u) / 240.0, 1.0), p), fog(p));
    o.layer = v.y >> 16u;
    return o;
}
@vertex
fn vs_model(@builtin(vertex_index) vi: u32, @builtin(instance_index) slot: u32) -> V { return model(vi, slot); }
@vertex
fn vs_trans(@builtin(vertex_index) vi: u32, @builtin(instance_index) inst: u32) -> V {
    var at = vi;
    if ((inst & 0x80000000u) != 0u) { at = sorted[vi >> 2u] + (vi & 3u); }
    return model(at, inst & 0x7fffffffu);
}

@fragment
fn fs_solid(v: V) -> @location(0) vec4<f32> {
    let t = textureSample(tex, samp, v.uv, v.layer).rgb * v.color.rgb;
    return vec4<f32>(mix(t, frame.fog.rgb, v.color.w), 1.0);
}
@fragment
fn fs_cutout(v: V) -> @location(0) vec4<f32> {
    let t = textureSample(tex, samp, v.uv, v.layer);
    if (t.a < 0.5) { discard; }
    return vec4<f32>(mix(t.rgb * v.color.rgb, frame.fog.rgb, v.color.w), 1.0);
}
@fragment
fn fs_trans(v: V) -> @location(0) vec4<f32> {
    let t = textureSample(tex, samp, v.uv, v.layer);
    return vec4<f32>(mix(t.rgb * v.color.rgb, frame.fog.rgb, v.color.w), t.a);
}

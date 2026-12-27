// 2D: rectangles (rounded, textured), 5x7 text and lines in pixels. 3D: quads and lines in the world.
struct Quad {
    a: vec2<f32>, u: vec2<f32>, v: vec2<f32>, uv0: vec2<f32>, uv1: vec2<f32>, // corner, two edges, texture corners
    radius: f32,
    color: u32,
    clip: vec4<f32>,
    mode: u32, // 0 plain, 1 glyph (bits in lo, hi), 2 block texture layer lo, 3 canvas lo
    lo: u32, hi: u32, pad: u32,
};
struct WQuad { p0: vec3<f32>, color: u32, p1: vec3<f32>, layer: u32, p2: vec3<f32>, kind: u32, p3: vec3<f32>, width: f32 };
@group(0) @binding(13) var<storage, read> quads: array<Quad>;
@group(0) @binding(16) var<storage, read> wquads: array<WQuad>;
@group(0) @binding(11) var tex: texture_2d_array<f32>;
@group(0) @binding(12) var samp: sampler;
@group(0) @binding(15) var canvas: texture_2d_array<f32>;
struct V {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) q: u32,
};
fn corner(k: u32) -> vec2<f32> {
    return vec2<f32>(select(0.0, 1.0, k == 1u || k == 2u || k == 4u), select(0.0, 1.0, k == 2u || k == 4u || k == 5u));
}
@vertex
fn vs(@builtin(vertex_index) i: u32) -> V {
    let q = quads[i / 6u];
    let uv = corner(i % 6u);
    let p = q.a + q.u * uv.x + q.v * uv.y;
    var o: V;
    o.pos = vec4<f32>(p.x * frame.screen.z * 2.0 - 1.0, 1.0 - p.y * frame.screen.w * 2.0, 0.0, 1.0);
    o.uv = uv;
    o.q = i / 6u;
    return o;
}
@fragment
fn fs(v: V) -> @location(0) vec4<f32> {
    let q = quads[v.q];
    let t = mix(q.uv0, q.uv1, v.uv);
    let block = textureSampleLevel(tex, samp, t, q.lo, 0.0);
    let map = textureSampleLevel(canvas, samp, t, q.lo, 0.0);
    if (any(v.pos.xy < q.clip.xy) || any(v.pos.xy >= q.clip.zw)) { discard; }
    var c = unpack4x8unorm(q.color);
    if (q.mode == 1u) {
        let g = min(vec2<u32>(v.uv * vec2<f32>(5.0, 7.0)), vec2<u32>(4u, 6u));
        let bit = g.y * 5u + g.x;
        if (((select(q.hi, q.lo, bit < 32u) >> (bit & 31u)) & 1u) == 0u) { discard; }
    } else if (q.mode == 2u) { c *= block; } else if (q.mode == 3u) { c *= map; }
    if (q.radius > 0.0) {
        let size = vec2<f32>(length(q.u), length(q.v));
        let d = abs(v.uv - 0.5) * size - size * 0.5 + q.radius;
        c.a *= clamp(q.radius - length(max(d, vec2<f32>(0.0))) + 0.5, 0.0, 1.0);
    }
    return c;
}

@vertex
fn vs_world(@builtin(vertex_index) i: u32) -> V {
    let q = wquads[i / 6u];
    let uv = corner(i % 6u);
    var o: V;
    o.uv = uv;
    o.q = i / 6u;
    if (q.kind == 1u) {
        // line of a fixed width in pixels; the part behind the camera is cut off first
        var a = frame.view_proj * vec4<f32>(q.p0, 1.0);
        var b = frame.view_proj * vec4<f32>(q.p1, 1.0);
        let n = frame.fwd.w;
        if (a.w < n && b.w < n) { o.pos = vec4<f32>(0.0, 0.0, 0.0, 1.0); return o; }
        if (a.w < n) { a = mix(a, b, (n - a.w) / (b.w - a.w)); }
        if (b.w < n) { b = mix(b, a, (n - b.w) / (a.w - b.w)); }
        let d = (b.xy / b.w - a.xy / a.w) * frame.screen.xy;
        let l = max(length(d), 1e-6);
        let side = vec2<f32>(-d.y, d.x) / l * q.width * frame.screen.zw;
        let e = select(a, b, uv.x > 0.5);
        o.pos = vec4<f32>(e.xy + side * (uv.y * 2.0 - 1.0) * e.w, e.z, e.w);
    } else {
        let p = select(select(q.p0, q.p1, uv.y > 0.5), select(q.p3, q.p2, uv.y > 0.5), uv.x > 0.5);
        o.pos = frame.view_proj * vec4<f32>(p, 1.0);
    }
    o.pos.z *= 1.0005; // a hair in front of the block it lies on
    return o;
}
@fragment
fn fs_world(v: V) -> @location(0) vec4<f32> {
    let q = wquads[v.q];
    var c = unpack4x8unorm(q.color);
    let t = textureSample(tex, samp, v.uv, q.layer & 0xffffu);
    if (q.layer != 0xffffffffu) { c *= t; }
    if (c.a < 0.004) { discard; }
    return c;
}

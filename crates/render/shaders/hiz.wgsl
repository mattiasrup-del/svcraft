// Farthest-depth pyramid, four levels per dispatch. Level 0 is half the screen, padded to a power of two, so a
// texel of level L covers exactly 2^(L+1) x 2^(L+1) pixels and the test in cull.wgsl never misses one.
@group(1) @binding(0) var src: texture_2d<f32>;
@group(1) @binding(1) var out0: texture_storage_2d<r32float, write>;
@group(1) @binding(2) var out1: texture_storage_2d<r32float, write>;
@group(1) @binding(3) var out2: texture_storage_2d<r32float, write>;
@group(1) @binding(4) var out3: texture_storage_2d<r32float, write>;
struct Pc { size: vec2<u32>, levels: u32 };
var<immediate> pc: Pc;
var<workgroup> m: array<f32, 64>;

fn at(p: vec2<u32>) -> f32 {
    if (p.x >= pc.size.x || p.y >= pc.size.y) { return 1.0; }
    return textureLoad(src, p, 0).x;
}
fn four(i: u32, step: u32) -> f32 {
    return min(min(m[i], m[i + step]), min(m[i + 8u * step], m[i + 9u * step]));
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_id) l: vec3<u32>, @builtin(local_invocation_index) i: u32) {
    let p = id.xy * 2u;
    let v = min(min(at(p), at(p + vec2<u32>(1u, 0u))), min(at(p + vec2<u32>(0u, 1u)), at(p + vec2<u32>(1u, 1u))));
    textureStore(out0, id.xy, vec4<f32>(v));
    m[i] = v;
    workgroupBarrier();
    if (pc.levels > 1u && ((l.x | l.y) & 1u) == 0u) {
        let w = four(i, 1u);
        textureStore(out1, id.xy >> vec2<u32>(1u), vec4<f32>(w));
        m[i] = w;
    }
    workgroupBarrier();
    if (pc.levels > 2u && ((l.x | l.y) & 3u) == 0u) {
        let w = four(i, 2u);
        textureStore(out2, id.xy >> vec2<u32>(2u), vec4<f32>(w));
        m[i] = w;
    }
    workgroupBarrier();
    if (pc.levels > 3u && i == 0u) {
        textureStore(out3, id.xy >> vec2<u32>(3u), vec4<f32>(four(0u, 4u)));
    }
}

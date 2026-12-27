// Phase 0: sections that were visible last time. Phase 1: everything else against the depth pyramid of phase 0.
@group(0) @binding(2) var<storage, read> sections: array<Section>;
@group(0) @binding(3) var<storage, read_write> vis: array<u32>;
@group(0) @binding(4) var<storage, read_write> cmds: array<u32>;
@group(0) @binding(5) var<storage, read_write> counts: array<atomic<u32>>;
@group(0) @binding(6) var<storage, read_write> tlist: array<vec2<u32>>;
@group(0) @binding(14) var hiz: texture_2d<f32>;
struct Pc { phase: u32 };
var<immediate> pc: Pc;

const C_TRANS = 24u;
const C_OVERFLOW = 27u;
const C_DRAWN = 28u;
const C_QUADS = 29u;
const C_TOTAL = 30u;
const C_OCCLUDED = 31u;
const C_HIST = 64u;

fn emit(kind: u32, bin: u32, quads: u32, first_vertex: u32, slot: u32) {
    let region = pc.phase * 12u + kind * 4u + bin;
    let i = atomicAdd(&counts[region], 1u);
    if (i >= frame.caps.x) { atomicAdd(&counts[C_OVERFLOW], 1u); return; }
    let at = (region * frame.caps.x + i) * 5u;
    cmds[at] = quads * 6u;
    cmds[at + 1u] = 1u;
    cmds[at + 2u] = 0u;
    cmds[at + 3u] = first_vertex;
    cmds[at + 4u] = slot;
    atomicAdd(&counts[C_QUADS], quads);
}

fn occluded(lo: vec3<f32>, hi: vec3<f32>) -> bool {
    var mn = vec2<f32>(1e9);
    var mx = vec2<f32>(-1e9);
    var wmin = 1e9;
    for (var i = 0u; i < 8u; i++) {
        let p = select(lo, hi, vec3<bool>((i & 1u) != 0u, (i & 2u) != 0u, (i & 4u) != 0u));
        let c = frame.view_proj * vec4<f32>(p, 1.0);
        if (c.w <= frame.fwd.w) { return false; }
        let q = c.xy / c.w;
        mn = min(mn, q);
        mx = max(mx, q);
        wmin = min(wmin, c.w);
    }
    let size = frame.screen.xy;
    let a = vec2<f32>(mn.x * 0.5 + 0.5, 0.5 - mx.y * 0.5) * size;
    let b = vec2<f32>(mx.x * 0.5 + 0.5, 0.5 - mn.y * 0.5) * size;
    let p0 = vec2<u32>(clamp(a, vec2<f32>(0.0), size - 1.0));
    let p1 = vec2<u32>(clamp(b, vec2<f32>(0.0), size - 1.0));
    var level = 0u;
    loop {
        let span = (p1 >> vec2<u32>(level + 1u)) - (p0 >> vec2<u32>(level + 1u));
        if (max(span.x, span.y) <= 3u || level + 1u >= frame.hiz.z) { break; }
        level++;
    }
    let t0 = p0 >> vec2<u32>(level + 1u);
    let t1 = p1 >> vec2<u32>(level + 1u);
    let nearest = frame.fwd.w / wmin * 1.0001;
    for (var y = t0.y; y <= t1.y; y++) {
        for (var x = t0.x; x <= t1.x; x++) {
            // reverse Z: the pyramid holds the farthest (smallest) depth; one texel behind the box is enough to see it
            if (textureLoad(hiz, vec2<u32>(x, y), level).x <= nearest) { return false; }
        }
    }
    return true;
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let slot = id.x;
    if (slot >= u32(frame.cam_sec.w)) { return; }
    let s = sections[slot];
    var solid = 0u;
    var cut = 0u;
    for (var d = 0u; d < 6u; d++) { let c = faces(s, d); solid += c & 0xffffu; cut += c >> 16u; }
    if (solid + cut + s.models + s.trans == 0u) { return; }
    if (pc.phase == 0u) {
        atomicAdd(&counts[C_TOTAL], 1u);
        if (vis[slot] == 0u) { return; }
    }

    let o = origin(s);
    let lo = o + bounds_min(s);
    let hi = o + bounds_max(s);
    // fully fogged: same measure as the fog in world.wgsl
    let near_pt = clamp(vec3<f32>(0.0), lo, hi);
    let all = frame.misc.z == 0u || frame.near.w > 0.999;
    if (all && (max(length(near_pt.xz), abs(near_pt.y)) > frame.up.w || frame.misc.z != 0u && length(near_pt) > frame.near.y)) { return; }
    for (var i = 0u; i < 4u; i++) {
        let p = frame.planes[i];
        if (dot(p.xyz, select(lo, hi, p.xyz > vec3<f32>(0.0))) < 0.0) { return; }
    }
    if (dot(frame.fwd.xyz, select(lo, hi, frame.fwd.xyz > vec3<f32>(0.0))) < 0.0) { return; }

    let ds = abs(s.pos - frame.cam_sec.xyz);
    if (pc.phase == 1u) {
        let seen = !((frame.hiz.w & 1u) != 0u && occluded(lo, hi));
        let drawn = vis[slot] != 0u;
        vis[slot] = select(0u, 1u, seen);
        if (!seen) { atomicAdd(&counts[C_OCCLUDED], 1u); return; }
        if (s.trans > 0u) {
            let i = atomicAdd(&counts[C_TRANS], 1u);
            if (i < frame.caps.y) {
                // Steps between sections: a section can only cover one with a larger sum, so this order is exact.
                let dist = min(u32(ds.x + ds.y + ds.z), 511u);
                tlist[i] = vec2<u32>(slot, dist);
                atomicAdd(&counts[C_HIST + dist], 1u);
                atomicAdd(&counts[C_QUADS], s.trans);
            } else { atomicAdd(&counts[C_OVERFLOW], 1u); }
        }
        if (drawn) { return; }
    }
    atomicAdd(&counts[C_DRAWN], 1u);

    let far = max(ds.x, max(ds.y, ds.z));
    let bin = select(select(select(3u, 2u, far < 16), 1u, far < 7), 0u, far < 3);
    // Direction groups that can face the camera (at the origin here).
    var mask = 0u;
    if (lo.y < 0.0) { mask |= 2u; }
    if (hi.y > 0.0) { mask |= 1u; }
    if (lo.z < 0.0) { mask |= 8u; }
    if (hi.z > 0.0) { mask |= 4u; }
    if (lo.x < 0.0) { mask |= 32u; }
    if (hi.x > 0.0) { mask |= 16u; }

    var at = s.base;
    for (var kind = 0u; kind < 2u; kind++) {
        var run = 0u;
        var start = 0u;
        for (var d = 0u; d < 6u; d++) {
            let n = (faces(s, d) >> (kind * 16u)) & 0xffffu;
            if (n > 0u) {
                if ((mask & (1u << d)) != 0u) {
                    if (run == 0u) { start = at; }
                    run += n;
                } else if (run > 0u) {
                    emit(kind, bin, run, start * 4u, slot);
                    run = 0u;
                }
            }
            at += n;
        }
        if (run > 0u) { emit(kind, bin, run, start * 4u, slot); }
    }
    if (s.models > 0u) { emit(2u, bin, s.models, at, slot); }
}

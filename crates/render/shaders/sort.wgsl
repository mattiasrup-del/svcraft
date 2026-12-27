// One workgroup sorts up to 4096 translucent quads of one section, farthest first (bitonic).
@group(0) @binding(1) var<storage, read> geo: array<vec4<u32>>;
@group(0) @binding(2) var<storage, read> sections: array<Section>;
@group(0) @binding(8) var<storage, read_write> sorted: array<u32>;
@group(0) @binding(10) var<storage, read> jobs: array<vec4<u32>>;
var<workgroup> keys: array<u32, 4096>;

fn pos(v: vec4<u32>) -> vec3<f32> {
    return vec3<f32>(f32(v.x & 0xffffu), f32(v.x >> 16u), f32(v.y & 0xffffu)) / 2048.0 - 8.0;
}

@compute @workgroup_size(128)
fn main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let job = jobs[wg.x];
    let n = job.w;
    let o = origin(sections[job.x]);
    // distances inside one section differ by less than 64 blocks
    let near = length(o + 8.0) - 32.0;
    var size = 1u;
    while (size < n) { size <<= 1u; }
    for (var i = li; i < size; i += 128u) {
        var k = 0xffffffffu;
        if (i < n) {
            let a = pos(geo[job.y + i * 4u]);
            let c = pos(geo[job.y + i * 4u + 2u]);
            let d = clamp((length(o + (a + c) * 0.5) - near) / 64.0, 0.0, 1.0);
            k = (u32((1.0 - d) * 1048574.0) << 12u) | i;
        }
        keys[i] = k;
    }
    workgroupBarrier();
    for (var k = 2u; k <= size; k <<= 1u) {
        for (var j = k >> 1u; j > 0u; j >>= 1u) {
            for (var t = li; t < size / 2u; t += 128u) {
                let lo = ((t & ~(j - 1u)) << 1u) | (t & (j - 1u));
                // first step of a merge compares mirrored, so every run is ascending
                var hi = lo + j;
                if (j == k >> 1u) { hi = lo ^ (k - 1u); }
                let a = keys[lo];
                let b = keys[hi];
                if (a > b) { keys[lo] = b; keys[hi] = a; }
            }
            workgroupBarrier();
        }
    }
    for (var i = li; i < n; i += 128u) { sorted[job.z + i] = job.y + (keys[i] & 4095u) * 4u; }
}

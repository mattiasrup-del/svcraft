// Orders the visible translucent sections back to front (counting sort on section steps) and writes their draws.
@group(0) @binding(2) var<storage, read> sections: array<Section>;
@group(0) @binding(5) var<storage, read_write> counts: array<atomic<u32>>;
@group(0) @binding(6) var<storage, read_write> tlist: array<vec2<u32>>;
@group(0) @binding(7) var<storage, read_write> tcmds: array<u32>;
@group(0) @binding(10) var<storage, read_write> jobs: array<vec4<u32>>;

var<workgroup> hist: array<u32, 512>;
var<workgroup> total: u32;

// Reads and writes side by side; only the sum itself is one after the other, in fast local memory.
@compute @workgroup_size(64)
fn prefix(@builtin(local_invocation_index) li: u32) {
    for (var k = li; k < 512u; k += 64u) { hist[k] = atomicLoad(&counts[64u + 511u - k]); }
    workgroupBarrier();
    if (li == 0u) {
        var run = 0u;
        for (var k = 0u; k < 512u; k++) { let n = hist[k]; hist[k] = run; run += n; }
        total = run;
    }
    workgroupBarrier();
    for (var k = li; k < 512u; k += 64u) { atomicStore(&counts[64u + 511u - k], hist[k]); }
    if (li != 0u) { return; }
    let sum = total;
    atomicStore(&counts[24], sum);
    atomicStore(&counts[32], (sum + 63u) / 64u);
    atomicStore(&counts[33], 1u);
    atomicStore(&counts[34], 1u);
    atomicStore(&counts[37], 1u);
    atomicStore(&counts[38], 1u);
}

@compute @workgroup_size(64)
fn scatter(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= atomicLoad(&counts[24])) { return; }
    let e = tlist[id.x];
    let s = sections[e.x];
    let base = trans_base(s);
    var first = base;
    var inst = e.x;
    if ((s.flags & 1u) != 0u) {
        let at = atomicAdd(&counts[26], s.trans);
        let blocks = (s.trans + 4095u) / 4096u;
        if (at + s.trans <= frame.caps.z) {
            let j = atomicAdd(&counts[25], blocks);
            if (j + blocks <= frame.caps.w) {
                for (var b = 0u; b < blocks; b++) {
                    jobs[j + b] = vec4<u32>(e.x, base + b * 16384u, at + b * 4096u, min(s.trans - b * 4096u, 4096u));
                }
                atomicMax(&counts[36], j + blocks);
                first = at * 4u;
                inst = e.x | 0x80000000u;
            }
        }
    }
    let to = atomicAdd(&counts[64u + e.y], 1u) * 5u;
    tcmds[to] = s.trans * 6u;
    tcmds[to + 1u] = 1u;
    tcmds[to + 2u] = 0u;
    tcmds[to + 3u] = first;
    tcmds[to + 4u] = inst;
}

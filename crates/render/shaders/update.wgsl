// Writes the section records that changed this frame into the section table.
struct Write { slot: u32, p0: u32, p1: u32, p2: u32, rec: Section };
@group(0) @binding(2) var<storage, read_write> sections: array<Section>;
@group(0) @binding(3) var<storage, read_write> vis: array<u32>;
@group(0) @binding(9) var<storage, read> writes: array<Write>;
struct Pc { count: u32 };
var<immediate> pc: Pc;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= pc.count) { return; }
    let slot = writes[id.x].slot;
    let rec = writes[id.x].rec;
    sections[slot] = rec;
    if ((rec.flags & 2u) != 0u) { vis[slot] = 0u; }
}

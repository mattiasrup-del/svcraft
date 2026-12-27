struct V { @builtin(position) pos: vec4<f32>, @location(0) dir: vec3<f32> };
@vertex
fn vs(@builtin(vertex_index) i: u32) -> V {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    var o: V;
    o.pos = vec4<f32>(p, 0.0, 1.0); // reverse Z: 0 is infinitely far
    o.dir = frame.fwd.xyz + frame.right.xyz * p.x + frame.up.xyz * p.y;
    return o;
}
@fragment
fn fs(v: V) -> @location(0) vec4<f32> {
    let h = normalize(v.dir).y;
    if (frame.misc.z != 0u) {
        // the game's sky is a flat disc 16 blocks up, 512 wide, in the same fog as the ground
        let d = select(512.0, min(16.0 / max(h, 1e-4), 512.0), h > 0.0);
        let near = clamp((d - frame.near.x) / max(frame.near.y - frame.near.x, 0.001), 0.0, 1.0);
        let f = select(1.0, max(near, clamp(d / max(frame.near.z, 0.001), 0.0, 1.0)) * frame.near.w, h > 0.0);
        return vec4<f32>(mix(frame.sky.rgb, frame.fog.rgb, f), 1.0);
    }
    return vec4<f32>(mix(frame.fog.rgb, frame.sky.rgb, smoothstep(0.0, 0.35, h)), 1.0);
}

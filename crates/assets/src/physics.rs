//! Per state physics: measured from the installed game (dumper/), or a rough guess from the models.
use vc_core::Aabb;

#[derive(Clone, Default)]
pub struct Physics {
    pub emission: u8, pub opacity: u8, pub occludes: u8, pub same_culls: u8,
    pub ao: bool, pub offset: bool, pub collision: Vec<Aabb>,
}

/// data/physics.bin as written by dumper/Dump.java.
pub fn read(bytes: &[u8], states: usize) -> Option<Vec<Physics>> {
    let mut b = bytes;
    let mut take = |n: usize| -> Option<&[u8]> { if b.len() < n { return None; } let (a, r) = b.split_at(n); b = r; Some(a) };
    if take(4)? != b"SVPH" || u32::from_be_bytes(take(4)?.try_into().ok()?) != 1 { return None; }
    if u32::from_be_bytes(take(4)?.try_into().ok()?) as usize != states { return None; }
    (0..states).map(|_| {
        let h = take(6)?;
        let (emission, opacity, occludes, same_culls, flags, n) = (h[0], h[1], h[2], h[3], h[4], h[5]);
        let collision = (0..n).map(|_| {
            let f: Vec<f32> = take(24)?.chunks_exact(4).map(|c| f32::from_be_bytes(c.try_into().unwrap())).collect();
            Some(Aabb { min: [f[0], f[1], f[2]], max: [f[3], f[4], f[5]] })
        }).collect::<Option<Vec<_>>>()?;
        Some(Physics { emission, opacity, occludes, same_culls, ao: flags & 1 != 0, offset: flags & 4 != 0, collision })
    }).collect()
}

/// FALLBACK, not the game's values: guessed from the shape so that the client still runs without the dump.
/// `boxes` are the model's element bounds, `solid_cube` an opaque full cube.
pub fn guess(name: &str, lit: bool, solid_cube: bool, full_cube: bool, boxes: Vec<Aabb>) -> Physics {
    let glassy = name.contains("glass") || name.ends_with("ice") || name == "water";
    let emission = match name {
        "lava" | "glowstone" | "sea_lantern" | "shroomlight" | "jack_o_lantern" | "lantern" | "beacon" | "fire" => 15,
        "torch" | "wall_torch" => 14,
        "soul_lantern" | "soul_torch" | "soul_wall_torch" | "soul_fire" => 10,
        "redstone_lamp" if lit => 15,
        "furnace" | "smoker" | "blast_furnace" if lit => 13,
        _ => 0,
    };
    Physics {
        emission,
        opacity: if solid_cube { 15 } else if name == "water" || name.ends_with("leaves") || name == "cobweb" || name == "ice" { 1 } else { 0 },
        occludes: if solid_cube { 63 } else { 0 },
        same_culls: if glassy { 63 } else { 0 },
        ao: full_cube && !glassy,
        offset: false,
        collision: boxes,
    }
}

//! Simple box geometry for blocks the game draws with a block entity renderer (their block models are empty).
//! Sides are cut out of the entity textures. Looks right from a few blocks away, not an exact copy.
use crate::model::{corners, nearest_dir, normal, spin, Quad};
use crate::textures::{gen_name, gen_size};
use std::collections::BTreeMap;
use vc_core::Dir;

type Props = BTreeMap<String, String>;

#[derive(Clone)]
struct Side { tex: String, w: f32, h: f32, tint: bool }

/// Rectangle (x, y, w, h) of an entity texture that is `base` pixels wide, after `op` (see textures::gen_name).
fn cut(src: &str, base: usize, r: [usize; 4], op: u8) -> Side {
    let (w, h) = gen_size(r, op);
    let (w, h) = if w <= 16 && h <= 16 { (w as f32, h as f32) } else { (16., 16.) };
    Side { tex: gen_name(src, r, op, base), w, h, tint: false }
}

/// The six cuts of a standard model box of size (w, h, d) at texture offset (u, v), in the order
/// [first cap, second cap, left, front, right, back].
fn unwrap(u: usize, v: usize, w: usize, h: usize, d: usize) -> [[usize; 4]; 6] {
    [[u + d, v, w, d], [u + d + w, v, w, d], [u, v + d, d, h], [u + d, v + d, w, h], [u + d + w, v + d, d, h], [u + 2 * d + w, v + d, w, h]]
}

/// sides in Dir order: down, up, north, south, west, east
fn boxed(q: &mut Vec<Quad>, from: [f32; 3], to: [f32; 3], sides: [Option<Side>; 6]) {
    for (d, s) in Dir::ALL.into_iter().zip(sides) {
        let Some(s) = s else { continue };
        let pos = corners(d, from, to);
        if normal(&pos).iter().all(|c| c.abs() < 1e-6) { continue; }
        q.push(Quad { pos, uv: [[0., 0.], [0., s.h], [s.w, s.h], [s.w, 0.]], tex: s.tex, tintindex: s.tint.then_some(0), cull: None, face: d, shade: true });
    }
}

/// Box of a model whose texture is upright (heads, signs, shulkers). `front` is the side the front cut goes to.
fn upright(src: &str, base: usize, r: [[usize; 4]; 6], front: Dir) -> [Option<Side>; 6] {
    let c = |i: usize| Some(cut(src, base, r[i], 0));
    match front {
        Dir::North => [c(1), c(0), c(3), c(5), c(4), c(2)],
        _ => [c(1), c(0), c(5), c(3), c(2), c(4)],
    }
}

fn yaw_of(facing: &str) -> f32 {
    match facing { "west" => 90., "north" => 180., "east" => 270., _ => 0. } // clockwise from south
}

/// Turn about the block's vertical axis, clockwise seen from above.
fn yaw(q: &mut [Quad], deg: f32) {
    let (s, c) = deg.to_radians().sin_cos();
    for quad in q {
        for p in &mut quad.pos {
            let (x, z) = (p[0] - 8., p[2] - 8.);
            *p = [8. + x * c - z * s, p[1], 8. + x * s + z * c];
        }
        quad.face = nearest_dir(normal(&quad.pos));
    }
}

fn set_culls(q: &mut [Quad]) {
    for quad in q {
        let d = quad.face;
        let axis = match d { Dir::Down | Dir::Up => 1, Dir::North | Dir::South => 2, _ => 0 };
        let edge = if d.normal()[axis] > 0 { 16. } else { 0. };
        if quad.pos.iter().all(|p| (p[axis] - edge).abs() < 1e-3) { quad.cull = Some(d); }
    }
}

pub const DYES: [(&str, u32); 16] = [("light_blue", 0x3AB3DA), ("light_gray", 0x9D9D97), ("white", 0xF9FFFE), ("orange", 0xF9801D), ("magenta", 0xC74EBD),
    ("yellow", 0xFED83D), ("lime", 0x80C71F), ("pink", 0xF38BAA), ("gray", 0x474F52), ("cyan", 0x169C9C), ("purple", 0x8932B8), ("blue", 0x3C44AA),
    ("brown", 0x835432), ("green", 0x5E7C16), ("red", 0xB02E26), ("black", 0x1D1D21)];

fn dye_of(name: &str) -> Option<&'static str> { DYES.iter().find(|d| name.starts_with(&format!("{}_", d.0))).map(|d| d.0) }

/// Quads for a block entity block, or None if this block is not one. `name` has no namespace.
pub fn build(name: &str, p: &Props) -> Option<Vec<Quad>> {
    let get = |k: &str| p.get(k).map(String::as_str).unwrap_or("");
    let rotation = get("rotation").parse::<f32>().unwrap_or(0.) * 22.5;
    let mut q = Vec::new();
    if name.ends_with("chest") {
        let kind = get("type");
        let base = if name == "ender_chest" { "ender".to_string() }
            else if name == "trapped_chest" { "trapped".into() }
            else if name == "chest" { "normal".into() }
            else { // [waxed_][exposed_|weathered_|oxidized_]copper_chest
                let age = ["exposed", "weathered", "oxidized"].iter().find(|a| name.contains(*a));
                age.map_or("copper".into(), |a| format!("copper_{a}"))
            };
        let (suffix, x0, x1, w) = match kind {
            "left" => ("_left", 0., 15., 15),
            "right" => ("_right", 1., 16., 15),
            _ => ("", 1., 15., 14),
        };
        let tex = format!("minecraft:entity/chest/{base}{suffix}");
        // chest textures are stored upside down: sides take a half turn and the front is the 4th cut
        let side = |r: [usize; 4]| Some(cut(&tex, 64, r, 3));
        let lid = unwrap(0, 0, w, 5, 14);
        let body = unwrap(0, 19, w, 9, 14);
        // the side joined to the other half is never seen and has no texture
        let outer = |r: [usize; 4], joined: &str| if kind == joined { None } else { side(r) };
        boxed(&mut q, [x0, 9., 1.], [x1, 14., 15.], [None, side(lid[1]), side(lid[3]), side(lid[5]), outer(lid[2], "left"), outer(lid[4], "right")]);
        boxed(&mut q, [x0, 0., 1.], [x1, 9., 15.], [side(body[0]), None, side(body[3]), side(body[5]), outer(body[2], "left"), outer(body[4], "right")]);
        let (lx0, lx1, lw) = match kind { "left" => (0., 1., 1), "right" => (15., 16., 1), _ => (7., 9., 2) };
        let lock = unwrap(0, 0, lw, 4, 1);
        let l = |r: [usize; 4]| Some(cut(&tex, 64, r, 3));
        boxed(&mut q, [lx0, 7., 15.], [lx1, 11., 16.], [l(lock[0]), l(lock[1]), None, l(lock[5]), l(lock[2]), l(lock[4])]);
        yaw(&mut q, yaw_of(get("facing")));
    } else if name.ends_with("_bed") {
        let tex = format!("minecraft:entity/bed/{}", dye_of(name)?);
        let s = |r: [usize; 4], op: u8| Some(cut(&tex, 64, r, op));
        let head = get("part") == "head";
        let v = if head { 6 } else { 28 };
        let end = if head { s([6, 0, 16, 6], 3) } else { s([22, 22, 16, 6], 1) };
        let (north, south) = if head { (end, None) } else { (None, end) };
        boxed(&mut q, [0., 3., 0.], [16., 9., 16.], [s([28, v, 16, 16], 0), s([6, v, 16, 16], 0), north, south, s([0, v, 6, 16], 5), s([22, v, 6, 16], 4)]);
        let z = if head { 0. } else { 13. };
        for x in [0., 13.] {
            let leg = s([53, 3, 3, 3], 0);
            boxed(&mut q, [x, 0., z], [x + 3., 3., z + 3.], [leg.clone(), None, leg.clone(), leg.clone(), leg.clone(), leg]);
        }
        yaw(&mut q, yaw_of(get("facing")) - 180.); // canonical head end is north
    } else if name.ends_with("_hanging_sign") {
        let wall = name.ends_with("_wall_hanging_sign");
        let wood = name.trim_end_matches("_hanging_sign").trim_end_matches("_wall");
        let tex = format!("minecraft:entity/signs/hanging/{wood}");
        boxed(&mut q, [1., 0., 7.], [15., 10., 9.], upright(&tex, 64, unwrap(0, 12, 14, 10, 2), Dir::South));
        let chain = Some(cut(&tex, 64, [0, 6, 3, 6], 0));
        for x in [2.5, 10.5] { boxed(&mut q, [x, 10., 8.], [x + 3., if wall { 14. } else { 16. }, 8.], [None, None, chain.clone(), chain.clone(), None, None]); }
        if wall { boxed(&mut q, [0., 14., 6.], [16., 16., 10.], upright(&tex, 64, unwrap(0, 0, 16, 2, 4), Dir::South)); }
        yaw(&mut q, if wall { yaw_of(get("facing")) } else { rotation });
    } else if name.ends_with("_sign") {
        let wall = name.ends_with("_wall_sign");
        let wood = name.trim_end_matches("_sign").trim_end_matches("_wall");
        let tex = format!("minecraft:entity/signs/{wood}");
        let board = upright(&tex, 64, unwrap(0, 0, 24, 12, 2), Dir::South);
        let t = 4. / 3.;
        if wall {
            boxed(&mut q, [0., 13. / 3., 1. / 3.], [16., 37. / 3., 1. / 3. + t], board);
            yaw(&mut q, yaw_of(get("facing")));
        } else {
            boxed(&mut q, [0., 28. / 3., 8. - t / 2.], [16., 52. / 3., 8. + t / 2.], board);
            boxed(&mut q, [8. - t / 2., 0., 8. - t / 2.], [8. + t / 2., 28. / 3., 8. + t / 2.], upright(&tex, 64, unwrap(0, 14, 2, 14, 2), Dir::South));
            yaw(&mut q, rotation);
        }
    } else if name.ends_with("_banner") {
        dye_of(name)?;
        let wall = name.ends_with("_wall_banner");
        let flag = unwrap(0, 0, 20, 40, 1).map(|r| { let mut s = cut("minecraft:entity/banner/base", 64, r, 0); s.tint = true; s });
        let [a, b, l, f, r, k] = flag.map(Some);
        let cloth = [b, a, k, f, l, r];
        let wood = "minecraft:entity/banner_base";
        let third = 4. / 3.;
        if wall {
            boxed(&mut q, [third, 37. / 3., 0.], [16. - third, 41. / 3., third], upright(wood, 64, unwrap(0, 42, 20, 2, 2), Dir::South));
            boxed(&mut q, [third, -13., third], [16. - third, 41. / 3., 2.], cloth);
            yaw(&mut q, yaw_of(get("facing")));
        } else {
            boxed(&mut q, [8. - third / 2., 0., 8. - third / 2.], [8. + third / 2., 28., 8. + third / 2.], upright(wood, 64, unwrap(44, 0, 2, 42, 2), Dir::South));
            boxed(&mut q, [third, 28., 8. - third / 2.], [16. - third, 28. + third, 8. + third / 2.], upright(wood, 64, unwrap(0, 42, 20, 2, 2), Dir::South));
            boxed(&mut q, [third, 8. / 3., 8. + third / 2.], [16. - third, 88. / 3., 8. + third], cloth);
            yaw(&mut q, rotation);
        }
    } else if (name.ends_with("_head") || name.ends_with("_skull")) && name != "piston_head" {
        let wall = name.contains("_wall_");
        let (tex, base, w) = if name.starts_with("wither_skeleton") { ("skeleton/wither_skeleton", 64, 8) }
            else if name.starts_with("skeleton") { ("skeleton/skeleton", 64, 8) }
            else if name.starts_with("zombie") { ("zombie/zombie", 64, 8) }
            else if name.starts_with("creeper") { ("creeper/creeper", 64, 8) }
            else if name.starts_with("piglin") { ("piglin/piglin", 64, 10) }
            else if name.starts_with("player") { ("player/wide/steve", 64, 8) }
            else if name.starts_with("dragon") { ("enderdragon/dragon", 256, 0) }
            else { return None };
        let tex = format!("minecraft:entity/{tex}");
        let (w, sides) = if w == 0 {
            let s = Some(cut(&tex, base, [192, 60, 16, 16], 0));
            (12, [s.clone(), s.clone(), s.clone(), s.clone(), s.clone(), s])
        } else {
            (w, upright(&tex, base, unwrap(0, 0, w, 8, 8), Dir::North))
        };
        let (hw, h) = (w as f32 / 2., if w == 12 { 12. } else { 8. });
        if wall {
            boxed(&mut q, [8. - hw, 4., 16. - h], [8. + hw, 4. + h, 16.], sides);
            yaw(&mut q, yaw_of(get("facing")) - 180.);
        } else {
            boxed(&mut q, [8. - hw, 0., 8. - h / 2.], [8. + hw, h, 8. + h / 2.], sides);
            yaw(&mut q, rotation);
        }
    } else if name.ends_with("shulker_box") {
        let tex = match dye_of(name) { Some(c) => format!("minecraft:entity/shulker/shulker_{c}"), None => "minecraft:entity/shulker/shulker".into() };
        let side = Some(Side { tex: format!("shulker:{tex}"), w: 16., h: 16., tint: false });
        boxed(&mut q, [0.; 3], [16.; 3], [Some(cut(&tex, 64, [32, 28, 16, 16], 0)), Some(cut(&tex, 64, [16, 0, 16, 16], 0)), side.clone(), side.clone(), side.clone(), side]);
        let (rx, ry) = match get("facing") { "down" => (180, 0), "north" => (90, 0), "south" => (90, 180), "west" => (90, 270), "east" => (90, 90), _ => (0, 0) };
        spin(&mut q, rx, ry);
    } else if name == "decorated_pot" {
        let side = Some(cut("minecraft:entity/decorated_pot/decorated_pot_side", 16, [1, 0, 14, 16], 0));
        let cap = Some(cut("minecraft:entity/decorated_pot/decorated_pot_base", 32, [0, 13, 14, 14], 0));
        boxed(&mut q, [1., 0., 1.], [15., 16., 15.], [cap.clone(), cap.clone(), side.clone(), side.clone(), side.clone(), side]);
        let neck = Some(cut("minecraft:entity/decorated_pot/decorated_pot_base", 32, [0, 8, 6, 3], 0));
        boxed(&mut q, [5., 16., 5.], [11., 19., 11.], [None, neck.clone(), neck.clone(), neck.clone(), neck.clone(), neck]);
    } else if name == "conduit" {
        let s = Some(cut("minecraft:entity/conduit/base", 32, [6, 6, 6, 6], 0));
        boxed(&mut q, [5.; 3], [11.; 3], std::array::from_fn(|_| s.clone()));
    } else if name == "bell" { // added to the block model, which only has the frame
        let t = "minecraft:entity/bell/bell_body";
        let (b, lip, cap) = (Some(cut(t, 32, [0, 6, 6, 7], 0)), Some(cut(t, 32, [0, 21, 8, 2], 0)), Some(cut(t, 32, [8, 13, 8, 8], 0)));
        boxed(&mut q, [5., 6., 5.], [11., 13., 11.], [None, Some(cut(t, 32, [6, 0, 6, 6], 0)), b.clone(), b.clone(), b.clone(), b]);
        boxed(&mut q, [4., 4., 4.], [12., 6., 12.], [cap.clone(), cap, lip.clone(), lip.clone(), lip.clone(), lip]);
    } else if name == "end_portal" || name == "end_gateway" {
        let mut s = cut("minecraft:entity/end_portal", 256, [0, 0, 256, 256], 0);
        s.tint = true;
        let s = Some(s);
        if name == "end_portal" { boxed(&mut q, [0., 12., 0.], [16., 12., 16.], [s.clone(), s, None, None, None, None]); }
        else { boxed(&mut q, [0.; 3], [16.; 3], std::array::from_fn(|_| s.clone())); }
    } else if name.ends_with("copper_golem_statue") {
        let age = ["exposed", "weathered", "oxidized"].iter().find(|a| name.contains(*a));
        let tex = format!("minecraft:entity/copper_golem/{}copper_golem", age.map_or(String::new(), |a| format!("{a}_")));
        let s = Some(cut(&tex, 64, [8, 8, 8, 6], 0));
        let all: [Option<Side>; 6] = std::array::from_fn(|_| s.clone());
        boxed(&mut q, [5., 0., 6.], [7.5, 4., 9.], all.clone());
        boxed(&mut q, [8.5, 0., 6.], [11., 4., 9.], all.clone());
        boxed(&mut q, [4., 4., 5.], [12., 9., 11.], all.clone());
        boxed(&mut q, [4., 9., 3.], [12., 14., 12.], all);
        yaw(&mut q, yaw_of(get("facing")));
    } else {
        return None;
    }
    set_culls(&mut q);
    Some(q)
}

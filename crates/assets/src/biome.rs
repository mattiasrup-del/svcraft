//! Biome tints from the jar's biome json and colour maps.
use crate::source::Sources;
use crate::textures::Image;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Modifier { None, Swamp, DarkForest }

#[derive(Clone, Copy, Debug)]
pub struct Biome { pub grass: [u8; 3], pub foliage: [u8; 3], pub dry_foliage: [u8; 3], pub water: [u8; 3], pub modifier: Modifier }

/// Index = position of the name in `names`; names are sorted, which is the vanilla registry order.
pub struct BiomeColors { pub names: Vec<String>, biomes: Vec<Biome>, noise: Simplex }

impl BiomeColors {
    pub fn id(&self, name: &str) -> Option<u16> {
        self.names.binary_search_by(|n| n.as_str().cmp(name)).ok().map(|i| i as u16)
    }
    fn get(&self, b: u16) -> &Biome {
        // unknown ids (modded or newer server) look like plains
        self.biomes.get(b as usize).unwrap_or_else(|| &self.biomes[self.id("minecraft:plains").unwrap_or(0) as usize])
    }
    pub fn grass(&self, biome: u16, x: i32, z: i32) -> [u8; 3] {
        let b = self.get(biome);
        match b.modifier {
            Modifier::None => b.grass,
            Modifier::DarkForest => { let c = (rgb_u32(b.grass) & 0xFEFEFE) + 0x28340A; rgb(c >> 1) }
            Modifier::Swamp => {
                let n = self.noise.get(x as f64 * 0.0225, z as f64 * 0.0225);
                rgb(if n < -0.1 { 0x4C763C } else { 0x6A7039 })
            }
        }
    }
    pub fn foliage(&self, biome: u16, _x: i32, _z: i32) -> [u8; 3] { self.get(biome).foliage }
    pub fn water(&self, biome: u16, _x: i32, _z: i32) -> [u8; 3] { self.get(biome).water }
    pub fn dry_foliage(&self, biome: u16, _x: i32, _z: i32) -> [u8; 3] { self.get(biome).dry_foliage }
    /// The swamp noise at world position (x, z).
    pub fn swamp_noise(&self, x: i32, z: i32) -> f64 { self.noise.get(x as f64 * 0.0225, z as f64 * 0.0225) }
}

pub fn rgb(c: u32) -> [u8; 3] { [(c >> 16) as u8, (c >> 8) as u8, c as u8] }
fn rgb_u32(c: [u8; 3]) -> u32 { (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32 }

fn colour(v: Option<&serde_json::Value>) -> Option<[u8; 3]> {
    let v = v?;
    if let Some(n) = v.as_i64() { return Some(rgb(n as u32)); }
    u32::from_str_radix(v.as_str()?.trim_start_matches('#'), 16).ok().map(rgb)
}

pub fn load(src: &Sources) -> crate::Result<BiomeColors> {
    let mut r = src.reader();
    let mut map = |n: &str| -> crate::Result<Image> {
        r.get(&format!("assets/minecraft/textures/colormap/{n}.png")).and_then(|b| Image::decode(&b))
            .filter(|i| i.w == 256 && i.h == 256).ok_or_else(|| format!("colormap {n} missing or not 256x256").into())
    };
    let (grass, foliage, dry) = (map("grass")?, map("foliage")?, map("dry_foliage")?);
    let prefix = "data/minecraft/worldgen/biome/";
    let mut names: Vec<String> = src.names().filter_map(|n| n.strip_prefix(prefix)?.strip_suffix(".json"))
        .map(|n| format!("minecraft:{n}")).collect();
    names.sort();
    let mut biomes = Vec::with_capacity(names.len());
    for n in &names {
        let j = r.json(&format!("{prefix}{}.json", &n[10..])).ok_or_else(|| format!("bad biome json {n}"))?;
        let t = j.get("temperature").and_then(|v| v.as_f64()).unwrap_or(0.5).clamp(0., 1.);
        let d = j.get("downfall").and_then(|v| v.as_f64()).unwrap_or(0.5).clamp(0., 1.) * t;
        let at = |m: &Image| { let p = m.get(((1. - t) * 255.) as usize, ((1. - d) * 255.) as usize); [p[0], p[1], p[2]] };
        let e = |k: &str| colour(j.get("effects").and_then(|e| e.get(k)));
        let modifier = match j.pointer("/effects/grass_color_modifier").and_then(|v| v.as_str()) {
            Some("swamp") => Modifier::Swamp, Some("dark_forest") => Modifier::DarkForest, _ => Modifier::None,
        };
        biomes.push(Biome {
            grass: e("grass_color").unwrap_or_else(|| at(&grass)),
            foliage: e("foliage_color").unwrap_or_else(|| at(&foliage)),
            dry_foliage: e("dry_foliage_color").unwrap_or_else(|| at(&dry)),
            water: e("water_color").unwrap_or(rgb(0x3F76E4)),
            modifier,
        });
    }
    if names.is_empty() { return Err("no biomes in the jar".into()); }
    Ok(BiomeColors { names, biomes, noise: Simplex::new(2345) })
}

/// Java's 48 bit linear congruential generator.
struct Lcg(u64);
impl Lcg {
    fn new(seed: u64) -> Lcg { Lcg((seed ^ 0x5DEECE66D) & ((1 << 48) - 1)) }
    fn next(&mut self, bits: u32) -> u32 {
        self.0 = self.0.wrapping_mul(0x5DEECE66D).wrapping_add(0xB) & ((1 << 48) - 1);
        (self.0 >> (48 - bits)) as u32
    }
    fn next_int(&mut self, n: u32) -> u32 {
        if n.is_power_of_two() { return ((n as u64 * self.next(31) as u64) >> 31) as u32; }
        loop {
            let bits = self.next(31);
            let v = bits % n;
            if (bits - v).checked_add(n - 1).is_some_and(|s| s <= i32::MAX as u32) { return v; }
        }
    }
    fn next_double(&mut self) -> f64 { (((self.next(26) as u64) << 27) + self.next(27) as u64) as f64 / (1u64 << 53) as f64 }
}

/// Two dimensional simplex noise (Perlin's published algorithm), one octave.
struct Simplex { p: [u8; 256] }
impl Simplex {
    fn new(seed: u64) -> Simplex {
        let mut r = Lcg::new(seed);
        for _ in 0..3 { r.next_double(); } // the offsets, unused for biome noise
        let mut p: [u8; 256] = std::array::from_fn(|i| i as u8);
        for i in 0..256 { let j = r.next_int(256 - i as u32) as usize; p.swap(i, i + j); }
        Simplex { p }
    }
    fn get(&self, x: f64, y: f64) -> f64 {
        const G: [[f64; 2]; 12] = [[1., 1.], [-1., 1.], [1., -1.], [-1., -1.], [1., 0.], [-1., 0.], [1., 0.], [-1., 0.], [0., 1.], [0., -1.], [0., 1.], [0., -1.]];
        let (f2, g2) = (0.5 * (3f64.sqrt() - 1.), (3. - 3f64.sqrt()) / 6.);
        let s = (x + y) * f2;
        let (i, j) = ((x + s).floor(), (y + s).floor());
        let t = (i + j) * g2;
        let (x0, y0) = (x - (i - t), y - (j - t));
        let (i1, j1) = if x0 > y0 { (1, 0) } else { (0, 1) };
        let p = |v: i64| self.p[(v & 255) as usize] as i64;
        let (ii, jj) = (i as i64 & 255, j as i64 & 255);
        let corner = |g: i64, x: f64, y: f64| {
            let t = 0.5 - x * x - y * y;
            if t < 0. { 0. } else { let g = G[(g % 12) as usize]; t * t * t * t * (g[0] * x + g[1] * y) }
        };
        70. * (corner(p(ii + p(jj)), x0, y0)
            + corner(p(ii + i1 + p(jj + j1)), x0 - i1 as f64 + g2, y0 - j1 as f64 + g2)
            + corner(p(ii + 1 + p(jj + 1)), x0 - 1. + 2. * g2, y0 - 1. + 2. * g2))
    }
}

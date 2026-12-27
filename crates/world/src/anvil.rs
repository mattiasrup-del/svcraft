//! Region files of 1.18+ saves (made for 1.21.11). Reads only; point it at a copy of a world.
use crate::nbt::{self, Tag};
use crate::states::States;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use vc_core::*;

/// Biome names in id order. Ids are the index; unseen names are appended.
#[derive(Default)]
pub struct BiomeRegistry(Mutex<Vec<String>>);
impl BiomeRegistry {
    pub fn new(names: Vec<String>) -> Self {
        BiomeRegistry(Mutex::new(names))
    }
    pub fn id(&self, name: &str) -> u16 {
        let mut v = self.0.lock().unwrap();
        v.iter().position(|n| n == name).unwrap_or_else(|| {
            v.push(name.into());
            v.len() - 1
        }) as u16
    }
    pub fn names(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

pub struct LoadedChunk {
    pub pos: ChunkPos,
    pub min_section: i32,
    pub sections: Vec<Option<Arc<Section>>>,
    /// False if the save holds no usable light (then `World::load` computes it).
    pub has_light: bool,
    pub data_version: i64,
    /// Palette entries whose block name is not in blocks.json (they became air).
    pub unknown: u32,
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

/// The lz4-java block stream that compression type 4 uses.
fn lz4_stream(mut d: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    while d.len() >= 21 && &d[..8] == b"LZ4Block" {
        let method = d[8] & 0xf0;
        let comp = u32::from_le_bytes(d[9..13].try_into().unwrap()) as usize;
        let raw = u32::from_le_bytes(d[13..17].try_into().unwrap()) as usize;
        if raw == 0 {
            return Ok(out);
        }
        if raw > 1 << 25 || d.len() < 21 + comp {
            return Err(bad("lz4 block size"));
        }
        let body = &d[21..21 + comp];
        match method {
            0x10 => out.extend_from_slice(body),
            0x20 => out.extend(lz4_flex::block::decompress(body, raw).map_err(|_| bad("lz4 data"))?),
            _ => return Err(bad("lz4 method")),
        }
        d = &d[21 + comp..];
    }
    Ok(out)
}

pub(crate) fn decompress(kind: u8, data: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    match kind {
        1 => flate2::read::GzDecoder::new(data).take(1 << 26).read_to_end(&mut out)?,
        2 => flate2::read::ZlibDecoder::new(data).take(1 << 26).read_to_end(&mut out)?,
        3 => return Ok(data.to_vec()),
        4 => return lz4_stream(data),
        _ => return Err(bad("unknown compression type")),
    };
    Ok(out)
}

/// Unpacks a paletted container's longs (entries never cross a long).
fn unpack(data: &[i64], bits: u32, out: &mut [u16]) -> io::Result<()> {
    let per = (64 / bits) as usize;
    if data.len() < out.len().div_ceil(per) {
        return Err(bad("paletted data too short"));
    }
    let mask = (1u64 << bits) - 1;
    for (chunk, &long) in out.chunks_mut(per).zip(data) {
        let mut v = long as u64;
        for o in chunk {
            *o = (v & mask) as u16;
            v >>= bits;
        }
    }
    Ok(())
}
fn bits_for(n: usize, min: u32) -> u32 {
    (usize::BITS - (n.max(2) - 1).leading_zeros()).max(min)
}

pub struct Anvil<'a> {
    dir: PathBuf,
    states: &'a States,
    pub biomes: &'a BiomeRegistry,
    /// Overworld: true.
    pub has_sky: bool,
}

/// One region file in memory.
pub struct Region {
    data: Vec<u8>,
    pub x: i32,
    pub z: i32,
}

impl<'a> Anvil<'a> {
    pub fn new(region_dir: &Path, states: &'a States, biomes: &'a BiomeRegistry) -> Self {
        Anvil { dir: region_dir.into(), states, biomes, has_sky: true }
    }
    pub fn region(&self, x: i32, z: i32) -> io::Result<Region> {
        let data = std::fs::read(self.dir.join(format!("r.{x}.{z}.mca")))?;
        if data.len() < 8192 {
            return Err(bad("region file too short"));
        }
        Ok(Region { data, x, z })
    }
    /// All region coordinates present.
    pub fn regions(&self) -> io::Result<Vec<(i32, i32)>> {
        let mut v = Vec::new();
        for e in std::fs::read_dir(&self.dir)? {
            let name = e?.file_name().to_string_lossy().into_owned();
            let mut it = name.split('.');
            if let (Some("r"), Some(x), Some(z), Some("mca")) = (it.next(), it.next(), it.next(), it.next()) {
                if let (Ok(x), Ok(z)) = (x.parse(), z.parse()) {
                    v.push((x, z));
                }
            }
        }
        v.sort_unstable();
        Ok(v)
    }
    /// The raw NBT of a chunk of this region, None if it was never saved. `i` = z << 5 | x.
    pub fn chunk_nbt(&self, r: &Region, i: usize) -> io::Result<Option<Tag>> {
        let loc = u32::from_be_bytes(r.data[i * 4..i * 4 + 4].try_into().unwrap());
        let off = (loc >> 8) as usize * 4096;
        if off == 0 {
            return Ok(None);
        }
        let head = r.data.get(off..off + 5).ok_or_else(|| bad("chunk offset"))?;
        let len = u32::from_be_bytes(head[..4].try_into().unwrap()) as usize;
        let kind = head[4];
        let external;
        let body = if kind & 0x80 != 0 {
            let (x, z) = (r.x * 32 + (i & 31) as i32, r.z * 32 + (i >> 5) as i32);
            external = std::fs::read(self.dir.join(format!("c.{x}.{z}.mcc")))?;
            &external[..]
        } else {
            r.data.get(off + 5..off + 4 + len).ok_or_else(|| bad("chunk length"))?
        };
        let raw = decompress(kind & 0x7f, body)?;
        nbt::parse(&raw).map(Some).ok_or_else(|| bad("broken NBT"))
    }
    /// A fully generated chunk, or None. Safe to call from several threads.
    pub fn chunk(&self, r: &Region, i: usize) -> io::Result<Option<LoadedChunk>> {
        match self.chunk_nbt(r, i)? {
            Some(t) => self.decode(&t),
            None => Ok(None),
        }
    }
    /// Chunk position `c`, opening its region file (use `region` + `chunk` for bulk loading).
    pub fn load_chunk(&self, c: ChunkPos) -> io::Result<Option<LoadedChunk>> {
        match self.region(c.x >> 5, c.z >> 5) {
            Ok(r) => self.chunk(&r, ((c.z & 31) << 5 | (c.x & 31)) as usize),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn decode(&self, t: &Tag) -> io::Result<Option<LoadedChunk>> {
        let status = t.get("Status").and_then(Tag::str).unwrap_or("");
        if status.trim_start_matches("minecraft:") != "full" {
            return Ok(None);
        }
        let int = |k: &str| t.get(k).and_then(Tag::int).ok_or_else(|| bad("missing chunk field"));
        let pos = ChunkPos { x: int("xPos")? as i32, z: int("zPos")? as i32 };
        let min_section = int("yPos")? as i32;
        let mut list: Vec<(i32, &Tag)> = t
            .get("sections")
            .map_or(&[][..], Tag::list)
            .iter()
            .filter_map(|s| Some((s.get("Y")?.int()? as i32, s)))
            .collect();
        list.sort_unstable_by_key(|s| -s.0);
        let top = list.iter().filter(|s| s.1.get("block_states").is_some()).map(|s| s.0).next().unwrap_or(min_section);
        let has_light = t.get("isLightOn").and_then(Tag::int) == Some(1);
        let mut sections = vec![None; (top - min_section + 1).clamp(0, 64) as usize];
        let mut unknown = 0;
        // Top down: a section without stored sky light repeats the bottom layer of the one above it.
        let mut sky_floor = [if self.has_sky { 15u8 } else { 0 }; 256];
        for (y, s) in list {
            let mut light = [0u8; 4096];
            let nibble = |d: &[u8], i: usize| d[i >> 1] >> ((i & 1) * 4) & 15;
            match s.get("SkyLight").and_then(Tag::bytes).filter(|d| d.len() == 2048) {
                Some(d) => {
                    for (i, l) in light.iter_mut().enumerate() {
                        *l = nibble(d, i) << 4;
                    }
                    for (i, f) in sky_floor.iter_mut().enumerate() {
                        *f = nibble(d, i);
                    }
                }
                None => {
                    for (i, l) in light.iter_mut().enumerate() {
                        *l = sky_floor[i & 255] << 4;
                    }
                }
            }
            if let Some(d) = s.get("BlockLight").and_then(Tag::bytes).filter(|d| d.len() == 2048) {
                for (i, l) in light.iter_mut().enumerate() {
                    *l |= nibble(d, i);
                }
            }
            let k = y - min_section;
            if k < 0 || k as usize >= sections.len() {
                continue;
            }
            let mut blocks = vec![AIR; 4096];
            if let Some(bs) = s.get("block_states") {
                let palette: Vec<StateId> = bs
                    .get("palette")
                    .map_or(&[][..], Tag::list)
                    .iter()
                    .map(|e| {
                        let name = e.get("Name").and_then(Tag::str).unwrap_or("");
                        let mut props: Vec<(&str, &str)> = match e.get("Properties") {
                            Some(Tag::Compound(p)) => p.iter().filter_map(|(k, v)| Some((k.as_str(), v.str()?))).collect(),
                            _ => Vec::new(),
                        };
                        self.states.id(name, &mut props).unwrap_or_else(|| {
                            unknown += 1;
                            AIR
                        })
                    })
                    .collect();
                match bs.get("data").and_then(Tag::longs) {
                    Some(d) => {
                        unpack(d, bits_for(palette.len(), 4), &mut blocks)?;
                        for b in &mut blocks {
                            *b = *palette.get(*b as usize).ok_or_else(|| bad("palette index"))?;
                        }
                    }
                    None => blocks.fill(palette.first().copied().unwrap_or(AIR)),
                }
            }
            let mut biomes = [0u16; 64];
            if let Some(b) = s.get("biomes") {
                let palette: Vec<u16> =
                    b.get("palette").map_or(&[][..], Tag::list).iter().filter_map(|e| Some(self.biomes.id(e.str()?))).collect();
                match b.get("data").and_then(Tag::longs) {
                    Some(d) => {
                        unpack(d, bits_for(palette.len(), 1), &mut biomes)?;
                        for v in &mut biomes {
                            *v = *palette.get(*v as usize).ok_or_else(|| bad("biome index"))?;
                        }
                    }
                    None => biomes.fill(palette.first().copied().unwrap_or(0)),
                }
            }
            let non_air = blocks.iter().filter(|&&b| b != AIR).count() as u16;
            sections[k as usize] = Some(Arc::new(Section {
                blocks: blocks.into_boxed_slice().try_into().unwrap(),
                light: Box::new(light),
                biomes,
                non_air,
            }));
        }
        let data_version = t.get("DataVersion").and_then(Tag::int).unwrap_or(0);
        Ok(Some(LoadedChunk { pos, min_section, sections, has_light, data_version, unknown }))
    }
}

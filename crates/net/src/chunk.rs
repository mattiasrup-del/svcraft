//! Chunk and light decoding (1.21.5+ paletted containers: the long array has no length prefix).
use crate::codec::{Malformed, Reader, Result};
use crate::ids::{AIR_STATES, STATE_BITS, STATE_COUNT};
use crate::nbt::Tag;
use std::sync::Arc;
use vc_core::{ChunkPos, Section, StateId, AIR};

/// Facts about the current dimension and registries that decoding depends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorldShape { pub min_section: i32, pub sections: usize, pub biome_bits: u32 }
impl Default for WorldShape {
    fn default() -> Self { WorldShape { min_section: -4, sections: 24, biome_bits: 7 } }
}

/// 2048 bytes of light nibbles; the two common cases take no memory.
#[derive(Clone, PartialEq, Debug)]
pub enum Nibbles { Zero, Full, Data(Arc<[u8; 2048]>) }
impl Nibbles {
    fn from_slice(b: &[u8]) -> Nibbles {
        if b.iter().all(|&x| x == 0) { Nibbles::Zero }
        else if b.iter().all(|&x| x == 0xff) { Nibbles::Full }
        else { Nibbles::Data(Arc::new(b.try_into().expect("2048"))) }
    }
    fn bytes(&self) -> &[u8; 2048] {
        match self { Nibbles::Zero => &[0; 2048], Nibbles::Full => &[0xff; 2048], Nibbles::Data(d) => d }
    }
}

/// Light of one column: index 0 is the section below the world, the last one the section above it.
#[derive(Clone)]
pub struct ColumnLight { pub sky: Vec<Nibbles>, pub block: Vec<Nibbles> }

/// One Light Data structure as sent; None = this section is not mentioned.
pub struct LightData { pub sky: Vec<Option<Nibbles>>, pub block: Vec<Option<Nibbles>> }

fn boxed_light() -> Box<[u8; 4096]> { vec![0u8; 4096].into_boxed_slice().try_into().unwrap() }

/// Block light in the low nibble, sky light in the high nibble.
pub fn combine(sky: &Nibbles, block: &Nibbles) -> Box<[u8; 4096]> {
    let mut out = boxed_light();
    let (s, b) = (sky.bytes(), block.bytes());
    for ((o, &s), &b) in out.chunks_exact_mut(2).zip(s).zip(b) {
        o[0] = (b & 0x0f) | (s << 4);
        o[1] = (b >> 4) | (s & 0xf0);
    }
    out
}

fn bitset(r: &mut Reader, n: usize) -> Result<Vec<bool>> {
    let longs = r.count(8)?;
    let mut out = vec![false; n];
    for i in 0..longs {
        let v = r.u64()?;
        for bit in 0..64 {
            if v >> bit & 1 != 0 {
                *out.get_mut(i * 64 + bit).ok_or(Malformed("light mask outside world"))? = true;
            }
        }
    }
    Ok(out)
}

pub fn read_light(r: &mut Reader, shape: WorldShape) -> Result<LightData> {
    let n = shape.sections + 2;
    let sky_mask = bitset(r, n)?;
    let block_mask = bitset(r, n)?;
    let empty_sky = bitset(r, n)?;
    let empty_block = bitset(r, n)?;
    let mut arrays = |mask: &[bool], empty: &[bool]| -> Result<Vec<Option<Nibbles>>> {
        if r.count(1)? != mask.iter().filter(|&&b| b).count() { return Err(Malformed("light array count")); }
        mask.iter().zip(empty).map(|(&has, &empty)| {
            Ok(if has {
                let b = r.byte_array()?;
                if b.len() != 2048 { return Err(Malformed("light array length")); }
                Some(Nibbles::from_slice(b))
            } else if empty { Some(Nibbles::Zero) } else { None })
        }).collect()
    };
    let sky = arrays(&sky_mask, &empty_sky)?;
    let block = arrays(&block_mask, &empty_block)?;
    Ok(LightData { sky, block })
}

impl ColumnLight {
    /// First light of a chunk. Unmentioned sky sections above all mentioned ones are fully lit.
    pub fn new(d: &LightData) -> ColumnLight {
        let top = d.sky.iter().rposition(Option::is_some);
        let sky = d.sky.iter().enumerate()
            .map(|(i, v)| v.clone().unwrap_or(if top.is_none_or(|t| i > t) && top.is_some() { Nibbles::Full } else { Nibbles::Zero }))
            .collect();
        let block = d.block.iter().map(|v| v.clone().unwrap_or(Nibbles::Zero)).collect();
        ColumnLight { sky, block }
    }
    /// Applies an update and returns, per world section, the new combined light if it was mentioned.
    pub fn apply(&mut self, d: &LightData) -> Vec<Option<Box<[u8; 4096]>>> {
        let n = self.sky.len();
        if d.sky.len() != n { return Vec::new(); }
        for i in 0..n {
            if let Some(v) = &d.sky[i] { self.sky[i] = v.clone(); }
            if let Some(v) = &d.block[i] { self.block[i] = v.clone(); }
        }
        (1..n - 1).map(|i| (d.sky[i].is_some() || d.block[i].is_some()).then(|| combine(&self.sky[i], &self.block[i]))).collect()
    }
}

#[inline]
fn unpack<const B: u32>(data: &[u8], out: &mut [u16]) {
    let per = (64 / B) as usize;
    let mask = (1u64 << B) - 1;
    for (chunk, long) in out.chunks_mut(per).zip(data.chunks_exact(8)) {
        let mut v = u64::from_be_bytes(long.try_into().unwrap());
        for o in chunk { *o = (v & mask) as u16; v >>= B; }
    }
}

/// Reads the data array for `out.len()` entries of `bits` bits.
fn read_packed(r: &mut Reader, bits: u32, out: &mut [u16]) -> Result<()> {
    if bits == 0 || bits > 16 { return Err(Malformed("bits per entry")); }
    let longs = out.len().div_ceil((64 / bits) as usize);
    let data = r.bytes(longs * 8)?;
    match bits {
        1 => unpack::<1>(data, out), 2 => unpack::<2>(data, out), 3 => unpack::<3>(data, out), 4 => unpack::<4>(data, out),
        5 => unpack::<5>(data, out), 6 => unpack::<6>(data, out), 7 => unpack::<7>(data, out), 8 => unpack::<8>(data, out),
        9 => unpack::<9>(data, out), 10 => unpack::<10>(data, out), 11 => unpack::<11>(data, out), 12 => unpack::<12>(data, out),
        13 => unpack::<13>(data, out), 14 => unpack::<14>(data, out), 15 => unpack::<15>(data, out), _ => unpack::<16>(data, out),
    }
    Ok(())
}

/// States the block table does not have become air, so nothing downstream can index out of range.
pub fn state(v: i64) -> StateId { if v >= 0 && v < STATE_COUNT as i64 { v as StateId } else { AIR } }

/// One paletted container. `indirect` is the (min, max) bits of the palette form.
fn container(r: &mut Reader, out: &mut [u16], indirect: (u32, u32), direct: u32, limit: u32) -> Result<()> {
    let bpe = r.u8()? as u32;
    let clamp = |v: i32| if v >= 0 && (v as u32) < limit { v as u16 } else { 0 };
    if bpe == 0 {
        out.fill(clamp(r.varint()?));
    } else if bpe <= indirect.1 {
        let bits = bpe.max(indirect.0);
        let mut palette = [0u16; 256];
        let n = r.count(1)?;
        if n > 1 << bits { return Err(Malformed("palette too large")); }
        for p in &mut palette[..n] { *p = clamp(r.varint()?); }
        read_packed(r, bits, out)?;
        out.iter_mut().for_each(|v| *v = palette[*v as usize & 0xff]);
    } else {
        read_packed(r, direct, out)?;
        out.iter_mut().for_each(|v| *v = clamp(*v as i32));
    }
    Ok(())
}

pub struct SectionData { pub blocks: Box<[StateId; 4096]>, pub biomes: [u16; 64], pub non_air: u16 }

pub fn read_section(r: &mut Reader, shape: WorldShape) -> Result<SectionData> {
    let _server_count = r.i16()?;
    let mut blocks: Box<[StateId; 4096]> = vec![0u16; 4096].into_boxed_slice().try_into().unwrap();
    container(r, &mut blocks[..], (4, 8), STATE_BITS, STATE_COUNT)?;
    let mut biomes = [0u16; 64];
    container(r, &mut biomes, (1, 3), shape.biome_bits.clamp(1, 16), 1 << 16)?;
    let [a, b, c] = AIR_STATES;
    let non_air = blocks.iter().map(|&s| (s != a && s != b && s != c) as u16).sum();
    Ok(SectionData { blocks, biomes, non_air })
}

pub struct DecodedChunk { pub pos: ChunkPos, pub sections: Vec<Option<Arc<Section>>>, pub light: ColumnLight }

/// Body of level_chunk_with_light (after the packet id).
pub fn read_chunk(body: &[u8], shape: WorldShape) -> Result<DecodedChunk> {
    let r = &mut Reader::new(body);
    let pos = ChunkPos { x: r.i32()?, z: r.i32()? };
    for _ in 0..r.count(2)? {
        r.varint()?;
        let n = r.count(8)?;
        r.bytes(n * 8)?;
    }
    let data = &mut Reader::new(r.byte_array()?);
    let mut decoded = Vec::with_capacity(shape.sections);
    for _ in 0..shape.sections { decoded.push(read_section(data, shape)?); }
    for _ in 0..r.count(5)? {
        r.u8()?;
        r.i16()?;
        r.varint()?;
        Tag::read(r)?;
    }
    let light = ColumnLight::new(&read_light(r, shape)?);
    let sections = decoded.into_iter().enumerate().map(|(i, s)| {
        let l = combine(&light.sky[i + 1], &light.block[i + 1]);
        Some(Arc::new(Section { blocks: s.blocks, light: l, biomes: s.biomes, non_air: s.non_air }))
    }).collect();
    Ok(DecodedChunk { pos, sections, light })
}

/// Body of light_update (after the packet id).
pub fn read_light_update(body: &[u8], shape: WorldShape) -> Result<(ChunkPos, LightData)> {
    let r = &mut Reader::new(body);
    let pos = ChunkPos { x: r.varint()?, z: r.varint()? };
    Ok((pos, read_light(r, shape)?))
}

/// Encoders matching the decoders above, used by the mock server, tests and the benchmark.
pub mod encode {
    use super::*;
    use crate::codec::Writer;

    pub fn packed(w: &mut Writer, bits: u32, values: &[u16]) {
        for c in values.chunks((64 / bits) as usize) {
            w.u64(c.iter().enumerate().fold(0, |a, (i, &v)| a | (v as u64) << (i as u32 * bits)));
        }
    }

    /// Smallest form, as a vanilla server would choose it.
    pub fn container(w: &mut Writer, values: &[u16], indirect: (u32, u32), direct: u32) {
        let mut palette: Vec<u16> = Vec::new();
        let mut index = vec![0u16; values.len()];
        for (i, &v) in values.iter().enumerate() {
            index[i] = palette.iter().position(|&p| p == v).unwrap_or_else(|| { palette.push(v); palette.len() - 1 }) as u16;
        }
        if palette.len() == 1 { w.u8(0).varint(palette[0] as i32); return; }
        let bits = (usize::BITS - (palette.len() - 1).leading_zeros()).max(indirect.0);
        if bits <= indirect.1 {
            w.u8(bits as u8).varint(palette.len() as i32);
            palette.iter().for_each(|&p| { w.varint(p as i32); });
            packed(w, bits, &index);
        } else {
            w.u8(direct as u8);
            packed(w, direct, values);
        }
    }

    pub fn section(w: &mut Writer, blocks: &[u16; 4096], biomes: &[u16; 64], biome_bits: u32) {
        w.i16(blocks.iter().filter(|b| !AIR_STATES.contains(b)).count() as i16);
        container(w, blocks, (4, 8), STATE_BITS);
        container(w, biomes, (1, 3), biome_bits);
    }

    pub fn light(w: &mut Writer, d: &LightData) {
        let long = |bits: &mut dyn Iterator<Item = bool>| bits.enumerate().fold(0u64, |a, (i, b)| a | (b as u64) << i);
        for v in [&d.sky, &d.block] { w.varint(1).u64(long(&mut v.iter().map(|n| matches!(n, Some(Nibbles::Full | Nibbles::Data(_)))))); }
        for v in [&d.sky, &d.block] { w.varint(1).u64(long(&mut v.iter().map(|n| matches!(n, Some(Nibbles::Zero))))); }
        for v in [&d.sky, &d.block] {
            let present: Vec<&Nibbles> = v.iter().flatten().filter(|n| **n != Nibbles::Zero).collect();
            w.varint(present.len() as i32);
            present.iter().for_each(|n| { w.byte_array(n.bytes()); });
        }
    }

    /// Body of level_chunk_with_light. `sections` are (blocks, biomes), bottom to top.
    pub fn chunk(w: &mut Writer, pos: ChunkPos, sections: &[([u16; 4096], [u16; 64])], light_data: &LightData, biome_bits: u32) {
        w.i32(pos.x).i32(pos.z);
        w.varint(2);
        for kind in [1, 4] {
            w.varint(kind).varint(37);
            (0..37).for_each(|_| { w.u64(0); });
        }
        let mut data = Writer::new();
        sections.iter().for_each(|(b, bi)| section(&mut data, b, bi, biome_bits));
        w.byte_array(&data.0);
        w.varint(0);
        light(w, light_data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Writer;

    fn blocks(distinct: u32, seed: u32) -> [u16; 4096] {
        std::array::from_fn(|i| ((i as u32).wrapping_mul(2654435761).wrapping_add(seed) >> 7).wrapping_rem(distinct) as u16 * 3)
    }

    #[test]
    fn every_palette_form() {
        let shape = WorldShape::default();
        // single, indirect 4..8 bits, direct
        for (distinct, bpe) in [(1, 0), (2, 4), (16, 4), (17, 5), (256, 8), (257, 15), (4000, 15)] {
            let b = blocks(distinct, 5);
            let biomes: [u16; 64] = std::array::from_fn(|i| if distinct > 16 { i as u16 % 60 } else { (i as u16 % distinct.min(3) as u16) + 1 });
            let mut w = Writer::new();
            encode::section(&mut w, &b, &biomes, shape.biome_bits);
            assert_eq!(w.0[2], bpe, "distinct {distinct}");
            let mut r = Reader::new(&w.0);
            let s = read_section(&mut r, shape).unwrap();
            assert_eq!((r.remaining(), &s.blocks[..], s.biomes), (0, &b[..], biomes));
            assert_eq!(s.non_air as usize, b.iter().filter(|&&v| v != 0).count());
        }
    }

    #[test]
    fn packed_layout_matches_the_documented_example() {
        // wiki example: 5 bits per entry, first long of the visual example
        let expect = [1u16, 2, 2, 3, 4, 4, 5, 6, 6, 4, 8, 0];
        let mut out = [0u16; 12];
        read_packed(&mut Reader::new(&0x0020863148418841u64.to_be_bytes()), 5, &mut out).unwrap();
        assert_eq!(out, expect);
    }

    #[test]
    fn light_round_trip_and_partial_update() {
        let shape = WorldShape { sections: 2, ..Default::default() };
        let mut ramp = [0u8; 2048];
        ramp[0] = 0x21;
        let d = LightData {
            sky: vec![None, Some(Nibbles::Zero), Some(Nibbles::Full), None],
            block: vec![None, Some(Nibbles::Data(Arc::new(ramp))), None, None],
        };
        let mut w = Writer::new();
        encode::light(&mut w, &d);
        let back = read_light(&mut Reader::new(&w.0), shape).unwrap();
        assert!(back.sky == d.sky && back.block == d.block);
        let mut col = ColumnLight::new(&back);
        assert_eq!(col.sky[3], Nibbles::Full, "above the highest mentioned section");
        let l = combine(&col.sky[1], &col.block[1]);
        assert_eq!((l[0], l[1], l[2]), (0x01, 0x02, 0));
        // a sky-only update keeps the block light
        let up = col.apply(&LightData { sky: vec![None, Some(Nibbles::Full), None, None], block: vec![None; 4] });
        assert_eq!(up[0].as_ref().unwrap()[0], 0xf1);
        assert!(up[1].is_none());
    }
}

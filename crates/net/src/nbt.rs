//! Network NBT (the root tag has no name).
use crate::codec::{Malformed, Reader, Result, Writer};

#[derive(Debug, Clone, PartialEq)]
pub enum Tag {
    End,
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    /// byte, int and long arrays: contents are not needed by anything here
    Array,
    String(String),
    List(Vec<Tag>),
    Compound(Vec<(String, Tag)>),
}

const MAX_DEPTH: u32 = 64;
const MAX_NODES: u32 = 1 << 18;

impl Tag {
    pub fn get(&self, key: &str) -> Option<&Tag> {
        match self { Tag::Compound(c) => c.iter().find(|e| e.0 == key).map(|e| &e.1), _ => None }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match *self { Tag::Byte(v) => Some(v as i64), Tag::Short(v) => Some(v as i64), Tag::Int(v) => Some(v as i64), Tag::Long(v) => Some(v), _ => None }
    }
    pub fn as_str(&self) -> Option<&str> { match self { Tag::String(s) => Some(s), _ => None } }

    pub fn read(r: &mut Reader) -> Result<Tag> {
        let t = r.u8()?;
        let mut nodes = 0;
        payload(r, t, 0, &mut nodes)
    }

    fn id(&self) -> u8 {
        match self {
            Tag::End => 0, Tag::Byte(_) => 1, Tag::Short(_) => 2, Tag::Int(_) => 3, Tag::Long(_) => 4, Tag::Float(_) => 5,
            Tag::Double(_) => 6, Tag::Array => 7, Tag::String(_) => 8, Tag::List(_) => 9, Tag::Compound(_) => 10,
        }
    }
    /// Writes the tag in network form (used by the mock server and tests).
    pub fn write(&self, w: &mut Writer) { w.u8(self.id()); self.body(w); }
    fn body(&self, w: &mut Writer) {
        match self {
            Tag::End => {}
            Tag::Byte(v) => { w.i8(*v); }
            Tag::Short(v) => { w.i16(*v); }
            Tag::Int(v) => { w.i32(*v); }
            Tag::Long(v) => { w.i64(*v); }
            Tag::Float(v) => { w.f32(*v); }
            Tag::Double(v) => { w.f64(*v); }
            Tag::Array => { w.i32(0); }
            Tag::String(s) => put_str(w, s),
            Tag::List(l) => {
                w.u8(l.first().map_or(0, Tag::id)).i32(l.len() as i32);
                l.iter().for_each(|t| t.body(w));
            }
            Tag::Compound(c) => {
                for (k, v) in c { w.u8(v.id()); put_str(w, k); v.body(w); }
                w.u8(0);
            }
        }
    }
}

fn put_str(w: &mut Writer, s: &str) { w.u16(s.len() as u16).raw(s.as_bytes()); }

fn string(r: &mut Reader) -> Result<String> {
    let n = r.u16()? as usize;
    // Java's modified UTF-8 differs only for NUL and characters outside the BMP.
    Ok(String::from_utf8_lossy(r.bytes(n)?).into_owned())
}

fn length(r: &mut Reader, size: usize) -> Result<usize> {
    let n = r.i32()?;
    if n <= 0 { return Ok(0); }
    if (n as usize).saturating_mul(size) > r.remaining() { return Err(Malformed("nbt length")); }
    Ok(n as usize)
}

fn payload(r: &mut Reader, t: u8, depth: u32, nodes: &mut u32) -> Result<Tag> {
    *nodes += 1;
    if depth > MAX_DEPTH || *nodes > MAX_NODES { return Err(Malformed("nbt too big")); }
    Ok(match t {
        0 => Tag::End,
        1 => Tag::Byte(r.i8()?),
        2 => Tag::Short(r.i16()?),
        3 => Tag::Int(r.i32()?),
        4 => Tag::Long(r.i64()?),
        5 => Tag::Float(r.f32()?),
        6 => Tag::Double(r.f64()?),
        7 | 11 | 12 => {
            let size = match t { 7 => 1, 11 => 4, _ => 8 };
            let n = length(r, size)?;
            r.bytes(n * size)?;
            Tag::Array
        }
        8 => Tag::String(string(r)?),
        9 => {
            let et = r.u8()?;
            let n = length(r, 1)?;
            if et == 0 && n > 0 { return Err(Malformed("nbt list of nothing")); }
            let mut l = Vec::new();
            for _ in 0..n { l.push(payload(r, et, depth + 1, nodes)?); }
            Tag::List(l)
        }
        10 => {
            let mut c = Vec::new();
            loop {
                let et = r.u8()?;
                if et == 0 { break; }
                let k = string(r)?;
                c.push((k, payload(r, et, depth + 1, nodes)?));
            }
            Tag::Compound(c)
        }
        _ => return Err(Malformed("nbt tag type")),
    })
}


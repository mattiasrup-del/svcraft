//! Protocol primitives. Every read is bounds checked and every count is checked against the bytes left.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Malformed(pub &'static str);
impl std::fmt::Display for Malformed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "malformed data: {}", self.0) }
}
impl std::error::Error for Malformed {}
pub type Result<T> = std::result::Result<T, Malformed>;

#[derive(Clone, Copy)]
pub struct Reader<'a> { buf: &'a [u8] }

macro_rules! num {
    ($($name:ident: $t:ty),*) => { $(
        #[inline]
        pub fn $name(&mut self) -> Result<$t> { Ok(<$t>::from_be_bytes(self.array()?)) }
    )* };
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self { Reader { buf } }
    pub fn remaining(&self) -> usize { self.buf.len() }
    pub fn rest(&mut self) -> &'a [u8] { std::mem::take(&mut self.buf) }
    #[inline]
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.buf.len() { return Err(Malformed("truncated")); }
        let (a, b) = self.buf.split_at(n);
        self.buf = b;
        Ok(a)
    }
    #[inline]
    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> { Ok(self.bytes(N)?.try_into().unwrap()) }
    num!(u8: u8, i8: i8, u16: u16, i16: i16, i32: i32, i64: i64, u32: u32, u64: u64, u128: u128, f32: f32, f64: f64);
    pub fn bool(&mut self) -> Result<bool> { Ok(self.u8()? != 0) }
    #[inline]
    pub fn varint(&mut self) -> Result<i32> {
        let mut v = 0u32;
        for i in 0..5 {
            let b = self.u8()?;
            v |= ((b & 0x7f) as u32) << (7 * i);
            if b < 0x80 { return Ok(v as i32); }
        }
        Err(Malformed("varint too long"))
    }
    pub fn varlong(&mut self) -> Result<i64> {
        let mut v = 0u64;
        for i in 0..10 {
            let b = self.u8()?;
            v |= ((b & 0x7f) as u64) << (7 * i);
            if b < 0x80 { return Ok(v as i64); }
        }
        Err(Malformed("varlong too long"))
    }
    /// A count of items that take at least `min_size` bytes each: safe to pre-allocate.
    pub fn count(&mut self, min_size: usize) -> Result<usize> {
        let n = self.varint()?;
        if n < 0 || (n as usize).saturating_mul(min_size.max(1)) > self.remaining() { return Err(Malformed("count too large")); }
        Ok(n as usize)
    }
    pub fn byte_array(&mut self) -> Result<&'a [u8]> { let n = self.count(1)?; self.bytes(n) }
    pub fn str(&mut self, max_chars: usize) -> Result<&'a str> {
        let b = self.byte_array()?;
        if b.len() > max_chars.saturating_mul(3) { return Err(Malformed("string too long")); }
        std::str::from_utf8(b).map_err(|_| Malformed("string not utf-8"))
    }
    pub fn identifier(&mut self) -> Result<&'a str> { self.str(32767) }
    pub fn uuid(&mut self) -> Result<u128> { self.u128() }
    /// Packed block position.
    pub fn position(&mut self) -> Result<(i32, i32, i32)> {
        let v = self.i64()?;
        Ok(((v >> 38) as i32, (v << 52 >> 52) as i32, (v << 26 >> 38) as i32))
    }
    /// Rotation in 1/256 turns, as degrees.
    pub fn angle(&mut self) -> Result<f32> { Ok(self.u8()? as f32 * (360.0 / 256.0)) }
}

#[derive(Default)]
pub struct Writer(pub Vec<u8>);

macro_rules! put {
    ($($name:ident: $t:ty),*) => { $(
        pub fn $name(&mut self, v: $t) -> &mut Self { self.0.extend_from_slice(&v.to_be_bytes()); self }
    )* };
}

impl Writer {
    pub fn new() -> Self { Writer(Vec::new()) }
    /// Starts a packet body with its id.
    pub fn packet(id: i32) -> Self { let mut w = Writer(Vec::with_capacity(32)); w.varint(id); w }
    put!(u8: u8, i8: i8, u16: u16, i16: i16, i32: i32, i64: i64, u32: u32, u64: u64, u128: u128, f32: f32, f64: f64);
    pub fn bool(&mut self, v: bool) -> &mut Self { self.u8(v as u8) }
    pub fn varint(&mut self, v: i32) -> &mut Self {
        let mut v = v as u32;
        while v >= 0x80 { self.0.push(v as u8 | 0x80); v >>= 7; }
        self.0.push(v as u8);
        self
    }
    pub fn varlong(&mut self, v: i64) -> &mut Self {
        let mut v = v as u64;
        while v >= 0x80 { self.0.push(v as u8 | 0x80); v >>= 7; }
        self.0.push(v as u8);
        self
    }
    pub fn raw(&mut self, b: &[u8]) -> &mut Self { self.0.extend_from_slice(b); self }
    pub fn byte_array(&mut self, b: &[u8]) -> &mut Self { self.varint(b.len() as i32).raw(b) }
    pub fn str(&mut self, s: &str) -> &mut Self { self.byte_array(s.as_bytes()) }
    pub fn position(&mut self, x: i32, y: i32, z: i32) -> &mut Self {
        self.i64(((x as i64 & 0x3ff_ffff) << 38) | ((z as i64 & 0x3ff_ffff) << 12) | (y as i64 & 0xfff))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for v in [0, 1, 127, 128, 255, 25565, 2097151, i32::MAX, -1, i32::MIN] {
            let mut w = Writer::new(); w.varint(v);
            let mut r = Reader::new(&w.0);
            assert_eq!((r.varint().unwrap(), r.remaining()), (v, 0));
        }
        for v in [0i64, 1, 1 << 40, i64::MAX, -1, i64::MIN] {
            let mut w = Writer::new(); w.varlong(v);
            assert_eq!(Reader::new(&w.0).varlong().unwrap(), v);
        }
        let mut w = Writer::new();
        w.u8(200).i8(-3).u16(65000).i16(-2).i32(-5).i64(-6).u32(7).u64(8).u128(9 << 100).f32(1.5).f64(-2.25).bool(true).str("héllo").byte_array(&[1, 2, 3]);
        let mut r = Reader::new(&w.0);
        assert_eq!((r.u8(), r.i8(), r.u16(), r.i16(), r.i32()), (Ok(200), Ok(-3), Ok(65000), Ok(-2), Ok(-5)));
        assert_eq!((r.i64(), r.u32(), r.u64(), r.uuid()), (Ok(-6), Ok(7), Ok(8), Ok(9 << 100)));
        assert_eq!((r.f32(), r.f64(), r.bool(), r.str(16), r.byte_array()), (Ok(1.5), Ok(-2.25), Ok(true), Ok("héllo"), Ok(&[1u8, 2, 3][..])));
        assert!(r.u8().is_err());
    }

    #[test]
    fn positions_and_known_varints() {
        for p in [(0, 0, 0), (-1, -64, -1), (33554431, 2047, -33554432), (18357644, 831, -20882616)] {
            let mut w = Writer::new(); w.position(p.0, p.1, p.2);
            assert_eq!(Reader::new(&w.0).position().unwrap(), p);
        }
        let mut w = Writer::new(); w.varint(25565);
        assert_eq!(w.0, [0xdd, 0xc7, 0x01]);
    }

    #[test]
    fn bad_input() {
        assert!(Reader::new(&[0xff; 6]).varint().is_err());
        assert!(Reader::new(&[0xff; 11]).varlong().is_err());
        assert!(Reader::new(&[0xff, 0xff, 0xff, 0xff, 0x07]).count(1).is_err());
        assert!(Reader::new(&[0xff, 0xff, 0xff, 0xff, 0x0f]).byte_array().is_err());
        assert!(Reader::new(&[2, 0xff, 0xfe]).str(10).is_err());
    }
}

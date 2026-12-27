//! Just enough NBT (big-endian, as in saves) to read chunks.
#[derive(Debug, Clone)]
pub enum Tag {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Bytes(Vec<u8>),
    Str(String),
    List(Vec<Tag>),
    Compound(Vec<(String, Tag)>),
    Ints(Vec<i32>),
    Longs(Vec<i64>),
}

impl Tag {
    pub fn get(&self, key: &str) -> Option<&Tag> {
        match self {
            Tag::Compound(v) => v.iter().find(|(k, _)| k == key).map(|(_, t)| t),
            _ => None,
        }
    }
    pub fn int(&self) -> Option<i64> {
        match *self {
            Tag::Byte(v) => Some(v as i64),
            Tag::Short(v) => Some(v as i64),
            Tag::Int(v) => Some(v as i64),
            Tag::Long(v) => Some(v),
            _ => None,
        }
    }
    pub fn str(&self) -> Option<&str> {
        match self {
            Tag::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn list(&self) -> &[Tag] {
        match self {
            Tag::List(v) => v,
            _ => &[],
        }
    }
    pub fn longs(&self) -> Option<&[i64]> {
        match self {
            Tag::Longs(v) => Some(v),
            _ => None,
        }
    }
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Tag::Bytes(v) => Some(v),
            _ => None,
        }
    }
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if n > self.0.len() {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    fn n<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn len(&mut self) -> Option<usize> {
        usize::try_from(i32::from_be_bytes(self.n()?)).ok()
    }
    fn string(&mut self) -> Option<String> {
        let n = u16::from_be_bytes(self.n()?) as usize;
        Some(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
    fn tag(&mut self, kind: u8, depth: u32) -> Option<Tag> {
        if depth > 64 {
            return None;
        }
        Some(match kind {
            1 => Tag::Byte(i8::from_be_bytes(self.n()?)),
            2 => Tag::Short(i16::from_be_bytes(self.n()?)),
            3 => Tag::Int(i32::from_be_bytes(self.n()?)),
            4 => Tag::Long(i64::from_be_bytes(self.n()?)),
            5 => Tag::Float(f32::from_be_bytes(self.n()?)),
            6 => Tag::Double(f64::from_be_bytes(self.n()?)),
            7 => {
                let n = self.len()?;
                Tag::Bytes(self.take(n)?.to_vec())
            }
            8 => Tag::Str(self.string()?),
            9 => {
                let k = self.n::<1>()?[0];
                let n = self.len()?;
                let mut v = Vec::with_capacity(n.min(4096));
                for _ in 0..n {
                    v.push(self.tag(k, depth + 1)?);
                }
                Tag::List(v)
            }
            10 => {
                let mut v = Vec::new();
                loop {
                    let k = self.n::<1>()?[0];
                    if k == 0 {
                        break;
                    }
                    let name = self.string()?;
                    v.push((name, self.tag(k, depth + 1)?));
                }
                Tag::Compound(v)
            }
            11 => {
                let n = self.len()?;
                Tag::Ints(self.take(n.checked_mul(4)?)?.chunks_exact(4).map(|c| i32::from_be_bytes(c.try_into().unwrap())).collect())
            }
            12 => {
                let n = self.len()?;
                Tag::Longs(self.take(n.checked_mul(8)?)?.chunks_exact(8).map(|c| i64::from_be_bytes(c.try_into().unwrap())).collect())
            }
            _ => return None,
        })
    }
}

/// Parses a file-style NBT blob (named root compound).
pub fn parse(data: &[u8]) -> Option<Tag> {
    let mut r = Reader(data);
    let kind = r.n::<1>()?[0];
    r.string()?;
    r.tag(kind, 0)
}

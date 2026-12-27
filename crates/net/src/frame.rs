//! Framing: varint length, optional zlib, optional AES-128-CFB8.
use aes::cipher::{generic_array::GenericArray, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use std::io::{self, Read, Write};

/// Largest frame on the wire (a 3 byte varint).
pub const MAX_FRAME: usize = (1 << 21) - 1;
/// Largest packet after decompression.
pub const MAX_PACKET: usize = 1 << 23;

fn bad(m: &str) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, m.to_string()) }

pub struct FrameReader<R> {
    inner: R,
    buf: Vec<u8>,
    start: usize,
    end: usize,
    cipher: Option<cfb8::Decryptor<aes::Aes128>>,
    /// None until the server turns compression on.
    threshold: Option<usize>,
    z: Decompress,
}

impl<R: Read> FrameReader<R> {
    pub fn new(inner: R) -> Self {
        FrameReader { inner, buf: vec![0; 1 << 16], start: 0, end: 0, cipher: None, threshold: None, z: Decompress::new(true) }
    }
    pub fn set_threshold(&mut self, t: i32) { self.threshold = (t >= 0).then_some(t as usize); }
    pub fn enable_encryption(&mut self, key: &[u8; 16]) {
        let mut c = cfb8::Decryptor::<aes::Aes128>::new(key.into(), key.into());
        decrypt(&mut c, &mut self.buf[self.start..self.end]);
        self.cipher = Some(c);
    }

    /// Ensures `n` bytes are buffered from `start`.
    fn fill(&mut self, n: usize) -> io::Result<()> {
        if self.end - self.start >= n { return Ok(()); }
        if self.start + n > self.buf.len() {
            self.buf.copy_within(self.start..self.end, 0);
            self.end -= self.start;
            self.start = 0;
            if n > self.buf.len() { self.buf.resize(n, 0); }
        }
        while self.end - self.start < n {
            let got = self.inner.read(&mut self.buf[self.end..])?;
            if got == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); }
            if let Some(c) = &mut self.cipher { decrypt(c, &mut self.buf[self.end..self.end + got]); }
            self.end += got;
        }
        Ok(())
    }

    /// The next packet (id and body), decompressed.
    pub fn read_packet(&mut self) -> io::Result<Vec<u8>> {
        let mut len = 0usize;
        let mut head = 0;
        loop {
            self.fill(head + 1)?;
            let b = self.buf[self.start + head];
            len |= ((b & 0x7f) as usize) << (7 * head);
            head += 1;
            if b < 0x80 { break; }
            if head == 3 { return Err(bad("frame length too long")); }
        }
        if len == 0 || len > MAX_FRAME { return Err(bad("bad frame length")); }
        self.start += head;
        self.fill(len)?;
        let frame = &self.buf[self.start..self.start + len];
        let out = match self.threshold {
            None => frame.to_vec(),
            Some(_) => {
                let mut r = crate::codec::Reader::new(frame);
                let size = r.varint().map_err(|_| bad("bad data length"))?;
                let data = r.rest();
                if size == 0 {
                    data.to_vec()
                } else {
                    if size < 0 || size as usize > MAX_PACKET { return Err(bad("bad data length")); }
                    // deflate cannot expand more than about 1032 times
                    if size as usize > data.len().saturating_mul(1100) { return Err(bad("impossible compression ratio")); }
                    let mut out = vec![0; size as usize];
                    self.z.reset(true);
                    let status = self.z.decompress(data, &mut out, FlushDecompress::Finish).map_err(|_| bad("bad zlib data"))?;
                    if status != Status::StreamEnd || self.z.total_out() != size as u64 { return Err(bad("zlib size mismatch")); }
                    out
                }
            }
        };
        self.start += len;
        if self.start == self.end { self.start = 0; self.end = 0; }
        Ok(out)
    }
}

fn decrypt(c: &mut cfb8::Decryptor<aes::Aes128>, data: &mut [u8]) {
    for b in data { c.decrypt_block_mut(GenericArray::from_mut_slice(std::slice::from_mut(b))); }
}

pub struct FrameWriter<W> {
    inner: W,
    cipher: Option<cfb8::Encryptor<aes::Aes128>>,
    threshold: Option<usize>,
    z: Compress,
    out: Vec<u8>,
}

impl<W: Write> FrameWriter<W> {
    pub fn new(inner: W) -> Self {
        FrameWriter { inner, cipher: None, threshold: None, z: Compress::new(Compression::fast(), true), out: Vec::new() }
    }
    pub fn set_threshold(&mut self, t: i32) { self.threshold = (t >= 0).then_some(t as usize); }
    pub fn enable_encryption(&mut self, key: &[u8; 16]) { self.cipher = Some(cfb8::Encryptor::<aes::Aes128>::new(key.into(), key.into())); }
    pub fn get_ref(&self) -> &W { &self.inner }

    pub fn write_packet(&mut self, packet: &[u8]) -> io::Result<()> {
        let mut body = crate::codec::Writer::new();
        match self.threshold {
            None => { body.raw(packet); }
            Some(t) if packet.len() < t => { body.varint(0).raw(packet); }
            Some(_) => {
                body.varint(packet.len() as i32);
                // the fastest level can make random data noticeably longer
                body.0.reserve(packet.len() + packet.len() / 4 + 128);
                self.z.reset();
                loop {
                    let done = self.z.total_in() as usize;
                    let status = self.z.compress_vec(&packet[done..], &mut body.0, FlushCompress::Finish).map_err(|_| bad("compress"))?;
                    if status == Status::StreamEnd { break; }
                    body.0.reserve(packet.len() / 4 + 1024);
                }
            }
        }
        if body.0.len() > MAX_FRAME { return Err(bad("outgoing packet too large")); }
        let mut head = crate::codec::Writer(std::mem::take(&mut self.out));
        head.0.clear();
        head.varint(body.0.len() as i32).raw(&body.0);
        self.out = head.0;
        self.write_raw_in_place()
    }

    fn write_raw_in_place(&mut self) -> io::Result<()> {
        if let Some(c) = &mut self.cipher {
            for b in &mut self.out { c.encrypt_block_mut(GenericArray::from_mut_slice(std::slice::from_mut(b))); }
        }
        self.inner.write_all(&self.out)
    }

    /// Sends bytes without framing (mock server: garbage and truncation tests).
    pub fn write_raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.clear();
        self.out.extend_from_slice(bytes);
        self.write_raw_in_place()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_plain_compressed_encrypted() {
        let packets: Vec<Vec<u8>> = vec![vec![1], vec![7; 100], (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect()];
        for (threshold, key) in [(-1, None), (64, None), (0, Some([9u8; 16])), (256, Some([3u8; 16]))] {
            let mut wire = Vec::new();
            let mut w = FrameWriter::new(&mut wire);
            w.set_threshold(threshold);
            if let Some(k) = key { w.enable_encryption(&k); }
            packets.iter().for_each(|p| w.write_packet(p).unwrap());
            let mut r = FrameReader::new(&wire[..]);
            r.set_threshold(threshold);
            if let Some(k) = key { r.enable_encryption(&k); }
            for p in &packets { assert_eq!(&r.read_packet().unwrap(), p); }
            assert!(r.read_packet().is_err());
        }
    }

    #[test]
    fn incompressible_packets() {
        let mut seed = 7u64;
        for len in [1usize, 300, 3000, 100_000, 1_000_000] {
            let p: Vec<u8> = (0..len).map(|_| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed as u8 }).collect();
            let mut wire = Vec::new();
            let mut w = FrameWriter::new(&mut wire);
            w.set_threshold(0);
            w.write_packet(&p).unwrap();
            let mut r = FrameReader::new(&wire[..]);
            r.set_threshold(0);
            assert_eq!(r.read_packet().unwrap(), p);
        }
    }

    #[test]
    fn cfb8_known_answer() {
        // NIST SP 800-38A F.3.7, first bytes of AES-128 CFB8
        let key = [0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c];
        let iv: [u8; 16] = std::array::from_fn(|i| i as u8);
        let mut c = cfb8::Encryptor::<aes::Aes128>::new(&key.into(), &iv.into());
        let mut data = [0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40];
        for b in &mut data { c.encrypt_block_mut(GenericArray::from_mut_slice(std::slice::from_mut(b))); }
        assert_eq!(data, [0x3b, 0x79, 0x42, 0x4c, 0x9c, 0x0d]);
    }

    #[test]
    fn rejects_bad_frames() {
        for wire in [&[0u8][..], &[0xff, 0xff, 0xff, 0x01], &[5, 1, 2]] {
            assert!(FrameReader::new(wire).read_packet().is_err());
        }
        // compression on: claimed size far larger than the data could produce
        let mut r = FrameReader::new(&[6u8, 0xff, 0xff, 0x7f, 1, 2, 3][..]);
        r.set_threshold(0);
        assert!(r.read_packet().is_err());
    }
}

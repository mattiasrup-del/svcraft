//! A scripted local server for tests (feature `mock`). The test drives it packet by packet.
use crate::codec::{Reader, Writer};
use crate::frame::{FrameReader, FrameWriter};
use crate::ids::{configuration as cfg, login, play};
use crate::nbt::Tag;
use rsa::pkcs8::EncodePublicKey;
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

pub struct MockServer { listener: TcpListener, pub address: SocketAddr }

impl MockServer {
    pub fn bind() -> io::Result<MockServer> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        Ok(MockServer { listener, address })
    }
    pub fn accept(&self) -> io::Result<MockConn> {
        let (s, _) = self.listener.accept()?;
        s.set_read_timeout(Some(Duration::from_secs(10)))?;
        s.set_nodelay(true)?;
        Ok(MockConn { r: FrameReader::new(s.try_clone()?), w: FrameWriter::new(s), name: String::new(), log: Vec::new() })
    }
}

pub struct MockConn { pub r: FrameReader<TcpStream>, pub w: FrameWriter<TcpStream>, pub name: String, /** Everything read from the client. */ pub log: Vec<(i32, Vec<u8>)> }

pub struct LoginOptions { pub compression: i32, pub encrypt: bool, pub authenticate: bool }
impl Default for LoginOptions {
    fn default() -> Self { LoginOptions { compression: 256, encrypt: false, authenticate: false } }
}

fn fail(m: String) -> io::Error { io::Error::other(m) }

impl MockConn {
    pub fn send(&mut self, p: &Writer) -> io::Result<()> { self.w.write_packet(&p.0) }

    /// The next packet as (id, body).
    pub fn read(&mut self) -> io::Result<(i32, Vec<u8>)> {
        let p = self.r.read_packet()?;
        let mut r = Reader::new(&p);
        let id = r.varint().map_err(|e| fail(e.to_string()))?;
        let body = r.rest().to_vec();
        self.log.push((id, body.clone()));
        Ok((id, body))
    }
    /// Reads until a packet with `id`, returning its body and the ids passed over.
    pub fn expect(&mut self, id: i32) -> io::Result<(Vec<u8>, Vec<i32>)> {
        let mut passed = Vec::new();
        for _ in 0..1000 {
            let (got, body) = self.read().map_err(|e| fail(format!("waiting for {id}, passed {passed:?}: {e}")))?;
            if got == id { return Ok((body, passed)); }
            passed.push(got);
        }
        Err(fail(format!("never got {id}")))
    }

    /// Handshake and login. With `authenticate` the client is expected to give up.
    pub fn login(&mut self, o: &LoginOptions) -> io::Result<()> {
        let bad = |e: crate::codec::Malformed| fail(e.to_string());
        let (_, hs) = self.read()?;
        let mut r = Reader::new(&hs);
        if r.varint().map_err(bad)? != crate::PROTOCOL { return Err(fail("protocol version".into())); }
        r.str(255).map_err(bad)?;
        r.u16().map_err(bad)?;
        if r.varint().map_err(bad)? != 2 { return Err(fail("intent".into())); }
        let (body, _) = self.expect(login::sb::HELLO)?;
        self.name = Reader::new(&body).str(16).map_err(bad)?.to_string();
        if o.encrypt || o.authenticate {
            let key = rsa::RsaPrivateKey::new(&mut rand::rngs::OsRng, 1024).map_err(|e| fail(e.to_string()))?;
            let der = key.to_public_key().to_public_key_der().map_err(|e| fail(e.to_string()))?;
            let mut p = Writer::packet(login::cb::HELLO);
            p.str("").byte_array(der.as_bytes()).byte_array(&[1, 2, 3, 4]).bool(o.authenticate);
            self.send(&p)?;
            if o.authenticate { return Ok(()); }
            let (body, _) = self.expect(login::sb::KEY)?;
            let mut r = Reader::new(&body);
            let open = |d: &[u8]| key.decrypt(rsa::Pkcs1v15Encrypt, d).map_err(|e| fail(e.to_string()));
            let secret: [u8; 16] = open(r.byte_array().map_err(bad)?)?.try_into().map_err(|_| fail("secret length".into()))?;
            if open(r.byte_array().map_err(bad)?)? != [1, 2, 3, 4] { return Err(fail("verify token".into())); }
            self.r.enable_encryption(&secret);
            self.w.enable_encryption(&secret);
        }
        if o.compression >= 0 {
            let mut p = Writer::packet(login::cb::LOGIN_COMPRESSION);
            p.varint(o.compression);
            self.send(&p)?;
            self.r.set_threshold(o.compression);
            self.w.set_threshold(o.compression);
        }
        let mut p = Writer::packet(login::cb::LOGIN_FINISHED);
        p.u128(1).str(&self.name.clone()).varint(0);
        self.send(&p)?;
        self.expect(login::sb::LOGIN_ACKNOWLEDGED).map(|_| ())
    }

    pub fn registry(&mut self, name: &str, entries: &[(&str, Option<Tag>)]) -> io::Result<()> {
        let mut p = Writer::packet(cfg::cb::REGISTRY_DATA);
        p.str(name).varint(entries.len() as i32);
        for (n, data) in entries {
            p.str(n).bool(data.is_some());
            if let Some(d) = data { d.write(&mut p); }
        }
        self.send(&p)
    }

    /// Known packs, the registries the client uses (one biome list of `biomes`), then finish.
    pub fn configure(&mut self, dimension: (i32, i32), biomes: usize) -> io::Result<()> {
        let mut p = Writer::packet(cfg::cb::SELECT_KNOWN_PACKS);
        p.varint(1).str("minecraft").str("core").str("1.21.11");
        self.send(&p)?;
        self.expect(cfg::sb::SELECT_KNOWN_PACKS)?;
        let dim = Tag::Compound(vec![("min_y".into(), Tag::Int(dimension.0)), ("height".into(), Tag::Int(dimension.1))]);
        self.registry("minecraft:dimension_type", &[("minecraft:overworld", Some(dim))])?;
        let names: Vec<String> = (0..biomes).map(|i| format!("minecraft:biome_{i}")).collect();
        let entries: Vec<(&str, Option<Tag>)> = names.iter().map(|n| (n.as_str(), None)).collect();
        self.registry("minecraft:worldgen/biome", &entries)?;
        self.registry("minecraft:chat_type", &[("minecraft:chat", None)])?;
        self.send(&Writer::packet(cfg::cb::FINISH_CONFIGURATION))?;
        self.expect(cfg::sb::FINISH_CONFIGURATION).map(|_| ())
    }

    pub fn join(&mut self, entity: i32) -> io::Result<()> { self.join_secure(entity, false) }

    pub fn join_secure(&mut self, entity: i32, enforces_secure_chat: bool) -> io::Result<()> {
        let mut p = Writer::packet(play::cb::LOGIN);
        p.i32(entity).bool(false).varint(1).str("minecraft:overworld").varint(20).varint(12).varint(12).bool(false).bool(true).bool(false);
        p.varint(0).str("minecraft:overworld").i64(0).u8(1).i8(-1).bool(false).bool(true).bool(false).varint(0).varint(63).bool(enforces_secure_chat);
        self.send(&p)
    }

    pub fn teleport(&mut self, id: i32, pos: [f64; 3], yaw: f32, pitch: f32, flags: i32) -> io::Result<()> {
        let mut p = Writer::packet(play::cb::PLAYER_POSITION);
        p.varint(id).f64(pos[0]).f64(pos[1]).f64(pos[2]).f64(0.0).f64(0.0).f64(0.0).f32(yaw).f32(pitch).i32(flags);
        self.send(&p)
    }
}

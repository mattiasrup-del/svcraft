//! Login on the caller's thread, then: reader (decode), workers (chunks), sequencer (order), writer.
use crate::address::local_address;
use crate::chunk::{self, ColumnLight, DecodedChunk, LightData, WorldShape};
use crate::codec::{Malformed, Reader, Result as Decode, Writer};
use crate::chat::ChatStatus;
use crate::frame::{FrameReader, FrameWriter};
use crate::ids::{configuration as cfg, handshake, login, play, status as st};
use crate::nbt::Tag;
use crate::packs::{Downloader, PackEvent, PackRequest, PackStatus};
use crate::text::{for_display, DisplayLanguage};
use crate::state::{client_information, Shared};
use md5::{Digest, Md5};
use crate::{Client, Config, NetError, PROTOCOL};
use glam::DVec3;
use rand::RngCore;
use rsa::pkcs8::DecodePublicKey;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vc_core::{BlockPos, ChunkPos, WorldEvent};

type Reads = FrameReader<TcpStream>;
type Writes = FrameWriter<TcpStream>;

const MAX_ENTITIES: usize = 1 << 17;
const MAX_CHUNKS: usize = 1 << 13;

fn open(addr: SocketAddr, timeout: Duration) -> Result<(Reads, Writes), NetError> {
    let s = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
    s.set_nodelay(true)?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    Ok((FrameReader::new(s.try_clone()?), FrameWriter::new(s)))
}

fn hello(w: &mut Writes, addr: SocketAddr, intent: i32) -> io::Result<()> {
    let mut p = Writer::packet(handshake::sb::INTENTION);
    p.varint(PROTOCOL).str(&addr.ip().to_string()).u16(addr.port()).varint(intent);
    w.write_packet(&p.0)
}

/// Server list ping: returns the server's status JSON.
pub fn status(address: &str) -> Result<String, NetError> {
    let addr = local_address(address)?;
    let (mut r, mut w) = open(addr, Duration::from_secs(5))?;
    hello(&mut w, addr, 1)?;
    w.write_packet(&Writer::packet(st::sb::STATUS_REQUEST).0)?;
    let p = r.read_packet()?;
    let mut p = Reader::new(&p);
    if p.varint()? != st::cb::STATUS_RESPONSE { return Err(NetError::Protocol("expected status response")); }
    Ok(p.str(32767)?.to_string())
}

/// The id a vanilla client without an account uses: an MD5 (version 3) UUID of the name.
fn offline_uuid(name: &str) -> u128 {
    let mut b: [u8; 16] = Md5::digest(format!("OfflinePlayer:{name}").as_bytes()).into();
    b[6] = (b[6] & 0x0f) | 0x30;
    b[8] = (b[8] & 0x3f) | 0x80;
    u128::from_be_bytes(b)
}

fn do_login(r: &mut Reads, w: &mut Writes, name: &str) -> Result<(), NetError> {
    let mut p = Writer::packet(login::sb::HELLO);
    p.str(name).u128(offline_uuid(name));
    w.write_packet(&p.0)?;
    let mut encrypted = false;
    for _ in 0..64 {
        let packet = r.read_packet()?;
        let mut p = Reader::new(&packet);
        match p.varint()? {
            login::cb::LOGIN_DISCONNECT => return Err(NetError::Kicked(p.str(262144)?.chars().take(512).collect())),
            login::cb::HELLO => {
                let _server_id = p.str(20)?;
                let key = p.byte_array()?;
                let token = p.byte_array()?;
                if p.bool()? { return Err(NetError::AuthRequired); }
                if encrypted { return Err(NetError::Protocol("second encryption request")); }
                // Offline encryption: no account and no call to any outside service.
                let public = rsa::RsaPublicKey::from_public_key_der(key).map_err(|_| NetError::Protocol("bad server key"))?;
                let mut secret = [0u8; 16];
                rand::rngs::OsRng.fill_bytes(&mut secret);
                let seal = |data: &[u8]| public.encrypt(&mut rand::rngs::OsRng, rsa::Pkcs1v15Encrypt, data).map_err(|_| NetError::Protocol("encryption failed"));
                let mut reply = Writer::packet(login::sb::KEY);
                reply.byte_array(&seal(&secret)?).byte_array(&seal(token)?);
                w.write_packet(&reply.0)?;
                w.enable_encryption(&secret);
                r.enable_encryption(&secret);
                encrypted = true;
            }
            login::cb::LOGIN_COMPRESSION => {
                let t = p.varint()?;
                r.set_threshold(t);
                w.set_threshold(t);
            }
            login::cb::CUSTOM_QUERY => {
                let mut reply = Writer::packet(login::sb::CUSTOM_QUERY_ANSWER);
                reply.varint(p.varint()?).bool(false);
                w.write_packet(&reply.0)?;
            }
            login::cb::COOKIE_REQUEST => {
                let mut reply = Writer::packet(login::sb::COOKIE_RESPONSE);
                reply.str(p.identifier()?).bool(false);
                w.write_packet(&reply.0)?;
            }
            login::cb::LOGIN_FINISHED => {
                w.write_packet(&Writer::packet(login::sb::LOGIN_ACKNOWLEDGED).0)?;
                return Ok(());
            }
            _ => return Err(NetError::Protocol("unknown login packet")),
        }
    }
    Err(NetError::Protocol("login did not finish"))
}

/// Connects and logs in. Configuration and play continue on the network threads.
pub fn connect(config: Config) -> Result<(Client, Receiver<WorldEvent>), NetError> {
    let addr = local_address(&config.address)?;
    let name = &config.username;
    if name.is_empty() || name.len() > 16 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(NetError::Protocol("user name must be 1..=16 of A-Z a-z 0-9 _"));
    }
    let (mut reads, mut writes) = open(addr, config.timeout)?;
    hello(&mut writes, addr, 2)?;
    do_login(&mut reads, &mut writes, name)?;

    let (out_tx, out_rx) = sync_channel::<Vec<u8>>(1024);
    let (pack_tx, pack_rx) = sync_channel::<PackEvent>(64);
    let downloader = config.packs.as_ref().map(|c| Arc::new(Downloader::new(c)));
    let shared = Arc::new(Shared::new(out_tx, writes.get_ref().try_clone()?, config.view_distance, pack_tx, downloader, addr.to_string()));
    let (events_tx, events_rx) = sync_channel(config.events_capacity.max(1));
    let (order_tx, order_rx) = sync_channel::<Slot>(128);
    let (jobs_tx, jobs_rx) = sync_channel::<Job>(64);

    let s = shared.clone();
    spawn("net-write", move || {
        while let Ok(p) = out_rx.recv() {
            if p.is_empty() || writes.write_packet(&p).is_err() { break; }
        }
        s.shutdown();
    })?;

    let jobs_rx = Arc::new(Mutex::new(jobs_rx));
    let workers = match config.workers {
        0 => std::thread::available_parallelism().map_or(2, |n| (n.get() / 4).clamp(1, 4)),
        n => n.min(32),
    };
    for _ in 0..workers {
        let (jobs, s) = (jobs_rx.clone(), shared.clone());
        spawn("net-decode", move || loop {
            let job = jobs.lock().unwrap_or_else(|e| e.into_inner()).recv();
            let Ok(job) = job else { break };
            let decoded = job.run();
            if decoded.is_none() { s.skipped.fetch_add(1, Ordering::Relaxed); }
            let _ = job.done.send(decoded);
        })?;
    }

    let s = shared.clone();
    spawn("net-order", move || Sequencer { shared: s, events: events_tx, light: HashMap::new(), batch: None, rates: VecDeque::new() }.run(order_rx))?;

    let session = Session {
        shared: shared.clone(), order: order_tx, jobs: jobs_tx, trace: config.trace, configuring: true,
        send_brand: config.send_brand, sign_chat: config.sign_chat, language: config.language.clone(), cookies: HashMap::new(),
        server_host: addr.ip().to_string(), shape: WorldShape::default(), dimensions: Vec::new(), biomes: Vec::new(), chat_types: Vec::new(), entities: HashMap::new(),
    };
    spawn("net-read", move || session.run(reads))?;
    Ok((Client { shared, packs: Mutex::new(pack_rx) }, events_rx))
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    std::thread::Builder::new().name(name.into()).spawn(f).map(|_| ())
}

struct Job { light_only: bool, packet: Vec<u8>, start: usize, shape: WorldShape, done: SyncSender<Option<Decoded>> }
enum Decoded { Chunk(DecodedChunk), Light(ChunkPos, LightData) }
impl Job {
    fn run(&self) -> Option<Decoded> {
        let body = &self.packet[self.start..];
        if self.light_only {
            chunk::read_light_update(body, self.shape).ok().map(|(p, l)| Decoded::Light(p, l))
        } else {
            chunk::read_chunk(body, self.shape).ok().map(Decoded::Chunk)
        }
    }
}

/// Everything that reaches the game goes through here, in the order it arrived.
enum Slot { Event(WorldEvent), Decoding(Receiver<Option<Decoded>>, WorldShape), BatchStart(Instant), BatchEnd(i32) }

struct Sequencer {
    shared: Arc<Shared>,
    events: SyncSender<WorldEvent>,
    /// Sky and block light are sent separately and partially; events carry them combined.
    light: HashMap<ChunkPos, (i32, ColumnLight)>,
    batch: Option<Instant>,
    /// Milliseconds per chunk of the last batches.
    rates: VecDeque<f32>,
}

impl Sequencer {
    fn run(mut self, order: Receiver<Slot>) {
        while let Ok(slot) = order.recv() {
            let event = match slot {
                Slot::Event(e) => {
                    match &e {
                        WorldEvent::Login { .. } => self.light.clear(),
                        WorldEvent::Unload(p) => { self.light.remove(p); }
                        _ => {}
                    }
                    Some(e)
                }
                Slot::Decoding(done, shape) => match done.recv() {
                    Ok(Some(d)) => self.decoded(d, shape),
                    _ => None,
                },
                Slot::BatchStart(t) => { self.batch = Some(t); None }
                Slot::BatchEnd(n) => { self.batch_end(n); None }
            };
            if let Some(e) = event {
                if self.events.send(e).is_err() { break; }
            }
        }
        self.shared.shutdown();
    }

    fn decoded(&mut self, d: Decoded, shape: WorldShape) -> Option<WorldEvent> {
        match d {
            Decoded::Chunk(c) => {
                if self.light.len() < MAX_CHUNKS || self.light.contains_key(&c.pos) { self.light.insert(c.pos, (shape.min_section, c.light)); }
                let mut s = self.shared.lock();
                if s.positioned && s.chunk() == c.pos { s.ground_ready = true; }
                drop(s);
                Some(WorldEvent::Chunk { pos: c.pos, min_section: shape.min_section, sections: c.sections })
            }
            Decoded::Light(pos, data) => {
                let (min_section, column) = self.light.get_mut(&pos)?;
                let light = column.apply(&data);
                light.iter().any(Option::is_some).then_some(WorldEvent::Light { pos, min_section: *min_section, light })
            }
        }
    }

    /// Tells the server how fast we take chunks in: the same estimate the vanilla client makes.
    fn batch_end(&mut self, size: i32) {
        if let Some(t) = self.batch.take() {
            if size > 0 {
                self.rates.push_back(t.elapsed().as_secs_f32() * 1000.0 / size as f32);
                if self.rates.len() > 15 { self.rates.pop_front(); }
            }
        }
        let ms = self.rates.iter().sum::<f32>() / self.rates.len().max(1) as f32;
        let mut w = Writer::packet(play::sb::CHUNK_BATCH_RECEIVED);
        w.f32((25.0 / ms.max(1e-3)).clamp(0.01, 64.0));
        self.shared.send(w);
    }
}

/// Why the reader stops.
enum End { Server(String), Gone }
impl From<Malformed> for End {
    fn from(e: Malformed) -> Self { End::Server(e.to_string()) }
}

struct Entity { pos: DVec3, yaw: f32, pitch: f32 }

struct Session {
    shared: Arc<Shared>,
    order: SyncSender<Slot>,
    jobs: SyncSender<Job>,
    trace: bool,
    configuring: bool,
    send_brand: bool,
    sign_chat: bool,
    language: Arc<DisplayLanguage>,
    /// Stored cookies are given back when asked, as the protocol requires. Kept for this connection only.
    cookies: HashMap<String, Vec<u8>>,
    server_host: String,
    shape: WorldShape,
    /// Name and (min_y, height) from the dimension_type registry.
    dimensions: Vec<(String, Option<(i32, i32)>)>,
    biomes: Vec<String>,
    chat_types: Vec<String>,
    entities: HashMap<i32, Entity>,
}

fn vec3(r: &mut Reader) -> Decode<DVec3> {
    let v = DVec3::new(r.f64()?, r.f64()?, r.f64()?);
    if v.is_finite() { Ok(v) } else { Err(Malformed("non-finite number")) }
}
fn finite(v: f32) -> Decode<f32> { if v.is_finite() { Ok(v) } else { Err(Malformed("non-finite number")) } }

impl Session {
    fn run(mut self, mut reads: Reads) {
        self.begin_configuration();
        let why = loop {
            let packet = match reads.read_packet() {
                Ok(p) => p,
                Err(e) => break match e.kind() {
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => "timed out".to_string(),
                    io::ErrorKind::UnexpectedEof => "connection closed".to_string(),
                    _ => e.to_string(),
                },
            };
            match self.handle(packet) {
                Ok(()) => {}
                Err(End::Server(r)) => break r,
                Err(End::Gone) => break String::new(),
            }
        };
        self.shared.lock().playing = false;
        let _ = self.order.send(Slot::Event(WorldEvent::Disconnected(why)));
        let _ = self.shared.out.send(Vec::new());
    }

    fn emit(&self, e: WorldEvent) -> Result<(), End> { self.order.send(Slot::Event(e)).map_err(|_| End::Gone) }

    fn handle(&mut self, packet: Vec<u8>) -> Result<(), End> {
        let mut r = Reader::new(&packet);
        let id = r.varint()?;
        if self.trace {
            let (state, names) = if self.configuring { ("config", cfg::cb::NAMES) } else { ("play", play::cb::NAMES) };
            eprintln!("{state} {:>6} B  {}", packet.len(), names.get(id as usize).copied().unwrap_or("?"));
        }
        let start = packet.len() - r.remaining();
        let result = if self.configuring {
            self.configuration(id, &mut r)
        } else if id == play::cb::LEVEL_CHUNK_WITH_LIGHT || id == play::cb::LIGHT_UPDATE {
            return self.decode_later(id == play::cb::LIGHT_UPDATE, packet, start);
        } else {
            self.play(id, &mut r)
        };
        match result {
            // A packet we cannot decode is skipped; the frame around it keeps the stream in step.
            Err(Stop::Bad(e)) => {
                self.shared.skipped.fetch_add(1, Ordering::Relaxed);
                if self.trace { eprintln!("  skipped: {e}"); }
                Ok(())
            }
            Err(Stop::End(e)) => Err(e),
            Ok(()) => Ok(()),
        }
    }

    fn decode_later(&mut self, light_only: bool, packet: Vec<u8>, start: usize) -> Result<(), End> {
        let (done, result) = sync_channel(1);
        self.jobs.send(Job { light_only, packet, start, shape: self.shape, done }).map_err(|_| End::Gone)?;
        self.order.send(Slot::Decoding(result, self.shape)).map_err(|_| End::Gone)
    }

    fn begin_configuration(&mut self) {
        self.configuring = true;
        self.shared.lock().configuring = true;
        // No channels are registered and no feature list is sent; the brand only if asked for.
        if self.send_brand {
            let mut brand = Writer::packet(cfg::sb::CUSTOM_PAYLOAD);
            brand.str("minecraft:brand").str("SVCraft");
            self.shared.send(brand);
        }
        let view = self.shared.lock().view_distance();
        self.shared.send(client_information(cfg::sb::CLIENT_INFORMATION, view));
    }

    fn keep_alive(&self, id: i32, r: &mut Reader) -> Decode<()> {
        let mut w = Writer::packet(id);
        w.i64(r.i64()?);
        self.shared.send(w);
        Ok(())
    }
    fn pong(&self, id: i32, r: &mut Reader) -> Decode<()> {
        let mut w = Writer::packet(id);
        w.i32(r.i32()?);
        self.shared.send(w);
        Ok(())
    }
    fn text(&self, r: &mut Reader) -> Decode<String> { Ok(for_display(&Tag::read(r)?, &self.language, None).into_string()) }

    fn store_cookie(&mut self, r: &mut Reader) -> Decode<()> {
        let key = r.identifier()?;
        let value = r.byte_array()?;
        if value.len() <= 5120 && (self.cookies.len() < 64 || self.cookies.contains_key(key)) {
            self.cookies.insert(key.to_string(), value.to_vec());
        }
        Ok(())
    }
    fn cookie(&self, id: i32, r: &mut Reader) -> Decode<()> {
        let key = r.identifier()?;
        let mut w = Writer::packet(id);
        w.str(key).bool(self.cookies.contains_key(key));
        if let Some(v) = self.cookies.get(key) { w.byte_array(v); }
        self.shared.send(w);
        Ok(())
    }

    fn pack_push(&mut self, r: &mut Reader) -> Decode<()> {
        let id = r.uuid()?;
        let url = r.str(32767)?.to_string();
        let hash = r.str(40)?.to_string();
        let required = r.bool()?;
        let prompt = if r.bool()? { Some(self.text(r)?) } else { None };
        let offer = PackRequest::new(id, url, hash, required, prompt, &self.server_host);
        let Some(downloader) = &self.shared.downloader else {
            self.shared.pack_status(id, PackStatus::Declined);
            return Ok(());
        };
        match downloader.consent.get(&self.shared.server, &offer.host) {
            Some(true) => self.shared.fetch_pack(offer),
            Some(false) => self.shared.pack_status(id, PackStatus::Declined),
            None => {
                let room = {
                    let mut s = self.shared.lock();
                    let room = s.offers.len() < 16 || s.offers.contains_key(&id);
                    if room { s.offers.insert(id, offer.clone()); }
                    room
                };
                if !room || self.shared.pack_events.try_send(PackEvent::Offer(offer)).is_err() {
                    self.shared.lock().offers.remove(&id);
                    self.shared.pack_status(id, PackStatus::Declined);
                }
            }
        }
        Ok(())
    }

    fn pack_pop(&mut self, r: &mut Reader) -> Decode<()> {
        let id = if r.bool()? { Some(r.uuid()?) } else { None };
        match id {
            Some(id) => { self.shared.lock().offers.remove(&id); }
            None => self.shared.lock().offers.clear(),
        }
        let _ = self.shared.pack_events.try_send(PackEvent::Pop(id));
        Ok(())
    }

    fn configuration(&mut self, id: i32, r: &mut Reader) -> Result<(), Stop> {
        use cfg::{cb, sb};
        match id {
            cb::KEEP_ALIVE => self.keep_alive(sb::KEEP_ALIVE, r)?,
            cb::PING => self.pong(sb::PONG, r)?,
            cb::COOKIE_REQUEST => self.cookie(sb::COOKIE_RESPONSE, r)?,
            cb::STORE_COOKIE => self.store_cookie(r)?,
            cb::RESOURCE_PACK_PUSH => self.pack_push(r)?,
            cb::RESOURCE_PACK_POP => self.pack_pop(r)?,
            cb::SELECT_KNOWN_PACKS => {
                // We carry no copy of the built-in data packs, so ask for every entry in full.
                let mut w = Writer::packet(sb::SELECT_KNOWN_PACKS);
                w.varint(0);
                self.shared.send(w);
            }
            cb::REGISTRY_DATA => self.registry(r)?,
            cb::FINISH_CONFIGURATION => {
                self.shared.send(Writer::packet(sb::FINISH_CONFIGURATION));
                self.configuring = false;
                self.shape.biome_bits = self.biomes.len().max(2).next_power_of_two().trailing_zeros();
                let mut s = self.shared.lock();
                s.biomes = Arc::new(self.biomes.clone());
                s.configuring = false;
                s.reset_player();
            }
            cb::DISCONNECT => return Err(Stop::End(End::Server(self.text(r)?))),
            cb::TRANSFER => return Err(Stop::End(End::Server("the server asked to transfer to another server, which is not supported".into()))),
            cb::CODE_OF_CONDUCT => return Err(Stop::End(End::Server("the server has a code of conduct that must be accepted by hand, which is not supported".into()))),
            _ => {}
        }
        Ok(())
    }

    fn registry(&mut self, r: &mut Reader) -> Decode<()> {
        let registry = r.identifier()?;
        let count = r.count(2)?;
        let mut names = Vec::with_capacity(count.min(4096));
        let mut shapes = Vec::new();
        for _ in 0..count {
            let name = r.identifier()?.to_string();
            let data = if r.bool()? { Some(Tag::read(r)?) } else { None };
            if registry == "minecraft:dimension_type" {
                let get = |k| data.as_ref().and_then(|d| d.get(k)).and_then(Tag::as_i64);
                shapes.push(get("min_y").zip(get("height")).map(|(a, b)| (a as i32, b as i32)));
            }
            names.push(name);
        }
        match registry {
            "minecraft:dimension_type" => self.dimensions = names.into_iter().zip(shapes).collect(),
            "minecraft:worldgen/biome" => self.biomes = names,
            "minecraft:chat_type" => self.chat_types = names,
            _ => {}
        }
        Ok(())
    }

    /// The part login and respawn share.
    fn spawn_info(&mut self, r: &mut Reader, entity: i32) -> Result<bool, Stop> {
        let kind = r.varint()?;
        let dimension = r.identifier()?.to_string();
        let known = self.dimensions.get(kind.max(0) as usize);
        let (min_y, height) = known.and_then(|d| d.1).unwrap_or_else(|| {
            if known.map_or(dimension.as_str(), |d| d.0.as_str()) == "minecraft:overworld" { (-64, 384) } else { (0, 256) }
        });
        if !(16..=4064).contains(&height) || height % 16 != 0 || !(-2032..=2016).contains(&min_y) || min_y % 16 != 0 {
            return Err(Stop::End(End::Server("impossible world height".into())));
        }
        // Only the login packet ends in "enforces secure chat"; skip to it.
        r.i64()?;
        r.bytes(4)?;
        if r.bool()? {
            r.identifier()?;
            r.i64()?;
        }
        r.varint()?;
        r.varint()?;
        let secure = r.remaining() == 1 && r.bool()?;
        self.shape.min_section = min_y >> 4;
        self.shape.sections = (height >> 4) as usize;
        self.entities.clear();
        {
            let mut s = self.shared.lock();
            s.entity = entity;
            s.playing = true;
            s.configuring = false;
            s.reset_player();
        }
        self.emit(WorldEvent::Login { entity, dimension, min_y, height }).map_err(Stop::End)?;
        Ok(secure)
    }

    /// The server wants signed chat: say so once, sign nothing.
    fn secure_chat(&mut self, enforced: bool) -> Result<(), Stop> {
        if !enforced { return Ok(()); }
        {
            let mut s = self.shared.lock();
            if s.chat_status == ChatStatus::ServerRequiresSigning { return Ok(()); }
            s.chat_status = ChatStatus::ServerRequiresSigning;
        }
        let why = if self.sign_chat { "signing is not available yet, so nothing is signed" } else { "\"Sign chat messages\" is off" };
        self.chat(format!("This server requires signed chat; your messages may be rejected. {why}."))
    }

    fn teleport(&mut self, r: &mut Reader) -> Result<(), Stop> {
        let id = r.varint()?;
        let pos = vec3(r)?;
        let _velocity = vec3(r)?;
        let (yaw, pitch) = (finite(r.f32()?)?, finite(r.f32()?)?);
        let flags = r.i32()?;
        let (pos, yaw, pitch) = {
            let mut s = self.shared.lock();
            let rel = |bit: i32| if flags & bit != 0 { 1.0 } else { 0.0 };
            let pos = pos + s.pos * DVec3::new(rel(1), rel(2), rel(4));
            let yaw = yaw + s.yaw * rel(8) as f32;
            let pitch = (pitch + s.pitch * rel(16) as f32).clamp(-90.0, 90.0);
            s.pos = pos;
            s.yaw = yaw;
            s.pitch = pitch;
            s.positioned = true;
            s.teleports_received += 1;
            // Sent under the lock so that no tick can slip in between.
            let mut confirm = Writer::packet(play::sb::ACCEPT_TELEPORTATION);
            confirm.varint(id);
            self.shared.send(confirm);
            let mut w = Writer::packet(play::sb::MOVE_PLAYER_POS_ROT);
            w.f64(pos.x).f64(pos.y).f64(pos.z).f32(yaw).f32(pitch).u8(0);
            self.shared.send(w);
            (pos, yaw, pitch)
        };
        self.emit(WorldEvent::MovePlayer { pos, yaw, pitch }).map_err(Stop::End)
    }

    fn entity_at(&mut self, id: i32, pos: DVec3, yaw: f32, pitch: f32) -> Result<(), Stop> {
        let Some(e) = self.entities.get_mut(&id) else { return Ok(()) };
        *e = Entity { pos, yaw, pitch };
        self.emit(WorldEvent::EntityMove { id, pos, yaw, pitch }).map_err(Stop::End)
    }

    fn chat(&self, text: String) -> Result<(), Stop> { self.emit(WorldEvent::Chat(text)).map_err(Stop::End) }

    /// "ID or Chat Type" followed by sender and optional target, applied to `text`.
    fn decorate(&self, r: &mut Reader, text: &str) -> Decode<String> {
        let kind = r.varint()?;
        if kind == 0 { return Ok(text.to_string()); } // inline definition: show the bare message
        let name = self.text(r)?;
        Ok(match self.chat_types.get(kind as usize - 1).map(String::as_str) {
            Some("minecraft:say_command") => format!("[{name}] {text}"),
            Some("minecraft:emote_command") => format!("* {name} {text}"),
            Some("minecraft:msg_command_incoming") => format!("{name} whispers to you: {text}"),
            _ => format!("<{name}> {text}"),
        })
    }

    fn player_chat(&mut self, r: &mut Reader) -> Result<(), Stop> {
        r.varint()?; // global index
        r.uuid()?;
        r.varint()?; // index
        if r.bool()? {
            let ack = self.shared.lock().last_seen.add(r.bytes(256)?);
            if let Some(n) = ack {
                let mut w = Writer::packet(play::sb::CHAT_ACK);
                w.varint(n);
                self.shared.send(w);
            }
        }
        let mut text = r.str(256)?.to_string();
        r.i64()?;
        r.i64()?;
        for _ in 0..r.count(1)? {
            if r.varint()? == 0 { r.bytes(256)?; }
        }
        if r.bool()? { text = self.text(r)?; }
        match r.varint()? {
            1 => return Ok(()), // fully filtered
            2 => { let n = r.count(8)?; r.bytes(n * 8)?; }
            _ => {}
        }
        let line = self.decorate(r, &text)?;
        self.chat(line)
    }

    fn play(&mut self, id: i32, r: &mut Reader) -> Result<(), Stop> {
        use play::{cb, sb};
        match id {
            cb::KEEP_ALIVE => self.keep_alive(sb::KEEP_ALIVE, r)?,
            cb::PING => self.pong(sb::PONG, r)?,
            cb::COOKIE_REQUEST => self.cookie(sb::COOKIE_RESPONSE, r)?,
            cb::STORE_COOKIE => self.store_cookie(r)?,
            cb::RESOURCE_PACK_PUSH => self.pack_push(r)?,
            cb::RESOURCE_PACK_POP => self.pack_pop(r)?,
            cb::LOGIN => {
                self.shared.lock().last_seen = Default::default();
                let entity = r.i32()?;
                r.bool()?;
                for _ in 0..r.count(1)? { r.identifier()?; }
                r.varint()?;
                r.varint()?;
                r.varint()?;
                r.bytes(3)?;
                let secure = self.spawn_info(r, entity)?;
                self.secure_chat(secure)?;
            }
            cb::RESPAWN => {
                let entity = self.shared.lock().entity;
                self.spawn_info(r, entity)?;
            }
            cb::START_CONFIGURATION => {
                self.shared.lock().playing = false;
                self.shared.send(Writer::packet(sb::CONFIGURATION_ACKNOWLEDGED));
                self.entities.clear();
                self.begin_configuration();
            }
            cb::PLAYER_POSITION => self.teleport(r)?,
            cb::CHUNK_BATCH_START => self.order.send(Slot::BatchStart(Instant::now())).map_err(|_| Stop::End(End::Gone))?,
            cb::CHUNK_BATCH_FINISHED => {
                let n = r.varint()?;
                self.order.send(Slot::BatchEnd(n)).map_err(|_| Stop::End(End::Gone))?;
            }
            cb::FORGET_LEVEL_CHUNK => {
                let z = r.i32()?;
                let x = r.i32()?;
                self.emit(WorldEvent::Unload(ChunkPos { x, z })).map_err(Stop::End)?;
            }
            cb::BLOCK_UPDATE => {
                let (x, y, z) = r.position()?;
                let state = chunk::state(r.varint()? as i64);
                self.emit(WorldEvent::Block(BlockPos { x, y, z }, state)).map_err(Stop::End)?;
            }
            cb::SECTION_BLOCKS_UPDATE => {
                let s = r.i64()?;
                let (sx, sy, sz) = ((s >> 42) as i32, (s << 44 >> 44) as i32, (s << 22 >> 42) as i32);
                let n = r.count(1)?;
                if n > 4096 { return Err(Stop::Bad(Malformed("too many block changes"))); }
                let mut blocks = Vec::with_capacity(n);
                for _ in 0..n {
                    let v = r.varlong()?;
                    let pos = BlockPos {
                        x: sx.wrapping_mul(16).wrapping_add((v >> 8 & 15) as i32),
                        y: sy.wrapping_mul(16).wrapping_add((v & 15) as i32),
                        z: sz.wrapping_mul(16).wrapping_add((v >> 4 & 15) as i32),
                    };
                    blocks.push((pos, chunk::state(v >> 12)));
                }
                self.emit(WorldEvent::Blocks(blocks)).map_err(Stop::End)?;
            }
            cb::SET_TIME => {
                r.i64()?; // world age
                let day = r.i64()?;
                self.emit(WorldEvent::Time { day }).map_err(Stop::End)?;
            }
            cb::SET_HEALTH => {
                let hp = finite(r.f32()?)?;
                let food = r.varint()?;
                self.emit(WorldEvent::Health { hp, food }).map_err(Stop::End)?;
            }
            cb::SYSTEM_CHAT => {
                let text = self.text(r)?;
                self.chat(text)?;
            }
            cb::DISGUISED_CHAT => {
                let text = self.text(r)?;
                let line = self.decorate(r, &text)?;
                self.chat(line)?;
            }
            cb::PLAYER_CHAT => self.player_chat(r)?,
            cb::ADD_ENTITY => {
                let id = r.varint()?;
                r.uuid()?;
                let kind = r.varint()?;
                let pos = vec3(r)?;
                // velocity (LpVec3): one zero byte, or 6 bytes plus a varint when the scale is large
                let first = r.u8()?;
                if first != 0 {
                    r.bytes(5)?;
                    if first & 4 != 0 { r.varint()?; }
                }
                let pitch = r.angle()?;
                let yaw = r.angle()?;
                if self.entities.len() >= MAX_ENTITIES { return Ok(()); }
                self.entities.insert(id, Entity { pos, yaw, pitch });
                self.emit(WorldEvent::EntitySpawn { id, kind, pos, yaw, pitch }).map_err(Stop::End)?;
            }
            cb::MOVE_ENTITY_POS | cb::MOVE_ENTITY_POS_ROT | cb::MOVE_ENTITY_ROT => {
                let entity = r.varint()?;
                let Some(e) = self.entities.get(&entity) else { return Ok(()) };
                let (mut pos, mut yaw, mut pitch) = (e.pos, e.yaw, e.pitch);
                if id != cb::MOVE_ENTITY_ROT {
                    // fixed point, 1/4096 block
                    pos += DVec3::new(r.i16()? as f64, r.i16()? as f64, r.i16()? as f64) / 4096.0;
                }
                if id != cb::MOVE_ENTITY_POS {
                    yaw = r.angle()?;
                    pitch = r.angle()?;
                }
                self.entity_at(entity, pos, yaw, pitch)?;
            }
            cb::ENTITY_POSITION_SYNC => {
                let id = r.varint()?;
                let pos = vec3(r)?;
                vec3(r)?;
                let (yaw, pitch) = (finite(r.f32()?)?, finite(r.f32()?)?);
                self.entity_at(id, pos, yaw, pitch)?;
            }
            cb::TELEPORT_ENTITY => {
                let id = r.varint()?;
                let pos = vec3(r)?;
                vec3(r)?;
                let (yaw, pitch) = (finite(r.f32()?)?, finite(r.f32()?)?);
                let flags = r.i32()?;
                let Some(e) = self.entities.get(&id) else { return Ok(()) };
                let rel = |bit: i32| if flags & bit != 0 { 1.0 } else { 0.0 };
                let pos = pos + e.pos * DVec3::new(rel(1), rel(2), rel(4));
                let (yaw, pitch) = (yaw + e.yaw * rel(8) as f32, pitch + e.pitch * rel(16) as f32);
                self.entity_at(id, pos, yaw, pitch)?;
            }
            cb::REMOVE_ENTITIES => {
                let n = r.count(1)?;
                let mut ids = Vec::with_capacity(n);
                for _ in 0..n {
                    let id = r.varint()?;
                    self.entities.remove(&id);
                    ids.push(id);
                }
                self.emit(WorldEvent::EntityRemove(ids)).map_err(Stop::End)?;
            }
            cb::DISCONNECT => return Err(Stop::End(End::Server(self.text(r)?))),
            cb::TRANSFER => return Err(Stop::End(End::Server("the server asked to transfer to another server, which is not supported".into()))),
            _ => {}
        }
        Ok(())
    }
}

/// A packet that could not be decoded, or the end of the connection.
enum Stop { Bad(Malformed), End(End) }
impl From<Malformed> for Stop {
    fn from(e: Malformed) -> Self { Stop::Bad(e) }
}

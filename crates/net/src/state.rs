//! What we send. One mutex, held only to build and queue small packets.
use crate::chat::{ChatStatus, LastSeen};
use crate::codec::Writer;
use crate::ids::{configuration, play::sb};
use crate::packs::{Downloader, PackEvent, PackRequest, PackStatus};
use crate::text::SendText;
use crate::NetError;
use glam::DVec3;
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};
use vc_core::{BlockPos, ChunkPos, Dir};

/// Movement keys held this tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Input { pub forward: bool, pub backward: bool, pub left: bool, pub right: bool, pub jump: bool, pub sneak: bool, pub sprint: bool }
impl Input {
    pub fn bits(self) -> u8 {
        [self.forward, self.backward, self.left, self.right, self.jump, self.sneak, self.sprint].iter().enumerate().fold(0, |a, (i, &b)| a | (b as u8) << i)
    }
}

/// The player after one 20 Hz tick of physics. `pos` is at the feet.
#[derive(Clone, Copy, Debug, Default)]
pub struct PlayerState {
    pub pos: DVec3,
    pub yaw: f32,
    pub pitch: f32,
    pub on_ground: bool,
    pub against_wall: bool,
    pub sprinting: bool,
    pub input: Input,
}

pub(crate) struct State {
    pub playing: bool,
    pub configuring: bool,
    pub last_seen: LastSeen,
    pub chat_status: ChatStatus,
    pub offers: HashMap<u128, PackRequest>,
    pub entity: i32,
    /// Last position and look the server knows.
    pub pos: DVec3,
    pub yaw: f32,
    pub pitch: f32,
    pub positioned: bool,
    flags: u8,
    sprinting: bool,
    input: u8,
    since_position: u32,
    ticks: u32,
    pub loaded_sent: bool,
    /// The chunk the player stands in has been delivered.
    pub ground_ready: bool,
    pub teleports_received: u64,
    teleports_applied: u64,
    sequence: i32,
    view_distance: u8,
    pub biomes: Arc<Vec<String>>,
}

impl State {
    /// A login, respawn or reconfiguration: the player entity starts over.
    pub fn reset_player(&mut self) {
        self.positioned = false;
        self.loaded_sent = false;
        self.ground_ready = false;
        self.ticks = 0;
        self.flags = 0;
        self.sprinting = false;
        self.input = 0;
        self.since_position = 0;
    }
    pub fn chunk(&self) -> ChunkPos { ChunkPos { x: (self.pos.x.floor() as i32) >> 4, z: (self.pos.z.floor() as i32) >> 4 } }
}

pub(crate) struct Shared {
    pub state: Mutex<State>,
    /// Packets for the writer thread; an empty one tells it to stop.
    pub out: SyncSender<Vec<u8>>,
    pub socket: TcpStream,
    pub skipped: AtomicU64,
    pub pack_events: SyncSender<PackEvent>,
    pub downloader: Option<Arc<Downloader>>,
    /// The server we are connected to, for the pack cache and remembered answers.
    pub server: String,
}

impl Shared {
    pub fn new(out: SyncSender<Vec<u8>>, socket: TcpStream, view_distance: u8, pack_events: SyncSender<PackEvent>, downloader: Option<Arc<Downloader>>, server: String) -> Shared {
        let state = State {
            playing: false, configuring: true, last_seen: LastSeen::default(), chat_status: ChatStatus::Unsigned, offers: HashMap::new(), entity: 0, pos: DVec3::ZERO, yaw: 0.0, pitch: 0.0, positioned: false, flags: 0, sprinting: false, input: 0,
            since_position: 0, ticks: 0, loaded_sent: false, ground_ready: false, teleports_received: 0, teleports_applied: 0, sequence: 0,
            view_distance, biomes: Arc::new(Vec::new()),
        };
        Shared { state: Mutex::new(state), out, socket, skipped: AtomicU64::new(0), pack_events, downloader, server }
    }
    pub fn lock(&self) -> MutexGuard<'_, State> { self.state.lock().unwrap_or_else(|e| e.into_inner()) }
    /// For the network threads: waits if the queue is full.
    pub fn send(&self, w: Writer) { let _ = self.out.send(w.0); }
    fn try_send(&self, w: Writer) -> Result<(), NetError> { self.out.try_send(w.0).map_err(|_| NetError::Busy) }
    /// The answer to a resource pack offer, in whichever state the connection is in now.
    pub fn pack_status(&self, id: u128, status: PackStatus) {
        let s = self.lock();
        let packet = if s.configuring { configuration::sb::RESOURCE_PACK } else { sb::RESOURCE_PACK };
        let mut w = Writer::packet(packet);
        w.u128(id).varint(status as i32);
        self.send(w);
    }
    /// Downloads an accepted pack on its own thread.
    pub fn fetch_pack(self: &Arc<Self>, offer: PackRequest) {
        let Some(downloader) = self.downloader.clone() else { return self.pack_status(offer.id, PackStatus::Declined) };
        if !offer.url_is_web() { return self.pack_status(offer.id, PackStatus::InvalidUrl); }
        self.pack_status(offer.id, PackStatus::Accepted);
        let shared = self.clone();
        let spawned = std::thread::Builder::new().name("net-pack".into()).spawn(move || {
            match downloader.fetch(&shared.server, &offer.url, &offer.hash) {
                Ok(path) => {
                    shared.pack_status(offer.id, PackStatus::Downloaded);
                    let _ = shared.pack_events.try_send(PackEvent::Ready { id: offer.id, path });
                }
                Err(_) => {
                    shared.pack_status(offer.id, PackStatus::DownloadFailed);
                    let _ = shared.pack_events.try_send(PackEvent::Failed { id: offer.id });
                }
            }
        });
        drop(spawned);
    }
    pub fn shutdown(&self) { let _ = self.socket.shutdown(Shutdown::Both); }
}

pub(crate) fn client_information(id: i32, view_distance: u8) -> Writer {
    let mut w = Writer::packet(id);
    w.str("en_us").u8(view_distance.clamp(2, 32)).varint(0).bool(true).u8(0x7f).varint(1).bool(false).bool(true).varint(0);
    w
}

/// Handle to a connection. Never blocks; dropping it disconnects.
pub struct Client { pub(crate) shared: Arc<Shared>, pub(crate) packs: Mutex<Receiver<PackEvent>> }

impl Drop for Client {
    fn drop(&mut self) { self.shared.shutdown(); }
}

impl Client {
    pub fn disconnect(&self) { self.shared.shutdown(); }

    /// Biome names in id order: `Section::biomes` indexes this list.
    pub fn biomes(&self) -> Arc<Vec<String>> { self.shared.lock().biomes.clone() }

    /// Packets skipped because they could not be decoded.
    pub fn skipped(&self) -> u64 { self.shared.skipped.load(Ordering::Relaxed) }

    /// Call once for every `WorldEvent::MovePlayer`, after the player has been moved there.
    /// Until then ticks send no movement, so a stale position never contradicts a teleport.
    pub fn teleport_applied(&self) {
        let mut s = self.shared.lock();
        s.teleports_applied = (s.teleports_applied + 1).min(s.teleports_received);
    }

    /// Call exactly once per 20 Hz tick. Sends what a vanilla client sends for that tick.
    pub fn tick(&self, p: PlayerState) -> Result<(), NetError> {
        let mut s = self.shared.lock();
        if !s.playing { return Err(NetError::NotPlaying); }
        s.ticks = s.ticks.saturating_add(1);
        let finite = p.pos.is_finite() && p.yaw.is_finite() && p.pitch.is_finite();
        if s.positioned && s.teleports_applied == s.teleports_received && finite {
            if !s.loaded_sent && (s.ground_ready || s.ticks >= 60) {
                self.shared.try_send(Writer::packet(sb::PLAYER_LOADED))?;
                s.loaded_sent = true;
            }
            if p.sprinting != s.sprinting {
                let mut w = Writer::packet(sb::PLAYER_COMMAND);
                w.varint(s.entity).varint(if p.sprinting { 1 } else { 2 }).varint(0);
                self.shared.try_send(w)?;
                s.sprinting = p.sprinting;
            }
            if p.input.bits() != s.input {
                let mut w = Writer::packet(sb::PLAYER_INPUT);
                w.u8(p.input.bits());
                self.shared.try_send(w)?;
                s.input = p.input.bits();
            }
            s.since_position += 1;
            let moved = p.pos.distance_squared(s.pos) > 2e-4 * 2e-4 || s.since_position >= 20;
            let turned = p.yaw != s.yaw || p.pitch != s.pitch;
            let flags = p.on_ground as u8 | (p.against_wall as u8) << 1;
            let id = match (moved, turned) {
                (true, true) => Some(sb::MOVE_PLAYER_POS_ROT),
                (true, false) => Some(sb::MOVE_PLAYER_POS),
                (false, true) => Some(sb::MOVE_PLAYER_ROT),
                (false, false) => (flags != s.flags).then_some(sb::MOVE_PLAYER_STATUS_ONLY),
            };
            if let Some(id) = id {
                let mut w = Writer::packet(id);
                if moved { w.f64(p.pos.x).f64(p.pos.y).f64(p.pos.z); }
                if turned { w.f32(p.yaw).f32(p.pitch); }
                w.u8(flags);
                self.shared.try_send(w)?;
                if moved { s.pos = p.pos; s.since_position = 0; }
                s.yaw = p.yaw;
                s.pitch = p.pitch;
                s.flags = flags;
            }
        }
        self.shared.try_send(Writer::packet(sb::CLIENT_TICK_END))
    }

    fn play(&self) -> Result<MutexGuard<'_, State>, NetError> {
        let s = self.shared.lock();
        if s.playing { Ok(s) } else { Err(NetError::NotPlaying) }
    }

    fn action(&self, status: i32, pos: BlockPos, face: Dir, numbered: bool) -> Result<(), NetError> {
        let mut s = self.play()?;
        if numbered { s.sequence += 1; }
        let mut w = Writer::packet(sb::PLAYER_ACTION);
        w.varint(status).position(pos.x, pos.y, pos.z).u8(face as u8).varint(if numbered { s.sequence } else { 0 });
        self.shared.try_send(w)
    }
    /// In creative, or for blocks that break at once, this is the whole dig.
    pub fn start_dig(&self, pos: BlockPos, face: Dir) -> Result<(), NetError> { self.action(0, pos, face, true) }
    pub fn cancel_dig(&self, pos: BlockPos) -> Result<(), NetError> { self.action(1, pos, Dir::Down, true) }
    /// Only after the time the block really takes; the server checks.
    pub fn finish_dig(&self, pos: BlockPos, face: Dir) -> Result<(), NetError> { self.action(2, pos, face, true) }

    /// Right click on a block with the main hand. `cursor` is the hit point inside the block, 0..1.
    pub fn use_on(&self, pos: BlockPos, face: Dir, cursor: [f32; 3], inside: bool) -> Result<(), NetError> {
        let mut s = self.play()?;
        s.sequence += 1;
        let mut w = Writer::packet(sb::USE_ITEM_ON);
        w.varint(0).position(pos.x, pos.y, pos.z).varint(face as i32);
        w.f32(cursor[0]).f32(cursor[1]).f32(cursor[2]).bool(inside).bool(false).varint(s.sequence);
        self.shared.try_send(w)
    }
    /// Right click with the item in the main hand, not aimed at a block.
    pub fn use_item(&self, yaw: f32, pitch: f32) -> Result<(), NetError> {
        let mut s = self.play()?;
        s.sequence += 1;
        let mut w = Writer::packet(sb::USE_ITEM);
        w.varint(0).varint(s.sequence).f32(yaw).f32(pitch);
        self.shared.try_send(w)
    }
    pub fn swing(&self) -> Result<(), NetError> {
        let _s = self.play()?;
        let mut w = Writer::packet(sb::SWING);
        w.varint(0);
        self.shared.try_send(w)
    }
    /// Hotbar slot 0..=8.
    pub fn held_slot(&self, slot: u8) -> Result<(), NetError> {
        if slot > 8 { return Err(NetError::Protocol("hotbar slot")); }
        let _s = self.play()?;
        let mut w = Writer::packet(sb::SET_CARRIED_ITEM);
        w.i16(slot as i16);
        self.shared.try_send(w)
    }
    /// A chat line, or a command if it starts with '/'. Always unsigned.
    pub fn chat(&self, text: &str) -> Result<(), NetError> {
        let mut s = self.play()?;
        let clean: String = text.chars().filter(|&c| c >= ' ' && c != '\u{7f}' && c != '§').take(256).collect();
        if let Some(cmd) = clean.strip_prefix('/') {
            let mut w = Writer::packet(sb::CHAT_COMMAND);
            w.str(cmd);
            return self.shared.try_send(w);
        }
        if clean.trim().is_empty() { return Ok(()); }
        let millis = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        let (count, seen, checksum) = s.last_seen.update();
        let mut w = Writer::packet(sb::CHAT);
        // salt 0 and no signature
        w.str(&clean).i64(millis).i64(0).bool(false).varint(count).raw(&seen).u8(checksum);
        self.shared.try_send(w)
    }
    pub fn chat_status(&self) -> ChatStatus { self.shared.lock().chat_status }

    /// The lines of the sign the server asked us to edit. Text that came from the server must be made
    /// with [`crate::text::for_sending`].
    pub fn sign_update(&self, pos: BlockPos, front: bool, lines: &[SendText; 4]) -> Result<(), NetError> {
        let _s = self.play()?;
        let mut w = Writer::packet(sb::SIGN_UPDATE);
        w.position(pos.x, pos.y, pos.z).bool(front);
        for l in lines { w.str(&limit(l, 384)); }
        self.shared.try_send(w)
    }
    /// The name in the anvil field.
    pub fn rename_item(&self, name: &SendText) -> Result<(), NetError> {
        let _s = self.play()?;
        let mut w = Writer::packet(sb::RENAME_ITEM);
        w.str(&limit(name, 50));
        self.shared.try_send(w)
    }
    /// Saves the book in `slot`, or signs it when there is a title.
    pub fn edit_book(&self, slot: u8, pages: &[SendText], title: Option<&SendText>) -> Result<(), NetError> {
        let _s = self.play()?;
        let mut w = Writer::packet(sb::EDIT_BOOK);
        w.varint(slot as i32).varint(pages.len().min(100) as i32);
        for p in pages.iter().take(100) { w.str(&limit(p, 1024)); }
        w.bool(title.is_some());
        if let Some(t) = title { w.str(&limit(t, 32)); }
        self.shared.try_send(w)
    }

    /// Resource pack offers and results, oldest first. Never blocks.
    pub fn next_pack_event(&self) -> Option<PackEvent> { self.packs.lock().unwrap_or_else(|e| e.into_inner()).try_recv().ok() }

    /// The player's answer to [`PackEvent::Offer`]. Nothing is fetched before a yes.
    pub fn answer_pack(&self, id: u128, accept: bool) -> Result<(), NetError> {
        let offer = self.shared.lock().offers.remove(&id).ok_or(NetError::Protocol("no such resource pack offer"))?;
        if let Some(d) = &self.shared.downloader { d.consent.set(&self.shared.server, &offer.host, accept); }
        if accept { self.shared.fetch_pack(offer) } else { self.shared.pack_status(id, PackStatus::Declined) }
        Ok(())
    }
    /// After [`PackEvent::Ready`]: whether the pack was applied.
    pub fn report_pack(&self, id: u128, loaded: bool) { self.shared.pack_status(id, if loaded { PackStatus::Loaded } else { PackStatus::ReloadFailed }) }
    pub fn respawn(&self) -> Result<(), NetError> {
        let _s = self.play()?;
        let mut w = Writer::packet(sb::CLIENT_COMMAND);
        w.varint(0);
        self.shared.try_send(w)
    }
    pub fn set_view_distance(&self, chunks: u8) -> Result<(), NetError> {
        let mut s = self.shared.lock();
        s.view_distance = chunks;
        if !s.playing { return Ok(()); }
        self.shared.try_send(client_information(sb::CLIENT_INFORMATION, chunks))
    }
}

fn limit(t: &SendText, chars: usize) -> String { t.as_str().chars().take(chars).collect() }

impl State {
    pub fn view_distance(&self) -> u8 { self.view_distance }
}

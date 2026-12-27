use glam::DVec3;
use std::sync::mpsc::Receiver;
use std::thread;
use std::time::{Duration, Instant};
use vc_core::{idx16, BlockPos, ChunkPos, WorldEvent};
use vc_net::chunk::{encode, LightData, Nibbles};
use vc_net::codec::{Reader, Writer};
use vc_net::ids::{configuration as cfg, login, play};
use vc_net::mock::{LoginOptions, MockConn, MockServer};
use vc_net::nbt::Tag;
use vc_net::{connect, Client, Config, Input, NetError, PlayerState};

const WAIT: Duration = Duration::from_secs(10);

fn start(opts: LoginOptions, timeout: Duration) -> (Client, Receiver<WorldEvent>, MockConn) {
    let server = MockServer::bind().unwrap();
    let address = server.address.to_string();
    let t = thread::spawn(move || {
        let mut c = server.accept().unwrap();
        c.login(&opts).unwrap();
        c
    });
    let (client, events) = connect(Config { address, timeout, ..Default::default() }).unwrap();
    (client, events, t.join().unwrap())
}

fn next(e: &Receiver<WorldEvent>) -> WorldEvent { e.recv_timeout(WAIT).expect("no event") }

fn keep_alive_round_trip(c: &mut MockConn, id: i64) -> Vec<i32> {
    let mut p = Writer::packet(play::cb::KEEP_ALIVE);
    p.i64(id);
    c.send(&p).unwrap();
    let (body, passed) = c.expect(play::sb::KEEP_ALIVE).unwrap();
    assert_eq!(Reader::new(&body).i64().unwrap(), id);
    passed
}

fn light_data(n: usize, sky: Nibbles, block: Nibbles) -> LightData {
    LightData { sky: vec![Some(sky); n], block: vec![Some(block); n] }
}

fn send_chunk(c: &mut MockConn, x: i32) {
    let mut sections = vec![([0u16; 4096], [2u16; 64]); 24];
    sections[0].0[idx16(1, 2, 3)] = 1;
    sections[4].0 = std::array::from_fn(|i| (i % 300) as u16);
    let mut p = Writer::packet(play::cb::LEVEL_CHUNK_WITH_LIGHT);
    encode::chunk(&mut p, ChunkPos { x, z: -1 }, &sections, &light_data(26, Nibbles::Full, Nibbles::Zero), 6);
    c.send(&p).unwrap();
}

#[test]
fn full_session() {
    let (client, events, mut c) = start(LoginOptions { compression: 64, encrypt: true, authenticate: false }, WAIT);
    // configuration: the client introduces itself
    c.expect(cfg::sb::CLIENT_INFORMATION).unwrap();
    let mut p = Writer::packet(cfg::cb::KEEP_ALIVE);
    p.i64(77);
    c.send(&p).unwrap();
    c.expect(cfg::sb::KEEP_ALIVE).unwrap();
    let mut p = Writer::packet(cfg::cb::UPDATE_ENABLED_FEATURES);
    p.varint(1).str("minecraft:vanilla");
    c.send(&p).unwrap();
    let mut p = Writer::packet(cfg::cb::UPDATE_TAGS);
    p.varint(1).str("minecraft:block").varint(0);
    c.send(&p).unwrap();
    c.configure((-64, 384), 40).unwrap();
    assert!(matches!(client.tick(PlayerState::default()), Err(NetError::NotPlaying)));
    c.join(42).unwrap();
    assert!(matches!(next(&events), WorldEvent::Login { entity: 42, min_y: -64, height: 384, ref dimension } if dimension == "minecraft:overworld"));
    assert_eq!(client.biomes().len(), 40);

    // teleport: confirmed at once, movement held back until the game has applied it
    c.teleport(5, [8.5, 80.0, -7.5], 90.0, 0.0, 0).unwrap();
    let (body, _) = c.expect(play::sb::ACCEPT_TELEPORTATION).unwrap();
    assert_eq!(Reader::new(&body).varint().unwrap(), 5);
    let (body, _) = c.expect(play::sb::MOVE_PLAYER_POS_ROT).unwrap();
    assert_eq!(Reader::new(&body).f64().unwrap(), 8.5);
    let WorldEvent::MovePlayer { pos, yaw, .. } = next(&events) else { panic!() };
    assert_eq!((pos, yaw), (DVec3::new(8.5, 80.0, -7.5), 90.0));
    let mut state = PlayerState { pos, yaw, on_ground: true, ..Default::default() };
    client.tick(PlayerState::default()).unwrap();
    assert_eq!(c.read().unwrap().0, play::sb::CLIENT_TICK_END, "stale position must not be sent");
    client.teleport_applied();

    // chunks, with a batch acknowledgement only after they reach the game
    c.send(&Writer::packet(play::cb::CHUNK_BATCH_START)).unwrap();
    for x in 0..3 { send_chunk(&mut c, x); }
    let mut p = Writer::packet(play::cb::CHUNK_BATCH_FINISHED);
    p.varint(3);
    c.send(&p).unwrap();
    let (body, _) = c.expect(play::sb::CHUNK_BATCH_RECEIVED).unwrap();
    let rate = Reader::new(&body).f32().unwrap();
    assert!((0.01..=64.0).contains(&rate));
    for x in 0..3 {
        let WorldEvent::Chunk { pos, min_section, sections } = next(&events) else { panic!() };
        assert_eq!((pos, min_section, sections.len()), (ChunkPos { x, z: -1 }, -4, 24));
        let s = sections[0].as_ref().unwrap();
        assert_eq!((s.blocks[idx16(1, 2, 3)], s.non_air, s.biomes[0], s.light[0]), (1, 1, 2, 0xf0));
        assert_eq!(sections[4].as_ref().unwrap().blocks[299], 299);
    }

    // the player's chunk (0,-1) is there, so the first tick reports loaded, then moves
    state.pos.x += 0.1;
    state.sprinting = true;
    state.input = Input { forward: true, sprint: true, ..Default::default() };
    client.tick(state).unwrap();
    let mut got = Vec::new();
    loop {
        let id = c.read().unwrap().0;
        got.push(id);
        if id == play::sb::CLIENT_TICK_END { break; }
    }
    assert_eq!(got, [play::sb::PLAYER_LOADED, play::sb::PLAYER_COMMAND, play::sb::PLAYER_INPUT, play::sb::MOVE_PLAYER_POS, play::sb::CLIENT_TICK_END]);
    // standing still: only the tick end, then the position again after 20 ticks
    let mut positions = 0;
    for _ in 0..21 { client.tick(state).unwrap(); }
    let mut ends = 0;
    while ends < 21 {
        match c.read().unwrap().0 {
            id if id == play::sb::CLIENT_TICK_END => ends += 1,
            id if id == play::sb::MOVE_PLAYER_POS => positions += 1,
            id => panic!("unexpected {id}"),
        }
    }
    assert_eq!(positions, 1);

    // updates after chunks
    let mut p = Writer::packet(play::cb::LIGHT_UPDATE);
    p.varint(1).varint(-1);
    let mut one = LightData { sky: vec![None; 26], block: vec![None; 26] };
    one.block[1] = Some(Nibbles::Full);
    encode::light(&mut p, &one);
    c.send(&p).unwrap();
    let WorldEvent::Light { pos, light, .. } = next(&events) else { panic!() };
    assert_eq!((pos.x, light.len(), light[0].as_ref().unwrap()[0], light[1].is_none()), (1, 24, 0xff, true));

    let mut p = Writer::packet(play::cb::BLOCK_UPDATE);
    p.position(-3, -60, 100).varint(9);
    c.send(&p).unwrap();
    assert!(matches!(next(&events), WorldEvent::Block(BlockPos { x: -3, y: -60, z: 100 }, 9)));

    let (sx, sy, sz) = (-2i64, -4i64, 3i64);
    let mut p = Writer::packet(play::cb::SECTION_BLOCKS_UPDATE);
    p.i64((sx & 0x3fffff) << 42 | (sz & 0x3fffff) << 20 | (sy & 0xfffff)).varint(1).varlong(7 << 12 | 1 << 8 | 2 << 4 | 3);
    c.send(&p).unwrap();
    let WorldEvent::Blocks(b) = next(&events) else { panic!() };
    assert_eq!(b, [(BlockPos { x: -31, y: -61, z: 50 }, 7)]);

    let mut p = Writer::packet(play::cb::FORGET_LEVEL_CHUNK);
    p.i32(-1).i32(2);
    c.send(&p).unwrap();
    assert!(matches!(next(&events), WorldEvent::Unload(ChunkPos { x: 2, z: -1 })));

    let mut p = Writer::packet(play::cb::SET_TIME);
    p.i64(1000).i64(6000).bool(true);
    c.send(&p).unwrap();
    assert!(matches!(next(&events), WorldEvent::Time { day: 6000 }));
    let mut p = Writer::packet(play::cb::SET_HEALTH);
    p.f32(19.5).varint(18).f32(5.0);
    c.send(&p).unwrap();
    assert!(matches!(next(&events), WorldEvent::Health { hp, food: 18 } if hp == 19.5));

    let text = Tag::Compound(vec![("text".into(), Tag::String("hello ".into())), ("extra".into(), Tag::List(vec![Tag::Compound(vec![("text".into(), Tag::String("world".into()))])]))]);
    let mut p = Writer::packet(play::cb::SYSTEM_CHAT);
    text.write(&mut p);
    p.bool(false);
    c.send(&p).unwrap();
    assert!(matches!(next(&events), WorldEvent::Chat(s) if s == "hello world"));
    let mut p = Writer::packet(play::cb::PLAYER_CHAT);
    p.varint(0).u128(5).varint(0).bool(false).str("hi there").i64(1).i64(0).varint(0).bool(false).varint(0).varint(1);
    Tag::String("Bob".into()).write(&mut p);
    p.bool(false);
    c.send(&p).unwrap();
    assert!(matches!(next(&events), WorldEvent::Chat(s) if s == "<Bob> hi there"));

    // entities
    let mut p = Writer::packet(play::cb::ADD_ENTITY);
    p.varint(9).u128(1).varint(30).f64(1.0).f64(2.0).f64(3.0).u8(0).u8(0).u8(64).u8(0).varint(0);
    c.send(&p).unwrap();
    assert!(matches!(next(&events), WorldEvent::EntitySpawn { id: 9, kind: 30, yaw, .. } if yaw == 90.0));
    let mut p = Writer::packet(play::cb::MOVE_ENTITY_POS);
    p.varint(9).i16(4096).i16(-2048).i16(0).bool(true);
    c.send(&p).unwrap();
    assert!(matches!(next(&events), WorldEvent::EntityMove { id: 9, pos, yaw, .. } if pos == DVec3::new(2.0, 1.5, 3.0) && yaw == 90.0));
    let mut p = Writer::packet(play::cb::ENTITY_POSITION_SYNC);
    p.varint(9).f64(10.0).f64(11.0).f64(12.0).f64(0.0).f64(0.0).f64(0.0).f32(45.0).f32(10.0).bool(true);
    c.send(&p).unwrap();
    assert!(matches!(next(&events), WorldEvent::EntityMove { pos, pitch, .. } if pos.x == 10.0 && pitch == 10.0));
    let mut p = Writer::packet(play::cb::REMOVE_ENTITIES);
    p.varint(1).varint(9);
    c.send(&p).unwrap();
    assert!(matches!(next(&events), WorldEvent::EntityRemove(v) if v == [9]));

    // actions
    client.chat("hello").unwrap();
    client.chat("/time set day").unwrap();
    client.held_slot(3).unwrap();
    client.start_dig(BlockPos { x: 1, y: 2, z: 3 }, vc_core::Dir::Up).unwrap();
    client.use_on(BlockPos { x: 1, y: 2, z: 3 }, vc_core::Dir::Up, [0.5, 1.0, 0.5], false).unwrap();
    client.swing().unwrap();
    client.respawn().unwrap();
    let ids: Vec<i32> = (0..7).map(|_| c.read().unwrap().0).collect();
    use play::sb;
    assert_eq!(ids, [sb::CHAT, sb::CHAT_COMMAND, sb::SET_CARRIED_ITEM, sb::PLAYER_ACTION, sb::USE_ITEM_ON, sb::SWING, sb::CLIENT_COMMAND]);

    // unknown, unneeded and broken packets are skipped, never fatal
    c.send(&Writer::packet(play::cb::UPDATE_RECIPES)).unwrap();
    c.send(&Writer::packet(9999)).unwrap();
    c.send(&Writer::packet(play::cb::BLOCK_UPDATE)).unwrap();
    let mut p = Writer::packet(play::cb::LEVEL_CHUNK_WITH_LIGHT);
    p.i32(0).i32(0).varint(0).varint(i32::MAX);
    c.send(&p).unwrap();
    keep_alive_round_trip(&mut c, 123);
    let mut p = Writer::packet(play::cb::PING);
    p.i32(31);
    c.send(&p).unwrap();
    c.expect(play::sb::PONG).unwrap();
    assert_eq!(client.skipped(), 2);

    // resource pack: declined, never downloaded
    let mut p = Writer::packet(play::cb::RESOURCE_PACK_PUSH);
    p.u128(8).str("http://127.0.0.1:1/x.zip").str("").bool(true).bool(false);
    c.send(&p).unwrap();
    let (body, _) = c.expect(play::sb::RESOURCE_PACK).unwrap();
    assert_eq!(body.last(), Some(&1));

    // back to configuration and into another dimension
    c.send(&Writer::packet(play::cb::START_CONFIGURATION)).unwrap();
    c.expect(play::sb::CONFIGURATION_ACKNOWLEDGED).unwrap();
    assert!(client.tick(state).is_err());
    c.expect(cfg::sb::CLIENT_INFORMATION).unwrap();
    c.configure((0, 256), 3).unwrap();
    c.join(43).unwrap();
    assert!(matches!(next(&events), WorldEvent::Login { entity: 43, min_y: 0, height: 256, .. }));
    let mut p = Writer::packet(play::cb::RESPAWN);
    p.varint(0).str("minecraft:overworld").i64(0).u8(0).i8(-1).bool(false).bool(false).bool(false).varint(0).varint(63).u8(0);
    c.send(&p).unwrap();
    assert!(matches!(next(&events), WorldEvent::Login { entity: 43, .. }));

    let mut p = Writer::packet(play::cb::DISCONNECT);
    Tag::String("bye".into()).write(&mut p);
    c.send(&p).unwrap();
    assert!(matches!(next(&events), WorldEvent::Disconnected(s) if s == "bye"));
    assert!(events.recv_timeout(WAIT).is_err());
}

#[test]
fn relative_teleport() {
    let (client, events, mut c) = start(LoginOptions::default(), WAIT);
    c.configure((-64, 384), 4).unwrap();
    c.join(1).unwrap();
    c.teleport(1, [10.0, 70.0, 10.0], 10.0, 5.0, 0).unwrap();
    c.teleport(2, [1.0, 2.0, 100.0], 20.0, 1.0, 0x1b).unwrap(); // x, y, yaw, pitch relative; z absolute
    next(&events);
    next(&events);
    let WorldEvent::MovePlayer { pos, yaw, pitch } = next(&events) else { panic!() };
    assert_eq!((pos, yaw, pitch), (DVec3::new(11.0, 72.0, 100.0), 30.0, 6.0));
    drop(client);
}

#[test]
fn online_mode_is_refused_with_a_clear_error() {
    let server = MockServer::bind().unwrap();
    let address = server.address.to_string();
    let t = thread::spawn(move || {
        let mut c = server.accept().unwrap();
        c.login(&LoginOptions { authenticate: true, ..Default::default() }).unwrap();
        assert!(c.read().is_err(), "nothing may be sent in reply");
    });
    let Err(e) = connect(Config { address, ..Default::default() }) else { panic!() };
    assert!(matches!(e, NetError::AuthRequired));
    assert!(e.to_string().contains("online-mode"));
    t.join().unwrap();
}

#[test]
fn silent_server_times_out() {
    let (_client, events, mut c) = start(LoginOptions::default(), Duration::from_millis(500));
    c.configure((-64, 384), 4).unwrap();
    let start = Instant::now();
    assert!(matches!(next(&events), WorldEvent::Disconnected(s) if s == "timed out"));
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn garbage_and_truncation_end_the_connection_cleanly() {
    for bytes in [&[0xffu8; 64][..], &[0x00], &[0x10, 0x00, 1, 2, 3], &[5, 100, 1, 2, 3, 4]] {
        let (_client, events, mut c) = start(LoginOptions::default(), WAIT);
        c.configure((-64, 384), 4).unwrap();
        c.w.write_raw(bytes).unwrap();
        drop(c);
        assert!(matches!(next(&events), WorldEvent::Disconnected(_)));
    }
}

#[test]
fn random_packet_bodies_are_survived() {
    let (client, events, mut c) = start(LoginOptions::default(), WAIT);
    c.configure((-64, 384), 4).unwrap();
    c.join(1).unwrap();
    let drain = thread::spawn(move || events.iter().count());
    let mut seed = 0x1234_5678_9abc_def1u64;
    let mut rand = move || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed };
    use play::cb;
    let skip = [cb::DISCONNECT, cb::TRANSFER, cb::START_CONFIGURATION, cb::LOGIN, cb::RESPAWN];
    // the client answers some of these, so keep reading while writing
    let mut reader = c.r;
    let answers = thread::spawn(move || {
        while let Ok(p) = reader.read_packet() {
            if Reader::new(&p).varint().unwrap() == play::sb::KEEP_ALIVE && p[1..] == 424242i64.to_be_bytes() { return true; }
        }
        false
    });
    for round in 0..150 {
        for id in 0..play::cb::NAMES.len() as i32 {
            if skip.contains(&id) || id == cb::KEEP_ALIVE { continue; }
            let mut p = Writer::packet(id);
            let n = rand() % if round % 10 == 0 { 3000 } else { 40 };
            for _ in 0..n { p.u8(rand() as u8); }
            c.w.write_packet(&p.0).unwrap();
        }
    }
    let mut p = Writer::packet(cb::KEEP_ALIVE);
    p.i64(424242);
    c.w.write_packet(&p.0).unwrap();
    assert!(answers.join().unwrap(), "connection did not survive");
    assert!(client.skipped() > 0);
    drop(client);
    drain.join().unwrap();
}

#[test]
fn status_ping() {
    let server = MockServer::bind().unwrap();
    let address = server.address.to_string();
    let t = thread::spawn(move || {
        let mut c = server.accept().unwrap();
        c.read().unwrap();
        c.read().unwrap();
        let mut p = Writer::packet(vc_net::ids::status::cb::STATUS_RESPONSE);
        p.str("{\"version\":{\"protocol\":774}}");
        c.send(&p).unwrap();
    });
    assert!(vc_net::status(&address).unwrap().contains("774"));
    t.join().unwrap();
    let _ = login::sb::HELLO;
}

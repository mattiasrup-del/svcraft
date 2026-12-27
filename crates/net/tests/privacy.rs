//! What a server can learn from us, and chat signing.
use std::sync::mpsc::Receiver;
use std::thread;
use std::time::Duration;
use vc_core::{BlockPos, WorldEvent};
use vc_net::codec::{Reader, Writer};
use vc_net::ids::{configuration as cfg, login, play};
use vc_net::mock::{LoginOptions, MockConn, MockServer};
use vc_net::nbt::Tag;
use vc_net::text::{for_display, for_sending, DefaultEnglish, DisplayLanguage};
use vc_net::{connect, ChatStatus, Client, Config, PlayerState};

const WAIT: Duration = Duration::from_secs(10);

fn start(cfg: Config) -> (Client, Receiver<WorldEvent>, MockConn) {
    let server = MockServer::bind().unwrap();
    let address = server.address.to_string();
    let t = thread::spawn(move || {
        let mut c = server.accept().unwrap();
        c.login(&LoginOptions::default()).unwrap();
        c
    });
    let (client, events) = connect(Config { address, ..cfg }).unwrap();
    (client, events, t.join().unwrap())
}

fn has(hay: &[u8], needle: &str) -> bool { hay.to_ascii_lowercase().windows(needle.len()).any(|w| w == needle.to_ascii_lowercase().as_bytes()) }

/// Records login, configuration and the first seconds of play, with a server that probes.
#[test]
fn nothing_identifies_features_or_settings() {
    let (client, events, mut c) = start(Config { username: "Tester".into(), ..Default::default() });
    // hello carries the name and the same offline id a vanilla client uses
    let hello = &c.log.iter().find(|p| p.0 == login::sb::HELLO && p.1.starts_with(&[6])).unwrap().1;
    let mut r = Reader::new(hello);
    assert_eq!(r.str(16).unwrap(), "Tester");
    assert_eq!(r.uuid().unwrap() >> 76 & 0xf, 3);
    c.log.clear();

    let mut p = Writer::packet(cfg::cb::CUSTOM_PAYLOAD);
    p.str("fabric:registry/sync").raw(&[1, 2, 3]);
    c.send(&p).unwrap();
    let mut p = Writer::packet(cfg::cb::COOKIE_REQUEST);
    p.str("probe:mods");
    c.send(&p).unwrap();
    let mut p = Writer::packet(cfg::cb::STORE_COOKIE);
    p.str("server:mine").byte_array(b"abc");
    c.send(&p).unwrap();
    let mut p = Writer::packet(cfg::cb::COOKIE_REQUEST);
    p.str("server:mine");
    c.send(&p).unwrap();
    c.configure((-64, 384), 4).unwrap();
    c.join(1).unwrap();
    c.teleport(1, [0.5, 64.0, 0.5], 0.0, 0.0, 0).unwrap();
    loop {
        if let WorldEvent::MovePlayer { pos, .. } = events.recv_timeout(WAIT).unwrap() {
            client.teleport_applied();
            for _ in 0..70 { client.tick(PlayerState { pos, ..Default::default() }).unwrap(); }
            break;
        }
    }
    let mut p = Writer::packet(play::cb::CUSTOM_PAYLOAD);
    p.str("minecraft:register").raw(b"examplemod:main");
    c.send(&p).unwrap();
    let mut p = Writer::packet(play::cb::KEEP_ALIVE);
    p.i64(9);
    c.send(&p).unwrap();
    c.expect(play::sb::KEEP_ALIVE).unwrap();

    for (_, body) in &c.log {
        for word in ["svcraft", "brand", "register", "fabric", "examplemod", "voice"] {
            assert!(!has(body, word), "{word} in {body:?}");
        }
    }
    // configuration: client information, two cookie answers, known packs, finish. Nothing else.
    let split = c.log.iter().position(|p| p.0 == cfg::sb::FINISH_CONFIGURATION && p.1.is_empty()).unwrap();
    let ids: Vec<i32> = c.log[..=split].iter().map(|p| p.0).collect();
    assert_eq!(ids, [cfg::sb::CLIENT_INFORMATION, cfg::sb::COOKIE_RESPONSE, cfg::sb::COOKIE_RESPONSE, cfg::sb::SELECT_KNOWN_PACKS, cfg::sb::FINISH_CONFIGURATION]);
    assert!(c.log[1].1.ends_with(&[0]), "no cookie the server did not store");
    assert!(c.log[2].1.ends_with(b"\x01\x03abc"));
    assert_eq!(c.log[3].1, [0]);
    use play::sb;
    let allowed = [sb::ACCEPT_TELEPORTATION, sb::MOVE_PLAYER_POS_ROT, sb::MOVE_PLAYER_POS, sb::PLAYER_LOADED, sb::CLIENT_TICK_END, sb::KEEP_ALIVE];
    for (id, _) in &c.log[split + 1..] { assert!(allowed.contains(id), "unexpected play packet {}", sb::NAMES[*id as usize]); }
}

#[test]
fn brand_only_when_asked() {
    let (_client, _events, mut c) = start(Config { send_brand: true, ..Default::default() });
    let (brand, _) = c.expect(cfg::sb::CUSTOM_PAYLOAD).unwrap();
    assert!(brand.ends_with(b"\x07SVCraft"));
}

#[test]
fn chat_is_unsigned_even_when_the_server_wants_signing() {
    for sign_chat in [false, true] {
        let (client, events, mut c) = start(Config { sign_chat, ..Default::default() });
        c.configure((-64, 384), 4).unwrap();
        c.join_secure(1, true).unwrap();
        assert!(matches!(events.recv_timeout(WAIT).unwrap(), WorldEvent::Login { .. }));
        let WorldEvent::Chat(line) = events.recv_timeout(WAIT).unwrap() else { panic!() };
        assert!(line.contains("requires signed chat"), "{line}");
        assert!(line.contains(if sign_chat { "not available yet" } else { "\"Sign chat messages\" is off" }));
        assert_eq!(client.chat_status(), ChatStatus::ServerRequiresSigning);
        // a second login packet (server transfer within the proxy) does not repeat the line
        c.join_secure(1, true).unwrap();
        assert!(matches!(events.recv_timeout(WAIT).unwrap(), WorldEvent::Login { .. }));

        // someone else's signed message: shown, and acknowledged in our next message
        let mut p = Writer::packet(play::cb::PLAYER_CHAT);
        p.varint(0).u128(5).varint(0).bool(true).raw(&[7; 256]).str("signed hi").i64(1).i64(0).varint(0).bool(false).varint(0).varint(1);
        Tag::String("Ann".into()).write(&mut p);
        p.bool(false);
        c.send(&p).unwrap();
        assert!(matches!(events.recv_timeout(WAIT).unwrap(), WorldEvent::Chat(s) if s == "<Ann> signed hi"));

        client.chat("hello").unwrap();
        client.chat("/msg Ann hi").unwrap();
        let (body, passed) = c.expect(play::sb::CHAT).unwrap();
        assert!(passed.iter().all(|&i| i != play::sb::CHAT_SESSION_UPDATE && i != play::sb::CHAT_COMMAND_SIGNED));
        let mut r = Reader::new(&body);
        assert_eq!(r.str(256).unwrap(), "hello");
        r.i64().unwrap();
        assert_eq!((r.i64().unwrap(), r.bool().unwrap()), (0, false), "no salt, no signature");
        assert_eq!((r.varint().unwrap(), r.bytes(3).unwrap()), (1, &[0, 0, 8][..]));
        assert_ne!(r.u8().unwrap(), 0);
        assert_eq!(r.remaining(), 0);
        let (cmd, passed) = c.expect(play::sb::CHAT_COMMAND).unwrap();
        assert!(passed.is_empty());
        assert_eq!(cmd, b"\x0amsg Ann hi");
        assert!(c.log.iter().all(|p| p.1.len() < 200), "nothing the size of a key or signature was sent");
    }
}

// ---- text the server can make us send back ----

const ENGLISH: &str = r#"{"block.minecraft.stone":"Stone","chat.type.text":"<%s> %s","swap":"%2$s before %1$s %%","key.keyboard.space":"Space","key.jump":"Jump"}"#;

fn english() -> DefaultEnglish { DefaultEnglish::from_jar_json(ENGLISH.as_bytes()).unwrap() }

/// A German player with a mod's and a pack's keys loaded and jump rebound.
fn players_view(t: &Tag) -> String {
    let mut lang = DisplayLanguage::from_json(br#"{"block.minecraft.stone":"Stein","options.title":"Optionen"}"#).unwrap();
    lang.overlay(br#"{"sodium.options.title":"Sodium Optionen","pack.only":"nur im Paket"}"#).unwrap();
    for_display(t, &lang, Some(&|bind| (bind == "key.jump").then(|| "G".to_string()))).into_string()
}

fn compound(entries: Vec<(&str, Tag)>) -> Tag { Tag::Compound(entries.into_iter().map(|(k, v)| (k.to_string(), v)).collect()) }
fn s(v: &str) -> Tag { Tag::String(v.into()) }
fn tr(key: &str) -> Tag { compound(vec![("translate", s(key))]) }

#[test]
fn sent_text_does_not_depend_on_the_player() {
    let send = |t: &Tag| for_sending(t, &english()).as_str().to_string();
    assert_eq!((send(&tr("block.minecraft.stone")), players_view(&tr("block.minecraft.stone"))), ("Stone".into(), "Stein".into()));
    // a mod's key and a pack's key give the raw key, or the fallback, as for anyone without them
    assert_eq!((send(&tr("sodium.options.title")), players_view(&tr("sodium.options.title"))), ("sodium.options.title".into(), "Sodium Optionen".into()));
    assert_eq!(send(&tr("pack.only")), "pack.only");
    assert_eq!(send(&compound(vec![("translate", s("pack.only")), ("fallback", s("plain"))])), "plain");
    let jump = compound(vec![("keybind", s("key.jump"))]);
    assert_eq!((send(&jump), players_view(&jump)), ("Space".into(), "G".into()));
    assert_eq!(send(&compound(vec![("keybind", s("key.sneak"))])), "key.keyboard.left.shift", "no name in this language file");
    assert_eq!(send(&compound(vec![("keybind", s("key.examplemod_open"))])), "key.examplemod_open");
    // nested components with arguments
    let nested = compound(vec![("translate", s("swap")), ("with", Tag::List(vec![tr("block.minecraft.stone"), compound(vec![("translate", s("chat.type.text")), ("with", Tag::List(vec![jump.clone(), Tag::Int(3)]))])])), ("extra", Tag::List(vec![tr("sodium.options.title")]))]);
    assert_eq!(send(&nested), "<Space> 3 before Stone %sodium.options.title");
    // very deep nesting stops instead of overflowing
    let mut deep = s("x");
    for _ in 0..5000 { deep = compound(vec![("translate", s("swap")), ("with", Tag::List(vec![deep.clone_shallow()]))]); }
    assert!(send(&deep).len() <= 8192);
    let mut w = Writer::new();
    let mut wire = s("x");
    for _ in 0..100 { wire = Tag::List(vec![wire]); }
    wire.write(&mut w);
    assert!(Tag::read(&mut Reader::new(&w.0)).is_err(), "too deep to be accepted at all");
    // arguments repeated by a server pattern cannot grow without limit
    let big = compound(vec![("translate", s("k")), ("fallback", s(&"%1$s".repeat(4000))), ("with", Tag::List(vec![s(&"é".repeat(4000))]))]);
    assert!(send(&big).len() <= 8192);
}

trait Shallow { fn clone_shallow(self) -> Tag; }
/// Keeps the test's own deep value from being cloned quadratically.
impl Shallow for Tag { fn clone_shallow(self) -> Tag { if depth(&self) > 80 { s("y") } else { self } } }
fn depth(t: &Tag) -> usize {
    match t {
        Tag::List(l) => 1 + l.iter().map(depth).max().unwrap_or(0),
        Tag::Compound(c) => 1 + c.iter().map(|e| depth(&e.1)).max().unwrap_or(0),
        _ => 0,
    }
}

#[test]
fn sign_anvil_and_book_send_the_neutral_text() {
    let (client, events, mut c) = start(Config::default());
    c.configure((-64, 384), 4).unwrap();
    c.join(1).unwrap();
    events.recv_timeout(WAIT).unwrap();
    let probe = for_sending(&compound(vec![("translate", s("sodium.options.title")), ("extra", Tag::List(vec![s(" "), compound(vec![("keybind", s("key.jump"))])]))]), &english());
    let line = [probe.clone(), Default::default(), Default::default(), Default::default()];
    client.sign_update(BlockPos { x: 1, y: 2, z: 3 }, true, &line).unwrap();
    client.rename_item(&probe).unwrap();
    client.edit_book(0, std::slice::from_ref(&probe), Some(&probe)).unwrap();
    let expect = "sodium.options.title Space";
    for id in [play::sb::SIGN_UPDATE, play::sb::RENAME_ITEM, play::sb::EDIT_BOOK] {
        let (body, _) = c.expect(id).unwrap();
        assert!(has(&body, expect), "{body:?}");
        assert!(!has(&body, "Optionen"));
    }
}

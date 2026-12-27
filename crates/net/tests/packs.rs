//! Server resource packs, against local servers only. Public addresses are stand-ins: the injected
//! dialer connects them to a loopback HTTP server, so nothing ever leaves this machine.
use flate2::{write::DeflateEncoder, Compression};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use vc_net::codec::{Reader, Writer};
use vc_net::ids::{configuration as cfg, play};
use vc_net::mock::{LoginOptions, MockServer};
use vc_net::packs::{check_zip, is_public, Dialer, DownloadFailed, Downloader, Limits, Wire};
use vc_net::{connect, Config, PackConfig, PackEvent, WorldEvent};

struct Entry<'a> { name: &'a str, data: &'a [u8], unpacked: Option<u32>, mode: u32 }
fn entry<'a>(name: &'a str, data: &'a [u8]) -> Entry<'a> { Entry { name, data, unpacked: None, mode: 0o100644 } }

fn zip(entries: &[Entry]) -> Vec<u8> {
    let (mut out, mut dir) = (Vec::new(), Vec::new());
    for e in entries {
        let mut z = DeflateEncoder::new(Vec::new(), Compression::best());
        z.write_all(e.data).unwrap();
        let packed = z.finish().unwrap();
        let unpacked = e.unpacked.unwrap_or(e.data.len() as u32);
        let at = out.len() as u32;
        let le = |v: &mut Vec<u8>, a: &[u16]| a.iter().for_each(|x| v.extend(x.to_le_bytes()));
        out.extend(b"PK\x03\x04");
        le(&mut out, &[20, 0, 8, 0, 0]);
        for v in [0u32, packed.len() as u32, unpacked] { out.extend(v.to_le_bytes()); }
        le(&mut out, &[e.name.len() as u16, 0]);
        out.extend(e.name.as_bytes());
        out.extend(&packed);
        dir.extend(b"PK\x01\x02");
        le(&mut dir, &[0x0314, 20, 0, 8, 0, 0]);
        for v in [0u32, packed.len() as u32, unpacked] { dir.extend(v.to_le_bytes()); }
        le(&mut dir, &[e.name.len() as u16, 0, 0, 0, 0]);
        dir.extend((e.mode << 16).to_le_bytes());
        dir.extend(at.to_le_bytes());
        dir.extend(e.name.as_bytes());
    }
    let start = out.len() as u32;
    out.extend(&dir);
    out.extend(b"PK\x05\x06");
    for v in [0u16, 0, entries.len() as u16, entries.len() as u16] { out.extend(v.to_le_bytes()); }
    out.extend((dir.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend([0, 0]);
    out
}

fn good_zip() -> Vec<u8> { zip(&[entry("pack.mcmeta", b"{}"), entry("assets/minecraft/x.png", &[5; 100])]) }

/// Loopback HTTP server: answers by path, records request heads.
fn http(routes: Vec<(&'static str, Vec<u8>)>) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = l.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    thread::spawn(move || {
        for s in l.incoming() {
            let mut s = s.unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut head = String::new();
            while r.read_line(&mut head).unwrap() > 2 {}
            let path = head.split(' ').nth(1).unwrap_or("").to_string();
            if head.is_empty() {
                continue; // connected and dropped without a request
            }
            log.lock().unwrap().push(head);
            let reply = routes.iter().find(|x| x.0 == path).map_or(b"HTTP/1.1 404 No\r\n\r\n".to_vec(), |x| x.1.clone());
            let _ = s.write_all(&reply);
        }
    });
    (address, seen)
}
fn ok(body: &[u8]) -> Vec<u8> { [format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes(), body].concat() }
fn redirect(to: &str) -> Vec<u8> { format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n").into_bytes() }

struct Fake {
    /// host -> successive DNS answers (the last one repeats)
    names: Mutex<HashMap<&'static str, Vec<Vec<&'static str>>>>,
    server: SocketAddr,
    peer: Option<IpAddr>,
    dialed: Mutex<Vec<SocketAddr>>,
    lookups: Mutex<usize>,
}
impl Fake {
    fn new(server: SocketAddr, names: &[(&'static str, Vec<Vec<&'static str>>)]) -> Fake {
        Fake { names: Mutex::new(names.iter().cloned().collect()), server, peer: None, dialed: Default::default(), lookups: Default::default() }
    }
}
impl Dialer for Fake {
    fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        *self.lookups.lock().unwrap() += 1;
        if let Ok(ip) = host.parse::<IpAddr>() { return Ok(vec![SocketAddr::new(ip, port)]); }
        let mut n = self.names.lock().unwrap();
        let answers = n.get_mut(host).ok_or(io::ErrorKind::NotFound)?;
        let a = if answers.len() > 1 { answers.remove(0) } else { answers[0].clone() };
        Ok(a.iter().map(|ip| SocketAddr::new(ip.parse().unwrap(), port)).collect())
    }
    fn dial(&self, addr: SocketAddr, _timeout: Duration) -> io::Result<(Box<dyn Wire>, IpAddr)> {
        self.dialed.lock().unwrap().push(addr);
        // 203.x stand-ins: 9.9.9.9 is "a closed public port"
        if addr.ip().to_string() == "9.9.9.9" { return Err(io::ErrorKind::ConnectionRefused.into()); }
        Ok((Box::new(TcpStream::connect(self.server)?), self.peer.unwrap_or(addr.ip())))
    }
}

const PUBLIC: &str = "93.184.216.34";
const STEP: Duration = Duration::from_millis(200);

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("svcraft-net-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}
fn downloader(name: &str, fake: Arc<Fake>) -> Downloader {
    let limits = Limits { max_bytes: 10_000, max_unpacked: 100_000, failure_step: STEP, time: Duration::from_secs(5), ..Default::default() };
    Downloader::new(&PackConfig { limits, dialer: Some(fake), ..PackConfig::new(dir(name)) })
}

#[test]
fn only_public_addresses() {
    for no in ["127.0.0.1", "127.9.9.9", "0.0.0.0", "10.1.2.3", "172.16.0.1", "172.31.0.1", "192.168.0.1", "169.254.169.254", "100.64.0.1", "100.127.255.255", "198.18.0.1", "224.0.0.1", "255.255.255.255",
        "::1", "::", "fe80::1", "fc00::1", "fd12::1", "ff02::1", "::ffff:127.0.0.1", "::ffff:192.168.1.1", "::ffff:100.64.0.1", "::10.0.0.1", "64:ff9b::7f00:1", "2002:7f00:1::", "2001:db8::1", "2001::1"] {
        assert!(!is_public(no.parse().unwrap()), "{no}");
    }
    for yes in [PUBLIC, "1.1.1.1", "100.63.255.255", "100.128.0.1", "172.32.0.1", "169.253.0.1", "2606:4700::1111", "::ffff:1.1.1.1"] {
        assert!(is_public(yes.parse().unwrap()), "{yes}");
    }
}

#[test]
fn downloads_without_identifying_headers_into_a_per_server_cache() {
    let pack = good_zip();
    let chunked = [b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec(), format!("{:x}\r\n", pack.len()).into_bytes(), pack.clone(), b"\r\n0\r\n\r\n".to_vec()].concat();
    let (server, seen) = http(vec![("/a.zip", redirect("/b.zip?k=1")), ("/b.zip?k=1", chunked)]);
    let fake = Arc::new(Fake::new(server, &[("packs.example", vec![vec![PUBLIC]])]));
    let d = downloader("ok", fake.clone());
    let a = d.fetch("10.0.0.1:25565", "http://packs.example/a.zip", "").unwrap();
    assert_eq!(std::fs::read(&a).unwrap(), pack);
    let b = d.fetch("10.0.0.2:25565", "http://packs.example/a.zip", "").unwrap();
    assert_ne!(a.parent(), b.parent());
    assert_eq!(seen.lock().unwrap()[0], "GET /a.zip HTTP/1.1\r\nHost: packs.example\r\nAccept: */*\r\nConnection: close\r\n\r\n");
    // a matching hash is served from this server's cache; a wrong hash is refused
    let requests = seen.lock().unwrap().len();
    let sha: String = <sha1::Sha1 as sha1::Digest>::digest(&pack).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(d.fetch("10.0.0.1:25565", "http://packs.example/a.zip", &sha).unwrap(), a);
    assert_eq!(seen.lock().unwrap().len(), requests);
    assert_eq!(d.fetch("10.0.0.3:1", "http://packs.example/a.zip", &"0".repeat(40)), Err(DownloadFailed));
}

#[test]
fn rebinding_and_private_redirects_are_refused() {
    let (server, seen) = http(vec![("/p.zip", ok(&good_zip())), ("/r", redirect("http://inside.example/p.zip")), ("/ip", redirect("http://[::ffff:10.0.0.1]/p.zip")), ("/loop", redirect("/loop"))]);
    let names = [("rebind.example", vec![vec![PUBLIC], vec!["127.0.0.1"]]), ("mixed.example", vec![vec![PUBLIC, "192.168.1.1"]]), ("inside.example", vec![vec!["192.168.1.1"]]), ("ok.example", vec![vec![PUBLIC]])];
    let fake = Arc::new(Fake::new(server, &names));
    let d = downloader("rebind", fake.clone());
    // one lookup, and the connection goes to the address that was checked
    d.fetch("s", "http://rebind.example/p.zip", "").unwrap();
    assert_eq!((*fake.lookups.lock().unwrap(), fake.dialed.lock().unwrap().clone()), (1, vec![format!("{PUBLIC}:80").parse().unwrap()]));
    for url in ["http://rebind.example/p.zip?again", "http://mixed.example/p.zip", "http://ok.example/r", "http://ok.example/ip", "http://ok.example/loop", "file:///etc/passwd", "ftp://ok.example/p.zip", "http://u@ok.example/p.zip", "http://ok.example/a b"] {
        assert_eq!(d.fetch("s", url, ""), Err(DownloadFailed), "{url}");
    }
    assert!(fake.dialed.lock().unwrap().iter().all(|a| is_public(a.ip())), "something private was dialed");
    // and a connection that turns out to be somewhere private is dropped before any request
    let before = seen.lock().unwrap().len();
    let mut lying = Fake::new(server, &names);
    lying.peer = Some("10.0.0.5".parse().unwrap());
    assert_eq!(downloader("peer", Arc::new(lying)).fetch("s", "http://ok.example/p.zip", ""), Err(DownloadFailed));
    assert_eq!(seen.lock().unwrap().len(), before);
}

#[test]
fn every_failure_looks_the_same() {
    let (server, _) = http(vec![("/big", ok(&[0; 20_000])), ("/endless", [b"HTTP/1.1 200 OK\r\n\r\n".to_vec(), vec![0; 20_000]].concat()), ("/short", b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\nabc".to_vec())]);
    let fake = Arc::new(Fake::new(server, &[("ok.example", vec![vec![PUBLIC]]), ("closed.example", vec![vec!["9.9.9.9"]])]));
    let d = downloader("same", fake);
    for url in ["http://127.0.0.1:25565/x", "http://127.0.0.1:1/x", "http://192.168.0.1/x", "http://100.64.1.1/x", "http://[fe80::1]/x", "http://[::1]/x", "http://closed.example/x", "http://nx.example/x",
        "http://ok.example/404", "http://ok.example/big", "http://ok.example/endless", "http://ok.example/short", "nonsense"] {
        let start = Instant::now();
        assert_eq!(d.fetch("s", url, ""), Err(DownloadFailed), "{url}");
        let t = start.elapsed();
        assert!(t >= STEP && t < STEP * 2, "{url}: {t:?}");
    }
}

#[test]
fn hostile_archives() {
    let zeros = vec![0u8; 1_000_000];
    check_zip(&good_zip(), 10, 1000).unwrap();
    let bad = [
        ("bomb", zip(&[entry("a", &zeros)])),
        ("lying bomb", zip(&[Entry { unpacked: Some(10), ..entry("a", &zeros) }])),
        ("traversal", zip(&[entry("../evil", b"x")])),
        ("inner traversal", zip(&[entry("assets/../../evil", b"x")])),
        ("absolute", zip(&[entry("/etc/x", b"x")])),
        ("backslash", zip(&[entry("..\\evil", b"x")])),
        ("drive", zip(&[entry("c:evil", b"x")])),
        ("symlink", zip(&[Entry { mode: 0o120777, ..entry("link", b"/etc") }])),
        ("duplicate", zip(&[entry("a", b"1"), entry("a", b"2")])),
        ("not a zip", b"hello".to_vec()),
    ];
    for (what, z) in &bad { assert!(check_zip(z, 10, 100_000).is_err(), "{what}"); }
    assert!(check_zip(&zip(&[entry("a", b""), entry("b", b"")]), 1, 100).is_err(), "too many entries");
    // random damage never panics
    let good = good_zip();
    let mut seed = 99u64;
    for _ in 0..20_000 {
        let mut z = good.clone();
        for _ in 0..3 {
            seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17;
            let i = seed as usize % z.len();
            z[i] = (seed >> 32) as u8;
        }
        let _ = check_zip(&z, 10, 100_000);
    }
}

fn pack_status(body: &[u8]) -> i32 {
    let mut r = Reader::new(body);
    r.uuid().unwrap();
    r.varint().unwrap()
}

#[test]
fn nothing_is_fetched_without_a_yes() {
    let (web, seen) = http(vec![("/p.zip", ok(&good_zip()))]);
    let fake = Arc::new(Fake::new(web, &[("packs.example", vec![vec![PUBLIC]])]));
    let cache = dir("flow");
    let packs = PackConfig { dialer: Some(fake.clone()), limits: Limits { failure_step: STEP, ..Default::default() }, ..PackConfig::new(cache.clone()) };
    let server = MockServer::bind().unwrap();
    let address = server.address.to_string();
    let t = thread::spawn(move || {
        let mut c = server.accept().unwrap();
        c.login(&LoginOptions::default()).unwrap();
        c
    });
    let (client, events) = connect(Config { address, packs: Some(packs), ..Default::default() }).unwrap();
    let mut c = t.join().unwrap();
    let push = |id: i32, pack: u128, url: &str| {
        let mut p = Writer::packet(id);
        p.u128(pack).str(url).str("").bool(true).bool(true);
        vc_net::nbt::Tag::String("please".into()).write(&mut p);
        p
    };
    let next = || {
        for _ in 0..500 {
            if let Some(e) = client.next_pack_event() { return e; }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("no pack event")
    };
    // during configuration
    c.send(&push(cfg::cb::RESOURCE_PACK_PUSH, 1, "http://packs.example/p.zip")).unwrap();
    let PackEvent::Offer(o) = next() else { panic!() };
    assert_eq!((o.host.as_str(), o.host_differs, o.required, o.prompt.as_deref()), ("packs.example", true, true, Some("please")));
    thread::sleep(Duration::from_millis(100));
    assert!(fake.dialed.lock().unwrap().is_empty() && *fake.lookups.lock().unwrap() == 0, "touched the network before the answer");
    client.answer_pack(1, true).unwrap();
    assert_eq!(pack_status(&c.expect(cfg::sb::RESOURCE_PACK).unwrap().0), 3);
    assert_eq!(pack_status(&c.expect(cfg::sb::RESOURCE_PACK).unwrap().0), 4);
    let PackEvent::Ready { id: 1, path } = next() else { panic!() };
    assert!(path.starts_with(&cache));
    client.report_pack(1, true);
    assert_eq!(pack_status(&c.expect(cfg::sb::RESOURCE_PACK).unwrap().0), 0);
    assert!(client.answer_pack(1, true).is_err());
    c.configure((-64, 384), 4).unwrap();
    c.join(1).unwrap();
    assert!(matches!(events.recv_timeout(Duration::from_secs(5)).unwrap(), WorldEvent::Login { .. }));
    // in play: the remembered yes for this server and host, then a pop
    c.send(&push(play::cb::RESOURCE_PACK_PUSH, 2, "http://packs.example/p.zip")).unwrap();
    assert_eq!(pack_status(&c.expect(play::sb::RESOURCE_PACK).unwrap().0), 3);
    assert_eq!(pack_status(&c.expect(play::sb::RESOURCE_PACK).unwrap().0), 4);
    assert!(matches!(next(), PackEvent::Ready { id: 2, .. }));
    let mut p = Writer::packet(play::cb::RESOURCE_PACK_POP);
    p.bool(true).u128(2);
    c.send(&p).unwrap();
    assert!(matches!(next(), PackEvent::Pop(Some(2))));
    // a new host asks again; no is reported as declined; a local URL fails like any other
    c.send(&push(play::cb::RESOURCE_PACK_PUSH, 3, "http://10.0.0.1/p.zip")).unwrap();
    assert!(matches!(next(), PackEvent::Offer(_)));
    client.answer_pack(3, false).unwrap();
    assert_eq!(pack_status(&c.expect(play::sb::RESOURCE_PACK).unwrap().0), 1);
    c.send(&push(play::cb::RESOURCE_PACK_PUSH, 4, "http://127.0.0.1:25565/p.zip")).unwrap();
    assert!(matches!(next(), PackEvent::Offer(_)));
    let requests = seen.lock().unwrap().len();
    client.answer_pack(4, true).unwrap();
    assert_eq!(pack_status(&c.expect(play::sb::RESOURCE_PACK).unwrap().0), 3);
    assert_eq!(pack_status(&c.expect(play::sb::RESOURCE_PACK).unwrap().0), 2);
    assert!(matches!(next(), PackEvent::Failed { id: 4 }));
    assert_eq!(seen.lock().unwrap().len(), requests);
}

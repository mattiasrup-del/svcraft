//! A deliberately small HTTP(S) GET.
use super::{check_zip, Consent, PackConfig};
use sha1::{Digest, Sha1};
use std::fs;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Why is deliberately not said: a server must not learn whether an address was refused, closed or slow.
#[derive(Debug, PartialEq, Eq)]
pub struct DownloadFailed;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_bytes: u64,
    pub max_unpacked: u64,
    pub max_entries: usize,
    pub redirects: usize,
    /// For the whole download, redirects included.
    pub time: Duration,
    /// A failure is only reported at a multiple of this after the start.
    pub failure_step: Duration,
}
impl Default for Limits {
    fn default() -> Self {
        Limits { max_bytes: 250 << 20, max_unpacked: 1 << 30, max_entries: 65000, redirects: 3, time: Duration::from_secs(120), failure_step: Duration::from_secs(5) }
    }
}

pub trait Wire: Read + Write {
    fn set_timeout(&self, d: Duration) -> io::Result<()>;
}
impl Wire for TcpStream {
    fn set_timeout(&self, d: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(d))?;
        self.set_write_timeout(Some(d))
    }
}

pub trait Dialer: Send + Sync {
    fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>>;
    /// Connects and reports the address it is really connected to.
    fn dial(&self, addr: SocketAddr, timeout: Duration) -> io::Result<(Box<dyn Wire>, IpAddr)>;
}

#[derive(Default)]
pub struct SystemDialer { pub proxy: Option<SocketAddr> }
impl Dialer for SystemDialer {
    fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> { Ok((host, port).to_socket_addrs()?.collect()) }
    fn dial(&self, addr: SocketAddr, timeout: Duration) -> io::Result<(Box<dyn Wire>, IpAddr)> {
        let Some(proxy) = self.proxy else {
            let s = TcpStream::connect_timeout(&addr, timeout)?;
            let peer = s.peer_addr()?.ip();
            return Ok((Box::new(s), peer));
        };
        // SOCKS5 to the address we checked, so the proxy does no name lookup of its own.
        let mut s = TcpStream::connect_timeout(&proxy, timeout)?;
        s.set_timeout(timeout)?;
        s.write_all(&[5, 1, 0])?;
        let mut hello = [0u8; 2];
        s.read_exact(&mut hello)?;
        let mut req = vec![5, 1, 0];
        match addr.ip() {
            IpAddr::V4(a) => { req.push(1); req.extend(a.octets()); }
            IpAddr::V6(a) => { req.push(4); req.extend(a.octets()); }
        }
        req.extend(addr.port().to_be_bytes());
        s.write_all(&req)?;
        let mut head = [0u8; 4];
        s.read_exact(&mut head)?;
        if hello != [5, 0] || head[0] != 5 || head[1] != 0 { return Err(io::ErrorKind::ConnectionRefused.into()); }
        let mut bound = vec![0u8; if head[3] == 4 { 18 } else { 6 }];
        s.read_exact(&mut bound)?;
        Ok((Box::new(s), addr.ip()))
    }
}

/// Only ordinary public unicast addresses.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => is_public_v4(a),
        IpAddr::V6(a) => match a.to_ipv4_mapped() {
            Some(v4) => is_public_v4(v4),
            None => is_public_v6(a),
        },
    }
}
fn is_public_v4(a: Ipv4Addr) -> bool {
    let [x, y, z, _] = a.octets();
    !(x == 0 || x == 10 || x == 127 || x >= 224
        || (x == 100 && (64..128).contains(&y))
        || (x == 169 && y == 254)
        || (x == 172 && (16..32).contains(&y))
        || (x == 192 && y == 168)
        || (x == 192 && y == 0 && (z == 0 || z == 2))
        || (x == 192 && y == 88 && z == 99)
        || (x == 198 && (y == 18 || y == 19))
        || (x == 198 && y == 51 && z == 100)
        || (x == 203 && y == 0 && z == 113))
}
fn is_public_v6(a: Ipv6Addr) -> bool {
    let s = a.segments();
    // global unicast 2000::/3, without the special ranges and the ones that carry an IPv4 address
    s[0] & 0xe000 == 0x2000
        && !(s[0] == 0x2001 && s[1] < 0x0200)
        && !(s[0] == 0x2001 && s[1] == 0x0db8)
        && s[0] != 0x2002
        && !(s[0] == 0x3fff && s[1] < 0x1000)
}

pub(crate) struct Url { pub tls: bool, pub host: String, pub port: u16, pub path: String }
impl Url {
    pub(crate) fn parse(s: &str) -> Option<Url> {
        if s.len() > 8192 || !s.bytes().all(|b| (0x21..0x7f).contains(&b)) { return None; }
        let (scheme, rest) = s.split_once("://")?;
        let tls = match scheme.to_ascii_lowercase().as_str() { "http" => false, "https" => true, _ => return None };
        let cut = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(cut);
        if authority.contains('@') || authority.contains('%') { return None; }
        let (host, port) = if let Some(r) = authority.strip_prefix('[') {
            let (h, p) = r.split_once(']')?;
            h.parse::<Ipv6Addr>().ok()?;
            (h, p.strip_prefix(':').map_or(if p.is_empty() { Some("") } else { None }, Some)?)
        } else {
            authority.split_once(':').unwrap_or((authority, ""))
        };
        if host.is_empty() || host.contains(['[', ']', '\\']) { return None; }
        let port = if port.is_empty() { if tls { 443 } else { 80 } } else { port.parse().ok()? };
        let tail = tail.split('#').next().unwrap_or("");
        let path = if tail.starts_with('/') { tail.to_string() } else { format!("/{tail}") };
        Some(Url { tls, host: host.to_ascii_lowercase(), port, path })
    }
    fn host_header(&self) -> String {
        let h = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        if self.port == if self.tls { 443 } else { 80 } { h } else { format!("{h}:{}", self.port) }
    }
    fn follow(&self, location: &str) -> Option<Url> {
        if location.contains("://") { return Url::parse(location); }
        if let Some(r) = location.strip_prefix("//") { return Url::parse(&format!("{}://{r}", if self.tls { "https" } else { "http" })); }
        if !location.starts_with('/') { return None; }
        Url::parse(&format!("{}://{}{location}", if self.tls { "https" } else { "http" }, self.host_header()))
    }
}

/// Reads with whatever is left of the total time.
struct Timed { wire: Box<dyn Wire>, deadline: Instant }
impl Timed {
    fn arm(&self) -> io::Result<()> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
        self.wire.set_timeout(left)
    }
}
impl Read for Timed {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> { self.arm()?; self.wire.read(b) }
}
impl Write for Timed {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> { self.arm()?; self.wire.write(b) }
    fn flush(&mut self) -> io::Result<()> { self.wire.flush() }
}

// ring rather than aws-lc: no cmake or nasm needed for the Windows build (no post-quantum key exchange).
#[allow(deprecated)]
fn tls(stream: Timed, host: &str) -> Result<Box<dyn ReadWrite>, DownloadFailed> {
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions().map_err(|_| DownloadFailed)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|_| DownloadFailed)?;
    let conn = rustls::ClientConnection::new(Arc::new(config), name).map_err(|_| DownloadFailed)?;
    Ok(Box::new(rustls::StreamOwned::new(conn, stream)))
}
trait ReadWrite: Read + Write {}
impl<T: Read + Write> ReadWrite for T {}

enum Response { Redirect(String), Body(Framing) }
enum Framing { Length(u64), Chunked, Close }

fn line(r: &mut impl Read, budget: &mut usize) -> Result<String, DownloadFailed> {
    let mut out = Vec::new();
    let mut b = [0u8; 1];
    loop {
        r.read_exact(&mut b).map_err(|_| DownloadFailed)?;
        *budget = budget.checked_sub(1).ok_or(DownloadFailed)?;
        if b[0] == b'\n' { break; }
        out.push(b[0]);
    }
    if out.last() == Some(&b'\r') { out.pop(); }
    String::from_utf8(out).map_err(|_| DownloadFailed)
}

fn head(r: &mut impl Read) -> Result<Response, DownloadFailed> {
    let mut budget = 16 * 1024;
    let status = line(r, &mut budget)?;
    let code: u16 = status.strip_prefix("HTTP/1.").and_then(|s| s.split(' ').nth(1)).and_then(|c| c.parse().ok()).ok_or(DownloadFailed)?;
    let (mut location, mut framing) = (None, Framing::Close);
    loop {
        let l = line(r, &mut budget)?;
        if l.is_empty() { break; }
        let Some((k, v)) = l.split_once(':') else { continue };
        let v = v.trim();
        if k.eq_ignore_ascii_case("location") { location = Some(v.to_string()); }
        if k.eq_ignore_ascii_case("content-length") && !matches!(framing, Framing::Chunked) { framing = Framing::Length(v.parse().map_err(|_| DownloadFailed)?); }
        if k.eq_ignore_ascii_case("transfer-encoding") {
            if !v.eq_ignore_ascii_case("chunked") { return Err(DownloadFailed); }
            framing = Framing::Chunked;
        }
    }
    match code {
        200 => Ok(Response::Body(framing)),
        301 | 302 | 303 | 307 | 308 => location.map(Response::Redirect).ok_or(DownloadFailed),
        _ => Err(DownloadFailed),
    }
}

fn body(r: &mut impl Read, framing: Framing, max: u64, out: &mut Vec<u8>) -> Result<(), DownloadFailed> {
    let take = |r: &mut dyn Read, n: u64, out: &mut Vec<u8>| -> Result<(), DownloadFailed> {
        if n.saturating_add(out.len() as u64) > max { return Err(DownloadFailed); }
        let got = r.take(n).read_to_end(out).map_err(|_| DownloadFailed)?;
        if got as u64 != n { return Err(DownloadFailed); }
        Ok(())
    };
    match framing {
        Framing::Length(n) => take(r, n, out),
        Framing::Close => {
            r.take(max + 1).read_to_end(out).map_err(|_| DownloadFailed)?;
            if out.len() as u64 > max { Err(DownloadFailed) } else { Ok(()) }
        }
        Framing::Chunked => {
            let mut budget = 1 << 20;
            loop {
                let l = line(r, &mut budget)?;
                let n = u64::from_str_radix(l.split(';').next().unwrap_or("").trim(), 16).map_err(|_| DownloadFailed)?;
                if n == 0 { return Ok(()); }
                take(r, n, out)?;
                if !line(r, &mut budget)?.is_empty() { return Err(DownloadFailed); }
            }
        }
    }
}

fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }
fn sha1_hex(b: &[u8]) -> String { hex(&Sha1::digest(b)) }

pub struct Downloader {
    dialer: Arc<dyn Dialer>,
    limits: Limits,
    dir: PathBuf,
    pub consent: Consent,
}

impl Downloader {
    pub fn new(c: &PackConfig) -> Downloader {
        let dialer = c.dialer.clone().unwrap_or_else(|| Arc::new(SystemDialer { proxy: c.proxy }));
        Downloader { dialer, limits: c.limits, dir: c.dir.clone(), consent: Consent::load(c.dir.join("consent.txt")) }
    }

    /// Fetches a pack for `server` into its own cache. Call only after the player said yes.
    pub fn fetch(&self, server: &str, url: &str, hash: &str) -> Result<PathBuf, DownloadFailed> {
        let start = Instant::now();
        let result = self.try_fetch(server, url, hash, start + self.limits.time);
        if result.is_err() {
            let step = self.limits.failure_step.as_nanos().max(1);
            let target = (start.elapsed().as_nanos() / step + 1) * step;
            std::thread::sleep(Duration::from_nanos(target as u64).saturating_sub(start.elapsed()));
        }
        result
    }

    fn try_fetch(&self, server: &str, url: &str, hash: &str, deadline: Instant) -> Result<PathBuf, DownloadFailed> {
        let wanted = (hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hash.to_ascii_lowercase());
        let folder = self.dir.join(sha1_hex(server.as_bytes()));
        let file = folder.join(format!("{}.zip", sha1_hex(url.as_bytes())));
        fs::create_dir_all(&folder).map_err(|_| DownloadFailed)?;
        let plain = |p: &Path, dir: bool| fs::symlink_metadata(p).is_ok_and(|m| if dir { m.is_dir() } else { m.is_file() });
        if !plain(&folder, true) { return Err(DownloadFailed); }
        if let Some(w) = &wanted {
            if plain(&file, false) && fs::read(&file).is_ok_and(|b| &sha1_hex(&b) == w) { return Ok(file); }
        }
        let data = self.get(Url::parse(url).ok_or(DownloadFailed)?, deadline)?;
        if wanted.is_some_and(|w| w != sha1_hex(&data)) { return Err(DownloadFailed); }
        check_zip(&data, self.limits.max_entries, self.limits.max_unpacked).map_err(|_| DownloadFailed)?;
        let part = folder.join(format!("{:016x}.part", rand::random::<u64>()));
        let written = fs::OpenOptions::new().write(true).create_new(true).open(&part).and_then(|mut f| f.write_all(&data));
        // rename replaces a link at the destination instead of following it
        if written.and_then(|()| fs::rename(&part, &file)).is_err() {
            let _ = fs::remove_file(&part);
            return Err(DownloadFailed);
        }
        Ok(file)
    }

    fn get(&self, mut url: Url, deadline: Instant) -> Result<Vec<u8>, DownloadFailed> {
        for _ in 0..=self.limits.redirects {
            let found = self.dialer.resolve(&url.host, url.port).map_err(|_| DownloadFailed)?;
            // One non-public answer is enough to refuse the name.
            if found.is_empty() || !found.iter().all(|a| is_public(a.ip())) { return Err(DownloadFailed); }
            // Connect to an address that was checked; the name is not looked up again.
            let (wire, peer) = found.iter().take(4).find_map(|&a| {
                let left = deadline.saturating_duration_since(Instant::now()).min(Duration::from_secs(10));
                if left.is_zero() { return None; }
                self.dialer.dial(a, left).ok()
            }).ok_or(DownloadFailed)?;
            if !is_public(peer) { return Err(DownloadFailed); }
            let timed = Timed { wire, deadline };
            let mut stream: Box<dyn ReadWrite> = if url.tls { tls(timed, &url.host)? } else { Box::new(timed) };
            // Nothing that names the player, the client or where the link came from.
            let request = format!("GET {} HTTP/1.1\r\nHost: {}\r\nAccept: */*\r\nConnection: close\r\n\r\n", url.path, url.host_header());
            stream.write_all(request.as_bytes()).map_err(|_| DownloadFailed)?;
            stream.flush().map_err(|_| DownloadFailed)?;
            match head(&mut stream)? {
                Response::Redirect(to) => url = url.follow(&to).ok_or(DownloadFailed)?,
                Response::Body(framing) => {
                    let mut out = Vec::new();
                    body(&mut stream, framing, self.limits.max_bytes, &mut out)?;
                    return Ok(out);
                }
            }
        }
        Err(DownloadFailed)
    }
}

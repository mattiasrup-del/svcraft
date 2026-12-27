//! Server resource packs. A pack address is chosen by the server and could be used to find out where the
//! player is or to probe their network, so: nothing is fetched without a yes; only public addresses,
//! checked on the address really connected to and after every redirect; no identifying headers; one
//! uniform failure; a cache per server; strict size, time and archive limits.
mod download;
mod zipcheck;

pub use download::{is_public, Dialer, DownloadFailed, Downloader, Limits, SystemDialer, Wire};
pub use zipcheck::check_zip;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct PackConfig {
    /// Holds the per-server caches and the remembered answers.
    pub dir: PathBuf,
    /// Optional SOCKS5 proxy (no login) for pack downloads only.
    pub proxy: Option<std::net::SocketAddr>,
    pub limits: Limits,
    /// How hosts are resolved and reached; tests replace it.
    pub dialer: Option<Arc<dyn Dialer>>,
}
impl PackConfig {
    pub fn new(dir: PathBuf) -> PackConfig { PackConfig { dir, proxy: None, limits: Limits::default(), dialer: None } }
}

/// What the player is asked before anything is fetched.
#[derive(Clone, Debug)]
pub struct PackRequest {
    pub id: u128,
    pub url: String,
    /// Full host name of the download, to be shown.
    pub host: String,
    /// The download is not from the game server's own address.
    pub host_differs: bool,
    /// SHA-1 as 40 hex digits, or something else (then not checked).
    pub hash: String,
    /// The server says it will disconnect a player who declines.
    pub required: bool,
    pub prompt: Option<String>,
}
impl PackRequest {
    pub(crate) fn new(id: u128, url: String, hash: String, required: bool, prompt: Option<String>, server_host: &str) -> PackRequest {
        let host = download::Url::parse(&url).map(|u| u.host).unwrap_or_default();
        PackRequest { id, host_differs: host != server_host, host, url, hash, required, prompt }
    }
    pub fn url_is_web(&self) -> bool { !self.host.is_empty() }
}

#[derive(Clone, Debug)]
pub enum PackEvent {
    Offer(PackRequest),
    /// The server withdrew one pack, or all of them.
    Pop(Option<u128>),
    /// Downloaded and checked; load it, then call `Client::report_pack`.
    Ready { id: u128, path: PathBuf },
    Failed { id: u128 },
}

/// Status codes of the resource pack answer.
#[derive(Clone, Copy, Debug)]
pub(crate) enum PackStatus { Loaded = 0, Declined = 1, DownloadFailed = 2, Accepted = 3, Downloaded = 4, InvalidUrl = 5, ReloadFailed = 6 }

/// Remembered answers per (server, pack host), one tab separated line each.
pub struct Consent { file: PathBuf, answers: Mutex<HashMap<(String, String), bool>> }
impl Consent {
    pub fn load(file: PathBuf) -> Consent {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let answers = text.lines().filter_map(|l| {
            let mut f = l.split('\t');
            Some(((f.next()?.to_string(), f.next()?.to_string()), f.next()? == "yes"))
        }).collect();
        Consent { file, answers: Mutex::new(answers) }
    }
    pub fn get(&self, server: &str, host: &str) -> Option<bool> {
        self.answers.lock().unwrap_or_else(|e| e.into_inner()).get(&(server.to_string(), host.to_string())).copied()
    }
    pub fn set(&self, server: &str, host: &str, yes: bool) {
        if host.is_empty() || host.contains(char::is_control) { return; }
        let mut a = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        a.insert((server.to_string(), host.to_string()), yes);
        let text: String = a.iter().map(|((s, h), y)| format!("{s}\t{h}\t{}\n", if *y { "yes" } else { "no" })).collect();
        if let Some(dir) = self.file.parent() { let _ = std::fs::create_dir_all(dir); }
        let _ = std::fs::write(&self.file, text);
    }
}

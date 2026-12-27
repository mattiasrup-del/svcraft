//! Minecraft Java 1.21.11 (protocol 774) client side. Local servers only; offline mode only.
//!
//! [`connect`] logs in and returns a [`Client`] (what we send) and a channel of [`WorldEvent`]s (what
//! the server says). The last event is always `Disconnected`.
pub mod address;
pub mod chat;
pub mod chunk;
pub mod codec;
pub mod frame;
pub mod ids;
pub mod nbt;
pub mod packs;
pub mod text;
#[cfg(any(test, feature = "mock"))]
pub mod mock;
mod session;
mod state;

pub use chat::ChatStatus;
pub use packs::{PackConfig, PackEvent, PackRequest};
pub use session::{connect, status};
pub use state::{Client, Input, PlayerState};
pub use vc_core::WorldEvent;

use std::sync::Arc;
use std::time::Duration;

pub const PROTOCOL: i32 = 774;

#[derive(Clone)]
pub struct Config {
    /// `ip[:port]` or `localhost[:port]`; only loopback and private LAN addresses are accepted.
    pub address: String,
    /// Offline-mode name, 1..=16 of [A-Za-z0-9_].
    pub username: String,
    /// Chunks, 2..=32.
    pub view_distance: u8,
    /// Capacity of the event channel.
    pub events_capacity: usize,
    /// Chunk decoding threads; 0 picks from the core count.
    pub workers: usize,
    /// Silence from the server longer than this ends the connection.
    pub timeout: Duration,
    /// Print every received packet to stderr.
    pub trace: bool,
    /// Tell the server the client is called "SVCraft". Off: no brand message at all.
    pub send_brand: bool,
    /// The "Sign chat messages" toggle. Signing is not built yet: nothing is signed either way.
    pub sign_chat: bool,
    /// Language for chat lines and prompts. Never used for anything sent back.
    pub language: Arc<text::DisplayLanguage>,
    /// None: every server resource pack is declined.
    pub packs: Option<PackConfig>,
}
impl Default for Config {
    fn default() -> Self {
        Config { address: "127.0.0.1:25565".into(), username: "SVCraft".into(), view_distance: 12, events_capacity: 1024, workers: 0, timeout: Duration::from_secs(30), trace: false, send_brand: false, sign_chat: false, language: Default::default(), packs: None }
    }
}

#[derive(Debug)]
pub enum NetError {
    /// Not a loopback or private LAN address; no connection was attempted.
    Refused(String),
    Io(std::io::Error),
    /// The server wants online-mode authentication, which this client does not do.
    AuthRequired,
    /// The server refused the login.
    Kicked(String),
    Protocol(&'static str),
    /// Not connected, or not in the play state.
    NotPlaying,
    /// The outgoing queue is full.
    Busy,
}
impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::Refused(a) => write!(f, "refusing to connect to {a:?}: only loopback and private LAN addresses are allowed"),
            NetError::Io(e) => write!(f, "network error: {e}"),
            NetError::AuthRequired => write!(f, "the server requires online-mode authentication, which is not supported; set online-mode=false on your local test server"),
            NetError::Kicked(r) => write!(f, "server refused the login: {r}"),
            NetError::Protocol(m) => write!(f, "protocol error: {m}"),
            NetError::NotPlaying => write!(f, "not in the play state"),
            NetError::Busy => write!(f, "outgoing queue full"),
        }
    }
}
impl std::error::Error for NetError {}
impl From<std::io::Error> for NetError {
    fn from(e: std::io::Error) -> Self { NetError::Io(e) }
}
impl From<codec::Malformed> for NetError {
    fn from(e: codec::Malformed) -> Self { NetError::Protocol(e.0) }
}

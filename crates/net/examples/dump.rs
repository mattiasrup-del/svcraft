//! Logs what a local server sends: cargo run -p vc-net --example dump -- 127.0.0.1:25565 [name] [seconds]
//! Only loopback and private LAN addresses work. The server must run with online-mode=false.
use std::time::{Duration, Instant};
use vc_net::{Config, PlayerState, WorldEvent};

fn main() {
    let mut args = std::env::args().skip(1);
    let address = args.next().unwrap_or_else(|| "127.0.0.1:25565".into());
    let username = args.next().unwrap_or_else(|| "SVCraft".into());
    let seconds: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(30);
    let (client, events) = match vc_net::connect(Config { address, username, trace: true, ..Default::default() }) {
        Ok(c) => c,
        Err(e) => { eprintln!("{e}"); std::process::exit(1) }
    };
    let end = Instant::now() + Duration::from_secs(seconds);
    let mut player: Option<PlayerState> = None;
    let mut chunks = 0;
    let mut next_tick = Instant::now();
    while Instant::now() < end {
        if let Ok(e) = events.recv_timeout(next_tick.saturating_duration_since(Instant::now())) {
            match e {
                WorldEvent::Login { entity, dimension, min_y, height } => println!("login {entity} {dimension} y {min_y} height {height}"),
                WorldEvent::MovePlayer { pos, yaw, pitch } => {
                    println!("position {pos:?} {yaw} {pitch}");
                    player = Some(PlayerState { pos, yaw, pitch, ..Default::default() });
                    client.teleport_applied();
                }
                WorldEvent::Chunk { pos, sections, .. } => {
                    chunks += 1;
                    let blocks: u32 = sections.iter().flatten().map(|s| s.non_air as u32).sum();
                    println!("chunk {} {} ({blocks} blocks), {chunks} so far", pos.x, pos.z);
                }
                WorldEvent::Chat(s) => println!("chat {s}"),
                WorldEvent::Health { hp, food } => println!("health {hp} food {food}"),
                WorldEvent::Disconnected(r) => { println!("disconnected: {r}"); break; }
                _ => {}
            }
        }
        while let Some(p) = client.next_pack_event() { println!("resource pack: {p:?}"); }
        if Instant::now() >= next_tick {
            // stand still where the server put us
            if let Some(p) = player { let _ = client.tick(p); }
            next_tick += Duration::from_millis(50);
        }
    }
    println!("{chunks} chunks, {} packets skipped", client.skipped());
}

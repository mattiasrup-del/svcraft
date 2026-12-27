//! cargo run --release -p vc-net --features mock --example bench_decode
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use vc_core::ChunkPos;
use vc_net::chunk::{self, encode, LightData, Nibbles, WorldShape};
use vc_net::codec::Writer;
use vc_net::frame::{FrameReader, FrameWriter};

/// A synthetic overworld column: stone and ores below, a mixed surface, air above.
fn packet(shape: WorldShape) -> Vec<u8> {
    let mut seed = 12345u32;
    let mut rand = move || { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; seed };
    let sections: Vec<([u16; 4096], [u16; 64])> = (0..24).map(|s| {
        let blocks: [u16; 4096] = match s {
            0..=7 => std::array::from_fn(|_| if rand() % 20 == 0 { 100 + (rand() % 12) as u16 } else { 1 }),
            8 => std::array::from_fn(|i| if (i >> 8) < 6 { 9 + (rand() % 30) as u16 } else { 0 }),
            _ => [0; 4096],
        };
        (blocks, std::array::from_fn(|i| if s < 8 { 1 } else { 1 + (i as u16 / 32) }))
    }).collect();
    let ramp: [u8; 2048] = std::array::from_fn(|i| (i % 241) as u8);
    let sky = (0..26).map(|i| Some(match i { 0..=8 => Nibbles::Zero, 9 | 10 => Nibbles::Data(ramp.into()), _ => Nibbles::Full })).collect();
    let block = (0..26).map(|i| Some(if (2..8).contains(&i) { Nibbles::Data(ramp.into()) } else { Nibbles::Zero })).collect();
    let mut w = Writer::new();
    encode::chunk(&mut w, ChunkPos { x: 0, z: 0 }, &sections, &LightData { sky, block }, shape.biome_bits);
    w.0
}

fn run(threads: usize, f: &(dyn Fn() + Sync)) -> f64 {
    let done = AtomicUsize::new(0);
    let start = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| while start.elapsed() < Duration::from_secs(3) {
                for _ in 0..16 { f(); }
                done.fetch_add(16, Ordering::Relaxed);
            });
        }
    });
    done.load(Ordering::Relaxed) as f64 / start.elapsed().as_secs_f64()
}

fn main() {
    let shape = WorldShape::default();
    let body = packet(shape);
    let mut wire = Vec::new();
    let mut w = FrameWriter::new(&mut wire);
    w.set_threshold(256);
    w.write_packet(&body).unwrap();
    println!("chunk packet: {} bytes, {} compressed", body.len(), wire.len());
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let pool = (cores / 4).clamp(1, 4);
    let decode = || { std::hint::black_box(chunk::read_chunk(&body, shape).unwrap()); };
    let inflate = || {
        let mut r = FrameReader::new(&wire[..]);
        r.set_threshold(256);
        std::hint::black_box(r.read_packet().unwrap());
    };
    println!("decode, 1 thread:       {:>8.0} chunks/s", run(1, &decode));
    println!("decode, {pool} threads:      {:>8.0} chunks/s (default pool here)", run(pool, &decode));
    println!("decode, {cores} threads:     {:>8.0} chunks/s", run(cores, &decode));
    println!("frame + zlib, 1 thread: {:>8.0} chunks/s", run(1, &inflate));
}

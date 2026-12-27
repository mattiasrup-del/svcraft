//! Random and mutated input into every decoder; no panic, no large allocation.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use vc_core::ChunkPos;
use vc_net::chunk::{self, encode, LightData, Nibbles, WorldShape};
use vc_net::codec::{Reader, Writer};
use vc_net::frame::FrameReader;
use vc_net::nbt;

struct Largest;
static LARGEST: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Largest {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 { LARGEST.fetch_max(l.size(), Ordering::Relaxed); System.alloc(l) }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) { System.dealloc(p, l) }
}
#[global_allocator]
static A: Largest = Largest;

#[test]
fn fuzz_decoders() {
    let shape = WorldShape::default();
    let mut good = Writer::new();
    let mut sections = vec![([0u16; 4096], [1u16; 64]); 24];
    sections[2].0 = std::array::from_fn(|i| (i % 40) as u16);
    sections[3].0 = std::array::from_fn(|i| (i % 900) as u16);
    let light = LightData { sky: vec![Some(Nibbles::Full); 26], block: vec![Some(Nibbles::Zero); 26] };
    encode::chunk(&mut good, ChunkPos { x: 1, z: 2 }, &sections, &light, shape.biome_bits);
    assert!(chunk::read_chunk(&good.0, shape).is_ok());

    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut rand = move || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed };
    let end = Instant::now() + Duration::from_secs(5);
    let mut rounds = 0u32;
    while Instant::now() < end {
        let n = (rand() % 600) as usize;
        let random: Vec<u8> = (0..n).map(|_| rand() as u8).collect();
        let _ = chunk::read_chunk(&random, shape);
        let _ = chunk::read_light_update(&random, shape);
        let _ = chunk::read_section(&mut Reader::new(&random), shape);
        let _ = nbt::Tag::read(&mut Reader::new(&random)).map(|t| vc_net::text::for_display(&t, &Default::default(), None));
        for threshold in [-1, 0] {
            let mut f = FrameReader::new(&random[..]);
            f.set_threshold(threshold);
            while f.read_packet().is_ok() {}
        }
        // a valid chunk with a few bytes changed or cut off
        let mut m = good.0.clone();
        for _ in 0..1 + rand() % 8 {
            let i = rand() as usize % m.len();
            m[i] = rand() as u8;
        }
        if rand() % 4 == 0 { m.truncate(rand() as usize % m.len()); }
        let _ = chunk::read_chunk(&m, shape);
        rounds += 1;
    }
    let largest = LARGEST.load(Ordering::Relaxed);
    println!("{rounds} rounds, largest single allocation {largest} bytes");
    assert!(largest <= vc_net::frame::MAX_PACKET, "allocation of {largest}");
}

//! Types shared by all crates.
use bytemuck::{Pod, Zeroable};
use std::sync::Arc;

/// Global block state id, exactly as in data/blocks.json and on the wire.
pub type StateId = u16;
pub const AIR: StateId = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChunkPos { pub x: i32, pub z: i32 }
/// y counts sections of 16 blocks; overworld is -4..=19.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SectionPos { pub x: i32, pub y: i32, pub z: i32 }
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockPos { pub x: i32, pub y: i32, pub z: i32 }
impl BlockPos {
    pub fn section(self) -> SectionPos { SectionPos { x: self.x >> 4, y: self.y >> 4, z: self.z >> 4 } }
}

/// Directions in Minecraft order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Dir { Down = 0, Up = 1, North = 2, South = 3, West = 4, East = 5 }
impl Dir {
    pub const ALL: [Dir; 6] = [Dir::Down, Dir::Up, Dir::North, Dir::South, Dir::West, Dir::East];
    pub const fn normal(self) -> [i32; 3] {
        match self { Dir::Down => [0, -1, 0], Dir::Up => [0, 1, 0], Dir::North => [0, 0, -1], Dir::South => [0, 0, 1], Dir::West => [-1, 0, 0], Dir::East => [1, 0, 0] }
    }
    pub const fn opposite(self) -> Dir {
        match self { Dir::Down => Dir::Up, Dir::Up => Dir::Down, Dir::North => Dir::South, Dir::South => Dir::North, Dir::West => Dir::East, Dir::East => Dir::West }
    }
}

/// Index inside a section: y, then z, then x (Minecraft's own order).
#[inline(always)]
pub const fn idx16(x: usize, y: usize, z: usize) -> usize { y << 8 | z << 4 | x }

/// One 16x16x16 section. Shared read-only between threads; a change makes a new Arc.
#[derive(Clone)]
pub struct Section {
    pub blocks: Box<[StateId; 4096]>,
    /// Block light in the low 4 bits, sky light in the high 4 bits.
    pub light: Box<[u8; 4096]>,
    /// 4x4x4 biome ids, index y<<4 | z<<2 | x.
    pub biomes: [u16; 64],
    pub non_air: u16,
}

pub const PAD: usize = 18;
/// Index in a padded snapshot; x, y, z run 0..18 and block (0,0,0) of the section is at (1,1,1).
#[inline(always)]
pub const fn idx18(x: usize, y: usize, z: usize) -> usize { (y * PAD + z) * PAD + x }

/// A section plus a one block border: all a mesher needs, so it holds no lock on the world.
pub struct Snapshot {
    pub pos: SectionPos,
    pub blocks: Box<[StateId; PAD * PAD * PAD]>,
    pub light: Box<[u8; PAD * PAD * PAD]>,
    /// Blended tint colours for each block column, rgb 0..255: [grass, foliage, water] at z << 4 | x.
    pub tints: Box<[[[u8; 3]; 3]; 256]>,
    /// Increases with every change; a mesh older than the one already shown is dropped.
    pub version: u64,
}

/// One face of a full cube, 16 bytes, read by the vertex shader straight from a storage buffer (no vertex buffer).
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug, PartialEq, Eq)]
pub struct CubeFace {
    /// x:4 | y:4 << 4 | z:4 << 8 | dir:3 << 12 | uv rotation (quarter turns):2 << 15 | mirror u:1 << 17 | diagonal flip:1 << 18 | cutout:1 << 19
    pub pos: u32,
    /// texture layer:16 | tint as rgb565 << 16 (0xffff = none)
    pub tex: u32,
    /// one byte per corner: block light low 4 bits, sky light high 4 bits. Corner order: docs/CONTRACT.md
    pub light: u32,
    /// ambient occlusion, 2 bits per corner (3 = open), rest zero
    pub ao: u32,
}

/// A corner of any face that is not a full cube side, 16 bytes; 4 in a row make a quad.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug, PartialEq, Eq)]
pub struct ModelVertex {
    /// position in 1/2048 block from the section corner minus 8 blocks: value / 2048 - 8
    pub pos: [u16; 3],
    /// texture layer
    pub layer: u16,
    /// uv, 0..=65535 over the texture
    pub uv: [u16; 2],
    /// tint and shade already multiplied in, rgb565
    pub color: u16,
    /// block light low byte (0..=240), sky light high byte
    pub light: u16,
}

#[derive(Default, Clone)]
pub struct MeshOutput {
    /// Opaque and cutout cube faces, grouped by direction (Dir order).
    pub cubes: Vec<CubeFace>,
    /// faces per direction, so the GPU can skip those pointing away
    pub cube_counts: [u32; 6],
    /// Opaque and cutout model quads, 4 vertices each.
    pub models: Vec<ModelVertex>,
    /// Water, ice, stained glass: 4 vertices each, drawn back to front.
    pub translucent: Vec<ModelVertex>,
    /// Bit (a * 6 + b): you can see from side a to side b through this section. For cave culling.
    pub see_through: u64,
}

pub struct SectionMesh { pub pos: SectionPos, pub version: u64, pub mesh: MeshOutput }

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb { pub min: [f32; 3], pub max: [f32; 3] }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Layer { Solid, Cutout, Translucent }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Tint { None, Grass, Foliage, Water, /// fixed colour in the quad
    Fixed }

#[derive(Clone, Copy, Debug)]
pub struct CubeSide { pub layer: u16, pub rot: u8, pub tint: Tint, pub fixed: [u8; 3] }
#[derive(Clone, Debug)]
pub struct ModelQuad {
    pub pos: [[f32; 3]; 4], pub uv: [[f32; 2]; 4], pub layer: u16, pub tint: Tint, pub fixed: [u8; 3],
    pub cull: Option<Dir>, pub face: Dir, pub shade: bool,
}
#[derive(Clone, Debug)]
pub enum Shape {
    Empty,
    /// One entry per random variant (weights already expanded); most blocks have one.
    Cube(Vec<[CubeSide; 6]>),
    Model(Vec<Arc<Vec<ModelQuad>>>),
    /// Water or lava; level 0..=8, 8 = falling/full.
    Fluid { water: bool, level: u8 },
}
/// Everything about one block state. Plain data, read by all threads.
#[derive(Clone, Debug)]
pub struct StateInfo {
    pub shape: Shape,
    pub layer: Layer,
    /// Bit per Dir: this side fully covers the neighbour's side.
    pub occludes: u8,
    pub waterlogged: bool,
    pub emission: u8,
    /// Light lost passing through, 0..=15.
    pub opacity: u8,
    /// Darkens corners (ambient occlusion).
    pub ao: bool,
    /// Same block next to it hides the shared side (glass, ice, water).
    pub cull_same: bool,
    pub collision: Vec<Aabb>,
    pub block: u16,
}
pub struct BlockTable { pub states: Vec<StateInfo>, pub names: Vec<String> }

/// 16x16 RGBA8 layers with full mip chains (16, 8, 4, 2, 1).
pub struct TextureSet { pub names: Vec<String>, pub mips: [Vec<u8>; 5], pub animated: Vec<Animation> }
/// Frames as 16x16 RGBA8; ticks = how long each shows.
pub struct Animation { pub layer: u16, pub frames: Vec<Vec<u8>>, pub order: Vec<(u16, u16)>, pub interpolate: bool }

#[derive(Clone, Copy, Debug)]
pub struct Camera { pub pos: glam::DVec3, pub yaw: f32, pub pitch: f32, pub fov_y: f32 }
#[derive(Clone, Copy, Debug)]
pub struct Environment {
    pub time_of_day: f32, pub sky: [f32; 3], pub fog: [f32; 3], pub fog_start: f32, pub fog_end: f32, pub sky_light: f32, pub gamma: f32,
    /// light at level 0, as the game's dimension types have it (the Nether 0.1)
    pub ambient: f32,
    /// top and bottom faces as bright as the game makes them in the Nether (0.9 instead of 1.0 and 0.5)
    pub flat_shade: bool,
}
impl Environment {
    /// Daylight overworld, Nether or End by the dimension's name, `end` = view distance in blocks.
    /// Close to the game: the Nether has no sky, thick fog (from 5 % to half the view, at most 96 blocks) and ambient light 0.1;
    /// its fog colour here is always that of nether wastes. The End is an approximation (dark sky, purple fog, brighter lighting).
    pub fn of(dimension: &str, end: f32) -> Environment {
        let day = Environment { time_of_day: 0.25, sky: [0.47, 0.65, 1.0], fog: [0.75, 0.85, 1.0], fog_start: end * 0.9, fog_end: end, sky_light: 1.0, gamma: 0.5, ambient: 0.0, flat_shade: false };
        if dimension.ends_with("the_nether") {
            let fog = [0.2, 0.031, 0.031];
            Environment { sky: fog, fog, fog_start: end * 0.05, fog_end: end.min(192.0) * 0.5, sky_light: 0.0, ambient: 0.1, flat_shade: true, ..day }
        } else if dimension.ends_with("the_end") {
            Environment { sky: [0.07, 0.06, 0.07], fog: [0.094, 0.075, 0.094], sky_light: 0.0, ambient: 0.25, ..day }
        } else { day }
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameStats { pub cpu_ms: f32, pub gpu_ms: f32, pub sections_drawn: u32, pub sections_total: u32, pub quads: u64, pub vram_mb: f32 }

/// What the network (or a saved world) tells the game. Sent over a channel.
#[derive(Clone)]
pub enum WorldEvent {
    Login { entity: i32, dimension: String, min_y: i32, height: i32 },
    Chunk { pos: ChunkPos, min_section: i32, sections: Vec<Option<Arc<Section>>> },
    Light { pos: ChunkPos, min_section: i32, light: Vec<Option<Box<[u8; 4096]>>> },
    Unload(ChunkPos),
    Block(BlockPos, StateId),
    Blocks(Vec<(BlockPos, StateId)>),
    MovePlayer { pos: glam::DVec3, yaw: f32, pitch: f32 },
    Time { day: i64 },
    Health { hp: f32, food: i32 },
    Chat(String),
    EntitySpawn { id: i32, kind: i32, pos: glam::DVec3, yaw: f32, pitch: f32 },
    EntityMove { id: i32, pos: glam::DVec3, yaw: f32, pitch: f32 },
    EntityRemove(Vec<i32>),
    Disconnected(String),
}

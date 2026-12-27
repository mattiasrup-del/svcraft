//! Player movement at 20 ticks a second. Constants are the Java Edition values published on
//! the Minecraft Wiki (walk 4.317 m/s, sprint 5.612, sneak 1.295, jump 1.25 blocks, fly 10.9).
use crate::store::World;
use glam::DVec3;
use vc_core::*;

/// What physics needs to know about the world.
pub trait BlockSource {
    /// None where nothing is loaded.
    fn state(&self, p: BlockPos) -> Option<&StateInfo>;
}
impl BlockSource for World {
    fn state(&self, p: BlockPos) -> Option<&StateInfo> {
        if !self.is_loaded(ChunkPos { x: p.x >> 4, z: p.z >> 4 }) {
            return None;
        }
        Some(&self.table.states[self.block(p) as usize])
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Input {
    /// -1..1, positive = forward
    pub forward: f32,
    /// -1..1, positive = left
    pub left: f32,
    pub jump: bool,
    pub sneak: bool,
    pub sprint: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Player {
    /// Feet, middle of the box.
    pub pos: DVec3,
    pub prev_pos: DVec3,
    /// Blocks per tick.
    pub vel: DVec3,
    /// Degrees as in the game: 0 = south (+z), 90 = west.
    pub yaw: f32,
    pub on_ground: bool,
    pub flying: bool,
    pub sprinting: bool,
    pub sneaking: bool,
    pub in_water: bool,
    pub in_lava: bool,
    eye: f64,
    prev_eye: f64,
    jump_cooldown: u8,
}

const HALF_WIDTH: f64 = 0.3;
const STEP: f64 = 0.6;
const EPS: f64 = 1e-7;

#[derive(Clone, Copy)]
struct Box3 {
    min: DVec3,
    max: DVec3,
}
impl Box3 {
    fn moved(self, d: DVec3) -> Box3 {
        Box3 { min: self.min + d, max: self.max + d }
    }
}

/// Boxes of every block that could touch the area `b` sweeps by `d`.
fn gather(w: &impl BlockSource, b: Box3, d: DVec3, out: &mut Vec<Box3>) {
    out.clear();
    let lo = b.min.min(b.min + d) - DVec3::splat(EPS);
    let hi = b.max.max(b.max + d) + DVec3::splat(EPS);
    // one extra below: fences and walls are 1.5 tall
    for y in (lo.y.floor() as i32 - 1)..=hi.y.floor() as i32 {
        for z in lo.z.floor() as i32..=hi.z.floor() as i32 {
            for x in lo.x.floor() as i32..=hi.x.floor() as i32 {
                let Some(s) = w.state(BlockPos { x, y, z }) else { continue };
                let o = DVec3::new(x as f64, y as f64, z as f64);
                for a in &s.collision {
                    out.push(Box3 {
                        min: o + DVec3::new(a.min[0] as f64, a.min[1] as f64, a.min[2] as f64),
                        max: o + DVec3::new(a.max[0] as f64, a.max[1] as f64, a.max[2] as f64),
                    });
                }
            }
        }
    }
}

/// How far `b` can go along one axis.
fn clip(b: Box3, boxes: &[Box3], axis: usize, mut d: f64) -> f64 {
    let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
    for o in boxes {
        if b.max[u] <= o.min[u] + EPS || b.min[u] >= o.max[u] - EPS || b.max[v] <= o.min[v] + EPS || b.min[v] >= o.max[v] - EPS {
            continue;
        }
        if d > 0.0 && b.max[axis] <= o.min[axis] + EPS {
            d = d.min((o.min[axis] - b.max[axis]).max(0.0));
        } else if d < 0.0 && b.min[axis] >= o.max[axis] - EPS {
            d = d.max((o.max[axis] - b.min[axis]).min(0.0));
        }
    }
    d
}

/// Vertical first, then the larger horizontal axis.
fn collide(mut b: Box3, boxes: &[Box3], d: DVec3) -> DVec3 {
    let mut out = DVec3::ZERO;
    let order = if d.x.abs() < d.z.abs() { [1, 2, 0] } else { [1, 0, 2] };
    for a in order {
        out[a] = clip(b, boxes, a, d[a]);
        let mut m = DVec3::ZERO;
        m[a] = out[a];
        b = b.moved(m);
    }
    out
}

impl Player {
    pub fn new(pos: DVec3) -> Player {
        Player {
            pos,
            prev_pos: pos,
            vel: DVec3::ZERO,
            yaw: 0.0,
            on_ground: false,
            flying: false,
            sprinting: false,
            sneaking: false,
            in_water: false,
            in_lava: false,
            eye: 1.62,
            prev_eye: 1.62,
            jump_cooldown: 0,
        }
    }
    pub fn height(&self) -> f64 {
        if self.sneaking {
            1.5
        } else {
            1.8
        }
    }
    /// Camera position between the last two ticks (`alpha` 0..1).
    pub fn eye_at(&self, alpha: f64) -> DVec3 {
        let e = self.prev_eye + (self.eye - self.prev_eye) * alpha;
        self.prev_pos.lerp(self.pos, alpha) + DVec3::new(0.0, e, 0.0)
    }
    pub fn set_position(&mut self, pos: DVec3) {
        self.pos = pos;
        self.prev_pos = pos;
        self.vel = DVec3::ZERO;
    }
    fn bounds(&self, height: f64) -> Box3 {
        Box3 { min: self.pos - DVec3::new(HALF_WIDTH, 0.0, HALF_WIDTH), max: self.pos + DVec3::new(HALF_WIDTH, height, HALF_WIDTH) }
    }
    fn fluid_at(&self, w: &impl BlockSource) -> (bool, bool) {
        let b = self.bounds(self.height());
        let (mut water, mut lava) = (false, false);
        for y in (b.min.y + 0.001).floor() as i32..=(b.max.y - 0.4).floor() as i32 {
            for z in (b.min.z + 0.001).floor() as i32..=(b.max.z - 0.001).floor() as i32 {
                for x in (b.min.x + 0.001).floor() as i32..=(b.max.x - 0.001).floor() as i32 {
                    let Some(s) = w.state(BlockPos { x, y, z }) else { continue };
                    let (is_water, level) = match s.shape {
                        Shape::Fluid { water, level } => (water, level),
                        _ if s.waterlogged => (true, 8),
                        _ => continue,
                    };
                    let h = level.min(8) as f64 / 9.0;
                    if b.min.y < y as f64 + h {
                        water |= is_water;
                        lava |= !is_water;
                    }
                }
            }
        }
        (water, lava)
    }
    /// Ground friction of the block just below the feet.
    fn slipperiness(&self, w: &impl BlockSource, names: Option<&[String]>) -> f64 {
        let p = BlockPos { x: self.pos.x.floor() as i32, y: (self.pos.y - 0.5000001).floor() as i32, z: self.pos.z.floor() as i32 };
        let name = w.state(p).and_then(|s| names?.get(s.block as usize)).map_or("", |n| n.trim_start_matches("minecraft:"));
        match name {
            "ice" | "packed_ice" | "frosted_ice" => 0.98,
            "blue_ice" => 0.989,
            "slime_block" => 0.8,
            _ => 0.6,
        }
    }
    fn free(&self, w: &impl BlockSource, d: DVec3, height: f64, scratch: &mut Vec<Box3>) -> bool {
        let b = self.bounds(height).moved(d);
        gather(w, b, DVec3::ZERO, scratch);
        !scratch.iter().any(|o| (0..3).all(|a| b.max[a] > o.min[a] + EPS && b.min[a] < o.max[a] - EPS))
    }

    /// One 1/20 s step. `names` is `BlockTable::names` (only for ice and slime); None is fine.
    /// Does nothing while the chunk under the player is not loaded.
    pub fn tick(&mut self, input: &Input, w: &impl BlockSource, names: Option<&[String]>) {
        self.prev_pos = self.pos;
        self.prev_eye = self.eye;
        let feet = BlockPos { x: self.pos.x.floor() as i32, y: self.pos.y.floor() as i32, z: self.pos.z.floor() as i32 };
        if w.state(feet).is_none() {
            return;
        }
        let mut scratch = Vec::with_capacity(32);
        // Sneaking: crouch when asked, stay crouched while there is no room to stand.
        let want = input.sneak && !self.flying;
        self.sneaking = want || (self.sneaking && !self.free(w, DVec3::ZERO, 1.8, &mut scratch));
        self.eye += (if self.sneaking { 1.27 } else { 1.62 } - self.eye) * 0.5;
        self.sprinting = input.sprint && input.forward > 0.0 && !self.sneaking;
        (self.in_water, self.in_lava) = self.fluid_at(w);
        for a in 0..3 {
            if self.vel[a].abs() < 0.003 {
                self.vel[a] = 0.0;
            }
        }
        self.jump_cooldown = self.jump_cooldown.saturating_sub(1);

        let mut f = input.forward.clamp(-1.0, 1.0) as f64 * 0.98;
        let mut s = input.left.clamp(-1.0, 1.0) as f64 * 0.98;
        if self.sneaking {
            f *= 0.3;
            s *= 0.3;
        }
        let len = (f * f + s * s).sqrt();
        if len > 1.0 {
            f /= len;
            s /= len;
        }
        let (sin, cos) = (self.yaw as f64).to_radians().sin_cos();
        let wish = DVec3::new(s * cos - f * sin, 0.0, f * cos + s * sin);

        if input.jump && !self.flying {
            if self.in_water || self.in_lava {
                self.vel.y += 0.04;
            } else if self.on_ground && self.jump_cooldown == 0 {
                self.vel.y = 0.42;
                self.jump_cooldown = 10;
                if self.sprinting {
                    self.vel += DVec3::new(-sin * 0.2, 0.0, cos * 0.2);
                }
            }
        }
        if !input.jump {
            self.jump_cooldown = 0;
        }

        let slip = if self.on_ground { self.slipperiness(w, names) } else { 1.0 };
        let (accel, fly_vy) = if self.flying {
            let speed = if input.sprint { 0.1 } else { 0.05 };
            let vertical = (input.jump as i8 - input.sneak as i8) as f64 * 0.15;
            self.vel.y += vertical;
            (speed, self.vel.y)
        } else if self.in_water || self.in_lava {
            (0.02, 0.0)
        } else if self.on_ground {
            let speed = if self.sprinting { 0.13 } else { 0.1 };
            (speed * 0.216 / (slip * slip * slip), 0.0)
        } else {
            (if self.sprinting { 0.026 } else { 0.02 }, 0.0)
        };
        self.vel += wish * accel;

        // Do not walk off edges while sneaking.
        let mut want_move = self.vel;
        if self.sneaking && self.on_ground && want_move.y <= 0.0 {
            let shrink = |v: f64| if v.abs() <= 0.05 { 0.0 } else { v - 0.05 * v.signum() };
            let unsupported = |p: &Player, x: f64, z: f64, sc: &mut Vec<Box3>| p.free(w, DVec3::new(x, -STEP, z), p.height(), sc);
            while want_move.x != 0.0 && unsupported(self, want_move.x, 0.0, &mut scratch) {
                want_move.x = shrink(want_move.x);
            }
            while want_move.z != 0.0 && unsupported(self, 0.0, want_move.z, &mut scratch) {
                want_move.z = shrink(want_move.z);
            }
            while want_move.x != 0.0 && want_move.z != 0.0 && unsupported(self, want_move.x, want_move.z, &mut scratch) {
                want_move.x = shrink(want_move.x);
                want_move.z = shrink(want_move.z);
            }
        }

        let b = self.bounds(self.height());
        gather(w, b, want_move + DVec3::new(0.0, STEP, 0.0), &mut scratch);
        let mut moved = collide(b, &scratch, want_move);
        let blocked = |m: DVec3| (m.x - want_move.x).abs() > EPS || (m.z - want_move.z).abs() > EPS;
        let landed = want_move.y < 0.0 && moved.y > want_move.y + EPS;
        if blocked(moved) && (self.on_ground || landed) {
            // Try again from STEP higher, then settle back down.
            let base = if landed { b.moved(DVec3::new(0.0, moved.y, 0.0)) } else { b };
            let up = clip(base, &scratch, 1, STEP);
            let raised = base.moved(DVec3::new(0.0, up, 0.0));
            let across = collide(raised, &scratch, DVec3::new(want_move.x, 0.0, want_move.z));
            let down = clip(raised.moved(across), &scratch, 1, -up);
            if across.x * across.x + across.z * across.z > moved.x * moved.x + moved.z * moved.z + EPS {
                moved = DVec3::new(across.x, if landed { moved.y } else { 0.0 } + up + down, across.z);
            }
        }
        self.pos += moved;
        let hit_x = (moved.x - want_move.x).abs() > EPS;
        let hit_z = (moved.z - want_move.z).abs() > EPS;
        let hit_y = (moved.y - want_move.y).abs() > EPS;
        self.on_ground = want_move.y <= 0.0 && (hit_y || (want_move.y < 0.0 && moved.y > want_move.y));
        if hit_x {
            self.vel.x = 0.0;
        }
        if hit_z {
            self.vel.z = 0.0;
        }
        if hit_y {
            self.vel.y = 0.0;
        }

        if self.flying {
            self.vel.x *= 0.91;
            self.vel.z *= 0.91;
            self.vel.y = if hit_y { 0.0 } else { fly_vy * 0.6 };
            if self.on_ground {
                self.flying = false;
            }
        } else if self.in_water || self.in_lava {
            let drag = if self.in_lava { 0.5 } else if self.sprinting { 0.9 } else { 0.8 };
            self.vel.x *= drag;
            self.vel.z *= drag;
            self.vel.y *= if self.in_lava { 0.5 } else { 0.8 };
            self.vel.y -= if self.in_lava { 0.02 } else { 0.005 };
            // Climb out onto a bank.
            if (hit_x || hit_z) && self.free(w, DVec3::new(self.vel.x, self.vel.y + 0.6, self.vel.z), self.height(), &mut scratch) {
                self.vel.y = 0.3;
            }
        } else {
            let friction = if slip < 1.0 { slip * 0.91 } else { 0.91 };
            self.vel.x *= friction;
            self.vel.z *= friction;
            self.vel.y = (self.vel.y - 0.08) * 0.98;
        }
    }
}

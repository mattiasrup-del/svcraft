//! Which block the eye looks at.
use glam::DVec3;
use vc_core::BlockPos;

/// Walks the grid from `eye` along `dir`; returns the first block that is `hit` and the empty one in front of it.
pub fn cast(eye: DVec3, dir: DVec3, reach: f64, hit: impl Fn(BlockPos) -> bool) -> Option<(BlockPos, BlockPos)> {
    let dir = dir.try_normalize()?;
    let mut c = [eye.x.floor() as i32, eye.y.floor() as i32, eye.z.floor() as i32];
    let mut next = [f64::INFINITY; 3];
    for a in 0..3 {
        if dir[a] != 0.0 { next[a] = (c[a] as f64 + (dir[a] > 0.0) as i32 as f64 - eye[a]) / dir[a]; }
    }
    let at = |c: [i32; 3]| BlockPos { x: c[0], y: c[1], z: c[2] };
    let mut before = at(c);
    loop {
        let here = at(c);
        if hit(here) { return Some((here, before)); }
        before = here;
        let a = (0..3).min_by(|a, b| next[*a].total_cmp(&next[*b])).unwrap();
        if next[a] > reach { return None; }
        c[a] += dir[a].signum() as i32;
        next[a] += 1.0 / dir[a].abs();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finds_the_first_block_and_the_side() {
        let wall = |p: BlockPos| p.x == 3;
        let (h, b) = cast(DVec3::new(0.5, 0.5, 0.5), DVec3::X, 5.0, wall).unwrap();
        assert_eq!((h.x, h.y, b.x), (3, 0, 2));
        assert!(cast(DVec3::new(0.5, 0.5, 0.5), DVec3::X, 2.4, wall).is_none());
        assert!(cast(DVec3::new(0.5, 0.5, 0.5), DVec3::NEG_X, 50.0, wall).is_none());
        let (h, b) = cast(DVec3::new(-0.5, 2.5, -0.5), DVec3::new(0.0, -1.0, 0.0), 5.0, |p| p.y == -1).unwrap();
        assert_eq!((h.x, h.y, h.z, b.y), (-1, -1, -1, 0));
    }
    #[test]
    fn never_skips_a_block_against_brute_force() {
        let mut s = 1u64;
        let mut r = || { s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); (s >> 33) as f64 / (1u64 << 31) as f64 };
        for _ in 0..500 {
            let eye = DVec3::new(r() * 8.0 - 4.0, r() * 8.0 - 4.0, r() * 8.0 - 4.0);
            let dir = DVec3::new(r() - 0.5, r() - 0.5, r() - 0.5).normalize();
            let solid = |p: BlockPos| (p.x.wrapping_mul(7) ^ p.y.wrapping_mul(13) ^ p.z.wrapping_mul(29)).rem_euclid(11) == 0;
            let slow = (0..60000).map(|i| eye + dir * (i as f64 * 1e-4)).map(|q| BlockPos { x: q.x.floor() as i32, y: q.y.floor() as i32, z: q.z.floor() as i32 }).find(|p| solid(*p));
            let fast = cast(eye, dir, 6.0, solid).map(|h| h.0);
            // the slow walk can step over a corner thinner than its step
            if fast != slow {
                let f = fast.expect("missed a block");
                let lo = DVec3::new(f.x as f64, f.y as f64, f.z as f64);
                let inside = (0..600000).map(|i| eye + dir * (i as f64 * 1e-5)).any(|q| (q - lo).min_element() > -2e-5 && (q - lo).max_element() < 1.0 + 2e-5);
                assert!(inside, "hit a block the ray does not touch");
            }
        }
    }
}

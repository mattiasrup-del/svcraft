//! Animated block textures: which picture shows at a game tick, with its smaller copies.
use vc_core::Animation;

pub struct Anim { layer: u16, frames: Vec<Vec<u8>>, order: Vec<(u16, u16)>, total: u32, interpolate: bool, shown: Option<(u16, u16, u16)> }

/// Appends the 5 sizes of a `size` x `size` RGBA8 picture.
fn mip_chain(top: &[u8], size: usize) -> Vec<u8> {
    let mut out = top.to_vec();
    let (mut from, mut n) = (0, size);
    for _ in 1..5 {
        let half = (n / 2).max(1);
        for y in 0..half { for x in 0..half {
            let px = |dx: usize, dy: usize| from + ((y * 2 + dy).min(n - 1) * n + (x * 2 + dx).min(n - 1)) * 4;
            let p = [px(0, 0), px(1, 0), px(0, 1), px(1, 1)];
            // colours weighted by alpha, so clear pixels do not darken the edges
            let a: u32 = p.iter().map(|&i| out[i + 3] as u32).sum();
            for c in 0..3 {
                let v = if a == 0 { p.iter().map(|&i| out[i + c] as u32).sum::<u32>() / 4 } else { p.iter().map(|&i| out[i + c] as u32 * out[i + 3] as u32).sum::<u32>() / a };
                out.push(v as u8);
            }
            out.push((a / 4) as u8);
        } }
        from += n * n * 4;
        n = half;
    }
    out
}

impl Anim {
    pub fn new(a: &Animation, size: usize) -> Option<Anim> {
        let frames: Vec<_> = a.frames.iter().filter(|f| f.len() == size * size * 4).map(|f| mip_chain(f, size)).collect();
        let total: u32 = a.order.iter().map(|o| o.1.max(1) as u32).sum();
        if frames.len() != a.frames.len() || total == 0 || a.order.iter().any(|o| o.0 as usize >= frames.len()) { return None; }
        Some(Anim { layer: a.layer, frames, order: a.order.clone(), total, interpolate: a.interpolate, shown: None })
    }
    pub fn bytes(&self) -> usize { self.frames[0].len() }
    /// Writes the picture for this tick into `out` if it differs from the last one; returns the layer.
    pub fn step(&mut self, tick: u64, out: &mut Vec<u8>) -> Option<u16> {
        let mut t = (tick % self.total as u64) as u32;
        let mut i = 0;
        while t >= self.order[i].1.max(1) as u32 { t -= self.order[i].1.max(1) as u32; i += 1; }
        let (a, len) = self.order[i];
        let b = self.order[(i + 1) % self.order.len()].0;
        let k = if self.interpolate && a != b { (t * 256 / len.max(1) as u32) as u16 } else { 0 };
        let now = (a, if k == 0 { a } else { b }, k);
        if self.shown == Some(now) { return None; }
        self.shown = Some(now);
        let (x, y, k) = (&self.frames[a as usize], &self.frames[b as usize], k as u32);
        if k == 0 { out.extend_from_slice(x); } else { out.extend(x.iter().zip(y).map(|(&p, &q)| ((p as u32 * (256 - k) + q as u32 * k) >> 8) as u8)); }
        Some(self.layer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frames_follow_order_and_blend() {
        let f = |v: u8| vec![v; 16 * 16 * 4];
        let a = Animation { layer: 9, frames: vec![f(0), f(200)], order: vec![(0, 2), (1, 4)], interpolate: true };
        let mut an = Anim::new(&a, 16).unwrap();
        let mut at = |t| { let mut o = vec![]; an.step(t, &mut o).map(|l| (l, o[0], o.len())) };
        let n = (256 + 64 + 16 + 4 + 1) * 4;
        assert_eq!(at(0), Some((9, 0, n)));
        assert_eq!(at(0), None);
        assert_eq!(at(1), Some((9, 100, n)));
        assert_eq!(at(2), Some((9, 200, n)));
        assert_eq!(at(5), Some((9, 50, n)));
        assert_eq!(at(6), Some((9, 0, n)));
    }
    #[test]
    fn clear_pixels_do_not_darken() {
        let mut t = vec![0u8; 16 * 16 * 4];
        t[..4].copy_from_slice(&[200, 100, 50, 255]);
        let m = mip_chain(&t, 16);
        assert_eq!(&m[16 * 16 * 4..][..4], &[200, 100, 50, 63]);
    }
}

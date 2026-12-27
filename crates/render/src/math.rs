//! Camera and culling maths. Yaw, pitch and fov_y are in degrees like in Minecraft: yaw 0 looks along +z, 90 along -x; pitch 90 looks down.
use glam::{Mat4, Vec3, Vec4};
use vc_core::Camera;

pub const NEAR: f32 = 0.05;

pub struct View { pub view_proj: Mat4, pub planes: [Vec4; 4], pub right: Vec3, pub up: Vec3, pub fwd: Vec3, pub cam_sec: [i32; 3], pub cam_frac: Vec3, pub tan: [f32; 2] }

/// Everything is relative to the camera; reverse Z with an infinite far plane: depth = NEAR / distance.
pub fn view(cam: &Camera, w: u32, h: u32) -> View {
    let (sy, cy) = cam.yaw.to_radians().sin_cos();
    let (sp, cp) = cam.pitch.to_radians().sin_cos();
    let fwd = Vec3::new(-sy * cp, -sp, cy * cp);
    let right = Vec3::new(-cy, 0.0, -sy);
    let up = right.cross(fwd);
    let ty = (cam.fov_y.clamp(0.1, 179.0).to_radians() * 0.5).tan();
    let tx = ty * w as f32 / h.max(1) as f32;
    let row = |v: Vec3, s: f32| (v * s).extend(0.0);
    let (r0, r1) = (row(right, 1.0 / tx), row(up, 1.0 / ty));
    let r3 = fwd.extend(0.0);
    let view_proj = Mat4::from_cols(r0, r1, Vec4::new(0.0, 0.0, 0.0, NEAR), r3).transpose();
    let cam_sec = [cam.pos.x, cam.pos.y, cam.pos.z].map(|v| (v / 16.0).floor() as i32);
    let frac = |v: f64, s: i32| (v - s as f64 * 16.0) as f32;
    View {
        view_proj, planes: [r3 + r0, r3 - r0, r3 + r1, r3 - r1], right, up, fwd, cam_sec,
        cam_frac: Vec3::new(frac(cam.pos.x, cam_sec[0]), frac(cam.pos.y, cam_sec[1]), frac(cam.pos.z, cam_sec[2])),
        tan: [tx, ty],
    }
}

/// Same test as in cull.wgsl, here so the maths can be tested without a GPU.
#[cfg(test)]
pub fn in_frustum(v: &View, lo: Vec3, hi: Vec3) -> bool {
    let far = |n: Vec3| Vec3::select(n.cmpgt(Vec3::ZERO), hi, lo).dot(n);
    v.planes.iter().all(|p| far(p.truncate()) >= 0.0) && far(v.fwd) >= 0.0
}

/// Size of level 0 of the depth pyramid and the number of levels.
pub fn hiz_size(w: u32, h: u32) -> (u32, u32, u32) {
    let (x, y) = (w.div_ceil(2).next_power_of_two(), h.div_ceil(2).next_power_of_two());
    (x, y, 32 - x.max(y).leading_zeros())
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::DVec3;
    fn cam(yaw: f32, pitch: f32) -> Camera { Camera { pos: DVec3::new(-3.5, 70.25, 40.0), yaw, pitch, fov_y: 70.0 } }

    #[test]
    fn minecraft_directions() {
        for (yaw, pitch, want) in [(0., 0., Vec3::Z), (90., 0., Vec3::NEG_X), (180., 0., Vec3::NEG_Z), (0., 90., Vec3::NEG_Y)] {
            assert!((view(&cam(yaw, pitch), 100, 100).fwd - want).length() < 1e-6);
        }
        let v = view(&cam(0., 0.), 100, 100);
        assert!((v.right - Vec3::NEG_X).length() < 1e-6 && (v.up - Vec3::Y).length() < 1e-6);
        assert_eq!((v.cam_sec, v.cam_frac), ([-1, 4, 2], Vec3::new(12.5, 6.25, 8.0)));
    }
    #[test]
    fn projection_is_reverse_z() {
        let v = view(&cam(30., 20.), 200, 100);
        let c = v.view_proj * (v.fwd * 10.0).extend(1.0);
        assert!((c.w - 10.0).abs() < 1e-4 && (c.z / c.w - NEAR / 10.0).abs() < 1e-6 && c.x.abs() < 1e-4 && c.y.abs() < 1e-4);
        let c = v.view_proj * (v.fwd + v.up * v.tan[1] + v.right * v.tan[0]).extend(1.0);
        assert!((c.x / c.w - 1.0).abs() < 1e-5 && (c.y / c.w - 1.0).abs() < 1e-5);
    }
    /// The box test may keep too much but must never drop a box with a point on screen.
    #[test]
    fn frustum_keeps_everything_on_screen() {
        let v = view(&cam(37., -15.), 344, 144);
        let (mut on, mut dropped) = (0, 0);
        for i in 0..20_000u32 {
            let r = |k: u32| (i.wrapping_mul(2654435761).rotate_left(k * 7).wrapping_mul(40503 + k) % 4000) as f32 / 10.0 - 200.0;
            let lo = Vec3::new(r(1), r(2), r(3));
            let visible = (0..125).any(|k| {
                let c = v.view_proj * (lo + Vec3::new((k % 5) as f32, (k / 5 % 5) as f32, (k / 25) as f32) * 4.0).extend(1.0);
                c.w > 0.0 && c.x.abs() <= c.w && c.y.abs() <= c.w
            });
            let kept = in_frustum(&v, lo, lo + 16.0);
            assert!(kept || !visible);
            on += visible as u32;
            dropped += !kept as u32;
        }
        assert!(on > 500 && dropped > 10_000, "{on} {dropped}");
    }
    #[test]
    fn pyramid_covers_the_screen() {
        assert_eq!(hiz_size(3440, 1440), (2048, 1024, 12));
        assert_eq!(hiz_size(1, 1), (1, 1, 1));
        for (w, h) in [(3440, 1440), (1919, 1079), (5, 3)] { let (x, y, l) = hiz_size(w, h); assert!(x * 2 >= w && y * 2 >= h && 1 << (l - 1) == x.max(y)); }
    }
}

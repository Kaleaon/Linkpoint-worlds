//! Manifold math, f64 throughout. Mirrors the B0 Kotlin core
//! (`core/.../worlds/WorldSession.kt` in the Android scratch) operation for
//! operation so both implementations agree; shared vectors live in
//! `tests/vectors.rs`. Camera-relative f32 conversion happens only at render
//! upload in shells, never here.

use std::ops::{Add, Mul, Sub};

use glam::{DQuat, DVec3, Quat, Vec3};

pub use crate::controller::{
    safe_rotation_arc, FlatCollider, ManifoldKind, MoveInput, RingCollider, SphereCollider,
    SphericalController, WorldCollider,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec3d {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3d {
    pub const ZERO: Self = Self::new(0.0, 0.0, 0.0);
    pub const X: Self = Self::new(1.0, 0.0, 0.0);
    pub const Y: Self = Self::new(0.0, 1.0, 0.0);
    pub const Z: Self = Self::new(0.0, 0.0, 1.0);
    pub const NEG_Z: Self = Self::new(0.0, 0.0, -1.0);

    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }
    pub fn dot(self, o: Self) -> f64 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    pub fn cross(self, o: Self) -> Self {
        Self::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }
    pub fn length(self) -> f64 {
        self.dot(self).sqrt()
    }
    pub fn normalized(self, fallback: Self) -> Self {
        let l = self.length();
        if l > 1e-12 {
            Self::new(self.x / l, self.y / l, self.z / l)
        } else {
            fallback
        }
    }
}

impl Add for Vec3d {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}
impl Sub for Vec3d {
    type Output = Self;
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}
impl Mul<f64> for Vec3d {
    type Output = Self;
    fn mul(self, s: f64) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }
}

/// f64 quaternion (x, y, z, w), right-handed Y-up world frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quatd {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

impl Quatd {
    pub const IDENTITY: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        w: 1.0,
    };

    pub fn from_axis_angle(axis: Vec3d, angle: f64) -> Self {
        let a = axis.normalized(Vec3d::Y);
        let s = (angle / 2.0).sin();
        Self {
            x: a.x * s,
            y: a.y * s,
            z: a.z * s,
            w: (angle / 2.0).cos(),
        }
    }

    /// Shortest-arc rotation taking unit `from` to unit `to`; antipode-stable.
    pub fn from_rotation_arc(from: Vec3d, to: Vec3d) -> Self {
        let d = from.dot(to).clamp(-1.0, 1.0);
        if d > 1.0 - 1e-12 {
            return Self::IDENTITY;
        }
        if d < -1.0 + 1e-12 {
            let axis = if from.x.abs() < 0.9 {
                from.cross(Vec3d::X)
            } else {
                from.cross(Vec3d::Y)
            };
            return Self::from_axis_angle(axis.normalized(Vec3d::X), std::f64::consts::PI);
        }
        let axis = from.cross(to);
        Self {
            x: axis.x,
            y: axis.y,
            z: axis.z,
            w: 1.0 + d,
        }
        .normalized()
    }

    pub fn rotate(self, v: Vec3d) -> Vec3d {
        let u = Vec3d::new(self.x, self.y, self.z);
        let t = u.cross(v) * 2.0;
        v + t * self.w + u.cross(t)
    }

    pub fn normalized(self) -> Self {
        let l = (self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w).sqrt();
        if l > 1e-12 {
            Self {
                x: self.x / l,
                y: self.y / l,
                z: self.z / l,
                w: self.w / l,
            }
        } else {
            Self::IDENTITY
        }
    }
}

impl Mul for Quatd {
    type Output = Self;
    fn mul(self, o: Self) -> Self {
        Self {
            x: self.w * o.x + self.x * o.w + self.y * o.z - self.z * o.y,
            y: self.w * o.y - self.x * o.z + self.y * o.w + self.z * o.x,
            z: self.w * o.z + self.x * o.y - self.y * o.x + self.z * o.w,
            w: self.w * o.w - self.x * o.x - self.y * o.y - self.z * o.z,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manifold {
    Sphere,
    Ring,
    Flat,
}

impl Manifold {
    pub fn as_str(self) -> &'static str {
        match self {
            Manifold::Sphere => "sphere",
            Manifold::Ring => "ring",
            Manifold::Flat => "flat",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "sphere" => Some(Manifold::Sphere),
            "ring" => Some(Manifold::Ring),
            "flat" => Some(Manifold::Flat),
            _ => None,
        }
    }

    /// Local up at a world position (ARCHITECTURE §2).
    /// Sphere: radial from centre. Ring: inward radial in the ring (XZ)
    /// plane, so avatars stand on the concave inner deck. Flat: +Y.
    pub fn up_at(self, pos: Vec3d) -> Vec3d {
        match self {
            Manifold::Sphere => pos.normalized(Vec3d::Y),
            Manifold::Ring => Vec3d::new(-pos.x, 0.0, -pos.z).normalized(Vec3d::X),
            Manifold::Flat => Vec3d::Y,
        }
    }
}

/// Parallel-transport `orientation` so its up aligns with `target_up`,
/// then yaw around the new up. No pole flips, no gimbal lock.
pub fn transport_and_yaw(orientation: Quatd, target_up: Vec3d, yaw_delta: f64) -> Quatd {
    let current_up = orientation.rotate(Vec3d::Y);
    let align = Quatd::from_rotation_arc(current_up, target_up);
    let mut o = (align * orientation).normalized();
    if yaw_delta != 0.0 {
        o = (Quatd::from_axis_angle(target_up, yaw_delta) * o).normalized();
    }
    o
}

/// Converts a world-space `f64` pose `(world_pos, world_rot)` into a camera-relative `f32`
/// pose `(rel_pos, rot)` for rendering, preserving sub-millimeter precision beyond 8.4 km
/// by subtracting `camera_pos` in `f64` before narrowing to `f32`.
pub fn world_pose_to_camera_relative_f32(
    world_pos: DVec3,
    world_rot: DQuat,
    camera_pos: DVec3,
) -> (Vec3, Quat) {
    let rel = (world_pos - camera_pos).as_vec3();
    let rot = if world_rot.length_squared() > 1e-12 && world_rot.is_finite() {
        world_rot.normalize().as_quat().normalize()
    } else {
        Quat::IDENTITY
    };
    (rel, rot)
}

/// Converts a `Vec3d` world position into camera-relative `[f32; 3]` coordinates for rendering.
pub fn vec3d_to_camera_relative_f32(world_pos: Vec3d, camera_pos: Vec3d) -> [f32; 3] {
    let rel = world_pos - camera_pos;
    [rel.x as f32, rel.y as f32, rel.z as f32]
}

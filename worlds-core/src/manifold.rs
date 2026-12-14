//! Manifold math, f64 throughout. Mirrors the B0 Kotlin core
//! (`core/.../worlds/WorldSession.kt` in the Android scratch) operation for
//! operation so both implementations agree; shared vectors live in
//! `tests/vectors.rs`. Camera-relative f32 conversion happens only at render
//! upload in shells, never here.
//!
//! Also provides `SphereManifold` helpers for local 30–60 Hz interactive item
//! prediction with parallel transport.

use std::ops::{Add, Mul, Sub};

/// Double-precision 3D vector for world-space manifold coordinates.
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
    pub const UNIT_Y: Self = Self::Y;
    pub const UNIT_Z: Self = Self::Z;

    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    pub const fn to_array(self) -> [f64; 3] {
        [self.x, self.y, self.z]
    }

    pub const fn from_array(a: [f64; 3]) -> Self {
        Self {
            x: a[0],
            y: a[1],
            z: a[2],
        }
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    pub fn scale(self, s: f64) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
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

    pub fn length_sq(self) -> f64 {
        self.dot(self)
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

    pub fn normalize_or_y(self) -> Self {
        let len = self.length();
        if len > 1e-12 && len.is_finite() {
            self.scale(1.0 / len)
        } else {
            Self::UNIT_Y
        }
    }

    /// Convert world-space `f64` position to camera-relative `f32` for Filament.
    pub fn camera_relative_f32(self, camera_pos: Self) -> [f32; 3] {
        let d = self - camera_pos;
        [d.x as f32, d.y as f32, d.z as f32]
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

    pub const fn to_array(self) -> [f64; 4] {
        [self.x, self.y, self.z, self.w]
    }

    pub const fn to_f32_array(self) -> [f32; 4] {
        [self.x as f32, self.y as f32, self.z as f32, self.w as f32]
    }

    pub const fn from_array(a: [f64; 4]) -> Self {
        Self {
            x: a[0],
            y: a[1],
            z: a[2],
            w: a[3],
        }
    }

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

    pub fn rotate_vec(self, v: Vec3d) -> Vec3d {
        self.rotate(v)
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

    pub fn normalize(self) -> Self {
        let len = (self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w).sqrt();
        if len > 1e-12 && len.is_finite() {
            Self {
                x: self.x / len,
                y: self.y / len,
                z: self.z / len,
                w: self.w / len,
            }
        } else {
            Self::IDENTITY
        }
    }

    pub fn local_up(self) -> Vec3d {
        self.rotate(Vec3d::UNIT_Y)
    }

    pub fn local_forward(self) -> Vec3d {
        self.rotate(Vec3d::UNIT_Z)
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

/// Spherical planet manifold (default radius 64.0 m per `docs/ARCHITECTURE.md` §2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SphereManifold {
    pub center: Vec3d,
    pub radius: f64,
}

impl Default for SphereManifold {
    fn default() -> Self {
        Self {
            center: Vec3d::ZERO,
            radius: 64.0,
        }
    }
}

impl SphereManifold {
    pub fn new(radius: f64) -> Self {
        Self {
            center: Vec3d::ZERO,
            radius: radius.max(1.0),
        }
    }

    /// Outward surface normal ("up" vector) at `pos`.
    pub fn surface_normal(&self, pos: Vec3d) -> Vec3d {
        (pos - self.center).normalize_or_y()
    }

    /// Project a world position onto the sphere surface plus `hover_offset_m`.
    pub fn snap_to_surface(&self, pos: Vec3d, hover_offset_m: f64) -> Vec3d {
        let n = self.surface_normal(pos);
        self.center + n.scale(self.radius + hover_offset_m)
    }

    /// Parallel-transport an orientation quaternion onto the new surface normal
    /// and apply yaw around that normal.
    pub fn parallel_transport_yaw(
        &self,
        current_rot: Quatd,
        new_pos: Vec3d,
        yaw_rad: f64,
    ) -> Quatd {
        let cur_up = current_rot.local_up();
        let new_up = self.surface_normal(new_pos);
        let align = Quatd::from_rotation_arc(cur_up, new_up);
        let transported = (align * current_rot).normalize();
        let yaw_q = Quatd::from_axis_angle(new_up, yaw_rad);
        (yaw_q * transported).normalize()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_transport_crosses_north_pole_without_flip() {
        let planet = SphereManifold::new(64.0);
        let mut pos = Vec3d::new(0.0, 64.0, 0.0);
        let mut rot = Quatd::IDENTITY;

        // Drive smoothly across the pole and around the sphere.
        for _ in 0..400 {
            let fwd = rot.local_forward();
            pos = planet.snap_to_surface(pos + fwd.scale(1.0), 0.0);
            rot = planet.parallel_transport_yaw(rot, pos, 0.0);
            let up = rot.local_up();
            let normal = planet.surface_normal(pos);
            assert!((up.dot(normal) - 1.0).abs() < 1e-6);
            assert!(pos.is_finite());
        }
    }
}

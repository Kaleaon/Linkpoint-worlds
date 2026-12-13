//! `f64` spherical planet manifold math with parallel transport.
//!
//! Matches `docs/ARCHITECTURE.md` §2 & §9:
//! - Right-handed, Y-up core coordinates.
//! - World-space positions in `f64`; rendering uses camera-relative `f32`.
//! - Parallel transport rotates the vehicle/character frame by the shortest arc
//!   from its previous surface normal to the new surface normal, preventing
//!   gimbal lock and pole flips.

/// Double-precision 3D vector for world-space manifold coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec3d {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3d {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
    pub const UNIT_Y: Self = Self {
        x: 0.0,
        y: 1.0,
        z: 0.0,
    };
    pub const UNIT_Z: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 1.0,
    };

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

    #[allow(clippy::should_implement_trait)]
    pub fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }

    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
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
        self.length_sq().sqrt()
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
        let d = self.sub(camera_pos);
        [d.x as f32, d.y as f32, d.z as f32]
    }
}

/// Double-precision unit quaternion `(x, y, z, w)`.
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

    pub fn from_axis_angle(axis: Vec3d, angle_rad: f64) -> Self {
        let a = axis.normalize_or_y();
        let half = 0.5 * angle_rad;
        let (s, c) = half.sin_cos();
        Self {
            x: a.x * s,
            y: a.y * s,
            z: a.z * s,
            w: c,
        }
        .normalize()
    }

    /// Shortest-arc quaternion rotating unit vector `from` onto unit vector `to`.
    /// Handles parallel and anti-parallel edge cases without NaN.
    pub fn from_rotation_arc(from: Vec3d, to: Vec3d) -> Self {
        let f = from.normalize_or_y();
        let t = to.normalize_or_y();
        let dot = f.dot(t).clamp(-1.0, 1.0);
        if dot > 1.0 - 1e-10 {
            return Self::IDENTITY;
        }
        if dot < -1.0 + 1e-10 {
            // 180-degree rotation around any orthogonal axis.
            let ortho = if f.x.abs() < 0.9 {
                Vec3d::new(1.0, 0.0, 0.0)
            } else {
                Vec3d::new(0.0, 0.0, 1.0)
            };
            let axis = f.cross(ortho).normalize_or_y();
            return Self {
                x: axis.x,
                y: axis.y,
                z: axis.z,
                w: 0.0,
            };
        }
        let c = f.cross(t);
        Self {
            x: c.x,
            y: c.y,
            z: c.z,
            w: 1.0 + dot,
        }
        .normalize()
    }

    #[allow(clippy::should_implement_trait)]
    pub fn mul(self, rhs: Self) -> Self {
        Self {
            x: self.w * rhs.x + self.x * rhs.w + self.y * rhs.z - self.z * rhs.y,
            y: self.w * rhs.y - self.x * rhs.z + self.y * rhs.w + self.z * rhs.x,
            z: self.w * rhs.z + self.x * rhs.y - self.y * rhs.x + self.z * rhs.w,
            w: self.w * rhs.w - self.x * rhs.x - self.y * rhs.y - self.z * rhs.z,
        }
        .normalize()
    }

    pub fn rotate_vec(self, v: Vec3d) -> Vec3d {
        let qv = Vec3d::new(self.x, self.y, self.z);
        let t = qv.cross(v).scale(2.0);
        v.add(t.scale(self.w)).add(qv.cross(t))
    }

    pub fn local_up(self) -> Vec3d {
        self.rotate_vec(Vec3d::UNIT_Y)
    }

    pub fn local_forward(self) -> Vec3d {
        self.rotate_vec(Vec3d::UNIT_Z)
    }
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
        pos.sub(self.center).normalize_or_y()
    }

    /// Project a world position onto the sphere surface plus `hover_offset_m`.
    pub fn snap_to_surface(&self, pos: Vec3d, hover_offset_m: f64) -> Vec3d {
        let n = self.surface_normal(pos);
        self.center.add(n.scale(self.radius + hover_offset_m))
    }

    /// Parallel-transport an orientation quaternion onto the new surface normal
    /// and apply yaw around that normal.
    pub fn parallel_transport_yaw(&self, current_rot: Quatd, new_pos: Vec3d, yaw_rad: f64) -> Quatd {
        let cur_up = current_rot.local_up();
        let new_up = self.surface_normal(new_pos);
        let align = Quatd::from_rotation_arc(cur_up, new_up);
        let transported = align.mul(current_rot);
        let yaw_q = Quatd::from_axis_angle(new_up, yaw_rad);
        yaw_q.mul(transported)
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
            pos = planet.snap_to_surface(pos.add(fwd.scale(1.0)), 0.0);
            rot = planet.parallel_transport_yaw(rot, pos, 0.0);
            let up = rot.local_up();
            let normal = planet.surface_normal(pos);
            assert!((up.dot(normal) - 1.0).abs() < 1e-6);
            assert!(pos.is_finite());
        }
    }
}

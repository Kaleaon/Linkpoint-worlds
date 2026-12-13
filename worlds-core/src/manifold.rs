//! Double-precision (`f64`) parallel-transport manifold math.
//!
//! Matches `docs/ARCHITECTURE.md §2, §9` (right-handed, Y-up, `f64` world-space
//! coordinates) and the parallel-transport equations from the Linkpoint Worlds
//! design guide so client-side kinematic prediction and authoritative remote
//! WASM physics agree bit-for-bit without gimbal lock or pole flips.

use std::ops::{Add, AddAssign, Mul, Neg, Sub, SubAssign};

/// Double-precision 3D vector (`f64` world-space coordinates).
#[derive(Clone, Copy, Debug, PartialEq)]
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
    pub const X: Self = Self {
        x: 1.0,
        y: 0.0,
        z: 0.0,
    };
    pub const Y: Self = Self {
        x: 0.0,
        y: 1.0,
        z: 0.0,
    };
    pub const Z: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 1.0,
    };
    pub const NEG_Z: Self = Self {
        x: 0.0,
        y: 0.0,
        z: -1.0,
    };

    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    pub fn dot(self, rhs: Self) -> f64 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    pub fn cross(self, rhs: Self) -> Self {
        Self {
            x: self.y * rhs.z - self.z * rhs.y,
            y: self.z * rhs.x - self.x * rhs.z,
            z: self.x * rhs.y - self.y * rhs.x,
        }
    }

    pub fn length_squared(self) -> f64 {
        self.dot(self)
    }

    pub fn length(self) -> f64 {
        self.length_squared().sqrt()
    }

    pub fn distance(self, rhs: Self) -> f64 {
        (self - rhs).length()
    }

    pub fn normalize_or(self, fallback: Self) -> Self {
        let len = self.length();
        if len > 1e-12 {
            self * (1.0 / len)
        } else {
            fallback
        }
    }

    pub fn normalize_or_zero(self) -> Self {
        self.normalize_or(Self::ZERO)
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

impl Add for Vec3d {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y, self.z + rhs.z)
    }
}

impl AddAssign for Vec3d {
    fn add_assign(&mut self, rhs: Self) {
        self.x += rhs.x;
        self.y += rhs.y;
        self.z += rhs.z;
    }
}

impl Sub for Vec3d {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y, self.z - rhs.z)
    }
}

impl SubAssign for Vec3d {
    fn sub_assign(&mut self, rhs: Self) {
        self.x -= rhs.x;
        self.y -= rhs.y;
        self.z -= rhs.z;
    }
}

impl Mul<f64> for Vec3d {
    type Output = Self;
    fn mul(self, rhs: f64) -> Self {
        Self::new(self.x * rhs, self.y * rhs, self.z * rhs)
    }
}

impl Neg for Vec3d {
    type Output = Self;
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z)
    }
}

/// Double-precision unit quaternion `(x, y, z, w)`.
#[derive(Clone, Copy, Debug, PartialEq)]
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

    pub const fn new(x: f64, y: f64, z: f64, w: f64) -> Self {
        Self { x, y, z, w }
    }

    pub fn from_axis_angle(axis: Vec3d, angle_rad: f64) -> Self {
        let axis = axis.normalize_or(Vec3d::Y);
        let half = angle_rad * 0.5;
        let (s, c) = half.sin_cos();
        Self::new(axis.x * s, axis.y * s, axis.z * s, c).normalize()
    }

    /// Shortest-arc quaternion rotating unit vector `from` to unit vector `to`.
    /// Safely handles parallel and antipodal (`180 deg`) edge cases without NaN.
    pub fn from_rotation_arc(from: Vec3d, to: Vec3d) -> Self {
        let f = from.normalize_or(Vec3d::Y);
        let t = to.normalize_or(Vec3d::Y);
        let dot = f.dot(t).clamp(-1.0, 1.0);
        if dot > 0.999_999_999 {
            return Self::IDENTITY;
        }
        if dot < -0.999_999_999 {
            let mut ortho = Vec3d::X.cross(f);
            if ortho.length_squared() < 1e-12 {
                ortho = Vec3d::Z.cross(f);
            }
            let axis = ortho.normalize_or(Vec3d::X);
            return Self::new(axis.x, axis.y, axis.z, 0.0);
        }
        let cross = f.cross(t);
        let w = 1.0 + dot;
        Self::new(cross.x, cross.y, cross.z, w).normalize()
    }

    pub fn normalize(self) -> Self {
        let len = (self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w).sqrt();
        if len > 1e-12 {
            let inv = 1.0 / len;
            Self::new(self.x * inv, self.y * inv, self.z * inv, self.w * inv)
        } else {
            Self::IDENTITY
        }
    }

    pub fn conjugate(self) -> Self {
        Self::new(-self.x, -self.y, -self.z, self.w)
    }

    pub fn dot(self, rhs: Self) -> f64 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z + self.w * rhs.w
    }

    /// Angular distance in radians between two unit quaternions.
    pub fn angle_between(self, rhs: Self) -> f64 {
        let d = self.dot(rhs).abs().clamp(0.0, 1.0);
        2.0 * d.acos()
    }

    /// Spherical linear interpolation along the shortest arc.
    pub fn slerp(self, mut rhs: Self, t: f64) -> Self {
        let t = t.clamp(0.0, 1.0);
        let mut dot = self.dot(rhs);
        if dot < 0.0 {
            dot = -dot;
            rhs = Self::new(-rhs.x, -rhs.y, -rhs.z, -rhs.w);
        }
        if dot > 0.9995 {
            return Self::new(
                self.x + t * (rhs.x - self.x),
                self.y + t * (rhs.y - self.y),
                self.z + t * (rhs.z - self.z),
                self.w + t * (rhs.w - self.w),
            )
            .normalize();
        }
        let theta_0 = dot.clamp(-1.0, 1.0).acos();
        let theta = theta_0 * t;
        let sin_theta = theta.sin();
        let sin_theta_0 = theta_0.sin();
        let s0 = theta.cos() - dot * sin_theta / sin_theta_0;
        let s1 = sin_theta / sin_theta_0;
        Self::new(
            s0 * self.x + s1 * rhs.x,
            s0 * self.y + s1 * rhs.y,
            s0 * self.z + s1 * rhs.z,
            s0 * self.w + s1 * rhs.w,
        )
        .normalize()
    }

    pub fn mul_vec3(self, v: Vec3d) -> Vec3d {
        let qv = Vec3d::new(self.x, self.y, self.z);
        let t = qv.cross(v) * 2.0;
        v + t * self.w + qv.cross(t)
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite() && self.w.is_finite()
    }
}

impl Mul for Quatd {
    type Output = Self;
    fn mul(self, rhs: Self) -> Self {
        Self::new(
            self.w * rhs.x + self.x * rhs.w + self.y * rhs.z - self.z * rhs.y,
            self.w * rhs.y - self.x * rhs.z + self.y * rhs.w + self.z * rhs.x,
            self.w * rhs.z + self.x * rhs.y - self.y * rhs.x + self.z * rhs.w,
            self.w * rhs.w - self.x * rhs.x - self.y * rhs.y - self.z * rhs.z,
        )
    }
}

/// Active world manifold defining local gravity, up vector, and surface projection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Manifold {
    /// Spherical planetoid with center and nominal surface radius (meters).
    Sphere { center: Vec3d, radius: f64 },
    /// Halo-style ring world (inward radial up on the XZ plane).
    Ring { radius: f64 },
    /// Classic flat Y-up surface at `ground_y`.
    Flat { ground_y: f64 },
}

impl Manifold {
    /// Computes the unit local up vector at `position`.
    pub fn local_up(&self, position: Vec3d) -> Vec3d {
        match *self {
            Manifold::Sphere { center, .. } => (position - center).normalize_or(Vec3d::Y),
            Manifold::Ring { .. } => {
                let radial_xz = Vec3d::new(position.x, 0.0, position.z);
                (-radial_xz).normalize_or(Vec3d::X)
            }
            Manifold::Flat { .. } => Vec3d::Y,
        }
    }

    /// Projects `position` onto the nominal manifold surface and returns
    /// `(clamped_position, is_grounded)`.
    pub fn clamp_to_surface(&self, position: Vec3d) -> (Vec3d, bool) {
        match *self {
            Manifold::Sphere { center, radius } => {
                let offset = position - center;
                let dist = offset.length();
                if dist <= radius {
                    let up = offset.normalize_or(Vec3d::Y);
                    (center + up * radius, true)
                } else {
                    (position, false)
                }
            }
            Manifold::Ring { radius } => {
                let radial_xz = Vec3d::new(position.x, 0.0, position.z);
                let dist = radial_xz.length();
                if dist >= radius {
                    let out = radial_xz.normalize_or(Vec3d::X);
                    (Vec3d::new(out.x * radius, position.y, out.z * radius), true)
                } else {
                    (position, false)
                }
            }
            Manifold::Flat { ground_y } => {
                if position.y <= ground_y {
                    (Vec3d::new(position.x, ground_y, position.z), true)
                } else {
                    (position, false)
                }
            }
        }
    }
}

/// Parallel-transports `orientation` to align with `target_up` and applies
/// yaw rotation `yaw_delta_rad` around `target_up`.
pub fn parallel_transport_orientation(
    orientation: Quatd,
    target_up: Vec3d,
    yaw_delta_rad: f64,
) -> Quatd {
    let current_up = orientation.mul_vec3(Vec3d::Y);
    let align_rot = Quatd::from_rotation_arc(current_up, target_up);
    let base_rot = (align_rot * orientation).normalize();
    let yaw_rot = Quatd::from_axis_angle(target_up, yaw_delta_rad);
    (yaw_rot * base_rot).normalize()
}

/// Kinematic state of a vehicle or interactive shell on a manifold.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KinematicState {
    pub position: Vec3d,
    pub velocity: Vec3d,
    pub orientation: Quatd,
    pub grounded: bool,
}

/// Local steering/movement input for a single prediction tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VehicleInput {
    /// Strafe / lateral steer in `[-1.0, 1.0]`.
    pub strafe: f64,
    /// Forward throttle in `[-1.0, 1.0]`.
    pub forward: f64,
    /// Yaw turn rate delta in radians for this tick (positive = turn left).
    pub yaw_delta_rad: f64,
    /// Optional upward jump / boost impulse along local up.
    pub jump: bool,
}

impl VehicleInput {
    pub const NEUTRAL: Self = Self {
        strafe: 0.0,
        forward: 0.0,
        yaw_delta_rad: 0.0,
        jump: false,
    };
}

/// Tunable kinematic parameters shared by local prediction and authoritative host.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KinematicParams {
    pub max_speed_mps: f64,
    pub gravity_mps2: f64,
    pub jump_speed_mps: f64,
}

impl Default for KinematicParams {
    fn default() -> Self {
        Self {
            max_speed_mps: 12.0,
            gravity_mps2: 9.81,
            jump_speed_mps: 5.5,
        }
    }
}

/// Integrates one kinematic step on `manifold` using parallel transport.
pub fn step_kinematics(
    manifold: &Manifold,
    state: KinematicState,
    input: VehicleInput,
    params: KinematicParams,
    dt_s: f64,
) -> KinematicState {
    let dt = dt_s.clamp(0.0, 0.1);
    let target_up = manifold.local_up(state.position);

    // Parallel transport + yaw around local up.
    let orientation =
        parallel_transport_orientation(state.orientation, target_up, input.yaw_delta_rad);

    // Tangent-plane velocity projection (-Z forward, +X right).
    let forward = orientation.mul_vec3(Vec3d::NEG_Z);
    let right = orientation.mul_vec3(Vec3d::X);
    let wish_raw = right * input.strafe.clamp(-1.0, 1.0) + forward * input.forward.clamp(-1.0, 1.0);
    let wish_len = wish_raw.length();
    let tangent_vel = if wish_len > 1.0 {
        wish_raw * (params.max_speed_mps / wish_len)
    } else {
        wish_raw * params.max_speed_mps
    };

    let mut radial_speed = state.velocity.dot(target_up);
    if input.jump && state.grounded {
        radial_speed = params.jump_speed_mps;
    }
    radial_speed -= params.gravity_mps2 * dt;

    let mut velocity = tangent_vel + target_up * radial_speed;
    let next_pos_unclamped = state.position + velocity * dt;
    let (position, grounded) = manifold.clamp_to_surface(next_pos_unclamped);

    // Recompute local up at the new position and zero inward radial velocity when grounded.
    let new_up = manifold.local_up(position);
    let aligned_orientation = parallel_transport_orientation(orientation, new_up, 0.0);
    if grounded {
        let new_radial = velocity.dot(new_up);
        if new_radial < 0.0 {
            velocity -= new_up * new_radial;
        }
    }

    KinematicState {
        position,
        velocity,
        orientation: aligned_orientation,
        grounded,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pole_crossing_has_no_gimbal_flip_or_nan() {
        let planet = Manifold::Sphere {
            center: Vec3d::ZERO,
            radius: 64.0,
        };
        let mut state = KinematicState {
            position: Vec3d::new(0.0, 0.0, 64.0), // equator
            velocity: Vec3d::ZERO,
            orientation: Quatd::from_rotation_arc(Vec3d::Y, Vec3d::Z),
            grounded: true,
        };
        let params = KinematicParams::default();
        // Walk continuously over the North Pole and beyond (~half circumference).
        let mut prev_forward = state.orientation.mul_vec3(Vec3d::NEG_Z);
        for _ in 0..1200 {
            state = step_kinematics(
                &planet,
                state,
                VehicleInput {
                    strafe: 0.0,
                    forward: 1.0,
                    yaw_delta_rad: 0.0,
                    jump: false,
                },
                params,
                1.0 / 60.0,
            );
            assert!(state.position.is_finite());
            assert!(state.orientation.is_finite());
            let cur_forward = state.orientation.mul_vec3(Vec3d::NEG_Z);
            // Forward vector must vary smoothly (no 180-degree pole flip).
            assert!(
                prev_forward.dot(cur_forward) > 0.99,
                "detected sudden orientation flip across pole: dot={}",
                prev_forward.dot(cur_forward)
            );
            prev_forward = cur_forward;
        }
        // Confirm we actually traveled far around the sphere (passed over pole).
        assert!(state.position.z < -40.0);
    }

    #[test]
    fn ring_manifold_inward_radial_up() {
        let ring = Manifold::Ring { radius: 100.0 };
        let up = ring.local_up(Vec3d::new(100.0, 5.0, 0.0));
        assert!((up.x + 1.0).abs() < 1e-9);
        assert!(up.y.abs() < 1e-9);
        assert!(up.z.abs() < 1e-9);
    }
}

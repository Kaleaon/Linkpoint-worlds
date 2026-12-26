//! Manifold math, f64 throughout. Mirrors the B0 Kotlin core
//! (`core/.../worlds/WorldSession.kt` in the Android scratch) operation for
//! operation so both implementations agree; shared vectors live in
//! `tests/vectors.rs`. Camera-relative f32 conversion happens only at render
//! upload in shells, never here.
//!
//! Also provides `SphereManifold` helpers for local 30–60 Hz interactive item
//! prediction with parallel transport (`docs/LOCAL-PREDICTION-ASYNC-WASM.md`)
//! and parameterized [`ManifoldSurface`] projection and parallel-transport
//! kinematic stepping for hybrid client prediction (`docs/HYBRID-WASM-RESILIENCE.md`).

use std::ops::{Add, Mul, Neg, Sub};

use glam::{DQuat, DVec3, Quat, Vec3};

pub use crate::controller::{
    safe_rotation_arc, FlatCollider, ManifoldKind, MoveInput, RingCollider, SphereCollider,
    SphericalController, WorldCollider,
};

/// Double-precision 3D vector (`f64` world-space manifold coordinates).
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

    pub fn length_squared(self) -> f64 {
        self.dot(self)
    }

    pub fn length(self) -> f64 {
        self.dot(self).sqrt()
    }

    pub fn distance(self, rhs: Self) -> f64 {
        (self - rhs).length()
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

    pub fn normalize_or(self, fallback: Self) -> Self {
        self.normalized(fallback)
    }

    pub fn normalize_or_zero(self) -> Self {
        self.normalized(Self::ZERO)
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

impl Neg for Vec3d {
    type Output = Self;
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z)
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

    pub const fn new(x: f64, y: f64, z: f64, w: f64) -> Self {
        Self { x, y, z, w }
    }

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

    pub fn mul_vec3(self, v: Vec3d) -> Vec3d {
        self.rotate(v)
    }

    pub fn normalized(self) -> Self {
        let l = (self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w).sqrt();
        if l > 1e-12 && l.is_finite() {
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
        self.normalized()
    }

    pub fn local_up(self) -> Vec3d {
        self.rotate(Vec3d::UNIT_Y)
    }

    pub fn local_forward(self) -> Vec3d {
        self.rotate(Vec3d::UNIT_Z)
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
            .normalized();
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
        .normalized()
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite() && self.w.is_finite()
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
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

/// Parameterized world manifold surface defining local gravity, up vector,
/// and nominal surface projection for hybrid client kinematic prediction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ManifoldSurface {
    /// Spherical planetoid with center and nominal surface radius (meters).
    Sphere { center: Vec3d, radius: f64 },
    /// Halo-style ring world (inward radial up on the XZ plane).
    Ring { radius: f64 },
    /// Classic flat Y-up surface at `ground_y`.
    Flat { ground_y: f64 },
}

impl ManifoldSurface {
    /// Returns the canonical [`Manifold`] kind for this surface.
    pub fn kind(&self) -> Manifold {
        match *self {
            ManifoldSurface::Sphere { .. } => Manifold::Sphere,
            ManifoldSurface::Ring { .. } => Manifold::Ring,
            ManifoldSurface::Flat { .. } => Manifold::Flat,
        }
    }

    /// Computes the unit local up vector at `position`.
    pub fn local_up(&self, position: Vec3d) -> Vec3d {
        match *self {
            ManifoldSurface::Sphere { center, .. } => (position - center).normalized(Vec3d::Y),
            ManifoldSurface::Ring { .. } => Manifold::Ring.up_at(position),
            ManifoldSurface::Flat { .. } => Manifold::Flat.up_at(position),
        }
    }

    /// Projects `position` onto the nominal manifold surface and returns
    /// `(clamped_position, is_grounded)`.
    pub fn clamp_to_surface(&self, position: Vec3d) -> (Vec3d, bool) {
        match *self {
            ManifoldSurface::Sphere { center, radius } => {
                let offset = position - center;
                let dist = offset.length();
                if dist <= radius {
                    let up = offset.normalized(Vec3d::Y);
                    (center + up * radius, true)
                } else {
                    (position, false)
                }
            }
            ManifoldSurface::Ring { radius } => {
                let radial_xz = Vec3d::new(position.x, 0.0, position.z);
                let dist = radial_xz.length();
                if dist >= radius {
                    let out = radial_xz.normalized(Vec3d::X);
                    (Vec3d::new(out.x * radius, position.y, out.z * radius), true)
                } else {
                    (position, false)
                }
            }
            ManifoldSurface::Flat { ground_y } => {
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
    transport_and_yaw(orientation, target_up, yaw_delta_rad)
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
    manifold: &ManifoldSurface,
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
    let forward = orientation.rotate(Vec3d::NEG_Z);
    let right = orientation.rotate(Vec3d::X);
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
            velocity = velocity - new_up * new_radial;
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

    #[test]
    fn pole_crossing_has_no_gimbal_flip_or_nan() {
        let planet = ManifoldSurface::Sphere {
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
        let mut prev_forward = state.orientation.rotate(Vec3d::NEG_Z);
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
            let cur_forward = state.orientation.rotate(Vec3d::NEG_Z);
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
        let ring = ManifoldSurface::Ring { radius: 100.0 };
        let up = ring.local_up(Vec3d::new(100.0, 5.0, 0.0));
        assert!((up.x + 1.0).abs() < 1e-9);
        assert!(up.y.abs() < 1e-9);
        assert!(up.z.abs() < 1e-9);
    }
}

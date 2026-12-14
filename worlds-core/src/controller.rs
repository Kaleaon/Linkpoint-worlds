//! Hardened curved-manifold character and third-person camera controller in `f64` world-space
//! (right-handed Y-up, `glam::{DVec3, DQuat, DVec2}`).
//!
//! Camera-relative `f32` conversion happens only at the render boundary via
//! [`crate::manifold::world_pose_to_camera_relative_f32`].

use glam::{DQuat, DVec2, DVec3};

/// Distance threshold (meters) below which local up-vector normalization is skipped
/// and the avatar's previous `current_up` is retained to avoid center/axis singularities.
pub const SINGULARITY_EPSILON: f64 = 1e-4;

/// Dot-product threshold below which two unit vectors are treated as antipodal (180 degrees).
pub const ANTIPODAL_DOT_THRESHOLD: f64 = -0.999;

/// Default avatar movement speed in meters per second.
pub const DEFAULT_MOVE_SPEED: f64 = 8.0;

/// Default gravitational acceleration in meters per second squared.
pub const DEFAULT_GRAVITY: f64 = 9.81;

/// Default camera eye height above avatar position in meters.
pub const DEFAULT_EYE_HEIGHT: f64 = 1.6;

/// Default unobstructed third-person camera boom distance in meters.
pub const DEFAULT_BOOM_DISTANCE: f64 = 5.0;

/// Minimum pitch angle in radians.
pub const MIN_CAM_PITCH: f64 = -1.4;

/// Maximum pitch angle in radians.
pub const MAX_CAM_PITCH: f64 = 1.4;

/// Default avatar collision radius in meters.
pub const DEFAULT_AVATAR_RADIUS: f64 = 0.5;

/// Default spherecast probe radius for camera occlusion in meters.
pub const DEFAULT_CAMERA_PROBE_RADIUS: f64 = 0.2;

/// Default skin margin pulled back from a camera obstacle hit in meters.
pub const DEFAULT_CAMERA_SKIN_MARGIN: f64 = 0.05;

/// Minimum allowed camera boom distance in meters so the camera never enters the avatar.
pub const DEFAULT_MIN_BOOM_DISTANCE: f64 = 0.3;

/// Default exponential damping rate (1/s) for camera boom recovery when obstacles clear.
pub const DEFAULT_BOOM_RECOVERY_RATE: f64 = 8.0;

/// Small altitude tolerance (meters) used to keep a grounded avatar adhered to curved
/// surfaces during tangent-plane stepping without sticking to cliffs or jumps.
const GROUND_STICK_EPSILON: f64 = 0.02;

/// Small radial velocity tolerance (m/s) so IEEE-754 tangent-projection noise
/// does not falsely trigger airborne/jump transitions while grounded.
const RADIAL_VELOCITY_EPSILON: f64 = 1e-6;

/// Curved manifold topology used to derive local gravity and surface up vectors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ManifoldKind {
    /// Spherical planetoid where local `up` points radially outward from `center`.
    Sphere { center: DVec3 },
    /// Halo-style ring world centered on the Y-axis passing through `center`,
    /// where local `up` points radially inward on the XZ plane.
    Ring { center: DVec3 },
}

/// Collision and surface-query interface bridging analytical manifolds and physics backends
/// such as Rapier or Jolt.
pub trait WorldCollider {
    /// Returns the signed world-space height of the ground surface along `up`, defined as
    /// `surface_point.dot(up)`, at the given `position`.
    ///
    /// Returning `None` indicates no supporting surface exists under `position`.
    fn surface_height(&self, position: DVec3, up: DVec3) -> Option<f64>;

    /// Sweeps a sphere of `radius` from `origin` along unit `direction` up to `max_distance`.
    ///
    /// Returns `Some(distance)` in `[0.0, max_distance]` for the closest obstacle hit, or `None`
    /// if the sweep is unobstructed.
    fn spherecast(
        &self,
        origin: DVec3,
        direction: DVec3,
        max_distance: f64,
        radius: f64,
    ) -> Option<f64>;
}

/// Analytical collider for a solid spherical planetoid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SphereCollider {
    pub center: DVec3,
    pub radius: f64,
}

impl SphereCollider {
    pub fn new(center: DVec3, radius: f64) -> Self {
        Self { center, radius }
    }
}

impl WorldCollider for SphereCollider {
    fn surface_height(&self, _position: DVec3, up: DVec3) -> Option<f64> {
        let up = up.try_normalize()?;
        Some(self.center.dot(up) + self.radius)
    }

    fn spherecast(
        &self,
        origin: DVec3,
        direction: DVec3,
        max_distance: f64,
        radius: f64,
    ) -> Option<f64> {
        if max_distance <= 0.0 || !max_distance.is_finite() {
            return None;
        }
        let dir = direction.try_normalize()?;
        let effective_radius = (self.radius + radius.max(0.0)).max(0.0);
        let oc = origin - self.center;
        let c = oc.length_squared() - effective_radius * effective_radius;
        if c <= 0.0 {
            return Some(0.0);
        }
        let b = oc.dot(dir);
        let discriminant = b * b - c;
        if discriminant < 0.0 {
            return None;
        }
        let t = -b - discriminant.sqrt();
        if t >= 0.0 && t <= max_distance {
            Some(t)
        } else {
            None
        }
    }
}

/// Analytical collider for the inner floor of a cylindrical ring world centered on the Y-axis
/// passing through `center`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RingCollider {
    pub center: DVec3,
    pub radius: f64,
}

impl RingCollider {
    pub fn new(center: DVec3, radius: f64) -> Self {
        Self { center, radius }
    }
}

impl WorldCollider for RingCollider {
    fn surface_height(&self, _position: DVec3, up: DVec3) -> Option<f64> {
        let up = up.try_normalize()?;
        // For a ring, `up` points inward from the wall toward the axis, so the inner surface
        // lies at `center - up * radius`, whose projection onto `up` is `center.dot(up) - radius`.
        Some(self.center.dot(up) - self.radius)
    }

    fn spherecast(
        &self,
        origin: DVec3,
        direction: DVec3,
        max_distance: f64,
        radius: f64,
    ) -> Option<f64> {
        if max_distance <= 0.0 || !max_distance.is_finite() {
            return None;
        }
        let dir = direction.try_normalize()?;
        let effective_radius = (self.radius - radius.max(0.0)).max(0.0);
        let oc_xz = DVec2::new(origin.x - self.center.x, origin.z - self.center.z);
        let d_xz = DVec2::new(dir.x, dir.z);

        let c = oc_xz.length_squared() - effective_radius * effective_radius;
        if c >= 0.0 {
            return Some(0.0);
        }
        let a = d_xz.length_squared();
        if a <= 1e-12 {
            return None;
        }
        let b = oc_xz.dot(d_xz);
        let discriminant = b * b - a * c;
        if discriminant < 0.0 {
            return None;
        }
        let t = (-b + discriminant.sqrt()) / a;
        if t >= 0.0 && t <= max_distance {
            Some(t)
        } else {
            None
        }
    }
}

/// Computes the shortest-arc rotation from `from` to `to`, guarding against zero-length inputs
/// and 180-degree antipodal flips (`from.dot(to) < -0.999`).
///
/// When `from` and `to` are antipodal, rotates by `PI` radians around `fallback_axis`
/// (projected orthogonal to `from`, falling back to any orthogonal axis if degenerate).
pub fn safe_rotation_arc(from: DVec3, to: DVec3, fallback_axis: DVec3) -> DQuat {
    let Some(from_n) = from.try_normalize() else {
        return DQuat::IDENTITY;
    };
    let Some(to_n) = to.try_normalize() else {
        return DQuat::IDENTITY;
    };

    let dot = from_n.dot(to_n);
    if dot > 1.0 - 1e-12 {
        return DQuat::IDENTITY;
    }
    if dot < ANTIPODAL_DOT_THRESHOLD {
        let ortho = fallback_axis - from_n * fallback_axis.dot(from_n);
        let axis = ortho
            .try_normalize()
            .unwrap_or_else(|| from_n.any_orthogonal_vector().normalize());
        return DQuat::from_axis_angle(axis, std::f64::consts::PI);
    }

    DQuat::from_rotation_arc(from_n, to_n).normalize()
}

/// Computes the local surface up vector for `manifold` at `position`, retaining `current_up`
/// whenever the distance to the sphere center or ring axis falls below `SINGULARITY_EPSILON`.
fn compute_target_up(manifold: ManifoldKind, position: DVec3, current_up: DVec3) -> DVec3 {
    let fallback_up = current_up.try_normalize().unwrap_or(DVec3::Y);
    let eps_sq = SINGULARITY_EPSILON * SINGULARITY_EPSILON;

    match manifold {
        ManifoldKind::Sphere { center } => {
            let offset = position - center;
            if offset.length_squared() < eps_sq {
                fallback_up
            } else {
                offset.normalize()
            }
        }
        ManifoldKind::Ring { center } => {
            let radial_xz = DVec3::new(position.x - center.x, 0.0, position.z - center.z);
            if radial_xz.length_squared() < eps_sq {
                fallback_up
            } else {
                (-radial_xz).normalize()
            }
        }
    }
}

/// Hardened curved-manifold character and third-person camera controller in `f64` world-space.
#[derive(Debug, Clone)]
pub struct SphericalController {
    pub manifold: ManifoldKind,
    pub position: DVec3,
    pub velocity: DVec3,
    /// Parallel-transported character orientation frame.
    pub orientation: DQuat,
    /// Camera pitch angle in radians, clamped to `[-1.4, 1.4]`.
    pub cam_pitch: f64,
    /// Whether the avatar is currently supported by the ground surface.
    pub is_grounded: bool,
    /// Tangent-plane movement speed in meters per second.
    pub move_speed: f64,
    /// Local gravitational acceleration in meters per second squared.
    pub gravity: f64,
    /// Avatar collision radius above the ground surface in meters.
    pub avatar_radius: f64,
    /// Eye height above `position` along local `up` in meters.
    pub eye_height: f64,
    /// Desired unobstructed camera boom distance in meters.
    pub boom_distance: f64,
    /// Radius of the camera collision spherecast probe in meters.
    pub camera_probe_radius: f64,
    /// Pull-back skin margin from camera obstacle hits in meters.
    pub camera_skin_margin: f64,
    /// Minimum retracted camera distance in meters.
    pub min_boom_distance: f64,
    /// Exponential damping rate (1/s) for smooth boom recovery after an obstacle clears.
    pub boom_recovery_rate: f64,
    /// Current effective camera boom distance after retraction and recovery damping.
    pub current_boom_distance: f64,
    /// Last valid `(cam_pos, cam_rot)` returned by `update` (or computed at construction).
    last_camera_pose: (DVec3, DQuat),
}

impl SphericalController {
    /// Creates a new `SphericalController` on `manifold` with default parameters.
    pub fn new(manifold: ManifoldKind, position: DVec3, orientation: DQuat) -> Self {
        let orientation = if orientation.length_squared() > 1e-12 && orientation.is_finite() {
            orientation.normalize()
        } else {
            DQuat::IDENTITY
        };
        let current_up = (orientation * DVec3::Y).try_normalize().unwrap_or(DVec3::Y);
        let initial_up = compute_target_up(manifold, position, current_up);
        let eye_height = DEFAULT_EYE_HEIGHT;
        let boom_distance = DEFAULT_BOOM_DISTANCE;
        let cam_rot = orientation;
        let cam_pos = position + initial_up * eye_height + (cam_rot * DVec3::Z) * boom_distance;

        Self {
            manifold,
            position,
            velocity: DVec3::ZERO,
            orientation,
            cam_pitch: 0.0,
            is_grounded: false,
            move_speed: DEFAULT_MOVE_SPEED,
            gravity: DEFAULT_GRAVITY,
            avatar_radius: DEFAULT_AVATAR_RADIUS,
            eye_height,
            boom_distance,
            camera_probe_radius: DEFAULT_CAMERA_PROBE_RADIUS,
            camera_skin_margin: DEFAULT_CAMERA_SKIN_MARGIN,
            min_boom_distance: DEFAULT_MIN_BOOM_DISTANCE,
            boom_recovery_rate: DEFAULT_BOOM_RECOVERY_RATE,
            current_boom_distance: boom_distance,
            last_camera_pose: (cam_pos, cam_rot),
        }
    }

    /// Returns the last valid `(cam_pos, cam_rot)` computed by this controller.
    pub fn last_camera_pose(&self) -> (DVec3, DQuat) {
        self.last_camera_pose
    }

    /// Advances avatar orientation, movement, grounding, and third-person camera pose by `dt`.
    ///
    /// - `move_input`: `x` = strafe (`-1..1`), `y` = forward (`-1..1`).
    /// - `look_delta`: `x` = yaw delta (rad), `y` = pitch delta (rad).
    /// - If `dt <= 0.0` or non-finite (or inputs are non-finite), skips physics integration and
    ///   returns the last valid camera pose unchanged.
    pub fn update(
        &mut self,
        collider: &dyn WorldCollider,
        move_input: DVec2,
        look_delta: DVec2,
        dt: f64,
    ) -> (DVec3, DQuat) {
        if dt <= 0.0 || !dt.is_finite() || !move_input.is_finite() || !look_delta.is_finite() {
            return self.last_camera_pose;
        }

        // 1. Compute guarded local up vector
        let current_up = (self.orientation * DVec3::Y)
            .try_normalize()
            .unwrap_or(DVec3::Y);
        let current_right = (self.orientation * DVec3::X)
            .try_normalize()
            .unwrap_or(DVec3::X);
        let target_up = compute_target_up(self.manifold, self.position, current_up);

        // 2. Parallel transport with antipodal guard
        let align_rot = safe_rotation_arc(current_up, target_up, current_right);
        let base_rot = (align_rot * self.orientation).normalize();

        // 3. Apply yaw around the new local up axis
        let yaw_rot = DQuat::from_axis_angle(target_up, -look_delta.x);
        self.orientation = (yaw_rot * base_rot).normalize();

        // 4. Tangent-plane movement and conditional gravity
        let forward = self.orientation * DVec3::NEG_Z;
        let right = self.orientation * DVec3::X;

        let wish_dir = (right * move_input.x + forward * move_input.y).normalize_or_zero();
        let radial_speed = self.velocity.dot(target_up);
        let radial_vel = target_up * radial_speed;

        let apply_gravity = !self.is_grounded || radial_speed < -RADIAL_VELOCITY_EPSILON;
        let gravity_step = if apply_gravity {
            -target_up * self.gravity * dt
        } else {
            DVec3::ZERO
        };

        self.velocity = (wish_dir * self.move_speed) + radial_vel + gravity_step;
        self.position += self.velocity * dt;

        // 5. Ground clamping and radial velocity resolution
        let post_up = compute_target_up(self.manifold, self.position, target_up);
        let is_rising = radial_speed > RADIAL_VELOCITY_EPSILON;
        if let Some(surface_h) = collider.surface_height(self.position, post_up) {
            let altitude = self.position.dot(post_up) - surface_h;
            let post_radial_speed = self.velocity.dot(post_up);
            let stick_tolerance = if self.is_grounded && !is_rising {
                GROUND_STICK_EPSILON
            } else {
                0.0
            };

            if altitude <= self.avatar_radius + stick_tolerance {
                if !is_rising {
                    // Clamp to surface + avatar radius and resolve radial velocity on contact
                    let correction = self.avatar_radius - altitude;
                    self.position += post_up * correction;
                    self.velocity -= post_up * post_radial_speed;
                    self.is_grounded = true;
                } else {
                    // Moving upward (e.g., jumping) off the surface
                    if altitude < self.avatar_radius {
                        let correction = self.avatar_radius - altitude;
                        self.position += post_up * correction;
                    }
                    self.is_grounded = false;
                }
            } else {
                self.is_grounded = false;
            }
        } else {
            self.is_grounded = false;
        }

        // 6. Camera orientation and spherecast-retracted third-person boom
        self.cam_pitch = (self.cam_pitch - look_delta.y).clamp(MIN_CAM_PITCH, MAX_CAM_PITCH);
        let cam_rot =
            (self.orientation * DQuat::from_axis_angle(DVec3::X, self.cam_pitch)).normalize();

        let eye_origin = self.position + post_up * self.eye_height;
        let boom_dir = (cam_rot * DVec3::Z).normalize();
        let max_boom = self.boom_distance.max(self.min_boom_distance);

        let target_boom =
            match collider.spherecast(eye_origin, boom_dir, max_boom, self.camera_probe_radius) {
                Some(hit_dist) => {
                    (hit_dist - self.camera_skin_margin).clamp(self.min_boom_distance, max_boom)
                }
                None => max_boom,
            };

        if target_boom < self.current_boom_distance {
            // Immediate retraction on occlusion so the camera never clips into obstacles
            self.current_boom_distance = target_boom;
        } else {
            // Damped recovery so the boom never snaps abruptly when obstacles clear
            let alpha = 1.0 - (-self.boom_recovery_rate.max(0.0) * dt).exp();
            self.current_boom_distance = (self.current_boom_distance
                + (target_boom - self.current_boom_distance) * alpha)
                .clamp(self.min_boom_distance, max_boom);
        }

        let cam_pos = eye_origin + boom_dir * self.current_boom_distance;
        self.last_camera_pose = (cam_pos, cam_rot);
        self.last_camera_pose
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifold::world_pose_to_camera_relative_f32;

    /// Test collider that delegates surface height to an inner collider and injects a
    /// programmable camera obstacle hit distance for spherecast testing.
    struct ObstacleCollider<C: WorldCollider> {
        inner: C,
        obstacle_hit: Option<f64>,
    }

    impl<C: WorldCollider> WorldCollider for ObstacleCollider<C> {
        fn surface_height(&self, position: DVec3, up: DVec3) -> Option<f64> {
            self.inner.surface_height(position, up)
        }

        fn spherecast(
            &self,
            origin: DVec3,
            direction: DVec3,
            max_distance: f64,
            radius: f64,
        ) -> Option<f64> {
            let inner_hit = self
                .inner
                .spherecast(origin, direction, max_distance, radius);
            match (self.obstacle_hit, inner_hit) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) if a <= max_distance => Some(a),
                (None, Some(b)) => Some(b),
                _ => None,
            }
        }
    }

    #[test]
    fn sphere_grounding_clamps_position_and_zeros_inward_velocity() {
        let radius = 64.0;
        let center = DVec3::ZERO;
        let collider = SphereCollider::new(center, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere { center },
            DVec3::new(0.0, radius + 3.0, 0.0),
            DQuat::IDENTITY,
        );

        assert!(!ctrl.is_grounded);

        // Simulate falling onto the sphere surface
        let dt = 1.0 / 60.0;
        for _ in 0..120 {
            ctrl.update(&collider, DVec2::ZERO, DVec2::ZERO, dt);
        }

        assert!(ctrl.is_grounded, "avatar should be grounded after falling");
        let dist = (ctrl.position - center).length();
        assert!(
            (dist - (radius + ctrl.avatar_radius)).abs() < 1e-6,
            "expected altitude {}, got {}",
            radius + ctrl.avatar_radius,
            dist
        );

        let up = (ctrl.position - center).normalize();
        let radial_vel = ctrl.velocity.dot(up);
        assert!(
            radial_vel.abs() < 1e-9,
            "inward radial velocity should be zeroed on contact, got {}",
            radial_vel
        );

        // Stepping while grounded should not accumulate downward velocity
        for _ in 0..30 {
            ctrl.update(&collider, DVec2::ZERO, DVec2::ZERO, dt);
        }
        assert!(ctrl.is_grounded);
        assert!(ctrl.velocity.dot(up).abs() < 1e-9);
    }

    #[test]
    fn sphere_walking_over_pole_stays_grounded_and_flip_free() {
        let radius = 20.0;
        let center = DVec3::ZERO;
        let collider = SphereCollider::new(center, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere { center },
            DVec3::new(0.0, radius + DEFAULT_AVATAR_RADIUS, 0.0),
            DQuat::IDENTITY,
        );
        ctrl.is_grounded = true;

        let dt = 1.0 / 60.0;
        let mut prev_forward = ctrl.orientation * DVec3::NEG_Z;

        // Walk forward over the north pole and well past it (~120m > half circumference)
        for _ in 0..900 {
            let (cam_pos, cam_rot) = ctrl.update(&collider, DVec2::new(0.0, 1.0), DVec2::ZERO, dt);
            assert!(cam_pos.is_finite());
            assert!(cam_rot.is_finite());
            assert!(ctrl.is_grounded);

            let dist = (ctrl.position - center).length();
            assert!((dist - (radius + ctrl.avatar_radius)).abs() < 1e-6);

            let forward = ctrl.orientation * DVec3::NEG_Z;
            assert!(
                prev_forward.dot(forward) > 0.99,
                "orientation flipped abruptly: dot = {}",
                prev_forward.dot(forward)
            );
            prev_forward = forward;
        }
    }

    #[test]
    fn sphere_walking_and_grounding_beyond_10km_maintains_submillimeter_precision() {
        // Planet centered far beyond 10,000 m from origin so f32 would suffer >1 mm jitter.
        let center = DVec3::new(15_000.0, -12_000.0, 25_000.0);
        let radius = 10_500.0;
        let collider = SphereCollider::new(center, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere { center },
            center + DVec3::new(0.0, radius + 2.0, 0.0),
            DQuat::IDENTITY,
        );

        let dt = 1.0 / 60.0;
        // Fall to ground
        for _ in 0..120 {
            let (cam_pos, cam_rot) = ctrl.update(&collider, DVec2::ZERO, DVec2::ZERO, dt);
            assert!(cam_pos.is_finite());
            assert!(cam_rot.is_finite());
        }
        assert!(ctrl.is_grounded);
        assert!(ctrl.position.length() > 10_000.0);

        // Walk across the surface at >10,000 m from origin and verify sub-millimeter grounding
        let expected_radius = radius + ctrl.avatar_radius;
        for _ in 0..300 {
            let (cam_pos, cam_rot) =
                ctrl.update(&collider, DVec2::new(0.25, 1.0), DVec2::new(0.002, 0.0), dt);
            assert!(ctrl.position.is_finite());
            assert!(ctrl.velocity.is_finite());
            assert!(ctrl.orientation.is_finite());
            assert!(cam_pos.is_finite());
            assert!(cam_rot.is_finite());
            assert!(ctrl.is_grounded);

            let dist = (ctrl.position - center).length();
            let err_meters = (dist - expected_radius).abs();
            assert!(
                err_meters < 1e-4,
                "expected sub-millimeter precision (<1e-4 m), got {err_meters} m"
            );

            // Camera-relative f32 conversion keeps relative offset accurate to sub-millimeter
            let (rel_pos, rel_rot) =
                world_pose_to_camera_relative_f32(ctrl.position, ctrl.orientation, cam_pos);
            assert!(rel_pos.is_finite());
            assert!(rel_rot.is_finite());
            let exact_rel = ctrl.position - cam_pos;
            let render_err = (rel_pos.as_dvec3() - exact_rel).length();
            assert!(
                render_err < 1e-4,
                "camera-relative f32 error {render_err} m exceeded sub-millimeter bound"
            );
        }
    }

    #[test]
    fn ring_grounding_clamps_to_inner_surface() {
        let radius = 64.0;
        let center = DVec3::ZERO;
        let collider = RingCollider::new(center, radius);
        // Start slightly inside the ring (above the inner floor)
        let mut ctrl = SphericalController::new(
            ManifoldKind::Ring { center },
            DVec3::new(radius - 3.0, 0.0, 0.0),
            DQuat::IDENTITY,
        );

        let dt = 1.0 / 60.0;
        for _ in 0..120 {
            ctrl.update(&collider, DVec2::ZERO, DVec2::ZERO, dt);
        }

        assert!(ctrl.is_grounded, "avatar should land on inner ring wall");
        let radial_dist = DVec2::new(ctrl.position.x, ctrl.position.z).length();
        let expected_dist = radius - ctrl.avatar_radius;
        assert!(
            (radial_dist - expected_dist).abs() < 1e-6,
            "expected ring radius {}, got {}",
            expected_dist,
            radial_dist
        );

        let up = compute_target_up(ManifoldKind::Ring { center }, ctrl.position, DVec3::NEG_X);
        assert!(ctrl.velocity.dot(up).abs() < 1e-9);
    }

    #[test]
    fn sphere_center_singularity_retains_current_up() {
        let center = DVec3::new(10.0, -5.0, 2.0);
        let collider = SphereCollider::new(center, 64.0);
        let initial_rot = DQuat::from_axis_angle(DVec3::Z, 0.7).normalize();
        let expected_up = (initial_rot * DVec3::Y).normalize();

        // Position strictly within SINGULARITY_EPSILON (1e-4m) of planet center
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere { center },
            center + DVec3::new(1e-6, 0.0, 0.0),
            initial_rot,
        );

        let computed_up = compute_target_up(ctrl.manifold, ctrl.position, expected_up);
        assert!(
            (computed_up - expected_up).length() < 1e-12,
            "expected current_up {:?}, got {:?}",
            expected_up,
            computed_up
        );

        let (cam_pos, cam_rot) = ctrl.update(&collider, DVec2::ZERO, DVec2::ZERO, 1.0 / 60.0);
        assert!(cam_pos.is_finite());
        assert!(cam_rot.is_finite());
        assert!(ctrl.orientation.is_finite());
    }

    #[test]
    fn ring_axis_singularity_retains_current_up() {
        let center = DVec3::new(3.0, 0.0, -4.0);
        let collider = RingCollider::new(center, 64.0);
        let initial_rot = DQuat::from_axis_angle(DVec3::X, 0.5).normalize();
        let expected_up = (initial_rot * DVec3::Y).normalize();

        // Position on the ring axis (XZ distance < 1e-4m), arbitrary Y offset
        let mut ctrl = SphericalController::new(
            ManifoldKind::Ring { center },
            DVec3::new(center.x + 1e-6, 12.0, center.z - 1e-6),
            initial_rot,
        );

        let computed_up = compute_target_up(ctrl.manifold, ctrl.position, expected_up);
        assert!(
            (computed_up - expected_up).length() < 1e-12,
            "expected current_up {:?}, got {:?}",
            expected_up,
            computed_up
        );

        let (cam_pos, cam_rot) = ctrl.update(&collider, DVec2::ZERO, DVec2::ZERO, 1.0 / 60.0);
        assert!(cam_pos.is_finite());
        assert!(cam_rot.is_finite());
        assert!(ctrl.orientation.is_finite());
    }

    #[test]
    fn antipodal_180_degree_flip_rotates_around_right_axis() {
        let from = DVec3::Y;
        let to = DVec3::NEG_Y;
        let right = DVec3::X;

        let rot = safe_rotation_arc(from, to, right);
        assert!(rot.is_finite());
        assert!((rot * from - to).length() < 1e-12);
        // Rotating around +X keeps +X invariant and maps -Z to +Z
        assert!((rot * right - right).length() < 1e-12);
        assert!((rot * DVec3::NEG_Z - DVec3::Z).length() < 1e-12);

        // Full controller update when teleported to the antipode (south pole while oriented for north)
        let radius = 64.0;
        let collider = SphereCollider::new(DVec3::ZERO, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere {
                center: DVec3::ZERO,
            },
            DVec3::new(0.0, -(radius + DEFAULT_AVATAR_RADIUS), 0.0),
            DQuat::IDENTITY, // current_up = +Y, target_up = -Y (dot = -1.0)
        );
        let initial_right = ctrl.orientation * DVec3::X;

        let (cam_pos, cam_rot) = ctrl.update(&collider, DVec2::ZERO, DVec2::ZERO, 1.0 / 60.0);
        assert!(cam_pos.is_finite());
        assert!(cam_rot.is_finite());
        assert!(ctrl.orientation.is_finite());

        let new_up = ctrl.orientation * DVec3::Y;
        let new_right = ctrl.orientation * DVec3::X;
        assert!((new_up - DVec3::NEG_Y).length() < 1e-12);
        assert!(
            (new_right - initial_right).length() < 1e-12,
            "180-degree flip should rotate around avatar right axis"
        );
    }

    #[test]
    fn camera_obstacle_retraction_min_clamp_and_damped_recovery() {
        let radius = 64.0;
        let sphere = SphereCollider::new(DVec3::ZERO, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere {
                center: DVec3::ZERO,
            },
            DVec3::new(0.0, radius + DEFAULT_AVATAR_RADIUS, 0.0),
            DQuat::IDENTITY,
        );
        ctrl.is_grounded = true;

        let dt = 1.0 / 60.0;

        // 1. Obstacle at 2.0m along the 5.0m boom -> immediate retraction to 2.0 - skin_margin
        let hit_collider = ObstacleCollider {
            inner: sphere,
            obstacle_hit: Some(2.0),
        };
        let (cam_pos, cam_rot) = ctrl.update(&hit_collider, DVec2::ZERO, DVec2::ZERO, dt);
        let expected_retracted = 2.0 - ctrl.camera_skin_margin;
        assert!(
            (ctrl.current_boom_distance - expected_retracted).abs() < 1e-9,
            "expected retracted boom {}, got {}",
            expected_retracted,
            ctrl.current_boom_distance
        );
        let eye_origin = ctrl.position + DVec3::Y * ctrl.eye_height;
        let actual_dist = (cam_pos - eye_origin).length();
        assert!((actual_dist - expected_retracted).abs() < 1e-9);
        assert!(cam_rot.is_finite());

        // 2. Obstacle very close to eye (0.1m) -> clamped to min_boom_distance (0.3m)
        let close_collider = ObstacleCollider {
            inner: sphere,
            obstacle_hit: Some(0.1),
        };
        ctrl.update(&close_collider, DVec2::ZERO, DVec2::ZERO, dt);
        assert!(
            (ctrl.current_boom_distance - DEFAULT_MIN_BOOM_DISTANCE).abs() < 1e-9,
            "boom should clamp to {}m minimum, got {}",
            DEFAULT_MIN_BOOM_DISTANCE,
            ctrl.current_boom_distance
        );

        // 3. Obstacle clears -> damped recovery (does not snap immediately to 5.0m)
        let clear_collider = ObstacleCollider {
            inner: sphere,
            obstacle_hit: None,
        };
        ctrl.update(&clear_collider, DVec2::ZERO, DVec2::ZERO, dt);
        assert!(
            ctrl.current_boom_distance > DEFAULT_MIN_BOOM_DISTANCE
                && ctrl.current_boom_distance < DEFAULT_BOOM_DISTANCE,
            "boom should recover smoothly instead of snapping: {}",
            ctrl.current_boom_distance
        );

        // After sufficient time, boom converges smoothly back to 5.0m
        for _ in 0..120 {
            ctrl.update(&clear_collider, DVec2::ZERO, DVec2::ZERO, dt);
        }
        assert!(
            (ctrl.current_boom_distance - DEFAULT_BOOM_DISTANCE).abs() < 1e-2,
            "boom should converge to {}m, got {}",
            DEFAULT_BOOM_DISTANCE,
            ctrl.current_boom_distance
        );
    }

    #[test]
    fn non_positive_dt_skips_physics_and_returns_last_camera_pose() {
        let radius = 64.0;
        let collider = SphereCollider::new(DVec3::ZERO, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere {
                center: DVec3::ZERO,
            },
            DVec3::new(0.0, radius + 2.0, 0.0),
            DQuat::IDENTITY,
        );

        let valid_pose = ctrl.update(
            &collider,
            DVec2::new(1.0, 0.0),
            DVec2::new(0.1, 0.05),
            1.0 / 60.0,
        );
        let saved_pos = ctrl.position;
        let saved_vel = ctrl.velocity;
        let saved_rot = ctrl.orientation;
        let saved_pitch = ctrl.cam_pitch;

        for bad_dt in [0.0, -0.016, f64::NAN, f64::INFINITY] {
            let pose = ctrl.update(
                &collider,
                DVec2::new(1.0, 1.0),
                DVec2::new(0.5, 0.5),
                bad_dt,
            );
            assert_eq!(pose, valid_pose);
            assert_eq!(ctrl.position, saved_pos);
            assert_eq!(ctrl.velocity, saved_vel);
            assert_eq!(ctrl.orientation, saved_rot);
            assert_eq!(ctrl.cam_pitch, saved_pitch);
        }
    }

    #[test]
    fn sphere_jump_becomes_airborne_and_lands_cleanly() {
        let radius = 64.0;
        let center = DVec3::ZERO;
        let collider = SphereCollider::new(center, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere { center },
            DVec3::new(0.0, radius + DEFAULT_AVATAR_RADIUS, 0.0),
            DQuat::IDENTITY,
        );
        ctrl.is_grounded = true;

        // Apply upward jump impulse along local up
        ctrl.velocity = DVec3::Y * 5.0;
        let dt = 1.0 / 60.0;
        ctrl.update(&collider, DVec2::ZERO, DVec2::ZERO, dt);
        assert!(!ctrl.is_grounded, "avatar should leave ground when jumping");

        let mut peak_altitude = 0.0_f64;
        for _ in 0..120 {
            ctrl.update(&collider, DVec2::ZERO, DVec2::ZERO, dt);
            peak_altitude = peak_altitude.max((ctrl.position - center).length() - radius);
        }

        assert!(
            peak_altitude > DEFAULT_AVATAR_RADIUS + 1.0,
            "jump should rise above surface, peak = {}",
            peak_altitude
        );
        assert!(ctrl.is_grounded, "avatar should land back on sphere");
    }

    #[test]
    fn ring_walking_stays_grounded_and_clamps_pitch() {
        let radius = 40.0;
        let center = DVec3::ZERO;
        let collider = RingCollider::new(center, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Ring { center },
            DVec3::new(radius - DEFAULT_AVATAR_RADIUS, 0.0, 0.0),
            DQuat::from_rotation_z(std::f64::consts::FRAC_PI_2),
        );
        ctrl.is_grounded = true;

        let dt = 1.0 / 60.0;
        for _ in 0..300 {
            let (cam_pos, cam_rot) =
                ctrl.update(&collider, DVec2::new(0.0, 1.0), DVec2::new(0.0, -0.5), dt);
            assert!(cam_pos.is_finite());
            assert!(cam_rot.is_finite());
            assert!(ctrl.is_grounded);
            assert!((MIN_CAM_PITCH..=MAX_CAM_PITCH).contains(&ctrl.cam_pitch));

            let radial_dist = DVec2::new(ctrl.position.x, ctrl.position.z).length();
            assert!((radial_dist - (radius - ctrl.avatar_radius)).abs() < 1e-6);
        }
        assert!((ctrl.cam_pitch - MAX_CAM_PITCH).abs() < 1e-12);

        // Clamp in the negative direction as well
        ctrl.update(&collider, DVec2::ZERO, DVec2::new(0.0, 10.0), dt);
        assert!((ctrl.cam_pitch - MIN_CAM_PITCH).abs() < 1e-12);
    }
}

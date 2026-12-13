use glam::{Quat, Vec2, Vec3};

/// Distance threshold (meters) below which local up-vector normalization is skipped
/// and the avatar's previous `current_up` is retained to avoid center/axis singularities.
pub const SINGULARITY_EPSILON: f32 = 1e-4;

/// Dot-product threshold below which two unit vectors are treated as antipodal (180 degrees).
pub const ANTIPODAL_DOT_THRESHOLD: f32 = -0.999;

/// Default avatar movement speed in meters per second (design doc Section 4.2).
pub const DEFAULT_MOVE_SPEED: f32 = 8.0;

/// Default gravitational acceleration in meters per second squared (design doc Section 4.2).
pub const DEFAULT_GRAVITY: f32 = 9.81;

/// Default radial jump impulse speed in meters per second.
pub const DEFAULT_JUMP_SPEED: f32 = 7.5;

/// Default camera eye height above avatar position in meters (design doc Section 4.2).
pub const DEFAULT_EYE_HEIGHT: f32 = 1.6;

/// Default unobstructed third-person camera boom distance in meters (design doc Section 4.2).
pub const DEFAULT_BOOM_DISTANCE: f32 = 5.0;

/// Minimum pitch angle in radians (design doc Section 4.2).
pub const MIN_CAM_PITCH: f32 = -1.4;

/// Maximum pitch angle in radians (design doc Section 4.2).
pub const MAX_CAM_PITCH: f32 = 1.4;

/// Default avatar collision radius in meters.
pub const DEFAULT_AVATAR_RADIUS: f32 = 0.5;

/// Default spherecast probe radius for camera occlusion in meters.
pub const DEFAULT_CAMERA_PROBE_RADIUS: f32 = 0.2;

/// Default skin margin pulled back from a camera obstacle hit in meters.
pub const DEFAULT_CAMERA_SKIN_MARGIN: f32 = 0.05;

/// Minimum allowed camera boom distance in meters so the camera never enters the avatar.
pub const DEFAULT_MIN_BOOM_DISTANCE: f32 = 0.3;

/// Default exponential damping rate (1/s) for camera boom recovery when obstacles clear.
pub const DEFAULT_BOOM_RECOVERY_RATE: f32 = 8.0;

/// Small altitude tolerance (meters) used to keep a grounded avatar adhered to curved
/// surfaces during tangent-plane stepping without sticking to cliffs or jumps.
const GROUND_STICK_EPSILON: f32 = 0.02;

/// Small radial velocity tolerance (m/s) so IEEE-754 tangent-projection noise (~1e-6)
/// does not falsely trigger airborne/jump transitions while grounded.
const RADIAL_VELOCITY_EPSILON: f32 = 1e-4;

/// Curved manifold topology used to derive local gravity and surface up vectors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ManifoldKind {
    /// Spherical planetoid where local `up` points radially outward from `center`.
    Sphere { center: Vec3 },
    /// Halo-style ring world centered on the Y-axis passing through `center`,
    /// where local `up` points radially inward on the XZ plane.
    Ring { center: Vec3 },
}

/// Collision and surface-query interface bridging analytical manifolds and physics backends
/// such as Rapier or Jolt.
pub trait WorldCollider {
    /// Returns the signed world-space height of the ground surface along `up`, defined as
    /// `surface_point.dot(up)`, at the given `position`.
    ///
    /// Returning `None` indicates no supporting surface exists under `position`.
    fn surface_height(&self, position: Vec3, up: Vec3) -> Option<f32>;

    /// Sweeps a sphere of `radius` from `origin` along unit `direction` up to `max_distance`.
    ///
    /// Returns `Some(distance)` in `[0.0, max_distance]` for the closest obstacle hit, or `None`
    /// if the sweep is unobstructed.
    fn spherecast(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        radius: f32,
    ) -> Option<f32>;
}

/// Analytical collider for a solid spherical planetoid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SphereCollider {
    pub center: Vec3,
    pub radius: f32,
}

impl SphereCollider {
    pub fn new(center: Vec3, radius: f32) -> Self {
        Self { center, radius }
    }
}

impl WorldCollider for SphereCollider {
    fn surface_height(&self, _position: Vec3, up: Vec3) -> Option<f32> {
        let up = up.try_normalize()?;
        Some(self.center.dot(up) + self.radius)
    }

    fn spherecast(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        radius: f32,
    ) -> Option<f32> {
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
    pub center: Vec3,
    pub radius: f32,
}

impl RingCollider {
    pub fn new(center: Vec3, radius: f32) -> Self {
        Self { center, radius }
    }
}

impl WorldCollider for RingCollider {
    fn surface_height(&self, _position: Vec3, up: Vec3) -> Option<f32> {
        let up = up.try_normalize()?;
        // For a ring, `up` points inward from the wall toward the axis, so the inner surface
        // lies at `center - up * radius`, whose projection onto `up` is `center.dot(up) - radius`.
        Some(self.center.dot(up) - self.radius)
    }

    fn spherecast(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        radius: f32,
    ) -> Option<f32> {
        if max_distance <= 0.0 || !max_distance.is_finite() {
            return None;
        }
        let dir = direction.try_normalize()?;
        let effective_radius = (self.radius - radius.max(0.0)).max(0.0);
        let oc_xz = Vec2::new(origin.x - self.center.x, origin.z - self.center.z);
        let d_xz = Vec2::new(dir.x, dir.z);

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
pub fn safe_rotation_arc(from: Vec3, to: Vec3, fallback_axis: Vec3) -> Quat {
    let Some(from_n) = from.try_normalize() else {
        return Quat::IDENTITY;
    };
    let Some(to_n) = to.try_normalize() else {
        return Quat::IDENTITY;
    };

    let dot = from_n.dot(to_n);
    if dot > 0.999_999 {
        return Quat::IDENTITY;
    }
    if dot < ANTIPODAL_DOT_THRESHOLD {
        let ortho = fallback_axis - from_n * fallback_axis.dot(from_n);
        let axis = ortho
            .try_normalize()
            .unwrap_or_else(|| from_n.any_orthogonal_vector().normalize());
        return Quat::from_axis_angle(axis, std::f32::consts::PI);
    }

    Quat::from_rotation_arc(from_n, to_n).normalize()
}

/// Computes the local surface up vector for `manifold` at `position`, retaining `current_up`
/// whenever the distance to the sphere center or ring axis falls below `SINGULARITY_EPSILON`.
fn compute_target_up(manifold: ManifoldKind, position: Vec3, current_up: Vec3) -> Vec3 {
    let fallback_up = current_up.try_normalize().unwrap_or(Vec3::Y);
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
            let radial_xz = Vec3::new(position.x - center.x, 0.0, position.z - center.z);
            if radial_xz.length_squared() < eps_sq {
                fallback_up
            } else {
                (-radial_xz).normalize()
            }
        }
    }
}

/// Per-tick inputs for [`SphericalController::compute_step_velocity`].
#[derive(Debug, Clone, Copy)]
pub struct StepInput {
    pub planet_center: Vec3,
    pub current_pos: Vec3,
    pub current_vel: Vec3,
    pub move_input: Vec2,
    pub look_delta: Vec2,
    pub jump_pressed: bool,
    pub is_grounded: bool,
    pub dt: f32,
}

/// Hardened curved-manifold character and third-person camera controller.
#[derive(Debug, Clone)]
pub struct SphericalController {
    pub manifold: ManifoldKind,
    pub position: Vec3,
    pub velocity: Vec3,
    /// Parallel-transported character orientation frame.
    pub orientation: Quat,
    /// Camera pitch angle in radians, clamped to `[-1.4, 1.4]`.
    pub cam_pitch: f32,
    /// Whether the avatar is currently supported by the ground surface.
    pub is_grounded: bool,
    /// Tangent-plane movement speed in meters per second.
    pub move_speed: f32,
    /// Local gravitational acceleration in meters per second squared.
    pub gravity: f32,
    /// Radial jump impulse speed in meters per second.
    pub jump_speed: f32,
    /// Avatar collision radius above the ground surface in meters.
    pub avatar_radius: f32,
    /// Eye height above `position` along local `up` in meters.
    pub eye_height: f32,
    /// Desired unobstructed camera boom distance in meters.
    pub boom_distance: f32,
    /// Radius of the camera collision spherecast probe in meters.
    pub camera_probe_radius: f32,
    /// Pull-back skin margin from camera obstacle hits in meters.
    pub camera_skin_margin: f32,
    /// Minimum retracted camera distance in meters.
    pub min_boom_distance: f32,
    /// Exponential damping rate (1/s) for smooth boom recovery after an obstacle clears.
    pub boom_recovery_rate: f32,
    /// Current effective camera boom distance after retraction and recovery damping.
    pub current_boom_distance: f32,
    /// Last valid `(cam_pos, cam_rot)` returned by `update` (or computed at construction).
    last_camera_pose: (Vec3, Quat),
}

impl SphericalController {
    /// Creates a new `SphericalController` on `manifold` with design-doc default parameters.
    pub fn new(manifold: ManifoldKind, position: Vec3, orientation: Quat) -> Self {
        let orientation = if orientation.length_squared() > 1e-8 && orientation.is_finite() {
            orientation.normalize()
        } else {
            Quat::IDENTITY
        };
        let current_up = (orientation * Vec3::Y).try_normalize().unwrap_or(Vec3::Y);
        let initial_up = compute_target_up(manifold, position, current_up);
        let eye_height = DEFAULT_EYE_HEIGHT;
        let boom_distance = DEFAULT_BOOM_DISTANCE;
        let cam_rot = orientation;
        let cam_pos = position + initial_up * eye_height + (cam_rot * Vec3::Z) * boom_distance;

        Self {
            manifold,
            position,
            velocity: Vec3::ZERO,
            orientation,
            cam_pitch: 0.0,
            is_grounded: false,
            move_speed: DEFAULT_MOVE_SPEED,
            gravity: DEFAULT_GRAVITY,
            jump_speed: DEFAULT_JUMP_SPEED,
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
    pub fn last_camera_pose(&self) -> (Vec3, Quat) {
        self.last_camera_pose
    }

    /// Advances avatar orientation, movement, grounding, and third-person camera pose by `dt`.
    ///
    /// - `move_input`: `x` = strafe (`-1..1`), `y` = forward (`-1..1`).
    /// - `look_delta`: `x` = yaw delta (rad), `y` = pitch delta (rad).
    /// - If `dt <= 0.0` or non-finite, skips physics integration and returns the last valid
    ///   camera pose unchanged.
    pub fn update(
        &mut self,
        collider: &dyn WorldCollider,
        move_input: Vec2,
        look_delta: Vec2,
        dt: f32,
    ) -> (Vec3, Quat) {
        if dt <= 0.0 || !dt.is_finite() {
            return self.last_camera_pose;
        }

        // 1. Compute guarded local up vector
        let current_up = (self.orientation * Vec3::Y)
            .try_normalize()
            .unwrap_or(Vec3::Y);
        let current_right = (self.orientation * Vec3::X)
            .try_normalize()
            .unwrap_or(Vec3::X);
        let target_up = compute_target_up(self.manifold, self.position, current_up);

        // 2. Parallel transport with antipodal guard
        let align_rot = safe_rotation_arc(current_up, target_up, current_right);
        let base_rot = (align_rot * self.orientation).normalize();

        // 3. Apply yaw around the new local up axis
        let yaw_rot = Quat::from_axis_angle(target_up, -look_delta.x);
        self.orientation = (yaw_rot * base_rot).normalize();

        // 4. Tangent-plane movement and conditional gravity
        let forward = self.orientation * Vec3::NEG_Z;
        let right = self.orientation * Vec3::X;

        let wish_dir = (right * move_input.x + forward * move_input.y).normalize_or_zero();
        let radial_speed = self.velocity.dot(target_up);
        let radial_vel = target_up * radial_speed;

        let apply_gravity = !self.is_grounded || radial_speed < -RADIAL_VELOCITY_EPSILON;
        let gravity_step = if apply_gravity {
            -target_up * self.gravity * dt
        } else {
            Vec3::ZERO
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
            (self.orientation * Quat::from_axis_angle(Vec3::X, self.cam_pitch)).normalize();

        let eye_origin = self.position + post_up * self.eye_height;
        let boom_dir = (cam_rot * Vec3::Z).normalize();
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

    /// Creates a `SphericalController` tuned for the playable spherical planetoid vertical slice.
    pub fn new_for_sphere(start_pos: Vec3, planet_center: Vec3) -> Self {
        let up = compute_target_up(
            ManifoldKind::Sphere {
                center: planet_center,
            },
            start_pos,
            Vec3::Y,
        );
        let orientation = safe_rotation_arc(Vec3::Y, up, Vec3::X);
        let mut ctrl = Self::new(
            ManifoldKind::Sphere {
                center: planet_center,
            },
            start_pos,
            orientation,
        );
        ctrl.cam_pitch = -0.25;
        ctrl.gravity = 16.0;
        ctrl.move_speed = 8.5;
        ctrl.jump_speed = DEFAULT_JUMP_SPEED;
        ctrl.eye_height = 1.5;
        ctrl.boom_distance = 6.0;
        ctrl.current_boom_distance = 6.0;
        ctrl
    }

    /// Computes local up vector from planet center to `position`.
    #[inline]
    pub fn local_up(&self, planet_center: Vec3) -> Vec3 {
        let current_up = (self.orientation * Vec3::Y)
            .try_normalize()
            .unwrap_or(Vec3::Y);
        compute_target_up(
            ManifoldKind::Sphere {
                center: planet_center,
            },
            self.position,
            current_up,
        )
    }

    /// Aligns character orientation to the new local surface normal using
    /// antipodal-safe parallel transport and applies yaw around `target_up`.
    pub fn align_and_yaw(&mut self, planet_center: Vec3, yaw_delta: f32) -> Vec3 {
        let current_up = (self.orientation * Vec3::Y)
            .try_normalize()
            .unwrap_or(Vec3::Y);
        let current_right = (self.orientation * Vec3::X)
            .try_normalize()
            .unwrap_or(Vec3::X);
        let target_up = self.local_up(planet_center);
        let align_rot = safe_rotation_arc(current_up, target_up, current_right);
        let base_rot = (align_rot * self.orientation).normalize();

        let yaw_rot = Quat::from_axis_angle(target_up, -yaw_delta);
        self.orientation = (yaw_rot * base_rot).normalize();
        target_up
    }

    /// Computes the next velocity vector in tangent space while preserving
    /// radial velocity and applying local gravity (and optional jump impulse).
    ///
    /// Used directly by the Bevy + Rapier physics integration system so Rapier
    /// resolves trimesh collisions while global gravity remains `Vec3::ZERO`.
    pub fn compute_step_velocity(&mut self, input: StepInput) -> (Vec3, Vec3, Quat) {
        self.position = input.current_pos;
        self.velocity = input.current_vel;
        self.is_grounded = input.is_grounded;

        let target_up = self.align_and_yaw(input.planet_center, input.look_delta.x);

        let forward = self.orientation * Vec3::NEG_Z;
        let right = self.orientation * Vec3::X;
        let wish_dir =
            (right * input.move_input.x + forward * input.move_input.y).normalize_or_zero();

        let mut radial_speed = self.velocity.dot(target_up);
        if input.is_grounded && input.jump_pressed {
            radial_speed = self.jump_speed;
        } else {
            radial_speed -= self.gravity * input.dt;
            // Clamp terminal radial fall speed to avoid tunneling on low frame rates.
            radial_speed = radial_speed.max(-25.0);
        }

        let new_velocity = (wish_dir * self.move_speed) + (target_up * radial_speed);
        self.velocity = new_velocity;

        let (cam_pos, cam_rot) = self.compute_camera(target_up, input.look_delta.y);
        (new_velocity, cam_pos, cam_rot)
    }

    /// Standalone kinematic step (integrates position directly), useful for
    /// deterministic unit testing of pole-to-pole traversal.
    pub fn step_kinematic(
        &mut self,
        planet_center: Vec3,
        surface_radius: f32,
        move_input: Vec2,
        look_delta: Vec2,
        dt: f32,
    ) -> (Vec3, Quat) {
        let (vel, _, _) = self.compute_step_velocity(StepInput {
            planet_center,
            current_pos: self.position,
            current_vel: self.velocity,
            move_input,
            look_delta,
            jump_pressed: false,
            is_grounded: false,
            dt,
        });
        self.position += vel * dt;

        // Clamp to sphere surface radius for standalone kinematic test.
        let offset = self.position - planet_center;
        let dist = offset.length();
        if dist < surface_radius {
            let up = offset.normalize_or(Vec3::Y);
            self.position = planet_center + up * surface_radius;
            let radial = self.velocity.dot(up);
            if radial < 0.0 {
                self.velocity -= up * radial;
            }
        }

        let target_up = self.local_up(planet_center);
        self.compute_camera(target_up, 0.0)
    }

    /// Computes gimbal-free third-person orbit camera position and orientation.
    pub fn compute_camera(&mut self, target_up: Vec3, pitch_delta: f32) -> (Vec3, Quat) {
        self.cam_pitch = (self.cam_pitch - pitch_delta).clamp(MIN_CAM_PITCH, MAX_CAM_PITCH);
        let cam_rot =
            (self.orientation * Quat::from_axis_angle(Vec3::X, self.cam_pitch)).normalize();
        let cam_pos = self.position
            + (target_up * self.eye_height)
            + (cam_rot * Vec3::Z) * self.boom_distance;
        self.last_camera_pose = (cam_pos, cam_rot);
        (cam_pos, cam_rot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test collider that delegates surface height to an inner collider and injects a
    /// programmable camera obstacle hit distance for spherecast testing.
    struct ObstacleCollider<C: WorldCollider> {
        inner: C,
        obstacle_hit: Option<f32>,
    }

    impl<C: WorldCollider> WorldCollider for ObstacleCollider<C> {
        fn surface_height(&self, position: Vec3, up: Vec3) -> Option<f32> {
            self.inner.surface_height(position, up)
        }

        fn spherecast(
            &self,
            origin: Vec3,
            direction: Vec3,
            max_distance: f32,
            radius: f32,
        ) -> Option<f32> {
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
        let center = Vec3::ZERO;
        let collider = SphereCollider::new(center, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere { center },
            Vec3::new(0.0, radius + 3.0, 0.0),
            Quat::IDENTITY,
        );

        assert!(!ctrl.is_grounded);

        // Simulate falling onto the sphere surface
        let dt = 1.0 / 60.0;
        for _ in 0..120 {
            ctrl.update(&collider, Vec2::ZERO, Vec2::ZERO, dt);
        }

        assert!(ctrl.is_grounded, "avatar should be grounded after falling");
        let dist = (ctrl.position - center).length();
        assert!(
            (dist - (radius + ctrl.avatar_radius)).abs() < 1e-3,
            "expected altitude {}, got {}",
            radius + ctrl.avatar_radius,
            dist
        );

        let up = (ctrl.position - center).normalize();
        let radial_vel = ctrl.velocity.dot(up);
        assert!(
            radial_vel.abs() < 1e-5,
            "inward radial velocity should be zeroed on contact, got {}",
            radial_vel
        );

        // Stepping while grounded should not accumulate downward velocity
        for _ in 0..30 {
            ctrl.update(&collider, Vec2::ZERO, Vec2::ZERO, dt);
        }
        assert!(ctrl.is_grounded);
        assert!(ctrl.velocity.dot(up).abs() < 1e-5);
    }

    #[test]
    fn sphere_walking_over_pole_stays_grounded_and_flip_free() {
        let radius = 20.0;
        let center = Vec3::ZERO;
        let collider = SphereCollider::new(center, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere { center },
            Vec3::new(0.0, radius + DEFAULT_AVATAR_RADIUS, 0.0),
            Quat::IDENTITY,
        );
        ctrl.is_grounded = true;

        let dt = 1.0 / 60.0;
        let mut prev_forward = ctrl.orientation * Vec3::NEG_Z;

        // Walk forward over the north pole and well past it (~120m > half circumference)
        for _ in 0..900 {
            let (cam_pos, cam_rot) = ctrl.update(&collider, Vec2::new(0.0, 1.0), Vec2::ZERO, dt);
            assert!(cam_pos.is_finite());
            assert!(cam_rot.is_finite());
            assert!(ctrl.is_grounded);

            let dist = (ctrl.position - center).length();
            assert!((dist - (radius + ctrl.avatar_radius)).abs() < 1e-3);

            let forward = ctrl.orientation * Vec3::NEG_Z;
            assert!(
                prev_forward.dot(forward) > 0.99,
                "orientation flipped abruptly: dot = {}",
                prev_forward.dot(forward)
            );
            prev_forward = forward;
        }
    }

    #[test]
    fn ring_grounding_clamps_to_inner_surface() {
        let radius = 64.0;
        let center = Vec3::ZERO;
        let collider = RingCollider::new(center, radius);
        // Start slightly inside the ring (above the inner floor)
        let mut ctrl = SphericalController::new(
            ManifoldKind::Ring { center },
            Vec3::new(radius - 3.0, 0.0, 0.0),
            Quat::IDENTITY,
        );

        let dt = 1.0 / 60.0;
        for _ in 0..120 {
            ctrl.update(&collider, Vec2::ZERO, Vec2::ZERO, dt);
        }

        assert!(ctrl.is_grounded, "avatar should land on inner ring wall");
        let radial_dist = Vec2::new(ctrl.position.x, ctrl.position.z).length();
        let expected_dist = radius - ctrl.avatar_radius;
        assert!(
            (radial_dist - expected_dist).abs() < 1e-3,
            "expected ring radius {}, got {}",
            expected_dist,
            radial_dist
        );

        let up = compute_target_up(ManifoldKind::Ring { center }, ctrl.position, Vec3::NEG_X);
        assert!(ctrl.velocity.dot(up).abs() < 1e-5);
    }

    #[test]
    fn sphere_center_singularity_retains_current_up() {
        let center = Vec3::new(10.0, -5.0, 2.0);
        let collider = SphereCollider::new(center, 64.0);
        let initial_rot = Quat::from_axis_angle(Vec3::Z, 0.7).normalize();
        let expected_up = (initial_rot * Vec3::Y).normalize();

        // Position strictly within SINGULARITY_EPSILON (1e-4m) of planet center
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere { center },
            center + Vec3::new(1e-6, 0.0, 0.0),
            initial_rot,
        );

        let computed_up = compute_target_up(ctrl.manifold, ctrl.position, expected_up);
        assert!(
            (computed_up - expected_up).length() < 1e-6,
            "expected current_up {:?}, got {:?}",
            expected_up,
            computed_up
        );

        let (cam_pos, cam_rot) = ctrl.update(&collider, Vec2::ZERO, Vec2::ZERO, 1.0 / 60.0);
        assert!(cam_pos.is_finite());
        assert!(cam_rot.is_finite());
        assert!(ctrl.orientation.is_finite());
    }

    #[test]
    fn ring_axis_singularity_retains_current_up() {
        let center = Vec3::new(3.0, 0.0, -4.0);
        let collider = RingCollider::new(center, 64.0);
        let initial_rot = Quat::from_axis_angle(Vec3::X, 0.5).normalize();
        let expected_up = (initial_rot * Vec3::Y).normalize();

        // Position on the ring axis (XZ distance < 1e-4m), arbitrary Y offset
        let mut ctrl = SphericalController::new(
            ManifoldKind::Ring { center },
            Vec3::new(center.x + 1e-6, 12.0, center.z - 1e-6),
            initial_rot,
        );

        let computed_up = compute_target_up(ctrl.manifold, ctrl.position, expected_up);
        assert!(
            (computed_up - expected_up).length() < 1e-6,
            "expected current_up {:?}, got {:?}",
            expected_up,
            computed_up
        );

        let (cam_pos, cam_rot) = ctrl.update(&collider, Vec2::ZERO, Vec2::ZERO, 1.0 / 60.0);
        assert!(cam_pos.is_finite());
        assert!(cam_rot.is_finite());
        assert!(ctrl.orientation.is_finite());
    }

    #[test]
    fn antipodal_180_degree_flip_rotates_around_right_axis() {
        let from = Vec3::Y;
        let to = Vec3::NEG_Y;
        let right = Vec3::X;

        let rot = safe_rotation_arc(from, to, right);
        assert!(rot.is_finite());
        assert!((rot * from - to).length() < 1e-5);
        // Rotating around +X keeps +X invariant and maps -Z to +Z
        assert!((rot * right - right).length() < 1e-5);
        assert!((rot * Vec3::NEG_Z - Vec3::Z).length() < 1e-5);

        // Full controller update when teleported to the antipode (south pole while oriented for north)
        let radius = 64.0;
        let collider = SphereCollider::new(Vec3::ZERO, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere { center: Vec3::ZERO },
            Vec3::new(0.0, -(radius + DEFAULT_AVATAR_RADIUS), 0.0),
            Quat::IDENTITY, // current_up = +Y, target_up = -Y (dot = -1.0)
        );
        let initial_right = ctrl.orientation * Vec3::X;

        let (cam_pos, cam_rot) = ctrl.update(&collider, Vec2::ZERO, Vec2::ZERO, 1.0 / 60.0);
        assert!(cam_pos.is_finite());
        assert!(cam_rot.is_finite());
        assert!(ctrl.orientation.is_finite());

        let new_up = ctrl.orientation * Vec3::Y;
        let new_right = ctrl.orientation * Vec3::X;
        assert!((new_up - Vec3::NEG_Y).length() < 1e-4);
        assert!(
            (new_right - initial_right).length() < 1e-4,
            "180-degree flip should rotate around avatar right axis"
        );
    }

    #[test]
    fn camera_obstacle_retraction_min_clamp_and_damped_recovery() {
        let radius = 64.0;
        let sphere = SphereCollider::new(Vec3::ZERO, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere { center: Vec3::ZERO },
            Vec3::new(0.0, radius + DEFAULT_AVATAR_RADIUS, 0.0),
            Quat::IDENTITY,
        );
        ctrl.is_grounded = true;

        let dt = 1.0 / 60.0;

        // 1. Obstacle at 2.0m along the 5.0m boom -> immediate retraction to 2.0 - skin_margin
        let hit_collider = ObstacleCollider {
            inner: sphere,
            obstacle_hit: Some(2.0),
        };
        let (cam_pos, cam_rot) = ctrl.update(&hit_collider, Vec2::ZERO, Vec2::ZERO, dt);
        let expected_retracted = 2.0 - ctrl.camera_skin_margin;
        assert!(
            (ctrl.current_boom_distance - expected_retracted).abs() < 1e-4,
            "expected retracted boom {}, got {}",
            expected_retracted,
            ctrl.current_boom_distance
        );
        let eye_origin = ctrl.position + Vec3::Y * ctrl.eye_height;
        let actual_dist = (cam_pos - eye_origin).length();
        assert!((actual_dist - expected_retracted).abs() < 1e-4);
        assert!(cam_rot.is_finite());

        // 2. Obstacle very close to eye (0.1m) -> clamped to min_boom_distance (0.3m)
        let close_collider = ObstacleCollider {
            inner: sphere,
            obstacle_hit: Some(0.1),
        };
        ctrl.update(&close_collider, Vec2::ZERO, Vec2::ZERO, dt);
        assert!(
            (ctrl.current_boom_distance - DEFAULT_MIN_BOOM_DISTANCE).abs() < 1e-5,
            "boom should clamp to {}m minimum, got {}",
            DEFAULT_MIN_BOOM_DISTANCE,
            ctrl.current_boom_distance
        );

        // 3. Obstacle clears -> damped recovery (does not snap immediately to 5.0m)
        let clear_collider = ObstacleCollider {
            inner: sphere,
            obstacle_hit: None,
        };
        ctrl.update(&clear_collider, Vec2::ZERO, Vec2::ZERO, dt);
        assert!(
            ctrl.current_boom_distance > DEFAULT_MIN_BOOM_DISTANCE
                && ctrl.current_boom_distance < DEFAULT_BOOM_DISTANCE,
            "boom should recover smoothly instead of snapping: {}",
            ctrl.current_boom_distance
        );

        // After sufficient time, boom converges smoothly back to 5.0m
        for _ in 0..120 {
            ctrl.update(&clear_collider, Vec2::ZERO, Vec2::ZERO, dt);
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
        let collider = SphereCollider::new(Vec3::ZERO, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere { center: Vec3::ZERO },
            Vec3::new(0.0, radius + 2.0, 0.0),
            Quat::IDENTITY,
        );

        let valid_pose = ctrl.update(
            &collider,
            Vec2::new(1.0, 0.0),
            Vec2::new(0.1, 0.05),
            1.0 / 60.0,
        );
        let saved_pos = ctrl.position;
        let saved_vel = ctrl.velocity;
        let saved_rot = ctrl.orientation;
        let saved_pitch = ctrl.cam_pitch;

        for bad_dt in [0.0, -0.016, f32::NAN, f32::INFINITY] {
            let pose = ctrl.update(&collider, Vec2::new(1.0, 1.0), Vec2::new(0.5, 0.5), bad_dt);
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
        let center = Vec3::ZERO;
        let collider = SphereCollider::new(center, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere { center },
            Vec3::new(0.0, radius + DEFAULT_AVATAR_RADIUS, 0.0),
            Quat::IDENTITY,
        );
        ctrl.is_grounded = true;

        // Apply upward jump impulse along local up
        ctrl.velocity = Vec3::Y * 5.0;
        let dt = 1.0 / 60.0;
        ctrl.update(&collider, Vec2::ZERO, Vec2::ZERO, dt);
        assert!(!ctrl.is_grounded, "avatar should leave ground when jumping");

        let mut peak_altitude = 0.0_f32;
        for _ in 0..120 {
            ctrl.update(&collider, Vec2::ZERO, Vec2::ZERO, dt);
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
        let center = Vec3::ZERO;
        let collider = RingCollider::new(center, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Ring { center },
            Vec3::new(radius - DEFAULT_AVATAR_RADIUS, 0.0, 0.0),
            Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
        );
        ctrl.is_grounded = true;

        let dt = 1.0 / 60.0;
        for _ in 0..300 {
            let (cam_pos, cam_rot) =
                ctrl.update(&collider, Vec2::new(0.0, 1.0), Vec2::new(0.0, -0.5), dt);
            assert!(cam_pos.is_finite());
            assert!(cam_rot.is_finite());
            assert!(ctrl.is_grounded);
            assert!((MIN_CAM_PITCH..=MAX_CAM_PITCH).contains(&ctrl.cam_pitch));

            let radial_dist = Vec2::new(ctrl.position.x, ctrl.position.z).length();
            assert!((radial_dist - (radius - ctrl.avatar_radius)).abs() < 1e-3);
        }
        assert!((ctrl.cam_pitch - MAX_CAM_PITCH).abs() < 1e-6);

        // Clamp in the negative direction as well
        ctrl.update(&collider, Vec2::ZERO, Vec2::new(0.0, 10.0), dt);
        assert!((ctrl.cam_pitch - MIN_CAM_PITCH).abs() < 1e-6);
    }

    #[test]
    fn full_360_loop_across_both_poles_has_no_gimbal_lock_or_flip() {
        let radius = 32.0_f32;
        let center = Vec3::ZERO;
        // Start on the equator at +Z and walk straight forward (-Z -> over North Pole -> -Z -> South Pole -> +Z).
        let mut ctrl = SphericalController::new_for_sphere(Vec3::new(0.0, 0.0, radius), center);

        let dt = 1.0 / 60.0;
        let circumference = 2.0 * std::f32::consts::PI * radius;
        let total_steps = ((circumference / ctrl.move_speed) / dt).ceil() as usize + 60;

        let mut max_y = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut prev_cam_rot = ctrl.compute_camera(ctrl.local_up(center), 0.0).1;
        let mut prev_forward = ctrl.orientation * Vec3::NEG_Z;

        for _ in 0..total_steps {
            let (cam_pos, cam_rot) =
                ctrl.step_kinematic(center, radius, Vec2::new(0.0, 1.0), Vec2::ZERO, dt);

            assert!(cam_pos.is_finite(), "camera position must stay finite");
            assert!(cam_rot.is_finite(), "camera rotation must stay finite");

            // Track pole crossings.
            max_y = max_y.max(ctrl.position.y);
            min_y = min_y.min(ctrl.position.y);

            // Check orientation continuity: no sudden 180-degree camera flip or forward reversal.
            let forward = ctrl.orientation * Vec3::NEG_Z;
            let forward_dot = forward.dot(prev_forward);
            assert!(
                forward_dot > 0.99,
                "forward vector flipped discontinuously: dot={forward_dot}"
            );

            let cam_dot = cam_rot.dot(prev_cam_rot).abs();
            assert!(
                cam_dot > 0.99,
                "camera orientation flipped discontinuously: dot={cam_dot}"
            );

            // Verify character up stays aligned with radial surface normal.
            let local_up = ctrl.local_up(center);
            let char_up = ctrl.orientation * Vec3::Y;
            assert!(
                char_up.dot(local_up) > 0.99,
                "character up drifted from surface normal: dot={}",
                char_up.dot(local_up)
            );

            prev_forward = forward;
            prev_cam_rot = cam_rot;
        }

        // Confirm we genuinely traversed both the North Pole (+radius) and South Pole (-radius).
        assert!(
            max_y > radius * 0.99,
            "did not cross North Pole: max_y={max_y}"
        );
        assert!(
            min_y < -radius * 0.99,
            "did not cross South Pole: min_y={min_y}"
        );
    }

    #[test]
    fn camera_pitch_is_clamped_within_safe_bounds() {
        let mut ctrl = SphericalController::new_for_sphere(Vec3::new(0.0, 32.0, 0.0), Vec3::ZERO);
        let up = ctrl.local_up(Vec3::ZERO);
        ctrl.compute_camera(up, -100.0);
        assert!((ctrl.cam_pitch - MAX_CAM_PITCH).abs() < 1e-5);
        ctrl.compute_camera(up, 100.0);
        assert!((ctrl.cam_pitch - MIN_CAM_PITCH).abs() < 1e-5);
    }
}

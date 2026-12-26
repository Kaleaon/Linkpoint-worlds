use glam::{Quat, Vec2, Vec3};

/// Distance threshold (meters) below which local up-vector normalization is skipped
/// and the avatar's previous `current_up` is retained to avoid center/axis singularities.
pub const SINGULARITY_EPSILON: f32 = 1e-4;

/// Dot-product threshold below which two unit vectors are treated as antipodal (180 degrees).
pub const ANTIPODAL_DOT_THRESHOLD: f32 = -0.999;

/// Default avatar movement speed in meters per second (design doc Section 4.2).
pub const DEFAULT_MOVE_SPEED: f32 = 8.0;

/// Default avatar flight speed in meters per second (matching `worlds_core::terrain::FLY_SPEED`).
pub const DEFAULT_FLY_SPEED: f32 = 14.0;

/// Default ground sprint speed multiplier applied above walk speed while grounded.
pub const DEFAULT_SPRINT_MULTIPLIER: f32 = 1.6;

/// Default radial climb/descent speed while flying in meters per second (`FLY_SPEED * 0.6`).
pub const DEFAULT_FLY_VERTICAL_SPEED: f32 = 8.4;

/// Default maximum flight altitude above planet radius (meters) to preserve float precision.
pub const DEFAULT_MAX_FLIGHT_ALTITUDE: f32 = 256.0;

/// Default gravitational acceleration in meters per second squared (design doc Section 4.2).
pub const DEFAULT_GRAVITY: f32 = 9.81;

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

/// Default upward jump impulse speed along local `up` in meters per second.
pub const DEFAULT_JUMP_SPEED: f32 = 5.0;

/// Default maximum upward step height (meters) a grounded avatar can climb in one step.
pub const DEFAULT_MAX_STEP_HEIGHT: f32 = 0.5;

/// Maximum per-frame `dt` ceiling (seconds) to keep frame hitches bounded.
pub const MAX_FRAME_DT: f32 = 0.1;

/// Maximum physics substep duration (seconds) so curved traversal stays grounded on hitches.
pub const MAX_SUBSTEP_DT: f32 = 1.0 / 60.0;

/// Small altitude tolerance (meters) used to keep a grounded avatar adhered to curved
/// surfaces during tangent-plane stepping without sticking to cliffs or jumps.
const GROUND_STICK_EPSILON: f32 = 0.02;

/// Small radial velocity tolerance (m/s) so IEEE-754 tangent-projection noise (~1e-6)
/// does not falsely trigger airborne/jump transitions while grounded.
const RADIAL_VELOCITY_EPSILON: f32 = 1e-4;

/// Maximum skin clearance (meters) used to lift/shrink horizontal spherecast probes so
/// grounded avatars do not self-intersect the supporting surface on curved manifolds.
const HORIZONTAL_PROBE_SKIN: f32 = 0.05;

/// Structured per-frame movement and look intent shared across viewer shells.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MoveInput {
    /// Lateral strafe intent in `[-1.0, 1.0]`.
    pub strafe: f32,
    /// Forward/backward movement intent in `[-1.0, 1.0]`.
    pub forward: f32,
    /// Yaw look delta in radians.
    pub yaw_delta: f32,
    /// Pitch look delta in radians.
    pub pitch_delta: f32,
    /// Requests a jump impulse when grounded.
    pub jump: bool,
    /// Enables flight mode (suppresses gravity).
    pub fly: bool,
}

/// Curved manifold topology used to derive local gravity and surface up vectors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ManifoldKind {
    /// Spherical planetoid where local `up` points radially outward from `center`.
    Sphere { center: Vec3 },
    /// Halo-style ring world centered on the Y-axis passing through `center`,
    /// where local `up` points radially inward on the XZ plane.
    Ring { center: Vec3 },
    /// Flat Euclidean plane with constant `+Y` up vector.
    Flat,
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
    /// Optional half-width along the Y-axis (`|y - center.y| <= half_width`).
    /// `None` represents an unbounded cylindrical ring.
    pub half_width: Option<f32>,
}

impl RingCollider {
    pub fn new(center: Vec3, radius: f32) -> Self {
        Self {
            center,
            radius,
            half_width: None,
        }
    }

    /// Creates a ring collider bounded along the Y-axis to `|y - center.y| <= half_width`.
    /// Negative or non-finite `half_width` values are clamped to `0.0`.
    pub fn with_half_width(center: Vec3, radius: f32, half_width: f32) -> Self {
        let clamped = if half_width.is_finite() {
            half_width.max(0.0)
        } else {
            0.0
        };
        Self {
            center,
            radius,
            half_width: Some(clamped),
        }
    }

    #[inline]
    fn within_y_bounds(&self, y: f32) -> bool {
        match self.half_width {
            None => true,
            Some(hw) => {
                let bound = if hw.is_finite() { hw.max(0.0) } else { 0.0 };
                (y - self.center.y).abs() <= bound
            }
        }
    }
}

impl WorldCollider for RingCollider {
    fn surface_height(&self, position: Vec3, up: Vec3) -> Option<f32> {
        if !self.within_y_bounds(position.y) {
            return None;
        }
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
            return self.within_y_bounds(origin.y).then_some(0.0);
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
            let hit_y = origin.y + dir.y * t;
            self.within_y_bounds(hit_y).then_some(t)
        } else {
            None
        }
    }
}

/// Analytical collider for an infinite horizontal flat plane at `y = height` with `+Y` normal.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FlatCollider {
    pub height: f32,
}

impl FlatCollider {
    pub fn new(height: f32) -> Self {
        Self { height }
    }
}

impl WorldCollider for FlatCollider {
    fn surface_height(&self, _position: Vec3, up: Vec3) -> Option<f32> {
        let up = up.try_normalize()?;
        if up.y <= 1e-6 {
            return None;
        }
        Some(self.height * up.y)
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
        let plane_y = self.height + radius.max(0.0);
        if origin.y <= plane_y {
            return Some(0.0);
        }
        if dir.y >= -1e-6 {
            return None;
        }
        let t = (plane_y - origin.y) / dir.y;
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
        ManifoldKind::Flat => Vec3::Y,
    }
}

#[inline]
fn sanitize_finite(value: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        0.0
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
    pub fly: bool,
    pub sprint: bool,
    /// Radial climb (`+1.0`) or descent (`-1.0`) thrust input while flying.
    pub vertical_input: f32,
    /// Optional radial altitude ceiling from `planet_center` (e.g. `planet_radius + max_flight_altitude`).
    pub max_altitude_radius: Option<f32>,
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
    /// Whether flight mode is currently active (suppresses gravity).
    pub is_flying: bool,
    /// Tangent-plane movement speed in meters per second.
    pub move_speed: f32,
    /// Tangent-plane movement speed while flying in meters per second.
    pub fly_speed: f32,
    /// Speed multiplier applied to `move_speed` while sprinting on the ground.
    pub sprint_multiplier: f32,
    /// Radial climb/descent speed while flying in meters per second.
    pub fly_vertical_speed: f32,
    /// Configurable flight altitude ceiling above planet radius in meters.
    pub max_flight_altitude: f32,
    /// Upward jump velocity applied along local `up` in meters per second.
    pub jump_speed: f32,
    /// Maximum upward terrain step height (meters) allowed while grounded.
    pub max_step_height: f32,
    /// Local gravitational acceleration in meters per second squared.
    pub gravity: f32,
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
            is_flying: false,
            move_speed: DEFAULT_MOVE_SPEED,
            fly_speed: DEFAULT_FLY_SPEED,
            sprint_multiplier: DEFAULT_SPRINT_MULTIPLIER,
            fly_vertical_speed: DEFAULT_FLY_VERTICAL_SPEED,
            max_flight_altitude: DEFAULT_MAX_FLIGHT_ALTITUDE,
            jump_speed: DEFAULT_JUMP_SPEED,
            max_step_height: DEFAULT_MAX_STEP_HEIGHT,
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
    pub fn last_camera_pose(&self) -> (Vec3, Quat) {
        self.last_camera_pose
    }

    /// Applies an upward jump impulse along the local surface up vector if grounded and not flying.
    ///
    /// Returns `true` if the jump impulse was applied, or `false` if airborne or flying.
    pub fn jump(&mut self) -> bool {
        if !self.is_grounded || self.is_flying {
            return false;
        }
        let current_up = (self.orientation * Vec3::Y)
            .try_normalize()
            .unwrap_or(Vec3::Y);
        let target_up = compute_target_up(self.manifold, self.position, current_up);
        let jump_speed = sanitize_finite(self.jump_speed).max(0.0);
        let radial = self.velocity.dot(target_up);
        self.velocity += target_up * (jump_speed - radial);
        self.is_grounded = false;
        true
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
        let input = MoveInput {
            strafe: move_input.x,
            forward: move_input.y,
            yaw_delta: look_delta.x,
            pitch_delta: look_delta.y,
            jump: false,
            fly: self.is_flying,
        };
        self.update_with_input(collider, input, dt)
    }

    /// Advances avatar orientation, movement, jump/flight state, grounding, and third-person
    /// camera pose using a structured [`MoveInput`] over `dt` seconds.
    pub fn update_with_input(
        &mut self,
        collider: &dyn WorldCollider,
        input: MoveInput,
        dt: f32,
    ) -> (Vec3, Quat) {
        if dt <= 0.0 || !dt.is_finite() {
            return self.last_camera_pose;
        }

        // Sanitize each axis individually so one non-finite component never corrupts another.
        let strafe = sanitize_finite(input.strafe);
        let forward = sanitize_finite(input.forward);
        let yaw_delta = sanitize_finite(input.yaw_delta);
        let pitch_delta = sanitize_finite(input.pitch_delta);
        let clamped_move = Vec2::new(strafe, forward).clamp_length_max(1.0);

        // Align orientation to current manifold up and apply per-frame yaw once.
        let target_up = self.align_to_manifold();
        let yaw_rot = Quat::from_axis_angle(target_up, -yaw_delta);
        self.orientation = (yaw_rot * self.orientation).normalize();

        self.is_flying = input.fly;
        if input.jump && !self.is_flying {
            self.jump();
        }

        // Clamp frame dt and substep physics so frame hitches stay grounded on curved manifolds.
        let clamped_dt = dt.min(MAX_FRAME_DT);
        let substeps = (clamped_dt / MAX_SUBSTEP_DT).ceil().max(1.0) as u32;
        let step_dt = clamped_dt / (substeps as f32);

        let mut post_up = target_up;
        for _ in 0..substeps {
            post_up = self.step_physics(collider, clamped_move, step_dt);
        }

        self.update_camera(collider, post_up, pitch_delta, clamped_dt)
    }

    /// Parallel-transports `self.orientation` onto the local manifold up vector at `self.position`.
    fn align_to_manifold(&mut self) -> Vec3 {
        let current_up = (self.orientation * Vec3::Y)
            .try_normalize()
            .unwrap_or(Vec3::Y);
        let current_right = (self.orientation * Vec3::X)
            .try_normalize()
            .unwrap_or(Vec3::X);
        let target_up = compute_target_up(self.manifold, self.position, current_up);
        let align_rot = safe_rotation_arc(current_up, target_up, current_right);
        self.orientation = (align_rot * self.orientation).normalize();
        target_up
    }

    /// Executes a single physics substep: tangent movement with horizontal obstacle sweep,
    /// conditional gravity, and ground/cliff resolution.
    fn step_physics(
        &mut self,
        collider: &dyn WorldCollider,
        clamped_move: Vec2,
        step_dt: f32,
    ) -> Vec3 {
        let target_up = self.align_to_manifold();
        let forward = self.orientation * Vec3::NEG_Z;
        let right = self.orientation * Vec3::X;

        let wish_vel = (right * clamped_move.x + forward * clamped_move.y) * self.move_speed;
        let radial_speed = self.velocity.dot(target_up);
        let radial_vel = target_up * radial_speed;

        let apply_gravity =
            !self.is_flying && (!self.is_grounded || radial_speed < -RADIAL_VELOCITY_EPSILON);
        let gravity_step = if apply_gravity {
            -target_up * self.gravity * step_dt
        } else {
            Vec3::ZERO
        };

        // Probe horizontal displacement with a slightly lifted/shrunk spherecast so grounded
        // avatars never self-intersect curved floors while still blocking vertical walls.
        let desired_horiz = wish_vel * step_dt;
        let desired_dist = desired_horiz.length();
        let (horizontal_moved, resolved_horiz_vel) = if desired_dist > 1e-6 {
            let horiz_dir = desired_horiz / desired_dist;
            let probe_skin = HORIZONTAL_PROBE_SKIN.min(self.avatar_radius.max(0.0) * 0.25);
            let probe_radius = (self.avatar_radius - probe_skin).max(0.0);
            let probe_origin = self.position + target_up * probe_skin;
            match collider.spherecast(probe_origin, horiz_dir, desired_dist, probe_radius) {
                Some(hit_dist) => {
                    let allowed = (hit_dist - probe_skin).clamp(0.0, desired_dist);
                    let vel = if allowed > 1e-6 {
                        horiz_dir * (allowed / step_dt)
                    } else {
                        Vec3::ZERO
                    };
                    (horiz_dir * allowed, vel)
                }
                None => (desired_horiz, wish_vel),
            }
        } else {
            (Vec3::ZERO, Vec3::ZERO)
        };

        let was_grounded = self.is_grounded;
        let start_pos = self.position;
        let next_radial_vel = radial_vel + gravity_step;

        self.velocity = resolved_horiz_vel + next_radial_vel;
        self.position = start_pos + horizontal_moved + next_radial_vel * step_dt;

        self.resolve_ground(
            collider,
            start_pos,
            horizontal_moved,
            was_grounded,
            radial_speed > RADIAL_VELOCITY_EPSILON,
            target_up,
        )
    }

    /// Clamps the avatar to supporting terrain, enforcing `max_step_height` on horizontal steps
    /// taken while grounded and keeping falling/flying behavior clean.
    fn resolve_ground(
        &mut self,
        collider: &dyn WorldCollider,
        start_pos: Vec3,
        horizontal_moved: Vec3,
        was_grounded: bool,
        is_rising: bool,
        target_up: Vec3,
    ) -> Vec3 {
        let mut post_up = compute_target_up(self.manifold, self.position, target_up);
        let Some(surface_h) = collider.surface_height(self.position, post_up) else {
            self.is_grounded = false;
            return post_up;
        };

        let altitude = self.position.dot(post_up) - surface_h;
        let post_radial_speed = self.velocity.dot(post_up);

        if self.is_flying {
            if altitude < self.avatar_radius {
                let correction = self.avatar_radius - altitude;
                self.position += post_up * correction;
                if post_radial_speed < 0.0 {
                    self.velocity -= post_up * post_radial_speed;
                }
            }
            self.is_grounded = false;
            return post_up;
        }

        let stick_tolerance = if was_grounded && !is_rising {
            GROUND_STICK_EPSILON
        } else {
            0.0
        };

        if altitude <= self.avatar_radius + stick_tolerance {
            if !is_rising {
                let correction = self.avatar_radius - altitude;
                let max_step = sanitize_finite(self.max_step_height).max(0.0);
                if was_grounded
                    && horizontal_moved.length_squared() > 1e-12
                    && correction > max_step
                {
                    // Reject cliff steps taller than `max_step_height` by reverting horizontal motion.
                    self.position = start_pos;
                    let horiz_dir = horizontal_moved.normalize();
                    let into_cliff = self.velocity.dot(horiz_dir);
                    if into_cliff > 0.0 {
                        self.velocity -= horiz_dir * into_cliff;
                    }
                    post_up = compute_target_up(self.manifold, self.position, target_up);
                    if let Some(base_h) = collider.surface_height(self.position, post_up) {
                        let base_alt = self.position.dot(post_up) - base_h;
                        let base_radial = self.velocity.dot(post_up);
                        self.position += post_up * (self.avatar_radius - base_alt);
                        self.velocity -= post_up * base_radial;
                        self.is_grounded = true;
                    }
                } else {
                    // Clamp to surface + avatar radius and resolve radial velocity on contact.
                    self.position += post_up * correction;
                    self.velocity -= post_up * post_radial_speed;
                    self.is_grounded = true;
                }
            } else {
                // Moving upward (e.g., jumping) off the surface.
                if altitude < self.avatar_radius {
                    let correction = self.avatar_radius - altitude;
                    self.position += post_up * correction;
                }
                self.is_grounded = false;
            }
        } else {
            self.is_grounded = false;
        }

        post_up
    }

    /// Updates camera pitch, spherecast-retracted boom distance, and cached camera pose.
    fn update_camera(
        &mut self,
        collider: &dyn WorldCollider,
        post_up: Vec3,
        pitch_delta: f32,
        dt: f32,
    ) -> (Vec3, Quat) {
        self.cam_pitch = (self.cam_pitch - pitch_delta).clamp(MIN_CAM_PITCH, MAX_CAM_PITCH);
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
        ctrl.jump_speed = 7.5;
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
    /// radial velocity and applying local gravity (and optional jump impulse),
    /// or suppressing gravity and applying flight speed + bounded radial thrust
    /// when `input.fly` is enabled.
    ///
    /// Used directly by the Bevy + Rapier physics integration system so Rapier
    /// resolves trimesh collisions while global gravity remains `Vec3::ZERO`.
    pub fn compute_step_velocity(&mut self, input: StepInput) -> (Vec3, Vec3, Quat) {
        self.position = input.current_pos;
        self.velocity = input.current_vel;
        self.is_grounded = input.is_grounded && !input.fly;
        self.is_flying = input.fly;

        let target_up = self.align_and_yaw(input.planet_center, input.look_delta.x);

        let forward = self.orientation * Vec3::NEG_Z;
        let right = self.orientation * Vec3::X;
        let wish_dir =
            (right * input.move_input.x + forward * input.move_input.y).normalize_or_zero();

        let horizontal_speed = if self.is_flying {
            sanitize_finite(self.fly_speed).max(0.0)
        } else if input.is_grounded && input.sprint {
            sanitize_finite(self.move_speed).max(0.0)
                * sanitize_finite(self.sprint_multiplier).max(1.0)
        } else {
            sanitize_finite(self.move_speed).max(0.0)
        };

        let radial_speed = if self.is_flying {
            let vertical = sanitize_finite(input.vertical_input).clamp(-1.0, 1.0);
            let mut climb = vertical * sanitize_finite(self.fly_vertical_speed).max(0.0);
            if let Some(max_r) = input.max_altitude_radius {
                if max_r.is_finite() && max_r > 0.0 && climb > 0.0 {
                    let dist = (input.current_pos - input.planet_center).length();
                    if dist >= max_r {
                        climb = 0.0;
                    } else if input.dt > 0.0 && input.dt.is_finite() {
                        climb = climb.min(((max_r - dist) / input.dt).max(0.0));
                    }
                }
            }
            climb
        } else {
            let mut speed = self.velocity.dot(target_up);
            if input.is_grounded && input.jump_pressed {
                speed = self.jump_speed;
            } else {
                speed -= self.gravity * input.dt;
                // Clamp terminal radial fall speed to avoid tunneling on low frame rates.
                speed = speed.max(-25.0);
            }
            speed
        };

        let new_velocity = (wish_dir * horizontal_speed) + (target_up * radial_speed);
        self.velocity = new_velocity;

        let (cam_pos, cam_rot) = self.compute_camera(target_up, input.look_delta.y);
        (new_velocity, cam_pos, cam_rot)
    }

    /// Teleports the controller to `destination`, clears linear velocity, and
    /// aligns character orientation to the new local surface normal via
    /// antipodal-safe parallel transport.
    pub fn teleport_to(
        &mut self,
        planet_center: Vec3,
        destination: Vec3,
        orientation: Option<Quat>,
    ) -> Vec3 {
        self.position = destination;
        self.velocity = Vec3::ZERO;
        self.is_grounded = false;
        if let Some(rot) = orientation {
            if rot.is_finite() && rot.length_squared() > 1e-8 {
                self.orientation = rot.normalize();
            }
        }
        self.align_and_yaw(planet_center, 0.0)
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
            fly: false,
            sprint: false,
            vertical_input: 0.0,
            max_altitude_radius: None,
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

    #[test]
    fn non_finite_look_delta_and_move_input_are_sanitized_per_axis() {
        let collider = FlatCollider::new(0.0);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Flat,
            Vec3::new(0.0, DEFAULT_AVATAR_RADIUS, 0.0),
            Quat::IDENTITY,
        );
        ctrl.is_grounded = true;
        let dt = 1.0 / 60.0;

        // NaN yaw with valid pitch: pitch must still update, yaw stays intact.
        let initial_rot = ctrl.orientation;
        let (cam_pos, cam_rot) = ctrl.update(&collider, Vec2::ZERO, Vec2::new(f32::NAN, 0.25), dt);
        assert!(cam_pos.is_finite() && cam_rot.is_finite());
        assert!(ctrl.orientation.is_finite());
        assert!((ctrl.orientation.dot(initial_rot).abs() - 1.0).abs() < 1e-5);
        assert!((ctrl.cam_pitch - (-0.25)).abs() < 1e-5);

        // Valid yaw with NaN pitch: yaw must still update, pitch stays intact.
        let saved_pitch = ctrl.cam_pitch;
        let (cam_pos, cam_rot) = ctrl.update(&collider, Vec2::ZERO, Vec2::new(0.4, f32::NAN), dt);
        assert!(cam_pos.is_finite() && cam_rot.is_finite());
        assert!(ctrl.orientation.is_finite());
        assert!((ctrl.cam_pitch - saved_pitch).abs() < 1e-6);
        let expected_forward = Quat::from_axis_angle(Vec3::Y, -0.4) * Vec3::NEG_Z;
        assert!(((ctrl.orientation * Vec3::NEG_Z) - expected_forward).length() < 1e-4);

        // Infinite look deltas and partially non-finite move input.
        let saved_rot = ctrl.orientation;
        let (cam_pos, cam_rot) = ctrl.update(
            &collider,
            Vec2::new(f32::NAN, 0.5),
            Vec2::new(f32::INFINITY, f32::NEG_INFINITY),
            dt,
        );
        assert!(cam_pos.is_finite() && cam_rot.is_finite());
        assert!(ctrl.position.is_finite() && ctrl.velocity.is_finite());
        assert!((ctrl.orientation.dot(saved_rot).abs() - 1.0).abs() < 1e-5);
        assert!((ctrl.cam_pitch - saved_pitch).abs() < 1e-6);
        assert!(
            (ctrl.velocity.length() - 0.5 * ctrl.move_speed).abs() < 1e-4,
            "valid forward axis should remain active when strafe is NaN, got {}",
            ctrl.velocity.length()
        );
    }

    #[test]
    fn analog_move_input_scales_proportionally_and_caps_diagonals() {
        let collider = FlatCollider::new(0.0);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Flat,
            Vec3::new(0.0, DEFAULT_AVATAR_RADIUS, 0.0),
            Quat::IDENTITY,
        );
        ctrl.is_grounded = true;
        let dt = 1.0 / 60.0;

        // Half stick deflection -> half move speed
        ctrl.update(&collider, Vec2::new(0.0, 0.5), Vec2::ZERO, dt);
        assert!(
            (ctrl.velocity.length() - 0.5 * ctrl.move_speed).abs() < 1e-4,
            "expected half speed {}, got {}",
            0.5 * ctrl.move_speed,
            ctrl.velocity.length()
        );

        // Diagonal partial deflection (0.3, 0.4) -> length 0.5 -> half move speed
        ctrl.update(&collider, Vec2::new(0.3, 0.4), Vec2::ZERO, dt);
        assert!(
            (ctrl.velocity.length() - 0.5 * ctrl.move_speed).abs() < 1e-4,
            "expected 0.5 speed {}, got {}",
            0.5 * ctrl.move_speed,
            ctrl.velocity.length()
        );

        // Full diagonal (1.0, 1.0) -> capped to 1.0 * move_speed
        ctrl.update(&collider, Vec2::new(1.0, 1.0), Vec2::ZERO, dt);
        assert!(
            (ctrl.velocity.length() - ctrl.move_speed).abs() < 1e-4,
            "diagonal speed should cap at {}, got {}",
            ctrl.move_speed,
            ctrl.velocity.length()
        );
    }

    #[test]
    fn frame_hitches_on_sphere_stay_grounded_via_substepping() {
        let radius = 20.0;
        let center = Vec3::ZERO;
        let collider = SphereCollider::new(center, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere { center },
            Vec3::new(0.0, radius + DEFAULT_AVATAR_RADIUS, 0.0),
            Quat::IDENTITY,
        );
        ctrl.is_grounded = true;

        for hitch_dt in [0.25_f32, 0.5, 2.0] {
            let start_pos = ctrl.position;
            let (cam_pos, cam_rot) =
                ctrl.update(&collider, Vec2::new(0.0, 1.0), Vec2::ZERO, hitch_dt);
            assert!(cam_pos.is_finite() && cam_rot.is_finite());
            assert!(
                ctrl.is_grounded,
                "avatar should remain grounded across {hitch_dt}s hitch"
            );
            let dist = (ctrl.position - center).length();
            assert!(
                (dist - (radius + ctrl.avatar_radius)).abs() < 1e-3,
                "expected altitude {}, got {}",
                radius + ctrl.avatar_radius,
                dist
            );
            let moved = (ctrl.position - start_pos).length();
            assert!(
                moved <= MAX_FRAME_DT * ctrl.move_speed + 1e-2,
                "hitch displacement {moved} exceeded MAX_FRAME_DT bound"
            );
        }
    }

    #[test]
    fn move_input_jump_and_fly_transitions() {
        let radius = 64.0;
        let center = Vec3::ZERO;
        let collider = SphereCollider::new(center, radius);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Sphere { center },
            Vec3::new(0.0, radius + DEFAULT_AVATAR_RADIUS, 0.0),
            Quat::IDENTITY,
        );
        ctrl.is_grounded = true;
        let dt = 1.0 / 60.0;

        // Jump via MoveInput leaves ground and lands back cleanly.
        ctrl.update_with_input(
            &collider,
            MoveInput {
                jump: true,
                ..Default::default()
            },
            dt,
        );
        assert!(!ctrl.is_grounded, "MoveInput.jump should launch avatar");
        assert!(
            !ctrl.jump(),
            "jump() while airborne should return false and not double-jump"
        );

        let mut peak = 0.0_f32;
        for _ in 0..120 {
            ctrl.update_with_input(&collider, MoveInput::default(), dt);
            peak = peak.max((ctrl.position - center).length() - radius);
        }
        assert!(peak > DEFAULT_AVATAR_RADIUS + 1.0);
        assert!(ctrl.is_grounded);

        // Engage flight while elevated: gravity is suppressed and avatar hovers.
        ctrl.position = Vec3::new(0.0, radius + 10.0, 0.0);
        ctrl.velocity = Vec3::ZERO;
        ctrl.is_grounded = false;
        for _ in 0..60 {
            ctrl.update_with_input(
                &collider,
                MoveInput {
                    fly: true,
                    ..Default::default()
                },
                dt,
            );
        }
        assert!(ctrl.is_flying);
        assert!(!ctrl.is_grounded);
        assert!(!ctrl.jump(), "jump() while flying should return false");
        let hovered_alt = (ctrl.position - center).length() - radius;
        assert!(
            (hovered_alt - 10.0).abs() < 1e-3,
            "flying should suppress gravity, got altitude {hovered_alt}"
        );

        // Disengage flight: gravity resumes and avatar lands cleanly.
        for _ in 0..180 {
            ctrl.update_with_input(&collider, MoveInput::default(), dt);
        }
        assert!(!ctrl.is_flying);
        assert!(ctrl.is_grounded);
    }

    #[test]
    fn horizontal_wall_spherecast_blocks_clipping() {
        struct WallCollider {
            floor_y: f32,
            wall_x: f32,
        }

        impl WorldCollider for WallCollider {
            fn surface_height(&self, _position: Vec3, up: Vec3) -> Option<f32> {
                let up = up.try_normalize()?;
                (up.y > 1e-6).then_some(self.floor_y * up.y)
            }

            fn spherecast(
                &self,
                origin: Vec3,
                direction: Vec3,
                max_distance: f32,
                radius: f32,
            ) -> Option<f32> {
                let dir = direction.try_normalize()?;
                let plane_x = self.wall_x - radius.max(0.0);
                if origin.x >= plane_x {
                    return Some(0.0);
                }
                if dir.x <= 1e-6 {
                    return None;
                }
                let t = (plane_x - origin.x) / dir.x;
                (t >= 0.0 && t <= max_distance).then_some(t)
            }
        }

        let collider = WallCollider {
            floor_y: 0.0,
            wall_x: 2.0,
        };
        let mut ctrl = SphericalController::new(
            ManifoldKind::Flat,
            Vec3::new(0.0, DEFAULT_AVATAR_RADIUS, 0.0),
            Quat::IDENTITY,
        );
        ctrl.is_grounded = true;

        let dt = 1.0 / 60.0;
        for _ in 0..120 {
            ctrl.update(&collider, Vec2::new(1.0, 0.0), Vec2::ZERO, dt);
        }

        assert!(ctrl.is_grounded);
        let max_allowed_x = collider.wall_x - ctrl.avatar_radius + 1e-3;
        assert!(
            ctrl.position.x <= max_allowed_x,
            "avatar clipped through wall: x = {}, limit = {}",
            ctrl.position.x,
            max_allowed_x
        );
        assert!(ctrl.position.x > 1.0, "avatar should approach the wall");
    }

    #[test]
    fn cliff_step_height_rejects_tall_ledges_allows_small_steps_and_clean_landings() {
        struct LedgeCollider {
            ledge_x: f32,
            ledge_height: f32,
        }

        impl WorldCollider for LedgeCollider {
            fn surface_height(&self, position: Vec3, up: Vec3) -> Option<f32> {
                let up = up.try_normalize()?;
                let h = if position.x >= self.ledge_x {
                    self.ledge_height
                } else {
                    0.0
                };
                Some(h * up.y)
            }

            fn spherecast(
                &self,
                _origin: Vec3,
                _direction: Vec3,
                _max_distance: f32,
                _radius: f32,
            ) -> Option<f32> {
                None
            }
        }

        let dt = 1.0 / 60.0;

        // 1. Tall cliff (2.0m > 0.5m max_step_height): grounded horizontal step is rejected.
        let cliff = LedgeCollider {
            ledge_x: 1.0,
            ledge_height: 2.0,
        };
        let mut ctrl = SphericalController::new(
            ManifoldKind::Flat,
            Vec3::new(0.0, DEFAULT_AVATAR_RADIUS, 0.0),
            Quat::IDENTITY,
        );
        ctrl.is_grounded = true;
        for _ in 0..60 {
            ctrl.update(&cliff, Vec2::new(1.0, 0.0), Vec2::ZERO, dt);
        }
        assert!(ctrl.is_grounded);
        assert!(
            ctrl.position.x < cliff.ledge_x,
            "avatar should not snap up a 2.0m cliff, got x = {}",
            ctrl.position.x
        );
        assert!((ctrl.position.y - DEFAULT_AVATAR_RADIUS).abs() < 1e-3);

        // 2. Small step (0.3m <= 0.5m max_step_height): grounded avatar climbs smoothly.
        let small_step = LedgeCollider {
            ledge_x: 1.0,
            ledge_height: 0.3,
        };
        let mut stepper = SphericalController::new(
            ManifoldKind::Flat,
            Vec3::new(0.0, DEFAULT_AVATAR_RADIUS, 0.0),
            Quat::IDENTITY,
        );
        stepper.is_grounded = true;
        for _ in 0..60 {
            stepper.update(&small_step, Vec2::new(1.0, 0.0), Vec2::ZERO, dt);
        }
        assert!(stepper.is_grounded);
        assert!(stepper.position.x > small_step.ledge_x);
        assert!(
            (stepper.position.y - (small_step.ledge_height + DEFAULT_AVATAR_RADIUS)).abs() < 1e-3
        );

        // 3. Falling onto the 2.0m cliff from above clamps cleanly without reverting horizontal motion.
        let mut lander =
            SphericalController::new(ManifoldKind::Flat, Vec3::new(0.8, 3.5, 0.0), Quat::IDENTITY);
        for _ in 0..120 {
            lander.update(&cliff, Vec2::new(1.0, 0.0), Vec2::ZERO, dt);
        }
        assert!(lander.is_grounded);
        assert!(
            lander.position.x > cliff.ledge_x,
            "falling onto cliff should preserve horizontal motion, got x = {}",
            lander.position.x
        );
        assert!((lander.position.y - (cliff.ledge_height + DEFAULT_AVATAR_RADIUS)).abs() < 1e-3);
    }

    #[test]
    fn bounded_ring_collider_enforces_y_width_and_clamps_negative_bounds() {
        let center = Vec3::new(0.0, 2.0, 0.0);
        let radius = 40.0;
        let ring = RingCollider::with_half_width(center, radius, 5.0);

        // Inside Y band [center.y - 5, center.y + 5] = [-3, 7]
        assert!(ring
            .surface_height(Vec3::new(radius, 6.5, 0.0), Vec3::NEG_X)
            .is_some());
        assert!(ring
            .surface_height(Vec3::new(radius, -2.5, 0.0), Vec3::NEG_X)
            .is_some());

        // Outside Y band -> no surface support
        assert!(ring
            .surface_height(Vec3::new(radius, 7.1, 0.0), Vec3::NEG_X)
            .is_none());
        assert!(ring
            .surface_height(Vec3::new(radius, -3.1, 0.0), Vec3::NEG_X)
            .is_none());

        // Spherecast inside band hits, while ray hitting outside band returns None.
        assert!(ring
            .spherecast(Vec3::new(radius - 2.0, 2.0, 0.0), Vec3::X, 5.0, 0.2)
            .is_some());
        assert!(ring
            .spherecast(Vec3::new(radius - 2.0, 10.0, 0.0), Vec3::X, 5.0, 0.2)
            .is_none());
        assert!(ring
            .spherecast(Vec3::new(radius + 1.0, 10.0, 0.0), Vec3::X, 5.0, 0.2)
            .is_none());

        // Walking past the bounded ring edge makes the avatar airborne.
        let mut ctrl = SphericalController::new(
            ManifoldKind::Ring { center },
            Vec3::new(radius - DEFAULT_AVATAR_RADIUS, 6.9, 0.0),
            Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
        );
        ctrl.is_grounded = true;
        let dt = 1.0 / 60.0;
        for _ in 0..30 {
            ctrl.update(&ring, Vec2::new(1.0, 0.0), Vec2::ZERO, dt);
        }
        assert!(
            !ctrl.is_grounded,
            "avatar stepping beyond ring half_width should lose ground support"
        );

        // Negative or zero half_width clamps safely to 0.0.
        let neg_ring = RingCollider::with_half_width(center, radius, -4.0);
        assert_eq!(neg_ring.half_width, Some(0.0));
        assert!(neg_ring
            .surface_height(Vec3::new(radius, center.y, 0.0), Vec3::NEG_X)
            .is_some());
        assert!(neg_ring
            .surface_height(Vec3::new(radius, center.y + 0.01, 0.0), Vec3::NEG_X)
            .is_none());
    }

    #[test]
    fn flat_manifold_and_collider_traversal_grounding_jump_and_camera_probe() {
        let floor_y = 2.0;
        let collider = FlatCollider::new(floor_y);
        let mut ctrl = SphericalController::new(
            ManifoldKind::Flat,
            Vec3::new(0.0, floor_y + 3.0, 0.0),
            Quat::IDENTITY,
        );
        let dt = 1.0 / 60.0;

        // Fall and ground cleanly on flat plane
        for _ in 0..120 {
            ctrl.update(&collider, Vec2::ZERO, Vec2::ZERO, dt);
        }
        assert!(ctrl.is_grounded);
        assert!((ctrl.position.y - (floor_y + ctrl.avatar_radius)).abs() < 1e-3);
        assert!(((ctrl.orientation * Vec3::Y) - Vec3::Y).length() < 1e-5);

        // Walk forward and strafe while staying grounded
        let start_xz = Vec2::new(ctrl.position.x, ctrl.position.z);
        for _ in 0..30 {
            ctrl.update(&collider, Vec2::new(0.5, 0.5), Vec2::ZERO, dt);
            assert!(ctrl.is_grounded);
            assert!((ctrl.position.y - (floor_y + ctrl.avatar_radius)).abs() < 1e-3);
        }
        let moved_xz = Vec2::new(ctrl.position.x, ctrl.position.z) - start_xz;
        assert!(moved_xz.length() > 1.0);

        // Pitch camera steeply upward so boom points down into the flat floor and retracts
        let (cam_pos, _) = ctrl.update(&collider, Vec2::ZERO, Vec2::new(0.0, -1.2), dt);
        assert!(
            ctrl.current_boom_distance < ctrl.boom_distance,
            "camera boom should retract against flat floor"
        );
        assert!(
            cam_pos.y >= floor_y,
            "retracted camera should stay above flat floor, got y = {}",
            cam_pos.y
        );
    }

    #[test]
    fn compute_step_velocity_supports_sprint_and_returns_to_walk_speed() {
        let mut ctrl = SphericalController::new_for_sphere(Vec3::new(0.0, 34.0, 0.0), Vec3::ZERO);
        let dt = 1.0 / 60.0;

        let (walk_vel, _, _) = ctrl.compute_step_velocity(StepInput {
            planet_center: Vec3::ZERO,
            current_pos: ctrl.position,
            current_vel: Vec3::ZERO,
            move_input: Vec2::new(0.0, 1.0),
            look_delta: Vec2::ZERO,
            jump_pressed: false,
            is_grounded: true,
            fly: false,
            sprint: false,
            vertical_input: 0.0,
            max_altitude_radius: None,
            dt,
        });
        let walk_horiz = Vec2::new(walk_vel.x, walk_vel.z).length();
        assert!((walk_horiz - 8.5).abs() < 1e-4, "walk_horiz={walk_horiz}");

        let (sprint_vel, _, _) = ctrl.compute_step_velocity(StepInput {
            planet_center: Vec3::ZERO,
            current_pos: ctrl.position,
            current_vel: Vec3::ZERO,
            move_input: Vec2::new(0.0, 1.0),
            look_delta: Vec2::ZERO,
            jump_pressed: false,
            is_grounded: true,
            fly: false,
            sprint: true,
            vertical_input: 0.0,
            max_altitude_radius: None,
            dt,
        });
        let sprint_horiz = Vec2::new(sprint_vel.x, sprint_vel.z).length();
        assert!(
            sprint_horiz > 8.5 + 1.0,
            "sprint must exceed 8.5 m/s walk speed, got {sprint_horiz}"
        );
        assert!((sprint_horiz - 8.5 * ctrl.sprint_multiplier).abs() < 1e-4);

        // Releasing Shift returns to 8.5 m/s walk speed.
        let (after_release_vel, _, _) = ctrl.compute_step_velocity(StepInput {
            planet_center: Vec3::ZERO,
            current_pos: ctrl.position,
            current_vel: sprint_vel,
            move_input: Vec2::new(0.0, 1.0),
            look_delta: Vec2::ZERO,
            jump_pressed: false,
            is_grounded: true,
            fly: false,
            sprint: false,
            vertical_input: 0.0,
            max_altitude_radius: None,
            dt,
        });
        let after_horiz = Vec2::new(after_release_vel.x, after_release_vel.z).length();
        assert!((after_horiz - 8.5).abs() < 1e-4);
    }

    #[test]
    fn compute_step_velocity_flight_suppresses_gravity_and_respects_ceiling() {
        let planet_radius = 64.0;
        let mut ctrl = SphericalController::new_for_sphere(
            Vec3::new(0.0, planet_radius + 10.0, 0.0),
            Vec3::ZERO,
        );
        let dt = 1.0 / 60.0;
        let ceiling = planet_radius + ctrl.max_flight_altitude;

        // Hover in flight: gravity is suppressed and horizontal speed matches FLY_SPEED (14.0).
        let (fly_vel, _, _) = ctrl.compute_step_velocity(StepInput {
            planet_center: Vec3::ZERO,
            current_pos: ctrl.position,
            current_vel: Vec3::new(0.0, -12.0, 0.0),
            move_input: Vec2::new(0.0, 1.0),
            look_delta: Vec2::ZERO,
            jump_pressed: false,
            is_grounded: false,
            fly: true,
            sprint: false,
            vertical_input: 0.0,
            max_altitude_radius: Some(ceiling),
            dt,
        });
        assert!(ctrl.is_flying);
        assert!(fly_vel.y.abs() < 1e-5, "flight must suppress gravity");
        assert!((Vec2::new(fly_vel.x, fly_vel.z).length() - DEFAULT_FLY_SPEED).abs() < 1e-4);

        // Ascend and descend while flying.
        let (climb_vel, _, _) = ctrl.compute_step_velocity(StepInput {
            planet_center: Vec3::ZERO,
            current_pos: ctrl.position,
            current_vel: Vec3::ZERO,
            move_input: Vec2::ZERO,
            look_delta: Vec2::ZERO,
            jump_pressed: false,
            is_grounded: false,
            fly: true,
            sprint: false,
            vertical_input: 1.0,
            max_altitude_radius: Some(ceiling),
            dt,
        });
        assert!((climb_vel.y - DEFAULT_FLY_VERTICAL_SPEED).abs() < 1e-4);

        let (descend_vel, _, _) = ctrl.compute_step_velocity(StepInput {
            planet_center: Vec3::ZERO,
            current_pos: ctrl.position,
            current_vel: Vec3::ZERO,
            move_input: Vec2::ZERO,
            look_delta: Vec2::ZERO,
            jump_pressed: false,
            is_grounded: false,
            fly: true,
            sprint: false,
            vertical_input: -1.0,
            max_altitude_radius: Some(ceiling),
            dt,
        });
        assert!((descend_vel.y + DEFAULT_FLY_VERTICAL_SPEED).abs() < 1e-4);

        // At ceiling, upward thrust is clamped to zero.
        let (ceiling_vel, _, _) = ctrl.compute_step_velocity(StepInput {
            planet_center: Vec3::ZERO,
            current_pos: Vec3::new(0.0, ceiling + 0.5, 0.0),
            current_vel: Vec3::ZERO,
            move_input: Vec2::ZERO,
            look_delta: Vec2::ZERO,
            jump_pressed: false,
            is_grounded: false,
            fly: true,
            sprint: false,
            vertical_input: 1.0,
            max_altitude_radius: Some(ceiling),
            dt,
        });
        assert!(
            ceiling_vel.y <= 0.0,
            "upward climb at flight ceiling must be clamped, got {}",
            ceiling_vel.y
        );
    }

    #[test]
    fn teleport_to_clears_velocity_and_aligns_orientation_to_surface_normal() {
        let mut ctrl = SphericalController::new_for_sphere(Vec3::new(0.0, 34.0, 0.0), Vec3::ZERO);
        ctrl.velocity = Vec3::new(3.0, -20.0, 4.0);
        ctrl.is_grounded = true;

        // Teleport to the antipode (south pole) with no explicit orientation.
        let south_dest = Vec3::new(0.0, -40.0, 0.0);
        let new_up = ctrl.teleport_to(Vec3::ZERO, south_dest, None);
        assert_eq!(ctrl.position, south_dest);
        assert_eq!(ctrl.velocity, Vec3::ZERO);
        assert!(!ctrl.is_grounded);
        assert!((new_up - Vec3::NEG_Y).length() < 1e-5);
        assert!(((ctrl.orientation * Vec3::Y) - Vec3::NEG_Y).length() < 1e-4);
    }
}

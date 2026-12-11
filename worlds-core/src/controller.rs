//! Engine-agnostic manifold locomotion and collision-aware camera controller.
//!
//! `SphericalController` supports both spherical planets (`ManifoldUp::Sphere`)
//! and Halo-style ring worlds (`ManifoldUp::RingWorld`) through a single
//! parallel-transported update path. Physics queries (`sphere_cast` and
//! `ground_cast`) are abstracted behind [`PhysicsQuery`] so Godot 4 (Jolt),
//! Bevy (Rapier), PlayCanvas, or Linkpoint's analytic manifold heightfield can
//! all share one tested movement module.

use crate::math::{Quat, Vec2, Vec3};

const PITCH_LIMIT_RAD: f32 = 1.4;
const ORBIT_SNAP_EPSILON: f32 = 1e-4;

/// Result of a physics ray or shape cast.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CastHit {
    /// Distance from cast origin to the first surface hit, in meters.
    pub distance: f32,
    /// Outward surface normal at the hit point (unit-length preferred).
    pub normal: Vec3,
}

/// Engine-agnostic physics query interface used by [`SphericalController`].
///
/// Implementations **must ignore the avatar's own self-colliders** so camera
/// booms and ground probes do not prematurely hit the controlled character.
pub trait PhysicsQuery {
    /// Sweeps a sphere of `radius` along unit `direction` from `origin` up to
    /// `max_distance` meters. Used to prevent third-person camera clipping.
    fn sphere_cast(
        &self,
        origin: Vec3,
        direction: Vec3,
        radius: f32,
        max_distance: f32,
    ) -> Option<CastHit>;

    /// Casts a ground probe along unit `direction` (typically `-target_up`)
    /// from `origin` up to `max_distance` meters.
    fn ground_cast(&self, origin: Vec3, direction: Vec3, max_distance: f32) -> Option<CastHit>;
}

/// No-op [`PhysicsQuery`] that never reports a hit (free space / fallback).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPhysics;

impl PhysicsQuery for NoPhysics {
    fn sphere_cast(
        &self,
        _origin: Vec3,
        _direction: Vec3,
        _radius: f32,
        _max_distance: f32,
    ) -> Option<CastHit> {
        None
    }

    fn ground_cast(&self, _origin: Vec3, _direction: Vec3, _max_distance: f32) -> Option<CastHit> {
        None
    }
}

/// Surface geometry that defines the local "up" vector at any world position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ManifoldUp {
    /// Spherical planetoid centered at `center`. Local up points radially
    /// outward; falls back to `Vec3::Y` if `position == center`.
    Sphere { center: Vec3 },
    /// Ring world centered on `center` with the ring lying in the XZ plane.
    /// Local up points radially inward toward the central Y axis; falls back
    /// to `Vec3::X` if the avatar is on the central axis.
    RingWorld { center: Vec3 },
}

impl ManifoldUp {
    /// Convenience constructor for a spherical planet centered at `center`.
    #[inline]
    pub const fn sphere(center: Vec3) -> Self {
        Self::Sphere { center }
    }

    /// Convenience constructor for a ring world centered at `center`.
    #[inline]
    pub const fn ring_world(center: Vec3) -> Self {
        Self::RingWorld { center }
    }

    /// Computes the unit local up vector at `position`.
    #[inline]
    pub fn up(&self, position: Vec3) -> Vec3 {
        match *self {
            Self::Sphere { center } => (position - center).normalize_or(Vec3::Y),
            Self::RingWorld { center } => {
                let radial_xz = Vec3::new(position.x - center.x, 0.0, position.z - center.z);
                (-radial_xz).normalize_or(Vec3::X)
            }
        }
    }
}

/// Active camera view mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraMode {
    ThirdPerson,
    FirstPerson,
}

/// Grounded movement stance controlling horizontal speed and eye height.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MoveStance {
    Walk,
    #[default]
    Run,
    Crouch,
}

/// Effective locomotion mode for the current tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocomotionMode {
    Walk,
    Run,
    Crouch,
    Flying,
}

/// Per-tick input passed into [`SphericalController::update`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ControllerInput {
    /// Planar movement input: `x` = strafe (`-1..1`), `y` = forward (`-1..1`).
    pub move_input: Vec2,
    /// Look input in radians: `x` = yaw delta, `y` = pitch delta.
    pub look_delta: Vec2,
    /// Boom zoom delta in meters (positive zooms out, negative zooms in).
    pub zoom_delta: f32,
    /// Edge-triggered toggle between first-person (mouselook) and third-person.
    pub toggle_first_person: bool,
    /// While held, `look_delta` orbits the camera independently of avatar yaw.
    pub free_orbit_held: bool,
    /// Edge-triggered jump input (applied when grounded and not flying).
    pub jump_pressed: bool,
    /// Edge-triggered toggle for flight mode.
    pub toggle_fly: bool,
    /// Requested grounded movement stance (`Walk`, `Run`, `Crouch`).
    pub move_stance: MoveStance,
    /// Vertical ascend/descend input (`-1..1`) used while flying.
    pub vertical_input: f32,
}

/// Output camera transform computed by [`SphericalController::update`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraPose {
    pub position: Vec3,
    pub rotation: Quat,
    pub mode: CameraMode,
    pub boom_distance: f32,
}

/// Tunable physics, locomotion, and camera parameters for [`SphericalController`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControllerConfig {
    pub gravity: f32,
    pub walk_speed: f32,
    pub run_speed: f32,
    pub crouch_speed: f32,
    pub fly_speed: f32,
    pub jump_speed: f32,
    pub max_fall_speed: f32,
    pub max_slope_angle_rad: f32,
    pub eye_height: f32,
    pub crouch_eye_height: f32,
    pub min_boom_distance: f32,
    pub max_boom_distance: f32,
    pub first_person_threshold: f32,
    pub camera_probe_radius: f32,
    pub skin_margin: f32,
    pub boom_recovery_rate: f32,
    pub orbit_reset_rate: f32,
    pub ground_probe_offset: f32,
    pub ground_probe_distance: f32,
}

impl Default for ControllerConfig {
    fn default() -> Self {
        Self {
            gravity: 9.81,
            walk_speed: 4.0,
            run_speed: 8.0,
            crouch_speed: 2.0,
            fly_speed: 12.0,
            jump_speed: 6.0,
            max_fall_speed: 50.0,
            max_slope_angle_rad: 45.0_f32.to_radians(),
            eye_height: 1.6,
            crouch_eye_height: 1.0,
            min_boom_distance: 0.0,
            max_boom_distance: 20.0,
            first_person_threshold: 0.4,
            camera_probe_radius: 0.2,
            skin_margin: 0.15,
            boom_recovery_rate: 10.0,
            orbit_reset_rate: 8.0,
            ground_probe_offset: 0.1,
            ground_probe_distance: 0.25,
        }
    }
}

/// Parallel-transported avatar and camera controller for spherical and
/// ring-world manifolds.
#[derive(Debug, Clone, PartialEq)]
pub struct SphericalController {
    pub position: Vec3,
    pub velocity: Vec3,
    /// Parallel-transported character orientation frame.
    pub orientation: Quat,
    /// Base camera pitch in radians, clamped to `[-1.4, 1.4]`.
    pub cam_pitch: f32,
    /// Desired third-person boom distance in meters (clamped by config).
    pub target_boom_distance: f32,
    /// Effective boom distance after wall collision pull-in and smoothing.
    pub current_boom_distance: f32,
    /// Active view mode (`ThirdPerson` or `FirstPerson`).
    pub camera_mode: CameraMode,
    /// Temporary free-orbit yaw offset in radians.
    pub orbit_yaw: f32,
    /// Temporary free-orbit pitch offset in radians.
    pub orbit_pitch: f32,
    /// Whether the avatar is currently standing on a walkable surface.
    pub is_grounded: bool,
    /// Last detected surface normal beneath the avatar, if any.
    pub ground_normal: Option<Vec3>,
    /// Whether flight mode is currently enabled.
    pub is_flying: bool,
    /// Tunable locomotion and camera settings.
    pub config: ControllerConfig,
    /// Remembers third-person boom distance across manual first-person toggles.
    saved_third_person_boom: f32,
}

impl SphericalController {
    /// Creates a new controller at `position` with default third-person camera
    /// boom (`5.0` m) and configuration.
    pub fn new(position: Vec3) -> Self {
        Self::with_config(position, ControllerConfig::default())
    }

    /// Creates a new controller with explicit [`ControllerConfig`].
    pub fn with_config(position: Vec3, config: ControllerConfig) -> Self {
        let initial_boom = 5.0_f32.clamp(config.min_boom_distance, config.max_boom_distance);
        Self {
            position,
            velocity: Vec3::ZERO,
            orientation: Quat::IDENTITY,
            cam_pitch: 0.0,
            target_boom_distance: initial_boom,
            current_boom_distance: initial_boom,
            camera_mode: if initial_boom < config.first_person_threshold {
                CameraMode::FirstPerson
            } else {
                CameraMode::ThirdPerson
            },
            orbit_yaw: 0.0,
            orbit_pitch: 0.0,
            is_grounded: false,
            ground_normal: None,
            is_flying: false,
            config,
            saved_third_person_boom: initial_boom.max(config.first_person_threshold + 1.0),
        }
    }

    /// Returns the active [`LocomotionMode`] for a given [`MoveStance`].
    #[inline]
    pub fn locomotion_mode(&self, stance: MoveStance) -> LocomotionMode {
        if self.is_flying {
            LocomotionMode::Flying
        } else {
            match stance {
                MoveStance::Walk => LocomotionMode::Walk,
                MoveStance::Run => LocomotionMode::Run,
                MoveStance::Crouch => LocomotionMode::Crouch,
            }
        }
    }

    /// Advances character orientation, locomotion, ground contact, and
    /// collision-aware camera state by `dt` seconds.
    pub fn update(
        &mut self,
        manifold: ManifoldUp,
        input: &ControllerInput,
        physics: &impl PhysicsQuery,
        dt: f32,
    ) -> CameraPose {
        let target_up = manifold.up(self.position);

        // Guard against zero or non-finite time steps.
        if !dt.is_finite() || dt <= 0.0 {
            return self.compute_camera_pose(target_up, input.move_stance, physics, 0.0);
        }

        // 1. Parallel transport: align current up to target up without pole flips.
        let current_up = self.orientation * Vec3::Y;
        let align_rot = Quat::from_rotation_arc(current_up, target_up);
        let base_rot = (align_rot * self.orientation).normalize();

        // 2. Apply look input (either character yaw/pitch or free-orbit offset).
        if input.free_orbit_held {
            self.orientation = base_rot;
            self.orbit_yaw -= input.look_delta.x;
            self.orbit_pitch =
                (self.orbit_pitch - input.look_delta.y).clamp(-PITCH_LIMIT_RAD, PITCH_LIMIT_RAD);
        } else {
            let yaw_rot = Quat::from_axis_angle(target_up, -input.look_delta.x);
            self.orientation = (yaw_rot * base_rot).normalize();
            self.cam_pitch =
                (self.cam_pitch - input.look_delta.y).clamp(-PITCH_LIMIT_RAD, PITCH_LIMIT_RAD);

            // Smoothly decay free-orbit offset back to zero after release.
            let decay = (-self.config.orbit_reset_rate * dt).exp();
            self.orbit_yaw *= decay;
            self.orbit_pitch *= decay;
            if self.orbit_yaw.abs() < ORBIT_SNAP_EPSILON {
                self.orbit_yaw = 0.0;
            }
            if self.orbit_pitch.abs() < ORBIT_SNAP_EPSILON {
                self.orbit_pitch = 0.0;
            }
        }

        // 3. Flight mode toggle.
        if input.toggle_fly {
            self.is_flying = !self.is_flying;
        }

        // 4. Tangent-plane movement, ground checks, jump, and fly integration.
        let forward = self.orientation * Vec3::NEG_Z;
        let right = self.orientation * Vec3::X;
        let wish_dir =
            (right * input.move_input.x + forward * input.move_input.y).normalize_or_zero();

        if self.is_flying {
            self.is_grounded = false;
            self.ground_normal = None;
            let horizontal = wish_dir * self.config.fly_speed;
            let vertical =
                target_up * (input.vertical_input.clamp(-1.0, 1.0) * self.config.fly_speed);
            self.velocity = horizontal + vertical;
            self.position += self.velocity * dt;
        } else {
            let move_speed = match input.move_stance {
                MoveStance::Walk => self.config.walk_speed,
                MoveStance::Run => self.config.run_speed,
                MoveStance::Crouch => self.config.crouch_speed,
            };

            let mut radial_speed = self.velocity.dot(target_up);
            let probe_origin = self.position + target_up * self.config.ground_probe_offset;
            let probe_max = self.config.ground_probe_offset + self.config.ground_probe_distance;
            let ground_hit = physics.ground_cast(probe_origin, -target_up, probe_max);

            let max_slope_cos = self.config.max_slope_angle_rad.cos();
            let mut wish_vel = wish_dir * move_speed;

            self.is_grounded = false;
            self.ground_normal = None;

            if let Some(hit) = ground_hit {
                let hit_normal = hit.normal.normalize_or(target_up);
                self.ground_normal = Some(hit_normal);
                let slope_dot = hit_normal.dot(target_up);

                if slope_dot >= max_slope_cos {
                    // Walkable surface: ground only when not ascending from a jump.
                    if radial_speed <= 0.0 {
                        self.is_grounded = true;
                        radial_speed = 0.0;
                        // Project tangent movement onto the walkable slope plane.
                        let projected = wish_vel - hit_normal * wish_vel.dot(hit_normal);
                        if wish_vel.length_squared() > 1e-6 {
                            wish_vel = projected.normalize_or_zero() * move_speed;
                        }
                    }
                } else {
                    // Steep slope: slide laterally/downward instead of launching upward.
                    let into_slope = wish_vel.dot(hit_normal);
                    if into_slope < 0.0 {
                        wish_vel -= hit_normal * into_slope;
                    }
                    let upward = wish_vel.dot(target_up);
                    if upward > 0.0 {
                        wish_vel -= target_up * upward;
                    }
                }
            }

            if self.is_grounded && input.jump_pressed {
                radial_speed = self.config.jump_speed;
                self.is_grounded = false;
            } else if !self.is_grounded {
                radial_speed =
                    (radial_speed - self.config.gravity * dt).max(-self.config.max_fall_speed);
            }

            self.velocity = wish_vel + target_up * radial_speed;
            self.position += self.velocity * dt;
        }

        // 5. Camera zoom, mode switching, collision pull-in, and smooth recovery.
        self.update_camera_mode_and_zoom(input);

        // Recompute local up at the updated position for camera framing.
        let post_up = manifold.up(self.position);
        self.compute_camera_pose(post_up, input.move_stance, physics, dt)
    }

    fn update_camera_mode_and_zoom(&mut self, input: &ControllerInput) {
        if input.toggle_first_person {
            match self.camera_mode {
                CameraMode::ThirdPerson => {
                    let restore_min = self.config.first_person_threshold.max(0.5);
                    self.saved_third_person_boom = self.target_boom_distance.max(restore_min);
                    self.camera_mode = CameraMode::FirstPerson;
                }
                CameraMode::FirstPerson => {
                    self.camera_mode = CameraMode::ThirdPerson;
                    let min_restore = self.config.first_person_threshold.max(0.5);
                    self.target_boom_distance = self
                        .saved_third_person_boom
                        .max(min_restore)
                        .clamp(self.config.min_boom_distance, self.config.max_boom_distance);
                }
            }
        }

        if input.zoom_delta != 0.0 && input.zoom_delta.is_finite() {
            if self.camera_mode == CameraMode::FirstPerson && input.zoom_delta > 0.0 {
                let next_boom = (self.target_boom_distance + input.zoom_delta)
                    .max(self.config.first_person_threshold)
                    .clamp(self.config.min_boom_distance, self.config.max_boom_distance);
                self.target_boom_distance = next_boom;
                self.camera_mode = CameraMode::ThirdPerson;
            } else {
                self.target_boom_distance = (self.target_boom_distance + input.zoom_delta)
                    .clamp(self.config.min_boom_distance, self.config.max_boom_distance);
                if self.target_boom_distance < self.config.first_person_threshold {
                    self.camera_mode = CameraMode::FirstPerson;
                }
            }
        }
    }

    fn compute_camera_pose(
        &mut self,
        target_up: Vec3,
        stance: MoveStance,
        physics: &impl PhysicsQuery,
        dt: f32,
    ) -> CameraPose {
        let orbit_yaw_rot = Quat::from_axis_angle(target_up, self.orbit_yaw);
        let total_pitch =
            (self.cam_pitch + self.orbit_pitch).clamp(-PITCH_LIMIT_RAD, PITCH_LIMIT_RAD);
        let cam_rot =
            (orbit_yaw_rot * self.orientation * Quat::from_axis_angle(Vec3::X, total_pitch))
                .normalize();

        let active_eye_height = if !self.is_flying && stance == MoveStance::Crouch {
            self.config.crouch_eye_height
        } else {
            self.config.eye_height
        };
        let eye_pos = self.position + target_up * active_eye_height;

        if self.camera_mode == CameraMode::FirstPerson {
            self.current_boom_distance = 0.0;
            return CameraPose {
                position: eye_pos,
                rotation: cam_rot,
                mode: CameraMode::FirstPerson,
                boom_distance: 0.0,
            };
        }

        let boom_dir = (cam_rot * Vec3::Z).normalize_or(Vec3::Z);
        let mut desired_boom = self.target_boom_distance;
        let mut hit_closer = false;

        if desired_boom > 0.0 {
            if let Some(hit) = physics.sphere_cast(
                eye_pos,
                boom_dir,
                self.config.camera_probe_radius,
                desired_boom,
            ) {
                let safe_dist = if hit.distance <= self.config.skin_margin {
                    0.0
                } else {
                    (hit.distance - self.config.skin_margin).max(0.0)
                };
                if safe_dist < desired_boom {
                    desired_boom = safe_dist;
                    hit_closer = true;
                }
            }
        }

        if hit_closer && desired_boom <= self.current_boom_distance {
            // Pull inward immediately to prevent clipping through walls.
            self.current_boom_distance = desired_boom;
        } else if dt > 0.0 {
            // Ease smoothly when recovering boom distance or zooming out.
            let alpha = 1.0 - (-self.config.boom_recovery_rate * dt).exp();
            self.current_boom_distance += (desired_boom - self.current_boom_distance) * alpha;
        } else {
            self.current_boom_distance = desired_boom;
        }

        let effective_mode = if self.current_boom_distance == 0.0 {
            CameraMode::FirstPerson
        } else {
            CameraMode::ThirdPerson
        };

        let cam_pos = eye_pos + boom_dir * self.current_boom_distance;
        CameraPose {
            position: cam_pos,
            rotation: cam_rot,
            mode: effective_mode,
            boom_distance: self.current_boom_distance,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockPhysics {
        sphere_hit: Option<CastHit>,
        ground_hit: Option<CastHit>,
    }

    impl MockPhysics {
        fn with_wall(distance: f32) -> Self {
            Self {
                sphere_hit: Some(CastHit {
                    distance,
                    normal: Vec3::NEG_Z,
                }),
                ground_hit: None,
            }
        }

        fn with_ground(distance: f32, normal: Vec3) -> Self {
            Self {
                sphere_hit: None,
                ground_hit: Some(CastHit { distance, normal }),
            }
        }
    }

    impl PhysicsQuery for MockPhysics {
        fn sphere_cast(
            &self,
            _origin: Vec3,
            _direction: Vec3,
            _radius: f32,
            max_distance: f32,
        ) -> Option<CastHit> {
            self.sphere_hit.filter(|h| h.distance <= max_distance)
        }

        fn ground_cast(
            &self,
            _origin: Vec3,
            _direction: Vec3,
            max_distance: f32,
        ) -> Option<CastHit> {
            self.ground_hit.filter(|h| h.distance <= max_distance)
        }
    }

    fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn camera_pulls_in_against_wall_and_recovers_smoothly() {
        let mut ctrl = SphericalController::new(Vec3::new(0.0, 64.0, 0.0));
        let manifold = ManifoldUp::sphere(Vec3::ZERO);
        let input = ControllerInput::default();

        // Wall 2.0 m behind eye should pull boom immediately to 2.0 - skin_margin.
        let wall_physics = MockPhysics::with_wall(2.0);
        let pose = ctrl.update(manifold, &input, &wall_physics, 1.0 / 60.0);
        let expected = 2.0 - ctrl.config.skin_margin;
        assert!(
            approx_eq(ctrl.current_boom_distance, expected, 1e-4),
            "expected boom {}, got {}",
            expected,
            ctrl.current_boom_distance
        );
        assert!(approx_eq(pose.boom_distance, expected, 1e-4));
        assert_eq!(pose.mode, CameraMode::ThirdPerson);

        // Once unobstructed, boom should ease back smoothly rather than snapping in one frame.
        let pose_next = ctrl.update(manifold, &input, &NoPhysics, 1.0 / 60.0);
        assert!(pose_next.boom_distance > expected);
        assert!(pose_next.boom_distance < ctrl.target_boom_distance);

        // After enough frames, boom converges close to target_boom_distance.
        for _ in 0..120 {
            ctrl.update(manifold, &input, &NoPhysics, 1.0 / 60.0);
        }
        assert!(approx_eq(
            ctrl.current_boom_distance,
            ctrl.target_boom_distance,
            1e-2
        ));
    }

    #[test]
    fn tight_corner_within_skin_margin_clamps_boom_to_zero() {
        let mut ctrl = SphericalController::new(Vec3::new(0.0, 64.0, 0.0));
        let manifold = ManifoldUp::sphere(Vec3::ZERO);
        let input = ControllerInput::default();

        // Hit closer than skin_margin (0.15 m) clamps boom to 0.0 (first-person view)
        // while preserving target_boom_distance for recovery.
        let tight_corner = MockPhysics::with_wall(0.10);
        let pose = ctrl.update(manifold, &input, &tight_corner, 1.0 / 60.0);
        assert_eq!(ctrl.current_boom_distance, 0.0);
        assert_eq!(pose.boom_distance, 0.0);
        assert_eq!(pose.mode, CameraMode::FirstPerson);
        assert!(approx_eq(ctrl.target_boom_distance, 5.0, 1e-4));
    }

    #[test]
    fn zoom_clamping_and_first_person_threshold_switch() {
        let mut ctrl = SphericalController::new(Vec3::new(0.0, 64.0, 0.0));
        let manifold = ManifoldUp::sphere(Vec3::ZERO);

        // Zooming out past max_boom_distance clamps to max_boom_distance.
        let zoom_out = ControllerInput {
            zoom_delta: 100.0,
            ..Default::default()
        };
        ctrl.update(manifold, &zoom_out, &NoPhysics, 1.0 / 60.0);
        assert!(approx_eq(
            ctrl.target_boom_distance,
            ctrl.config.max_boom_distance,
            1e-4
        ));
        assert_eq!(ctrl.camera_mode, CameraMode::ThirdPerson);

        // Zooming in below 0.4 m switches to FirstPerson and clamps at min_boom_distance.
        let zoom_in = ControllerInput {
            zoom_delta: -25.0,
            ..Default::default()
        };
        let pose = ctrl.update(manifold, &zoom_in, &NoPhysics, 1.0 / 60.0);
        assert!(approx_eq(
            ctrl.target_boom_distance,
            ctrl.config.min_boom_distance,
            1e-4
        ));
        assert_eq!(ctrl.camera_mode, CameraMode::FirstPerson);
        assert_eq!(pose.mode, CameraMode::FirstPerson);
        assert_eq!(pose.boom_distance, 0.0);

        // Zooming back out exits FirstPerson cleanly.
        let zoom_back_out = ControllerInput {
            zoom_delta: 1.0,
            ..Default::default()
        };
        let pose_out = ctrl.update(manifold, &zoom_back_out, &NoPhysics, 1.0 / 60.0);
        assert_eq!(ctrl.camera_mode, CameraMode::ThirdPerson);
        assert!(ctrl.target_boom_distance >= ctrl.config.first_person_threshold);
        assert_eq!(pose_out.mode, CameraMode::ThirdPerson);
    }

    #[test]
    fn first_person_toggle_restores_third_person_boom() {
        let mut ctrl = SphericalController::new(Vec3::new(0.0, 64.0, 0.0));
        let manifold = ManifoldUp::sphere(Vec3::ZERO);

        let toggle = ControllerInput {
            toggle_first_person: true,
            ..Default::default()
        };
        let pose_fp = ctrl.update(manifold, &toggle, &NoPhysics, 1.0 / 60.0);
        assert_eq!(ctrl.camera_mode, CameraMode::FirstPerson);
        assert_eq!(pose_fp.boom_distance, 0.0);

        let pose_tp = ctrl.update(manifold, &toggle, &NoPhysics, 1.0 / 60.0);
        assert_eq!(ctrl.camera_mode, CameraMode::ThirdPerson);
        assert!(approx_eq(ctrl.target_boom_distance, 5.0, 1e-4));
        assert!(pose_tp.boom_distance > 0.0);
    }

    #[test]
    fn free_orbit_decouples_from_character_and_resets_smoothly() {
        let mut ctrl = SphericalController::new(Vec3::new(0.0, 64.0, 0.0));
        let manifold = ManifoldUp::sphere(Vec3::ZERO);
        let initial_orientation = ctrl.orientation;

        let orbit_input = ControllerInput {
            free_orbit_held: true,
            look_delta: Vec2::new(0.5, 0.2),
            ..Default::default()
        };
        ctrl.update(manifold, &orbit_input, &NoPhysics, 1.0 / 60.0);
        assert_eq!(ctrl.orientation, initial_orientation);
        assert!(approx_eq(ctrl.orbit_yaw, -0.5, 1e-4));
        assert!(approx_eq(ctrl.orbit_pitch, -0.2, 1e-4));

        // Release free orbit: yaw and pitch decay smoothly toward zero.
        let release = ControllerInput::default();
        ctrl.update(manifold, &release, &NoPhysics, 0.1);
        assert!(ctrl.orbit_yaw.abs() < 0.5 && ctrl.orbit_yaw.abs() > 0.0);
        assert!(ctrl.orbit_pitch.abs() < 0.2 && ctrl.orbit_pitch.abs() > 0.0);

        for _ in 0..120 {
            ctrl.update(manifold, &release, &NoPhysics, 0.05);
        }
        assert_eq!(ctrl.orbit_yaw, 0.0);
        assert_eq!(ctrl.orbit_pitch, 0.0);
    }

    #[test]
    fn walkable_slope_grounding_stops_downward_drift() {
        let mut ctrl = SphericalController::new(Vec3::new(0.0, 64.0, 0.0));
        ctrl.velocity = Vec3::new(0.0, -5.0, 0.0);
        let manifold = ManifoldUp::sphere(Vec3::ZERO);

        // 20-degree slope is walkable (<= 45 degrees).
        let angle = 20.0_f32.to_radians();
        let slope_normal = Vec3::new(angle.sin(), angle.cos(), 0.0);
        let ground = MockPhysics::with_ground(0.1, slope_normal);

        ctrl.update(manifold, &ControllerInput::default(), &ground, 1.0 / 60.0);
        assert!(ctrl.is_grounded);
        assert!(approx_eq(ctrl.velocity.y, 0.0, 1e-5));
        assert!(approx_eq(ctrl.position.y, 64.0, 1e-5));
    }

    #[test]
    fn steep_slope_slides_without_launching_upward() {
        let mut ctrl = SphericalController::new(Vec3::new(0.0, 64.0, 0.0));
        let manifold = ManifoldUp::sphere(Vec3::ZERO);

        // 70-degree slope is steeper than 45-degree max_slope_angle_rad.
        let angle = 70.0_f32.to_radians();
        let steep_normal = Vec3::new(-angle.sin(), angle.cos(), 0.0);
        let steep = MockPhysics::with_ground(0.1, steep_normal);

        // Pushing straight into the steep slope (+X) must not ground or launch upward.
        let push_into_slope = ControllerInput {
            move_input: Vec2::new(1.0, 0.0),
            ..Default::default()
        };
        ctrl.update(manifold, &push_into_slope, &steep, 1.0 / 60.0);
        assert!(!ctrl.is_grounded);
        assert!(
            ctrl.velocity.y <= 0.0,
            "steep slope should not launch upward, got vy={}",
            ctrl.velocity.y
        );
    }

    #[test]
    fn jump_impulse_applies_only_when_grounded() {
        let mut ctrl = SphericalController::new(Vec3::new(0.0, 64.0, 0.0));
        let manifold = ManifoldUp::sphere(Vec3::ZERO);
        let flat_ground = MockPhysics::with_ground(0.1, Vec3::Y);

        let jump = ControllerInput {
            jump_pressed: true,
            ..Default::default()
        };
        ctrl.update(manifold, &jump, &flat_ground, 1.0 / 60.0);
        assert!(!ctrl.is_grounded);
        assert!(approx_eq(ctrl.velocity.y, ctrl.config.jump_speed, 1e-4));

        // Pressing jump again while airborne must not re-apply jump_speed.
        let vy_before = ctrl.velocity.y;
        ctrl.update(manifold, &jump, &NoPhysics, 1.0 / 60.0);
        assert!(ctrl.velocity.y < vy_before);
    }

    #[test]
    fn fall_speed_clamps_to_terminal_velocity() {
        let mut ctrl = SphericalController::new(Vec3::new(0.0, 500.0, 0.0));
        let manifold = ManifoldUp::sphere(Vec3::ZERO);
        let input = ControllerInput::default();

        // Simulate 10 seconds of free fall.
        for _ in 0..600 {
            ctrl.update(manifold, &input, &NoPhysics, 1.0 / 60.0);
        }
        let up = manifold.up(ctrl.position);
        let radial_vel = ctrl.velocity.dot(up);
        assert!(
            approx_eq(radial_vel, -ctrl.config.max_fall_speed, 1e-3),
            "expected terminal velocity -{}, got {}",
            ctrl.config.max_fall_speed,
            radial_vel
        );
    }

    #[test]
    fn speed_stances_and_fly_mode_controls() {
        let manifold = ManifoldUp::sphere(Vec3::ZERO);
        let ground = MockPhysics::with_ground(0.1, Vec3::Y);

        for (stance, expected_speed) in [
            (MoveStance::Walk, 4.0),
            (MoveStance::Run, 8.0),
            (MoveStance::Crouch, 2.0),
        ] {
            let mut ctrl = SphericalController::new(Vec3::new(0.0, 64.0, 0.0));
            let input = ControllerInput {
                move_input: Vec2::new(0.0, 1.0),
                move_stance: stance,
                ..Default::default()
            };
            ctrl.update(manifold, &input, &ground, 1.0 / 60.0);
            assert!(approx_eq(ctrl.velocity.length(), expected_speed, 1e-3));
        }

        // Toggle fly mode and ascend with vertical_input = +1.0.
        let mut fly_ctrl = SphericalController::new(Vec3::new(0.0, 64.0, 0.0));
        let fly_input = ControllerInput {
            toggle_fly: true,
            vertical_input: 1.0,
            ..Default::default()
        };
        fly_ctrl.update(manifold, &fly_input, &NoPhysics, 1.0 / 60.0);
        assert!(fly_ctrl.is_flying);
        assert_eq!(
            fly_ctrl.locomotion_mode(MoveStance::Run),
            LocomotionMode::Flying
        );
        assert!(approx_eq(
            fly_ctrl.velocity.y,
            fly_ctrl.config.fly_speed,
            1e-4
        ));
        assert!(fly_ctrl.position.y > 64.0);
    }

    #[test]
    fn ring_world_up_vectors_and_sphere_center_fallback() {
        // Sphere center fallback to Vec3::Y when position == planet_center.
        let sphere = ManifoldUp::sphere(Vec3::new(10.0, 20.0, 30.0));
        assert_eq!(sphere.up(Vec3::new(10.0, 20.0, 30.0)), Vec3::Y);

        // RingWorld points radially inward on the XZ plane.
        let ring = ManifoldUp::ring_world(Vec3::ZERO);
        assert_eq!(
            ring.up(Vec3::new(100.0, 5.0, 0.0)),
            Vec3::new(-1.0, 0.0, 0.0)
        );
        assert_eq!(
            ring.up(Vec3::new(0.0, -3.0, -100.0)),
            Vec3::new(0.0, 0.0, 1.0)
        );
        // On central axis, falls back to Vec3::X.
        assert_eq!(ring.up(Vec3::new(0.0, 42.0, 0.0)), Vec3::X);

        // Verify ring-world gravity pulls outward (along -target_up = +X at x=100).
        let mut ctrl = SphericalController::new(Vec3::new(100.0, 0.0, 0.0));
        ctrl.update(ring, &ControllerInput::default(), &NoPhysics, 0.1);
        assert!(ctrl.velocity.x > 0.0);
        assert!(ctrl.orientation.is_finite());
    }

    #[test]
    fn parallel_transport_over_pole_stays_finite() {
        let mut ctrl = SphericalController::new(Vec3::new(0.0, 64.0, 0.0));
        let manifold = ManifoldUp::sphere(Vec3::ZERO);
        let ground = MockPhysics::with_ground(0.1, Vec3::Y);

        // Walk forward continuously over the north pole and verify orientation remains finite.
        let walk_fwd = ControllerInput {
            move_input: Vec2::new(0.0, 1.0),
            ..Default::default()
        };
        for _ in 0..60 {
            let pose = ctrl.update(manifold, &walk_fwd, &ground, 1.0 / 30.0);
            assert!(ctrl.orientation.is_finite());
            assert!(pose.position.is_finite());
            assert!(pose.rotation.is_finite());
        }
    }
}

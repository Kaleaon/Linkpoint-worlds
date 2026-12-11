//! Spherical gravity, parallel-transport orientation alignment, and
//! gimbal-free third-person orbit camera controller.
//!
//! Walking across the North `(0, +R, 0)` and South `(0, -R, 0)` poles uses
//! incremental shortest-arc parallel transport (`Quat::from_rotation_arc`),
//! avoiding Euler-angle gimbal lock and 180-degree camera inversions.

use bevy::math::{Quat, Vec2, Vec3};

/// Clamped orbit camera pitch limit in radians (~80 degrees).
pub const MAX_CAM_PITCH: f32 = 1.4;

/// Local tangent-space movement & gimbal-free camera controller for a sphere.
#[derive(Debug, Clone)]
pub struct SphericalController {
    pub position: Vec3,
    pub velocity: Vec3,
    /// Parallel-transported character frame (`+Y` = local surface normal, `-Z` = forward).
    pub orientation: Quat,
    /// Clamped pitch in radians `[-1.4, 1.4]`.
    pub cam_pitch: f32,
    /// Local gravity magnitude (m/s^2).
    pub gravity: f32,
    /// Tangent-plane walking speed (m/s).
    pub move_speed: f32,
    /// Radial jump impulse speed (m/s).
    pub jump_speed: f32,
    /// Eye height above character origin (m).
    pub eye_height: f32,
    /// Third-person camera boom distance behind character (m).
    pub boom_distance: f32,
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

impl SphericalController {
    pub fn new(start_pos: Vec3, planet_center: Vec3) -> Self {
        let up = (start_pos - planet_center).normalize_or(Vec3::Y);
        let orientation = Quat::from_rotation_arc(Vec3::Y, up).normalize();
        Self {
            position: start_pos,
            velocity: Vec3::ZERO,
            orientation,
            cam_pitch: -0.25,
            gravity: 16.0,
            move_speed: 8.5,
            jump_speed: 7.5,
            eye_height: 1.5,
            boom_distance: 6.0,
        }
    }

    /// Computes local up vector from planet center to `position`.
    #[inline]
    pub fn local_up(&self, planet_center: Vec3) -> Vec3 {
        (self.position - planet_center).normalize_or(Vec3::Y)
    }

    /// Aligns character orientation to the new local surface normal using
    /// parallel transport and applies yaw around `target_up`.
    pub fn align_and_yaw(&mut self, planet_center: Vec3, yaw_delta: f32) -> Vec3 {
        let target_up = self.local_up(planet_center);
        let current_up = self.orientation * Vec3::Y;
        let align_rot = Quat::from_rotation_arc(current_up, target_up);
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
        self.cam_pitch = (self.cam_pitch - pitch_delta).clamp(-MAX_CAM_PITCH, MAX_CAM_PITCH);
        let cam_rot =
            (self.orientation * Quat::from_axis_angle(Vec3::X, self.cam_pitch)).normalize();
        let cam_pos =
            self.position + (target_up * self.eye_height) + (cam_rot * Vec3::Z) * self.boom_distance;
        (cam_pos, cam_rot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_360_loop_across_both_poles_has_no_gimbal_lock_or_flip() {
        let radius = 32.0_f32;
        let center = Vec3::ZERO;
        // Start on the equator at +Z and walk straight forward (-Z -> over North Pole -> -Z -> South Pole -> +Z).
        let mut ctrl = SphericalController::new(Vec3::new(0.0, 0.0, radius), center);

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
        let mut ctrl = SphericalController::new(Vec3::new(0.0, 32.0, 0.0), Vec3::ZERO);
        let up = ctrl.local_up(Vec3::ZERO);
        ctrl.compute_camera(up, -100.0);
        assert!((ctrl.cam_pitch - MAX_CAM_PITCH).abs() < 1e-5);
        ctrl.compute_camera(up, 100.0);
        assert!((ctrl.cam_pitch + MAX_CAM_PITCH).abs() < 1e-5);
    }
}

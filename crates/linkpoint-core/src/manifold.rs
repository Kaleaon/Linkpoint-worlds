use glam::{Quat, Vec2, Vec3};
use serde::{Deserialize, Serialize};

/// Supported world manifold geometries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ManifoldKind {
    Sphere,
    Ring,
    Flat,
}

impl ManifoldKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Sphere => "sphere",
            Self::Ring => "ring",
            Self::Flat => "flat",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "sphere" => Some(Self::Sphere),
            "ring" => Some(Self::Ring),
            "flat" => Some(Self::Flat),
            _ => None,
        }
    }
}

/// Output camera transform computed by the gimbal-free orbit boom.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraTransform {
    pub position: Vec3,
    pub rotation: Quat,
}

/// Parallel-transported character controller for spherical, ring, and flat manifolds.
///
/// Uses shortest-arc quaternion alignment so walking over poles never causes
/// gimbal lock or 180-degree camera flips.
#[derive(Debug, Clone, Copy)]
pub struct SphericalController {
    pub manifold: ManifoldKind,
    pub position: Vec3,
    pub velocity: Vec3,
    pub orientation: Quat,
    /// Clamped pitch in radians `[-1.4, 1.4]`.
    pub cam_pitch: f32,
    pub gravity: f32,
    pub move_speed: f32,
    pub eye_height: f32,
    pub boom_distance: f32,
}

impl SphericalController {
    pub fn new(manifold: ManifoldKind, spawn_position: Vec3) -> Self {
        let mut controller = Self {
            manifold,
            position: spawn_position,
            velocity: Vec3::ZERO,
            orientation: Quat::IDENTITY,
            cam_pitch: 0.0,
            gravity: 9.81,
            move_speed: 8.0,
            eye_height: 1.6,
            boom_distance: 5.0,
        };
        let up = controller.local_up(Vec3::ZERO);
        controller.orientation = Quat::from_rotation_arc(Vec3::Y, up).normalize();
        controller
    }

    /// Computes the local surface "up" vector for the configured manifold.
    pub fn local_up(&self, manifold_center: Vec3) -> Vec3 {
        match self.manifold {
            ManifoldKind::Sphere => (self.position - manifold_center).normalize_or(Vec3::Y),
            ManifoldKind::Ring => {
                let offset = self.position - manifold_center;
                let radial_xz = Vec3::new(offset.x, 0.0, offset.z);
                (-radial_xz).normalize_or(Vec3::X)
            }
            ManifoldKind::Flat => Vec3::Y,
        }
    }

    /// Advances the controller by `dt` seconds and returns the gimbal-free third-person camera transform.
    ///
    /// - `move_input`: `x` = strafe `(-1..1)`, `y` = forward `(-1..1)`
    /// - `look_delta`: `x` = yaw delta (rad), `y` = pitch delta (rad)
    pub fn update(
        &mut self,
        manifold_center: Vec3,
        move_input: Vec2,
        look_delta: Vec2,
        dt: f32,
    ) -> CameraTransform {
        // 1. Compute local up vector from manifold geometry
        let target_up = self.local_up(manifold_center);

        // 2. Parallel transport: align current up to target up without pole flips
        let current_up = self.orientation * Vec3::Y;
        let align_rot = Quat::from_rotation_arc(current_up, target_up);
        let base_rot = (align_rot * self.orientation).normalize();

        // 3. Apply yaw around the new local up axis
        let yaw_rot = Quat::from_axis_angle(target_up, -look_delta.x);
        self.orientation = (yaw_rot * base_rot).normalize();

        // 4. Tangent-plane movement (preserving radial velocity for gravity/jumps)
        let forward = self.orientation * Vec3::NEG_Z;
        let right = self.orientation * Vec3::X;

        let wish_dir = (right * move_input.x + forward * move_input.y).normalize_or_zero();
        let radial_vel = target_up * self.velocity.dot(target_up);
        let gravity_step = -target_up * self.gravity * dt;

        self.velocity = (wish_dir * self.move_speed) + radial_vel + gravity_step;
        self.position += self.velocity * dt;

        // 5. Camera orientation & third-person boom position
        self.cam_pitch = (self.cam_pitch - look_delta.y).clamp(-1.4, 1.4);
        let cam_rot =
            (self.orientation * Quat::from_axis_angle(Vec3::X, self.cam_pitch)).normalize();

        let cam_pos = self.position
            + (target_up * self.eye_height)
            + (cam_rot * Vec3::Z) * self.boom_distance;

        CameraTransform {
            position: cam_pos,
            rotation: cam_rot,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sphere_pole_traversal_preserves_smooth_orientation() {
        let radius = 64.0_f32;
        let mut ctrl = SphericalController::new(ManifoldKind::Sphere, Vec3::new(0.0, 0.0, radius));
        ctrl.gravity = 0.0; // Stay on orbital shell while testing pure parallel transport

        let mut prev_forward = ctrl.orientation * Vec3::NEG_Z;
        for _ in 0..400 {
            let cam = ctrl.update(Vec3::ZERO, Vec2::new(0.0, 1.0), Vec2::ZERO, 0.05);
            ctrl.position = ctrl.position.normalize() * radius;
            let curr_forward = ctrl.orientation * Vec3::NEG_Z;
            // No sudden 180-degree flip across the north/south poles
            assert!(
                prev_forward.dot(curr_forward) > 0.9,
                "orientation flipped: dot={}",
                prev_forward.dot(curr_forward)
            );
            assert!(cam.position.is_finite());
            assert!(cam.rotation.is_normalized());
            prev_forward = curr_forward;
        }
    }

    #[test]
    fn ring_world_up_points_inward_on_xz_plane() {
        let ctrl = SphericalController::new(ManifoldKind::Ring, Vec3::new(100.0, 5.0, 0.0));
        let up = ctrl.local_up(Vec3::ZERO);
        assert!((up - Vec3::NEG_X).length() < 1e-5);
    }

    #[test]
    fn camera_pitch_is_clamped() {
        let mut ctrl = SphericalController::new(ManifoldKind::Sphere, Vec3::new(0.0, 64.0, 0.0));
        ctrl.update(Vec3::ZERO, Vec2::ZERO, Vec2::new(0.0, -10.0), 0.016);
        assert!((ctrl.cam_pitch - 1.4).abs() < 1e-6);
        ctrl.update(Vec3::ZERO, Vec2::ZERO, Vec2::new(0.0, 20.0), 0.016);
        assert!((ctrl.cam_pitch + 1.4).abs() < 1e-6);
    }
}

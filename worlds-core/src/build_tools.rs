//! Engine-agnostic 3D transform gizmo math, snapping, ray picking, and Object Inspector state
//! for Linkpoint Worlds shells.

use glam::{EulerRot, Quat, Vec3};
use loro::TreeID;

use crate::world_doc::{clamp_prop_scale, SceneProp};

/// Default translation snap increment (meters).
pub const DEFAULT_SNAP_GRID_M: f32 = 0.5;
/// Default rotation snap increment (degrees).
pub const DEFAULT_SNAP_ANGLE_DEG: f32 = 15.0;
/// Default scale snap increment (meters).
pub const DEFAULT_SNAP_SCALE_STEP: f32 = 0.25;

/// Preset RGBA color swatches displayed in the Object Inspector palette.
pub const COLOR_PALETTE: &[(&str, [f32; 4])] = &[
    ("Coral", [0.92, 0.45, 0.24, 1.0]),
    ("Cyan", [0.24, 0.78, 0.88, 1.0]),
    ("Gold", [0.85, 0.76, 0.28, 1.0]),
    ("Emerald", [0.22, 0.80, 0.48, 1.0]),
    ("Crimson", [0.88, 0.24, 0.30, 1.0]),
    ("Violet", [0.64, 0.36, 0.90, 1.0]),
    ("Stone", [0.86, 0.88, 0.92, 1.0]),
    ("Slate", [0.26, 0.30, 0.38, 1.0]),
];

/// A 3D picking ray with an origin and unit direction vector.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PickRay {
    pub origin: Vec3,
    pub direction: Vec3,
}

impl PickRay {
    pub fn new(origin: Vec3, direction: Vec3) -> Self {
        Self {
            origin,
            direction: direction.normalize_or(Vec3::NEG_Z),
        }
    }
}

/// Active 3D transform gizmo mode (`G` Translate, `R` Rotate, `S` Scale).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GizmoMode {
    #[default]
    Translate,
    Rotate,
    Scale,
}

impl GizmoMode {
    pub fn label(self) -> &'static str {
        match self {
            GizmoMode::Translate => "Translate (G)",
            GizmoMode::Rotate => "Rotate (R)",
            GizmoMode::Scale => "Scale (S)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            GizmoMode::Translate => "Move",
            GizmoMode::Rotate => "Rotate",
            GizmoMode::Scale => "Scale",
        }
    }
}

/// Interactive axis handle on the 3D transform gizmo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GizmoAxis {
    X,
    Y,
    Z,
}

impl GizmoAxis {
    pub const ALL: [GizmoAxis; 3] = [GizmoAxis::X, GizmoAxis::Y, GizmoAxis::Z];

    pub fn index(self) -> usize {
        match self {
            GizmoAxis::X => 0,
            GizmoAxis::Y => 1,
            GizmoAxis::Z => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            GizmoAxis::X => "X",
            GizmoAxis::Y => "Y",
            GizmoAxis::Z => "Z",
        }
    }

    pub fn base_color_rgba(self) -> [f32; 4] {
        match self {
            GizmoAxis::X => [0.96, 0.28, 0.28, 1.0],
            GizmoAxis::Y => [0.28, 0.92, 0.40, 1.0],
            GizmoAxis::Z => [0.30, 0.56, 0.98, 1.0],
        }
    }
}

/// Snapshot of an in-progress gizmo pointer drag, committed to `WorldDoc` as one
/// grouped undo transaction on pointer release.
#[derive(Debug, Clone)]
pub struct GizmoDragState {
    pub prop_id: TreeID,
    pub mode: GizmoMode,
    pub axis: GizmoAxis,
    pub axis_dir: Vec3,
    pub initial_pos: Vec3,
    pub initial_rot: Quat,
    pub initial_scale: Vec3,
    pub current_pos: Vec3,
    pub current_rot: Quat,
    pub current_scale: Vec3,
    /// Initial projection parameter along `axis_dir` (Translate / Scale).
    pub start_axis_param: f32,
    /// Initial unit vector in the rotation plane (Rotate).
    pub start_ring_vec: Vec3,
}

/// State holding active 3D gizmo mode, snap settings, hover, and drag state.
#[derive(Debug, Clone)]
pub struct BuildToolsState {
    pub gizmo_mode: GizmoMode,
    pub snap_enabled: bool,
    pub snap_grid_m: f32,
    pub snap_angle_deg: f32,
    pub snap_scale_step: f32,
    pub hovered_axis: Option<GizmoAxis>,
    pub active_drag: Option<GizmoDragState>,
}

impl Default for BuildToolsState {
    fn default() -> Self {
        Self {
            gizmo_mode: GizmoMode::Translate,
            snap_enabled: false,
            snap_grid_m: DEFAULT_SNAP_GRID_M,
            snap_angle_deg: DEFAULT_SNAP_ANGLE_DEG,
            snap_scale_step: DEFAULT_SNAP_SCALE_STEP,
            hovered_axis: None,
            active_drag: None,
        }
    }
}

/// Editable numeric fields in the Object Inspector panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InspectorField {
    PosX,
    PosY,
    PosZ,
    RotX,
    RotY,
    RotZ,
    ScaleX,
    ScaleY,
    ScaleZ,
    ColorR,
    ColorG,
    ColorB,
    ColorA,
}

impl InspectorField {
    pub const ALL: [InspectorField; 13] = [
        InspectorField::PosX,
        InspectorField::PosY,
        InspectorField::PosZ,
        InspectorField::RotX,
        InspectorField::RotY,
        InspectorField::RotZ,
        InspectorField::ScaleX,
        InspectorField::ScaleY,
        InspectorField::ScaleZ,
        InspectorField::ColorR,
        InspectorField::ColorG,
        InspectorField::ColorB,
        InspectorField::ColorA,
    ];

    pub fn label(self) -> &'static str {
        match self {
            InspectorField::PosX => "Pos X",
            InspectorField::PosY => "Pos Y",
            InspectorField::PosZ => "Pos Z",
            InspectorField::RotX => "Rot X°",
            InspectorField::RotY => "Rot Y°",
            InspectorField::RotZ => "Rot Z°",
            InspectorField::ScaleX => "Scale X",
            InspectorField::ScaleY => "Scale Y",
            InspectorField::ScaleZ => "Scale Z",
            InspectorField::ColorR => "Red",
            InspectorField::ColorG => "Green",
            InspectorField::ColorB => "Blue",
            InspectorField::ColorA => "Alpha",
        }
    }

    pub fn nudge_step(self, snap: bool) -> f32 {
        match self {
            InspectorField::PosX | InspectorField::PosY | InspectorField::PosZ => {
                if snap {
                    DEFAULT_SNAP_GRID_M
                } else {
                    0.25
                }
            }
            InspectorField::RotX | InspectorField::RotY | InspectorField::RotZ => {
                if snap {
                    DEFAULT_SNAP_ANGLE_DEG
                } else {
                    5.0
                }
            }
            InspectorField::ScaleX | InspectorField::ScaleY | InspectorField::ScaleZ => {
                if snap {
                    DEFAULT_SNAP_SCALE_STEP
                } else {
                    0.1
                }
            }
            InspectorField::ColorR
            | InspectorField::ColorG
            | InspectorField::ColorB
            | InspectorField::ColorA => 0.1,
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub fn read_from_prop(self, prop: &SceneProp) -> f32 {
        let euler = quat_to_euler_deg(Quat::from_array(prop.rot).normalize());
        match self {
            InspectorField::PosX => prop.pos[0] as f32,
            InspectorField::PosY => prop.pos[1] as f32,
            InspectorField::PosZ => prop.pos[2] as f32,
            InspectorField::RotX => euler[0],
            InspectorField::RotY => euler[1],
            InspectorField::RotZ => euler[2],
            InspectorField::ScaleX => prop.scale[0],
            InspectorField::ScaleY => prop.scale[1],
            InspectorField::ScaleZ => prop.scale[2],
            InspectorField::ColorR => prop.color[0],
            InspectorField::ColorG => prop.color[1],
            InspectorField::ColorB => prop.color[2],
            InspectorField::ColorA => prop.color[3],
        }
    }

    /// Returns an updated `(pos, rot, scale, color)` tuple with this field replaced by `value`.
    pub fn apply_to_prop(
        self,
        prop: &SceneProp,
        value: f32,
    ) -> ([f64; 3], [f32; 4], [f32; 3], [f32; 4]) {
        let mut pos = prop.pos;
        let mut rot = prop.rot;
        let mut scale = prop.scale;
        let mut color = prop.color;
        let mut euler = quat_to_euler_deg(Quat::from_array(prop.rot).normalize());

        match self {
            InspectorField::PosX => pos[0] = value as f64,
            InspectorField::PosY => pos[1] = value as f64,
            InspectorField::PosZ => pos[2] = value as f64,
            InspectorField::RotX => {
                euler[0] = value;
                rot = euler_deg_to_quat(euler).to_array();
            }
            InspectorField::RotY => {
                euler[1] = value;
                rot = euler_deg_to_quat(euler).to_array();
            }
            InspectorField::RotZ => {
                euler[2] = value;
                rot = euler_deg_to_quat(euler).to_array();
            }
            InspectorField::ScaleX => {
                scale[0] = value;
                scale = clamp_prop_scale(scale);
            }
            InspectorField::ScaleY => {
                scale[1] = value;
                scale = clamp_prop_scale(scale);
            }
            InspectorField::ScaleZ => {
                scale[2] = value;
                scale = clamp_prop_scale(scale);
            }
            InspectorField::ColorR => color[0] = value.clamp(0.0, 1.0),
            InspectorField::ColorG => color[1] = value.clamp(0.0, 1.0),
            InspectorField::ColorB => color[2] = value.clamp(0.0, 1.0),
            InspectorField::ColorA => color[3] = value.clamp(0.0, 1.0),
        }

        (pos, rot, scale, color)
    }

    pub fn is_color(self) -> bool {
        matches!(
            self,
            InspectorField::ColorR
                | InspectorField::ColorG
                | InspectorField::ColorB
                | InspectorField::ColorA
        )
    }
}

/// Object Inspector visibility, active text field focus, and pointer state.
#[derive(Debug, Default)]
pub struct InspectorUiState {
    pub open: bool,
    pub focused_field: Option<InspectorField>,
    pub edit_buffer: String,
    pub pointer_over_ui: bool,
}

impl InspectorUiState {
    /// Returns `true` when the user is typing into a numeric inspector field.
    pub fn is_text_focused(&self) -> bool {
        self.open && self.focused_field.is_some()
    }

    pub fn clear_focus(&mut self) {
        self.focused_field = None;
        self.edit_buffer.clear();
    }
}

/// Computes a right-handed orthonormal tangent frame `(east_x, up_y, north_z)` on the
/// spherical planetoid at `pos`, where `up_y` points radially outward from the planet center.
pub fn surface_tangent_frame(pos: Vec3) -> (Vec3, Vec3, Vec3) {
    let up = pos.normalize_or(Vec3::Y);
    let ref_vec = if up.dot(Vec3::Y).abs() > 0.98 {
        Vec3::X
    } else {
        Vec3::Y
    };
    let east = ref_vec.cross(up).normalize();
    let north = east.cross(up).normalize();
    (east, up, north)
}

/// Returns the `[X, Y, Z]` handle axis directions for the given gizmo mode.
///
/// Translate and Rotate align to the local planet surface tangent frame; Scale aligns
/// to the prop's local orientation axes so non-uniform scaling matches collider extents.
pub fn gizmo_axes_for_mode(mode: GizmoMode, pos: Vec3, rot: Quat) -> [Vec3; 3] {
    match mode {
        GizmoMode::Translate | GizmoMode::Rotate => {
            let (x, y, z) = surface_tangent_frame(pos);
            [x, y, z]
        }
        GizmoMode::Scale => {
            let r = rot.normalize();
            [r * Vec3::X, r * Vec3::Y, r * Vec3::Z]
        }
    }
}

/// Quantizes `value` to the nearest multiple of `step` when `step > 0.0`.
pub fn snap_scalar(value: f32, step: f32) -> f32 {
    if step <= 0.0 || !step.is_finite() || !value.is_finite() {
        return value;
    }
    (value / step).round() * step
}

/// Applies a translation drag delta along `axis_dir`, optionally snapping to `snap_step`.
pub fn apply_translate_drag(
    initial_pos: Vec3,
    axis_dir: Vec3,
    delta_along_axis: f32,
    snap_step: Option<f32>,
) -> Vec3 {
    let delta = match snap_step {
        Some(step) => snap_scalar(delta_along_axis, step),
        None => delta_along_axis,
    };
    initial_pos + axis_dir.normalize_or(Vec3::X) * delta
}

/// Applies a rotation drag delta (radians) around `axis_dir`, optionally snapping to `snap_angle_deg`.
pub fn apply_rotate_drag(
    initial_rot: Quat,
    axis_dir: Vec3,
    delta_radians: f32,
    snap_angle_deg: Option<f32>,
) -> Quat {
    let angle = match snap_angle_deg {
        Some(deg) if deg > 0.0 => snap_scalar(delta_radians.to_degrees(), deg).to_radians(),
        _ => delta_radians,
    };
    (Quat::from_axis_angle(axis_dir.normalize_or(Vec3::Y), angle) * initial_rot).normalize()
}

/// Applies a scale drag delta along `axis`, optionally snapping to `snap_step`, and clamps
/// the resulting scale to `[MIN_PROP_SCALE, MAX_PROP_SCALE]`.
pub fn apply_scale_drag(
    initial_scale: Vec3,
    axis: GizmoAxis,
    delta_along_axis: f32,
    snap_step: Option<f32>,
) -> Vec3 {
    let mut arr = initial_scale.to_array();
    let idx = axis.index();
    let raw = arr[idx] + delta_along_axis;
    arr[idx] = match snap_step {
        Some(step) => snap_scalar(raw, step),
        None => raw,
    };
    Vec3::from_array(clamp_prop_scale(arr))
}

/// Computes a surface-aligned offset position for `Shift+D` duplication.
pub fn compute_duplicate_position(pos: Vec3, scale: Vec3) -> Vec3 {
    let (tangent_x, _, _) = surface_tangent_frame(pos);
    let radius = pos.length().max(1.0);
    let offset = scale.x.max(1.0) + 0.5;
    let shifted = pos + tangent_x * offset;
    shifted.normalize_or(Vec3::Y) * radius
}

/// Converts a quaternion to XYZ Euler angles in degrees.
pub fn quat_to_euler_deg(q: Quat) -> [f32; 3] {
    let (x, y, z) = q.normalize().to_euler(EulerRot::XYZ);
    [x.to_degrees(), y.to_degrees(), z.to_degrees()]
}

/// Converts XYZ Euler angles in degrees to a normalized quaternion.
pub fn euler_deg_to_quat(euler_deg: [f32; 3]) -> Quat {
    Quat::from_euler(
        EulerRot::XYZ,
        euler_deg[0].to_radians(),
        euler_deg[1].to_radians(),
        euler_deg[2].to_radians(),
    )
    .normalize()
}

/// Projects `ray` onto the 3D line `(origin, axis)` and returns the closest parameter `t`
/// along `axis` (`origin + axis * t`).
pub fn ray_axis_param(ray: PickRay, origin: Vec3, axis: Vec3) -> Option<f32> {
    let d1 = ray.direction;
    let d2 = axis.normalize_or(Vec3::X);
    let r = ray.origin - origin;
    let a = d1.dot(d1);
    let e = d2.dot(d2);
    let b = d1.dot(d2);
    let denom = a * e - b * b;
    if denom.abs() < 1e-5 {
        return None;
    }
    let c = d1.dot(r);
    let f = d2.dot(r);
    let t = (a * f - b * c) / denom;
    t.is_finite().then_some(t)
}

/// Intersects `ray` with the plane passing through `origin` with unit normal `normal`.
pub fn ray_plane_hit(ray: PickRay, origin: Vec3, normal: Vec3) -> Option<Vec3> {
    let n = normal.normalize_or(Vec3::Y);
    let denom = ray.direction.dot(n);
    if denom.abs() < 1e-4 {
        return None;
    }
    let t = (origin - ray.origin).dot(n) / denom;
    if t <= 0.0 || !t.is_finite() {
        return None;
    }
    Some(ray.origin + ray.direction * t)
}

/// Shortest distance from `ray` to the finite line segment `[seg_a, seg_b]`.
fn ray_segment_distance(ray: PickRay, seg_a: Vec3, seg_b: Vec3) -> f32 {
    let seg = seg_b - seg_a;
    let seg_len = seg.length();
    if seg_len < 1e-5 {
        return ray_point_distance(ray, seg_a);
    }
    let axis = seg / seg_len;
    let t_seg = ray_axis_param(ray, seg_a, axis)
        .unwrap_or(0.0)
        .clamp(0.0, seg_len);
    let closest_on_seg = seg_a + axis * t_seg;
    ray_point_distance(ray, closest_on_seg)
}

fn ray_point_distance(ray: PickRay, point: Vec3) -> f32 {
    let to_pt = point - ray.origin;
    let proj = to_pt.dot(ray.direction).max(0.0);
    let closest = ray.origin + ray.direction * proj;
    closest.distance(point)
}

/// Picks the closest gizmo axis handle hit by `ray`, if within pick threshold.
pub fn pick_gizmo_axis(
    ray: PickRay,
    origin: Vec3,
    axes: [Vec3; 3],
    mode: GizmoMode,
    handle_len: f32,
) -> Option<GizmoAxis> {
    let threshold = (handle_len * 0.16).max(0.18);
    let mut best: Option<(GizmoAxis, f32)> = None;

    for axis in GizmoAxis::ALL {
        let dir = axes[axis.index()].normalize_or(Vec3::X);
        let dist = match mode {
            GizmoMode::Translate | GizmoMode::Scale => {
                ray_segment_distance(ray, origin + dir * 0.15, origin + dir * handle_len)
            }
            GizmoMode::Rotate => {
                if let Some(hit) = ray_plane_hit(ray, origin, dir) {
                    (hit.distance(origin) - handle_len).abs()
                } else {
                    f32::INFINITY
                }
            }
        };
        if dist <= threshold && best.is_none_or(|(_, best_d)| dist < best_d) {
            best = Some((axis, dist));
        }
    }

    best.map(|(axis, _)| axis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world_doc::{MAX_PROP_SCALE, MIN_PROP_SCALE};

    #[test]
    fn surface_tangent_frame_is_orthonormal_at_equator_and_pole() {
        for pos in [
            Vec3::new(32.0, 0.0, 0.0),
            Vec3::new(0.0, 32.0, 0.0),
            Vec3::new(0.0, -32.0, 0.0),
            Vec3::new(12.0, 24.0, -18.0),
        ] {
            let (x, y, z) = surface_tangent_frame(pos);
            assert!((x.length() - 1.0).abs() < 1e-4);
            assert!((y.length() - 1.0).abs() < 1e-4);
            assert!((z.length() - 1.0).abs() < 1e-4);
            assert!(x.dot(y).abs() < 1e-4);
            assert!(y.dot(z).abs() < 1e-4);
            assert!(x.dot(z).abs() < 1e-4);
            assert!(y.dot(pos.normalize()) > 0.999);
        }
    }

    #[test]
    fn translate_rotate_scale_drag_respects_snap_and_clamps_scale() {
        let pos = Vec3::new(0.0, 32.0, 0.0);
        let moved_free = apply_translate_drag(pos, Vec3::X, 1.37, None);
        assert!((moved_free.x - 1.37).abs() < 1e-5);
        let moved_snap = apply_translate_drag(pos, Vec3::X, 1.37, Some(0.5));
        assert!((moved_snap.x - 1.5).abs() < 1e-5);

        let rot_snap =
            apply_rotate_drag(Quat::IDENTITY, Vec3::Y, 22.0_f32.to_radians(), Some(15.0));
        let expected = Quat::from_axis_angle(Vec3::Y, 15.0_f32.to_radians());
        assert!(rot_snap.angle_between(expected) < 1e-4);

        let scale_snap = apply_scale_drag(Vec3::ONE, GizmoAxis::Y, 0.38, Some(0.25));
        assert!((scale_snap.y - 1.5).abs() < 1e-5);
        let scale_min = apply_scale_drag(Vec3::ONE, GizmoAxis::X, -5.0, None);
        assert_eq!(scale_min.x, MIN_PROP_SCALE);
        let scale_max = apply_scale_drag(Vec3::ONE, GizmoAxis::Z, 50.0, None);
        assert_eq!(scale_max.z, MAX_PROP_SCALE);
    }

    #[test]
    fn pick_gizmo_axis_selects_expected_handle_for_translate_and_rotate() {
        let origin = Vec3::new(0.0, 32.0, 0.0);
        let axes = [Vec3::X, Vec3::Y, Vec3::Z];

        // Ray aimed directly at the +X arrow shaft.
        let ray_x = PickRay::new(Vec3::new(0.8, 32.0, 5.0), Vec3::NEG_Z);
        assert_eq!(
            pick_gizmo_axis(ray_x, origin, axes, GizmoMode::Translate, 1.5),
            Some(GizmoAxis::X)
        );

        // Ray aimed directly at the +Y arrow shaft.
        let ray_y = PickRay::new(Vec3::new(0.0, 33.0, 5.0), Vec3::NEG_Z);
        assert_eq!(
            pick_gizmo_axis(ray_y, origin, axes, GizmoMode::Scale, 1.5),
            Some(GizmoAxis::Y)
        );

        // Ray intersecting the Y rotation ring at radius 1.5 in the XZ plane.
        let ray_ring_y = PickRay::new(Vec3::new(1.5, 36.0, 0.0), Vec3::NEG_Y);
        assert_eq!(
            pick_gizmo_axis(ray_ring_y, origin, axes, GizmoMode::Rotate, 1.5),
            Some(GizmoAxis::Y)
        );
    }

    #[test]
    fn euler_conversion_and_inspector_field_apply_round_trip() {
        let q = euler_deg_to_quat([15.0, 45.0, -30.0]);
        let euler = quat_to_euler_deg(q);
        assert!((euler[0] - 15.0).abs() < 1e-3);
        assert!((euler[1] - 45.0).abs() < 1e-3);
        assert!((euler[2] + 30.0).abs() < 1e-3);

        let prop = SceneProp {
            node: TreeID::new(1, 0),
            asset_hash: "cube".to_string(),
            pos: [1.0, 32.0, 2.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
            color: [0.5, 0.5, 0.5, 1.0],
            author: Some("host".to_string()),
        };
        let (_, _, new_scale, _) = InspectorField::ScaleX.apply_to_prop(&prop, 0.01);
        assert_eq!(new_scale[0], MIN_PROP_SCALE);

        let (_, _, _, new_color) = InspectorField::ColorR.apply_to_prop(&prop, 1.4);
        assert_eq!(new_color[0], 1.0);

        let pos_vec = Vec3::new(prop.pos[0] as f32, prop.pos[1] as f32, prop.pos[2] as f32);
        let dup_pos = compute_duplicate_position(pos_vec, Vec3::ONE);
        assert!(dup_pos.distance(pos_vec) > 1.0);
        assert!((dup_pos.length() - pos_vec.length()).abs() < 1e-3);
    }
}

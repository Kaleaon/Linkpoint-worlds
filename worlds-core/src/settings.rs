//! Persistent client preferences for camera controls, avatar LOD0 budgets,
//! overlay/photo-mode state, and screenshot naming.
//!
//! Stored as JSON under `$XDG_CONFIG_HOME/linkpoint-worlds/settings.json` (or
//! `$HOME/.config/linkpoint-worlds/settings.json`), with atomic writes via
//! [`crate::identity::write_atomic`] and automatic sanitization of out-of-range
//! or non-finite values.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use glam::Vec2;
use serde::{Deserialize, Serialize};

use crate::compat::DEFAULT_MAX_LOD0_TRIANGLES;
use crate::controller::DEFAULT_BOOM_DISTANCE;
use crate::identity::write_atomic;

/// Default right-drag mouse orbit sensitivity (radians per pixel).
pub const DEFAULT_MOUSE_SENSITIVITY: f32 = 0.005;
pub const MIN_MOUSE_SENSITIVITY: f32 = 0.001;
pub const MAX_MOUSE_SENSITIVITY: f32 = 0.025;
pub const MOUSE_SENSITIVITY_STEP: f32 = 0.001;

/// Default keyboard look rate multiplier (`1.0` = 1.8 rad/s yaw, 1.2 rad/s pitch).
pub const DEFAULT_KEYBOARD_LOOK_SCALE: f32 = 1.0;
pub const MIN_KEYBOARD_LOOK_SCALE: f32 = 0.25;
pub const MAX_KEYBOARD_LOOK_SCALE: f32 = 3.0;
pub const KEYBOARD_LOOK_SCALE_STEP: f32 = 0.25;

/// Default vertical field of view in degrees.
pub const DEFAULT_FOV_DEGREES: f32 = 60.0;
pub const MIN_FOV_DEGREES: f32 = 45.0;
pub const MAX_FOV_DEGREES: f32 = 110.0;
pub const FOV_DEGREES_STEP: f32 = 5.0;

/// Default, minimum, and maximum third-person camera boom distance in meters.
pub const DEFAULT_CAMERA_BOOM_DISTANCE: f32 = DEFAULT_BOOM_DISTANCE as f32;
pub const MIN_CAMERA_BOOM_DISTANCE: f32 = 2.0;
pub const MAX_CAMERA_BOOM_DISTANCE: f32 = 15.0;
pub const CAMERA_BOOM_DISTANCE_STEP: f32 = 0.5;

/// Minimum and maximum avatar LOD0 triangle budget.
pub const MIN_MAX_LOD0_TRIANGLES: u32 = 5_000;
pub const MAX_MAX_LOD0_TRIANGLES: u32 = 100_000;

/// Discrete avatar LOD0 triangle budget presets selectable in client settings UI.
pub const LOD0_TRIANGLE_PRESETS: &[u32] = &[5_000, 10_000, 20_000, 35_000, 70_000, 100_000];

/// Persistent runtime settings shared across viewer shells.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientSettings {
    pub mouse_sensitivity: f32,
    pub keyboard_look_scale: f32,
    pub invert_y: bool,
    pub fov_degrees: f32,
    pub max_lod0_triangles: u32,
    pub camera_boom_distance: f32,
}

impl Default for ClientSettings {
    fn default() -> Self {
        Self {
            mouse_sensitivity: DEFAULT_MOUSE_SENSITIVITY,
            keyboard_look_scale: DEFAULT_KEYBOARD_LOOK_SCALE,
            invert_y: false,
            fov_degrees: DEFAULT_FOV_DEGREES,
            max_lod0_triangles: DEFAULT_MAX_LOD0_TRIANGLES,
            camera_boom_distance: DEFAULT_CAMERA_BOOM_DISTANCE,
        }
    }
}

impl ClientSettings {
    /// Replaces non-finite float values with defaults and clamps all fields to valid ranges.
    pub fn sanitized(self) -> Self {
        let defaults = Self::default();
        Self {
            mouse_sensitivity: sanitize_f32(
                self.mouse_sensitivity,
                defaults.mouse_sensitivity,
                MIN_MOUSE_SENSITIVITY,
                MAX_MOUSE_SENSITIVITY,
            ),
            keyboard_look_scale: sanitize_f32(
                self.keyboard_look_scale,
                defaults.keyboard_look_scale,
                MIN_KEYBOARD_LOOK_SCALE,
                MAX_KEYBOARD_LOOK_SCALE,
            ),
            invert_y: self.invert_y,
            fov_degrees: sanitize_f32(
                self.fov_degrees,
                defaults.fov_degrees,
                MIN_FOV_DEGREES,
                MAX_FOV_DEGREES,
            ),
            max_lod0_triangles: self
                .max_lod0_triangles
                .clamp(MIN_MAX_LOD0_TRIANGLES, MAX_MAX_LOD0_TRIANGLES),
            camera_boom_distance: sanitize_f32(
                self.camera_boom_distance,
                defaults.camera_boom_distance,
                MIN_CAMERA_BOOM_DISTANCE,
                MAX_CAMERA_BOOM_DISTANCE,
            ),
        }
    }

    /// Adjusts `mouse_sensitivity` by `delta_steps * MOUSE_SENSITIVITY_STEP`, clamped to bounds.
    pub fn step_mouse_sensitivity(&mut self, delta_steps: i32) {
        let next = self.mouse_sensitivity + (delta_steps as f32) * MOUSE_SENSITIVITY_STEP;
        self.mouse_sensitivity =
            ((next * 1000.0).round() / 1000.0).clamp(MIN_MOUSE_SENSITIVITY, MAX_MOUSE_SENSITIVITY);
    }

    /// Adjusts `keyboard_look_scale` by `delta_steps * KEYBOARD_LOOK_SCALE_STEP`, clamped to bounds.
    pub fn step_keyboard_look_scale(&mut self, delta_steps: i32) {
        let next = self.keyboard_look_scale + (delta_steps as f32) * KEYBOARD_LOOK_SCALE_STEP;
        self.keyboard_look_scale = ((next * 100.0).round() / 100.0)
            .clamp(MIN_KEYBOARD_LOOK_SCALE, MAX_KEYBOARD_LOOK_SCALE);
    }

    /// Adjusts `fov_degrees` by `delta_steps * FOV_DEGREES_STEP`, clamped to bounds.
    pub fn step_fov_degrees(&mut self, delta_steps: i32) {
        let next = self.fov_degrees + (delta_steps as f32) * FOV_DEGREES_STEP;
        self.fov_degrees = next.round().clamp(MIN_FOV_DEGREES, MAX_FOV_DEGREES);
    }

    /// Adjusts `camera_boom_distance` by `delta_steps * CAMERA_BOOM_DISTANCE_STEP`, clamped to bounds.
    pub fn step_camera_boom_distance(&mut self, delta_steps: i32) {
        let next = self.camera_boom_distance + (delta_steps as f32) * CAMERA_BOOM_DISTANCE_STEP;
        self.camera_boom_distance = ((next * 10.0).round() / 10.0)
            .clamp(MIN_CAMERA_BOOM_DISTANCE, MAX_CAMERA_BOOM_DISTANCE);
    }

    /// Steps `max_lod0_triangles` to the next lower (`delta < 0`) or higher (`delta > 0`) preset.
    pub fn step_lod0_budget(&mut self, delta: i32) {
        if delta > 0 {
            if let Some(&next) = LOD0_TRIANGLE_PRESETS
                .iter()
                .find(|&&preset| preset > self.max_lod0_triangles)
            {
                self.max_lod0_triangles = next;
            }
        } else if delta < 0 {
            if let Some(&prev) = LOD0_TRIANGLE_PRESETS
                .iter()
                .rev()
                .find(|&&preset| preset < self.max_lod0_triangles)
            {
                self.max_lod0_triangles = prev;
            }
        }
    }

    /// Loads settings from `path`, falling back to [`Self::default`] on missing or malformed files.
    pub fn load_from_path(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&raw) {
            Ok(parsed) => parsed.sanitized(),
            Err(_) => Self::default(),
        }
    }

    /// Atomically saves sanitized settings JSON to `path`.
    pub fn save_to_path(&self, path: &Path) -> Result<()> {
        let clean = self.clone().sanitized();
        let json =
            serde_json::to_string_pretty(&clean).context("serialize client settings to JSON")?;
        write_atomic(path, json.as_bytes())
            .map_err(|err| anyhow!("write client settings to {}: {err}", path.display()))
    }

    /// Loads settings from [`default_settings_path`].
    pub fn load_default() -> Self {
        Self::load_from_path(&default_settings_path())
    }

    /// Saves settings to [`default_settings_path`], returning the written path.
    pub fn save_default(&self) -> Result<PathBuf> {
        let path = default_settings_path();
        self.save_to_path(&path)?;
        Ok(path)
    }
}

/// Shared UI overlay, pause menu, and HUD-free photo mode state for viewer shells.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct UiOverlayState {
    pub settings_open: bool,
    pub photo_mode: bool,
    pub escape_consumed_by_chat: bool,
    pub screenshot_seq: u32,
}

impl UiOverlayState {
    /// Toggles HUD-free photo mode and returns the new state.
    pub fn toggle_photo_mode(&mut self) -> bool {
        self.photo_mode = !self.photo_mode;
        self.photo_mode
    }

    /// Applies an Escape press, respecting chat-input precedence, and clears
    /// `escape_consumed_by_chat`. Returns the updated `settings_open` state.
    pub fn handle_escape(&mut self, chat_input_active: bool) -> bool {
        self.settings_open = resolve_escape_press(
            chat_input_active,
            self.escape_consumed_by_chat,
            self.settings_open,
        );
        self.escape_consumed_by_chat = false;
        self.settings_open
    }

    /// Allocates the next unique PNG screenshot path in `dir` and increments `screenshot_seq`.
    pub fn allocate_screenshot_path(&mut self, dir: &Path, unix_secs: u64) -> PathBuf {
        let path = next_screenshot_path(dir, unix_secs, self.screenshot_seq);
        self.screenshot_seq = self.screenshot_seq.wrapping_add(1);
        path
    }
}

/// Returns true when gameplay controls (movement, look, emotes, building) are active.
pub fn gameplay_input_allowed(chat_input_active: bool, settings_open: bool) -> bool {
    !chat_input_active && !settings_open
}

/// Resolves the next `settings_open` state when Escape is pressed.
/// Closing active chat takes precedence so Escape never opens settings on the same frame.
pub fn resolve_escape_press(
    chat_input_active: bool,
    escape_consumed_by_chat: bool,
    settings_open: bool,
) -> bool {
    if chat_input_active || escape_consumed_by_chat {
        settings_open
    } else {
        !settings_open
    }
}

/// Computes camera orbit look delta from mouse motion and keyboard look axes using `settings`.
pub fn compute_look_delta(
    raw_mouse: Vec2,
    right_mouse_pressed: bool,
    key_axes: Vec2,
    dt: f32,
    settings: &ClientSettings,
) -> Vec2 {
    let mut look_delta = Vec2::ZERO;
    if right_mouse_pressed {
        look_delta += raw_mouse * settings.mouse_sensitivity;
    }
    look_delta.x += key_axes.x * 1.8 * settings.keyboard_look_scale * dt;
    look_delta.y += key_axes.y * 1.2 * settings.keyboard_look_scale * dt;
    if settings.invert_y {
        look_delta.y = -look_delta.y;
    }
    look_delta
}

fn sanitize_f32(value: f32, default: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        default
    }
}

/// Returns the default persistent settings path under `XDG_CONFIG_HOME` or the user home directory.
pub fn default_settings_path() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg)
                .join("linkpoint-worlds")
                .join("settings.json");
        }
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        if !home.is_empty() {
            return PathBuf::from(home)
                .join(".config")
                .join("linkpoint-worlds")
                .join("settings.json");
        }
    }
    PathBuf::from(".linkpoint-worlds").join("settings.json")
}

/// Returns the default directory where PNG screenshots are saved.
pub fn default_screenshots_dir() -> PathBuf {
    let base = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join(".linkpoint-worlds").join("screenshots")
}

/// Formats a unique PNG screenshot path inside `dir` for the given UNIX timestamp and sequence.
pub fn next_screenshot_path(dir: &Path, unix_secs: u64, seq: u32) -> PathBuf {
    dir.join(format!("screenshot-{unix_secs}-{seq:03}.png"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lpw-settings-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_are_valid_and_idempotent_under_sanitize() {
        let defaults = ClientSettings::default();
        assert_eq!(defaults.mouse_sensitivity, DEFAULT_MOUSE_SENSITIVITY);
        assert_eq!(defaults.keyboard_look_scale, DEFAULT_KEYBOARD_LOOK_SCALE);
        assert!(!defaults.invert_y);
        assert_eq!(defaults.fov_degrees, DEFAULT_FOV_DEGREES);
        assert_eq!(defaults.max_lod0_triangles, DEFAULT_MAX_LOD0_TRIANGLES);
        assert_eq!(defaults.camera_boom_distance, DEFAULT_CAMERA_BOOM_DISTANCE);
        assert_eq!(defaults.clone().sanitized(), defaults);
    }

    #[test]
    fn sanitized_clamps_out_of_range_and_replaces_non_finite_values() {
        let extreme_low = ClientSettings {
            mouse_sensitivity: -5.0,
            keyboard_look_scale: 0.0,
            invert_y: true,
            fov_degrees: 10.0,
            max_lod0_triangles: 100,
            camera_boom_distance: 0.1,
        }
        .sanitized();
        assert_eq!(extreme_low.mouse_sensitivity, MIN_MOUSE_SENSITIVITY);
        assert_eq!(extreme_low.keyboard_look_scale, MIN_KEYBOARD_LOOK_SCALE);
        assert!(extreme_low.invert_y);
        assert_eq!(extreme_low.fov_degrees, MIN_FOV_DEGREES);
        assert_eq!(extreme_low.max_lod0_triangles, MIN_MAX_LOD0_TRIANGLES);
        assert_eq!(extreme_low.camera_boom_distance, MIN_CAMERA_BOOM_DISTANCE);

        let extreme_high = ClientSettings {
            mouse_sensitivity: 99.0,
            keyboard_look_scale: 42.0,
            invert_y: false,
            fov_degrees: 220.0,
            max_lod0_triangles: 999_999,
            camera_boom_distance: 200.0,
        }
        .sanitized();
        assert_eq!(extreme_high.mouse_sensitivity, MAX_MOUSE_SENSITIVITY);
        assert_eq!(extreme_high.keyboard_look_scale, MAX_KEYBOARD_LOOK_SCALE);
        assert_eq!(extreme_high.fov_degrees, MAX_FOV_DEGREES);
        assert_eq!(extreme_high.max_lod0_triangles, MAX_MAX_LOD0_TRIANGLES);
        assert_eq!(extreme_high.camera_boom_distance, MAX_CAMERA_BOOM_DISTANCE);

        let non_finite = ClientSettings {
            mouse_sensitivity: f32::NAN,
            keyboard_look_scale: f32::INFINITY,
            invert_y: true,
            fov_degrees: f32::NEG_INFINITY,
            max_lod0_triangles: 35_000,
            camera_boom_distance: f32::NAN,
        }
        .sanitized();
        assert_eq!(non_finite.mouse_sensitivity, DEFAULT_MOUSE_SENSITIVITY);
        assert_eq!(non_finite.keyboard_look_scale, DEFAULT_KEYBOARD_LOOK_SCALE);
        assert!(non_finite.invert_y);
        assert_eq!(non_finite.fov_degrees, DEFAULT_FOV_DEGREES);
        assert_eq!(non_finite.max_lod0_triangles, 35_000);
        assert_eq!(
            non_finite.camera_boom_distance,
            DEFAULT_CAMERA_BOOM_DISTANCE
        );
    }

    #[test]
    fn json_round_trip_and_corrupt_file_recovery() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("nested").join("settings.json");

        assert_eq!(
            ClientSettings::load_from_path(&path),
            ClientSettings::default()
        );

        let custom = ClientSettings {
            mouse_sensitivity: 0.011,
            keyboard_look_scale: 1.5,
            invert_y: true,
            fov_degrees: 80.0,
            max_lod0_triangles: 70_000,
            camera_boom_distance: 8.5,
        };
        custom.save_to_path(&path).unwrap();
        let loaded = ClientSettings::load_from_path(&path);
        assert_eq!(loaded, custom);

        std::fs::write(&path, r#"{"invert_y": true, "fov_degrees": 999.0}"#).unwrap();
        let partial = ClientSettings::load_from_path(&path);
        assert!(partial.invert_y);
        assert_eq!(partial.fov_degrees, MAX_FOV_DEGREES);
        assert_eq!(partial.mouse_sensitivity, DEFAULT_MOUSE_SENSITIVITY);

        std::fs::write(&path, "{ not valid json !!!").unwrap();
        assert_eq!(
            ClientSettings::load_from_path(&path),
            ClientSettings::default()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stepper_helpers_respect_bounds_and_presets() {
        let mut settings = ClientSettings::default();
        settings.step_lod0_budget(1);
        assert_eq!(settings.max_lod0_triangles, 35_000);
        settings.step_lod0_budget(1);
        assert_eq!(settings.max_lod0_triangles, 70_000);
        settings.step_lod0_budget(1);
        assert_eq!(settings.max_lod0_triangles, 100_000);
        settings.step_lod0_budget(1);
        assert_eq!(settings.max_lod0_triangles, 100_000);

        for _ in 0..10 {
            settings.step_lod0_budget(-1);
        }
        assert_eq!(settings.max_lod0_triangles, 5_000);

        settings.step_fov_degrees(20);
        assert_eq!(settings.fov_degrees, MAX_FOV_DEGREES);
        settings.step_fov_degrees(-40);
        assert_eq!(settings.fov_degrees, MIN_FOV_DEGREES);
    }

    #[test]
    fn screenshot_path_uses_png_extension_and_sequence() {
        let dir = PathBuf::from("/tmp/shots");
        let p0 = next_screenshot_path(&dir, 1_700_000_000, 0);
        let p1 = next_screenshot_path(&dir, 1_700_000_000, 1);
        assert_ne!(p0, p1);
        assert_eq!(p0.extension().and_then(|e| e.to_str()), Some("png"));
        assert!(p0.starts_with(&dir));
    }

    #[test]
    fn look_delta_applies_sensitivity_keyboard_scale_and_invert_y() {
        let settings = ClientSettings {
            mouse_sensitivity: 0.01,
            keyboard_look_scale: 2.0,
            invert_y: true,
            ..ClientSettings::default()
        };
        let delta = compute_look_delta(
            Vec2::new(10.0, 20.0),
            true,
            Vec2::new(1.0, 0.5),
            0.5,
            &settings,
        );
        assert!((delta.x - (10.0 * 0.01 + 1.0 * 1.8 * 2.0 * 0.5)).abs() < 1e-5);
        assert!((delta.y - -(20.0 * 0.01 + 0.5 * 1.2 * 2.0 * 0.5)).abs() < 1e-5);

        let unpressed =
            compute_look_delta(Vec2::new(10.0, 20.0), false, Vec2::ZERO, 0.5, &settings);
        assert_eq!(unpressed, Vec2::ZERO);
    }

    #[test]
    fn escape_precedence_and_overlay_state_work_as_expected() {
        assert!(!resolve_escape_press(true, false, false));
        assert!(!resolve_escape_press(false, true, false));
        assert!(resolve_escape_press(false, false, false));
        assert!(!resolve_escape_press(false, false, true));

        assert!(gameplay_input_allowed(false, false));
        assert!(!gameplay_input_allowed(true, false));
        assert!(!gameplay_input_allowed(false, true));

        let mut overlay = UiOverlayState {
            escape_consumed_by_chat: true,
            ..UiOverlayState::default()
        };
        assert!(!overlay.handle_escape(false));
        assert!(!overlay.escape_consumed_by_chat);
        assert!(overlay.handle_escape(false));
        assert!(overlay.settings_open);

        assert!(overlay.toggle_photo_mode());
        assert!(!overlay.toggle_photo_mode());

        let dir = PathBuf::from("/tmp/shots");
        let a = overlay.allocate_screenshot_path(&dir, 1_700_000_000);
        let b = overlay.allocate_screenshot_path(&dir, 1_700_000_000);
        assert_ne!(a, b);
        assert_eq!(overlay.screenshot_seq, 2);
    }
}

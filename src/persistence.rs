//! Atomic disk persistence helpers for the playable Bevy client.
//!
//! Delegates atomic file writes and default state paths to `worlds_core::identity`
//! so the Bevy client, `worlds-host`, and `worlds-lobby` share one persistence layer.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use worlds_core::identity::{default_state_dir, write_atomic as core_write_atomic, WORLD_FILE};

use crate::crdt::WorldCrdt;

/// Returns the default world snapshot path (`~/.linkpoint-worlds/world.loro`).
pub fn default_world_path() -> PathBuf {
    default_state_dir().join(WORLD_FILE)
}

/// Returns the current UNIX timestamp in seconds.
pub fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Atomically writes `bytes` to `path` via `worlds_core::identity::write_atomic`.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    core_write_atomic(path, bytes)
        .map_err(|err| anyhow::anyhow!("atomic write {}: {err}", path.display()))
}

/// Exports and atomically saves `crdt` to `path`.
pub fn save_world_snapshot(path: &Path, crdt: &WorldCrdt) -> Result<()> {
    let bytes = crdt.export_snapshot()?;
    write_atomic(path, &bytes)
}

/// Loads an existing `WorldCrdt` snapshot from `path`, returning `Ok(None)` if absent.
pub fn load_world_snapshot(path: &Path) -> Result<Option<WorldCrdt>> {
    if !path.exists() {
        return Ok(None);
    }
    let bytes =
        std::fs::read(path).with_context(|| format!("read world snapshot {}", path.display()))?;
    let crdt = WorldCrdt::from_snapshot(&bytes)
        .with_context(|| format!("import world snapshot {}", path.display()))?;
    Ok(Some(crdt))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crdt::PropKind;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lpw-persist-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn world_snapshot_round_trip_and_simulated_crash_leaves_valid_file_intact() {
        let dir = temp_dir("snapshot-rt");
        let world_path = dir.join("world.loro");

        let crdt = WorldCrdt::new(1337, 48.0);
        let id = crdt
            .spawn_prop(
                PropKind::Cube,
                [1.5, 48.5, -2.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
                PropKind::Cube.default_color(),
            )
            .unwrap();
        save_world_snapshot(&world_path, &crdt).unwrap();

        // Simulate a crash mid-write leaving a truncated `.tmp` sibling file.
        std::fs::write(dir.join("world.loro.tmp"), b"corrupt partial write").unwrap();

        let loaded = load_world_snapshot(&world_path)
            .unwrap()
            .expect("world loaded");
        assert_eq!(loaded.world_params(), Some((1337, 48.0)));
        let props = loaded.list_props();
        assert_eq!(props.len(), 1);
        assert_eq!(props[0].id, id);
        assert_eq!(props[0].pos, [1.5, 48.5, -2.0]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

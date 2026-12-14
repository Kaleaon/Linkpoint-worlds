//! Persistent federated identity + on-disk state (B2 core side).
//!
//! The identity is an iroh keypair that belongs to Linkpoint Worlds only:
//! it is never derived from, linked to, or presented as a Second Life /
//! OpenSim credential (TPV isolation, ARCHITECTURE §9). The secret key
//! lives in the state dir with owner-only permissions and is never printed
//! or logged; only the public endpoint id is ever shown.
//!
//! State dir layout (default `~/.linkpoint-worlds`, `--state` overrides):
//! - `identity.key` — 32 raw secret bytes, mode 0600, created once.
//! - `profile.name` — display name, one line (optional).
//! - `world.loro` — hosted world snapshot (host side).
//! - `world.editors` — granted editor endpoint ids, one per line (host
//!   side; admission state is host-local, never taken from the CRDT).
//! - `guest-world.loro` — last joined world's document (joiner side), so
//!   a rejoin syncs by version-vector delta instead of full snapshot.

use std::path::{Path, PathBuf};

use iroh::SecretKey;

use crate::net::BoxError;
use crate::world_doc::WorldDoc;

pub const IDENTITY_FILE: &str = "identity.key";
pub const PROFILE_FILE: &str = "profile.name";
pub const WORLD_FILE: &str = "world.loro";
pub const EDITORS_FILE: &str = "world.editors";
pub const GUEST_WORLD_FILE: &str = "guest-world.loro";

/// Default state dir: `~/.linkpoint-worlds`.
pub fn default_state_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".linkpoint-worlds")
}

/// A persistent federated identity. `secret` must never be printed;
/// `id()` (the public endpoint id) is the only shareable form.
pub struct Identity {
    secret: SecretKey,
    pub display_name: String,
}

impl Identity {
    pub fn secret_key(&self) -> SecretKey {
        self.secret.clone()
    }

    /// Public endpoint id string — the admission/profile key everywhere.
    pub fn id(&self) -> String {
        self.secret.public().to_string()
    }

    /// Load the identity from `state_dir`, creating (and persisting) a
    /// fresh keypair on first use. `display_name`, when given, replaces
    /// the stored profile name; otherwise the stored name (or a short
    /// id-derived default) is kept.
    pub fn load_or_create(state_dir: &Path, display_name: Option<&str>) -> Result<Self, BoxError> {
        std::fs::create_dir_all(state_dir)?;
        let key_path = state_dir.join(IDENTITY_FILE);
        let secret = if key_path.exists() {
            let bytes = std::fs::read(&key_path)?;
            let arr: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
                format!(
                    "{}: expected 32 secret bytes, got {}",
                    key_path.display(),
                    bytes.len()
                )
            })?;
            // Tighten permissions on every load: a key file copied in
            // with loose modes must not stay world-readable.
            set_owner_only(&key_path)?;
            SecretKey::from_bytes(&arr)
        } else {
            let secret = SecretKey::generate();
            write_owner_only(&key_path, &secret.to_bytes())?;
            secret
        };
        let profile_path = state_dir.join(PROFILE_FILE);
        let display_name = match display_name {
            Some(name) => {
                let name = name.trim();
                if name.is_empty() {
                    return Err("display name must not be empty".into());
                }
                write_atomic(&profile_path, format!("{name}\n").as_bytes())?;
                name.to_string()
            }
            None => std::fs::read_to_string(&profile_path)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("traveler-{}", &secret.public().to_string()[..8])),
        };
        Ok(Self {
            secret,
            display_name,
        })
    }
}

/// Persist the hosted world snapshot + editor grants into the state dir.
pub fn save_hosted_world(state_dir: &Path, world: &WorldDoc) -> Result<(), BoxError> {
    std::fs::create_dir_all(state_dir)?;
    write_atomic(&state_dir.join(WORLD_FILE), &world.export_snapshot())?;
    let editors = world.editors().join("\n");
    let editors = if editors.is_empty() {
        editors
    } else {
        format!("{editors}\n")
    };
    write_atomic(&state_dir.join(EDITORS_FILE), editors.as_bytes())?;
    Ok(())
}

/// Load a previously hosted world, restoring editor grants. `None` when
/// no snapshot exists yet (first host run seeds a fresh world).
pub fn load_hosted_world(state_dir: &Path) -> Result<Option<WorldDoc>, BoxError> {
    let Some(mut world) = load_doc(&state_dir.join(WORLD_FILE))? else {
        return Ok(None);
    };
    if let Ok(text) = std::fs::read_to_string(state_dir.join(EDITORS_FILE)) {
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            world.grant_editor(line);
        }
    }
    Ok(Some(world))
}

/// Persist the joiner's copy of a joined world for delta rejoin.
pub fn save_guest_world(state_dir: &Path, world: &WorldDoc) -> Result<(), BoxError> {
    std::fs::create_dir_all(state_dir)?;
    write_atomic(&state_dir.join(GUEST_WORLD_FILE), &world.export_snapshot())
}

/// Load the joiner's cached world document, if any.
pub fn load_guest_world(state_dir: &Path) -> Result<Option<WorldDoc>, BoxError> {
    load_doc(&state_dir.join(GUEST_WORLD_FILE))
}

fn load_doc(path: &Path) -> Result<Option<WorldDoc>, BoxError> {
    if !path.exists() {
        return Ok(None);
    }
    let bytes = std::fs::read(path)?;
    let world = WorldDoc::from_doc(loro::LoroDoc::new());
    world
        .import_snapshot_as_guest(&bytes)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    // from_doc read the owner before import; re-wrap so owner/editors
    // reflect the loaded document.
    Ok(Some(WorldDoc::from_doc(world.doc().clone())))
}

/// Write via temp file + rename so a crash mid-write cannot truncate
/// the only copy of a world/identity.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), BoxError> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn write_owner_only(path: &Path, bytes: &[u8]) -> Result<(), BoxError> {
    write_atomic(path, bytes)?;
    set_owner_only(path)
}

#[cfg(unix)]
fn set_owner_only(path: &Path) -> Result<(), BoxError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_owner_only(_path: &Path) -> Result<(), BoxError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_state(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("linkpoint-worlds-b2-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn identity_stable_across_restarts_and_key_owner_only() {
        let dir = temp_state("identity");
        let first = Identity::load_or_create(&dir, Some("Joe's traveler")).unwrap();
        let id = first.id();
        assert_eq!(first.display_name, "Joe's traveler");
        drop(first);

        // "Restart": same state dir must yield the same identity + name.
        let second = Identity::load_or_create(&dir, None).unwrap();
        assert_eq!(second.id(), id);
        assert_eq!(second.display_name, "Joe's traveler");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(IDENTITY_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "secret key must be owner-only");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hosted_world_and_editors_survive_restart() {
        use crate::manifold::Manifold;
        use crate::terrain::PlanetParams;

        let dir = temp_state("world");
        let identity = Identity::load_or_create(&dir, None).unwrap();
        let mut world = WorldDoc::new(
            PlanetParams::default(),
            Manifold::Sphere,
            "My World",
            &identity.id(),
        );
        world
            .spawn_object(
                None,
                "blake3:aa",
                [0.0, 65.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0; 3],
                &identity.id(),
            )
            .unwrap();
        world.grant_editor("editor-peer-id");
        save_hosted_world(&dir, &world).unwrap();
        drop(world);

        let loaded = load_hosted_world(&dir).unwrap().expect("world persisted");
        assert_eq!(loaded.scene_entity_count(), 1);
        assert_eq!(loaded.owner(), identity.id());
        assert!(loaded.can_write("editor-peer-id"), "editor grant restored");
        assert!(!loaded.can_write("some-guest"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

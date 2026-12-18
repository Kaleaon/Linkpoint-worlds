//! Persistent world state backed by `worlds-core`'s `LoroDoc` / `WorldDoc` (`WorldCrdt`).
//!
//! Stores:
//! - `world` (`LoroMap`): deterministic generation params (`seed`, `manifold`, `radius`, `owner`).
//! - `scene` (`LoroTree`): persistent primitive props with atomic binary `pos`, `rot`,
//!   `scale`, `color`, and `kind` metadata.
//!
//! Guardrail: 20-30 Hz ephemeral avatar movement is NEVER written into `WorldCrdt`.

use std::sync::Arc;

use anyhow::{Context, Result};
pub use worlds_core::loro::TreeID;
use worlds_core::loro::{ExportMode, LoroDoc, LoroValue};
use worlds_core::manifold::Manifold;
use worlds_core::terrain::PlanetParams;
use worlds_core::world_doc::WorldDoc;

/// Supported primitive prop shapes in the vertical slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PropKind {
    Cube,
    Sphere,
    Cylinder,
}

impl PropKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PropKind::Cube => "cube",
            PropKind::Sphere => "sphere",
            PropKind::Cylinder => "cylinder",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "sphere" => PropKind::Sphere,
            "cylinder" => PropKind::Cylinder,
            _ => PropKind::Cube,
        }
    }

    pub fn default_color(self) -> [f32; 4] {
        match self {
            PropKind::Cube => [0.92, 0.45, 0.24, 1.0],
            PropKind::Sphere => [0.24, 0.78, 0.88, 1.0],
            PropKind::Cylinder => [0.85, 0.76, 0.28, 1.0],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PropKind::Cube => "Cube",
            PropKind::Sphere => "Sphere",
            PropKind::Cylinder => "Pillar",
        }
    }
}

/// A persistent scene prop materialized from `WorldCrdt`.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneProp {
    pub id: TreeID,
    pub kind: PropKind,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub scale: [f32; 3],
    pub color: [f32; 4],
}

/// Thread-safe wrapper around canonical `worlds_core::world_doc::WorldDoc`'s `LoroDoc`
/// for persistent world & prop edits.
#[derive(Clone)]
pub struct WorldCrdt {
    pub doc: Arc<LoroDoc>,
}

impl WorldCrdt {
    /// Creates a new `WorldCrdt` initialized with deterministic sphere parameters
    /// using the canonical `worlds-core` `WorldDoc` schema.
    pub fn new(seed: u64, radius: f32) -> Self {
        let params = PlanetParams {
            seed,
            radius: f64::from(radius),
            ..PlanetParams::default()
        };
        let world_doc = WorldDoc::new(params, Manifold::Sphere, "Linkpoint World", "local");
        Self {
            doc: Arc::new(world_doc.doc().clone()),
        }
    }

    /// Creates an empty `WorldCrdt` ready to import a host snapshot on join.
    pub fn new_empty() -> Self {
        Self {
            doc: Arc::new(LoroDoc::new()),
        }
    }

    /// Sets the `owner` field in the `world` map and returns a canonical `WorldDoc`
    /// handle sharing the same underlying `LoroDoc` for `worlds_core::net::HostSession`.
    pub fn into_host_world_doc(&self, owner: &str) -> WorldDoc {
        let world = self.doc.get_map("world");
        let _ = world.insert("owner", owner);
        self.doc.commit();
        WorldDoc::from_doc((*self.doc).clone())
    }

    /// Returns a canonical `WorldDoc` view sharing the same underlying `LoroDoc`
    /// for `worlds_core::net::PeerSession`.
    pub fn as_guest_world_doc(&self) -> WorldDoc {
        WorldDoc::from_doc((*self.doc).clone())
    }

    /// Returns `(world_seed, planet_radius)` if present in the `world` container.
    pub fn world_params(&self) -> Option<(u64, f32)> {
        let world = self.doc.get_map("world");
        let deep = world.get_deep_value();
        let LoroValue::Map(map) = deep else {
            return None;
        };
        let seed = match map.get("seed")? {
            LoroValue::String(s) => s.parse::<u64>().ok()?,
            LoroValue::I64(v) => *v as u64,
            _ => return None,
        };
        let radius = match map.get("radius")? {
            LoroValue::Double(v) => *v as f32,
            LoroValue::I64(v) => *v as f32,
            _ => return None,
        };
        Some((seed, radius))
    }

    /// Spawns a new persistent primitive prop in the `scene` tree.
    pub fn spawn_prop(
        &self,
        kind: PropKind,
        pos: [f32; 3],
        rot: [f32; 4],
        scale: [f32; 3],
        color: [f32; 4],
    ) -> Result<TreeID> {
        let tree = self.doc.get_tree("scene");
        let node_id = tree.create(None).context("create scene tree node")?;
        let meta = tree.get_meta(node_id).context("get scene node metadata")?;

        meta.insert("kind", kind.as_str())?;
        meta.insert("pos", pack_f32s(&pos))?;
        meta.insert("rot", pack_f32s(&rot))?;
        meta.insert("scale", pack_f32s(&scale))?;
        meta.insert("color", pack_f32s(&color))?;

        self.doc.commit();
        Ok(node_id)
    }

    /// Moves and rotates an existing prop atomically via LWW binary blobs.
    pub fn move_prop(&self, id: TreeID, pos: [f32; 3], rot: [f32; 4]) -> Result<()> {
        let tree = self.doc.get_tree("scene");
        let meta = tree.get_meta(id).context("get prop metadata for move")?;
        meta.insert("pos", pack_f32s(&pos))?;
        meta.insert("rot", pack_f32s(&rot))?;
        self.doc.commit();
        Ok(())
    }

    /// Deletes an existing prop from the `scene` tree.
    pub fn delete_prop(&self, id: TreeID) -> Result<()> {
        let tree = self.doc.get_tree("scene");
        tree.delete(id).context("delete scene prop")?;
        self.doc.commit();
        Ok(())
    }

    /// Lists all active (non-deleted) props in the `scene` tree.
    pub fn list_props(&self) -> Vec<SceneProp> {
        let tree = self.doc.get_tree("scene");
        let mut props = Vec::new();

        for node_id in tree.nodes() {
            if tree.is_node_deleted(&node_id).unwrap_or(true) {
                continue;
            }
            let Ok(meta) = tree.get_meta(node_id) else {
                continue;
            };
            let LoroValue::Map(map) = meta.get_deep_value() else {
                continue;
            };
            let kind = match map.get("kind") {
                Some(LoroValue::String(s)) => PropKind::from_str_lossy(s.as_str()),
                _ => PropKind::Cube,
            };
            let Some(pos) = map.get("pos").and_then(unpack_f32::<3>) else {
                continue;
            };
            let rot = map
                .get("rot")
                .and_then(unpack_f32::<4>)
                .unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let scale = map
                .get("scale")
                .and_then(unpack_f32::<3>)
                .unwrap_or([1.0, 1.0, 1.0]);
            let color = map
                .get("color")
                .and_then(unpack_f32::<4>)
                .unwrap_or_else(|| kind.default_color());

            props.push(SceneProp {
                id: node_id,
                kind,
                pos,
                rot,
                scale,
                color,
            });
        }

        props
    }

    /// Exports a full `LoroDoc` snapshot for newly joining or reconnecting peers.
    pub fn export_snapshot(&self) -> Result<Vec<u8>> {
        self.doc
            .export(ExportMode::Snapshot)
            .map_err(|e| anyhow::anyhow!("loro export snapshot failed: {e}"))
    }

    /// Imports a snapshot or incremental diff from a remote peer.
    pub fn import_bytes(&self, bytes: &[u8]) -> Result<()> {
        self.doc
            .import(bytes)
            .map_err(|e| anyhow::anyhow!("loro import failed: {e}"))?;
        Ok(())
    }
}

fn pack_f32s(slice: &[f32]) -> LoroValue {
    let bytes: Vec<u8> = slice.iter().flat_map(|f| f.to_le_bytes()).collect();
    LoroValue::Binary(bytes.into())
}

fn unpack_f32<const N: usize>(val: &LoroValue) -> Option<[f32; N]> {
    let LoroValue::Binary(bytes) = val else {
        return None;
    };
    if bytes.len() != N * 4 {
        return None;
    }
    let mut out = [0.0_f32; N];
    let (chunks, _) = bytes.as_chunks::<4>();
    for (i, chunk) in chunks.iter().enumerate() {
        out[i] = f32::from_le_bytes(*chunk);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_move_delete_ten_props_and_sync_snapshot() {
        let host = WorldCrdt::new(42, 32.0);
        let mut ids = Vec::new();
        for i in 0..12 {
            let kind = match i % 3 {
                0 => PropKind::Cube,
                1 => PropKind::Sphere,
                _ => PropKind::Cylinder,
            };
            let id = host
                .spawn_prop(
                    kind,
                    [i as f32, 32.0, 0.0],
                    [0.0, 0.0, 0.0, 1.0],
                    [1.0, 1.0, 1.0],
                    kind.default_color(),
                )
                .expect("spawn prop");
            ids.push(id);
        }

        // Move prop 0 and delete prop 1.
        host.move_prop(ids[0], [99.0, 1.0, -5.0], [0.0, 1.0, 0.0, 0.0])
            .expect("move prop");
        host.delete_prop(ids[1]).expect("delete prop");

        let host_props = host.list_props();
        assert_eq!(host_props.len(), 11);

        // Reconnecting peer imports full snapshot.
        let snap = host.export_snapshot().expect("export snapshot");
        let peer = WorldCrdt::new_empty();
        peer.import_bytes(&snap).expect("import snapshot");

        assert_eq!(peer.world_params(), Some((42, 32.0)));
        let peer_props = peer.list_props();
        assert_eq!(peer_props.len(), 11);

        let moved = peer_props
            .iter()
            .find(|p| p.id == ids[0])
            .expect("moved prop exists");
        assert_eq!(moved.pos, [99.0, 1.0, -5.0]);
        assert!(peer_props.iter().all(|p| p.id != ids[1]));
    }

    #[test]
    fn world_crdt_never_contains_avatar_container() {
        let crdt = WorldCrdt::new(7, 40.0);
        let root = crdt.doc.get_deep_value();
        let LoroValue::Map(map) = root else {
            panic!("root must be map");
        };
        assert!(!map.contains_key("avatars"));
        assert!(!map.contains_key("avatar"));
    }
}

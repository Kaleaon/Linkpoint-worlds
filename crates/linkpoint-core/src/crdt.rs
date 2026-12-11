use loro::{ExportMode, LoroDoc, LoroValue, TreeID};
use thiserror::Error;

use crate::manifold::ManifoldKind;

/// Errors returned by persistent `LoroDoc` world-state operations.
#[derive(Debug, Error)]
pub enum CrdtError {
    #[error("loro error: {0}")]
    Loro(String),
    #[error("invalid voxel local coordinate {0:?}; must be in 0..16")]
    InvalidVoxelCoord([u8; 3]),
}

/// Persistent CRDT world state backed by `loro::LoroDoc`.
///
/// Root containers:
/// - `world` (`LoroMap`): `seed` (i64), `manifold` (str), `radius` (f64), `gen_version` (i64)
/// - `scene` (`LoroTree`): cycle-free hierarchy with atomic binary LWW `pos`, `rot`, `scale`
/// - `terrain` (`LoroMap`): sparse 16x16x16 voxel chunk deltas keyed by `"cx,cy,cz"`
/// - `profile` (`LoroMap`): per-DID display name / avatar hash metadata
pub struct WorldCrdt {
    pub doc: LoroDoc,
}

impl Default for WorldCrdt {
    fn default() -> Self {
        Self::empty()
    }
}

impl WorldCrdt {
    /// Creates an empty CRDT document ready to receive a snapshot from a host peer.
    pub fn empty() -> Self {
        Self {
            doc: LoroDoc::new(),
        }
    }

    /// Creates a new world document initialized with deterministic generation parameters.
    pub fn new(seed: u64, manifold: ManifoldKind, radius: f32) -> Result<Self, CrdtError> {
        let doc = LoroDoc::new();
        let world = doc.get_map("world");
        world
            .insert("seed", seed as i64)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        world
            .insert("manifold", manifold.as_str())
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        world
            .insert("radius", radius as f64)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        world
            .insert("gen_version", 1_i64)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        doc.commit();
        Ok(Self { doc })
    }

    pub fn world_seed(&self) -> Option<u64> {
        let world = self.doc.get_map("world");
        match world.get("seed")?.into_value().ok()? {
            LoroValue::I64(v) => Some(v as u64),
            _ => None,
        }
    }

    pub fn planet_radius(&self) -> Option<f32> {
        let world = self.doc.get_map("world");
        match world.get("radius")?.into_value().ok()? {
            LoroValue::Double(v) => Some(v as f32),
            _ => None,
        }
    }

    pub fn manifold_kind(&self) -> Option<ManifoldKind> {
        let world = self.doc.get_map("world");
        match world.get("manifold")?.into_value().ok()? {
            LoroValue::String(s) => ManifoldKind::parse(&s),
            _ => None,
        }
    }

    /// Spawns a scene object with atomic LWW binary transforms (`pos` 12B, `rot` 16B, `scale` 12B).
    pub fn spawn_object(
        &self,
        parent: Option<TreeID>,
        asset_hash: &str,
        pos: [f32; 3],
        rot: [f32; 4],
        scale: [f32; 3],
    ) -> Result<TreeID, CrdtError> {
        let tree = self.doc.get_tree("scene");
        let node_id = tree
            .create(parent)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        let meta = tree
            .get_meta(node_id)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;

        meta.insert("asset_hash", asset_hash)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        meta.insert("pos", Self::pack_f32s(&pos))
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        meta.insert("rot", Self::pack_f32s(&rot))
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        meta.insert("scale", Self::pack_f32s(&scale))
            .map_err(|e| CrdtError::Loro(e.to_string()))?;

        self.doc.commit();
        Ok(node_id)
    }

    pub fn reparent_object(
        &self,
        node: TreeID,
        new_parent: Option<TreeID>,
    ) -> Result<(), CrdtError> {
        let tree = self.doc.get_tree("scene");
        tree.mov(node, new_parent)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        self.doc.commit();
        Ok(())
    }

    pub fn set_position(&self, node: TreeID, pos: [f32; 3]) -> Result<(), CrdtError> {
        let tree = self.doc.get_tree("scene");
        let meta = tree
            .get_meta(node)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        meta.insert("pos", Self::pack_f32s(&pos))
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        self.doc.commit();
        Ok(())
    }

    pub fn scene_object_count(&self) -> usize {
        self.doc.get_tree("scene").nodes().len()
    }

    /// Writes a sparse 12-bit voxel delta inside a 16x16x16 chunk.
    pub fn set_voxel(
        &self,
        chunk: [i32; 3],
        local: [u8; 3],
        material: u16,
        density: u16,
    ) -> Result<(), CrdtError> {
        if local[0] >= 16 || local[1] >= 16 || local[2] >= 16 {
            return Err(CrdtError::InvalidVoxelCoord(local));
        }
        let terrain = self.doc.get_map("terrain");
        let chunk_key = format!("{},{},{}", chunk[0], chunk[1], chunk[2]);
        let chunk_map = terrain
            .ensure_mergeable_map(&chunk_key)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;

        let voxel_idx =
            ((local[0] as u16) | ((local[1] as u16) << 4) | ((local[2] as u16) << 8)).to_string();
        let packed_val = (((material as u32) << 16) | (density as u32)) as i64;

        chunk_map
            .insert(&voxel_idx, packed_val)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        self.doc.commit();
        Ok(())
    }

    pub fn export_snapshot(&self) -> Result<Vec<u8>, CrdtError> {
        self.doc
            .export(ExportMode::Snapshot)
            .map_err(|e| CrdtError::Loro(e.to_string()))
    }

    pub fn import_bytes(&self, bytes: &[u8]) -> Result<(), CrdtError> {
        self.doc
            .import(bytes)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        Ok(())
    }

    fn pack_f32s(slice: &[f32]) -> LoroValue {
        let bytes: Vec<u8> = slice.iter().flat_map(|f| f.to_le_bytes()).collect();
        LoroValue::Binary(bytes.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_syncs_world_seed_and_scene_objects() {
        let host = WorldCrdt::new(1337, ManifoldKind::Sphere, 64.0).unwrap();
        let node = host
            .spawn_object(
                None,
                "blake3:0123456789abcdef",
                [1.0, 64.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
            )
            .unwrap();
        host.set_position(node, [2.0, 64.0, 0.0]).unwrap();
        host.set_voxel([0, 0, 0], [1, 2, 3], 7, 65535).unwrap();

        let snap = host.export_snapshot().unwrap();
        let peer = WorldCrdt::empty();
        peer.import_bytes(&snap).unwrap();

        assert_eq!(peer.world_seed(), Some(1337));
        assert_eq!(peer.planet_radius(), Some(64.0));
        assert_eq!(peer.manifold_kind(), Some(ManifoldKind::Sphere));
        assert_eq!(peer.scene_object_count(), 1);
    }

    #[test]
    fn rejects_out_of_range_voxel_coord() {
        let world = WorldCrdt::new(1, ManifoldKind::Flat, 100.0).unwrap();
        assert!(world.set_voxel([0, 0, 0], [16, 0, 0], 1, 1).is_err());
    }
}

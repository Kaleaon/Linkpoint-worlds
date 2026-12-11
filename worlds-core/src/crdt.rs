use loro::{ExportMode, LoroDoc, LoroValue, TreeID};

use crate::blob::AssetHash;
use crate::error::AssetError;

/// Persistent CRDT world document compatible with the Linkpoint Worlds `LoroTree` schema.
///
/// Each scene node stores a single shared `asset_hash` (BLAKE3 hash of the encrypted base blob)
/// alongside atomic LWW binary blobs for `pos`, `rot`, and `scale`.
pub struct WorldCrdt {
    doc: LoroDoc,
}

impl WorldCrdt {
    pub fn new(seed: u64, radius: f32) -> Self {
        let doc = LoroDoc::new();
        let world = doc.get_map("world");
        world.insert("seed", seed as i64).unwrap();
        world.insert("manifold", "sphere").unwrap();
        world.insert("radius", radius as f64).unwrap();
        doc.commit();
        Self { doc }
    }

    /// Spawns a UGC prop node in the `"scene"` `LoroTree` using a single shared `asset_hash`.
    pub fn spawn_object(
        &self,
        parent: Option<TreeID>,
        asset_hash: &AssetHash,
        pos: [f32; 3],
        rot: [f32; 4],
        scale: [f32; 3],
    ) -> TreeID {
        let tree = self.doc.get_tree("scene");
        let node_id = tree.create(parent).unwrap();
        let meta = tree.get_meta(node_id).unwrap();

        meta.insert("asset_hash", asset_hash.to_hex()).unwrap();
        meta.insert("pos", Self::pack_f32s(&pos)).unwrap();
        meta.insert("rot", Self::pack_f32s(&rot)).unwrap();
        meta.insert("scale", Self::pack_f32s(&scale)).unwrap();

        self.doc.commit();
        node_id
    }

    /// Reads the shared BLAKE3 `asset_hash` from a `"scene"` `LoroTree` node.
    pub fn get_object_asset_hash(&self, node: TreeID) -> Result<AssetHash, AssetError> {
        let tree = self.doc.get_tree("scene");
        let meta = tree
            .get_meta(node)
            .map_err(|e| AssetError::SceneObjectNotFound(e.to_string()))?;
        let val = meta
            .get("asset_hash")
            .ok_or_else(|| AssetError::SceneObjectNotFound(format!("{node:?}")))?;
        let deep = val.get_deep_value();
        match deep {
            LoroValue::String(s) => AssetHash::from_hex(&s),
            _ => Err(AssetError::InvalidFormat(
                "scene node asset_hash is not a string".into(),
            )),
        }
    }

    /// Exports a full Loro snapshot for syncing to joining peers.
    pub fn export_snapshot(&self) -> Vec<u8> {
        self.doc.export(ExportMode::Snapshot).unwrap()
    }

    /// Imports a Loro snapshot or update from a peer.
    pub fn import_bytes(&self, bytes: &[u8]) -> Result<(), AssetError> {
        self.doc
            .import(bytes)
            .map(|_| ())
            .map_err(|e| AssetError::Serialization(e.to_string()))
    }

    fn pack_f32s(vals: &[f32]) -> Vec<u8> {
        let mut out = Vec::with_capacity(vals.len() * 4);
        for v in vals {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }
}

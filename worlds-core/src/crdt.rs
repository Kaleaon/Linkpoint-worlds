use loro::{ExportMode, LoroDoc, LoroMap, LoroValue, TreeID};

use crate::blob::AssetHash;
use crate::error::AssetError;

/// Helper trait allowing `WorldCrdt::spawn_object` to accept either a string hash or an `&AssetHash`.
pub trait IntoAssetHash {
    fn into_asset_hash(self) -> String;
}

impl IntoAssetHash for &str {
    fn into_asset_hash(self) -> String {
        self.to_owned()
    }
}

impl IntoAssetHash for &String {
    fn into_asset_hash(self) -> String {
        self.clone()
    }
}

impl IntoAssetHash for &AssetHash {
    fn into_asset_hash(self) -> String {
        self.to_hex()
    }
}

/// Persistent CRDT world document compatible with the Linkpoint Worlds `LoroTree` schema,
/// preserving the `world`, `scene`, and `terrain` root containers.
///
/// Each scene node stores a single shared `asset_hash` (BLAKE3 hash of the encrypted base blob)
/// alongside atomic LWW binary blobs for `pos`, `rot`, and `scale`.
pub struct WorldCrdt {
    pub doc: LoroDoc,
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
        asset_hash: impl IntoAssetHash,
        pos: [f32; 3],
        rot: [f32; 4],
        scale: [f32; 3],
    ) -> TreeID {
        let tree = self.doc.get_tree("scene");
        let node_id = tree.create(parent).unwrap();
        let meta = tree.get_meta(node_id).unwrap();

        meta.insert("asset_hash", asset_hash.into_asset_hash())
            .unwrap();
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

    pub fn reparent_object(&self, node: TreeID, new_parent: Option<TreeID>) {
        let tree = self.doc.get_tree("scene");
        tree.mov(node, new_parent).unwrap();
        self.doc.commit();
    }

    pub fn set_position(&self, node: TreeID, pos: [f32; 3]) {
        let tree = self.doc.get_tree("scene");
        let meta = tree.get_meta(node).unwrap();
        meta.insert("pos", Self::pack_f32s(&pos)).unwrap();
        self.doc.commit();
    }

    pub fn set_voxel(&self, chunk: [i32; 3], local: [u8; 3], material: u16, density: u16) {
        let terrain = self.doc.get_map("terrain");
        let chunk_key = format!("{},{},{}", chunk[0], chunk[1], chunk[2]);

        #[allow(deprecated)]
        let chunk_map = terrain
            .get_or_create_container(&chunk_key, LoroMap::new())
            .unwrap();

        let voxel_idx =
            ((local[0] as u16) | ((local[1] as u16) << 4) | ((local[2] as u16) << 8)).to_string();
        let packed_val = (((material as u32) << 16) | (density as u32)) as i64;

        chunk_map.insert(&voxel_idx, packed_val).unwrap();
        self.doc.commit();
    }

    fn pack_f32s(slice: &[f32]) -> LoroValue {
        let bytes: Vec<u8> = slice.iter().flat_map(|f| f.to_le_bytes()).collect();
        LoroValue::Binary(bytes.into())
    }
}

use loro::{LoroDoc, LoroMap, LoroValue, TreeID};

use crate::safety::PeerSafetyStore;

/// Projected scene prop from the Loro CRDT `scene` tree.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneProp {
    pub node_id: TreeID,
    pub asset_hash: String,
    pub author: Option<String>,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub scale: [f32; 3],
}

/// Section 5 Loro CRDT schema wrapper preserving the `world`, `scene`, and `terrain`
/// root containers unchanged.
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

    pub fn spawn_object(
        &self,
        parent: Option<TreeID>,
        asset_hash: &str,
        pos: [f32; 3],
        rot: [f32; 4],
        scale: [f32; 3],
    ) -> TreeID {
        self.spawn_object_internal(parent, asset_hash, pos, rot, scale, None)
    }

    /// Spawn a scene object tagged with the author's Ed25519 key (`"ed25519:..."`) so local
    /// peer blocking can hide props authored by that key without mutating the shared CRDT.
    pub fn spawn_object_with_author(
        &self,
        parent: Option<TreeID>,
        asset_hash: &str,
        pos: [f32; 3],
        rot: [f32; 4],
        scale: [f32; 3],
        author_key: &str,
    ) -> TreeID {
        self.spawn_object_internal(parent, asset_hash, pos, rot, scale, Some(author_key))
    }

    fn spawn_object_internal(
        &self,
        parent: Option<TreeID>,
        asset_hash: &str,
        pos: [f32; 3],
        rot: [f32; 4],
        scale: [f32; 3],
        author_key: Option<&str>,
    ) -> TreeID {
        let tree = self.doc.get_tree("scene");
        let node_id = tree.create(parent).unwrap();
        let meta = tree.get_meta(node_id).unwrap();

        meta.insert("asset_hash", asset_hash).unwrap();
        meta.insert("pos", Self::pack_f32s(&pos)).unwrap();
        meta.insert("rot", Self::pack_f32s(&rot)).unwrap();
        meta.insert("scale", Self::pack_f32s(&scale)).unwrap();
        if let Some(author) = author_key {
            meta.insert("author", author).unwrap();
        }

        self.doc.commit();
        node_id
    }

    /// Return all live scene props, locally hiding any prop authored by a peer blocked in `safety`.
    pub fn visible_objects(&self, safety: &PeerSafetyStore) -> Vec<SceneProp> {
        let tree = self.doc.get_tree("scene");
        let mut out = Vec::new();
        for node_id in tree.nodes() {
            if tree.is_node_deleted(&node_id).unwrap_or(true) {
                continue;
            }
            let Ok(meta) = tree.get_meta(node_id) else {
                continue;
            };
            let deep = meta.get_deep_value();
            let Some(map) = deep.as_map() else {
                continue;
            };
            let author = map
                .get("author")
                .and_then(|v| v.as_string())
                .map(|s| s.to_string());
            if let Some(ref author_key) = author {
                if safety.is_blocked_key_str(author_key) {
                    continue;
                }
            }
            let asset_hash = map
                .get("asset_hash")
                .and_then(|v| v.as_string())
                .map(|s| s.to_string())
                .unwrap_or_default();
            let pos = map
                .get("pos")
                .and_then(Self::unpack_f32_3)
                .unwrap_or([0.0, 0.0, 0.0]);
            let rot = map
                .get("rot")
                .and_then(Self::unpack_f32_4)
                .unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let scale = map
                .get("scale")
                .and_then(Self::unpack_f32_3)
                .unwrap_or([1.0, 1.0, 1.0]);
            out.push(SceneProp {
                node_id,
                asset_hash,
                author,
                pos,
                rot,
                scale,
            });
        }
        out
    }

    fn unpack_f32_3(val: &LoroValue) -> Option<[f32; 3]> {
        let bytes = val.as_binary()?;
        if bytes.len() != 12 {
            return None;
        }
        let f = |o: usize| f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        Some([f(0), f(4), f(8)])
    }

    fn unpack_f32_4(val: &LoroValue) -> Option<[f32; 4]> {
        let bytes = val.as_binary()?;
        if bytes.len() != 16 {
            return None;
        }
        let f = |o: usize| f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        Some([f(0), f(4), f(8), f(12)])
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

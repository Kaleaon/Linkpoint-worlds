use loro::{LoroDoc, LoroMap, LoroValue, TreeID};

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
        let tree = self.doc.get_tree("scene");
        let node_id = tree.create(parent).unwrap();
        let meta = tree.get_meta(node_id).unwrap();

        meta.insert("asset_hash", asset_hash).unwrap();
        meta.insert("pos", Self::pack_f32s(&pos)).unwrap();
        meta.insert("rot", Self::pack_f32s(&rot)).unwrap();
        meta.insert("scale", Self::pack_f32s(&scale)).unwrap();

        self.doc.commit();
        node_id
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

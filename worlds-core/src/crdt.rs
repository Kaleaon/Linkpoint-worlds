use loro::{LoroDoc, LoroMap, LoroValue, TreeID};

/// Number of voxels in a 16×16×16 chunk (12-bit local index: `0..=4095`).
pub const CHUNK_VOXEL_COUNT: usize = 4096;

/// Exact byte length of the decimal strings `"0"` through `"4095"`:
/// `10*1 + 90*2 + 900*3 + 3096*4 = 15_274`.
const VOXEL_KEY_BUF_LEN: usize = 15_274;

struct VoxelKeyStorage {
    buf: [u8; VOXEL_KEY_BUF_LEN],
    offsets: [(u16, u8); CHUNK_VOXEL_COUNT],
}

const fn build_voxel_key_storage() -> VoxelKeyStorage {
    let mut buf = [0u8; VOXEL_KEY_BUF_LEN];
    let mut offsets = [(0u16, 0u8); CHUNK_VOXEL_COUNT];
    let mut pos = 0usize;
    let mut i = 0usize;

    while i < CHUNK_VOXEL_COUNT {
        let start = pos;
        if i == 0 {
            buf[pos] = b'0';
            pos += 1;
        } else {
            let mut digits = [0u8; 4];
            let mut n = i;
            let mut dlen = 0usize;
            while n > 0 {
                digits[dlen] = b'0' + (n % 10) as u8;
                n /= 10;
                dlen += 1;
            }
            while dlen > 0 {
                dlen -= 1;
                buf[pos] = digits[dlen];
                pos += 1;
            }
        }
        offsets[i] = (start as u16, (pos - start) as u8);
        i += 1;
    }

    assert!(pos == VOXEL_KEY_BUF_LEN);
    VoxelKeyStorage { buf, offsets }
}

const fn build_voxel_key_refs(
    storage: &'static VoxelKeyStorage,
) -> [&'static str; CHUNK_VOXEL_COUNT] {
    let mut keys = [""; CHUNK_VOXEL_COUNT];
    let mut i = 0usize;
    while i < CHUNK_VOXEL_COUNT {
        let (start, len) = storage.offsets[i];
        let start = start as usize;
        let end = start + len as usize;
        let slice = storage.buf.split_at(end).0.split_at(start).1;
        match std::str::from_utf8(slice) {
            Ok(s) => keys[i] = s,
            Err(_) => panic!("ASCII decimal digits are always valid UTF-8"),
        }
        i += 1;
    }
    keys
}

static VOXEL_KEY_STORAGE: VoxelKeyStorage = build_voxel_key_storage();

/// Precomputed static table of all 4,096 decimal voxel keys (`"0"`..`"4095"`).
pub static VOXEL_KEYS: [&str; CHUNK_VOXEL_COUNT] = build_voxel_key_refs(&VOXEL_KEY_STORAGE);

/// Stack-allocated buffer for formatting chunk coordinates `"cx,cy,cz"` without
/// heap allocation. Maximum length for three `i32` values plus two commas is
/// `11 * 3 + 2 = 35` bytes; 40 bytes leaves comfortable headroom.
#[derive(Debug, Clone, Copy)]
pub struct ChunkKeyBuf {
    buf: [u8; 40],
    len: usize,
}

impl ChunkKeyBuf {
    #[inline]
    pub fn format(chunk: [i32; 3]) -> Self {
        let mut out = Self {
            buf: [0u8; 40],
            len: 0,
        };
        out.push_i32(chunk[0]);
        out.push_byte(b',');
        out.push_i32(chunk[1]);
        out.push_byte(b',');
        out.push_i32(chunk[2]);
        out
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        // SAFETY: only ASCII digits, '-', and ',' are ever written into `self.buf`.
        std::str::from_utf8(&self.buf[..self.len]).expect("chunk key is valid ASCII")
    }

    #[inline]
    fn push_byte(&mut self, b: u8) {
        self.buf[self.len] = b;
        self.len += 1;
    }

    #[inline]
    fn push_i32(&mut self, value: i32) {
        if value < 0 {
            self.push_byte(b'-');
        }
        let mut n = value.unsigned_abs();
        if n == 0 {
            self.push_byte(b'0');
            return;
        }
        let mut digits = [0u8; 10];
        let mut dlen = 0usize;
        while n > 0 {
            digits[dlen] = b'0' + (n % 10) as u8;
            n /= 10;
            dlen += 1;
        }
        while dlen > 0 {
            dlen -= 1;
            self.push_byte(digits[dlen]);
        }
    }
}

/// Single voxel edit within a 16×16×16 chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoxelEdit {
    pub chunk: [i32; 3],
    pub local: [u8; 3],
    pub material: u16,
    pub density: u16,
}

impl VoxelEdit {
    #[inline]
    pub fn new(chunk: [i32; 3], local: [u8; 3], material: u16, density: u16) -> Self {
        Self {
            chunk,
            local,
            material,
            density,
        }
    }
}

/// Encode local `(lx, ly, lz)` coordinates (each in `0..16`) into the 12-bit voxel index.
#[inline]
pub fn encode_voxel_index(local: [u8; 3]) -> u16 {
    assert!(
        local[0] < 16 && local[1] < 16 && local[2] < 16,
        "local voxel coordinates {:?} out of bounds (expected 0..16)",
        local
    );
    (local[0] as u16) | ((local[1] as u16) << 4) | ((local[2] as u16) << 8)
}

/// Look up the precomputed `&'static str` key for a 12-bit voxel index (`0..4096`).
#[inline]
pub fn voxel_key(index: u16) -> &'static str {
    VOXEL_KEYS[index as usize]
}

/// Pack `(material, density)` into the schema's `i64` payload.
#[inline]
pub fn pack_voxel_value(material: u16, density: u16) -> i64 {
    (((material as u32) << 16) | (density as u32)) as i64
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

    /// Set a single voxel by delegating to [`Self::set_voxels_batch`].
    pub fn set_voxel(&self, chunk: [i32; 3], local: [u8; 3], material: u16, density: u16) {
        self.set_voxels_batch(&[VoxelEdit {
            chunk,
            local,
            material,
            density,
        }]);
    }

    /// Apply a batch of voxel edits grouped by chunk with a single `doc.commit()`.
    ///
    /// - Returns early on empty input so no empty commit runs.
    /// - Validates that all local coordinates are within `0..16` before mutating the document.
    /// - Looks up each touched chunk's `LoroMap` container once.
    /// - Uses stack-formatted chunk keys and precomputed static voxel keys (zero string allocations).
    /// - Preserves last-write-wins when the batch writes the same `(chunk, local)` voxel more than once.
    pub fn set_voxels_batch(&self, edits: &[VoxelEdit]) {
        Self::set_voxels_batch_on_doc(&self.doc, edits);
    }

    /// Apply a batch of voxel edits directly to a [`LoroDoc`] using the `terrain`
    /// `LoroMap` schema and a single `doc.commit()`.
    pub fn set_voxels_batch_on_doc(doc: &LoroDoc, edits: &[VoxelEdit]) {
        if edits.is_empty() {
            return;
        }

        if edits.len() == 1 {
            let edit = edits[0];
            let voxel_idx = encode_voxel_index(edit.local);
            let terrain = doc.get_map("terrain");
            let chunk_key = ChunkKeyBuf::format(edit.chunk);
            // Preserves the existing `terrain` LoroMap container schema.
            #[allow(deprecated)]
            let chunk_map = terrain
                .get_or_create_container(chunk_key.as_str(), LoroMap::new())
                .unwrap();
            chunk_map
                .insert(
                    voxel_key(voxel_idx),
                    pack_voxel_value(edit.material, edit.density),
                )
                .unwrap();
            doc.commit();
            return;
        }

        #[derive(Clone, Copy)]
        struct PreparedEdit {
            chunk: [i32; 3],
            voxel_idx: u16,
            order: usize,
            packed_val: i64,
        }

        // Validate all coordinates up front before mutating `doc`.
        let mut prepared = Vec::with_capacity(edits.len());
        for (order, edit) in edits.iter().enumerate() {
            prepared.push(PreparedEdit {
                chunk: edit.chunk,
                voxel_idx: encode_voxel_index(edit.local),
                order,
                packed_val: pack_voxel_value(edit.material, edit.density),
            });
        }

        // Group by chunk, then voxel index, preserving input order for duplicates.
        prepared.sort_unstable_by_key(|e| (e.chunk, e.voxel_idx, e.order));

        let terrain = doc.get_map("terrain");
        let mut i = 0usize;
        while i < prepared.len() {
            let chunk = prepared[i].chunk;
            let chunk_key = ChunkKeyBuf::format(chunk);
            // Preserves the existing `terrain` LoroMap container schema.
            #[allow(deprecated)]
            let chunk_map = terrain
                .get_or_create_container(chunk_key.as_str(), LoroMap::new())
                .unwrap();

            while i < prepared.len() && prepared[i].chunk == chunk {
                let voxel_idx = prepared[i].voxel_idx;
                let mut packed_val = prepared[i].packed_val;
                i += 1;
                // Keep only the last edit in the batch for duplicate `(chunk, voxel_idx)`.
                while i < prepared.len()
                    && prepared[i].chunk == chunk
                    && prepared[i].voxel_idx == voxel_idx
                {
                    packed_val = prepared[i].packed_val;
                    i += 1;
                }
                chunk_map.insert(voxel_key(voxel_idx), packed_val).unwrap();
            }
        }

        doc.commit();
    }

    fn pack_f32s(slice: &[f32]) -> LoroValue {
        let bytes: Vec<u8> = slice.iter().flat_map(|f| f.to_le_bytes()).collect();
        LoroValue::Binary(bytes.into())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn static_voxel_key_table_matches_decimal_strings() {
        for (i, &key) in VOXEL_KEYS.iter().enumerate() {
            assert_eq!(key, i.to_string());
        }
    }

    #[test]
    fn chunk_key_buf_formats_edge_coordinates() {
        assert_eq!(ChunkKeyBuf::format([0, 0, 0]).as_str(), "0,0,0");
        assert_eq!(ChunkKeyBuf::format([-1, 42, -999]).as_str(), "-1,42,-999");
        assert_eq!(
            ChunkKeyBuf::format([i32::MIN, 0, i32::MAX]).as_str(),
            format!("{},{},{}", i32::MIN, 0, i32::MAX)
        );
    }

    #[test]
    fn empty_batch_does_not_commit() {
        let world = WorldCrdt::new(42, 64.0);
        let commits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&commits);
        let _sub = world.doc.subscribe_local_update(Box::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            true
        }));

        world.set_voxels_batch(&[]);
        assert_eq!(commits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn duplicate_voxel_in_batch_keeps_last_edit() {
        let world = WorldCrdt::new(7, 64.0);
        let edits = [
            VoxelEdit::new([1, -2, 3], [4, 5, 6], 10, 100),
            VoxelEdit::new([1, -2, 3], [4, 5, 6], 20, 200),
            VoxelEdit::new([1, -2, 3], [4, 5, 6], 30, 300),
        ];
        world.set_voxels_batch(&edits);

        let terrain = world.doc.get_map("terrain");
        #[allow(deprecated)]
        let chunk_map = terrain
            .get_or_create_container("1,-2,3", LoroMap::new())
            .unwrap();
        let idx = encode_voxel_index([4, 5, 6]);
        let val = chunk_map.get(voxel_key(idx)).unwrap().into_value().unwrap();
        assert_eq!(val, LoroValue::I64(pack_voxel_value(30, 300)));
    }

    #[test]
    #[should_panic(expected = "out of bounds")]
    fn out_of_bounds_local_coord_panics_before_mutating() {
        let world = WorldCrdt::new(1, 64.0);
        let edits = [
            VoxelEdit::new([0, 0, 0], [0, 0, 0], 1, 1),
            VoxelEdit::new([0, 0, 0], [16, 0, 0], 2, 2),
        ];
        world.set_voxels_batch(&edits);
    }
}

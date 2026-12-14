//! Persistent world state: Loro CRDT schema (ARCHITECTURE §3.1) plus the
//! admission rules the source guide lacked. A CRDT merges whatever it is
//! given, so *who may write* is enforced here, before import:
//! owner + granted editors may write scene/terrain; guests are read-only;
//! diffs are size-capped and entity-capped on a fork before they touch the
//! real document. Profile entries are self-writable only (enforced by the
//! session layer keying them to the authenticated peer; see net.rs).

use std::collections::HashSet;

use loro::{ExportMode, LoroDoc, LoroValue, TreeID, VersionVector};

use crate::manifold::Manifold;
use crate::safety::PeerSafetyStore;
use crate::terrain::PlanetParams;

/// A scene prop read from `WorldDoc`'s `"scene"` LoroTree for rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneProp {
    pub node: TreeID,
    pub asset_hash: String,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub scale: [f32; 3],
    pub author: Option<String>,
}

pub const MAX_DIFF_BYTES: usize = 1024 * 1024;
pub const MAX_SCENE_ENTITIES: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmissionError {
    /// Peer is neither owner nor granted editor.
    NotEditor { peer: String },
    /// Diff exceeds the import size cap.
    DiffTooLarge { bytes: usize },
    /// Import would push the scene past the entity cap.
    TooManyEntities { count: usize },
    /// Loro rejected the bytes.
    ImportFailed(String),
}

impl std::fmt::Display for AdmissionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AdmissionError::NotEditor { peer } => {
                write!(f, "refused: {peer} is not owner/editor")
            }
            AdmissionError::DiffTooLarge { bytes } => {
                write!(f, "refused: diff {bytes}B over {MAX_DIFF_BYTES}B cap")
            }
            AdmissionError::TooManyEntities { count } => {
                write!(f, "refused: scene would hold {count} entities")
            }
            AdmissionError::ImportFailed(e) => write!(f, "import failed: {e}"),
        }
    }
}
impl std::error::Error for AdmissionError {}

pub struct WorldDoc {
    doc: LoroDoc,
    owner: String,
    editors: HashSet<String>,
}

impl WorldDoc {
    /// Create a fresh world document owned by `owner` (endpoint key string).
    pub fn new(params: PlanetParams, manifold: Manifold, name: &str, owner: &str) -> Self {
        let doc = LoroDoc::new();
        let world = doc.get_map("world");
        // u64 seed as string: JSON/JS number paths must never round it
        // (same rule as world-format's manifest).
        let _ = world.insert("seed", params.seed.to_string());
        let _ = world.insert("gen_version", params.gen_version as i64);
        let _ = world.insert("manifold", manifold.as_str());
        let _ = world.insert("radius", params.radius);
        let _ = world.insert("name", name);
        let _ = world.insert("owner", owner);
        // Touch the other roots so snapshots carry the full schema shape.
        let _ = doc.get_tree("scene");
        let _ = doc.get_map("terrain");
        let _ = doc.get_map("profile");
        doc.commit();
        Self {
            doc,
            owner: owner.to_string(),
            editors: HashSet::new(),
        }
    }

    /// Wrap an existing document (e.g. after importing a host snapshot).
    /// Owner is read from the `world` map; a document without one is owned
    /// by nobody and therefore writable by nobody until re-homed.
    pub fn from_doc(doc: LoroDoc) -> Self {
        let owner = doc
            .get_map("world")
            .get("owner")
            .and_then(|v| match v {
                loro::ValueOrContainer::Value(LoroValue::String(s)) => Some(s.to_string()),
                _ => None,
            })
            .unwrap_or_default();
        Self {
            doc,
            owner,
            editors: HashSet::new(),
        }
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }
    pub fn grant_editor(&mut self, peer: &str) {
        self.editors.insert(peer.to_string());
    }
    pub fn can_write(&self, peer: &str) -> bool {
        !self.owner.is_empty() && (peer == self.owner || self.editors.contains(peer))
    }

    /// Granted editor ids (host-side admission state; persisted by the
    /// identity/state layer, never read back from the CRDT itself).
    pub fn editors(&self) -> Vec<String> {
        let mut editors: Vec<String> = self.editors.iter().cloned().collect();
        editors.sort();
        editors
    }

    /// Record a peer's display name in the `profile` map, keyed by the
    /// authenticated endpoint id (self-writable only: the session layer
    /// passes the connection's key, never a self-asserted one).
    pub fn set_profile_name(&self, peer: &str, display_name: &str) {
        let profile = self.doc.get_map("profile");
        if let Ok(entry) = profile.ensure_mergeable_map(peer) {
            let _ = entry.insert("display_name", display_name);
            self.doc.commit();
        }
    }

    pub fn profile_name(&self, peer: &str) -> Option<String> {
        let profile = self.doc.get_map("profile");
        match profile.get(peer)? {
            loro::ValueOrContainer::Container(loro::Container::Map(entry)) => {
                match entry.get("display_name")? {
                    loro::ValueOrContainer::Value(LoroValue::String(s)) => Some(s.to_string()),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub fn doc(&self) -> &LoroDoc {
        &self.doc
    }

    pub fn scene_entity_count(&self) -> usize {
        self.doc.get_tree("scene").nodes().len()
    }

    /// Spawn a scene object. Transforms are atomic LWW binary blobs per
    /// component (pos 12B / rot 16B / scale 12B), never lists, so concurrent
    /// move/rotate merge cleanly.
    pub fn spawn_object(
        &self,
        parent: Option<TreeID>,
        asset_hash: &str,
        pos: [f32; 3],
        rot: [f32; 4],
        scale: [f32; 3],
        owner: &str,
    ) -> TreeID {
        let tree = self.doc.get_tree("scene");
        let node = tree.create(parent).expect("tree create");
        let meta = tree.get_meta(node).expect("tree meta");
        let _ = meta.insert("asset_hash", asset_hash);
        let _ = meta.insert("pos", pack_f32s(&pos));
        let _ = meta.insert("rot", pack_f32s(&rot));
        let _ = meta.insert("scale", pack_f32s(&scale));
        let _ = meta.insert("owner", owner);
        self.doc.commit();
        node
    }

    /// Reparent a scene object (salvaged from the Stitch `crdt` module in
    /// the D11 consolidation; `world_doc` is otherwise its superset).
    pub fn reparent_object(&self, node: TreeID, new_parent: Option<TreeID>) {
        let tree = self.doc.get_tree("scene");
        let _ = tree.mov(node, new_parent);
        self.doc.commit();
    }

    pub fn set_position(&self, node: TreeID, pos: [f32; 3]) {
        let tree = self.doc.get_tree("scene");
        if let Ok(meta) = tree.get_meta(node) {
            let _ = meta.insert("pos", pack_f32s(&pos));
            self.doc.commit();
        }
    }

    /// Sparse terrain delta: chunk "cx,cy,cz" -> 12-bit local index ->
    /// (material u16 << 16) | density u16.
    pub fn set_voxel(&self, chunk: [i32; 3], local: [u8; 3], material: u16, density: u16) {
        let terrain = self.doc.get_map("terrain");
        let key = format!("{},{},{}", chunk[0], chunk[1], chunk[2]);
        if let Ok(chunk_map) = terrain.ensure_mergeable_map(&key) {
            let idx = ((local[0] as u16) | ((local[1] as u16) << 4) | ((local[2] as u16) << 8))
                .to_string();
            let packed = (((material as u32) << 16) | density as u32) as i64;
            let _ = chunk_map.insert(&idx, packed);
            self.doc.commit();
        }
    }

    /// Encoded version vector, sent by a rejoining peer so the host can
    /// answer with a delta instead of a full snapshot (salvaged from the
    /// Stitch `sync` module's version-vector exchange, D11).
    pub fn version_vector(&self) -> Vec<u8> {
        self.doc.oplog_vv().encode()
    }

    /// Delta export for a peer at `vv_bytes`. `None` when the vector is
    /// undecodable or empty (fresh peer): caller serves a snapshot.
    pub fn export_updates_since(&self, vv_bytes: &[u8]) -> Option<Vec<u8>> {
        let vv = VersionVector::decode(vv_bytes).ok()?;
        if vv.is_empty() {
            return None;
        }
        self.doc.export(ExportMode::updates(&vv)).ok()
    }

    pub fn export_snapshot(&self) -> Vec<u8> {
        self.doc
            .export(ExportMode::Snapshot)
            .expect("snapshot export")
    }

    /// Admit a diff/snapshot from `peer`. This is the security boundary:
    /// attribution comes from the authenticated transport, never from the
    /// bytes themselves.
    pub fn import_diff(&self, peer: &str, bytes: &[u8]) -> Result<(), AdmissionError> {
        if !self.can_write(peer) {
            return Err(AdmissionError::NotEditor {
                peer: peer.to_string(),
            });
        }
        if bytes.len() > MAX_DIFF_BYTES {
            return Err(AdmissionError::DiffTooLarge { bytes: bytes.len() });
        }
        // Validate on a fork first so a hostile diff cannot balloon the
        // real document before we count entities.
        let fork = self.doc.fork();
        fork.import(bytes)
            .map_err(|e| AdmissionError::ImportFailed(e.to_string()))?;
        let count = fork.get_tree("scene").nodes().len();
        if count > MAX_SCENE_ENTITIES {
            return Err(AdmissionError::TooManyEntities { count });
        }
        self.doc
            .import(bytes)
            .map_err(|e| AdmissionError::ImportFailed(e.to_string()))?;
        Ok(())
    }

    /// Import a host snapshot as a guest. Guests may *receive* state; the
    /// admission rule above governs what they may *write back*. Snapshot
    /// size is still capped.
    pub fn import_snapshot_as_guest(&self, bytes: &[u8]) -> Result<(), AdmissionError> {
        if bytes.len() > MAX_DIFF_BYTES * 8 {
            return Err(AdmissionError::DiffTooLarge { bytes: bytes.len() });
        }
        self.doc
            .import(bytes)
            .map_err(|e| AdmissionError::ImportFailed(e.to_string()))?;
        Ok(())
    }

    /// Return all scene props from the `"scene"` tree, locally hiding any props
    /// authored by peers blocked in `safety` without mutating the shared CRDT.
    pub fn visible_objects(&self, safety: &PeerSafetyStore) -> Vec<SceneProp> {
        let tree = self.doc.get_tree("scene");
        let mut out = Vec::new();
        for node in tree.nodes() {
            let Ok(meta) = tree.get_meta(node) else {
                continue;
            };
            let author =
                read_meta_string(&meta, "owner").or_else(|| read_meta_string(&meta, "author"));
            if let Some(ref key) = author {
                if safety.is_blocked_key_str(key) {
                    continue;
                }
            }
            let asset_hash = read_meta_string(&meta, "asset_hash").unwrap_or_default();
            let pos = read_meta_f32s::<3>(&meta, "pos").unwrap_or([0.0; 3]);
            let rot = read_meta_f32s::<4>(&meta, "rot").unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let scale = read_meta_f32s::<3>(&meta, "scale").unwrap_or([1.0; 3]);
            out.push(SceneProp {
                node,
                asset_hash,
                pos,
                rot,
                scale,
                author,
            });
        }
        out
    }
}

fn read_meta_string(meta: &loro::LoroMap, key: &str) -> Option<String> {
    match meta.get(key)? {
        loro::ValueOrContainer::Value(LoroValue::String(s)) => Some(s.to_string()),
        _ => None,
    }
}

fn read_meta_f32s<const N: usize>(meta: &loro::LoroMap, key: &str) -> Option<[f32; N]> {
    match meta.get(key)? {
        loro::ValueOrContainer::Value(LoroValue::Binary(bytes)) if bytes.len() == N * 4 => {
            let mut arr = [0.0f32; N];
            for (i, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
                arr[i] = f32::from_le_bytes(*chunk);
            }
            Some(arr)
        }
        _ => None,
    }
}

fn pack_f32s(slice: &[f32]) -> LoroValue {
    let bytes: Vec<u8> = slice.iter().flat_map(|f| f.to_le_bytes()).collect();
    LoroValue::Binary(bytes.into())
}

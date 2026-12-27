//! Persistent world state: Loro CRDT schema (ARCHITECTURE §3.1) plus the
//! admission rules the source guide lacked. A CRDT merges whatever it is
//! given, so *who may write* is enforced here, before import:
//! owner + granted editors may write scene/terrain; guests are read-only;
//! diffs are size-capped and entity-capped on a fork before they touch the
//! real document. Profile entries are self-writable only (enforced by the
//! session layer keying them to the authenticated peer; see net.rs).

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use loro::{
    CommitOptions, ExportMode, IdSpan, LoroDoc, LoroEncodeError, LoroValue, Subscription, TreeID,
    UndoManager, VersionVector,
};
use tokio::sync::mpsc;

use crate::manifold::Manifold;
use crate::safety::PeerSafetyStore;
use crate::terrain::PlanetParams;

/// Minimum allowed prop scale per axis (meters) so physics colliders never receive
/// zero or negative extents.
pub const MIN_PROP_SCALE: f32 = 0.1;
/// Maximum allowed prop scale per axis (meters).
pub const MAX_PROP_SCALE: f32 = 20.0;
/// Default RGBA tint for scene props without an explicit `"color"` metadata entry.
pub const DEFAULT_PROP_COLOR: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
/// Loro commit origin prefix for remote CRDT imports (excluded from local `UndoManager`).
pub const REMOTE_IMPORT_ORIGIN: &str = "remote";
/// Loro commit origin for avatar profile updates (excluded from local build `UndoManager`).
pub const PROFILE_ORIGIN: &str = "profile";

/// Clamps each axis of `scale` into `[MIN_PROP_SCALE, MAX_PROP_SCALE]`.
pub fn clamp_prop_scale(scale: [f32; 3]) -> [f32; 3] {
    [
        scale[0].clamp(MIN_PROP_SCALE, MAX_PROP_SCALE),
        scale[1].clamp(MIN_PROP_SCALE, MAX_PROP_SCALE),
        scale[2].clamp(MIN_PROP_SCALE, MAX_PROP_SCALE),
    ]
}

fn normalize_quaternion(rot: [f32; 4]) -> Option<[f32; 4]> {
    if !rot.iter().all(|v| v.is_finite()) {
        return None;
    }
    let norm_sq = rot[0] * rot[0] + rot[1] * rot[1] + rot[2] * rot[2] + rot[3] * rot[3];
    if !norm_sq.is_finite() || norm_sq <= 1e-12 {
        return None;
    }
    let inv = norm_sq.sqrt().recip();
    Some([rot[0] * inv, rot[1] * inv, rot[2] * inv, rot[3] * inv])
}

/// A scene prop read from `WorldDoc`'s `"scene"` LoroTree for rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneProp {
    pub node: TreeID,
    pub asset_hash: String,
    pub pos: [f64; 3],
    pub rot: [f32; 4],
    pub scale: [f32; 3],
    pub color: [f32; 4],
    pub author: Option<String>,
}

pub const MAX_DIFF_BYTES: usize = 1024 * 1024;
pub const MAX_SCENE_ENTITIES: usize = 10_000;
pub const MAX_LANDMARKS: usize = 256;
pub const MAX_LANDMARK_NAME_BYTES: usize = 64;

/// A persistent named teleport landmark stored in `WorldDoc`'s `"landmarks"` LoroMap.
#[derive(Debug, Clone, PartialEq)]
pub struct Landmark {
    pub name: String,
    pub pos: [f64; 3],
    pub rot: [f32; 4],
    pub creator_id: String,
}

/// Number of voxels in a 16×16×16 chunk (12-bit local index: `0..=4095`).
pub const CHUNK_VOXEL_COUNT: usize = 4096;

/// Default bounded capacity for outbound local CRDT update notifications.
pub const DEFAULT_DIFF_CHANNEL_CAPACITY: usize = 64;

/// Default flush interval for coalescing bursty local CRDT commits.
pub const DEFAULT_FLUSH_INTERVAL: Duration = Duration::from_millis(16);

/// Default maximum payload size (excluding a 1-byte framing tag) for gossip
/// broadcasts (matching `iroh-gossip`'s 4096-byte default message limit).
pub const DEFAULT_GOSSIP_MAX_PAYLOAD_BYTES: usize = 4095;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmissionError {
    /// Peer is neither owner nor granted editor.
    NotEditor { peer: String },
    /// Diff exceeds the import size cap.
    DiffTooLarge { bytes: usize },
    /// Import would push the scene past the entity cap.
    TooManyEntities { count: usize },
    /// Import would push the world past the landmark count cap.
    TooManyLandmarks { count: usize },
    /// Transform component is NaN or infinite.
    NonFiniteTransform,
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
            AdmissionError::TooManyLandmarks { count } => {
                write!(
                    f,
                    "refused: world would hold {count} landmarks (cap {MAX_LANDMARKS})"
                )
            }
            AdmissionError::NonFiniteTransform => {
                write!(f, "refused: non-finite transform component")
            }
            AdmissionError::ImportFailed(e) => write!(f, "import failed: {e}"),
        }
    }
}
impl std::error::Error for AdmissionError {}

trait UndoBackend: Send {
    fn begin_gesture(&mut self) -> Result<(), AdmissionError>;
    fn end_gesture(&mut self);
    fn undo(&mut self) -> Result<bool, AdmissionError>;
    fn redo(&mut self) -> Result<bool, AdmissionError>;
    fn can_undo(&self) -> bool;
    fn can_redo(&self) -> bool;
}

struct UndoState {
    manager: UndoManager,
    gesture_active: bool,
}

impl UndoBackend for UndoState {
    fn begin_gesture(&mut self) -> Result<(), AdmissionError> {
        if !self.gesture_active {
            self.manager
                .group_start()
                .map_err(|e| AdmissionError::ImportFailed(e.to_string()))?;
            self.gesture_active = true;
        }
        Ok(())
    }

    fn end_gesture(&mut self) {
        if self.gesture_active {
            self.manager.group_end();
            self.gesture_active = false;
        }
    }

    fn undo(&mut self) -> Result<bool, AdmissionError> {
        if self.gesture_active {
            self.manager.group_end();
            self.gesture_active = false;
        }
        self.manager
            .undo()
            .map_err(|e| AdmissionError::ImportFailed(e.to_string()))
    }

    fn redo(&mut self) -> Result<bool, AdmissionError> {
        if self.gesture_active {
            self.manager.group_end();
            self.gesture_active = false;
        }
        self.manager
            .redo()
            .map_err(|e| AdmissionError::ImportFailed(e.to_string()))
    }

    fn can_undo(&self) -> bool {
        self.manager.can_undo()
    }

    fn can_redo(&self) -> bool {
        self.manager.can_redo()
    }
}

fn new_undo_state(doc: &LoroDoc) -> Arc<Mutex<Box<dyn UndoBackend>>> {
    let mut manager = UndoManager::new(doc);
    manager.set_merge_interval(0);
    manager.add_exclude_origin_prefix(REMOTE_IMPORT_ORIGIN);
    manager.add_exclude_origin_prefix(PROFILE_ORIGIN);
    Arc::new(Mutex::new(Box::new(UndoState {
        manager,
        gesture_active: false,
    })))
}

pub struct WorldDoc {
    doc: LoroDoc,
    owner: String,
    editors: HashSet<String>,
    undo: Arc<Mutex<Box<dyn UndoBackend>>>,
}

/// Persistent per-peer profile metadata stored in the CRDT `profile` map,
/// keyed by the authenticated peer endpoint ID.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PeerProfile {
    pub display_name: Option<String>,
    pub avatar_manifest_hash: Option<String>,
    pub capsule_color: Option<[f32; 4]>,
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
        let _ = doc.get_map("landmarks");
        doc.commit();
        let undo = new_undo_state(&doc);
        Self {
            doc,
            owner: owner.to_string(),
            editors: HashSet::new(),
            undo,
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
        let undo = new_undo_state(&doc);
        Self {
            doc,
            owner,
            editors: HashSet::new(),
            undo,
        }
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }
    pub fn grant_editor(&mut self, peer: &str) {
        self.editors.insert(peer.to_string());
    }
    pub fn revoke_editor(&mut self, peer: &str) -> bool {
        self.editors.remove(peer)
    }
    pub fn can_write(&self, peer: &str) -> bool {
        !self.owner.is_empty() && (peer == self.owner || self.editors.contains(peer))
    }

    /// Atomically replace the underlying `LoroDoc` from a checkpoint snapshot while
    /// preserving the host's current `owner` and `editors` admission list so revoked
    /// editors never regain write access after rollback.
    pub fn replace_from_checkpoint_snapshot(
        &mut self,
        snapshot_bytes: &[u8],
    ) -> Result<(), AdmissionError> {
        if snapshot_bytes.len() > MAX_DIFF_BYTES * 8 {
            return Err(AdmissionError::DiffTooLarge {
                bytes: snapshot_bytes.len(),
            });
        }
        let fresh = LoroDoc::new();
        fresh
            .import(snapshot_bytes)
            .map_err(|e| AdmissionError::ImportFailed(e.to_string()))?;
        let count = fresh.get_tree("scene").nodes().len();
        if count > MAX_SCENE_ENTITIES {
            return Err(AdmissionError::TooManyEntities { count });
        }
        validate_landmarks_on_doc(&fresh)?;
        if !self.owner.is_empty() {
            let world_map = fresh.get_map("world");
            let _ = world_map.insert("owner", self.owner.as_str());
            fresh.commit();
        }
        self.doc = fresh;
        self.undo = new_undo_state(&self.doc);
        Ok(())
    }

    /// Atomically replace the underlying `LoroDoc` with an already-validated
    /// `LoroDoc` instance while preserving `owner` and `editors`.
    pub fn replace_doc(&mut self, fresh: LoroDoc) {
        if !self.owner.is_empty() {
            let world_map = fresh.get_map("world");
            let _ = world_map.insert("owner", self.owner.as_str());
            fresh.commit();
        }
        self.doc = fresh;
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
        if peer.is_empty() {
            return;
        }
        let profile = self.doc.get_map("profile");
        if let Ok(entry) = profile.ensure_mergeable_map(peer) {
            let _ = entry.insert("display_name", display_name);
            self.doc
                .commit_with(CommitOptions::new().origin(PROFILE_ORIGIN));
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

    /// Record or clear a peer's `AvatarManifest` BLAKE3 hash in the `profile`
    /// map, keyed by the authenticated endpoint id.
    pub fn set_profile_avatar_manifest_hash(&self, peer: &str, avatar_manifest_hash: Option<&str>) {
        if peer.is_empty() {
            return;
        }
        let profile = self.doc.get_map("profile");
        if let Ok(entry) = profile.ensure_mergeable_map(peer) {
            match avatar_manifest_hash.filter(|s| !s.trim().is_empty()) {
                Some(hash) => {
                    let _ = entry.insert("avatar_manifest_hash", hash);
                }
                None => {
                    let _ = entry.delete("avatar_manifest_hash");
                }
            }
            self.doc
                .commit_with(CommitOptions::new().origin(PROFILE_ORIGIN));
        }
    }

    pub fn profile_avatar_manifest_hash(&self, peer: &str) -> Option<String> {
        let profile = self.doc.get_map("profile");
        match profile.get(peer)? {
            loro::ValueOrContainer::Container(loro::Container::Map(entry)) => {
                match entry.get("avatar_manifest_hash")? {
                    loro::ValueOrContainer::Value(LoroValue::String(s)) => Some(s.to_string()),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Record a peer's RGBA `capsule_color` (`[f32; 4]`) in the `profile` map,
    /// keyed by the authenticated endpoint id. Rejects non-finite channels.
    pub fn set_profile_capsule_color(&self, peer: &str, color: [f32; 4]) -> bool {
        if peer.is_empty() || !color.iter().all(|c| c.is_finite()) {
            return false;
        }
        let profile = self.doc.get_map("profile");
        if let Ok(entry) = profile.ensure_mergeable_map(peer) {
            let _ = entry.insert("capsule_color", pack_f32s(&color));
            self.doc
                .commit_with(CommitOptions::new().origin(PROFILE_ORIGIN));
            true
        } else {
            false
        }
    }

    pub fn profile_capsule_color(&self, peer: &str) -> Option<[f32; 4]> {
        let profile = self.doc.get_map("profile");
        match profile.get(peer)? {
            loro::ValueOrContainer::Container(loro::Container::Map(entry)) => {
                match entry.get("capsule_color")? {
                    loro::ValueOrContainer::Value(LoroValue::Binary(bytes))
                        if bytes.len() == 16 =>
                    {
                        let r = f32::from_le_bytes(bytes[0..4].try_into().ok()?);
                        let g = f32::from_le_bytes(bytes[4..8].try_into().ok()?);
                        let b = f32::from_le_bytes(bytes[8..12].try_into().ok()?);
                        let a = f32::from_le_bytes(bytes[12..16].try_into().ok()?);
                        if [r, g, b, a].iter().all(|c| c.is_finite()) {
                            Some([r, g, b, a])
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Atomically update a peer's `display_name`, `avatar_manifest_hash`, and
    /// `capsule_color` in the `profile` map under the authenticated `peer` key.
    pub fn set_profile(&self, peer: &str, data: &PeerProfile) -> bool {
        if peer.is_empty() {
            return false;
        }
        if let Some(color) = data.capsule_color {
            if !color.iter().all(|c| c.is_finite()) {
                return false;
            }
        }
        let profile = self.doc.get_map("profile");
        let Ok(entry) = profile.ensure_mergeable_map(peer) else {
            return false;
        };
        if let Some(name) = &data.display_name {
            let _ = entry.insert("display_name", name.as_str());
        }
        match data
            .avatar_manifest_hash
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            Some(hash) => {
                let _ = entry.insert("avatar_manifest_hash", hash);
            }
            None => {
                let _ = entry.delete("avatar_manifest_hash");
            }
        }
        if let Some(color) = data.capsule_color {
            let _ = entry.insert("capsule_color", pack_f32s(&color));
        }
        self.doc
            .commit_with(CommitOptions::new().origin(PROFILE_ORIGIN));
        true
    }

    /// Read a peer's complete [`PeerProfile`] from the CRDT `profile` map.
    pub fn profile(&self, peer: &str) -> Option<PeerProfile> {
        let profile = self.doc.get_map("profile");
        let loro::ValueOrContainer::Container(loro::Container::Map(entry)) = profile.get(peer)?
        else {
            return None;
        };
        let display_name = match entry.get("display_name") {
            Some(loro::ValueOrContainer::Value(LoroValue::String(s))) => Some(s.to_string()),
            _ => None,
        };
        let avatar_manifest_hash = match entry.get("avatar_manifest_hash") {
            Some(loro::ValueOrContainer::Value(LoroValue::String(s))) => Some(s.to_string()),
            _ => None,
        };
        let capsule_color = match entry.get("capsule_color") {
            Some(loro::ValueOrContainer::Value(LoroValue::Binary(bytes))) if bytes.len() == 16 => {
                let r = f32::from_le_bytes(bytes[0..4].try_into().ok()?);
                let g = f32::from_le_bytes(bytes[4..8].try_into().ok()?);
                let b = f32::from_le_bytes(bytes[8..12].try_into().ok()?);
                let a = f32::from_le_bytes(bytes[12..16].try_into().ok()?);
                [r, g, b, a]
                    .iter()
                    .all(|c| c.is_finite())
                    .then_some([r, g, b, a])
            }
            _ => None,
        };
        Some(PeerProfile {
            display_name,
            avatar_manifest_hash,
            capsule_color,
        })
    }

    pub fn doc(&self) -> &LoroDoc {
        &self.doc
    }

    pub fn scene_entity_count(&self) -> usize {
        self.doc.get_tree("scene").nodes().len()
    }

    pub fn landmark_count(&self) -> usize {
        match self.doc.get_map("landmarks").get_deep_value() {
            LoroValue::Map(map) => map.len(),
            _ => 0,
        }
    }

    /// Save or overwrite a named teleport landmark in the `"landmarks"` `LoroMap`.
    /// Rejects non-finite coordinates, empty/oversized names, or exceeding `MAX_LANDMARKS`.
    pub fn save_landmark(
        &self,
        name: &str,
        pos: [f64; 3],
        rot: [f32; 4],
        creator_id: &str,
    ) -> Result<Landmark, AdmissionError> {
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_LANDMARK_NAME_BYTES
            || trimmed.chars().any(char::is_control)
        {
            return Err(AdmissionError::ImportFailed(
                "invalid landmark name".to_string(),
            ));
        }
        if !pos.iter().all(|v| v.is_finite()) || !rot.iter().all(|v| v.is_finite()) {
            return Err(AdmissionError::NonFiniteTransform);
        }
        let landmarks = self.doc.get_map("landmarks");
        if landmarks.get(trimmed).is_none() {
            let count = self.landmark_count();
            if count >= MAX_LANDMARKS {
                return Err(AdmissionError::TooManyLandmarks { count: count + 1 });
            }
        }
        let entry = landmarks
            .ensure_mergeable_map(trimmed)
            .map_err(|e| AdmissionError::ImportFailed(e.to_string()))?;
        let _ = entry.insert("name", trimmed);
        let _ = entry.insert("pos", pack_f64s(&pos));
        let _ = entry.insert("rot", pack_f32s(&rot));
        let _ = entry.insert("creator", creator_id);
        self.doc.commit();
        Ok(Landmark {
            name: trimmed.to_string(),
            pos,
            rot,
            creator_id: creator_id.to_string(),
        })
    }

    /// Read a named landmark from the `"landmarks"` `LoroMap`.
    pub fn get_landmark(&self, name: &str) -> Option<Landmark> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return None;
        }
        let landmarks = self.doc.get_map("landmarks");
        let loro::ValueOrContainer::Container(loro::Container::Map(entry)) =
            landmarks.get(trimmed)?
        else {
            return None;
        };
        let LoroValue::Map(map) = entry.get_deep_value() else {
            return None;
        };
        decode_landmark_entry(trimmed, &map)
    }

    /// List all valid landmarks in the `"landmarks"` `LoroMap`, sorted by name.
    pub fn list_landmarks(&self) -> Vec<Landmark> {
        let landmarks = self.doc.get_map("landmarks");
        let LoroValue::Map(root) = landmarks.get_deep_value() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (key, val) in root.iter() {
            let LoroValue::Map(map) = val else {
                continue;
            };
            if let Some(lm) = decode_landmark_entry(key, map) {
                out.push(lm);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Delete a named landmark from the `"landmarks"` `LoroMap`.
    pub fn delete_landmark(&self, name: &str) -> bool {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return false;
        }
        let landmarks = self.doc.get_map("landmarks");
        if landmarks.get(trimmed).is_none() {
            return false;
        }
        if landmarks.delete(trimmed).is_ok() {
            self.doc.commit();
            true
        } else {
            false
        }
    }

    /// Spawn a scene object. Transforms are atomic LWW binary blobs per
    /// component (`pos` 24 B little-endian `f64` / `rot` 16 B `f32` / `scale` 12 B `f32`),
    /// never lists, so concurrent move/rotate merge cleanly. Non-finite coordinates are rejected.
    pub fn spawn_object(
        &self,
        parent: Option<TreeID>,
        asset_hash: &str,
        pos: [f64; 3],
        rot: [f32; 4],
        scale: [f32; 3],
        owner: &str,
    ) -> Result<TreeID, AdmissionError> {
        if !pos.iter().all(|v| v.is_finite())
            || !rot.iter().all(|v| v.is_finite())
            || !scale.iter().all(|v| v.is_finite())
        {
            return Err(AdmissionError::NonFiniteTransform);
        }
        let tree = self.doc.get_tree("scene");
        let node = tree.create(parent).expect("tree create");
        let meta = tree.get_meta(node).expect("tree meta");
        let _ = meta.insert("asset_hash", asset_hash);
        let _ = meta.insert("pos", pack_f64s(&pos));
        let _ = meta.insert("rot", pack_f32s(&rot));
        let _ = meta.insert("scale", pack_f32s(&scale));
        let _ = meta.insert("owner", owner);
        self.doc.commit();
        Ok(node)
    }

    /// Reparent a scene object (salvaged from the Stitch `crdt` module in
    /// the D11 consolidation; `world_doc` is otherwise its superset).
    pub fn reparent_object(&self, node: TreeID, new_parent: Option<TreeID>) {
        let tree = self.doc.get_tree("scene");
        let _ = tree.mov(node, new_parent);
        self.doc.commit();
    }

    /// Delete a scene object node from the `"scene"` tree.
    pub fn remove_object(&self, node: TreeID) -> bool {
        let tree = self.doc.get_tree("scene");
        if tree.delete(node).is_ok() {
            self.doc.commit();
            true
        } else {
            false
        }
    }

    /// Locate a scene node by its canonical `TreeID` string representation (`"counter@peer"`).
    pub fn find_node_by_id(&self, node_id: &str) -> Option<TreeID> {
        let tree = self.doc.get_tree("scene");
        tree.nodes().into_iter().find(|n| n.to_string() == node_id)
    }

    /// Update an object's `f64` world-space position (stored as a 24-byte little-endian blob).
    /// Rejects non-finite coordinates without mutating the document.
    pub fn set_position(&self, node: TreeID, pos: [f64; 3]) -> Result<(), AdmissionError> {
        if !pos.iter().all(|v| v.is_finite()) {
            return Err(AdmissionError::NonFiniteTransform);
        }
        let tree = self.doc.get_tree("scene");
        if let Ok(meta) = tree.get_meta(node) {
            let _ = meta.insert("pos", pack_f64s(&pos));
            self.doc.commit();
        }
        Ok(())
    }

    /// Read an object's 24-byte little-endian `f64` position blob from the scene tree.
    pub fn get_position(&self, node: TreeID) -> Option<[f64; 3]> {
        let tree = self.doc.get_tree("scene");
        let meta = tree.get_meta(node).ok()?;
        match meta.get("pos")? {
            loro::ValueOrContainer::Value(LoroValue::Binary(bytes)) if bytes.len() == 24 => {
                let x = f64::from_le_bytes(bytes[0..8].try_into().ok()?);
                let y = f64::from_le_bytes(bytes[8..16].try_into().ok()?);
                let z = f64::from_le_bytes(bytes[16..24].try_into().ok()?);
                Some([x, y, z])
            }
            _ => None,
        }
    }

    /// Read a single live [`SceneProp`] from the `"scene"` tree, returning `None` if deleted
    /// or missing.
    pub fn get_object(&self, node: TreeID) -> Option<SceneProp> {
        let tree = self.doc.get_tree("scene");
        if !tree.nodes().contains(&node) {
            return None;
        }
        let meta = tree.get_meta(node).ok()?;
        let author = read_meta_string(&meta, "owner").or_else(|| read_meta_string(&meta, "author"));
        let asset_hash = read_meta_string(&meta, "asset_hash").unwrap_or_default();
        let pos = read_meta_f64s::<3>(&meta, "pos")
            .or_else(|| {
                read_meta_f32s::<3>(&meta, "pos").map(|p| [p[0] as f64, p[1] as f64, p[2] as f64])
            })
            .unwrap_or([0.0; 3]);
        let rot = read_meta_f32s::<4>(&meta, "rot").unwrap_or([0.0, 0.0, 0.0, 1.0]);
        let scale = read_meta_f32s::<3>(&meta, "scale").unwrap_or([1.0; 3]);
        let color = read_meta_f32s::<4>(&meta, "color").unwrap_or(DEFAULT_PROP_COLOR);
        Some(SceneProp {
            node,
            asset_hash,
            pos,
            rot,
            scale,
            color,
            author,
        })
    }

    /// Update an object's orientation quaternion (`[x, y, z, w]`). Rejects non-finite or
    /// zero-length quaternions without mutating the document.
    pub fn set_rotation(&self, node: TreeID, rot: [f32; 4]) -> Result<(), AdmissionError> {
        let rot = normalize_quaternion(rot).ok_or(AdmissionError::NonFiniteTransform)?;
        let tree = self.doc.get_tree("scene");
        if !tree.nodes().contains(&node) {
            return Err(AdmissionError::ImportFailed(format!(
                "scene node {node} not found"
            )));
        }
        let meta = tree
            .get_meta(node)
            .map_err(|e| AdmissionError::ImportFailed(e.to_string()))?;
        let _ = meta.insert("rot", pack_f32s(&rot));
        self.doc.commit();
        Ok(())
    }

    /// Update an object's scale (`[x, y, z]`), clamping each axis into
    /// `[MIN_PROP_SCALE, MAX_PROP_SCALE]`. Rejects non-finite values.
    pub fn set_scale(&self, node: TreeID, scale: [f32; 3]) -> Result<(), AdmissionError> {
        if !scale.iter().all(|v| v.is_finite()) {
            return Err(AdmissionError::NonFiniteTransform);
        }
        let scale = clamp_prop_scale(scale);
        let tree = self.doc.get_tree("scene");
        if !tree.nodes().contains(&node) {
            return Err(AdmissionError::ImportFailed(format!(
                "scene node {node} not found"
            )));
        }
        let meta = tree
            .get_meta(node)
            .map_err(|e| AdmissionError::ImportFailed(e.to_string()))?;
        let _ = meta.insert("scale", pack_f32s(&scale));
        self.doc.commit();
        Ok(())
    }

    /// Update an object's RGBA tint (`[r, g, b, a]`), clamping channels into `[0.0, 1.0]`.
    /// Rejects non-finite values.
    pub fn set_color(&self, node: TreeID, color: [f32; 4]) -> Result<(), AdmissionError> {
        if !color.iter().all(|v| v.is_finite()) {
            return Err(AdmissionError::NonFiniteTransform);
        }
        let clamped = [
            color[0].clamp(0.0, 1.0),
            color[1].clamp(0.0, 1.0),
            color[2].clamp(0.0, 1.0),
            color[3].clamp(0.0, 1.0),
        ];
        let tree = self.doc.get_tree("scene");
        if !tree.nodes().contains(&node) {
            return Err(AdmissionError::ImportFailed(format!(
                "scene node {node} not found"
            )));
        }
        let meta = tree
            .get_meta(node)
            .map_err(|e| AdmissionError::ImportFailed(e.to_string()))?;
        let _ = meta.insert("color", pack_f32s(&clamped));
        self.doc.commit();
        Ok(())
    }

    /// Atomically update an object's position, orientation quaternion, and scale in a single
    /// CRDT commit. Rejects non-finite values or zero-length quaternions and clamps scale into
    /// `[MIN_PROP_SCALE, MAX_PROP_SCALE]`.
    pub fn set_transform(
        &self,
        node: TreeID,
        pos: [f64; 3],
        rot: [f32; 4],
        scale: [f32; 3],
    ) -> Result<(), AdmissionError> {
        if !pos.iter().all(|v| v.is_finite()) || !scale.iter().all(|v| v.is_finite()) {
            return Err(AdmissionError::NonFiniteTransform);
        }
        let rot = normalize_quaternion(rot).ok_or(AdmissionError::NonFiniteTransform)?;
        let scale = clamp_prop_scale(scale);
        let tree = self.doc.get_tree("scene");
        if !tree.nodes().contains(&node) {
            return Err(AdmissionError::ImportFailed(format!(
                "scene node {node} not found"
            )));
        }
        let meta = tree
            .get_meta(node)
            .map_err(|e| AdmissionError::ImportFailed(e.to_string()))?;
        let _ = meta.insert("pos", pack_f64s(&pos));
        let _ = meta.insert("rot", pack_f32s(&rot));
        let _ = meta.insert("scale", pack_f32s(&scale));
        self.doc.commit();
        Ok(())
    }

    /// Duplicate an existing scene object at `new_pos`, copying its `asset_hash`, `rot`,
    /// `scale`, `color`, and parent into a new node owned by `owner`.
    pub fn duplicate_object(
        &self,
        node: TreeID,
        new_pos: [f64; 3],
        owner: &str,
    ) -> Result<TreeID, AdmissionError> {
        if !new_pos.iter().all(|v| v.is_finite()) {
            return Err(AdmissionError::NonFiniteTransform);
        }
        let source = self
            .get_object(node)
            .ok_or_else(|| AdmissionError::ImportFailed(format!("scene node {node} not found")))?;
        let tree = self.doc.get_tree("scene");
        let parent = tree.parent(node).and_then(|p| p.tree_id());
        let new_node = tree
            .create(parent)
            .map_err(|e| AdmissionError::ImportFailed(e.to_string()))?;
        let meta = tree
            .get_meta(new_node)
            .map_err(|e| AdmissionError::ImportFailed(e.to_string()))?;
        let _ = meta.insert("asset_hash", source.asset_hash.as_str());
        let _ = meta.insert("pos", pack_f64s(&new_pos));
        let _ = meta.insert("rot", pack_f32s(&source.rot));
        let _ = meta.insert("scale", pack_f32s(&clamp_prop_scale(source.scale)));
        let _ = meta.insert("color", pack_f32s(&source.color));
        let _ = meta.insert("owner", owner);
        self.doc.commit();
        Ok(new_node)
    }

    /// Begin a grouped undo transaction so multiple commits (e.g. a continuous gizmo drag)
    /// collapse into a single `undo()` / `redo()` step.
    pub fn begin_undo_gesture(&self) -> Result<(), AdmissionError> {
        self.undo
            .lock()
            .expect("undo mutex poisoned")
            .begin_gesture()
    }

    /// End the active grouped undo transaction, if one is open.
    pub fn end_undo_gesture(&self) {
        self.undo.lock().expect("undo mutex poisoned").end_gesture();
    }

    /// Undo the most recent local build edit (never reverting remote imports or profile edits).
    pub fn undo(&self) -> Result<bool, AdmissionError> {
        self.undo.lock().expect("undo mutex poisoned").undo()
    }

    /// Redo the most recently undone local build edit.
    pub fn redo(&self) -> Result<bool, AdmissionError> {
        self.undo.lock().expect("undo mutex poisoned").redo()
    }

    /// Returns `true` if there is at least one local build edit available to undo.
    pub fn can_undo(&self) -> bool {
        self.undo.lock().expect("undo mutex poisoned").can_undo()
    }

    /// Returns `true` if there is at least one undone local build edit available to redo.
    pub fn can_redo(&self) -> bool {
        self.undo.lock().expect("undo mutex poisoned").can_redo()
    }

    /// Sparse terrain delta: chunk "cx,cy,cz" -> 12-bit local index ->
    /// (material u16 << 16) | density u16.
    ///
    /// Delegates to [`Self::set_voxels_batch`].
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
            if let Ok(chunk_map) = terrain.ensure_mergeable_map(chunk_key.as_str()) {
                let _ = chunk_map.insert(
                    voxel_key(voxel_idx),
                    pack_voxel_value(edit.material, edit.density),
                );
                doc.commit();
            }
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
            let chunk_map = terrain.ensure_mergeable_map(chunk_key.as_str());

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
                if let Ok(ref map) = chunk_map {
                    let _ = map.insert(voxel_key(voxel_idx), packed_val);
                }
            }
        }

        doc.commit();
    }

    /// Attach a bounded outbound diff coalescer to this world document.
    pub fn attach_diff_coalescer(&self, config: CoalescerConfig) -> OutboundDiffCoalescer {
        OutboundDiffCoalescer::attach(Arc::new(self.doc.clone()), config)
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

        // Decode and verify the blob header/checksum before touching `self.doc`.
        let _meta = LoroDoc::decode_import_blob_meta(bytes, true)
            .map_err(|e| AdmissionError::ImportFailed(e.to_string()))?;

        // Validate on a fork first so a hostile diff cannot balloon scene entities,
        // exceed the landmark count cap, or inject non-finite landmark coordinates.
        // `LoroDoc::fork()` does not copy buffered out-of-order pending updates, so
        // replay them onto the fork before testing `bytes`.
        let pending_updates = self.doc.export_pending_updates();
        let fork = self.doc.fork();
        if let Ok(Some(ref pending)) = pending_updates {
            fork.import(pending)
                .map_err(|e| AdmissionError::ImportFailed(e.to_string()))?;
        }
        fork.import(bytes)
            .map_err(|e| AdmissionError::ImportFailed(e.to_string()))?;
        let count = fork.get_tree("scene").nodes().len();
        if count > MAX_SCENE_ENTITIES {
            return Err(AdmissionError::TooManyEntities { count });
        }
        validate_landmarks_on_doc(&fork)?;

        self.doc
            .import_with(bytes, REMOTE_IMPORT_ORIGIN)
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
            .import_with(bytes, REMOTE_IMPORT_ORIGIN)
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
            let pos = read_meta_f64s::<3>(&meta, "pos")
                .or_else(|| {
                    read_meta_f32s::<3>(&meta, "pos")
                        .map(|p| [p[0] as f64, p[1] as f64, p[2] as f64])
                })
                .unwrap_or([0.0; 3]);
            let rot = read_meta_f32s::<4>(&meta, "rot").unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let scale = read_meta_f32s::<3>(&meta, "scale").unwrap_or([1.0; 3]);
            let color = read_meta_f32s::<4>(&meta, "color").unwrap_or(DEFAULT_PROP_COLOR);
            out.push(SceneProp {
                node,
                asset_hash,
                pos,
                rot,
                scale,
                color,
                author,
            });
        }
        out
    }
}

fn validate_landmarks_on_doc(doc: &LoroDoc) -> Result<(), AdmissionError> {
    let LoroValue::Map(root) = doc.get_map("landmarks").get_deep_value() else {
        return Ok(());
    };
    if root.len() > MAX_LANDMARKS {
        return Err(AdmissionError::TooManyLandmarks { count: root.len() });
    }
    for val in root.values() {
        let LoroValue::Map(entry) = val else {
            continue;
        };
        if let Some(pos_val) = entry.get("pos") {
            let pos = unpack_value_f64s::<3>(pos_val).or_else(|| {
                unpack_value_f32s::<3>(pos_val).map(|p| [p[0] as f64, p[1] as f64, p[2] as f64])
            });
            let Some(pos) = pos else {
                return Err(AdmissionError::NonFiniteTransform);
            };
            if !pos.iter().all(|v| v.is_finite()) {
                return Err(AdmissionError::NonFiniteTransform);
            }
        }
        if let Some(rot_val) = entry.get("rot") {
            let Some(rot) = unpack_value_f32s::<4>(rot_val) else {
                return Err(AdmissionError::NonFiniteTransform);
            };
            if !rot.iter().all(|v| v.is_finite()) {
                return Err(AdmissionError::NonFiniteTransform);
            }
        }
    }
    Ok(())
}

fn decode_landmark_entry(fallback_name: &str, map: &loro::LoroMapValue) -> Option<Landmark> {
    let name = match map.get("name") {
        Some(LoroValue::String(s)) if !s.trim().is_empty() => s.to_string(),
        _ => fallback_name.to_string(),
    };
    let pos = map
        .get("pos")
        .and_then(|v| {
            unpack_value_f64s::<3>(v).or_else(|| {
                unpack_value_f32s::<3>(v).map(|p| [p[0] as f64, p[1] as f64, p[2] as f64])
            })
        })
        .filter(|p| p.iter().all(|v| v.is_finite()))?;
    let rot = map
        .get("rot")
        .and_then(unpack_value_f32s::<4>)
        .filter(|r| r.iter().all(|v| v.is_finite()))
        .unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let creator_id = match map.get("creator") {
        Some(LoroValue::String(s)) => s.to_string(),
        _ => String::new(),
    };
    Some(Landmark {
        name,
        pos,
        rot,
        creator_id,
    })
}

fn unpack_value_f32s<const N: usize>(val: &LoroValue) -> Option<[f32; N]> {
    let LoroValue::Binary(bytes) = val else {
        return None;
    };
    if bytes.len() != N * 4 {
        return None;
    }
    let mut arr = [0.0f32; N];
    for (i, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
        arr[i] = f32::from_le_bytes(*chunk);
    }
    Some(arr)
}

fn unpack_value_f64s<const N: usize>(val: &LoroValue) -> Option<[f64; N]> {
    let LoroValue::Binary(bytes) = val else {
        return None;
    };
    if bytes.len() != N * 8 {
        return None;
    }
    let mut arr = [0.0f64; N];
    for (i, chunk) in bytes.as_chunks::<8>().0.iter().enumerate() {
        arr[i] = f64::from_le_bytes(*chunk);
    }
    Some(arr)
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

fn read_meta_f64s<const N: usize>(meta: &loro::LoroMap, key: &str) -> Option<[f64; N]> {
    match meta.get(key)? {
        loro::ValueOrContainer::Value(LoroValue::Binary(bytes)) if bytes.len() == N * 8 => {
            let mut arr = [0.0f64; N];
            for (i, chunk) in bytes.as_chunks::<8>().0.iter().enumerate() {
                arr[i] = f64::from_le_bytes(*chunk);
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

fn pack_f64s(slice: &[f64]) -> LoroValue {
    let bytes: Vec<u8> = slice.iter().flat_map(|f| f.to_le_bytes()).collect();
    LoroValue::Binary(bytes.into())
}

/// Configuration for [`OutboundDiffCoalescer`].
#[derive(Debug, Clone, Copy)]
pub struct CoalescerConfig {
    /// Maximum number of local update buffers retained in the bounded channel
    /// before backpressure collapses them via `VersionVector` catch-up.
    pub channel_capacity: usize,
    /// Interval between flush ticks that drain and coalesce queued commits.
    pub flush_interval: Duration,
    /// Optional per-frame payload byte cap (e.g. `DEFAULT_GOSSIP_MAX_PAYLOAD_BYTES`
    /// for gossip broadcasts). When `None`, coalesced payloads are not split.
    pub max_payload_bytes: Option<usize>,
}

impl CoalescerConfig {
    /// Preset for reliable 1-to-1 QUIC streams (bounded queue, no small-packet split cap).
    pub fn quic_stream() -> Self {
        Self {
            channel_capacity: DEFAULT_DIFF_CHANNEL_CAPACITY,
            flush_interval: DEFAULT_FLUSH_INTERVAL,
            max_payload_bytes: None,
        }
    }

    /// Preset for gossip swarms (bounded queue + message-size splitting).
    pub fn gossip() -> Self {
        Self {
            channel_capacity: DEFAULT_DIFF_CHANNEL_CAPACITY,
            flush_interval: DEFAULT_FLUSH_INTERVAL,
            max_payload_bytes: Some(DEFAULT_GOSSIP_MAX_PAYLOAD_BYTES),
        }
    }
}

/// Bounded outbound CRDT diff coalescer.
///
/// Subscribes to `LoroDoc::subscribe_local_update` using a bounded `mpsc::channel`
/// instead of an unbounded queue. On each flush tick, all pending updates are drained:
/// - If a single commit arrived without backpressure overflow and fits within
///   `max_payload_bytes`, its bytes are forwarded directly.
/// - If multiple commits arrived together (or backpressure caused an overflow),
///   one merged `ExportMode::Updates` payload is exported from the last flushed
///   `VersionVector`.
/// - If `max_payload_bytes` is configured and a payload exceeds the limit, it is
///   split along Loro `IdSpan` boundaries using `ExportMode::UpdatesInRange` so
///   every emitted chunk is a standalone valid Loro update.
pub struct OutboundDiffCoalescer {
    doc: Arc<LoroDoc>,
    rx: mpsc::Receiver<Vec<u8>>,
    overflowed: Arc<AtomicBool>,
    last_sent_vv: Arc<Mutex<VersionVector>>,
    config: CoalescerConfig,
    _subscription: Subscription,
}

impl OutboundDiffCoalescer {
    /// Attach a bounded coalescer to `doc`, initialized at `doc.oplog_vv()`.
    pub fn attach(doc: Arc<LoroDoc>, config: CoalescerConfig) -> Self {
        let capacity = config.channel_capacity.max(1);
        let (tx, rx) = mpsc::channel::<Vec<u8>>(capacity);
        let overflowed = Arc::new(AtomicBool::new(false));
        let overflow_flag = Arc::clone(&overflowed);
        let initial_vv = doc.oplog_vv();

        let subscription = doc.subscribe_local_update(Box::new(move |diff_bytes| {
            match tx.try_send(diff_bytes.to_vec()) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    overflow_flag.store(true, Ordering::Release);
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    return false;
                }
            }
            true
        }));

        Self {
            doc,
            rx,
            overflowed,
            last_sent_vv: Arc::new(Mutex::new(initial_vv)),
            config,
            _subscription: subscription,
        }
    }

    /// Record remote operations already present in `doc` (e.g. after `doc.import`)
    /// so subsequent coalesced exports do not redundantly re-send remote ops.
    pub fn advance_remote_vv(&self, vv: &VersionVector) {
        let mut guard = self.last_sent_vv.lock().unwrap();
        guard.merge(vv);
    }

    /// Returns a clone of the shared `last_sent_vv` handle for reader tasks that
    /// call `doc.import` concurrently.
    pub fn shared_last_sent_vv(&self) -> Arc<Mutex<VersionVector>> {
        Arc::clone(&self.last_sent_vv)
    }

    /// Configured flush interval.
    pub fn flush_interval(&self) -> Duration {
        self.config.flush_interval
    }

    /// Wait for the next flush tick or at least one queued update, then drain
    /// all currently queued updates and produce 0..N outbound CRDT payloads.
    ///
    /// Returns `Ok(None)` when the channel is closed and no pending overflow remains.
    pub async fn next_batch(&mut self) -> Result<Option<Vec<Vec<u8>>>, LoroEncodeError> {
        let first = if self.overflowed.load(Ordering::Acquire) {
            self.rx.try_recv().ok()
        } else {
            match self.rx.recv().await {
                Some(first) => Some(first),
                None => {
                    if !self.overflowed.load(Ordering::Acquire) {
                        return Ok(None);
                    }
                    None
                }
            }
        };

        if !self.config.flush_interval.is_zero() {
            tokio::time::sleep(self.config.flush_interval).await;
        }

        self.drain_and_coalesce(first)
    }

    /// Synchronously drain all currently queued updates and produce coalesced payloads.
    pub fn flush_now(&mut self) -> Result<Vec<Vec<u8>>, LoroEncodeError> {
        let first = self.rx.try_recv().ok();
        Ok(self.drain_and_coalesce(first)?.unwrap_or_default())
    }

    fn drain_and_coalesce(
        &mut self,
        first: Option<Vec<u8>>,
    ) -> Result<Option<Vec<Vec<u8>>>, LoroEncodeError> {
        let mut drained_count = 0usize;
        let mut single_diff = None;

        if let Some(buf) = first {
            drained_count = 1;
            single_diff = Some(buf);
        }

        while let Ok(buf) = self.rx.try_recv() {
            drained_count += 1;
            single_diff = None;
            let _ = buf;
        }

        let did_overflow = self.overflowed.swap(false, Ordering::AcqRel);
        if drained_count == 0 && !did_overflow {
            return Ok(Some(Vec::new()));
        }

        let from_vv = self.last_sent_vv.lock().unwrap().clone();
        let current_vv = self.doc.oplog_vv();

        let payloads = if drained_count == 1 && !did_overflow {
            let diff = single_diff.expect("single_diff set when drained_count == 1");
            match self.config.max_payload_bytes {
                Some(limit) if diff.len() > limit => {
                    export_coalesced_updates(&self.doc, &from_vv, &current_vv, Some(limit))?
                }
                _ => vec![diff],
            }
        } else {
            export_coalesced_updates(
                &self.doc,
                &from_vv,
                &current_vv,
                self.config.max_payload_bytes,
            )?
        };

        let mut guard = self.last_sent_vv.lock().unwrap();
        guard.merge(&current_vv);

        Ok(Some(payloads))
    }
}

/// Export all operations between `from_vv` and `to_vv` as a single merged
/// `ExportMode::Updates` payload, splitting via `ExportMode::UpdatesInRange`
/// if `max_payload_bytes` is exceeded.
pub fn export_coalesced_updates(
    doc: &LoroDoc,
    from_vv: &VersionVector,
    to_vv: &VersionVector,
    max_payload_bytes: Option<usize>,
) -> Result<Vec<Vec<u8>>, LoroEncodeError> {
    let spans = delta_spans(from_vv, to_vv);
    if spans.is_empty() {
        return Ok(Vec::new());
    }

    let merged = doc.export(ExportMode::updates(from_vv))?;
    match max_payload_bytes {
        None => Ok(vec![merged]),
        Some(limit) if merged.len() <= limit => Ok(vec![merged]),
        Some(limit) => {
            let mut out = Vec::new();
            for span in spans {
                split_span_into_chunks(doc, span, limit, &mut out)?;
            }
            Ok(out)
        }
    }
}

fn delta_spans(from_vv: &VersionVector, to_vv: &VersionVector) -> Vec<IdSpan> {
    let mut spans = Vec::new();
    for (&peer, &to_counter) in to_vv.iter() {
        let from_counter = from_vv.get(&peer).copied().unwrap_or(0);
        if to_counter > from_counter {
            spans.push(IdSpan::new(peer, from_counter, to_counter));
        }
    }
    spans
}

fn split_span_into_chunks(
    doc: &LoroDoc,
    span: IdSpan,
    max_payload_bytes: usize,
    out: &mut Vec<Vec<u8>>,
) -> Result<(), LoroEncodeError> {
    let bytes = doc.export(ExportMode::UpdatesInRange {
        spans: Cow::Borrowed(&[span]),
    })?;

    let len = span.counter.end - span.counter.start;
    if bytes.len() <= max_payload_bytes || len <= 1 {
        out.push(bytes);
        return Ok(());
    }

    let mid = span.counter.start + len / 2;
    let left = IdSpan::new(span.peer, span.counter.start, mid);
    let right = IdSpan::new(span.peer, mid, span.counter.end);
    split_span_into_chunks(doc, left, max_payload_bytes, out)?;
    split_span_into_chunks(doc, right, max_payload_bytes, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn test_world(seed: u64) -> WorldDoc {
        WorldDoc::new(
            PlanetParams {
                seed,
                ..Default::default()
            },
            Manifold::Sphere,
            "Test World",
            "owner-key",
        )
    }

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
        let world = test_world(42);
        let commits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&commits);
        let _sub = world.doc().subscribe_local_update(Box::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            true
        }));

        world.set_voxels_batch(&[]);
        assert_eq!(commits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn duplicate_voxel_in_batch_keeps_last_edit() {
        let world = test_world(7);
        let edits = [
            VoxelEdit::new([1, -2, 3], [4, 5, 6], 10, 100),
            VoxelEdit::new([1, -2, 3], [4, 5, 6], 20, 200),
            VoxelEdit::new([1, -2, 3], [4, 5, 6], 30, 300),
        ];
        world.set_voxels_batch(&edits);

        let terrain = world.doc().get_map("terrain");
        let chunk_map = terrain.ensure_mergeable_map("1,-2,3").unwrap();
        let idx = encode_voxel_index([4, 5, 6]);
        let val = chunk_map.get(voxel_key(idx)).unwrap().into_value().unwrap();
        assert_eq!(val, LoroValue::I64(pack_voxel_value(30, 300)));
    }

    #[test]
    #[should_panic(expected = "out of bounds")]
    fn out_of_bounds_local_coord_panics_before_mutating() {
        let world = test_world(1);
        let edits = [
            VoxelEdit::new([0, 0, 0], [0, 0, 0], 1, 1),
            VoxelEdit::new([0, 0, 0], [16, 0, 0], 2, 2),
        ];
        world.set_voxels_batch(&edits);
    }

    #[test]
    fn coalesces_multiple_commits_into_single_payload() {
        let world = test_world(1);
        let doc = Arc::new(world.doc().clone());
        let mut coalescer = OutboundDiffCoalescer::attach(
            Arc::clone(&doc),
            CoalescerConfig {
                channel_capacity: 16,
                flush_interval: Duration::ZERO,
                max_payload_bytes: None,
            },
        );

        let remote = LoroDoc::new();
        remote
            .import(&doc.export(ExportMode::Snapshot).unwrap())
            .unwrap();

        let props = doc.get_map("props");
        for i in 0..10 {
            props.insert(&format!("k{i}"), i as i64).unwrap();
            doc.commit();
        }

        let payloads = coalescer.flush_now().unwrap();
        assert_eq!(
            payloads.len(),
            1,
            "10 queued commits should coalesce into 1 frame"
        );

        remote.import(&payloads[0]).unwrap();
        assert_eq!(doc.get_deep_value(), remote.get_deep_value());
    }

    #[test]
    fn bounded_channel_overflow_recovers_all_commits() {
        let world = test_world(2);
        let doc = Arc::new(world.doc().clone());
        let mut coalescer = OutboundDiffCoalescer::attach(
            Arc::clone(&doc),
            CoalescerConfig {
                channel_capacity: 2,
                flush_interval: Duration::ZERO,
                max_payload_bytes: None,
            },
        );

        let remote = LoroDoc::new();
        remote
            .import(&doc.export(ExportMode::Snapshot).unwrap())
            .unwrap();

        let props = doc.get_map("props");
        for i in 0..25 {
            props.insert(&format!("item_{i}"), i as i64).unwrap();
            doc.commit();
        }

        let payloads = coalescer.flush_now().unwrap();
        assert_eq!(
            payloads.len(),
            1,
            "overflowed bounded queue must coalesce into 1 catch-up frame"
        );

        remote.import(&payloads[0]).unwrap();
        assert_eq!(doc.get_deep_value(), remote.get_deep_value());
    }

    #[test]
    fn splits_large_coalesced_payload_for_gossip_limit() {
        let world = test_world(3);
        let doc = Arc::new(world.doc().clone());
        let remote = LoroDoc::new();
        remote
            .import(&doc.export(ExportMode::Snapshot).unwrap())
            .unwrap();

        let limit = 1024;
        let mut coalescer = OutboundDiffCoalescer::attach(
            Arc::clone(&doc),
            CoalescerConfig {
                channel_capacity: 16,
                flush_interval: Duration::ZERO,
                max_payload_bytes: Some(limit),
            },
        );

        // Write enough voxels in one batch so the diff exceeds 1024 bytes.
        let mut edits = Vec::new();
        for x in 0..16u8 {
            for y in 0..16u8 {
                edits.push(VoxelEdit::new([0, 0, 0], [x, y, 0], (x as u16) + 1, 500));
            }
        }
        WorldDoc::set_voxels_batch_on_doc(&doc, &edits);

        let payloads = coalescer.flush_now().unwrap();
        assert!(
            payloads.len() > 1,
            "large payload should be split into multiple gossip frames"
        );
        for chunk in &payloads {
            assert!(
                chunk.len() <= limit,
                "split chunk {} bytes exceeded limit {} bytes",
                chunk.len(),
                limit
            );
            remote.import(chunk).unwrap();
        }

        assert_eq!(doc.get_deep_value(), remote.get_deep_value());
    }

    #[test]
    fn profile_map_stores_display_name_avatar_hash_and_capsule_color() {
        let world = test_world(77);
        let peer_a = "ed25519:peer-a";
        let peer_b = "ed25519:peer-b";
        let hash = format!("blake3:{}", "a".repeat(64));

        assert!(world.set_profile(
            peer_a,
            &PeerProfile {
                display_name: Some("Alice".into()),
                avatar_manifest_hash: Some(hash.clone()),
                capsule_color: Some([0.2, 0.8, 0.4, 1.0]),
            },
        ));
        world.set_profile_name(peer_b, "Bob");

        // Rejects non-finite colors and empty peer keys.
        assert!(!world.set_profile_capsule_color(peer_a, [f32::NAN, 0.0, 0.0, 1.0]));
        assert!(!world.set_profile("", &PeerProfile::default()));

        let snap = world.export_snapshot();
        let replica = WorldDoc::from_doc(LoroDoc::new());
        replica.doc().import(&snap).unwrap();

        let prof_a = replica.profile(peer_a).expect("peer A profile synced");
        assert_eq!(prof_a.display_name.as_deref(), Some("Alice"));
        assert_eq!(prof_a.avatar_manifest_hash.as_deref(), Some(hash.as_str()));
        assert_eq!(prof_a.capsule_color, Some([0.2, 0.8, 0.4, 1.0]));
        assert_eq!(replica.profile_name(peer_b).as_deref(), Some("Bob"));

        // Clearing avatar hash leaves display_name and capsule_color intact.
        replica.set_profile_avatar_manifest_hash(peer_a, None);
        assert_eq!(replica.profile_avatar_manifest_hash(peer_a), None);
        assert_eq!(replica.profile_name(peer_a).as_deref(), Some("Alice"));
        assert_eq!(
            replica.profile_capsule_color(peer_a),
            Some([0.2, 0.8, 0.4, 1.0])
        );
    }

    #[test]
    fn shallow_snapshot_always_uses_fork_fallback_and_enforces_entity_cap() {
        let big_doc = LoroDoc::new();
        {
            let tree = big_doc.get_tree("scene");
            for _ in 0..=MAX_SCENE_ENTITIES {
                tree.create(None).unwrap();
            }
            big_doc.commit();
        }
        let frontiers = big_doc.oplog_frontiers();
        let shallow_bytes = big_doc
            .export(ExportMode::shallow_snapshot(&frontiers))
            .expect("shallow snapshot export");

        let meta = LoroDoc::decode_import_blob_meta(&shallow_bytes, true).unwrap();
        assert_eq!(meta.mode, loro::EncodedBlobMode::ShallowSnapshot);

        // Fresh empty LoroDoc owned by "owner-key" so importing the shallow
        // snapshot would materialize all MAX_SCENE_ENTITIES + 1 nodes if not forked.
        let doc = LoroDoc::new();
        let undo = new_undo_state(&doc);
        let host = WorldDoc {
            doc,
            owner: "owner-key".to_string(),
            editors: HashSet::new(),
            undo,
        };
        let err = host
            .import_diff("owner-key", &shallow_bytes)
            .expect_err("shallow snapshot exceeding MAX_SCENE_ENTITIES must be rejected");
        assert_eq!(
            err,
            AdmissionError::TooManyEntities {
                count: MAX_SCENE_ENTITIES + 1
            }
        );
        assert_eq!(host.scene_entity_count(), 0);
    }

    #[test]
    fn landmark_admission_enforces_editor_permissions_finite_coords_and_count_cap() {
        let mut host = test_world(77);
        host.grant_editor("editor-key");

        // Clone host into peer doc.
        let peer_doc = LoroDoc::new();
        peer_doc.import(&host.export_snapshot()).unwrap();
        let peer = WorldDoc::from_doc(peer_doc);

        let vv0 = peer.version_vector();
        peer.save_landmark(
            "Plaza",
            [0.0, 66.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            "editor-key",
        )
        .unwrap();
        let valid_diff = peer.export_updates_since(&vv0).unwrap();

        // Non-editor guest cannot mutate landmarks.
        let err = host.import_diff("guest-key", &valid_diff).unwrap_err();
        assert!(matches!(err, AdmissionError::NotEditor { .. }));
        assert_eq!(host.landmark_count(), 0);

        // Authorized editor succeeds.
        host.import_diff("editor-key", &valid_diff).unwrap();
        assert_eq!(host.landmark_count(), 1);
        assert_eq!(host.get_landmark("Plaza").unwrap().creator_id, "editor-key");

        // Malicious editor diff injecting NaN landmark coordinates is rejected without mutating host.
        let bad_doc = LoroDoc::new();
        bad_doc.import(&host.export_snapshot()).unwrap();
        let vv_bad = bad_doc.oplog_vv();
        {
            let lm_map = bad_doc.get_map("landmarks");
            let entry = lm_map.ensure_mergeable_map("BadSpot").unwrap();
            entry.insert("name", "BadSpot").unwrap();
            entry
                .insert("pos", pack_f64s(&[f64::NAN, 66.0, 0.0]))
                .unwrap();
            entry
                .insert("rot", pack_f32s(&[0.0, 0.0, 0.0, 1.0]))
                .unwrap();
            bad_doc.commit();
        }
        let bad_diff = bad_doc.export(ExportMode::updates(&vv_bad)).unwrap();
        let err = host.import_diff("editor-key", &bad_diff).unwrap_err();
        assert_eq!(err, AdmissionError::NonFiniteTransform);
        assert!(host.get_landmark("BadSpot").is_none());

        // Exceeding MAX_LANDMARKS is rejected without mutating host.
        let cap_doc = LoroDoc::new();
        cap_doc.import(&host.export_snapshot()).unwrap();
        let vv_cap = cap_doc.oplog_vv();
        {
            let lm_map = cap_doc.get_map("landmarks");
            for i in 0..=MAX_LANDMARKS {
                let key = format!("LM-{i}");
                let entry = lm_map.ensure_mergeable_map(&key).unwrap();
                entry.insert("name", key.as_str()).unwrap();
                entry
                    .insert("pos", pack_f64s(&[i as f64, 66.0, 0.0]))
                    .unwrap();
                entry
                    .insert("rot", pack_f32s(&[0.0, 0.0, 0.0, 1.0]))
                    .unwrap();
            }
            cap_doc.commit();
        }
        let cap_diff = cap_doc.export(ExportMode::updates(&vv_cap)).unwrap();
        let err = host.import_diff("editor-key", &cap_diff).unwrap_err();
        assert!(matches!(err, AdmissionError::TooManyLandmarks { .. }));
        assert_eq!(host.landmark_count(), 1);
    }

    #[test]
    fn legacy_snapshot_without_landmarks_root_loads_cleanly() {
        let legacy = LoroDoc::new();
        let world = legacy.get_map("world");
        world.insert("owner", "owner-key").unwrap();
        legacy.commit();

        let doc = WorldDoc::from_doc(legacy);
        assert_eq!(doc.landmark_count(), 0);
        assert!(doc.list_landmarks().is_empty());
        doc.save_landmark("Spawn", [0.0, 65.0, 0.0], [0.0, 0.0, 0.0, 1.0], "owner-key")
            .expect("initialize landmarks root on demand");
        assert_eq!(doc.landmark_count(), 1);
    }

    #[test]
    fn prop_transform_recolor_duplicate_and_validation() {
        let doc = WorldDoc::new(PlanetParams::default(), Manifold::Sphere, "Build", "host");
        let node = doc
            .spawn_object(
                None,
                "asset-cube",
                [0.0, 32.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
                "host",
            )
            .unwrap();

        // Default color is opaque white when omitted.
        let prop = doc.get_object(node).unwrap();
        assert_eq!(prop.color, DEFAULT_PROP_COLOR);

        // Rotate, scale (clamped), and recolor (clamped).
        doc.set_rotation(node, [0.0, 2.0, 0.0, 2.0]).unwrap();
        doc.set_scale(node, [0.01, 2.5, 99.0]).unwrap();
        doc.set_color(node, [-0.5, 0.5, 1.5, 1.0]).unwrap();

        let updated = doc.get_object(node).unwrap();
        let norm_sq: f32 = updated.rot.iter().map(|v| v * v).sum();
        assert!((norm_sq - 1.0).abs() < 1e-5);
        assert_eq!(updated.scale, [MIN_PROP_SCALE, 2.5, MAX_PROP_SCALE]);
        assert_eq!(updated.color, [0.0, 0.5, 1.0, 1.0]);

        // Rejects NaN and zero-length quaternions without mutating.
        assert_eq!(
            doc.set_rotation(node, [0.0, 0.0, 0.0, 0.0]),
            Err(AdmissionError::NonFiniteTransform)
        );
        assert_eq!(
            doc.set_scale(node, [f32::NAN, 1.0, 1.0]),
            Err(AdmissionError::NonFiniteTransform)
        );
        assert_eq!(
            doc.set_color(node, [f32::INFINITY, 0.0, 0.0, 1.0]),
            Err(AdmissionError::NonFiniteTransform)
        );

        // Atomic transform update.
        doc.set_transform(
            node,
            [4.0, 32.0, -2.0],
            [0.0, 0.0, 0.0, 1.0],
            [2.0, 3.0, 4.0],
        )
        .unwrap();
        let transformed = doc.get_object(node).unwrap();
        assert_eq!(transformed.pos, [4.0, 32.0, -2.0]);
        assert_eq!(transformed.scale, [2.0, 3.0, 4.0]);

        // Duplicate copies asset_hash, rot, scale, color to new_pos.
        let dup = doc
            .duplicate_object(node, [6.0, 32.0, -2.0], "host")
            .unwrap();
        let dup_prop = doc.get_object(dup).unwrap();
        assert_eq!(dup_prop.asset_hash, "asset-cube");
        assert_eq!(dup_prop.pos, [6.0, 32.0, -2.0]);
        assert_eq!(dup_prop.scale, [2.0, 3.0, 4.0]);
        assert_eq!(dup_prop.color, [0.0, 0.5, 1.0, 1.0]);
    }

    #[test]
    fn local_only_gesture_undo_ignores_remote_imports_and_profile_edits() {
        let mut host = WorldDoc::new(PlanetParams::default(), Manifold::Sphere, "Build", "host");
        host.grant_editor("peer");
        let node = host
            .spawn_object(
                None,
                "asset-cube",
                [0.0, 32.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
                "host",
            )
            .unwrap();

        // Sync snapshot to remote peer.
        let peer_doc = LoroDoc::new();
        peer_doc.import(&host.export_snapshot()).unwrap();
        let peer = WorldDoc::from_doc(peer_doc);
        let vv0 = peer.version_vector();

        // Grouped local gesture: multiple edits collapse to one undo step.
        host.begin_undo_gesture().unwrap();
        host.set_position(node, [1.0, 32.0, 0.0]).unwrap();
        host.set_position(node, [2.0, 32.0, 0.0]).unwrap();
        host.set_color(node, [0.2, 0.6, 0.9, 1.0]).unwrap();
        host.end_undo_gesture();

        // Interleave a remote peer spawn and a local profile update.
        let remote_node = peer
            .spawn_object(
                None,
                "asset-remote",
                [5.0, 32.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
                "peer",
            )
            .unwrap();
        let remote_diff = peer.export_updates_since(&vv0).unwrap();
        host.import_diff("peer", &remote_diff).unwrap();
        host.set_profile_name("host", "Builder");

        // One undo reverts the entire local gesture, leaving remote_node and profile intact.
        assert!(host.can_undo());
        assert!(host.undo().unwrap());
        let after_undo = host.get_object(node).unwrap();
        assert_eq!(after_undo.pos, [0.0, 32.0, 0.0]);
        assert_eq!(after_undo.color, DEFAULT_PROP_COLOR);
        assert!(host.get_object(remote_node).is_some());
        assert_eq!(host.profile_name("host").as_deref(), Some("Builder"));

        // Redo restores the local gesture.
        assert!(host.can_redo());
        assert!(host.redo().unwrap());
        let after_redo = host.get_object(node).unwrap();
        assert_eq!(after_redo.pos, [2.0, 32.0, 0.0]);
        assert_eq!(after_redo.color, [0.2, 0.6, 0.9, 1.0]);
    }
}

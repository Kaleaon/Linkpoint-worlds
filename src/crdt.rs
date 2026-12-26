//! Persistent world state backed by `LoroDoc` (`WorldCrdt`).
//!
//! Stores:
//! - `world` (`LoroMap`): deterministic generation params (`seed`, `manifold`, `radius`).
//! - `scene` (`LoroTree`): persistent primitive props with atomic binary `pos`, `rot`,
//!   `scale`, `color`, and `kind` metadata.
//!
//! Guardrail: 20-30 Hz ephemeral avatar movement is NEVER written into `WorldCrdt`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{Context, Result};
use loro::{CommitOptions, ExportMode, LoroDoc, LoroValue, Subscription, TreeID, UndoManager};
use tokio::sync::mpsc;

/// Minimum safe prop scale extent (meters) so Rapier colliders never receive zero/negative extents.
pub const MIN_PROP_SCALE: f32 = 0.1;
/// Maximum safe prop scale extent (meters).
pub const MAX_PROP_SCALE: f32 = 20.0;

/// Origin prefix tagged on remote CRDT imports so local `UndoManager` never undoes peer edits.
const REMOTE_IMPORT_ORIGIN: &str = "remote";
/// Origin prefix tagged on profile updates so local build undo ignores avatar profile changes.
const PROFILE_ORIGIN: &str = "profile";

/// Clamps each scale component to `[MIN_PROP_SCALE, MAX_PROP_SCALE]`.
pub fn clamp_prop_scale(scale: [f32; 3]) -> [f32; 3] {
    [
        scale[0].clamp(MIN_PROP_SCALE, MAX_PROP_SCALE),
        scale[1].clamp(MIN_PROP_SCALE, MAX_PROP_SCALE),
        scale[2].clamp(MIN_PROP_SCALE, MAX_PROP_SCALE),
    ]
}

fn clamp_color(color: [f32; 4]) -> [f32; 4] {
    [
        color[0].clamp(0.0, 1.0),
        color[1].clamp(0.0, 1.0),
        color[2].clamp(0.0, 1.0),
        color[3].clamp(0.0, 1.0),
    ]
}

fn ensure_finite(slice: &[f32], label: &str) -> Result<()> {
    anyhow::ensure!(
        slice.iter().all(|v| v.is_finite()),
        "{label} must contain only finite values"
    );
    Ok(())
}

fn ensure_valid_quat(rot: [f32; 4]) -> Result<()> {
    ensure_finite(&rot, "rot")?;
    let len_sq = rot[0] * rot[0] + rot[1] * rot[1] + rot[2] * rot[2] + rot[3] * rot[3];
    anyhow::ensure!(len_sq > 1e-12, "rot quaternion must be non-zero");
    Ok(())
}

struct UndoState {
    manager: UndoManager,
    gesture_active: bool,
}

impl UndoState {
    fn new(doc: &LoroDoc) -> Self {
        let mut manager = UndoManager::new(doc);
        manager.add_exclude_origin_prefix(REMOTE_IMPORT_ORIGIN);
        manager.add_exclude_origin_prefix(PROFILE_ORIGIN);
        manager.set_merge_interval(0);
        Self {
            manager,
            gesture_active: false,
        }
    }
}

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

/// Persistent per-peer profile metadata stored in the CRDT `profile` map,
/// keyed by the authenticated peer endpoint ID.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerProfile {
    pub display_name: String,
    pub avatar_manifest_hash: Option<String>,
    pub capsule_color: [f32; 4],
}

impl Default for PeerProfile {
    fn default() -> Self {
        Self {
            display_name: "Explorer".to_string(),
            avatar_manifest_hash: None,
            capsule_color: [0.20, 0.75, 0.95, 1.0],
        }
    }
}

/// Thread-safe wrapper around `LoroDoc` for persistent world, prop, & profile edits.
///
/// Supports atomic `replace_from_snapshot` during host-signed checkpoint rollback while
/// preserving active local-update subscribers across document replacement.
#[derive(Clone)]
pub struct WorldCrdt {
    doc: Arc<RwLock<LoroDoc>>,
    undo: Arc<Mutex<UndoState>>,
    update_senders: Arc<Mutex<Vec<mpsc::UnboundedSender<Vec<u8>>>>>,
    subscriptions: Arc<Mutex<Vec<Subscription>>>,
}

impl WorldCrdt {
    /// Creates a new `WorldCrdt` initialized with deterministic sphere parameters.
    pub fn new(seed: u64, radius: f32) -> Self {
        let doc = LoroDoc::new();
        let world = doc.get_map("world");
        world.insert("seed", seed as i64).expect("insert seed");
        world.insert("manifold", "sphere").expect("insert manifold");
        world
            .insert("radius", radius as f64)
            .expect("insert radius");
        doc.commit();
        let undo = UndoState::new(&doc);
        Self {
            doc: Arc::new(RwLock::new(doc)),
            undo: Arc::new(Mutex::new(undo)),
            update_senders: Arc::new(Mutex::new(Vec::new())),
            subscriptions: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Creates an empty `WorldCrdt` ready to import a host snapshot on join.
    pub fn new_empty() -> Self {
        let doc = LoroDoc::new();
        let undo = UndoState::new(&doc);
        Self {
            doc: Arc::new(RwLock::new(doc)),
            undo: Arc::new(Mutex::new(undo)),
            update_senders: Arc::new(Mutex::new(Vec::new())),
            subscriptions: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Loads a `WorldCrdt` from a serialized Loro snapshot blob.
    pub fn from_snapshot(bytes: &[u8]) -> Result<Self> {
        let doc = LoroDoc::new();
        doc.import_with(bytes, REMOTE_IMPORT_ORIGIN)
            .map_err(|e| anyhow::anyhow!("loro import snapshot failed: {e}"))?;
        let undo = UndoState::new(&doc);
        Ok(Self {
            doc: Arc::new(RwLock::new(doc)),
            undo: Arc::new(Mutex::new(undo)),
            update_senders: Arc::new(Mutex::new(Vec::new())),
            subscriptions: Arc::new(Mutex::new(Vec::new())),
        })
    }

    /// Subscribes to local CRDT updates, automatically re-attaching after `replace_from_snapshot`.
    pub fn subscribe_local_updates(&self) -> mpsc::UnboundedReceiver<Vec<u8>> {
        let (tx, rx) = mpsc::unbounded_channel();
        let tx_clone = tx.clone();
        let doc = self.doc.read().expect("crdt read lock");
        let sub = doc.subscribe_local_update(Box::new(move |diff| {
            let _ = tx_clone.send(diff.to_vec());
            true
        }));
        self.update_senders
            .lock()
            .expect("update senders lock")
            .push(tx);
        self.subscriptions
            .lock()
            .expect("subscriptions lock")
            .push(sub);
        rx
    }

    /// Atomically replaces the underlying `LoroDoc` from an authoritative checkpoint snapshot
    /// and re-attaches all active local-update subscribers.
    pub fn replace_from_snapshot(&self, bytes: &[u8]) -> Result<()> {
        let fresh = LoroDoc::new();
        fresh
            .import_with(bytes, REMOTE_IMPORT_ORIGIN)
            .map_err(|e| anyhow::anyhow!("loro replace snapshot failed: {e}"))?;
        let fresh_undo = UndoState::new(&fresh);

        let mut new_subs = Vec::new();
        {
            let mut senders = self.update_senders.lock().expect("update senders lock");
            senders.retain(|tx| !tx.is_closed());
            for tx in senders.iter() {
                let tx_clone = tx.clone();
                let sub = fresh.subscribe_local_update(Box::new(move |diff| {
                    let _ = tx_clone.send(diff.to_vec());
                    true
                }));
                new_subs.push(sub);
            }
        }

        {
            let mut doc = self.doc.write().expect("crdt write lock");
            *doc = fresh;
        }
        {
            let mut undo = self.undo.lock().expect("undo lock");
            *undo = fresh_undo;
        }
        {
            let mut subs = self.subscriptions.lock().expect("subscriptions lock");
            *subs = new_subs;
        }
        Ok(())
    }

    /// Begins an undo gesture group so multiple local CRDT commits collapse into one undo step.
    pub fn begin_undo_gesture(&self) -> Result<()> {
        let mut undo = self.undo.lock().expect("undo lock");
        if undo.gesture_active {
            return Ok(());
        }
        undo.manager
            .group_start()
            .map_err(|e| anyhow::anyhow!("loro undo group_start failed: {e}"))?;
        undo.gesture_active = true;
        Ok(())
    }

    /// Ends the currently active undo gesture group, if any.
    pub fn end_undo_gesture(&self) {
        let mut undo = self.undo.lock().expect("undo lock");
        if undo.gesture_active {
            undo.manager.group_end();
            undo.gesture_active = false;
        }
    }

    /// Undoes the last local build edit (or grouped gesture), ignoring remote peer imports.
    pub fn undo(&self) -> Result<bool> {
        let _doc = self.doc.read().expect("crdt read lock");
        let mut undo = self.undo.lock().expect("undo lock");
        if undo.gesture_active {
            undo.manager.group_end();
            undo.gesture_active = false;
        }
        undo.manager
            .undo()
            .map_err(|e| anyhow::anyhow!("loro undo failed: {e}"))
    }

    /// Redoes the last locally undone build edit (or grouped gesture).
    pub fn redo(&self) -> Result<bool> {
        let _doc = self.doc.read().expect("crdt read lock");
        let mut undo = self.undo.lock().expect("undo lock");
        if undo.gesture_active {
            undo.manager.group_end();
            undo.gesture_active = false;
        }
        undo.manager
            .redo()
            .map_err(|e| anyhow::anyhow!("loro redo failed: {e}"))
    }

    /// Returns `true` if there is at least one local edit on the undo stack.
    pub fn can_undo(&self) -> bool {
        self.undo.lock().expect("undo lock").manager.can_undo()
    }

    /// Returns `true` if there is at least one locally undone edit on the redo stack.
    pub fn can_redo(&self) -> bool {
        self.undo.lock().expect("undo lock").manager.can_redo()
    }

    /// Returns the deep root `LoroValue` of the document.
    pub fn deep_value(&self) -> LoroValue {
        self.doc.read().expect("crdt read lock").get_deep_value()
    }

    /// Returns the current oplog version vector of the underlying `LoroDoc`.
    pub fn oplog_vv(&self) -> loro::VersionVector {
        self.doc.read().expect("crdt read lock").oplog_vv()
    }

    /// Returns `(world_seed, planet_radius)` if present in the `world` container.
    pub fn world_params(&self) -> Option<(u64, f32)> {
        let doc = self.doc.read().expect("crdt read lock");
        let world = doc.get_map("world");
        let deep = world.get_deep_value();
        let LoroValue::Map(map) = deep else {
            return None;
        };
        let seed = match map.get("seed")? {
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
        ensure_finite(&pos, "pos")?;
        ensure_valid_quat(rot)?;
        ensure_finite(&scale, "scale")?;
        ensure_finite(&color, "color")?;
        let scale = clamp_prop_scale(scale);
        let color = clamp_color(color);

        let doc = self.doc.read().expect("crdt read lock");
        let tree = doc.get_tree("scene");
        let node_id = tree.create(None).context("create scene tree node")?;
        let meta = tree.get_meta(node_id).context("get scene node metadata")?;

        meta.insert("kind", kind.as_str())?;
        meta.insert("pos", pack_f32s(&pos))?;
        meta.insert("rot", pack_f32s(&rot))?;
        meta.insert("scale", pack_f32s(&scale))?;
        meta.insert("color", pack_f32s(&color))?;

        doc.commit();
        Ok(node_id)
    }

    /// Moves and rotates an existing prop atomically via LWW binary blobs.
    pub fn move_prop(&self, id: TreeID, pos: [f32; 3], rot: [f32; 4]) -> Result<()> {
        ensure_finite(&pos, "pos")?;
        ensure_valid_quat(rot)?;
        let doc = self.doc.read().expect("crdt read lock");
        let tree = doc.get_tree("scene");
        anyhow::ensure!(
            !tree.is_node_deleted(&id).unwrap_or(true),
            "cannot move deleted or missing prop"
        );
        let meta = tree.get_meta(id).context("get prop metadata for move")?;
        meta.insert("pos", pack_f32s(&pos))?;
        meta.insert("rot", pack_f32s(&rot))?;
        doc.commit();
        Ok(())
    }

    /// Rotates an existing prop atomically via an LWW binary blob.
    pub fn rotate_prop(&self, id: TreeID, rot: [f32; 4]) -> Result<()> {
        ensure_valid_quat(rot)?;
        let doc = self.doc.read().expect("crdt read lock");
        let tree = doc.get_tree("scene");
        anyhow::ensure!(
            !tree.is_node_deleted(&id).unwrap_or(true),
            "cannot rotate deleted or missing prop"
        );
        let meta = tree.get_meta(id).context("get prop metadata for rotate")?;
        meta.insert("rot", pack_f32s(&rot))?;
        doc.commit();
        Ok(())
    }

    /// Scales an existing prop atomically via an LWW binary blob, clamping extents to safe bounds.
    pub fn scale_prop(&self, id: TreeID, scale: [f32; 3]) -> Result<()> {
        ensure_finite(&scale, "scale")?;
        let scale = clamp_prop_scale(scale);
        let doc = self.doc.read().expect("crdt read lock");
        let tree = doc.get_tree("scene");
        anyhow::ensure!(
            !tree.is_node_deleted(&id).unwrap_or(true),
            "cannot scale deleted or missing prop"
        );
        let meta = tree.get_meta(id).context("get prop metadata for scale")?;
        meta.insert("scale", pack_f32s(&scale))?;
        doc.commit();
        Ok(())
    }

    /// Recolors an existing prop atomically via an LWW binary blob.
    pub fn recolor_prop(&self, id: TreeID, color: [f32; 4]) -> Result<()> {
        ensure_finite(&color, "color")?;
        let color = clamp_color(color);
        let doc = self.doc.read().expect("crdt read lock");
        let tree = doc.get_tree("scene");
        anyhow::ensure!(
            !tree.is_node_deleted(&id).unwrap_or(true),
            "cannot recolor deleted or missing prop"
        );
        let meta = tree.get_meta(id).context("get prop metadata for recolor")?;
        meta.insert("color", pack_f32s(&color))?;
        doc.commit();
        Ok(())
    }

    /// Updates position, rotation, and scale of an existing prop atomically in a single commit.
    pub fn transform_prop(
        &self,
        id: TreeID,
        pos: [f32; 3],
        rot: [f32; 4],
        scale: [f32; 3],
    ) -> Result<()> {
        ensure_finite(&pos, "pos")?;
        ensure_valid_quat(rot)?;
        ensure_finite(&scale, "scale")?;
        let scale = clamp_prop_scale(scale);
        let doc = self.doc.read().expect("crdt read lock");
        let tree = doc.get_tree("scene");
        anyhow::ensure!(
            !tree.is_node_deleted(&id).unwrap_or(true),
            "cannot transform deleted or missing prop"
        );
        let meta = tree
            .get_meta(id)
            .context("get prop metadata for transform")?;
        meta.insert("pos", pack_f32s(&pos))?;
        meta.insert("rot", pack_f32s(&rot))?;
        meta.insert("scale", pack_f32s(&scale))?;
        doc.commit();
        Ok(())
    }

    /// Duplicates an existing prop's `kind`, `rot`, `scale`, and `color` at `new_pos`.
    pub fn duplicate_prop(&self, id: TreeID, new_pos: [f32; 3]) -> Result<TreeID> {
        ensure_finite(&new_pos, "new_pos")?;
        let source = self
            .get_prop(id)
            .context("cannot duplicate deleted or missing prop")?;
        self.spawn_prop(source.kind, new_pos, source.rot, source.scale, source.color)
    }

    /// Reads a single active (non-deleted) prop from the `scene` tree by `TreeID`.
    pub fn get_prop(&self, id: TreeID) -> Option<SceneProp> {
        let doc = self.doc.read().expect("crdt read lock");
        let tree = doc.get_tree("scene");
        read_scene_prop(&tree, id)
    }

    /// Deletes an existing prop from the `scene` tree.
    pub fn delete_prop(&self, id: TreeID) -> Result<()> {
        let doc = self.doc.read().expect("crdt read lock");
        let tree = doc.get_tree("scene");
        tree.delete(id).context("delete scene prop")?;
        doc.commit();
        Ok(())
    }

    /// Lists all active (non-deleted) props in the `scene` tree.
    pub fn list_props(&self) -> Vec<SceneProp> {
        let doc = self.doc.read().expect("crdt read lock");
        let tree = doc.get_tree("scene");
        let mut props = Vec::new();

        for node_id in tree.nodes() {
            if let Some(prop) = read_scene_prop(&tree, node_id) {
                props.push(prop);
            }
        }

        props
    }

    /// Writes a peer's `display_name`, optional `avatar_manifest_hash`, and RGBA
    /// `capsule_color` into the CRDT `profile` map keyed by the authenticated `peer_key`.
    pub fn set_profile(&self, peer_key: &str, profile: &PeerProfile) -> Result<()> {
        anyhow::ensure!(!peer_key.trim().is_empty(), "peer_key must not be empty");
        anyhow::ensure!(
            profile.capsule_color.iter().all(|c| c.is_finite()),
            "capsule_color channels must be finite"
        );
        let doc = self.doc.read().expect("crdt read lock");
        let profiles = doc.get_map("profile");
        let entry = profiles
            .ensure_mergeable_map(peer_key)
            .map_err(|e| anyhow::anyhow!("ensure profile entry failed: {e}"))?;
        entry.insert("display_name", profile.display_name.as_str())?;
        match profile
            .avatar_manifest_hash
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            Some(hash) => {
                entry.insert("avatar_manifest_hash", hash)?;
            }
            None => {
                entry.delete("avatar_manifest_hash")?;
            }
        }
        entry.insert("capsule_color", pack_f32s(&profile.capsule_color))?;
        doc.commit_with(CommitOptions::new().origin(PROFILE_ORIGIN));
        Ok(())
    }

    /// Reads a peer's [`PeerProfile`] from the CRDT `profile` map.
    pub fn get_profile(&self, peer_key: &str) -> Option<PeerProfile> {
        let doc = self.doc.read().expect("crdt read lock");
        let profiles = doc.get_map("profile");
        let loro::ValueOrContainer::Container(loro::Container::Map(entry)) =
            profiles.get(peer_key)?
        else {
            return None;
        };
        let LoroValue::Map(map) = entry.get_deep_value() else {
            return None;
        };
        let display_name = match map.get("display_name") {
            Some(LoroValue::String(s)) => s.to_string(),
            _ => String::new(),
        };
        let avatar_manifest_hash = match map.get("avatar_manifest_hash") {
            Some(LoroValue::String(s)) if !s.trim().is_empty() => Some(s.to_string()),
            _ => None,
        };
        let capsule_color = map
            .get("capsule_color")
            .and_then(unpack_f32::<4>)
            .filter(|c| c.iter().all(|v| v.is_finite()))
            .unwrap_or([0.20, 0.75, 0.95, 1.0]);
        Some(PeerProfile {
            display_name,
            avatar_manifest_hash,
            capsule_color,
        })
    }

    /// Lists all peer profiles currently stored in the CRDT `profile` map.
    pub fn list_profiles(&self) -> HashMap<String, PeerProfile> {
        let doc = self.doc.read().expect("crdt read lock");
        let profiles = doc.get_map("profile");
        let LoroValue::Map(root) = profiles.get_deep_value() else {
            return HashMap::new();
        };
        let mut out = HashMap::new();
        for (peer_key, val) in root.iter() {
            let LoroValue::Map(map) = val else {
                continue;
            };
            let display_name = match map.get("display_name") {
                Some(LoroValue::String(s)) => s.to_string(),
                _ => String::new(),
            };
            let avatar_manifest_hash = match map.get("avatar_manifest_hash") {
                Some(LoroValue::String(s)) if !s.trim().is_empty() => Some(s.to_string()),
                _ => None,
            };
            let capsule_color = map
                .get("capsule_color")
                .and_then(unpack_f32::<4>)
                .filter(|c| c.iter().all(|v| v.is_finite()))
                .unwrap_or([0.20, 0.75, 0.95, 1.0]);
            out.insert(
                peer_key.clone(),
                PeerProfile {
                    display_name,
                    avatar_manifest_hash,
                    capsule_color,
                },
            );
        }
        out
    }

    /// Exports a full `LoroDoc` snapshot for newly joining or reconnecting peers.
    pub fn export_snapshot(&self) -> Result<Vec<u8>> {
        self.doc
            .read()
            .expect("crdt read lock")
            .export(ExportMode::Snapshot)
            .map_err(|e| anyhow::anyhow!("loro export snapshot failed: {e}"))
    }

    /// Imports a snapshot or incremental diff from a remote peer.
    pub fn import_bytes(&self, bytes: &[u8]) -> Result<()> {
        self.doc
            .read()
            .expect("crdt read lock")
            .import_with(bytes, REMOTE_IMPORT_ORIGIN)
            .map_err(|e| anyhow::anyhow!("loro import failed: {e}"))?;
        Ok(())
    }
}

fn read_scene_prop(tree: &loro::LoroTree, node_id: TreeID) -> Option<SceneProp> {
    if tree.is_node_deleted(&node_id).unwrap_or(true) {
        return None;
    }
    let meta = tree.get_meta(node_id).ok()?;
    let LoroValue::Map(map) = meta.get_deep_value() else {
        return None;
    };
    let kind = match map.get("kind") {
        Some(LoroValue::String(s)) => PropKind::from_str_lossy(s.as_str()),
        _ => PropKind::Cube,
    };
    let pos = map.get("pos").and_then(unpack_f32::<3>)?;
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

    Some(SceneProp {
        id: node_id,
        kind,
        pos,
        rot,
        scale,
        color,
    })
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
        let root = crdt.deep_value();
        let LoroValue::Map(map) = root else {
            panic!("root must be map");
        };
        assert!(!map.contains_key("avatars"));
        assert!(!map.contains_key("avatar"));
    }

    #[test]
    fn profile_map_syncs_display_name_avatar_hash_and_capsule_color() {
        let host = WorldCrdt::new(7, 32.0);
        let hash = format!("blake3:{}", "c".repeat(64));
        let profile = PeerProfile {
            display_name: "Nova".to_string(),
            avatar_manifest_hash: Some(hash.clone()),
            capsule_color: [0.95, 0.42, 0.18, 1.0],
        };
        host.set_profile("peer-1", &profile).expect("set profile");
        assert!(host.set_profile("", &profile).is_err());

        let snap = host.export_snapshot().expect("export snapshot");
        let peer = WorldCrdt::new_empty();
        peer.import_bytes(&snap).expect("import snapshot");

        let synced = peer.get_profile("peer-1").expect("synced profile");
        assert_eq!(synced, profile);

        // Renaming updates the existing entry in place.
        let renamed = PeerProfile {
            display_name: "Nova Star".to_string(),
            ..profile
        };
        peer.set_profile("peer-1", &renamed).expect("rename");
        assert_eq!(
            peer.get_profile("peer-1").map(|p| p.display_name),
            Some("Nova Star".to_string())
        );
    }

    #[test]
    fn rotate_scale_recolor_transform_duplicate_and_sync() {
        let host = WorldCrdt::new(99, 32.0);
        let id = host
            .spawn_prop(
                PropKind::Cylinder,
                [1.0, 32.0, 2.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
                PropKind::Cylinder.default_color(),
            )
            .expect("spawn");

        let new_rot = [0.0, 0.70710677, 0.0, 0.70710677];
        host.rotate_prop(id, new_rot).expect("rotate");
        assert_eq!(host.get_prop(id).expect("prop").rot, new_rot);

        host.scale_prop(id, [2.5, 4.0, 0.5]).expect("scale");
        assert_eq!(host.get_prop(id).expect("prop").scale, [2.5, 4.0, 0.5]);

        let teal = [0.1, 0.85, 0.75, 1.0];
        host.recolor_prop(id, teal).expect("recolor");
        assert_eq!(host.get_prop(id).expect("prop").color, teal);

        let moved_pos = [4.0, 33.0, -3.0];
        let rot2 = [0.0, 0.0, 0.70710677, 0.70710677];
        let scale2 = [1.5, 3.0, 1.5];
        host.transform_prop(id, moved_pos, rot2, scale2)
            .expect("transform");
        let updated = host.get_prop(id).expect("updated");
        assert_eq!(updated.pos, moved_pos);
        assert_eq!(updated.rot, rot2);
        assert_eq!(updated.scale, scale2);
        assert_eq!(updated.color, teal);

        let dup_pos = [6.0, 33.0, -3.0];
        let dup_id = host.duplicate_prop(id, dup_pos).expect("duplicate");
        assert_ne!(dup_id, id);
        let dup = host.get_prop(dup_id).expect("dup");
        assert_eq!(dup.kind, PropKind::Cylinder);
        assert_eq!(dup.pos, dup_pos);
        assert_eq!(dup.rot, rot2);
        assert_eq!(dup.scale, scale2);
        assert_eq!(dup.color, teal);

        // Sync snapshot to peer and verify exact preservation.
        let snap = host.export_snapshot().expect("export");
        let peer = WorldCrdt::new_empty();
        peer.import_bytes(&snap).expect("import");
        assert_eq!(peer.list_props().len(), 2);
        let peer_dup = peer.get_prop(dup_id).expect("peer dup");
        assert_eq!(peer_dup, dup);
    }

    #[test]
    fn prop_mutations_reject_non_finite_and_clamp_scale() {
        let crdt = WorldCrdt::new(11, 32.0);
        // Non-finite spawn values are rejected.
        assert!(crdt
            .spawn_prop(
                PropKind::Cube,
                [f32::NAN, 0.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0, 1.0],
            )
            .is_err());
        assert!(crdt
            .spawn_prop(
                PropKind::Cube,
                [0.0, 0.0, 0.0],
                [0.0, 0.0, 0.0, 0.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0, 1.0],
            )
            .is_err());

        let id = crdt
            .spawn_prop(
                PropKind::Cube,
                [0.0, 32.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [0.01, 50.0, -2.0],
                [1.5, -0.2, 0.5, 1.0],
            )
            .expect("spawn clamped");
        let prop = crdt.get_prop(id).expect("prop");
        assert_eq!(prop.scale, [MIN_PROP_SCALE, MAX_PROP_SCALE, MIN_PROP_SCALE]);
        assert_eq!(prop.color, [1.0, 0.0, 0.5, 1.0]);

        assert!(crdt
            .rotate_prop(id, [f32::INFINITY, 0.0, 0.0, 1.0])
            .is_err());
        assert!(crdt.rotate_prop(id, [0.0, 0.0, 0.0, 0.0]).is_err());
        assert!(crdt.scale_prop(id, [1.0, f32::NAN, 1.0]).is_err());
        assert!(crdt
            .recolor_prop(id, [0.5, 0.5, f32::NEG_INFINITY, 1.0])
            .is_err());
        assert!(crdt
            .transform_prop(
                id,
                [f32::NAN, 0.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0]
            )
            .is_err());
        assert!(crdt.duplicate_prop(id, [0.0, f32::INFINITY, 0.0]).is_err());

        // Deleting prevents further mutations.
        crdt.delete_prop(id).expect("delete");
        assert!(crdt.scale_prop(id, [2.0, 2.0, 2.0]).is_err());
        assert!(crdt.recolor_prop(id, [0.2, 0.3, 0.4, 1.0]).is_err());
        assert!(crdt.duplicate_prop(id, [1.0, 1.0, 1.0]).is_err());
    }

    #[test]
    fn undo_manager_groups_gestures_and_excludes_remote_peer_edits() {
        let local = WorldCrdt::new(42, 32.0);
        let remote = WorldCrdt::new_empty();
        remote
            .import_bytes(&local.export_snapshot().expect("snap"))
            .expect("initial sync");

        // Local user spawns a prop.
        let local_id = local
            .spawn_prop(
                PropKind::Cube,
                [0.0, 32.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.9, 0.4, 0.2, 1.0],
            )
            .expect("local spawn");

        // Remote peer spawns its own prop and sends update to local.
        let mut remote_rx = remote.subscribe_local_updates();
        let remote_id = remote
            .spawn_prop(
                PropKind::Sphere,
                [10.0, 32.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.5, 1.5, 1.5],
                [0.2, 0.8, 0.9, 1.0],
            )
            .expect("remote spawn");
        while let Ok(diff) = remote_rx.try_recv() {
            local.import_bytes(&diff).expect("import remote diff");
        }
        assert_eq!(local.list_props().len(), 2);

        // Local user performs a multi-step grouped gesture (translate + scale + recolor).
        local.begin_undo_gesture().expect("begin gesture");
        local
            .move_prop(local_id, [2.0, 32.0, 0.0], [0.0, 0.0, 0.0, 1.0])
            .expect("step 1");
        local.scale_prop(local_id, [2.0, 2.0, 2.0]).expect("step 2");
        local
            .recolor_prop(local_id, [0.1, 0.9, 0.3, 1.0])
            .expect("step 3");
        local.end_undo_gesture();

        // Single undo reverts the entire grouped gesture, leaving the remote prop untouched.
        assert!(local.can_undo());
        assert!(local.undo().expect("undo gesture"));
        let after_undo = local.get_prop(local_id).expect("local prop still exists");
        assert_eq!(after_undo.pos, [0.0, 32.0, 0.0]);
        assert_eq!(after_undo.scale, [1.0, 1.0, 1.0]);
        assert_eq!(after_undo.color, [0.9, 0.4, 0.2, 1.0]);
        assert!(
            local.get_prop(remote_id).is_some(),
            "remote peer prop must not be undone"
        );

        // Redo restores the entire grouped gesture.
        assert!(local.can_redo());
        assert!(local.redo().expect("redo gesture"));
        let after_redo = local.get_prop(local_id).expect("local prop");
        assert_eq!(after_redo.pos, [2.0, 32.0, 0.0]);
        assert_eq!(after_redo.scale, [2.0, 2.0, 2.0]);
        assert_eq!(after_redo.color, [0.1, 0.9, 0.3, 1.0]);

        // Two undos revert the gesture and then the local spawn, still keeping the remote prop.
        assert!(local.undo().expect("undo 1"));
        assert!(local.undo().expect("undo 2"));
        assert!(local.get_prop(local_id).is_none());
        assert!(local.get_prop(remote_id).is_some());
        assert!(
            !local.can_undo(),
            "remote edits must not be on local undo stack"
        );
    }
}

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
use loro::{ExportMode, LoroDoc, LoroValue, Subscription, TreeID};
use tokio::sync::mpsc;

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
    pub bio: Option<String>,
    pub avatar_manifest_hash: Option<String>,
    pub capsule_color: [f32; 4],
}

impl Default for PeerProfile {
    fn default() -> Self {
        Self {
            display_name: "Explorer".to_string(),
            bio: None,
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
        Self {
            doc: Arc::new(RwLock::new(doc)),
            update_senders: Arc::new(Mutex::new(Vec::new())),
            subscriptions: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Creates an empty `WorldCrdt` ready to import a host snapshot on join.
    pub fn new_empty() -> Self {
        Self {
            doc: Arc::new(RwLock::new(LoroDoc::new())),
            update_senders: Arc::new(Mutex::new(Vec::new())),
            subscriptions: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Loads a `WorldCrdt` from a serialized Loro snapshot blob.
    pub fn from_snapshot(bytes: &[u8]) -> Result<Self> {
        let doc = LoroDoc::new();
        doc.import(bytes)
            .map_err(|e| anyhow::anyhow!("loro import snapshot failed: {e}"))?;
        Ok(Self {
            doc: Arc::new(RwLock::new(doc)),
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
            .import(bytes)
            .map_err(|e| anyhow::anyhow!("loro replace snapshot failed: {e}"))?;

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
            let mut subs = self.subscriptions.lock().expect("subscriptions lock");
            *subs = new_subs;
        }
        Ok(())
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
        let doc = self.doc.read().expect("crdt read lock");
        let tree = doc.get_tree("scene");
        let meta = tree.get_meta(id).context("get prop metadata for move")?;
        meta.insert("pos", pack_f32s(&pos))?;
        meta.insert("rot", pack_f32s(&rot))?;
        doc.commit();
        Ok(())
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
            .bio
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(bio) => {
                let bounded: String = bio.chars().filter(|c| !c.is_control()).take(280).collect();
                if bounded.is_empty() {
                    entry.delete("bio")?;
                } else {
                    entry.insert("bio", bounded.as_str())?;
                }
            }
            None => {
                entry.delete("bio")?;
            }
        }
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
        doc.commit();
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
        let bio = match map.get("bio") {
            Some(LoroValue::String(s)) if !s.trim().is_empty() => Some(s.to_string()),
            _ => None,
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
            bio,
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
            let bio = match map.get("bio") {
                Some(LoroValue::String(s)) if !s.trim().is_empty() => Some(s.to_string()),
                _ => None,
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
                    bio,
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
            bio: Some("Spherical architect".to_string()),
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

        // Renaming and clearing bio updates the existing entry in place.
        let renamed = PeerProfile {
            display_name: "Nova Star".to_string(),
            bio: None,
            ..profile
        };
        peer.set_profile("peer-1", &renamed).expect("rename");
        let updated = peer.get_profile("peer-1").expect("updated profile");
        assert_eq!(updated.display_name, "Nova Star");
        assert_eq!(updated.bio, None);

        // Backward compatibility: a peer entry written without a bio key still decodes cleanly.
        {
            let doc = peer.doc.read().expect("crdt read lock");
            let profiles = doc.get_map("profile");
            let legacy = profiles.ensure_mergeable_map("legacy-peer").unwrap();
            legacy.insert("display_name", "Legacy Peer").unwrap();
            doc.commit();
        }
        let legacy_profile = peer.get_profile("legacy-peer").expect("legacy profile");
        assert_eq!(legacy_profile.display_name, "Legacy Peer");
        assert_eq!(legacy_profile.bio, None);
    }
}

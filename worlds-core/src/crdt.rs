use std::collections::BTreeMap;
use std::str::FromStr;

use iroh::{EndpointId, SecretKey};
use loro::{ExportMode, LoroDoc, LoroMap, LoroValue, TreeID};
use thiserror::Error;

use crate::acl::{current_unix_secs, AclState, CapabilityToken, Role, TokenError};
use crate::blob::AssetHash;
use crate::envelope::{DiffKind, SignedDiffEnvelope};
use crate::error::AssetError;

const PEER_ID_DOMAIN: &[u8] = b"linkpoint-worlds:loro-peer-id:v1";

/// Deterministically bind a `LoroDoc` `PeerID` (`u64`) to a cryptographic `EndpointId`.
/// Guaranteed non-zero so it is always a valid Loro peer ID.
pub fn peer_id_for_endpoint(id: &EndpointId) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(PEER_ID_DOMAIN);
    hasher.update(id.as_bytes());
    let hash = hasher.finalize();
    let raw = u64::from_le_bytes(hash.as_bytes()[0..8].try_into().unwrap());
    if raw == 0 {
        1
    } else {
        raw
    }
}

#[derive(Debug, Error)]
pub enum WorldError {
    #[error("{message}")]
    WriteDenied { role: Role, message: String },
    #[error("only the world Host can perform this operation")]
    HostOnly,
    #[error("invalid capability token: {0}")]
    InvalidToken(#[from] TokenError),
    #[error("checkpoint '{0}' not found")]
    CheckpointNotFound(String),
    #[error("loro error: {0}")]
    Loro(String),
}

/// Metadata for a saved host checkpoint snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointMeta {
    pub name: String,
    pub created_at_unix_secs: u64,
    pub acl_epoch: u64,
    pub snapshot_bytes_len: usize,
}

#[derive(Debug, Clone)]
struct StoredCheckpoint {
    meta: CheckpointMeta,
    snapshot_bytes: Vec<u8>,
}

/// In-memory store of host-initiated `LoroDoc` `ExportMode::Snapshot` checkpoints.
#[derive(Debug, Default, Clone)]
pub struct CheckpointStore {
    entries: BTreeMap<String, StoredCheckpoint>,
    latest_name: Option<String>,
}

impl CheckpointStore {
    pub fn save(
        &mut self,
        name: impl Into<String>,
        acl_epoch: u64,
        now_unix_secs: u64,
        snapshot_bytes: Vec<u8>,
    ) -> CheckpointMeta {
        let name = name.into();
        let meta = CheckpointMeta {
            name: name.clone(),
            created_at_unix_secs: now_unix_secs,
            acl_epoch,
            snapshot_bytes_len: snapshot_bytes.len(),
        };
        self.latest_name = Some(name.clone());
        self.entries.insert(
            name,
            StoredCheckpoint {
                meta: meta.clone(),
                snapshot_bytes,
            },
        );
        meta
    }

    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.entries.get(name).map(|c| c.snapshot_bytes.as_slice())
    }

    pub fn latest_name(&self) -> Option<&str> {
        self.latest_name.as_deref()
    }

    pub fn list(&self) -> Vec<CheckpointMeta> {
        self.entries.values().map(|c| c.meta.clone()).collect()
    }
}

/// Persistent world CRDT with host-owned `acl` map, `EndpointId`-bound `LoroDoc` peer ID,
/// local write guards, signed diff envelope production, and checkpoint snapshots.
pub struct AuthorizedWorldCrdt {
    pub doc: LoroDoc,
    local_secret: SecretKey,
    local_id: EndpointId,
    host_id: EndpointId,
    acl: AclState,
    local_capability: Option<CapabilityToken>,
    checkpoints: CheckpointStore,
}

impl AuthorizedWorldCrdt {
    /// Create a new personal world as the Host (`Role::Owner`).
    /// Initializes `world` (`seed`, `manifold`, `radius`) and `acl` (`host_id`, `acl_epoch`, `roles`).
    pub fn new_host(host_secret: SecretKey, seed: u64, radius: f32) -> Result<Self, WorldError> {
        let host_id = host_secret.public();
        let doc = LoroDoc::new();
        doc.set_peer_id(peer_id_for_endpoint(&host_id))
            .map_err(|e| WorldError::Loro(e.to_string()))?;

        let world = doc.get_map("world");
        world
            .insert("seed", seed as i64)
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        world
            .insert("manifold", "sphere")
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        world
            .insert("radius", radius as f64)
            .map_err(|e| WorldError::Loro(e.to_string()))?;

        let acl_state = AclState::new(host_id);
        Self::write_acl_to_doc(&doc, &acl_state)?;
        doc.commit();

        Ok(Self {
            doc,
            local_secret: host_secret,
            local_id: host_id,
            host_id,
            acl: acl_state,
            local_capability: None,
            checkpoints: CheckpointStore::default(),
        })
    }

    /// Create a joiner's `WorldCrdt` bound to `joiner_secret` and expecting `host_id` as the
    /// authoritative world owner. Defaults to `Role::Visitor` (read-only).
    pub fn new_joiner(joiner_secret: SecretKey, host_id: EndpointId) -> Result<Self, WorldError> {
        let local_id = joiner_secret.public();
        let doc = LoroDoc::new();
        doc.set_peer_id(peer_id_for_endpoint(&local_id))
            .map_err(|e| WorldError::Loro(e.to_string()))?;

        Ok(Self {
            doc,
            local_secret: joiner_secret,
            local_id,
            host_id,
            acl: AclState::new(host_id),
            local_capability: None,
            checkpoints: CheckpointStore::default(),
        })
    }

    pub fn local_id(&self) -> EndpointId {
        self.local_id
    }

    pub fn host_id(&self) -> EndpointId {
        self.host_id
    }

    pub fn is_host(&self) -> bool {
        self.local_id == self.host_id
    }

    pub fn acl_state(&self) -> &AclState {
        &self.acl
    }

    pub fn acl_epoch(&self) -> u64 {
        self.acl.acl_epoch
    }

    pub fn local_capability(&self) -> Option<&CapabilityToken> {
        self.local_capability.as_ref()
    }

    pub fn checkpoints(&self) -> &CheckpointStore {
        &self.checkpoints
    }

    /// Determine the local peer's effective role at `now_unix_secs`.
    pub fn local_role_at(&self, now_unix_secs: u64) -> Role {
        if self.is_host() {
            return Role::Owner;
        }
        if let Some(tok) = &self.local_capability {
            if tok
                .verify(
                    &self.host_id,
                    &self.local_id,
                    self.acl.acl_epoch,
                    now_unix_secs,
                )
                .is_ok()
                && self.acl.role_of(&self.local_id) != Role::Visitor
            {
                return tok.role;
            }
            // Also allow immediate Builder unlock when the token is freshly issued at an epoch
            // >= current known epoch (before the ACL CRDT diff arrives over gossip).
            if tok
                .verify(
                    &self.host_id,
                    &self.local_id,
                    self.acl.acl_epoch,
                    now_unix_secs,
                )
                .is_ok()
                && tok.acl_epoch >= self.acl.acl_epoch
            {
                // If ACL explicitly has us as Visitor at the SAME epoch, respect revocation.
                if let Some(&Role::Visitor) = self.acl.roles.get(&self.local_id) {
                    if self.acl.acl_epoch >= tok.acl_epoch {
                        return Role::Visitor;
                    }
                }
                return tok.role;
            }
        }
        Role::Visitor
    }

    pub fn local_role(&self) -> Role {
        self.local_role_at(current_unix_secs())
    }

    /// Plain-language role label (`Host`, `Builder`, `Visitor`).
    pub fn local_role_label(&self) -> &'static str {
        self.local_role().display_label()
    }

    /// Plain-language status banner for the local peer.
    pub fn local_status_message(&self) -> &'static str {
        self.local_role().status_message()
    }

    /// Store a host-signed `CapabilityToken` received by a joiner.
    pub fn install_capability_token(
        &mut self,
        token: CapabilityToken,
        now_unix_secs: u64,
    ) -> Result<(), WorldError> {
        token.verify(
            &self.host_id,
            &self.local_id,
            self.acl.acl_epoch,
            now_unix_secs,
        )?;
        self.local_capability = Some(token);
        Ok(())
    }

    /// Sign an incremental diff envelope for already-exported CRDT update bytes.
    pub fn sign_incremental_diff(
        &self,
        diff_bytes: Vec<u8>,
        now_unix_secs: u64,
    ) -> Result<SignedDiffEnvelope, WorldError> {
        self.ensure_local_write(now_unix_secs)?;
        let (acl_epoch, capability) = if self.is_host() {
            (self.acl.acl_epoch, None)
        } else {
            let tok = self
                .local_capability
                .clone()
                .ok_or_else(|| WorldError::WriteDenied {
                    role: Role::Visitor,
                    message: Role::Visitor.read_only_edit_feedback().to_string(),
                })?;
            (tok.acl_epoch, Some(tok))
        };
        Ok(SignedDiffEnvelope::sign(
            &self.local_secret,
            DiffKind::IncrementalDiff,
            acl_epoch,
            capability,
            diff_bytes,
        ))
    }

    fn ensure_local_write(&self, now_unix_secs: u64) -> Result<(), WorldError> {
        let role = self.local_role_at(now_unix_secs);
        if !role.can_write() {
            return Err(WorldError::WriteDenied {
                role,
                message: role.read_only_edit_feedback().to_string(),
            });
        }
        Ok(())
    }

    fn ensure_host(&self) -> Result<(), WorldError> {
        if !self.is_host() {
            return Err(WorldError::HostOnly);
        }
        Ok(())
    }

    /// Host-only: promote a visitor to `Builder`, update the `acl` map, and return
    /// `(CapabilityToken, SignedDiffEnvelope)` to distribute to the peer and swarm.
    pub fn promote_to_builder(
        &mut self,
        peer_id: EndpointId,
        ttl_secs: u64,
        now_unix_secs: u64,
    ) -> Result<(CapabilityToken, SignedDiffEnvelope), WorldError> {
        self.ensure_host()?;
        let before = self.doc.oplog_vv();

        self.acl.roles.insert(peer_id, Role::Builder);
        Self::write_acl_to_doc(&self.doc, &self.acl)?;
        self.doc.commit();

        let diff_bytes = self
            .doc
            .export(ExportMode::updates(&before))
            .map_err(|e| WorldError::Loro(e.to_string()))?;

        let token = CapabilityToken::issue(
            &self.local_secret,
            peer_id,
            Role::Builder,
            self.acl.acl_epoch,
            now_unix_secs.saturating_add(ttl_secs),
        );
        let envelope = SignedDiffEnvelope::sign(
            &self.local_secret,
            DiffKind::AclUpdate,
            self.acl.acl_epoch,
            None,
            diff_bytes,
        );
        Ok((token, envelope))
    }

    /// Host-only: demote a builder to `Visitor` and increment `acl_epoch`, invalidating
    /// all prior capability tokens for revoked peers across the swarm.
    pub fn revoke_builder(
        &mut self,
        peer_id: EndpointId,
    ) -> Result<SignedDiffEnvelope, WorldError> {
        self.ensure_host()?;
        let before = self.doc.oplog_vv();

        self.acl.acl_epoch = self.acl.acl_epoch.saturating_add(1);
        self.acl.roles.insert(peer_id, Role::Visitor);
        Self::write_acl_to_doc(&self.doc, &self.acl)?;
        self.doc.commit();

        let diff_bytes = self
            .doc
            .export(ExportMode::updates(&before))
            .map_err(|e| WorldError::Loro(e.to_string()))?;

        Ok(SignedDiffEnvelope::sign(
            &self.local_secret,
            DiffKind::AclUpdate,
            self.acl.acl_epoch,
            None,
            diff_bytes,
        ))
    }

    /// Host-only: export an authoritative full snapshot (`ExportMode::Snapshot`) for new joiners
    /// (e.g. in response to `MSG_SYNC_REQ`).
    pub fn export_authoritative_snapshot(&self) -> Result<SignedDiffEnvelope, WorldError> {
        self.ensure_host()?;
        let snap = self
            .doc
            .export(ExportMode::Snapshot)
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        Ok(SignedDiffEnvelope::sign(
            &self.local_secret,
            DiffKind::AuthoritativeSnapshot,
            self.acl.acl_epoch,
            None,
            snap,
        ))
    }

    /// Host-only: save a named `ExportMode::Snapshot` checkpoint for one-step rollback.
    pub fn save_checkpoint(
        &mut self,
        name: impl Into<String>,
        now_unix_secs: u64,
    ) -> Result<CheckpointMeta, WorldError> {
        self.ensure_host()?;
        let snap = self
            .doc
            .export(ExportMode::Snapshot)
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        Ok(self
            .checkpoints
            .save(name, self.acl.acl_epoch, now_unix_secs, snap))
    }

    /// Host-only: restore world state from a named checkpoint snapshot in one step.
    /// Preserves the current monotonic `acl` map (`host_id`, `acl_epoch`, `roles`) so
    /// revoked builders remain revoked after rollback.
    pub fn restore_checkpoint(&mut self, name: &str) -> Result<SignedDiffEnvelope, WorldError> {
        self.ensure_host()?;
        let snap_bytes = self
            .checkpoints
            .get(name)
            .ok_or_else(|| WorldError::CheckpointNotFound(name.to_string()))?
            .to_vec();

        let restored = LoroDoc::new();
        restored
            .set_peer_id(peer_id_for_endpoint(&self.local_id))
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        restored
            .import(&snap_bytes)
            .map_err(|e| WorldError::Loro(e.to_string()))?;

        // Re-apply current monotonic ACL state so rollback never resurrects revoked builders
        // or downgrades acl_epoch.
        Self::write_acl_to_doc(&restored, &self.acl)?;
        restored.commit();

        let authoritative_bytes = restored
            .export(ExportMode::Snapshot)
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        self.doc = restored;

        Ok(SignedDiffEnvelope::sign(
            &self.local_secret,
            DiffKind::CheckpointRestore,
            self.acl.acl_epoch,
            None,
            authoritative_bytes,
        ))
    }

    /// Spawn a scene object with atomic binary transforms. Blocked for `Visitor` role.
    pub fn spawn_object(
        &self,
        parent: Option<TreeID>,
        asset_hash: &str,
        pos: [f32; 3],
        rot: [f32; 4],
        scale: [f32; 3],
        now_unix_secs: u64,
    ) -> Result<(TreeID, SignedDiffEnvelope), WorldError> {
        self.ensure_local_write(now_unix_secs)?;
        let before = self.doc.oplog_vv();

        let tree = self.doc.get_tree("scene");
        let node_id = tree
            .create(parent)
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        let meta = tree
            .get_meta(node_id)
            .map_err(|e| WorldError::Loro(e.to_string()))?;

        meta.insert("asset_hash", asset_hash)
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        meta.insert("pos", Self::pack_f32s(&pos))
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        meta.insert("rot", Self::pack_f32s(&rot))
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        meta.insert("scale", Self::pack_f32s(&scale))
            .map_err(|e| WorldError::Loro(e.to_string()))?;

        self.doc.commit();
        let diff_bytes = self
            .doc
            .export(ExportMode::updates(&before))
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        let envelope = self.sign_incremental_diff(diff_bytes, now_unix_secs)?;
        Ok((node_id, envelope))
    }

    /// Reparent an existing scene object. Blocked for `Visitor` role.
    pub fn reparent_object(
        &self,
        node: TreeID,
        new_parent: Option<TreeID>,
        now_unix_secs: u64,
    ) -> Result<SignedDiffEnvelope, WorldError> {
        self.ensure_local_write(now_unix_secs)?;
        let before = self.doc.oplog_vv();

        let tree = self.doc.get_tree("scene");
        tree.mov(node, new_parent)
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        self.doc.commit();

        let diff_bytes = self
            .doc
            .export(ExportMode::updates(&before))
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        self.sign_incremental_diff(diff_bytes, now_unix_secs)
    }

    /// Update an object's position blob. Blocked for `Visitor` role.
    pub fn set_position(
        &self,
        node: TreeID,
        pos: [f32; 3],
        now_unix_secs: u64,
    ) -> Result<SignedDiffEnvelope, WorldError> {
        self.ensure_local_write(now_unix_secs)?;
        let before = self.doc.oplog_vv();

        let tree = self.doc.get_tree("scene");
        let meta = tree
            .get_meta(node)
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        meta.insert("pos", Self::pack_f32s(&pos))
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        self.doc.commit();

        let diff_bytes = self
            .doc
            .export(ExportMode::updates(&before))
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        self.sign_incremental_diff(diff_bytes, now_unix_secs)
    }

    /// Set a sparse voxel delta in `terrain`. Blocked for `Visitor` role.
    pub fn set_voxel(
        &self,
        chunk: [i32; 3],
        local: [u8; 3],
        material: u16,
        density: u16,
        now_unix_secs: u64,
    ) -> Result<SignedDiffEnvelope, WorldError> {
        self.ensure_local_write(now_unix_secs)?;
        let before = self.doc.oplog_vv();

        let terrain = self.doc.get_map("terrain");
        let chunk_key = format!("{},{},{}", chunk[0], chunk[1], chunk[2]);
        let chunk_map = terrain
            .ensure_mergeable_map(&chunk_key)
            .map_err(|e| WorldError::Loro(e.to_string()))?;

        let voxel_idx =
            ((local[0] as u16) | ((local[1] as u16) << 4) | ((local[2] as u16) << 8)).to_string();
        let packed_val = (((material as u32) << 16) | (density as u32)) as i64;
        chunk_map
            .insert(&voxel_idx, packed_val)
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        self.doc.commit();

        let diff_bytes = self
            .doc
            .export(ExportMode::updates(&before))
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        self.sign_incremental_diff(diff_bytes, now_unix_secs)
    }

    /// Replace the underlying `LoroDoc` after verifying a host-signed `CheckpointRestore`.
    pub(crate) fn replace_doc_from_host_restore(
        &mut self,
        snapshot_bytes: &[u8],
    ) -> Result<(), WorldError> {
        let fresh = LoroDoc::new();
        fresh
            .set_peer_id(peer_id_for_endpoint(&self.local_id))
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        fresh
            .import(snapshot_bytes)
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        self.doc = fresh;
        self.sync_acl_from_doc();
        Ok(())
    }

    /// Refresh in-memory `AclState` from the `acl` `LoroMap` after importing a host update.
    pub(crate) fn sync_acl_from_doc(&mut self) {
        let acl_map = self.doc.get_map("acl");
        let deep = acl_map.get_deep_value();
        let LoroValue::Map(root) = deep else {
            return;
        };

        if let Some(LoroValue::I64(epoch)) = root.get("acl_epoch") {
            if *epoch >= 0 && (*epoch as u64) >= self.acl.acl_epoch {
                self.acl.acl_epoch = *epoch as u64;
            }
        }

        if let Some(LoroValue::Map(roles_map)) = root.get("roles") {
            let mut parsed = BTreeMap::new();
            parsed.insert(self.host_id, Role::Owner);
            for (k, v) in roles_map.iter() {
                if let (Ok(id), LoroValue::String(role_str)) = (EndpointId::from_str(k), v) {
                    if id != self.host_id {
                        parsed.insert(id, Role::from_crdt_str(role_str.as_ref()));
                    }
                }
            }
            self.acl.roles = parsed;
        }

        // Drop local capability if it has been superseded by a higher epoch or explicit revocation.
        if let Some(tok) = &self.local_capability {
            if tok.acl_epoch < self.acl.acl_epoch
                || self.acl.role_of(&self.local_id) == Role::Visitor
            {
                self.local_capability = None;
            }
        }
    }

    fn write_acl_to_doc(doc: &LoroDoc, acl: &AclState) -> Result<(), WorldError> {
        let acl_map = doc.get_map("acl");
        acl_map
            .insert("host_id", acl.host_id.to_string())
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        acl_map
            .insert("acl_epoch", acl.acl_epoch as i64)
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        let roles_map = acl_map
            .ensure_mergeable_map("roles")
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        for (peer_id, role) in &acl.roles {
            roles_map
                .insert(&peer_id.to_string(), role.as_crdt_str())
                .map_err(|e| WorldError::Loro(e.to_string()))?;
        }
        Ok(())
    }

    fn pack_f32s(slice: &[f32]) -> LoroValue {
        let bytes: Vec<u8> = slice.iter().flat_map(|f| f.to_le_bytes()).collect();
        LoroValue::Binary(bytes.into())
    }
}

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

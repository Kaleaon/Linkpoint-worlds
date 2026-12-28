use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use iroh::{EndpointId, SecretKey};
use loro::{CommitOptions, ExportMode, LoroDoc, LoroMap, LoroValue, TreeID};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::acl::{current_unix_secs, AclState, CapabilityToken, Role, TokenError};
use crate::blob::AssetHash;
use crate::envelope::{DiffKind, SignedDiffEnvelope};
use crate::error::AssetError;
use crate::identity::{write_atomic, CHECKPOINTS_DIR, CHECKPOINT_INDEX_FILE};
use crate::permissions::{ParcelRule, PermissionFlags, Role as WorldRole, WorldPolicy};
use crate::protocol::{ObjectReturnNotice, SceneNodeId};

/// Origin prefix used when committing edits on behalf of remote peers so local `UndoManager`
/// instances never revert edits authored by other peers.
pub const REMOTE_ORIGIN_PREFIX: &str = "remote:";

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

#[derive(Debug, Error)]
pub enum CrdtError {
    #[error("loro error: {0}")]
    Loro(String),
    #[error("missing required field '{0}' in CRDT container")]
    MissingField(&'static str),
    #[error("corrupt or invalid binary data for '{0}'")]
    InvalidBinary(&'static str),
    #[error("policy serialization error: {0}")]
    PolicyCodec(#[from] bincode::Error),
}

/// Snapshot of a `scene` node's metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneNodeMeta {
    pub id: SceneNodeId,
    pub parent: Option<SceneNodeId>,
    pub asset_hash: String,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub scale: [f32; 3],
    pub creator_did: String,
    pub owner_did: String,
    pub group_id: Option<String>,
    pub permissions: PermissionFlags,
}

/// Parameters for spawning a new object in the `scene` tree.
#[derive(Debug, Clone)]
pub struct SpawnObjectParams<'a> {
    pub parent: Option<TreeID>,
    pub asset_hash: &'a str,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub scale: [f32; 3],
    pub creator_did: &'a str,
    pub owner_did: &'a str,
    pub group_id: Option<&'a str>,
    pub permissions: PermissionFlags,
}

/// Persistent world state backed by `loro::LoroDoc`:
/// - `world` (`LoroMap`): seed, manifold, radius, `host_did`, and `WorldPolicy` (visitor rules, DID->role map, groups, parcel terrain rules)
/// - `scene` (`LoroTree`): cycle-free object hierarchy with shared `asset_hash`, atomic binary `pos`/`rot`/`scale` blobs, and owner/creator/group/permission metadata
/// - `terrain` (`LoroMap`): sparse 16x16x16 voxel chunk deltas keyed by `"cx,cy,cz"`
/// - `return_notices` (`LoroMap`): host-signed bulk return notices keyed by notice_id
pub struct WorldCrdt {
    pub doc: LoroDoc,
}

impl WorldCrdt {
    /// Creates an empty `WorldCrdt` ready to receive a verified host snapshot.
    pub fn empty() -> Self {
        Self {
            doc: LoroDoc::new(),
        }
    }

    /// Initializes a new world with the given `seed` and `radius`.
    pub fn new(seed: u64, radius: f32) -> Self {
        let doc = LoroDoc::new();
        let world = doc.get_map("world");
        world.insert("seed", seed as i64).unwrap();
        world.insert("manifold", "sphere").unwrap();
        world.insert("radius", radius as f64).unwrap();
        doc.commit();
        Self { doc }
    }

    /// Initializes a new host-owned world with default safe `WorldPolicy`.
    pub fn new_hosted(seed: u64, radius: f32, host_did: &str) -> Result<Self, CrdtError> {
        Self::new_with_policy(seed, "sphere", radius, host_did, &WorldPolicy::default())
    }

    /// Initializes a new world owned by `host_did` with an explicit `WorldPolicy`.
    pub fn new_with_policy(
        seed: u64,
        manifold: &str,
        radius: f32,
        host_did: &str,
        policy: &WorldPolicy,
    ) -> Result<Self, CrdtError> {
        let crdt = Self::empty();
        let world = crdt.doc.get_map("world");
        world
            .insert("seed", seed as i64)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        world
            .insert("gen_version", 1_i64)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        world
            .insert("manifold", manifold)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        world
            .insert("radius", radius as f64)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        world
            .insert("host_did", host_did)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        crdt.write_policy_internal(policy)?;
        crdt.doc.commit();
        Ok(crdt)
    }

    /// Returns the world's `host_did` stored in the `world` map.
    pub fn host_did(&self) -> Option<String> {
        let world = self.doc.get_map("world");
        extract_string(world.get("host_did").and_then(|v| v.into_value().ok()))
    }

    /// Reads the `WorldPolicy` from the `world` map.
    pub fn policy(&self) -> Result<WorldPolicy, CrdtError> {
        let world = self.doc.get_map("world");
        let val = world
            .get("policy")
            .and_then(|v| v.into_value().ok())
            .ok_or(CrdtError::MissingField("world.policy"))?;
        match val {
            LoroValue::Binary(bytes) => Ok(bincode::deserialize(&bytes)?),
            _ => Err(CrdtError::InvalidBinary("world.policy")),
        }
    }

    /// Replaces the `WorldPolicy` stored in the `world` map (also keeping the CRDT `roles` map in sync).
    pub fn set_policy(&self, policy: &WorldPolicy) -> Result<(), CrdtError> {
        self.write_policy_internal(policy)?;
        self.doc.commit();
        Ok(())
    }

    /// Assigns a role to `did` in the world policy and `world.roles` LoroMap.
    pub fn set_role(&self, did: &str, role: WorldRole) -> Result<(), CrdtError> {
        let mut policy = self.policy()?;
        policy.roles.insert(did.to_string(), role);
        self.set_policy(&policy)
    }

    /// Adds a member DID to a named builder/parcel group in `WorldPolicy`.
    pub fn add_group_member(&self, group_id: &str, did: &str) -> Result<(), CrdtError> {
        let mut policy = self.policy()?;
        policy
            .groups
            .entry(group_id.to_string())
            .or_default()
            .insert(did.to_string());
        self.set_policy(&policy)
    }

    /// Adds or replaces a parcel/chunk-level terrain edit rule in `WorldPolicy`.
    pub fn upsert_parcel_rule(&self, rule: ParcelRule) -> Result<(), CrdtError> {
        let mut policy = self.policy()?;
        if let Some(existing) = policy
            .parcel_rules
            .iter_mut()
            .find(|r| r.parcel_id == rule.parcel_id)
        {
            *existing = rule;
        } else {
            policy.parcel_rules.push(rule);
        }
        self.set_policy(&policy)
    }

    fn write_policy_internal(&self, policy: &WorldPolicy) -> Result<(), CrdtError> {
        let world = self.doc.get_map("world");
        let encoded = bincode::serialize(policy)?;
        world
            .insert("policy", LoroValue::Binary(encoded.into()))
            .map_err(|e| CrdtError::Loro(e.to_string()))?;

        // Mirror default visitor flags and DID-to-role map directly into `world` LoroMap
        // for transparent inspection without needing to decode the binary policy blob.
        world
            .insert("default_visitor_can_spawn", policy.visitor_rules.can_spawn)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        world
            .insert(
                "default_visitor_can_modify_own",
                policy.visitor_rules.can_modify_own,
            )
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        world
            .insert(
                "default_visitor_can_modify_others",
                policy.visitor_rules.can_modify_others,
            )
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        world
            .insert(
                "default_visitor_can_sculpt",
                policy.visitor_rules.can_sculpt_terrain,
            )
            .map_err(|e| CrdtError::Loro(e.to_string()))?;

        let roles_map = world
            .ensure_mergeable_map("roles")
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        for (did, role) in &policy.roles {
            roles_map
                .insert(did, role.as_str())
                .map_err(|e| CrdtError::Loro(e.to_string()))?;
        }
        Ok(())
    }

    /// Commits pending CRDT changes with an optional origin tag.
    pub fn commit_with_origin(&self, origin: Option<&str>) {
        if let Some(orig) = origin {
            self.doc.commit_with(CommitOptions::new().origin(orig));
        } else {
            self.doc.commit();
        }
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
    /// Spawns a new object in the `scene` tree with atomic binary transforms and full ownership/permission metadata.
    pub fn spawn_object_with_meta(
        &self,
        params: SpawnObjectParams<'_>,
        origin: Option<&str>,
    ) -> Result<TreeID, CrdtError> {
        let tree = self.doc.get_tree("scene");
        let node_id = tree
            .create(params.parent)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        let meta = tree
            .get_meta(node_id)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;

        meta.insert("asset_hash", params.asset_hash)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        meta.insert("pos", Self::pack_f32s(&params.pos))
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        meta.insert("rot", Self::pack_f32s(&params.rot))
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        meta.insert("scale", Self::pack_f32s(&params.scale))
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        meta.insert("creator_did", params.creator_did)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        meta.insert("owner_did", params.owner_did)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        if let Some(gid) = params.group_id {
            meta.insert("group_id", gid)
                .map_err(|e| CrdtError::Loro(e.to_string()))?;
        }
        meta.insert("permissions", params.permissions.bits() as i64)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;

        self.commit_with_origin(origin);
        Ok(node_id)
    }

    /// Reparents an existing `scene` node.
    pub fn reparent_object(&self, node: TreeID, new_parent: Option<TreeID>) {
        let tree = self.doc.get_tree("scene");
        tree.mov(node, new_parent).unwrap();
        self.doc.commit();
    }

    /// Reparents an existing `scene` node with an explicit commit origin tag.
    pub fn reparent_object_with_origin(
        &self,
        node: TreeID,
        new_parent: Option<TreeID>,
        origin: Option<&str>,
    ) -> Result<(), CrdtError> {
        let tree = self.doc.get_tree("scene");
        tree.mov(node, new_parent)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        self.commit_with_origin(origin);
        Ok(())
    }

    /// Updates the atomic binary `pos` blob on a `scene` node.
    pub fn set_position(&self, node: TreeID, pos: [f32; 3]) {
        let tree = self.doc.get_tree("scene");
        let meta = tree.get_meta(node).unwrap();
        meta.insert("pos", Self::pack_f32s(&pos)).unwrap();
        self.doc.commit();
    }

    /// Updates the atomic binary `pos` blob on a `scene` node with an explicit commit origin tag.
    pub fn set_position_with_origin(
        &self,
        node: TreeID,
        pos: [f32; 3],
        origin: Option<&str>,
    ) -> Result<(), CrdtError> {
        let tree = self.doc.get_tree("scene");
        let meta = tree
            .get_meta(node)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        meta.insert("pos", Self::pack_f32s(&pos))
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        self.commit_with_origin(origin);
        Ok(())
    }

    /// Updates the atomic binary `rot` blob on a `scene` node.
    pub fn set_rotation(
        &self,
        node: TreeID,
        rot: [f32; 4],
        origin: Option<&str>,
    ) -> Result<(), CrdtError> {
        let tree = self.doc.get_tree("scene");
        let meta = tree
            .get_meta(node)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        meta.insert("rot", Self::pack_f32s(&rot))
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        self.commit_with_origin(origin);
        Ok(())
    }

    /// Updates the atomic binary `scale` blob on a `scene` node.
    pub fn set_scale(
        &self,
        node: TreeID,
        scale: [f32; 3],
        origin: Option<&str>,
    ) -> Result<(), CrdtError> {
        let tree = self.doc.get_tree("scene");
        let meta = tree
            .get_meta(node)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        meta.insert("scale", Self::pack_f32s(&scale))
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        self.commit_with_origin(origin);
        Ok(())
    }

    /// Updates any combination of `pos`, `rot`, `scale` atomically in one commit.
    pub fn set_transform(
        &self,
        node: TreeID,
        pos: Option<[f32; 3]>,
        rot: Option<[f32; 4]>,
        scale: Option<[f32; 3]>,
        origin: Option<&str>,
    ) -> Result<(), CrdtError> {
        let tree = self.doc.get_tree("scene");
        let meta = tree
            .get_meta(node)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        if let Some(p) = pos {
            meta.insert("pos", Self::pack_f32s(&p))
                .map_err(|e| CrdtError::Loro(e.to_string()))?;
        }
        if let Some(r) = rot {
            meta.insert("rot", Self::pack_f32s(&r))
                .map_err(|e| CrdtError::Loro(e.to_string()))?;
        }
        if let Some(s) = scale {
            meta.insert("scale", Self::pack_f32s(&s))
                .map_err(|e| CrdtError::Loro(e.to_string()))?;
        }
        self.commit_with_origin(origin);
        Ok(())
    }

    /// Updates ownership, group, or permission flags on an existing `scene` node.
    pub fn update_object_permissions(
        &self,
        node: TreeID,
        owner_did: Option<&str>,
        group_id: Option<Option<&str>>,
        permissions: Option<PermissionFlags>,
        origin: Option<&str>,
    ) -> Result<(), CrdtError> {
        let tree = self.doc.get_tree("scene");
        let meta = tree
            .get_meta(node)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        if let Some(owner) = owner_did {
            meta.insert("owner_did", owner)
                .map_err(|e| CrdtError::Loro(e.to_string()))?;
        }
        if let Some(gid_opt) = group_id {
            match gid_opt {
                Some(gid) => {
                    meta.insert("group_id", gid)
                        .map_err(|e| CrdtError::Loro(e.to_string()))?;
                }
                None => {
                    meta.delete("group_id")
                        .map_err(|e| CrdtError::Loro(e.to_string()))?;
                }
            }
        }
        if let Some(perms) = permissions {
            meta.insert("permissions", perms.bits() as i64)
                .map_err(|e| CrdtError::Loro(e.to_string()))?;
        }
        self.commit_with_origin(origin);
        Ok(())
    }

    /// Deletes a `scene` node.
    pub fn delete_object(&self, node: TreeID, origin: Option<&str>) -> Result<(), CrdtError> {
        let tree = self.doc.get_tree("scene");
        tree.delete(node)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        self.commit_with_origin(origin);
        Ok(())
    }

    /// Deletes a list of `scene` nodes in one atomic commit.
    pub fn delete_objects_batch(
        &self,
        nodes: &[TreeID],
        origin: Option<&str>,
    ) -> Result<(), CrdtError> {
        let tree = self.doc.get_tree("scene");
        for &node in nodes {
            if self.is_node_alive(node) {
                tree.delete(node)
                    .map_err(|e| CrdtError::Loro(e.to_string()))?;
            }
        }
        self.commit_with_origin(origin);
        Ok(())
    }

    /// Checks whether a `scene` node currently exists and is not deleted.
    pub fn is_node_alive(&self, node: TreeID) -> bool {
        let tree = self.doc.get_tree("scene");
        tree.contains(node) && !tree.is_node_deleted(&node).unwrap_or(true)
    }

    /// Reads full metadata for an alive `scene` node.
    pub fn get_object(&self, node: TreeID) -> Option<SceneNodeMeta> {
        if !self.is_node_alive(node) {
            return None;
        }
        let tree = self.doc.get_tree("scene");
        let meta = tree.get_meta(node).ok()?;
        let parent = tree
            .parent(node)
            .and_then(|p| p.tree_id())
            .map(SceneNodeId::from);

        let asset_hash = extract_string(meta.get("asset_hash").and_then(|v| v.into_value().ok()))?;
        let pos = unpack_f32_3(meta.get("pos").and_then(|v| v.into_value().ok()))?;
        let rot = unpack_f32_4(meta.get("rot").and_then(|v| v.into_value().ok()))?;
        let scale = unpack_f32_3(meta.get("scale").and_then(|v| v.into_value().ok()))?;
        let creator_did =
            extract_string(meta.get("creator_did").and_then(|v| v.into_value().ok()))?;
        let owner_did = extract_string(meta.get("owner_did").and_then(|v| v.into_value().ok()))?;
        let group_id = extract_string(meta.get("group_id").and_then(|v| v.into_value().ok()));
        let perm_bits =
            extract_i64(meta.get("permissions").and_then(|v| v.into_value().ok()))? as u32;

        Some(SceneNodeMeta {
            id: SceneNodeId::from(node),
            parent,
            asset_hash,
            pos,
            rot,
            scale,
            creator_did,
            owner_did,
            group_id,
            permissions: PermissionFlags::new(perm_bits),
        })
    }

    /// Lists all currently alive `scene` nodes.
    pub fn list_objects(&self) -> Vec<SceneNodeMeta> {
        let tree = self.doc.get_tree("scene");
        tree.nodes()
            .into_iter()
            .filter_map(|id| self.get_object(id))
            .collect()
    }

    /// Lists all alive `scene` nodes owned by `owner_did`.
    pub fn objects_owned_by(&self, owner_did: &str) -> Vec<SceneNodeMeta> {
        self.list_objects()
            .into_iter()
            .filter(|obj| obj.owner_did == owner_did)
            .collect()
    }

    /// Writes a single sparse voxel delta into `terrain`.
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

    /// Writes a single sparse voxel delta into `terrain` with an explicit commit origin tag.
    pub fn set_voxel_with_origin(
        &self,
        chunk: [i32; 3],
        local: [u8; 3],
        material: u16,
        density: u16,
        origin: Option<&str>,
    ) -> Result<(), CrdtError> {
        self.write_voxel_uncommitted(chunk, local, material, density)?;
        self.commit_with_origin(origin);
        Ok(())
    }

    /// Writes a batch of sparse voxel deltas into `terrain` in a single atomic commit.
    pub fn set_voxels_batch(
        &self,
        edits: &[crate::protocol::VoxelEdit],
        origin: Option<&str>,
    ) -> Result<(), CrdtError> {
        for edit in edits {
            self.write_voxel_uncommitted(edit.chunk, edit.local, edit.material, edit.density)?;
        }
        self.commit_with_origin(origin);
        Ok(())
    }

    fn write_voxel_uncommitted(
        &self,
        chunk: [i32; 3],
        local: [u8; 3],
        material: u16,
        density: u16,
    ) -> Result<(), CrdtError> {
        let terrain = self.doc.get_map("terrain");
        let chunk_key = format!("{},{},{}", chunk[0], chunk[1], chunk[2]);
        let chunk_map = terrain
            .ensure_mergeable_map(&chunk_key)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;

        let voxel_idx = Self::voxel_index_key(local);
        let packed_val = (((material as u32) << 16) | (density as u32)) as i64;
        chunk_map
            .insert(&voxel_idx, packed_val)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        Ok(())
    }

    /// Reads `(material, density)` for a voxel, or `None` if unmodified.
    pub fn get_voxel(&self, chunk: [i32; 3], local: [u8; 3]) -> Option<(u16, u16)> {
        let terrain = self.doc.get_map("terrain");
        let chunk_key = format!("{},{},{}", chunk[0], chunk[1], chunk[2]);
        let container = terrain.get(&chunk_key)?;
        let chunk_map = container.into_container().ok()?.into_map().ok()?;
        let voxel_idx = Self::voxel_index_key(local);
        let packed =
            extract_i64(chunk_map.get(&voxel_idx).and_then(|v| v.into_value().ok()))? as u32;
        let material = (packed >> 16) as u16;
        let density = (packed & 0xFFFF) as u16;
        Some((material, density))
    }

    /// Records a host-signed `ObjectReturnNotice` inside `return_notices` for auditability.
    pub fn record_return_notice(
        &self,
        notice: &ObjectReturnNotice,
        origin: Option<&str>,
    ) -> Result<(), CrdtError> {
        let notices = self.doc.get_map("return_notices");
        let encoded = bincode::serialize(notice)?;
        notices
            .insert(
                &notice.notice_id.to_string(),
                LoroValue::Binary(encoded.into()),
            )
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        self.commit_with_origin(origin);
        Ok(())
    }

    /// Reads all recorded `ObjectReturnNotice` entries from `return_notices`.
    pub fn list_return_notices(&self) -> Vec<ObjectReturnNotice> {
        let notices = self.doc.get_map("return_notices");
        let mut out = Vec::new();
        notices.for_each(|_, v| {
            if let Ok(LoroValue::Binary(bytes)) = v.into_value() {
                if let Ok(notice) = bincode::deserialize::<ObjectReturnNotice>(&bytes) {
                    out.push(notice);
                }
            }
        });
        out
    }

    fn voxel_index_key(local: [u8; 3]) -> String {
        (((local[0] as u16) & 0x0F)
            | (((local[1] as u16) & 0x0F) << 4)
            | (((local[2] as u16) & 0x0F) << 8))
            .to_string()
    }

    pub fn pack_f32s(slice: &[f32]) -> LoroValue {
        let bytes: Vec<u8> = slice.iter().flat_map(|f| f.to_le_bytes()).collect();
        LoroValue::Binary(bytes.into())
    }
}

fn extract_string(val: Option<LoroValue>) -> Option<String> {
    match val? {
        LoroValue::String(s) => Some(s.to_string()),
        _ => None,
    }
}

fn extract_i64(val: Option<LoroValue>) -> Option<i64> {
    match val? {
        LoroValue::I64(v) => Some(v),
        _ => None,
    }
}

fn unpack_f32_3(val: Option<LoroValue>) -> Option<[f32; 3]> {
    match val? {
        LoroValue::Binary(b) if b.len() == 12 => Some([
            f32::from_le_bytes(b[0..4].try_into().ok()?),
            f32::from_le_bytes(b[4..8].try_into().ok()?),
            f32::from_le_bytes(b[8..12].try_into().ok()?),
        ]),
        _ => None,
    }
}

fn unpack_f32_4(val: Option<LoroValue>) -> Option<[f32; 4]> {
    match val? {
        LoroValue::Binary(b) if b.len() == 16 => Some([
            f32::from_le_bytes(b[0..4].try_into().ok()?),
            f32::from_le_bytes(b[4..8].try_into().ok()?),
            f32::from_le_bytes(b[8..12].try_into().ok()?),
            f32::from_le_bytes(b[12..16].try_into().ok()?),
        ]),
        _ => None,
    }
}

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
    #[error("checkpoint storage I/O error: {0}")]
    Io(String),
    #[error("checkpoint manifest serialization error: {0}")]
    Serialization(String),
}

/// Default retention cap on automatic checkpoints to bound disk usage.
pub const DEFAULT_MAX_AUTO_CHECKPOINTS: usize = 20;

const CHECKPOINT_MANIFEST_VERSION: u32 = 1;

/// Metadata for a saved host checkpoint snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointMeta {
    pub name: String,
    pub created_at_unix_secs: u64,
    #[serde(default)]
    pub acl_epoch: u64,
    pub snapshot_bytes_len: usize,
    #[serde(default)]
    pub automatic: bool,
    #[serde(default)]
    pub file_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CheckpointManifest {
    version: u32,
    latest_name: Option<String>,
    max_auto_checkpoints: usize,
    entries: Vec<CheckpointMeta>,
}

#[derive(Debug, Clone)]
struct StoredCheckpoint {
    meta: CheckpointMeta,
    /// Snapshot bytes retained in RAM only for in-memory stores (`storage_dir` is `None`)
    /// or when `save()` falls back to memory after a disk write error.
    snapshot_bytes: Option<Vec<u8>>,
}

/// Sanitizes an arbitrary checkpoint name into a safe, collision-free `.loro` filename
/// so path traversal characters can never escape `state_dir/checkpoints/`.
fn checkpoint_blob_filename(name: &str) -> String {
    let mut sanitized: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if sanitized.is_empty() {
        sanitized.push_str("checkpoint");
    }
    let hash_hex = blake3::hash(name.as_bytes()).to_hex();
    format!("{sanitized}-{}.loro", &hash_hex[..8])
}

/// Disk-backed (or in-memory) store of host-initiated `LoroDoc` `ExportMode::Snapshot` checkpoints.
///
/// When opened with [`CheckpointStore::open`], every snapshot blob and the JSON manifest
/// (`state_dir/checkpoints/index.json`) are persisted via atomic temp-file rename so a
/// crash mid-write never corrupts existing checkpoints. Automatic checkpoints are pruned
/// beyond `max_auto_checkpoints` (default 20), while manually named checkpoints are
/// preserved until explicitly deleted.
#[derive(Debug, Clone)]
pub struct CheckpointStore {
    entries: BTreeMap<String, StoredCheckpoint>,
    latest_name: Option<String>,
    storage_dir: Option<PathBuf>,
    max_auto_checkpoints: usize,
}

impl Default for CheckpointStore {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            latest_name: None,
            storage_dir: None,
            max_auto_checkpoints: DEFAULT_MAX_AUTO_CHECKPOINTS,
        }
    }
}

impl CheckpointStore {
    /// Opens (or initializes) a disk-backed checkpoint store under `state_dir/checkpoints/`.
    pub fn open(
        state_dir: impl AsRef<Path>,
        max_auto_checkpoints: usize,
    ) -> Result<Self, WorldError> {
        let checkpoints_dir = state_dir.as_ref().join(CHECKPOINTS_DIR);
        std::fs::create_dir_all(&checkpoints_dir).map_err(|e| WorldError::Io(e.to_string()))?;

        let index_path = checkpoints_dir.join(CHECKPOINT_INDEX_FILE);
        let mut store = Self {
            entries: BTreeMap::new(),
            latest_name: None,
            storage_dir: Some(checkpoints_dir.clone()),
            max_auto_checkpoints,
        };

        if !index_path.exists() {
            return Ok(store);
        }

        let raw =
            std::fs::read_to_string(&index_path).map_err(|e| WorldError::Io(e.to_string()))?;
        let manifest: CheckpointManifest =
            serde_json::from_str(&raw).map_err(|e| WorldError::Serialization(e.to_string()))?;

        for mut meta in manifest.entries {
            if meta.file_name.is_empty() {
                meta.file_name = checkpoint_blob_filename(&meta.name);
            }
            // Defend against any hand-edited manifest attempting path traversal.
            let safe_file = Path::new(&meta.file_name)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| checkpoint_blob_filename(&meta.name));
            meta.file_name = safe_file;
            let blob_path = checkpoints_dir.join(&meta.file_name);
            if let Ok(file_meta) = std::fs::metadata(&blob_path) {
                if file_meta.is_file() {
                    meta.snapshot_bytes_len =
                        usize::try_from(file_meta.len()).unwrap_or(usize::MAX);
                    store.entries.insert(
                        meta.name.clone(),
                        StoredCheckpoint {
                            meta,
                            snapshot_bytes: None,
                        },
                    );
                }
            }
        }

        if let Some(latest) = manifest.latest_name {
            if store.entries.contains_key(&latest) {
                store.latest_name = Some(latest);
            }
        }
        if store.latest_name.is_none() {
            store.latest_name = store.newest_entry_name();
        }

        Ok(store)
    }

    pub fn with_max_auto_checkpoints(mut self, max_auto_checkpoints: usize) -> Self {
        self.max_auto_checkpoints = max_auto_checkpoints;
        self
    }

    pub fn max_auto_checkpoints(&self) -> usize {
        self.max_auto_checkpoints
    }

    pub fn set_max_auto_checkpoints(&mut self, max_auto_checkpoints: usize) {
        self.max_auto_checkpoints = max_auto_checkpoints;
    }

    pub fn storage_dir(&self) -> Option<&Path> {
        self.storage_dir.as_deref()
    }

    /// Saves a manually named checkpoint (in-memory, and persisted atomically if disk-backed).
    pub fn save(
        &mut self,
        name: impl Into<String>,
        acl_epoch: u64,
        now_unix_secs: u64,
        snapshot_bytes: Vec<u8>,
    ) -> CheckpointMeta {
        let name = name.into();
        if self.storage_dir.is_some() {
            match self.save_persisted_disk(
                name.clone(),
                acl_epoch,
                now_unix_secs,
                &snapshot_bytes,
                false,
            ) {
                Ok(meta) => meta,
                Err(_) => {
                    let file_name = checkpoint_blob_filename(&name);
                    let meta = CheckpointMeta {
                        name: name.clone(),
                        created_at_unix_secs: now_unix_secs,
                        acl_epoch,
                        snapshot_bytes_len: snapshot_bytes.len(),
                        automatic: false,
                        file_name,
                    };
                    self.latest_name = Some(name.clone());
                    self.entries.insert(
                        name,
                        StoredCheckpoint {
                            meta: meta.clone(),
                            snapshot_bytes: Some(snapshot_bytes),
                        },
                    );
                    meta
                }
            }
        } else {
            self.save_persisted(name, acl_epoch, now_unix_secs, snapshot_bytes, false)
                .expect("in-memory checkpoint save cannot fail")
        }
    }
}

/// Pending disk persistence work produced by [`CheckpointStore::commit_saved_in_memory`].
///
/// Callers can drop any mutex protecting [`CheckpointStore`] before invoking
/// [`Self::persist_manifest_and_prune`] so JSON serialization, `sync_all`, and pruned
/// file deletion never block concurrent readers.
#[derive(Debug, Clone)]
pub struct PendingCheckpointCommit {
    pub meta: CheckpointMeta,
    storage_dir: Option<PathBuf>,
    manifest: CheckpointManifest,
    pruned_files: Vec<String>,
}

impl PendingCheckpointCommit {
    /// Atomically writes `index.json` (`write_all` + `sync_all` + `rename`) and then deletes
    /// any pruned automatic checkpoint blobs only after the new manifest is durable on disk.
    pub fn persist_manifest_and_prune(&self) -> Result<(), WorldError> {
        write_manifest_to_dir(self.storage_dir.as_deref(), &self.manifest)?;
        if let Some(dir) = &self.storage_dir {
            for file in &self.pruned_files {
                let _ = std::fs::remove_file(dir.join(file));
            }
        }
        Ok(())
    }
}

/// Pending disk persistence work produced by [`CheckpointStore::delete_in_memory`].
#[derive(Debug, Clone)]
pub struct PendingCheckpointDelete {
    storage_dir: Option<PathBuf>,
    manifest: CheckpointManifest,
    removed_file: String,
}

impl PendingCheckpointDelete {
    /// Atomically writes `index.json` and then removes the deleted checkpoint blob file.
    pub fn persist_manifest_and_remove(&self) -> Result<(), WorldError> {
        write_manifest_to_dir(self.storage_dir.as_deref(), &self.manifest)?;
        if let Some(dir) = &self.storage_dir {
            let _ = std::fs::remove_file(dir.join(&self.removed_file));
        }
        Ok(())
    }
}

/// Resolved checkpoint load handle produced by [`CheckpointStore::prepare_load`].
///
/// Callers can drop any mutex protecting [`CheckpointStore`] before invoking
/// [`Self::read_bytes`] so disk reads for lazy-loaded blobs never block concurrent readers.
#[derive(Debug, Clone)]
pub struct PendingCheckpointLoad {
    pub meta: CheckpointMeta,
    source: CheckpointBlobSource,
}

#[derive(Debug, Clone)]
enum CheckpointBlobSource {
    InMemory(Vec<u8>),
    OnDisk(PathBuf),
}

impl PendingCheckpointLoad {
    /// Returns the snapshot bytes, reading from disk on demand for disk-backed checkpoints.
    pub fn read_bytes(self) -> Result<Vec<u8>, WorldError> {
        match self.source {
            CheckpointBlobSource::InMemory(bytes) => Ok(bytes),
            CheckpointBlobSource::OnDisk(blob_path) => std::fs::read(&blob_path).map_err(|e| {
                WorldError::Io(format!(
                    "failed to read checkpoint '{}' blob {}: {e}",
                    self.meta.name,
                    blob_path.display()
                ))
            }),
        }
    }
}

fn write_manifest_to_dir(
    storage_dir: Option<&Path>,
    manifest: &CheckpointManifest,
) -> Result<(), WorldError> {
    let Some(dir) = storage_dir else {
        return Ok(());
    };
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|e| WorldError::Serialization(e.to_string()))?;
    write_atomic(&dir.join(CHECKPOINT_INDEX_FILE), &bytes)
        .map_err(|e| WorldError::Io(e.to_string()))?;
    Ok(())
}

impl CheckpointStore {
    /// Writes a checkpoint snapshot blob atomically (`write_all` + `sync_all` + `rename`)
    /// without mutating the in-memory store or requiring callers to hold a lock on it.
    pub fn write_blob_atomic(
        storage_dir: Option<&Path>,
        name: &str,
        snapshot_bytes: &[u8],
    ) -> Result<String, WorldError> {
        let file_name = checkpoint_blob_filename(name);
        if let Some(dir) = storage_dir {
            write_atomic(&dir.join(&file_name), snapshot_bytes)
                .map_err(|e| WorldError::Io(e.to_string()))?;
        }
        Ok(file_name)
    }

    /// Computes the next unique deterministic automatic checkpoint name (`auto-<ts>[-n]`).
    pub fn next_automatic_name(&self, now_unix_secs: u64) -> String {
        let mut candidate = format!("auto-{now_unix_secs}");
        let mut suffix = 1u32;
        while self.entries.contains_key(&candidate) {
            candidate = format!("auto-{now_unix_secs}-{suffix}");
            suffix += 1;
        }
        candidate
    }

    /// Applies an already-persisted checkpoint blob to the in-memory index, prunes excess
    /// automatic checkpoints in memory, and returns the deferred manifest/prune disk work.
    pub fn commit_saved_in_memory(
        &mut self,
        name: impl Into<String>,
        acl_epoch: u64,
        now_unix_secs: u64,
        snapshot_bytes: Vec<u8>,
        automatic: bool,
    ) -> PendingCheckpointCommit {
        let len = snapshot_bytes.len();
        let stored_bytes = if self.storage_dir.is_some() {
            None
        } else {
            Some(snapshot_bytes)
        };
        self.commit_saved_in_memory_inner(
            name.into(),
            acl_epoch,
            now_unix_secs,
            len,
            stored_bytes,
            automatic,
        )
    }

    fn commit_saved_in_memory_inner(
        &mut self,
        name: String,
        acl_epoch: u64,
        now_unix_secs: u64,
        snapshot_bytes_len: usize,
        snapshot_bytes: Option<Vec<u8>>,
        automatic: bool,
    ) -> PendingCheckpointCommit {
        let file_name = checkpoint_blob_filename(&name);
        let meta = CheckpointMeta {
            name: name.clone(),
            created_at_unix_secs: now_unix_secs,
            acl_epoch,
            snapshot_bytes_len,
            automatic,
            file_name,
        };

        self.latest_name = Some(name.clone());
        self.entries.insert(
            name,
            StoredCheckpoint {
                meta: meta.clone(),
                snapshot_bytes,
            },
        );

        let pruned_files = self.prune_automatic_locked();
        let manifest = self.build_manifest();
        PendingCheckpointCommit {
            meta,
            storage_dir: self.storage_dir.clone(),
            manifest,
            pruned_files,
        }
    }

    /// Removes a checkpoint from the in-memory index and returns the deferred manifest/file
    /// deletion work without running disk I/O while a caller's lock is held.
    pub fn delete_in_memory(&mut self, name: &str) -> Option<PendingCheckpointDelete> {
        let removed = self.entries.remove(name)?;
        if self.latest_name.as_deref() == Some(name) {
            self.latest_name = self.newest_entry_name();
        }
        let manifest = self.build_manifest();
        Some(PendingCheckpointDelete {
            storage_dir: self.storage_dir.clone(),
            manifest,
            removed_file: removed.meta.file_name,
        })
    }

    /// Saves a checkpoint (manual or automatic), writes its blob atomically before updating
    /// `index.json`, and prunes oldest automatic checkpoints beyond `max_auto_checkpoints`.
    pub fn save_persisted(
        &mut self,
        name: impl Into<String>,
        acl_epoch: u64,
        now_unix_secs: u64,
        snapshot_bytes: Vec<u8>,
        automatic: bool,
    ) -> Result<CheckpointMeta, WorldError> {
        let name = name.into();
        if self.storage_dir.is_some() {
            self.save_persisted_disk(name, acl_epoch, now_unix_secs, &snapshot_bytes, automatic)
        } else {
            let pending = self.commit_saved_in_memory(
                name,
                acl_epoch,
                now_unix_secs,
                snapshot_bytes,
                automatic,
            );
            Ok(pending.meta)
        }
    }

    fn save_persisted_disk(
        &mut self,
        name: String,
        acl_epoch: u64,
        now_unix_secs: u64,
        snapshot_bytes: &[u8],
        automatic: bool,
    ) -> Result<CheckpointMeta, WorldError> {
        // Write blob atomically BEFORE updating index.json so a crash mid-write
        // leaves the previous index and all prior checkpoints intact.
        Self::write_blob_atomic(self.storage_dir.as_deref(), &name, snapshot_bytes)?;

        let pending = self.commit_saved_in_memory_inner(
            name,
            acl_epoch,
            now_unix_secs,
            snapshot_bytes.len(),
            None,
            automatic,
        );
        pending.persist_manifest_and_prune()?;
        Ok(pending.meta)
    }

    /// Saves a manual checkpoint with a deterministic timestamped `manual-<ts>` name.
    pub fn save_manual_default(
        &mut self,
        acl_epoch: u64,
        now_unix_secs: u64,
        snapshot_bytes: Vec<u8>,
    ) -> Result<CheckpointMeta, WorldError> {
        let mut candidate = format!("manual-{now_unix_secs}");
        let mut suffix = 1u32;
        while self.entries.contains_key(&candidate) {
            candidate = format!("manual-{now_unix_secs}-{suffix}");
            suffix += 1;
        }
        self.save_persisted(candidate, acl_epoch, now_unix_secs, snapshot_bytes, false)
    }

    /// Saves an automatic checkpoint with a deterministic timestamped name and enforces
    /// the automatic retention cap.
    pub fn save_automatic(
        &mut self,
        acl_epoch: u64,
        now_unix_secs: u64,
        snapshot_bytes: Vec<u8>,
    ) -> Result<CheckpointMeta, WorldError> {
        let candidate = self.next_automatic_name(now_unix_secs);
        self.save_persisted(candidate, acl_epoch, now_unix_secs, snapshot_bytes, true)
    }

    /// Explicitly deletes a checkpoint (manual or automatic) and updates the disk manifest.
    pub fn delete(&mut self, name: &str) -> Result<bool, WorldError> {
        let Some(pending) = self.delete_in_memory(name) else {
            return Ok(false);
        };
        pending.persist_manifest_and_remove()?;
        Ok(true)
    }

    /// Prepares a checkpoint load without performing disk I/O so callers can drop any mutex
    /// protecting the store before calling [`PendingCheckpointLoad::read_bytes`].
    pub fn prepare_load(&self, name: &str) -> Option<PendingCheckpointLoad> {
        let entry = self.entries.get(name)?;
        let source = if let Some(bytes) = &entry.snapshot_bytes {
            CheckpointBlobSource::InMemory(bytes.clone())
        } else {
            let dir = self.storage_dir.as_ref()?;
            CheckpointBlobSource::OnDisk(dir.join(&entry.meta.file_name))
        };
        Some(PendingCheckpointLoad {
            meta: entry.meta.clone(),
            source,
        })
    }

    /// Loads snapshot bytes for `name`, reading from disk on demand for disk-backed stores.
    ///
    /// Returns `Ok(None)` if no checkpoint with `name` exists in the store, or `Err(WorldError::Io)`
    /// if the backing `.loro` blob was deleted or cannot be read from disk.
    pub fn load(&self, name: &str) -> Result<Option<Vec<u8>>, WorldError> {
        let Some(pending) = self.prepare_load(name) else {
            return Ok(None);
        };
        pending.read_bytes().map(Some)
    }

    /// Retrieves snapshot bytes for `name`, borrowing from memory for in-memory stores or
    /// reading from disk on demand for disk-backed stores.
    pub fn get(&self, name: &str) -> Option<Cow<'_, [u8]>> {
        let entry = self.entries.get(name)?;
        if let Some(bytes) = &entry.snapshot_bytes {
            return Some(Cow::Borrowed(bytes.as_slice()));
        }
        let dir = self.storage_dir.as_ref()?;
        std::fs::read(dir.join(&entry.meta.file_name))
            .ok()
            .map(Cow::Owned)
    }

    /// Total snapshot blob bytes currently retained in RAM across all entries.
    pub fn resident_blob_bytes(&self) -> usize {
        self.entries
            .values()
            .filter_map(|c| c.snapshot_bytes.as_ref())
            .map(Vec::len)
            .sum()
    }

    pub fn get_meta(&self, name: &str) -> Option<&CheckpointMeta> {
        self.entries.get(name).map(|c| &c.meta)
    }

    pub fn latest_name(&self) -> Option<&str> {
        self.latest_name.as_deref()
    }

    /// Returns `(name, snapshot_bytes)` for the latest saved checkpoint, reading from disk
    /// on demand for disk-backed stores.
    pub fn latest_checkpoint(&self) -> Option<(String, Vec<u8>)> {
        let name = self
            .latest_name
            .clone()
            .or_else(|| self.newest_entry_name())?;
        let bytes = self.get(&name)?.into_owned();
        Some((name, bytes))
    }

    pub fn list(&self) -> Vec<CheckpointMeta> {
        let mut items: Vec<CheckpointMeta> =
            self.entries.values().map(|c| c.meta.clone()).collect();
        items.sort_by(|a, b| {
            a.created_at_unix_secs
                .cmp(&b.created_at_unix_secs)
                .then_with(|| a.name.cmp(&b.name))
        });
        items
    }

    fn newest_entry_name(&self) -> Option<String> {
        self.entries
            .values()
            .max_by(|a, b| {
                a.meta
                    .created_at_unix_secs
                    .cmp(&b.meta.created_at_unix_secs)
                    .then_with(|| a.meta.name.cmp(&b.meta.name))
            })
            .map(|c| c.meta.name.clone())
    }

    fn prune_automatic_locked(&mut self) -> Vec<String> {
        let mut auto_keys: Vec<(u64, String)> = self
            .entries
            .values()
            .filter(|c| c.meta.automatic)
            .map(|c| (c.meta.created_at_unix_secs, c.meta.name.clone()))
            .collect();
        if auto_keys.len() <= self.max_auto_checkpoints {
            return Vec::new();
        }
        auto_keys.sort();
        let excess = auto_keys.len() - self.max_auto_checkpoints;
        let mut pruned_files = Vec::with_capacity(excess);
        for (_, key) in auto_keys.into_iter().take(excess) {
            if let Some(removed) = self.entries.remove(&key) {
                pruned_files.push(removed.meta.file_name);
                if self.latest_name.as_deref() == Some(key.as_str()) {
                    self.latest_name = self.newest_entry_name();
                }
            }
        }
        pruned_files
    }

    fn build_manifest(&self) -> CheckpointManifest {
        CheckpointManifest {
            version: CHECKPOINT_MANIFEST_VERSION,
            latest_name: self.latest_name.clone(),
            max_auto_checkpoints: self.max_auto_checkpoints,
            entries: self.list(),
        }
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

    pub(crate) fn local_secret(&self) -> SecretKey {
        self.local_secret.clone()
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

    pub fn checkpoints_mut(&mut self) -> &mut CheckpointStore {
        &mut self.checkpoints
    }

    /// Attach a disk-backed [`CheckpointStore`] to this world instance.
    pub fn attach_checkpoint_store(&mut self, store: CheckpointStore) {
        self.checkpoints = store;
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

    /// Host-only: export a host-signed authoritative delta (`ExportMode::updates(vv)`) in
    /// response to a peer's `MSG_SYNC_REQ`.
    pub fn export_authoritative_delta(
        &self,
        vv: &loro::VersionVector,
    ) -> Result<SignedDiffEnvelope, WorldError> {
        self.ensure_host()?;
        let delta = self
            .doc
            .export(ExportMode::updates(vv))
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        Ok(SignedDiffEnvelope::sign(
            &self.local_secret,
            DiffKind::AuthoritativeSnapshot,
            self.acl.acl_epoch,
            None,
            delta,
        ))
    }

    /// Export only operations authored by this peer's bound Loro `PeerID` in incremental update
    /// format (never a snapshot and never containing foreign peer operations). Returns `Ok(None)`
    /// when this peer has not authored any local operations yet.
    pub fn export_local_updates(&self) -> Result<Option<Vec<u8>>, WorldError> {
        let local_peer = peer_id_for_endpoint(&self.local_id);
        let mut vv = self.doc.oplog_vv();
        if vv.get(&local_peer).copied().unwrap_or(0) == 0 {
            return Ok(None);
        }
        vv.remove(&local_peer);
        let delta = self
            .doc
            .export(ExportMode::updates(&vv))
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        if delta.is_empty() {
            Ok(None)
        } else {
            Ok(Some(delta))
        }
    }

    /// Host-only: save a named `ExportMode::Snapshot` checkpoint for one-step rollback.
    pub fn save_checkpoint(
        &mut self,
        name: impl Into<String>,
        now_unix_secs: u64,
    ) -> Result<CheckpointMeta, WorldError> {
        self.save_checkpoint_persisted(name, now_unix_secs, false)
    }

    /// Host-only: save a manual or automatic `ExportMode::Snapshot` checkpoint, persisting
    /// atomically to disk when a disk-backed [`CheckpointStore`] is attached.
    pub fn save_checkpoint_persisted(
        &mut self,
        name: impl Into<String>,
        now_unix_secs: u64,
        automatic: bool,
    ) -> Result<CheckpointMeta, WorldError> {
        self.ensure_host()?;
        let snap = self
            .doc
            .export(ExportMode::Snapshot)
            .map_err(|e| WorldError::Loro(e.to_string()))?;
        self.checkpoints
            .save_persisted(name, self.acl.acl_epoch, now_unix_secs, snap, automatic)
    }

    /// Host-only: restore world state from a named checkpoint snapshot in one step.
    /// Preserves the current monotonic `acl` map (`host_id`, `acl_epoch`, `roles`) so
    /// revoked builders remain revoked after rollback.
    pub fn restore_checkpoint(&mut self, name: &str) -> Result<SignedDiffEnvelope, WorldError> {
        self.ensure_host()?;
        let snap_bytes = self
            .checkpoints
            .load(name)?
            .ok_or_else(|| WorldError::CheckpointNotFound(name.to_string()))?;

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

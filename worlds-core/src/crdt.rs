use loro::{CommitOptions, ExportMode, LoroDoc, LoroMap, LoroValue, TreeID};
use thiserror::Error;

use crate::blob::AssetHash;
use crate::error::AssetError;
use crate::permissions::{ParcelRule, PermissionFlags, Role, WorldPolicy};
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
    pub fn set_role(&self, did: &str, role: Role) -> Result<(), CrdtError> {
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

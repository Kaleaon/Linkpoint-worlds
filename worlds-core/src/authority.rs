use std::collections::HashSet;

use loro::{ExportMode, LoroDoc, TreeID};
use thiserror::Error;

use crate::crdt::{CrdtError, SpawnObjectParams, WorldCrdt, REMOTE_ORIGIN_PREFIX};
use crate::identity::IdentityKeypair;
use crate::permissions::{PermissionFlags, Role, WorldPolicy};
use crate::protocol::{
    BuildIntent, DelegationScope, DelegationToken, IntentResult, ObjectReturnNotice, ProtocolError,
    RejectionReason, ReturnedObjectRecord, SceneNodeId, SignedDiffEnvelope, SignedIntentEnvelope,
};

/// Visitor count above which a personal world escalates to an SFU or community server node
/// using host-signed delegation tokens.
pub const SFU_ESCALATION_THRESHOLD: usize = 30;

#[derive(Debug, Error)]
pub enum VerifyError {
    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("loro import error: {0}")]
    ImportFailed(String),
}

/// Stateless verifier used by every peer in `run_session` and `run_planet_swarm`
/// to verify host or SFU-delegated signatures on incoming `MSG_CRDT_DIFF` frames
/// BEFORE calling `doc.import`.
pub struct DiffVerifier;

impl DiffVerifier {
    /// Decodes a `SignedDiffEnvelope` from `payload`, verifies its host (or delegated SFU)
    /// signature and size limits, and ONLY THEN imports the inner Loro diff into `doc`.
    pub fn verify_and_import(
        doc: &LoroDoc,
        payload: &[u8],
        expected_host_did: &str,
        now_ms: u64,
    ) -> Result<SignedDiffEnvelope, VerifyError> {
        let envelope = SignedDiffEnvelope::from_payload(payload)?;
        Self::verify_envelope_and_import(doc, &envelope, expected_host_did, now_ms)?;
        Ok(envelope)
    }

    /// Verifies an already-decoded `SignedDiffEnvelope` and imports it into `doc` if valid.
    pub fn verify_envelope_and_import(
        doc: &LoroDoc,
        envelope: &SignedDiffEnvelope,
        expected_host_did: &str,
        now_ms: u64,
    ) -> Result<(), VerifyError> {
        envelope.verify_signature(expected_host_did, now_ms)?;
        doc.import(&envelope.payload)
            .map_err(|e| VerifyError::ImportFailed(e.to_string()))?;
        Ok(())
    }
}

/// Outcome of a host bulk object return moderation action.
#[derive(Debug, Clone)]
pub struct ObjectReturnOutcome {
    pub notice: ObjectReturnNotice,
    pub signed_diff: SignedDiffEnvelope,
    pub removed_count: usize,
}

/// Authoritative gatekeeper running on the world host (or on a delegated SFU/server node
/// when the session escalates past 30 visitors).
pub struct HostAuthority {
    keypair: IdentityKeypair,
    host_did: String,
    delegation: Option<DelegationToken>,
    pub crdt: WorldCrdt,
    next_diff_seq: u64,
    next_notice_id: u64,
    next_token_id: u64,
    seen_intents: HashSet<(String, u64)>,
}

impl HostAuthority {
    /// Creates a primary host authority with a fresh `WorldCrdt`.
    pub fn new(
        host_keypair: IdentityKeypair,
        seed: u64,
        radius: f32,
        policy: WorldPolicy,
    ) -> Result<Self, CrdtError> {
        let host_did = host_keypair.did().to_string();
        let crdt = WorldCrdt::new_with_policy(seed, "sphere", radius, &host_did, &policy)?;
        Ok(Self {
            keypair: host_keypair,
            host_did,
            delegation: None,
            crdt,
            next_diff_seq: 1,
            next_notice_id: 1,
            next_token_id: 1,
            seen_intents: HashSet::new(),
        })
    }

    /// Creates a delegated authority running on an SFU or community server node
    /// authorized by a host-signed `DelegationToken`.
    pub fn as_delegate(
        delegate_keypair: IdentityKeypair,
        delegation: DelegationToken,
        crdt: WorldCrdt,
        now_ms: u64,
    ) -> Result<Self, ProtocolError> {
        let host_did = delegation.host_did.clone();
        if delegation.delegate_did != delegate_keypair.did() {
            return Err(ProtocolError::Identity(
                crate::identity::IdentityError::VerificationFailed,
            ));
        }
        delegation.verify(&host_did, now_ms)?;
        Ok(Self {
            keypair: delegate_keypair,
            host_did,
            delegation: Some(delegation),
            crdt,
            next_diff_seq: 1,
            next_notice_id: 1,
            next_token_id: 1,
            seen_intents: HashSet::new(),
        })
    }

    pub fn host_did(&self) -> &str {
        &self.host_did
    }

    pub fn signer_did(&self) -> &str {
        self.keypair.did_str()
    }

    /// Returns true when the session has exceeded 30 visitors and should escalate to an SFU/server node.
    pub fn should_escalate_to_sfu(visitor_count: usize) -> bool {
        visitor_count > SFU_ESCALATION_THRESHOLD
    }

    /// Issues a host-signed `DelegationToken` authorizing `delegate_did` (an SFU or server node)
    /// to sign `MSG_CRDT_DIFF` envelopes for `ttl_ms` milliseconds.
    pub fn issue_sfu_delegation_token(
        &mut self,
        delegate_did: &str,
        scope: DelegationScope,
        now_ms: u64,
        ttl_ms: u64,
    ) -> Result<DelegationToken, ProtocolError> {
        let token_id = self.next_token_id;
        self.next_token_id += 1;
        DelegationToken::sign(
            &self.keypair,
            token_id,
            delegate_did,
            now_ms,
            now_ms.saturating_add(ttl_ms),
            scope,
        )
    }

    /// Exports the full `WorldCrdt` snapshot wrapped in a host-signed (or delegated) `SignedDiffEnvelope`.
    pub fn export_signed_snapshot(&mut self) -> Result<SignedDiffEnvelope, ProtocolError> {
        let snap = self.crdt.doc.export(ExportMode::Snapshot).map_err(|_| {
            ProtocolError::Identity(crate::identity::IdentityError::VerificationFailed)
        })?;
        self.sign_diff(true, snap)
    }

    /// Exports an incremental update since `before_vv` wrapped in a host-signed `SignedDiffEnvelope`.
    pub fn export_signed_update(
        &mut self,
        before_vv: &loro::VersionVector,
    ) -> Result<SignedDiffEnvelope, ProtocolError> {
        let update = self
            .crdt
            .doc
            .export(ExportMode::updates(before_vv))
            .map_err(|_| {
                ProtocolError::Identity(crate::identity::IdentityError::VerificationFailed)
            })?;
        self.sign_diff(false, update)
    }

    fn sign_diff(
        &mut self,
        is_snapshot: bool,
        payload: Vec<u8>,
    ) -> Result<SignedDiffEnvelope, ProtocolError> {
        let seq = self.next_diff_seq;
        self.next_diff_seq += 1;
        match &self.delegation {
            Some(token) => SignedDiffEnvelope::sign_as_delegate(
                &self.keypair,
                token.clone(),
                seq,
                is_snapshot,
                payload,
            ),
            None => SignedDiffEnvelope::sign_as_host(&self.keypair, seq, is_snapshot, payload),
        }
    }

    /// Verifies a peer's `SignedIntentEnvelope`, checks `world` policy, object permissions,
    /// and parcel terrain rules, commits valid intents to `WorldCrdt`, and produces a
    /// host-signed `SignedDiffEnvelope` to broadcast.
    pub fn process_intent(
        &mut self,
        envelope: &SignedIntentEnvelope,
    ) -> (IntentResult, Option<SignedDiffEnvelope>) {
        // 1. Verify cryptographic DID signature.
        if let Err(e) = envelope.verify_signature() {
            return (
                IntentResult::Rejected {
                    intent_id: envelope.intent_id,
                    reason: RejectionReason::InvalidSignature(e.to_string()),
                },
                None,
            );
        }

        // 2. Verify target host matches this world.
        if envelope.host_did != self.host_did {
            return (
                IntentResult::Rejected {
                    intent_id: envelope.intent_id,
                    reason: RejectionReason::WrongHost {
                        expected: self.host_did.clone(),
                        actual: envelope.host_did.clone(),
                    },
                },
                None,
            );
        }

        // 3. Replay / duplicate intent check.
        let key = (envelope.sender_did.clone(), envelope.intent_id);
        if self.seen_intents.contains(&key) {
            return (
                IntentResult::Rejected {
                    intent_id: envelope.intent_id,
                    reason: RejectionReason::ReplayDetected(envelope.intent_id),
                },
                None,
            );
        }

        // 4. Load policy and validate permissions atomically before mutating anything.
        let policy = match self.crdt.policy() {
            Ok(p) => p,
            Err(e) => {
                return (
                    IntentResult::Rejected {
                        intent_id: envelope.intent_id,
                        reason: RejectionReason::CrdtError(e.to_string()),
                    },
                    None,
                );
            }
        };

        if let Err(reason) = self.authorize_intent(&envelope.sender_did, &policy, &envelope.intent)
        {
            return (
                IntentResult::Rejected {
                    intent_id: envelope.intent_id,
                    reason,
                },
                None,
            );
        }

        // 5. Commit the validated intent with remote origin so host UndoManager never reverts peer edits.
        let before_vv = self.crdt.doc.oplog_vv();
        let origin = format!("{REMOTE_ORIGIN_PREFIX}{}", envelope.sender_did);
        let created_node = match self.apply_intent(&envelope.sender_did, &envelope.intent, &origin)
        {
            Ok(node) => node,
            Err(reason) => {
                return (
                    IntentResult::Rejected {
                        intent_id: envelope.intent_id,
                        reason,
                    },
                    None,
                );
            }
        };

        self.seen_intents.insert(key);

        // 6. Export incremental Loro diff and sign with host (or delegated SFU) key.
        match self.export_signed_update(&before_vv) {
            Ok(signed_diff) => (
                IntentResult::Accepted {
                    intent_id: envelope.intent_id,
                    diff_seq: signed_diff.seq,
                    created_node,
                },
                Some(signed_diff),
            ),
            Err(e) => (
                IntentResult::Rejected {
                    intent_id: envelope.intent_id,
                    reason: RejectionReason::CrdtError(e.to_string()),
                },
                None,
            ),
        }
    }

    /// Bulk object return moderation action: removes every `scene` node owned by `target_owner_did`,
    /// records a host-signed `ObjectReturnNotice` preserving provenance, and returns the signed diff
    /// to broadcast to all connected peers.
    pub fn return_objects_for_owner(
        &mut self,
        target_owner_did: &str,
        reason: &str,
        now_ms: u64,
    ) -> Result<ObjectReturnOutcome, ProtocolError> {
        let owned = self.crdt.objects_owned_by(target_owner_did);
        let records: Vec<ReturnedObjectRecord> = owned
            .iter()
            .map(|obj| ReturnedObjectRecord {
                node: obj.id,
                asset_hash: obj.asset_hash.clone(),
                creator_did: obj.creator_did.clone(),
                owner_did: obj.owner_did.clone(),
                group_id: obj.group_id.clone(),
                permissions: obj.permissions,
                last_pos: obj.pos,
            })
            .collect();
        let tree_ids: Vec<TreeID> = owned.iter().map(|obj| TreeID::from(obj.id)).collect();
        let removed_count = tree_ids.len();

        let notice_id = self.next_notice_id;
        self.next_notice_id += 1;
        let notice = ObjectReturnNotice::sign(
            &self.keypair,
            notice_id,
            target_owner_did,
            now_ms,
            reason,
            records,
        )?;

        let before_vv = self.crdt.doc.oplog_vv();
        let origin = format!("{REMOTE_ORIGIN_PREFIX}moderation:return");
        self.crdt
            .delete_objects_batch(&tree_ids, Some(&origin))
            .map_err(|_| {
                ProtocolError::Identity(crate::identity::IdentityError::VerificationFailed)
            })?;
        self.crdt
            .record_return_notice(&notice, Some(&origin))
            .map_err(|_| {
                ProtocolError::Identity(crate::identity::IdentityError::VerificationFailed)
            })?;

        let signed_diff = self.export_signed_update(&before_vv)?;
        Ok(ObjectReturnOutcome {
            notice,
            signed_diff,
            removed_count,
        })
    }

    fn authorize_intent(
        &self,
        sender_did: &str,
        policy: &WorldPolicy,
        intent: &BuildIntent,
    ) -> Result<(), RejectionReason> {
        let role = policy.role_of(sender_did, &self.host_did);
        if role == Role::Banned {
            return Err(RejectionReason::PeerBanned(sender_did.to_string()));
        }

        match intent {
            BuildIntent::SpawnObject { parent, .. } => {
                let can_spawn = match role {
                    Role::Host | Role::Moderator | Role::Builder => true,
                    Role::Visitor => policy.visitor_rules.can_spawn,
                    Role::Banned => false,
                };
                if !can_spawn {
                    return Err(RejectionReason::SpawnDenied);
                }
                if let Some(p) = parent {
                    if !self.crdt.is_node_alive(TreeID::from(*p)) {
                        return Err(RejectionReason::InvalidParent(*p));
                    }
                }
                Ok(())
            }
            BuildIntent::MoveObject { node, .. }
            | BuildIntent::RotateObject { node, .. }
            | BuildIntent::ScaleObject { node, .. }
            | BuildIntent::TransformObject { node, .. }
            | BuildIntent::DeleteObject { node } => {
                self.authorize_object_modify(sender_did, role, policy, *node)
            }
            BuildIntent::ReparentObject { node, new_parent } => {
                self.authorize_object_modify(sender_did, role, policy, *node)?;
                if let Some(p) = new_parent {
                    if !self.crdt.is_node_alive(TreeID::from(*p)) {
                        return Err(RejectionReason::InvalidParent(*p));
                    }
                }
                Ok(())
            }
            BuildIntent::UpdateObjectPermissions { node, .. } => {
                let obj = self
                    .crdt
                    .get_object(TreeID::from(*node))
                    .ok_or(RejectionReason::ObjectNotFound(*node))?;
                if matches!(role, Role::Host | Role::Moderator) || obj.owner_did == sender_did {
                    Ok(())
                } else {
                    Err(RejectionReason::PermissionChangeDenied(*node))
                }
            }
            BuildIntent::SetVoxel(edit) => policy
                .can_sculpt_chunk(sender_did, &self.host_did, edit.chunk)
                .map_err(RejectionReason::TerrainRestricted),
            BuildIntent::SetVoxelsBatch { edits } => {
                for edit in edits {
                    policy
                        .can_sculpt_chunk(sender_did, &self.host_did, edit.chunk)
                        .map_err(RejectionReason::TerrainRestricted)?;
                }
                Ok(())
            }
            BuildIntent::Batch(intents) => {
                for sub in intents {
                    self.authorize_intent(sender_did, policy, sub)?;
                }
                Ok(())
            }
        }
    }

    fn authorize_object_modify(
        &self,
        sender_did: &str,
        role: Role,
        policy: &WorldPolicy,
        node: SceneNodeId,
    ) -> Result<(), RejectionReason> {
        let obj = self
            .crdt
            .get_object(TreeID::from(node))
            .ok_or(RejectionReason::ObjectNotFound(node))?;

        // Locked objects cannot be moved, reparented, or deleted by non-hosts.
        if obj.permissions.is_locked() && role != Role::Host {
            return Err(RejectionReason::ObjectLocked(node));
        }

        if matches!(role, Role::Host | Role::Moderator) {
            return Ok(());
        }

        let is_owner = obj.owner_did == sender_did;
        let in_object_group = obj
            .group_id
            .as_deref()
            .map(|gid| policy.is_in_group(sender_did, gid))
            .unwrap_or(false);

        let allowed = match role {
            Role::Builder => is_owner || obj.permissions.can_modify() || in_object_group,
            Role::Visitor => {
                (is_owner && policy.visitor_rules.can_modify_own)
                    || (!is_owner
                        && obj.permissions.can_modify()
                        && (policy.visitor_rules.can_modify_others || in_object_group))
            }
            Role::Host | Role::Moderator => true,
            Role::Banned => false,
        };

        if allowed {
            Ok(())
        } else {
            Err(RejectionReason::ModifyDenied(node))
        }
    }

    fn apply_intent(
        &self,
        sender_did: &str,
        intent: &BuildIntent,
        origin: &str,
    ) -> Result<Option<SceneNodeId>, RejectionReason> {
        match intent {
            BuildIntent::SpawnObject {
                parent,
                asset_hash,
                pos,
                rot,
                scale,
                group_id,
                permissions,
            } => {
                let id = self
                    .crdt
                    .spawn_object_with_meta(
                        SpawnObjectParams {
                            parent: parent.map(TreeID::from),
                            asset_hash,
                            pos: *pos,
                            rot: *rot,
                            scale: *scale,
                            creator_did: sender_did,
                            owner_did: sender_did,
                            group_id: group_id.as_deref(),
                            permissions: PermissionFlags::new(*permissions),
                        },
                        Some(origin),
                    )
                    .map_err(|e| RejectionReason::CrdtError(e.to_string()))?;
                Ok(Some(SceneNodeId::from(id)))
            }
            BuildIntent::MoveObject { node, pos } => {
                self.crdt
                    .set_position_with_origin(TreeID::from(*node), *pos, Some(origin))
                    .map_err(|e| RejectionReason::CrdtError(e.to_string()))?;
                Ok(None)
            }
            BuildIntent::RotateObject { node, rot } => {
                self.crdt
                    .set_rotation(TreeID::from(*node), *rot, Some(origin))
                    .map_err(|e| RejectionReason::CrdtError(e.to_string()))?;
                Ok(None)
            }
            BuildIntent::ScaleObject { node, scale } => {
                self.crdt
                    .set_scale(TreeID::from(*node), *scale, Some(origin))
                    .map_err(|e| RejectionReason::CrdtError(e.to_string()))?;
                Ok(None)
            }
            BuildIntent::TransformObject {
                node,
                pos,
                rot,
                scale,
            } => {
                self.crdt
                    .set_transform(TreeID::from(*node), *pos, *rot, *scale, Some(origin))
                    .map_err(|e| RejectionReason::CrdtError(e.to_string()))?;
                Ok(None)
            }
            BuildIntent::ReparentObject { node, new_parent } => {
                self.crdt
                    .reparent_object_with_origin(
                        TreeID::from(*node),
                        new_parent.map(TreeID::from),
                        Some(origin),
                    )
                    .map_err(|e| RejectionReason::CrdtError(e.to_string()))?;
                Ok(None)
            }
            BuildIntent::DeleteObject { node } => {
                self.crdt
                    .delete_object(TreeID::from(*node), Some(origin))
                    .map_err(|e| RejectionReason::CrdtError(e.to_string()))?;
                Ok(None)
            }
            BuildIntent::UpdateObjectPermissions {
                node,
                owner_did,
                group_id,
                permissions,
            } => {
                self.crdt
                    .update_object_permissions(
                        TreeID::from(*node),
                        owner_did.as_deref(),
                        group_id.as_ref().map(|g| g.as_deref()),
                        permissions.map(PermissionFlags::new),
                        Some(origin),
                    )
                    .map_err(|e| RejectionReason::CrdtError(e.to_string()))?;
                Ok(None)
            }
            BuildIntent::SetVoxel(edit) => {
                self.crdt
                    .set_voxel_with_origin(
                        edit.chunk,
                        edit.local,
                        edit.material,
                        edit.density,
                        Some(origin),
                    )
                    .map_err(|e| RejectionReason::CrdtError(e.to_string()))?;
                Ok(None)
            }
            BuildIntent::SetVoxelsBatch { edits } => {
                self.crdt
                    .set_voxels_batch(edits, Some(origin))
                    .map_err(|e| RejectionReason::CrdtError(e.to_string()))?;
                Ok(None)
            }
            BuildIntent::Batch(intents) => {
                let mut last_created = None;
                for sub in intents {
                    if let Some(id) = self.apply_intent(sender_did, sub, origin)? {
                        last_created = Some(id);
                    }
                }
                Ok(last_created)
            }
        }
    }
}

use std::collections::BTreeMap;

use loro::{ExportMode, TreeID, UndoManager};
use thiserror::Error;

use crate::authority::{DiffVerifier, VerifyError};
use crate::crdt::{CrdtError, SpawnObjectParams, WorldCrdt, REMOTE_ORIGIN_PREFIX};
use crate::identity::IdentityKeypair;
use crate::permissions::PermissionFlags;
use crate::protocol::{
    BuildIntent, IntentResult, ProtocolError, RejectionReason, SceneNodeId, SignedIntentEnvelope,
    VoxelEdit,
};

#[derive(Debug, Error)]
pub enum UndoError {
    #[error("loro undo error: {0}")]
    Loro(String),
    #[error("CRDT error: {0}")]
    Crdt(#[from] CrdtError),
    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("diff verification error: {0}")]
    Verify(#[from] VerifyError),
    #[error("a gesture is already active")]
    GestureAlreadyActive,
    #[error("no active gesture to end")]
    NoActiveGesture,
}

/// Pairs a `WorldCrdt` with `loro::UndoManager` and groups continuous drag transforms
/// or multi-voxel brush strokes into single undoable transactions while excluding
/// edits from other peers (`REMOTE_ORIGIN_PREFIX`).
pub struct BuildUndoController {
    pub undo_manager: UndoManager,
    gesture_active: bool,
}

impl BuildUndoController {
    pub fn new(crdt: &WorldCrdt) -> Self {
        let mut undo_manager = UndoManager::new(&crdt.doc);
        // Never undo edits committed on behalf of other peers.
        undo_manager.add_exclude_origin_prefix(REMOTE_ORIGIN_PREFIX);
        // Disable time-based auto-merging so explicit gesture groups are deterministic.
        undo_manager.set_merge_interval(0);
        Self {
            undo_manager,
            gesture_active: false,
        }
    }

    /// Starts grouping subsequent local edits (e.g. multi-tick drag or voxel brush stroke)
    /// into a single undoable transaction.
    pub fn begin_gesture(&mut self) -> Result<(), UndoError> {
        if self.gesture_active {
            return Err(UndoError::GestureAlreadyActive);
        }
        self.undo_manager
            .group_start()
            .map_err(|e| UndoError::Loro(e.to_string()))?;
        self.gesture_active = true;
        Ok(())
    }

    /// Finishes the current undoable gesture group.
    pub fn end_gesture(&mut self) -> Result<(), UndoError> {
        if !self.gesture_active {
            return Err(UndoError::NoActiveGesture);
        }
        self.undo_manager.group_end();
        self.gesture_active = false;
        Ok(())
    }

    pub fn undo(&mut self) -> Result<bool, UndoError> {
        self.undo_manager
            .undo()
            .map_err(|e| UndoError::Loro(e.to_string()))
    }

    pub fn redo(&mut self) -> Result<bool, UndoError> {
        self.undo_manager
            .redo()
            .map_err(|e| UndoError::Loro(e.to_string()))
    }

    pub fn can_undo(&self) -> bool {
        self.undo_manager.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.undo_manager.can_redo()
    }
}

type VoxelCoord = ([i32; 3], [u8; 3]);
type VoxelTransition = ((u16, u16), (u16, u16));

/// Captures the before/after state of a single grouped gesture so a non-host builder
/// can send a signed forward intent AND later send a signed inverse intent on `undo()`.
#[derive(Debug, Default)]
struct ActiveGestureRecorder {
    /// node -> (initial_pos, latest_pos)
    moves: BTreeMap<SceneNodeId, ([f32; 3], [f32; 3])>,
    /// node -> (initial_parent, latest_parent)
    reparents: BTreeMap<SceneNodeId, (Option<SceneNodeId>, Option<SceneNodeId>)>,
    /// (chunk, local) -> (initial_mat_density, latest_mat_density)
    voxels: BTreeMap<VoxelCoord, VoxelTransition>,
    /// Extra intents that don't collapse by key (e.g. spawn).
    extra_forward: Vec<BuildIntent>,
    extra_inverse: Vec<BuildIntent>,
}

#[derive(Debug, Clone)]
struct RecordedGesture {
    forward_intent: BuildIntent,
    inverse_intent: BuildIntent,
}

#[derive(Debug, Clone)]
struct PendingIntent {
    intent_id: u64,
    sent_at_ms: u64,
    gesture: RecordedGesture,
}

/// Non-host client build session combining:
/// 1. `authoritative`: `WorldCrdt` mutated ONLY by verified host-signed `MSG_CRDT_DIFF` frames.
/// 2. `preview`: local optimistic `WorldCrdt` paired with `BuildUndoController` (`loro::UndoManager`).
/// 3. Automatic rollback of optimistic previews on host rejection or timeout.
/// 4. Single-action `undo()` / `redo()` emitting signed inverse/forward `SignedIntentEnvelope`s.
pub struct ClientBuildSession {
    keypair: IdentityKeypair,
    expected_host_did: String,
    pub authoritative: WorldCrdt,
    pub preview: WorldCrdt,
    undo_ctrl: BuildUndoController,
    next_intent_id: u64,
    active_gesture: Option<ActiveGestureRecorder>,
    pending_intents: Vec<PendingIntent>,
    undo_stack: Vec<RecordedGesture>,
    redo_stack: Vec<RecordedGesture>,
    pub last_rejection: Option<(u64, RejectionReason)>,
}

impl ClientBuildSession {
    pub fn new(keypair: IdentityKeypair, expected_host_did: impl Into<String>) -> Self {
        let authoritative = WorldCrdt::empty();
        let preview = WorldCrdt::empty();
        let undo_ctrl = BuildUndoController::new(&preview);
        Self {
            keypair,
            expected_host_did: expected_host_did.into(),
            authoritative,
            preview,
            undo_ctrl,
            next_intent_id: 1,
            active_gesture: None,
            pending_intents: Vec::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_rejection: None,
        }
    }

    pub fn did(&self) -> &str {
        self.keypair.did_str()
    }

    pub fn expected_host_did(&self) -> &str {
        &self.expected_host_did
    }

    pub fn pending_count(&self) -> usize {
        self.pending_intents.len()
    }

    /// Verifies a host-signed (or SFU-delegated) `MSG_CRDT_DIFF` payload and imports it into
    /// `authoritative` and `preview`.
    /// When no optimistic gesture or pending intent is in flight, `preview` is rebased cleanly
    /// onto `authoritative` so local preview Lamport clocks never outrank host-committed LWW values.
    pub fn apply_verified_diff(
        &mut self,
        diff_payload: &[u8],
        now_ms: u64,
    ) -> Result<(), UndoError> {
        let envelope = DiffVerifier::verify_and_import(
            &self.authoritative.doc,
            diff_payload,
            &self.expected_host_did,
            now_ms,
        )?;
        if self.pending_intents.is_empty() && self.active_gesture.is_none() {
            self.rollback_preview_to_authoritative()?;
        } else {
            // Import into preview as remote update (automatically excluded from local UndoManager).
            self.preview
                .doc
                .import(&envelope.payload)
                .map_err(|e| UndoError::Loro(e.to_string()))?;
        }
        Ok(())
    }

    /// Begins a grouped builder gesture (multi-tick object drag or multi-voxel brush stroke).
    pub fn begin_gesture(&mut self) -> Result<(), UndoError> {
        if self.active_gesture.is_some() {
            return Err(UndoError::GestureAlreadyActive);
        }
        self.undo_ctrl.begin_gesture()?;
        self.active_gesture = Some(ActiveGestureRecorder::default());
        Ok(())
    }

    /// Optimistically moves an object in `preview` as one tick of the active gesture.
    pub fn preview_move_object(
        &mut self,
        node: SceneNodeId,
        pos: [f32; 3],
    ) -> Result<(), UndoError> {
        let rec = self
            .active_gesture
            .as_mut()
            .ok_or(UndoError::NoActiveGesture)?;
        let initial_pos = self
            .preview
            .get_object(TreeID::from(node))
            .map(|o| o.pos)
            .unwrap_or([0.0, 0.0, 0.0]);
        rec.moves
            .entry(node)
            .and_modify(|entry| entry.1 = pos)
            .or_insert((initial_pos, pos));
        self.preview
            .set_position_with_origin(TreeID::from(node), pos, None)?;
        Ok(())
    }

    /// Optimistically reparents an object in `preview` within the active gesture.
    pub fn preview_reparent_object(
        &mut self,
        node: SceneNodeId,
        new_parent: Option<SceneNodeId>,
    ) -> Result<(), UndoError> {
        let rec = self
            .active_gesture
            .as_mut()
            .ok_or(UndoError::NoActiveGesture)?;
        let initial_parent = self
            .preview
            .get_object(TreeID::from(node))
            .and_then(|o| o.parent);
        rec.reparents
            .entry(node)
            .and_modify(|entry| entry.1 = new_parent)
            .or_insert((initial_parent, new_parent));
        self.preview.reparent_object_with_origin(
            TreeID::from(node),
            new_parent.map(TreeID::from),
            None,
        )?;
        Ok(())
    }

    /// Optimistically sculpts a voxel in `preview` as part of a multi-voxel brush stroke.
    pub fn preview_set_voxel(
        &mut self,
        chunk: [i32; 3],
        local: [u8; 3],
        material: u16,
        density: u16,
    ) -> Result<(), UndoError> {
        let rec = self
            .active_gesture
            .as_mut()
            .ok_or(UndoError::NoActiveGesture)?;
        let initial = self.preview.get_voxel(chunk, local).unwrap_or((0, 0));
        rec.voxels
            .entry((chunk, local))
            .and_modify(|entry| entry.1 = (material, density))
            .or_insert((initial, (material, density)));
        self.preview
            .set_voxel_with_origin(chunk, local, material, density, None)?;
        Ok(())
    }

    /// Optimistically spawns an object in `preview` within the active gesture.
    #[allow(clippy::too_many_arguments)]
    pub fn preview_spawn_object(
        &mut self,
        parent: Option<SceneNodeId>,
        asset_hash: &str,
        pos: [f32; 3],
        rot: [f32; 4],
        scale: [f32; 3],
        group_id: Option<&str>,
        permissions: PermissionFlags,
    ) -> Result<SceneNodeId, UndoError> {
        let rec = self
            .active_gesture
            .as_mut()
            .ok_or(UndoError::NoActiveGesture)?;
        let local_id = self.preview.spawn_object_with_meta(
            SpawnObjectParams {
                parent: parent.map(TreeID::from),
                asset_hash,
                pos,
                rot,
                scale,
                creator_did: self.keypair.did_str(),
                owner_did: self.keypair.did_str(),
                group_id,
                permissions,
            },
            None,
        )?;
        rec.extra_forward.push(BuildIntent::SpawnObject {
            parent,
            asset_hash: asset_hash.to_string(),
            pos,
            rot,
            scale,
            group_id: group_id.map(str::to_string),
            permissions: permissions.bits(),
        });
        Ok(SceneNodeId::from(local_id))
    }

    /// Ends the active gesture, closes the `UndoManager` transaction group, and produces
    /// a single signed `SignedIntentEnvelope` for the host.
    pub fn end_gesture(&mut self, now_ms: u64) -> Result<Option<SignedIntentEnvelope>, UndoError> {
        self.undo_ctrl.end_gesture()?;
        let rec = self
            .active_gesture
            .take()
            .ok_or(UndoError::NoActiveGesture)?;

        let mut forward_ops = Vec::new();
        let mut inverse_ops = Vec::new();

        for (&node, &(initial_pos, final_pos)) in &rec.moves {
            forward_ops.push(BuildIntent::MoveObject {
                node,
                pos: final_pos,
            });
            inverse_ops.push(BuildIntent::MoveObject {
                node,
                pos: initial_pos,
            });
        }
        for (&node, &(initial_parent, final_parent)) in &rec.reparents {
            forward_ops.push(BuildIntent::ReparentObject {
                node,
                new_parent: final_parent,
            });
            inverse_ops.push(BuildIntent::ReparentObject {
                node,
                new_parent: initial_parent,
            });
        }
        if !rec.voxels.is_empty() {
            let fwd_edits: Vec<VoxelEdit> = rec
                .voxels
                .iter()
                .map(|(&(chunk, local), &(_, (material, density)))| VoxelEdit {
                    chunk,
                    local,
                    material,
                    density,
                })
                .collect();
            let inv_edits: Vec<VoxelEdit> = rec
                .voxels
                .iter()
                .map(|(&(chunk, local), &((material, density), _))| VoxelEdit {
                    chunk,
                    local,
                    material,
                    density,
                })
                .collect();
            forward_ops.push(BuildIntent::SetVoxelsBatch { edits: fwd_edits });
            inverse_ops.push(BuildIntent::SetVoxelsBatch { edits: inv_edits });
        }
        forward_ops.extend(rec.extra_forward);
        inverse_ops.extend(rec.extra_inverse);

        if forward_ops.is_empty() {
            return Ok(None);
        }

        let forward_intent = collapse_ops(forward_ops);
        let inverse_intent = collapse_ops(inverse_ops);

        let intent_id = self.next_intent_id;
        self.next_intent_id += 1;
        let signed = SignedIntentEnvelope::sign(
            &self.keypair,
            intent_id,
            &self.expected_host_did,
            now_ms,
            forward_intent.clone(),
        )?;

        self.pending_intents.push(PendingIntent {
            intent_id,
            sent_at_ms: now_ms,
            gesture: RecordedGesture {
                forward_intent,
                inverse_intent,
            },
        });
        self.redo_stack.clear();

        Ok(Some(signed))
    }

    /// Processes a host `IntentResult`: confirms accepted gestures into the undo stack,
    /// or rolls back the optimistic local preview cleanly if rejected.
    pub fn handle_intent_result(&mut self, result: &IntentResult) -> Result<(), UndoError> {
        match result {
            IntentResult::Accepted {
                intent_id,
                created_node,
                ..
            } => {
                if let Some(pos) = self
                    .pending_intents
                    .iter()
                    .position(|p| p.intent_id == *intent_id)
                {
                    let mut pending = self.pending_intents.remove(pos);
                    // If the host spawned a node, bind the authoritative node ID for undo deletion.
                    if let Some(node) = created_node {
                        if matches!(
                            pending.gesture.forward_intent,
                            BuildIntent::SpawnObject { .. }
                        ) {
                            pending.gesture.inverse_intent =
                                BuildIntent::DeleteObject { node: *node };
                        }
                    }
                    self.undo_stack.push(pending.gesture);
                }
                Ok(())
            }
            IntentResult::Rejected { intent_id, reason } => {
                self.pending_intents.retain(|p| p.intent_id != *intent_id);
                self.last_rejection = Some((*intent_id, reason.clone()));
                self.rollback_preview_to_authoritative()
            }
        }
    }

    /// Expires any pending optimistic intents older than `timeout_ms` and rolls back
    /// the local preview to the authoritative host state.
    pub fn expire_pending_intents(
        &mut self,
        now_ms: u64,
        timeout_ms: u64,
    ) -> Result<Vec<u64>, UndoError> {
        let mut timed_out = Vec::new();
        self.pending_intents.retain(|p| {
            if now_ms.saturating_sub(p.sent_at_ms) >= timeout_ms {
                timed_out.push(p.intent_id);
                false
            } else {
                true
            }
        });
        if !timed_out.is_empty() {
            self.rollback_preview_to_authoritative()?;
        }
        Ok(timed_out)
    }

    /// Rebuilds `preview` cleanly from `authoritative` so rejected or timed-out optimistic
    /// edits leave zero residue.
    pub fn rollback_preview_to_authoritative(&mut self) -> Result<(), UndoError> {
        let snap = self
            .authoritative
            .doc
            .export(ExportMode::Snapshot)
            .map_err(|e| UndoError::Loro(e.to_string()))?;
        let fresh_preview = WorldCrdt::empty();
        fresh_preview
            .doc
            .import(&snap)
            .map_err(|e| UndoError::Loro(e.to_string()))?;
        let fresh_undo = BuildUndoController::new(&fresh_preview);
        self.preview = fresh_preview;
        self.undo_ctrl = fresh_undo;
        self.active_gesture = None;
        Ok(())
    }

    /// Undoes the last committed gesture in one `UndoManager` action and returns a
    /// signed inverse `SignedIntentEnvelope` for the host.
    pub fn undo(&mut self, now_ms: u64) -> Result<Option<SignedIntentEnvelope>, UndoError> {
        let Some(gesture) = self.undo_stack.pop() else {
            return Ok(None);
        };
        if self.undo_ctrl.can_undo() {
            let _ = self.undo_ctrl.undo()?;
        }
        let intent_id = self.next_intent_id;
        self.next_intent_id += 1;
        let signed = SignedIntentEnvelope::sign(
            &self.keypair,
            intent_id,
            &self.expected_host_did,
            now_ms,
            gesture.inverse_intent.clone(),
        )?;
        self.redo_stack.push(gesture);
        Ok(Some(signed))
    }

    /// Redoes the last undone gesture in one `UndoManager` action and returns a
    /// signed forward `SignedIntentEnvelope` for the host.
    pub fn redo(&mut self, now_ms: u64) -> Result<Option<SignedIntentEnvelope>, UndoError> {
        let Some(gesture) = self.redo_stack.pop() else {
            return Ok(None);
        };
        if self.undo_ctrl.can_redo() {
            let _ = self.undo_ctrl.redo()?;
        }
        let intent_id = self.next_intent_id;
        self.next_intent_id += 1;
        let signed = SignedIntentEnvelope::sign(
            &self.keypair,
            intent_id,
            &self.expected_host_did,
            now_ms,
            gesture.forward_intent.clone(),
        )?;
        self.undo_stack.push(gesture);
        Ok(Some(signed))
    }
}

fn collapse_ops(mut ops: Vec<BuildIntent>) -> BuildIntent {
    if ops.len() == 1 {
        ops.pop().unwrap()
    } else {
        BuildIntent::Batch(ops)
    }
}

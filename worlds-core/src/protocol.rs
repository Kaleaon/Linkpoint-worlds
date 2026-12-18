//! Framed wire protocol over `iroh` reliable streams and datagrams.
//!
//! Defines wire channels for persistent Loro CRDT diffs (`MSG_CRDT_DIFF`),
//! ephemeral avatar datagrams (`MSG_AVATAR_POS`), remote WASM script RPC
//! (`MSG_SCRIPT_RPC`), host-gated signed build intents (`MSG_BUILD_INTENT`,
//! `MSG_INTENT_RESULT`), bulk object return notices (`MSG_RETURN_NOTICE`),
//! and sync requests (`MSG_SYNC_REQ`).

use bytes::Bytes;
use loro::TreeID;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::identity::{verify_domain, IdentityError, IdentityKeypair};
use crate::permissions::PermissionFlags;

/// Wire message tags shared across 1-to-1 P2P sessions, multi-peer gossip swarms,
/// and framed `iroh` script RPC streams.
pub const MSG_CRDT_DIFF: u8 = 0x01;
pub const MSG_AVATAR_POS: u8 = 0x02;
pub const MSG_SCRIPT_RPC: u8 = 0x03;
pub const MSG_BUILD_INTENT: u8 = 0x04;
pub const MSG_INTENT_RESULT: u8 = 0x05;
pub const MSG_RETURN_NOTICE: u8 = 0x06;
pub const MSG_SYNC_REQ: u8 = 0x07;

/// Domain separation prefixes for Ed25519 signatures.
pub const DOMAIN_INTENT: &[u8] = b"lpw-intent-v1:";
pub const DOMAIN_DIFF: &[u8] = b"lpw-diff-v1:";
pub const DOMAIN_DELEGATION: &[u8] = b"lpw-delegation-v1:";
pub const DOMAIN_RETURN_NOTICE: &[u8] = b"lpw-return-v1:";

/// Maximum allowed incoming CRDT diff payload size (4 MiB) to prevent memory-balloon DoS.
pub const MAX_DIFF_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;

/// Hard frame payload cap (1 MiB) for `WireFrame` to prevent memory exhaustion from hostile peers.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("binary serialization error: {0}")]
    BinarySerialization(#[from] bincode::Error),
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("identity/signature error: {0}")]
    Identity(#[from] IdentityError),
    #[error("payload exceeds safety limit ({size} > {limit} bytes)")]
    PayloadTooLarge { size: usize, limit: usize },
    #[error("frame too short: expected at least 5 header bytes, got {0}")]
    FrameTooShort(usize),
    #[error("frame payload length {actual} exceeds maximum {max} bytes")]
    FrameTooLarge { actual: usize, max: usize },
    #[error("frame truncated: header declared {declared} bytes, got {actual}")]
    FrameTruncated { declared: usize, actual: usize },
    #[error("unknown message type tag: 0x{0:02x}")]
    UnknownMessageType(u8),
    #[error("transport error: {0}")]
    Transport(String),
}

pub use crate::avatar::AvatarPacket;

/// Ephemeral 64-byte avatar frame for gossip swarms:
/// `[32B origin public key][12B pos][16B rot][4B tick]`.
/// Kept strictly outside `WorldCrdt` and outside intent signing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarFrame {
    pub origin: [u8; 32],
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub tick: u32,
}

impl AvatarFrame {
    pub const PAYLOAD_LEN: usize = 64;

    pub fn encode(&self) -> Bytes {
        let pkt = AvatarPacket {
            pos: self.pos,
            rot: self.rot,
            tick: self.tick,
        };
        let mut buf = Vec::with_capacity(1 + Self::PAYLOAD_LEN);
        buf.push(MSG_AVATAR_POS);
        buf.extend_from_slice(&self.origin);
        buf.extend_from_slice(&pkt.to_bytes());
        Bytes::from(buf)
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.len() != Self::PAYLOAD_LEN {
            return None;
        }
        let origin: [u8; 32] = payload[0..32].try_into().ok()?;
        let pkt = AvatarPacket::from_bytes(&payload[32..64])?;
        Some(Self {
            origin,
            pos: pkt.pos,
            rot: pkt.rot,
            tick: pkt.tick,
        })
    }
}

/// Serializable representation of a `loro::TreeID`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SceneNodeId {
    pub peer: u64,
    pub counter: i32,
}

impl From<TreeID> for SceneNodeId {
    fn from(id: TreeID) -> Self {
        Self {
            peer: id.peer,
            counter: id.counter,
        }
    }
}

impl From<SceneNodeId> for TreeID {
    fn from(id: SceneNodeId) -> Self {
        TreeID::new(id.peer, id.counter)
    }
}

/// A single voxel modification inside a 16x16x16 chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoxelEdit {
    pub chunk: [i32; 3],
    pub local: [u8; 3],
    pub material: u16,
    pub density: u16,
}

/// Build mutation proposed by a non-host peer to the world host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BuildIntent {
    SpawnObject {
        parent: Option<SceneNodeId>,
        asset_hash: String,
        pos: [f32; 3],
        rot: [f32; 4],
        scale: [f32; 3],
        group_id: Option<String>,
        permissions: u32,
    },
    MoveObject {
        node: SceneNodeId,
        pos: [f32; 3],
    },
    RotateObject {
        node: SceneNodeId,
        rot: [f32; 4],
    },
    ScaleObject {
        node: SceneNodeId,
        scale: [f32; 3],
    },
    TransformObject {
        node: SceneNodeId,
        pos: Option<[f32; 3]>,
        rot: Option<[f32; 4]>,
        scale: Option<[f32; 3]>,
    },
    ReparentObject {
        node: SceneNodeId,
        new_parent: Option<SceneNodeId>,
    },
    DeleteObject {
        node: SceneNodeId,
    },
    UpdateObjectPermissions {
        node: SceneNodeId,
        owner_did: Option<String>,
        group_id: Option<Option<String>>,
        permissions: Option<u32>,
    },
    SetVoxel(VoxelEdit),
    SetVoxelsBatch {
        edits: Vec<VoxelEdit>,
    },
    /// Atomic batch of intents (used for grouped undo/redo inverse intents).
    Batch(Vec<BuildIntent>),
}

#[derive(Serialize)]
struct IntentSignable<'a> {
    intent_id: u64,
    sender_did: &'a str,
    host_did: &'a str,
    timestamp_ms: u64,
    intent: &'a BuildIntent,
}

/// DID-signed build intent envelope sent by non-host peers to the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignedIntentEnvelope {
    pub intent_id: u64,
    pub sender_did: String,
    pub host_did: String,
    pub timestamp_ms: u64,
    pub intent: BuildIntent,
    pub signature: Vec<u8>,
}

impl SignedIntentEnvelope {
    pub fn sign(
        keypair: &IdentityKeypair,
        intent_id: u64,
        host_did: impl Into<String>,
        timestamp_ms: u64,
        intent: BuildIntent,
    ) -> Result<Self, ProtocolError> {
        let host_did = host_did.into();
        let sender_did = keypair.did().to_string();
        let signable = IntentSignable {
            intent_id,
            sender_did: &sender_did,
            host_did: &host_did,
            timestamp_ms,
            intent: &intent,
        };
        let bytes = bincode::serialize(&signable)?;
        let signature = keypair.sign_domain(DOMAIN_INTENT, &bytes);
        Ok(Self {
            intent_id,
            sender_did,
            host_did,
            timestamp_ms,
            intent,
            signature,
        })
    }

    pub fn verify_signature(&self) -> Result<(), ProtocolError> {
        let signable = IntentSignable {
            intent_id: self.intent_id,
            sender_did: &self.sender_did,
            host_did: &self.host_did,
            timestamp_ms: self.timestamp_ms,
            intent: &self.intent,
        };
        let bytes = bincode::serialize(&signable)?;
        verify_domain(&self.sender_did, DOMAIN_INTENT, &bytes, &self.signature)?;
        Ok(())
    }

    pub fn to_framed_bytes(&self) -> Result<Vec<u8>, ProtocolError> {
        let body = bincode::serialize(self)?;
        let mut out = Vec::with_capacity(1 + body.len());
        out.push(MSG_BUILD_INTENT);
        out.extend_from_slice(&body);
        Ok(out)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, ProtocolError> {
        Ok(bincode::deserialize(payload)?)
    }
}

/// Detailed reason why the host rejected a build intent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum RejectionReason {
    #[error("invalid intent signature: {0}")]
    InvalidSignature(String),
    #[error("intent targets wrong world host (expected {expected}, got {actual})")]
    WrongHost { expected: String, actual: String },
    #[error("duplicate or replayed intent_id {0}")]
    ReplayDetected(u64),
    #[error("peer {0} is banned from this world")]
    PeerBanned(String),
    #[error("permission denied to spawn objects")]
    SpawnDenied,
    #[error("object {0:?} does not exist or was deleted")]
    ObjectNotFound(SceneNodeId),
    #[error("object {0:?} is locked and cannot be modified")]
    ObjectLocked(SceneNodeId),
    #[error("permission denied to modify object {0:?}")]
    ModifyDenied(SceneNodeId),
    #[error("permission denied to change permissions/ownership on object {0:?}")]
    PermissionChangeDenied(SceneNodeId),
    #[error("terrain edit denied: {0}")]
    TerrainRestricted(String),
    #[error("invalid parent node {0:?}")]
    InvalidParent(SceneNodeId),
    #[error("internal CRDT error: {0}")]
    CrdtError(String),
}

/// Host response to a peer's `SignedIntentEnvelope`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IntentResult {
    Accepted {
        intent_id: u64,
        diff_seq: u64,
        /// Populated when the intent spawned a new `scene` node so the client knows its authoritative `SceneNodeId`.
        created_node: Option<SceneNodeId>,
    },
    Rejected {
        intent_id: u64,
        reason: RejectionReason,
    },
}

impl IntentResult {
    pub fn intent_id(&self) -> u64 {
        match self {
            IntentResult::Accepted { intent_id, .. } | IntentResult::Rejected { intent_id, .. } => {
                *intent_id
            }
        }
    }

    pub fn to_framed_bytes(&self) -> Result<Vec<u8>, ProtocolError> {
        let body = bincode::serialize(self)?;
        let mut out = Vec::with_capacity(1 + body.len());
        out.push(MSG_INTENT_RESULT);
        out.extend_from_slice(&body);
        Ok(out)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, ProtocolError> {
        Ok(bincode::deserialize(payload)?)
    }
}

/// Scope granted by a host to an SFU or community server node during session escalation (>30 visitors).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DelegationScope {
    /// Delegate may sign and broadcast `MSG_CRDT_DIFF` envelopes on behalf of the host.
    DiffSigning,
    /// Delegate may validate intents and sign `MSG_CRDT_DIFF` envelopes on behalf of the host.
    FullHostAuthority,
}

#[derive(Serialize)]
struct DelegationSignable<'a> {
    token_id: u64,
    host_did: &'a str,
    delegate_did: &'a str,
    issued_at_ms: u64,
    expires_at_ms: u64,
    scope: DelegationScope,
}

/// Host-signed delegation token authorizing an SFU or community server node
/// to sign CRDT diffs when a session escalates past 30 visitors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegationToken {
    pub token_id: u64,
    pub host_did: String,
    pub delegate_did: String,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
    pub scope: DelegationScope,
    pub host_signature: Vec<u8>,
}

impl DelegationToken {
    pub fn sign(
        host_keypair: &IdentityKeypair,
        token_id: u64,
        delegate_did: impl Into<String>,
        issued_at_ms: u64,
        expires_at_ms: u64,
        scope: DelegationScope,
    ) -> Result<Self, ProtocolError> {
        let host_did = host_keypair.did().to_string();
        let delegate_did = delegate_did.into();
        let signable = DelegationSignable {
            token_id,
            host_did: &host_did,
            delegate_did: &delegate_did,
            issued_at_ms,
            expires_at_ms,
            scope,
        };
        let bytes = bincode::serialize(&signable)?;
        let host_signature = host_keypair.sign_domain(DOMAIN_DELEGATION, &bytes);
        Ok(Self {
            token_id,
            host_did,
            delegate_did,
            issued_at_ms,
            expires_at_ms,
            scope,
            host_signature,
        })
    }

    pub fn verify(&self, expected_host_did: &str, now_ms: u64) -> Result<(), ProtocolError> {
        if self.host_did != expected_host_did {
            return Err(ProtocolError::Identity(IdentityError::VerificationFailed));
        }
        if now_ms < self.issued_at_ms || now_ms > self.expires_at_ms {
            return Err(ProtocolError::Identity(IdentityError::VerificationFailed));
        }
        let signable = DelegationSignable {
            token_id: self.token_id,
            host_did: &self.host_did,
            delegate_did: &self.delegate_did,
            issued_at_ms: self.issued_at_ms,
            expires_at_ms: self.expires_at_ms,
            scope: self.scope,
        };
        let bytes = bincode::serialize(&signable)?;
        verify_domain(
            &self.host_did,
            DOMAIN_DELEGATION,
            &bytes,
            &self.host_signature,
        )?;
        Ok(())
    }
}

#[derive(Serialize)]
struct DiffSignable<'a> {
    seq: u64,
    host_did: &'a str,
    signer_did: &'a str,
    is_snapshot: bool,
    payload: &'a [u8],
}

/// Host-signed (or SFU-delegated) CRDT diff envelope carried inside `MSG_CRDT_DIFF`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedDiffEnvelope {
    pub seq: u64,
    pub host_did: String,
    pub signer_did: String,
    pub delegation: Option<DelegationToken>,
    pub is_snapshot: bool,
    pub payload: Vec<u8>,
    pub signature: Vec<u8>,
}

impl SignedDiffEnvelope {
    pub fn sign_as_host(
        host_keypair: &IdentityKeypair,
        seq: u64,
        is_snapshot: bool,
        payload: Vec<u8>,
    ) -> Result<Self, ProtocolError> {
        let host_did = host_keypair.did().to_string();
        let signer_did = host_did.clone();
        let signable = DiffSignable {
            seq,
            host_did: &host_did,
            signer_did: &signer_did,
            is_snapshot,
            payload: &payload,
        };
        let bytes = bincode::serialize(&signable)?;
        let signature = host_keypair.sign_domain(DOMAIN_DIFF, &bytes);
        Ok(Self {
            seq,
            host_did,
            signer_did,
            delegation: None,
            is_snapshot,
            payload,
            signature,
        })
    }

    pub fn sign_as_delegate(
        delegate_keypair: &IdentityKeypair,
        delegation: DelegationToken,
        seq: u64,
        is_snapshot: bool,
        payload: Vec<u8>,
    ) -> Result<Self, ProtocolError> {
        let host_did = delegation.host_did.clone();
        let signer_did = delegate_keypair.did().to_string();
        let signable = DiffSignable {
            seq,
            host_did: &host_did,
            signer_did: &signer_did,
            is_snapshot,
            payload: &payload,
        };
        let bytes = bincode::serialize(&signable)?;
        let signature = delegate_keypair.sign_domain(DOMAIN_DIFF, &bytes);
        Ok(Self {
            seq,
            host_did,
            signer_did,
            delegation: Some(delegation),
            is_snapshot,
            payload,
            signature,
        })
    }

    pub fn verify_signature(
        &self,
        expected_host_did: &str,
        now_ms: u64,
    ) -> Result<(), ProtocolError> {
        if self.payload.len() > MAX_DIFF_PAYLOAD_BYTES {
            return Err(ProtocolError::PayloadTooLarge {
                size: self.payload.len(),
                limit: MAX_DIFF_PAYLOAD_BYTES,
            });
        }
        if self.host_did != expected_host_did {
            return Err(ProtocolError::Identity(IdentityError::VerificationFailed));
        }

        if self.signer_did != expected_host_did {
            let token = self
                .delegation
                .as_ref()
                .ok_or(ProtocolError::Identity(IdentityError::VerificationFailed))?;
            if token.delegate_did != self.signer_did {
                return Err(ProtocolError::Identity(IdentityError::VerificationFailed));
            }
            token.verify(expected_host_did, now_ms)?;
        }

        let signable = DiffSignable {
            seq: self.seq,
            host_did: &self.host_did,
            signer_did: &self.signer_did,
            is_snapshot: self.is_snapshot,
            payload: &self.payload,
        };
        let bytes = bincode::serialize(&signable)?;
        verify_domain(&self.signer_did, DOMAIN_DIFF, &bytes, &self.signature)?;
        Ok(())
    }

    pub fn to_framed_bytes(&self) -> Result<Vec<u8>, ProtocolError> {
        let body = bincode::serialize(self)?;
        let mut out = Vec::with_capacity(1 + body.len());
        out.push(MSG_CRDT_DIFF);
        out.extend_from_slice(&body);
        Ok(out)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, ProtocolError> {
        Ok(bincode::deserialize(payload)?)
    }
}

/// Metadata preserved in an `ObjectReturnNotice` so the visitor retains asset provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReturnedObjectRecord {
    pub node: SceneNodeId,
    pub asset_hash: String,
    pub creator_did: String,
    pub owner_did: String,
    pub group_id: Option<String>,
    pub permissions: PermissionFlags,
    pub last_pos: [f32; 3],
}

#[derive(Serialize)]
struct ReturnNoticeSignable<'a> {
    notice_id: u64,
    host_did: &'a str,
    target_owner_did: &'a str,
    timestamp_ms: u64,
    reason: &'a str,
    returned_objects: &'a [ReturnedObjectRecord],
}

/// Host-signed notice emitted when the host bulk-returns all objects owned by a visitor DID.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjectReturnNotice {
    pub notice_id: u64,
    pub host_did: String,
    pub target_owner_did: String,
    pub timestamp_ms: u64,
    pub reason: String,
    pub returned_objects: Vec<ReturnedObjectRecord>,
    pub host_signature: Vec<u8>,
}

impl ObjectReturnNotice {
    pub fn sign(
        host_keypair: &IdentityKeypair,
        notice_id: u64,
        target_owner_did: impl Into<String>,
        timestamp_ms: u64,
        reason: impl Into<String>,
        returned_objects: Vec<ReturnedObjectRecord>,
    ) -> Result<Self, ProtocolError> {
        let host_did = host_keypair.did().to_string();
        let target_owner_did = target_owner_did.into();
        let reason = reason.into();
        let signable = ReturnNoticeSignable {
            notice_id,
            host_did: &host_did,
            target_owner_did: &target_owner_did,
            timestamp_ms,
            reason: &reason,
            returned_objects: &returned_objects,
        };
        let bytes = bincode::serialize(&signable)?;
        let host_signature = host_keypair.sign_domain(DOMAIN_RETURN_NOTICE, &bytes);
        Ok(Self {
            notice_id,
            host_did,
            target_owner_did,
            timestamp_ms,
            reason,
            returned_objects,
            host_signature,
        })
    }

    pub fn verify(&self, expected_host_did: &str) -> Result<(), ProtocolError> {
        if self.host_did != expected_host_did {
            return Err(ProtocolError::Identity(IdentityError::VerificationFailed));
        }
        let signable = ReturnNoticeSignable {
            notice_id: self.notice_id,
            host_did: &self.host_did,
            target_owner_did: &self.target_owner_did,
            timestamp_ms: self.timestamp_ms,
            reason: &self.reason,
            returned_objects: &self.returned_objects,
        };
        let bytes = bincode::serialize(&signable)?;
        verify_domain(
            &self.host_did,
            DOMAIN_RETURN_NOTICE,
            &bytes,
            &self.host_signature,
        )?;
        Ok(())
    }

    pub fn to_framed_bytes(&self) -> Result<Vec<u8>, ProtocolError> {
        let body = bincode::serialize(self)?;
        let mut out = Vec::with_capacity(1 + body.len());
        out.push(MSG_RETURN_NOTICE);
        out.extend_from_slice(&body);
        Ok(out)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, ProtocolError> {
        Ok(bincode::deserialize(payload)?)
    }
}

/// Top-level framed wire message multiplexed over an `iroh` connection.
#[derive(Debug, Clone, PartialEq)]
pub enum WireFrame {
    /// Persistent LoroDoc CRDT diff payload (`MSG_CRDT_DIFF`).
    CrdtDiff(Vec<u8>),
    /// Ephemeral avatar position/orientation/velocity datagram (`MSG_AVATAR_POS`).
    AvatarPos(Vec<u8>),
    /// Framed script RPC message (`MSG_SCRIPT_RPC`).
    ScriptRpc(ScriptRpcMessage),
}

impl WireFrame {
    /// Returns the 1-byte protocol tag for this frame.
    pub fn msg_type(&self) -> u8 {
        match self {
            WireFrame::CrdtDiff(_) => MSG_CRDT_DIFF,
            WireFrame::AvatarPos(_) => MSG_AVATAR_POS,
            WireFrame::ScriptRpc(_) => MSG_SCRIPT_RPC,
        }
    }

    /// Encodes this frame as `[msg_type: u8][payload_len: u32 LE][payload]`.
    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        let payload = match self {
            WireFrame::CrdtDiff(bytes) | WireFrame::AvatarPos(bytes) => bytes.clone(),
            WireFrame::ScriptRpc(msg) => serde_json::to_vec(msg)?,
        };
        if payload.len() > MAX_FRAME_BYTES {
            return Err(ProtocolError::FrameTooLarge {
                actual: payload.len(),
                max: MAX_FRAME_BYTES,
            });
        }
        let mut out = Vec::with_capacity(5 + payload.len());
        out.push(self.msg_type());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// Decodes a length-prefixed wire frame from raw bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() < 5 {
            return Err(ProtocolError::FrameTooShort(bytes.len()));
        }
        let msg_type = bytes[0];
        let declared_len = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as usize;
        if declared_len > MAX_FRAME_BYTES {
            return Err(ProtocolError::FrameTooLarge {
                actual: declared_len,
                max: MAX_FRAME_BYTES,
            });
        }
        let payload = &bytes[5..];
        if payload.len() != declared_len {
            return Err(ProtocolError::FrameTruncated {
                declared: declared_len,
                actual: payload.len(),
            });
        }
        match msg_type {
            MSG_CRDT_DIFF => Ok(WireFrame::CrdtDiff(payload.to_vec())),
            MSG_AVATAR_POS => Ok(WireFrame::AvatarPos(payload.to_vec())),
            MSG_SCRIPT_RPC => {
                let rpc: ScriptRpcMessage = serde_json::from_slice(payload)?;
                Ok(WireFrame::ScriptRpc(rpc))
            }
            other => Err(ProtocolError::UnknownMessageType(other)),
        }
    }
}

/// Framed RPC messages exchanged over the `MSG_SCRIPT_RPC` channel.
///
/// Proprietary remote WASM bytecode never crosses this channel; only action
/// inputs, outputs, safe state patches, heartbeats, and reconciliation messages
/// are transmitted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScriptRpcMessage {
    InvokeRequest {
        request_id: u64,
        item_id: String,
        action: String,
        payload: Vec<u8>,
        client_tick: u64,
        state_version: u64,
    },
    InvokeResponse {
        request_id: u64,
        item_id: String,
        output: Vec<u8>,
        state_patch: Vec<u8>,
        server_tick: u64,
        state_version: u64,
    },
    AsyncBatchRequest {
        batch_id: u64,
        item_id: u64,
        sent_at_ms: u64,
        envelopes: Vec<crate::abi::AsyncWasmRpcEnvelope>,
    },
    AsyncBatchResponse {
        batch_id: u64,
        item_id: u64,
        responses: Vec<crate::abi::AsyncWasmResponse>,
    },
    HeartbeatPing {
        probe_id: u64,
        item_id: String,
        sent_at_ms: u64,
    },
    HeartbeatPong {
        probe_id: u64,
        item_id: String,
        sent_at_ms: u64,
        server_time_ms: u64,
    },
    ReconcileRequest {
        request_id: u64,
        item_id: String,
        local_state: Vec<u8>,
        state_version: u64,
        checkpoint_hash: [u8; 32],
    },
    ReconcileResponse {
        request_id: u64,
        item_id: String,
        accepted: bool,
        reconciled_state: Vec<u8>,
        new_state_version: u64,
        reason: Option<String>,
    },
    CreatorRetiredNotice {
        item_id: String,
        reason: String,
    },
}

/// Abstract framed RPC transport representing an `iroh` bidirectional stream
/// to a creator or host script node.
#[allow(async_fn_in_trait)]
pub trait ScriptRpcTransport: Send + Sync {
    /// Sends an encoded `MSG_SCRIPT_RPC` wire frame to `endpoint_id` and awaits
    /// the framed response.
    async fn exchange_frame(
        &self,
        endpoint_id: &str,
        frame_bytes: Vec<u8>,
    ) -> Result<Vec<u8>, ProtocolError>;
}

/// Async transport trait for [`crate::InteractiveItemRuntime`] backed by framed
/// `MSG_SCRIPT_RPC` streams (e.g. `iroh` bidirectional QUIC streams or
/// [`crate::WorldSession`] channels).
///
/// The 30–60 Hz local prediction loop calls non-blocking [`Self::submit_batch`]
/// and [`Self::drain_responses`], while async tasks drive
/// [`Self::exchange_script_rpc`] over `MSG_SCRIPT_RPC`.
#[allow(async_fn_in_trait)]
pub trait CreatorRpcTransport: Send + Sync {
    /// Enqueues an outbound `RpcBatch` for asynchronous delivery to `endpoint_id`
    /// without blocking the 30–60 Hz local prediction loop.
    fn submit_batch(
        &mut self,
        endpoint_id: &str,
        batch: crate::remote_wasm::RpcBatch,
    ) -> Result<(), ProtocolError>;

    /// Non-blocking drain of arrived `AsyncWasmResponse` values ready by `now_ms`.
    fn drain_responses(&mut self, now_ms: u64) -> Vec<crate::abi::AsyncWasmResponse>;

    /// Sends an encoded `MSG_SCRIPT_RPC` wire frame to `endpoint_id` and awaits
    /// the framed `MSG_SCRIPT_RPC` response.
    async fn exchange_script_rpc(
        &self,
        endpoint_id: &str,
        frame_bytes: Vec<u8>,
    ) -> Result<Vec<u8>, ProtocolError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_frame_round_trip_and_rejects_non_finite_floats() {
        let frame = AvatarFrame {
            origin: [0xAB; 32],
            pos: [1.5, -2.25, 42.0],
            rot: [0.0, 0.70710677, 0.0, 0.70710677],
            tick: 123,
        };
        let encoded = frame.encode();
        assert_eq!(encoded.len(), 1 + AvatarFrame::PAYLOAD_LEN);
        assert_eq!(encoded[0], MSG_AVATAR_POS);
        assert_eq!(AvatarFrame::decode(&encoded[1..]), Some(frame));
        assert!(AvatarFrame::decode(&encoded[1..64]).is_none());
        assert!(AvatarFrame::decode(&[0u8; 65]).is_none());

        for non_finite in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for i in 0..3 {
                let mut bad = frame;
                bad.pos[i] = non_finite;
                assert!(AvatarFrame::decode(&bad.encode()[1..]).is_none());
            }
            for i in 0..4 {
                let mut bad = frame;
                bad.rot[i] = non_finite;
                assert!(AvatarFrame::decode(&bad.encode()[1..]).is_none());
            }
        }
    }

    #[test]
    fn reexported_avatar_packet_rejects_non_finite_floats() {
        assert_eq!(AvatarPacket::WIRE_LEN, 32);
        assert_eq!(AvatarPacket::SIZE, 32);

        for non_finite in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let pkt = AvatarPacket {
                pos: [non_finite, 0.0, 0.0],
                rot: [0.0, 0.0, 0.0, 1.0],
                tick: 1,
            };
            assert!(AvatarPacket::from_bytes(&pkt.to_bytes()).is_none());
        }
    }
}

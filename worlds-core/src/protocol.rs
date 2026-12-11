//! Framed wire protocol over `iroh` reliable streams and datagrams.
//!
//! Defines `MSG_SCRIPT_RPC` alongside `MSG_CRDT_DIFF` and `MSG_AVATAR_POS`
//! so interactive script RPC traffic shares the same multiplexed transport
//! framing with strict size caps.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Message tag for persistent Loro CRDT diffs over reliable streams.
pub const MSG_CRDT_DIFF: u8 = 0x01;
/// Message tag for ephemeral 20-30 Hz avatar position/velocity datagrams.
pub const MSG_AVATAR_POS: u8 = 0x02;
/// Message tag for framed remote WASM script RPC messages over reliable streams.
pub const MSG_SCRIPT_RPC: u8 = 0x03;

/// Hard frame payload cap (1 MiB) to prevent memory exhaustion from hostile peers.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// Errors returned while encoding, decoding, or transporting framed messages.
#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("frame too short: expected at least 5 header bytes, got {0}")]
    FrameTooShort(usize),
    #[error("frame payload length {actual} exceeds maximum {max} bytes")]
    FrameTooLarge { actual: usize, max: usize },
    #[error("frame truncated: header declared {declared} bytes, got {actual}")]
    FrameTruncated { declared: usize, actual: usize },
    #[error("unknown message type tag: 0x{0:02x}")]
    UnknownMessageType(u8),
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("transport error: {0}")]
    Transport(String),
}

/// Top-level framed wire message multiplexed over an `iroh` connection.
#[derive(Debug, Clone, PartialEq, Eq)]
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
        let declared_len =
            u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as usize;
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

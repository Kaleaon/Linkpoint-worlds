//! P2P DID-signed mutual friends roster, cross-world `iroh` presence beacons,
//! one-click Join Friend, Request Invite approval flow, `PeerSafetyStore`
//! enforcement, and encrypted `lpvault/v1` contact synchronization.
//!
//! Design invariants (DECISIONS D15 & TPV isolation):
//! - Friends, presence, and blocklists ride strictly on the Ed25519 keypair
//!   identity layer (`did:key:z...`), independent of any world host or central
//!   account database.
//! - Second Life credential/cache paths are rejected on every read and write.
//! - Presence beacons never expose raw `EndpointTicket` or world `TopicId`
//!   values, and suppress `world_title` whenever status is `Busy` or `Offline`.
//! - Every incoming frame on [`SOCIAL_ALPN`] (`linkpoint-worlds/social/1`) is
//!   bounded in size, bound to the QUIC-authenticated `EndpointId`, Ed25519
//!   signature-verified, checked against `PeerSafetyStore`, and validated for
//!   strictly monotonic sequence numbers to prevent spoofing and replay.
//! - Completely separate from in-world 1–2 Hz spatial `PresenceHeartbeat`
//!   gossip traffic in `aoi.rs` and `mesh_packet.rs`.

use std::collections::HashMap;
use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointId, RelayMode};
use iroh_tickets::endpoint::EndpointTicket as IrohEndpointTicket;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinHandle;
use worlds_identity::crypto::argon2id::Argon2idParams;
use worlds_identity::crypto::ed25519::Ed25519Keypair as VaultEd25519Keypair;
use worlds_identity::vault::{
    AvatarProfile, EncryptedVault, SocialContact, VaultPayload, VaultUnlockCredential,
};

use crate::identity::{decode_did_key, encode_did_key, Identity, FRIENDS_FILE, SAFETY_FILE};
use crate::safety::PeerSafetyStore;
use crate::signed_invite::{now_unix_secs, parse_join_input, InvitePayload, JoinInput};
use crate::transport::WorldHost;
use crate::world::InstancePrivacy;

/// Dedicated `iroh` ALPN for DID-signed friend requests, cross-world presence
/// beacons, and Join Friend / Request Invite handshakes.
pub const SOCIAL_ALPN: &[u8] = b"linkpoint-worlds/social/1";

/// Wire protocol version for [`SignedSocialEnvelope`].
pub const SOCIAL_PROTOCOL_VERSION: u32 = 1;

/// Maximum serialized byte size for a single framed social envelope (32 KiB).
pub const MAX_SOCIAL_FRAME_BYTES: usize = 32 * 1024;

/// Default TTL (seconds) for cross-world presence beacons.
pub const DEFAULT_PRESENCE_TTL_SECS: u64 = 60;

/// Default TTL (seconds) for scoped `InvitePayload`s issued via Join Friend / Approve.
pub const DEFAULT_SCOPED_INVITE_TTL_SECS: u64 = 300;

/// Periodic presence refresh interval (seconds).
pub const PRESENCE_REFRESH_INTERVAL_SECS: u64 = 15;

/// Prefix for shareable friend codes (`lpfriend1_<base64url>`).
pub const FRIEND_CODE_PREFIX: &str = "lpfriend1_";

/// Maximum display name length accepted in social frames.
pub const MAX_SOCIAL_NAME_LEN: usize = 64;

/// Maximum optional note / message length accepted in social frames.
pub const MAX_SOCIAL_NOTE_LEN: usize = 200;

/// Domain separation prefix for Ed25519 signatures on social envelopes.
const SOCIAL_SIGNING_DOMAIN: &[u8] = b"linkpoint-worlds-social-v1:";

/// Stream I/O timeout for peer-to-peer social RPCs.
const SOCIAL_IO_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Error)]
pub enum SocialError {
    #[error("TPV isolation violation: social store must not use Second Life path '{0}'")]
    TpvIsolationViolation(String),
    #[error("invalid DID '{0}'")]
    InvalidDid(String),
    #[error("invalid friend code: {0}")]
    InvalidFriendCode(String),
    #[error("cannot add yourself as a friend")]
    CannotFriendSelf,
    #[error("peer is blocked in PeerSafetyStore")]
    PeerBlocked,
    #[error("peer is not in mutual friends roster")]
    NotFriends,
    #[error("friend has no reachable iroh endpoint ticket yet")]
    NoEndpointTicket,
    #[error("social frame exceeds maximum allowed size ({max_bytes} bytes)")]
    FrameTooLarge { max_bytes: usize },
    #[error("unsupported social protocol version {found} (supported {supported})")]
    UnsupportedVersion { found: u32, supported: u32 },
    #[error("social envelope signature verification failed")]
    InvalidSignature,
    #[error("QUIC peer identity does not match envelope sender DID")]
    PeerIdentityMismatch,
    #[error("replayed or out-of-order social frame (seq {seq} <= last_seen {last_seen})")]
    ReplayDetected { seq: u64, last_seen: u64 },
    #[error("friend is not currently open for direct join: {0}")]
    JoinUnavailable(String),
    #[error("invite request not found: {0}")]
    RequestNotFound(String),
    #[error("no active hosted world to issue an invite for")]
    NoHostedWorld,
    #[error("transport error: {0}")]
    Transport(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("vault error: {0}")]
    Vault(String),
}

/// Cross-world social availability status (aligned with VRChat social workflow).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PresenceStatus {
    #[default]
    Online,
    JoinMe,
    AskMe,
    Busy,
    Offline,
}

impl PresenceStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            PresenceStatus::Online => "online",
            PresenceStatus::JoinMe => "join_me",
            PresenceStatus::AskMe => "ask_me",
            PresenceStatus::Busy => "busy",
            PresenceStatus::Offline => "offline",
        }
    }

    pub fn from_str_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "online" | "active" => Some(PresenceStatus::Online),
            "join_me" | "joinme" | "join-me" => Some(PresenceStatus::JoinMe),
            "ask_me" | "askme" | "ask-me" => Some(PresenceStatus::AskMe),
            "busy" | "dnd" | "do_not_disturb" => Some(PresenceStatus::Busy),
            "offline" | "invisible" => Some(PresenceStatus::Offline),
            _ => None,
        }
    }

    /// Compute the advertised joinability for a mutual friend given the local
    /// status, whether a hosted world is active/locked, and its [`InstancePrivacy`].
    pub fn effective_joinability(
        self,
        hosting_active: bool,
        world_locked: bool,
        privacy: InstancePrivacy,
    ) -> Joinability {
        if !hosting_active {
            return Joinability::Unavailable;
        }
        match self {
            PresenceStatus::Busy | PresenceStatus::Offline => Joinability::Unavailable,
            PresenceStatus::AskMe => Joinability::RequestInvite,
            PresenceStatus::JoinMe | PresenceStatus::Online => {
                if world_locked || privacy == InstancePrivacy::InviteOnly {
                    Joinability::RequestInvite
                } else {
                    Joinability::Open
                }
            }
        }
    }

    /// Whether presence beacons may include the current world title.
    pub fn exposes_world_title(self) -> bool {
        !matches!(self, PresenceStatus::Busy | PresenceStatus::Offline)
    }
}

/// Joinability mode advertised in a signed presence beacon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Joinability {
    /// Friends can click Join Friend to automatically receive a scoped `InvitePayload`.
    Open,
    /// Friends see Request Invite and wait for host approval.
    RequestInvite,
    /// No joinable world or player is Busy / Offline.
    #[default]
    Unavailable,
}

impl Joinability {
    pub fn as_str(&self) -> &'static str {
        match self {
            Joinability::Open => "open",
            Joinability::RequestInvite => "request_invite",
            Joinability::Unavailable => "unavailable",
        }
    }
}

/// Shareable friend code binding a player's `did:key:z...` identity, display name,
/// and reachable `iroh` `EndpointTicket`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FriendCode {
    pub did: String,
    pub display_name: String,
    pub endpoint_ticket: String,
}

impl FriendCode {
    pub fn new(did: String, display_name: String, endpoint_ticket: String) -> Self {
        Self {
            did,
            display_name: sanitize_short_text(&display_name, MAX_SOCIAL_NAME_LEN),
            endpoint_ticket,
        }
    }

    pub fn encode(&self) -> String {
        let json = serde_json::to_vec(self).unwrap_or_default();
        format!("{FRIEND_CODE_PREFIX}{}", URL_SAFE_NO_PAD.encode(json))
    }

    /// Decode and cryptographically validate a friend code, ensuring the
    /// embedded `EndpointTicket` belongs to the exact same Ed25519 key as `did`.
    pub fn decode(input: &str) -> Result<Self, SocialError> {
        let trimmed = input.trim();
        let b64 = trimmed
            .strip_prefix(FRIEND_CODE_PREFIX)
            .ok_or_else(|| SocialError::InvalidFriendCode("missing lpfriend1_ prefix".into()))?;
        if b64.len() > MAX_SOCIAL_FRAME_BYTES {
            return Err(SocialError::FrameTooLarge {
                max_bytes: MAX_SOCIAL_FRAME_BYTES,
            });
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(b64)
            .map_err(|e| SocialError::InvalidFriendCode(format!("invalid base64url: {e}")))?;
        if bytes.len() > MAX_SOCIAL_FRAME_BYTES {
            return Err(SocialError::FrameTooLarge {
                max_bytes: MAX_SOCIAL_FRAME_BYTES,
            });
        }
        let code: Self = serde_json::from_slice(&bytes)
            .map_err(|e| SocialError::InvalidFriendCode(format!("invalid JSON: {e}")))?;
        let did_pk =
            decode_did_key(&code.did).map_err(|_| SocialError::InvalidDid(code.did.clone()))?;
        let ticket = IrohEndpointTicket::from_str(&code.endpoint_ticket)
            .map_err(|e| SocialError::InvalidFriendCode(format!("invalid iroh ticket: {e}")))?;
        if ticket.endpoint_addr().id.as_bytes() != &did_pk {
            return Err(SocialError::InvalidFriendCode(
                "endpoint ticket public key does not match DID".into(),
            ));
        }
        Ok(code)
    }
}

/// Signed social protocol payload carried inside [`SignedSocialEnvelope`].
///
/// Note: `PresenceBeacon` intentionally omits raw `EndpointTicket` and world
/// `TopicId` values so locked, `AskMe`, `Busy`, and `Offline` worlds never leak
/// join credentials in presence traffic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SocialMessage {
    FriendRequest {
        display_name: String,
        endpoint_ticket: String,
        note: Option<String>,
    },
    FriendAccept {
        display_name: String,
        endpoint_ticket: String,
    },
    FriendReject {
        reason: Option<String>,
    },
    FriendRemove,
    PresenceBeacon {
        display_name: String,
        status: PresenceStatus,
        world_title: Option<String>,
        joinability: Joinability,
        ttl_secs: u64,
    },
    /// Automatic Join Friend request (host issues a scoped `InvitePayload` when `Open`).
    JoinFriendRequest {
        requester_name: String,
    },
    /// Explicit Request Invite (queued for host approval when `AskMe` or locked).
    InviteRequest {
        request_id: String,
        requester_name: String,
        message: Option<String>,
    },
    /// Response to `JoinFriendRequest` or host-approved/declined `InviteRequest`.
    InviteResponse {
        request_id: String,
        approved: bool,
        invite_uri: Option<String>,
        reason: Option<String>,
    },
    /// Generic signed acknowledgement for social frames.
    Ack {
        accepted: bool,
        message: Option<String>,
    },
}

#[derive(Serialize)]
struct CanonicalEnvelopeRef<'a> {
    version: u32,
    sender_did: &'a str,
    seq: u64,
    issued_at: u64,
    payload: &'a SocialMessage,
}

/// Ed25519-signed envelope transmitted over [`SOCIAL_ALPN`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedSocialEnvelope {
    pub version: u32,
    pub sender_did: String,
    pub seq: u64,
    pub issued_at: u64,
    pub payload: SocialMessage,
    pub signature: String,
}

impl SignedSocialEnvelope {
    pub fn sign(secret_bytes: &[u8; 32], seq: u64, payload: SocialMessage) -> Self {
        let signing_key = SigningKey::from_bytes(secret_bytes);
        let sender_did = encode_did_key(signing_key.verifying_key().as_bytes());
        let issued_at = now_unix_secs();
        let signing_bytes = canonical_signing_bytes(
            SOCIAL_PROTOCOL_VERSION,
            &sender_did,
            seq,
            issued_at,
            &payload,
        );
        let sig: Signature = signing_key.sign(&signing_bytes);
        Self {
            version: SOCIAL_PROTOCOL_VERSION,
            sender_did,
            seq,
            issued_at,
            payload,
            signature: URL_SAFE_NO_PAD.encode(sig.to_bytes()),
        }
    }

    /// Verify protocol version, Ed25519 signature, and optional QUIC `remote_id()`
    /// binding. Returns the verified sender `EndpointId`.
    pub fn verify(
        &self,
        expected_remote_id: Option<EndpointId>,
    ) -> Result<EndpointId, SocialError> {
        if self.version != SOCIAL_PROTOCOL_VERSION {
            return Err(SocialError::UnsupportedVersion {
                found: self.version,
                supported: SOCIAL_PROTOCOL_VERSION,
            });
        }
        let pk_bytes = decode_did_key(&self.sender_did)
            .map_err(|_| SocialError::InvalidDid(self.sender_did.clone()))?;
        let sender_ep = EndpointId::from_bytes(&pk_bytes)
            .map_err(|_| SocialError::InvalidDid(self.sender_did.clone()))?;
        if let Some(remote_id) = expected_remote_id {
            if remote_id != sender_ep {
                return Err(SocialError::PeerIdentityMismatch);
            }
        }
        let sig_bytes = URL_SAFE_NO_PAD
            .decode(&self.signature)
            .map_err(|_| SocialError::InvalidSignature)?;
        let sig_arr: [u8; 64] = sig_bytes
            .try_into()
            .map_err(|_| SocialError::InvalidSignature)?;
        let sig = Signature::from_bytes(&sig_arr);
        let vk = VerifyingKey::from_bytes(&pk_bytes).map_err(|_| SocialError::InvalidSignature)?;
        let signing_bytes = canonical_signing_bytes(
            self.version,
            &self.sender_did,
            self.seq,
            self.issued_at,
            &self.payload,
        );
        vk.verify_strict(&signing_bytes, &sig)
            .map_err(|_| SocialError::InvalidSignature)?;
        Ok(sender_ep)
    }

    pub fn encode_bytes(&self) -> Result<Vec<u8>, SocialError> {
        let bytes = serde_json::to_vec(self)
            .map_err(|e| SocialError::Transport(format!("encode failed: {e}")))?;
        if bytes.len() > MAX_SOCIAL_FRAME_BYTES {
            return Err(SocialError::FrameTooLarge {
                max_bytes: MAX_SOCIAL_FRAME_BYTES,
            });
        }
        Ok(bytes)
    }

    pub fn decode_bytes(bytes: &[u8]) -> Result<Self, SocialError> {
        if bytes.len() > MAX_SOCIAL_FRAME_BYTES {
            return Err(SocialError::FrameTooLarge {
                max_bytes: MAX_SOCIAL_FRAME_BYTES,
            });
        }
        serde_json::from_slice(bytes)
            .map_err(|e| SocialError::Transport(format!("malformed social frame: {e}")))
    }
}

fn canonical_signing_bytes(
    version: u32,
    sender_did: &str,
    seq: u64,
    issued_at: u64,
    payload: &SocialMessage,
) -> Vec<u8> {
    let canonical = CanonicalEnvelopeRef {
        version,
        sender_did,
        seq,
        issued_at,
        payload,
    };
    let json = serde_json::to_vec(&canonical).unwrap_or_default();
    let mut out = Vec::with_capacity(SOCIAL_SIGNING_DOMAIN.len() + json.len());
    out.extend_from_slice(SOCIAL_SIGNING_DOMAIN);
    out.extend_from_slice(&json);
    out
}

/// Convert a `did:key:z...` string into an `iroh::EndpointId`.
pub fn did_to_endpoint_id(did: &str) -> Result<EndpointId, SocialError> {
    let pk = decode_did_key(did).map_err(|_| SocialError::InvalidDid(did.to_string()))?;
    EndpointId::from_bytes(&pk).map_err(|_| SocialError::InvalidDid(did.to_string()))
}

/// Convert an `iroh::EndpointId` into a `did:key:z...` string.
pub fn endpoint_id_to_did(id: EndpointId) -> String {
    encode_did_key(id.as_bytes())
}

/// Enforce strict Second Life TPV isolation for social graph persistence paths.
pub fn assert_federated_social_path(path: &Path) -> Result<(), SocialError> {
    let normalized = path.to_string_lossy().to_lowercase().replace('\\', "/");
    for forbidden in [
        "cache/sl/",
        "/cache/sl",
        "secondlife",
        "sl_credentials",
        "sl_mutes",
    ] {
        if normalized.contains(forbidden) {
            return Err(SocialError::TpvIsolationViolation(
                path.display().to_string(),
            ));
        }
    }
    Ok(())
}

/// Persisted mutual friend record in `~/.linkpoint-worlds/friends.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FriendRecord {
    pub peer_did: String,
    pub display_name: String,
    pub endpoint_ticket: Option<String>,
    pub added_at: u64,
    pub last_seen_seq: u64,
    #[serde(default)]
    pub trust_in_safety_store: bool,
}

/// Pending incoming or outgoing friend request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingFriendRequest {
    pub peer_did: String,
    pub display_name: String,
    pub endpoint_ticket: String,
    pub note: Option<String>,
    pub received_at: u64,
    pub outgoing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedFriendsFile {
    version: u32,
    vault_namespace: String,
    owner_did: String,
    next_seq: u64,
    friends: Vec<FriendRecord>,
    #[serde(default)]
    pending_requests: Vec<PendingFriendRequest>,
}

/// Persistent mutual friends roster bound to the player's Ed25519 identity.
#[derive(Debug, Clone)]
pub struct FriendsStore {
    path: PathBuf,
    owner_did: String,
    next_seq: u64,
    friends: Vec<FriendRecord>,
    pending_requests: Vec<PendingFriendRequest>,
}

impl FriendsStore {
    /// Load `<state_dir>/friends.json` (or initialize an empty store bound to
    /// `owner_did`). Refuses Second Life paths per TPV isolation.
    pub fn load_or_create(path: impl AsRef<Path>, owner_did: &str) -> Result<Self, SocialError> {
        let path = path.as_ref().to_path_buf();
        assert_federated_social_path(&path)?;
        if path.exists() {
            let raw = fs::read_to_string(&path)
                .map_err(|e| SocialError::Storage(format!("read {}: {e}", path.display())))?;
            let parsed: PersistedFriendsFile = serde_json::from_str(&raw)
                .map_err(|e| SocialError::Storage(format!("parse {}: {e}", path.display())))?;
            if parsed.vault_namespace != "federated" {
                return Err(SocialError::TpvIsolationViolation(format!(
                    "expected vault_namespace='federated', got '{}'",
                    parsed.vault_namespace
                )));
            }
            if parsed.owner_did != owner_did {
                return Err(SocialError::Storage(format!(
                    "friends.json owner DID mismatch (file={}, active={owner_did})",
                    parsed.owner_did
                )));
            }
            return Ok(Self {
                path,
                owner_did: parsed.owner_did,
                next_seq: parsed.next_seq.max(1),
                friends: parsed.friends,
                pending_requests: parsed.pending_requests,
            });
        }
        Ok(Self {
            path,
            owner_did: owner_did.to_string(),
            next_seq: 1,
            friends: Vec::new(),
            pending_requests: Vec::new(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn owner_did(&self) -> &str {
        &self.owner_did
    }

    pub fn friends(&self) -> &[FriendRecord] {
        &self.friends
    }

    pub fn pending_requests(&self) -> &[PendingFriendRequest] {
        &self.pending_requests
    }

    pub fn is_friend(&self, peer_did: &str) -> bool {
        self.friends.iter().any(|f| f.peer_did == peer_did)
    }

    pub fn get_friend(&self, peer_did: &str) -> Option<&FriendRecord> {
        self.friends.iter().find(|f| f.peer_did == peer_did)
    }

    /// Allocate and persist the next strictly monotonic outgoing sequence number.
    pub fn allocate_seq(&mut self) -> Result<u64, SocialError> {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.save()?;
        Ok(seq)
    }

    /// Validate and record an incoming peer sequence number (rejecting replays).
    pub fn check_and_record_peer_seq(
        &mut self,
        peer_did: &str,
        seq: u64,
    ) -> Result<(), SocialError> {
        if let Some(friend) = self.friends.iter_mut().find(|f| f.peer_did == peer_did) {
            if seq <= friend.last_seen_seq {
                return Err(SocialError::ReplayDetected {
                    seq,
                    last_seen: friend.last_seen_seq,
                });
            }
            friend.last_seen_seq = seq;
            self.save()?;
        }
        Ok(())
    }

    pub fn upsert_friend(&mut self, record: FriendRecord) -> Result<(), SocialError> {
        self.pending_requests
            .retain(|p| p.peer_did != record.peer_did);
        if let Some(existing) = self
            .friends
            .iter_mut()
            .find(|f| f.peer_did == record.peer_did)
        {
            if !record.display_name.is_empty() {
                existing.display_name = record.display_name;
            }
            if record.endpoint_ticket.is_some() {
                existing.endpoint_ticket = record.endpoint_ticket;
            }
            existing.last_seen_seq = existing.last_seen_seq.max(record.last_seen_seq);
            existing.trust_in_safety_store =
                existing.trust_in_safety_store || record.trust_in_safety_store;
        } else {
            self.friends.push(record);
        }
        self.friends.sort_by(|a, b| {
            a.display_name
                .to_lowercase()
                .cmp(&b.display_name.to_lowercase())
        });
        self.save()
    }

    pub fn remove_friend(&mut self, peer_did: &str) -> Result<bool, SocialError> {
        let before = self.friends.len();
        self.friends.retain(|f| f.peer_did != peer_did);
        self.pending_requests.retain(|p| p.peer_did != peer_did);
        if self.friends.len() != before {
            self.save()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn set_friend_trusted(&mut self, peer_did: &str, trusted: bool) -> Result<(), SocialError> {
        if let Some(friend) = self.friends.iter_mut().find(|f| f.peer_did == peer_did) {
            friend.trust_in_safety_store = trusted;
            self.save()?;
        }
        Ok(())
    }

    pub fn add_pending_request(&mut self, req: PendingFriendRequest) -> Result<(), SocialError> {
        if let Some(existing) = self
            .pending_requests
            .iter_mut()
            .find(|p| p.peer_did == req.peer_did && p.outgoing == req.outgoing)
        {
            *existing = req;
        } else {
            self.pending_requests.push(req);
        }
        self.save()
    }

    pub fn take_pending_request(
        &mut self,
        peer_did: &str,
        outgoing: bool,
    ) -> Result<Option<PendingFriendRequest>, SocialError> {
        if let Some(pos) = self
            .pending_requests
            .iter()
            .position(|p| p.peer_did == peer_did && p.outgoing == outgoing)
        {
            let item = self.pending_requests.remove(pos);
            self.save()?;
            Ok(Some(item))
        } else {
            Ok(None)
        }
    }

    pub fn remove_pending_requests_for(&mut self, peer_did: &str) -> Result<(), SocialError> {
        let before = self.pending_requests.len();
        self.pending_requests.retain(|p| p.peer_did != peer_did);
        if self.pending_requests.len() != before {
            self.save()?;
        }
        Ok(())
    }

    /// Export mutual friends to `worlds_identity::vault::SocialContact` entries
    /// for inclusion in an encrypted `lpvault/v1` backup.
    pub fn to_vault_contacts(&self) -> Vec<SocialContact> {
        self.friends
            .iter()
            .map(|f| SocialContact {
                peer_root_did: f.peer_did.clone(),
                nickname: f.display_name.clone(),
            })
            .collect()
    }

    /// Merge contacts restored from a decrypted `VaultPayload` into the local
    /// friends roster without duplicating existing friends. Returns the number
    /// of newly added friends.
    pub fn merge_vault_contacts(
        &mut self,
        contacts: &[SocialContact],
    ) -> Result<usize, SocialError> {
        let mut added = 0usize;
        let now = now_unix_secs();
        for contact in contacts {
            if contact.peer_root_did == self.owner_did {
                continue;
            }
            if decode_did_key(&contact.peer_root_did).is_err() {
                continue;
            }
            if let Some(existing) = self
                .friends
                .iter_mut()
                .find(|f| f.peer_did == contact.peer_root_did)
            {
                if existing.display_name.is_empty() && !contact.nickname.is_empty() {
                    existing.display_name =
                        sanitize_short_text(&contact.nickname, MAX_SOCIAL_NAME_LEN);
                }
            } else {
                let name = if contact.nickname.trim().is_empty() {
                    short_did_label(&contact.peer_root_did)
                } else {
                    sanitize_short_text(&contact.nickname, MAX_SOCIAL_NAME_LEN)
                };
                self.friends.push(FriendRecord {
                    peer_did: contact.peer_root_did.clone(),
                    display_name: name,
                    endpoint_ticket: None,
                    added_at: now,
                    last_seen_seq: 0,
                    trust_in_safety_store: false,
                });
                added += 1;
            }
        }
        self.friends.sort_by(|a, b| {
            a.display_name
                .to_lowercase()
                .cmp(&b.display_name.to_lowercase())
        });
        self.save()?;
        Ok(added)
    }

    /// Seal the player's identity seed, display name, and current friends roster
    /// into an encrypted `lpvault/v1` [`EncryptedVault`].
    pub fn export_encrypted_vault(
        &self,
        root_seed: [u8; 32],
        display_name: &str,
        passphrase: &str,
        params: Argon2idParams,
    ) -> Result<EncryptedVault, SocialError> {
        let root_kp = VaultEd25519Keypair::from_seed(root_seed);
        let payload = VaultPayload::from_root_keypair(
            &root_kp,
            AvatarProfile {
                display_name: sanitize_short_text(display_name, MAX_SOCIAL_NAME_LEN),
                avatar_asset_hash: [0u8; 32],
            },
            self.to_vault_contacts(),
            Vec::new(),
            [0u8; 32],
            true,
            now_unix_secs(),
        );
        EncryptedVault::seal_with_passphrase(&payload, passphrase, params)
            .map_err(|e| SocialError::Vault(e.to_string()))
    }

    /// Unlock an [`EncryptedVault`] and merge its `VaultPayload.contacts` into
    /// this local friends roster.
    pub fn restore_from_encrypted_vault(
        &mut self,
        vault: &EncryptedVault,
        credential: VaultUnlockCredential<'_>,
    ) -> Result<usize, SocialError> {
        let payload = vault
            .unlock(credential)
            .map_err(|e| SocialError::Vault(e.to_string()))?;
        self.merge_vault_contacts(&payload.contacts)
    }

    pub fn save(&self) -> Result<(), SocialError> {
        assert_federated_social_path(&self.path)?;
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| {
                    SocialError::Storage(format!("create dir {}: {e}", parent.display()))
                })?;
            }
        }
        let persisted = PersistedFriendsFile {
            version: 1,
            vault_namespace: "federated".to_string(),
            owner_did: self.owner_did.clone(),
            next_seq: self.next_seq,
            friends: self.friends.clone(),
            pending_requests: self.pending_requests.clone(),
        };
        let json = serde_json::to_string_pretty(&persisted)
            .map_err(|e| SocialError::Storage(format!("serialize friends.json: {e}")))?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json)
            .map_err(|e| SocialError::Storage(format!("write {}: {e}", tmp.display())))?;
        fs::rename(&tmp, &self.path)
            .map_err(|e| SocialError::Storage(format!("rename {}: {e}", self.path.display())))?;
        Ok(())
    }
}

/// Live presence state observed from a mutual friend's signed beacon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerPresence {
    pub peer_did: String,
    pub display_name: String,
    pub status: PresenceStatus,
    pub world_title: Option<String>,
    pub joinability: Joinability,
    pub seq: u64,
    pub issued_at: u64,
    pub ttl_secs: u64,
}

impl PeerPresence {
    pub fn is_live(&self, now_secs: u64) -> bool {
        self.status != PresenceStatus::Offline
            && now_secs <= self.issued_at.saturating_add(self.ttl_secs)
    }
}

/// Incoming Request Invite waiting for the host to Approve or Decline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingInviteRequest {
    pub request_id: String,
    pub peer_did: String,
    pub requester_name: String,
    pub message: Option<String>,
    pub received_at: u64,
}

/// Scoped invite received from a friend after they approved a Request Invite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceivedInvite {
    pub request_id: String,
    pub host_did: String,
    pub host_name: String,
    pub world_name: String,
    pub invite_uri: String,
    pub received_at: u64,
}

/// Combined view of a mutual friend for UI rendering and API serialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FriendView {
    pub peer_did: String,
    pub display_name: String,
    pub status: PresenceStatus,
    pub online: bool,
    pub world_title: Option<String>,
    pub joinability: Joinability,
    pub trusted: bool,
    pub blocked: bool,
    pub has_endpoint_ticket: bool,
    pub added_at: u64,
}

/// Snapshot of the entire local social state for `GET /api/state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SocialSnapshot {
    pub did: String,
    pub display_name: String,
    pub friend_code: String,
    pub presence_status: PresenceStatus,
    pub friends: Vec<FriendView>,
    pub pending_friend_requests: Vec<PendingFriendRequest>,
    pub pending_invite_requests: Vec<PendingInviteRequest>,
    pub received_invites: Vec<ReceivedInvite>,
    pub blocked_peers: Vec<String>,
}

struct SocialRuntimeState {
    display_name: String,
    friends: FriendsStore,
    local_status: PresenceStatus,
    peer_presence: HashMap<String, PeerPresence>,
    /// Tracks monotonic sequence numbers even for non-friend peers (e.g. FriendRequest).
    non_friend_seqs: HashMap<String, u64>,
    pending_invite_requests: Vec<PendingInviteRequest>,
    received_invites: Vec<ReceivedInvite>,
}

/// Live `iroh` social node managing DID-signed friend requests, cross-world
/// presence beacons, and Join Friend / Request Invite handshakes over [`SOCIAL_ALPN`].
pub struct SocialNode {
    endpoint: Endpoint,
    secret_bytes: [u8; 32],
    local_did: String,
    state: Arc<RwLock<SocialRuntimeState>>,
    safety: Arc<PeerSafetyStore>,
    safety_path: PathBuf,
    hosted_world: Arc<RwLock<Option<Arc<WorldHost>>>>,
    shutdown: Arc<AtomicBool>,
    accept_task: Option<JoinHandle<()>>,
    beacon_task: Option<JoinHandle<()>>,
}

impl SocialNode {
    /// Start a localhost-only `SocialNode` bound to an OS-assigned ephemeral UDP port.
    /// Ideal for local multi-instance lobbies and deterministic integration tests.
    pub async fn start_local(
        identity: &Identity,
        state_dir: &Path,
        safety: Arc<PeerSafetyStore>,
    ) -> Result<Self, SocialError> {
        let endpoint = Endpoint::builder(presets::Minimal)
            .alpns(vec![SOCIAL_ALPN.to_vec()])
            .relay_mode(RelayMode::Disabled)
            .secret_key(identity.secret_key())
            .bind_addr((Ipv4Addr::LOCALHOST, 0))
            .map_err(|e| SocialError::Transport(e.to_string()))?
            .bind()
            .await
            .map_err(|e| SocialError::Transport(e.to_string()))?;
        Self::start_with_endpoint(endpoint, identity, state_dir, safety)
    }

    /// Start a `SocialNode` using either `presets::N0` (relayed + direct) or
    /// localhost-only mode when `local_only == true`.
    pub async fn start_default(
        identity: &Identity,
        state_dir: &Path,
        safety: Arc<PeerSafetyStore>,
        local_only: bool,
    ) -> Result<Self, SocialError> {
        if local_only {
            return Self::start_local(identity, state_dir, safety).await;
        }
        let endpoint = Endpoint::builder(presets::N0)
            .alpns(vec![SOCIAL_ALPN.to_vec()])
            .secret_key(identity.secret_key())
            .bind()
            .await
            .map_err(|e| SocialError::Transport(e.to_string()))?;
        // Bound waiting for relay readiness so offline environments start immediately.
        let _ = tokio::time::timeout(Duration::from_millis(1200), endpoint.online()).await;
        Self::start_with_endpoint(endpoint, identity, state_dir, safety)
    }

    /// Start a `SocialNode` on a caller-provided `iroh::Endpoint` (e.g., with a
    /// custom test relay). The endpoint must accept [`SOCIAL_ALPN`].
    pub fn start_with_endpoint(
        endpoint: Endpoint,
        identity: &Identity,
        state_dir: &Path,
        safety: Arc<PeerSafetyStore>,
    ) -> Result<Self, SocialError> {
        let local_did = identity.did_key();
        let secret_bytes = identity.secret_key().to_bytes();
        let display_name = sanitize_short_text(&identity.display_name, MAX_SOCIAL_NAME_LEN);
        let friends_path = state_dir.join(FRIENDS_FILE);
        let safety_path = state_dir.join(SAFETY_FILE);
        assert_federated_social_path(&friends_path)?;
        assert_federated_social_path(&safety_path)?;

        let friends = FriendsStore::load_or_create(&friends_path, &local_did)?;
        // Synchronize persisted friend trust flags into PeerSafetyStore on startup.
        for friend in friends.friends() {
            if friend.trust_in_safety_store {
                if let Ok(ep_id) = did_to_endpoint_id(&friend.peer_did) {
                    safety.set_trusted(ep_id, true);
                }
            }
        }

        let state = Arc::new(RwLock::new(SocialRuntimeState {
            display_name,
            friends,
            local_status: PresenceStatus::Online,
            peer_presence: HashMap::new(),
            non_friend_seqs: HashMap::new(),
            pending_invite_requests: Vec::new(),
            received_invites: Vec::new(),
        }));
        let hosted_world: Arc<RwLock<Option<Arc<WorldHost>>>> = Arc::new(RwLock::new(None));
        let shutdown = Arc::new(AtomicBool::new(false));

        let accept_task = {
            let ep = endpoint.clone();
            let st = Arc::clone(&state);
            let sf = Arc::clone(&safety);
            let hw = Arc::clone(&hosted_world);
            let sd = Arc::clone(&shutdown);
            let my_did = local_did.clone();
            tokio::spawn(async move {
                while !sd.load(Ordering::Relaxed) {
                    let Some(incoming) = ep.accept().await else {
                        break;
                    };
                    let ep_inner = ep.clone();
                    let st_inner = Arc::clone(&st);
                    let sf_inner = Arc::clone(&sf);
                    let hw_inner = Arc::clone(&hw);
                    let my_did_inner = my_did.clone();
                    tokio::spawn(async move {
                        if let Ok(conn) = incoming.await {
                            handle_social_connection(
                                conn,
                                ep_inner,
                                secret_bytes,
                                my_did_inner,
                                st_inner,
                                sf_inner,
                                hw_inner,
                            )
                            .await;
                        }
                    });
                }
            })
        };

        let beacon_task = {
            let ep = endpoint.clone();
            let st = Arc::clone(&state);
            let sf = Arc::clone(&safety);
            let hw = Arc::clone(&hosted_world);
            let sd = Arc::clone(&shutdown);
            tokio::spawn(async move {
                let mut interval =
                    tokio::time::interval(Duration::from_secs(PRESENCE_REFRESH_INTERVAL_SECS));
                interval.tick().await;
                while !sd.load(Ordering::Relaxed) {
                    interval.tick().await;
                    if sd.load(Ordering::Relaxed) {
                        break;
                    }
                    let status = st.read().unwrap().local_status;
                    if status == PresenceStatus::Offline {
                        continue;
                    }
                    let _ = broadcast_presence_inner(&ep, &secret_bytes, &st, &sf, &hw).await;
                }
            })
        };

        Ok(Self {
            endpoint,
            secret_bytes,
            local_did,
            state,
            safety,
            safety_path,
            hosted_world,
            shutdown,
            accept_task: Some(accept_task),
            beacon_task: Some(beacon_task),
        })
    }

    pub fn did(&self) -> &str {
        &self.local_did
    }

    pub fn display_name(&self) -> String {
        self.state.read().unwrap().display_name.clone()
    }

    /// Update the local display name used for subsequent presence beacons,
    /// friend codes, and friend handshakes, then immediately broadcast a
    /// presence beacon if online.
    pub async fn update_profile(&self, display_name: &str) -> usize {
        let clean = sanitize_short_text(display_name, MAX_SOCIAL_NAME_LEN);
        if clean.is_empty() {
            return 0;
        }
        let offline = {
            let mut guard = self.state.write().unwrap();
            guard.display_name = clean;
            guard.local_status == PresenceStatus::Offline
        };
        if offline {
            return 0;
        }
        self.broadcast_presence().await
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub fn endpoint_ticket(&self) -> String {
        IrohEndpointTicket::new(self.endpoint.addr()).to_string()
    }

    pub fn friend_code(&self) -> FriendCode {
        FriendCode::new(
            self.local_did.clone(),
            self.display_name(),
            self.endpoint_ticket(),
        )
    }

    pub fn safety(&self) -> &Arc<PeerSafetyStore> {
        &self.safety
    }

    /// Returns `true` if `endpoint_id` corresponds to a confirmed mutual friend
    /// in the local social graph.
    pub fn is_mutual_friend(&self, endpoint_id: EndpointId) -> bool {
        let did = endpoint_id_to_did(endpoint_id);
        self.state.read().unwrap().friends.is_friend(&did)
    }

    /// Update the active hosted world handle and immediately broadcast fresh
    /// presence beacons to all non-blocked mutual friends.
    pub async fn set_hosted_world(&self, host: Option<Arc<WorldHost>>) -> usize {
        *self.hosted_world.write().unwrap() = host;
        if self.state.read().unwrap().local_status == PresenceStatus::Offline {
            return 0;
        }
        self.broadcast_presence().await
    }

    /// Change local presence status and broadcast an immediate update (when
    /// switching to `Offline`, emits one final `Offline` beacon with no world
    /// title and then ceases periodic broadcasts).
    pub async fn set_status(&self, status: PresenceStatus) -> usize {
        self.state.write().unwrap().local_status = status;
        self.broadcast_presence().await
    }

    /// Broadcast a fresh signed [`SocialMessage::PresenceBeacon`] to all
    /// non-blocked mutual friends with a known endpoint ticket.
    pub async fn broadcast_presence(&self) -> usize {
        broadcast_presence_inner(
            &self.endpoint,
            &self.secret_bytes,
            &self.state,
            &self.safety,
            &self.hosted_world,
        )
        .await
    }

    /// Send a DID-signed friend request using a shareable `lpfriend1_...` friend
    /// code (or a raw `did:key:z...` if an endpoint ticket is already known).
    pub async fn send_friend_request(
        &self,
        input: &str,
        note: Option<String>,
    ) -> Result<PendingFriendRequest, SocialError> {
        let trimmed = input.trim();
        let (peer_did, peer_name, peer_ticket) = if trimmed.starts_with(FRIEND_CODE_PREFIX) {
            let code = FriendCode::decode(trimmed)?;
            (code.did, code.display_name, code.endpoint_ticket)
        } else if trimmed.starts_with("did:key:z") {
            let _ = did_to_endpoint_id(trimmed)?;
            let existing_ticket = self
                .state
                .read()
                .unwrap()
                .friends
                .get_friend(trimmed)
                .and_then(|f| f.endpoint_ticket.clone())
                .ok_or_else(|| {
                    SocialError::InvalidFriendCode(
                        "Paste a full Friend Code (starts with lpfriend1_) to connect with a new friend.".into(),
                    )
                })?;
            (
                trimmed.to_string(),
                short_did_label(trimmed),
                existing_ticket,
            )
        } else {
            return Err(SocialError::InvalidFriendCode(
                "Enter a valid Friend Code (starts with lpfriend1_). A bare Player ID only works for existing friends.".into(),
            ));
        };

        if peer_did == self.local_did {
            return Err(SocialError::CannotFriendSelf);
        }
        let peer_ep = did_to_endpoint_id(&peer_did)?;
        if self.safety.is_blocked(peer_ep) {
            return Err(SocialError::PeerBlocked);
        }

        let clean_note = note
            .map(|n| sanitize_short_text(&n, MAX_SOCIAL_NOTE_LEN))
            .filter(|n| !n.is_empty());

        let (seq, display_name) = {
            let mut guard = self.state.write().unwrap();
            let seq = guard.friends.allocate_seq()?;
            (seq, guard.display_name.clone())
        };
        let env = SignedSocialEnvelope::sign(
            &self.secret_bytes,
            seq,
            SocialMessage::FriendRequest {
                display_name,
                endpoint_ticket: self.endpoint_ticket(),
                note: clean_note.clone(),
            },
        );

        let reply = send_social_rpc(&self.endpoint, &peer_ticket, peer_ep, &env).await?;
        match reply.payload {
            SocialMessage::Ack { accepted: true, .. } => {
                let pending = PendingFriendRequest {
                    peer_did: peer_did.clone(),
                    display_name: peer_name,
                    endpoint_ticket: peer_ticket,
                    note: clean_note,
                    received_at: now_unix_secs(),
                    outgoing: true,
                };
                self.state
                    .write()
                    .unwrap()
                    .friends
                    .add_pending_request(pending.clone())?;
                Ok(pending)
            }
            SocialMessage::Ack {
                accepted: false,
                message,
            } => {
                Err(SocialError::Transport(message.unwrap_or_else(|| {
                    "friend request was not accepted".into()
                })))
            }
            _ => Err(SocialError::Transport(
                "unexpected reply to friend request".into(),
            )),
        }
    }

    /// Accept an incoming pending friend request, send a signed `FriendAccept`
    /// over `iroh`, record the mutual friendship locally, and optionally mark
    /// the peer trusted in `PeerSafetyStore`.
    pub async fn accept_friend_request(
        &self,
        peer_did: &str,
        trust_in_safety_store: bool,
    ) -> Result<FriendRecord, SocialError> {
        let peer_ep = did_to_endpoint_id(peer_did)?;
        if self.safety.is_blocked(peer_ep) {
            return Err(SocialError::PeerBlocked);
        }

        let pending = {
            let guard = self.state.read().unwrap();
            guard
                .friends
                .pending_requests()
                .iter()
                .find(|p| p.peer_did == peer_did && !p.outgoing)
                .cloned()
        }
        .ok_or_else(|| SocialError::RequestNotFound(peer_did.to_string()))?;

        let (seq, display_name) = {
            let mut guard = self.state.write().unwrap();
            let seq = guard.friends.allocate_seq()?;
            (seq, guard.display_name.clone())
        };
        let env = SignedSocialEnvelope::sign(
            &self.secret_bytes,
            seq,
            SocialMessage::FriendAccept {
                display_name,
                endpoint_ticket: self.endpoint_ticket(),
            },
        );
        let _ = send_social_rpc(&self.endpoint, &pending.endpoint_ticket, peer_ep, &env).await?;

        let record = FriendRecord {
            peer_did: pending.peer_did.clone(),
            display_name: pending.display_name.clone(),
            endpoint_ticket: Some(pending.endpoint_ticket.clone()),
            added_at: now_unix_secs(),
            last_seen_seq: 0,
            trust_in_safety_store,
        };
        {
            let mut guard = self.state.write().unwrap();
            guard.friends.upsert_friend(record.clone())?;
        }
        if trust_in_safety_store {
            self.safety.set_trusted(peer_ep, true);
            let _ = self.safety.save_to_federated_vault(&self.safety_path);
        }
        let _ = self.broadcast_presence().await;
        Ok(record)
    }

    /// Reject an incoming pending friend request.
    pub async fn reject_friend_request(
        &self,
        peer_did: &str,
        reason: Option<String>,
    ) -> Result<(), SocialError> {
        let pending = self
            .state
            .write()
            .unwrap()
            .friends
            .take_pending_request(peer_did, false)?;
        if let Some(req) = pending {
            if let Ok(peer_ep) = did_to_endpoint_id(peer_did) {
                if !self.safety.is_blocked(peer_ep) {
                    let seq_res = self.state.write().unwrap().friends.allocate_seq();
                    if let Ok(seq) = seq_res {
                        let env = SignedSocialEnvelope::sign(
                            &self.secret_bytes,
                            seq,
                            SocialMessage::FriendReject { reason },
                        );
                        let _ =
                            send_social_rpc(&self.endpoint, &req.endpoint_ticket, peer_ep, &env)
                                .await;
                    }
                }
            }
        }
        Ok(())
    }

    /// Remove a mutual friend locally and best-effort notify them via `FriendRemove`.
    pub async fn remove_friend(&self, peer_did: &str) -> Result<bool, SocialError> {
        let ticket = self
            .state
            .read()
            .unwrap()
            .friends
            .get_friend(peer_did)
            .and_then(|f| f.endpoint_ticket.clone());
        let removed = {
            let mut guard = self.state.write().unwrap();
            guard.peer_presence.remove(peer_did);
            guard
                .pending_invite_requests
                .retain(|r| r.peer_did != peer_did);
            guard.received_invites.retain(|r| r.host_did != peer_did);
            guard.friends.remove_friend(peer_did)?
        };
        if removed {
            if let (Some(t), Ok(peer_ep)) = (ticket, did_to_endpoint_id(peer_did)) {
                if !self.safety.is_blocked(peer_ep) {
                    let seq_res = self.state.write().unwrap().friends.allocate_seq();
                    if let Ok(seq) = seq_res {
                        let env = SignedSocialEnvelope::sign(
                            &self.secret_bytes,
                            seq,
                            SocialMessage::FriendRemove,
                        );
                        let _ = send_social_rpc(&self.endpoint, &t, peer_ep, &env).await;
                    }
                }
            }
        }
        Ok(removed)
    }

    /// Request a fresh, scoped `InvitePayload` from an online mutual friend
    /// whose status is `JoinMe` or unlocked `Online`.
    pub async fn join_friend(&self, peer_did: &str) -> Result<InvitePayload, SocialError> {
        let peer_ep = did_to_endpoint_id(peer_did)?;
        if self.safety.is_blocked(peer_ep) {
            return Err(SocialError::PeerBlocked);
        }
        let ticket = {
            let guard = self.state.read().unwrap();
            let friend = guard
                .friends
                .get_friend(peer_did)
                .ok_or(SocialError::NotFriends)?;
            friend
                .endpoint_ticket
                .clone()
                .ok_or(SocialError::NoEndpointTicket)?
        };
        let (seq, requester_name) = {
            let mut guard = self.state.write().unwrap();
            let seq = guard.friends.allocate_seq()?;
            (seq, guard.display_name.clone())
        };
        let env = SignedSocialEnvelope::sign(
            &self.secret_bytes,
            seq,
            SocialMessage::JoinFriendRequest { requester_name },
        );
        let reply = send_social_rpc(&self.endpoint, &ticket, peer_ep, &env).await?;
        match reply.payload {
            SocialMessage::InviteResponse {
                approved: true,
                invite_uri: Some(uri),
                ..
            } => match parse_join_input(&uri) {
                Ok(JoinInput::Invite(invite)) => {
                    if invite.host_pubkey != *peer_ep.as_bytes() {
                        return Err(SocialError::PeerIdentityMismatch);
                    }
                    Ok(invite)
                }
                Ok(JoinInput::RawTicket(_) | JoinInput::LegacyInvite(_)) => {
                    Err(SocialError::InvalidSignature)
                }
                Err(e) => Err(SocialError::JoinUnavailable(e.to_string())),
            },
            SocialMessage::InviteResponse {
                approved: false,
                reason,
                ..
            } => {
                Err(SocialError::JoinUnavailable(reason.unwrap_or_else(|| {
                    "friend is not open for direct join".into()
                })))
            }
            _ => Err(SocialError::Transport(
                "unexpected response to JoinFriendRequest".into(),
            )),
        }
    }

    /// Send an explicit Request Invite to a mutual friend whose world is locked
    /// or set to `AskMe`. Returns the generated `request_id`.
    pub async fn request_invite(
        &self,
        peer_did: &str,
        message: Option<String>,
    ) -> Result<String, SocialError> {
        let peer_ep = did_to_endpoint_id(peer_did)?;
        if self.safety.is_blocked(peer_ep) {
            return Err(SocialError::PeerBlocked);
        }
        let ticket = {
            let guard = self.state.read().unwrap();
            let friend = guard
                .friends
                .get_friend(peer_did)
                .ok_or(SocialError::NotFriends)?;
            friend
                .endpoint_ticket
                .clone()
                .ok_or(SocialError::NoEndpointTicket)?
        };
        let request_id = format!(
            "invreq-{}",
            hex::encode(rand::random::<u64>().to_le_bytes())
        );
        let clean_msg = message
            .map(|m| sanitize_short_text(&m, MAX_SOCIAL_NOTE_LEN))
            .filter(|m| !m.is_empty());
        let (seq, requester_name) = {
            let mut guard = self.state.write().unwrap();
            let seq = guard.friends.allocate_seq()?;
            (seq, guard.display_name.clone())
        };
        let env = SignedSocialEnvelope::sign(
            &self.secret_bytes,
            seq,
            SocialMessage::InviteRequest {
                request_id: request_id.clone(),
                requester_name,
                message: clean_msg,
            },
        );
        let reply = send_social_rpc(&self.endpoint, &ticket, peer_ep, &env).await?;
        match reply.payload {
            SocialMessage::Ack { accepted: true, .. } => Ok(request_id),
            SocialMessage::Ack {
                accepted: false,
                message,
            } => Err(SocialError::JoinUnavailable(
                message.unwrap_or_else(|| "invite request was rejected".into()),
            )),
            _ => Err(SocialError::Transport(
                "unexpected response to InviteRequest".into(),
            )),
        }
    }

    /// Approve or decline an incoming [`PendingInviteRequest`]. When approved,
    /// mints a fresh host-approved scoped `InvitePayload` (admitted even if the
    /// hosted world is locked) and sends it back to the requester over `iroh`.
    pub async fn respond_invite_request(
        &self,
        request_id: &str,
        approve: bool,
    ) -> Result<Option<InvitePayload>, SocialError> {
        let pending = {
            let guard = self.state.read().unwrap();
            guard
                .pending_invite_requests
                .iter()
                .find(|r| r.request_id == request_id)
                .cloned()
                .ok_or_else(|| SocialError::RequestNotFound(request_id.to_string()))?
        };

        let peer_ep = did_to_endpoint_id(&pending.peer_did)?;
        if self.safety.is_blocked(peer_ep) {
            return Err(SocialError::PeerBlocked);
        }
        let ticket = {
            let guard = self.state.read().unwrap();
            guard
                .friends
                .get_friend(&pending.peer_did)
                .and_then(|f| f.endpoint_ticket.clone())
                .ok_or(SocialError::NoEndpointTicket)?
        };

        let (invite_opt, invite_uri, reason) = if approve {
            let host = self
                .hosted_world
                .read()
                .unwrap()
                .clone()
                .ok_or(SocialError::NoHostedWorld)?;
            let invite = host.create_approved_invite(Some(DEFAULT_SCOPED_INVITE_TTL_SECS));
            let uri = invite.to_custom_uri();
            (Some(invite), Some(uri), None)
        } else {
            (None, None, Some("Host declined the invite request.".into()))
        };

        let seq = self.state.write().unwrap().friends.allocate_seq()?;
        let env = SignedSocialEnvelope::sign(
            &self.secret_bytes,
            seq,
            SocialMessage::InviteResponse {
                request_id: pending.request_id.clone(),
                approved: approve,
                invite_uri,
                reason,
            },
        );
        let _ = send_social_rpc(&self.endpoint, &ticket, peer_ep, &env).await?;
        {
            let mut guard = self.state.write().unwrap();
            guard
                .pending_invite_requests
                .retain(|r| r.request_id != request_id);
        }
        Ok(invite_opt)
    }

    pub fn peek_received_invite(&self, request_id: &str) -> Option<ReceivedInvite> {
        let guard = self.state.read().unwrap();
        guard
            .received_invites
            .iter()
            .find(|i| i.request_id == request_id)
            .cloned()
    }

    pub fn take_received_invite(&self, request_id: &str) -> Option<ReceivedInvite> {
        let mut guard = self.state.write().unwrap();
        let pos = guard
            .received_invites
            .iter()
            .position(|i| i.request_id == request_id)?;
        Some(guard.received_invites.remove(pos))
    }

    pub fn dismiss_received_invite(&self, request_id: &str) -> bool {
        self.take_received_invite(request_id).is_some()
    }

    /// Block a peer in `PeerSafetyStore`, persist `safety.json`, and purge any
    /// cached presence or pending requests from that peer immediately.
    pub fn block_peer(&self, peer_did: &str) -> Result<(), SocialError> {
        let peer_ep = did_to_endpoint_id(peer_did)?;
        self.safety.block_peer(peer_ep);
        self.safety.set_trusted(peer_ep, false);
        self.safety
            .save_to_federated_vault(&self.safety_path)
            .map_err(|e| SocialError::Storage(e.to_string()))?;
        let mut guard = self.state.write().unwrap();
        guard.peer_presence.remove(peer_did);
        guard
            .pending_invite_requests
            .retain(|r| r.peer_did != peer_did);
        guard.received_invites.retain(|r| r.host_did != peer_did);
        let _ = guard.friends.remove_pending_requests_for(peer_did);
        let _ = guard.friends.set_friend_trusted(peer_did, false);
        Ok(())
    }

    pub fn unblock_peer(&self, peer_did: &str) -> Result<(), SocialError> {
        let peer_ep = did_to_endpoint_id(peer_did)?;
        self.safety.unblock_peer(peer_ep);
        self.safety
            .save_to_federated_vault(&self.safety_path)
            .map_err(|e| SocialError::Storage(e.to_string()))?;
        Ok(())
    }

    pub fn set_peer_trusted(&self, peer_did: &str, trusted: bool) -> Result<(), SocialError> {
        let peer_ep = did_to_endpoint_id(peer_did)?;
        if trusted && self.safety.is_blocked(peer_ep) {
            return Err(SocialError::PeerBlocked);
        }
        self.safety.set_trusted(peer_ep, trusted);
        self.safety
            .save_to_federated_vault(&self.safety_path)
            .map_err(|e| SocialError::Storage(e.to_string()))?;
        self.state
            .write()
            .unwrap()
            .friends
            .set_friend_trusted(peer_did, trusted)?;
        Ok(())
    }

    /// Export the player's identity + friends roster as a base64url-encoded
    /// `lpvault/v1` encrypted backup.
    pub fn export_vault_base64(&self, passphrase: &str) -> Result<String, SocialError> {
        let guard = self.state.read().unwrap();
        let vault = guard.friends.export_encrypted_vault(
            self.secret_bytes,
            &guard.display_name,
            passphrase,
            Argon2idParams::TEST_FAST,
        )?;
        Ok(URL_SAFE_NO_PAD.encode(vault.to_bytes()))
    }

    /// Unlock a base64url-encoded `lpvault/v1` encrypted backup and merge its
    /// `VaultPayload.contacts` into the local friends roster.
    pub fn import_vault_base64(
        &self,
        vault_b64: &str,
        passphrase: &str,
    ) -> Result<usize, SocialError> {
        let bytes = URL_SAFE_NO_PAD
            .decode(vault_b64.trim())
            .map_err(|e| SocialError::Vault(format!("invalid base64url vault: {e}")))?;
        let vault =
            EncryptedVault::from_bytes(&bytes).map_err(|e| SocialError::Vault(e.to_string()))?;
        let mut guard = self.state.write().unwrap();
        guard
            .friends
            .restore_from_encrypted_vault(&vault, VaultUnlockCredential::Passphrase(passphrase))
    }

    /// Build a point-in-time snapshot of all social state for the Starter Lobby UI.
    pub fn snapshot(&self) -> SocialSnapshot {
        let now = now_unix_secs();
        let guard = self.state.read().unwrap();
        let friends = guard
            .friends
            .friends()
            .iter()
            .map(|f| {
                let ep = did_to_endpoint_id(&f.peer_did).ok();
                let blocked = ep.map(|id| self.safety.is_blocked(id)).unwrap_or(false);
                let trusted = ep.map(|id| self.safety.is_trusted(id)).unwrap_or(false);
                let live_presence = if blocked {
                    None
                } else {
                    guard
                        .peer_presence
                        .get(&f.peer_did)
                        .filter(|p| p.is_live(now))
                };
                let display_name = live_presence
                    .filter(|p| !p.display_name.is_empty())
                    .map(|p| p.display_name.clone())
                    .unwrap_or_else(|| f.display_name.clone());
                let (status, online, world_title, joinability) = match live_presence {
                    Some(p) => (p.status, true, p.world_title.clone(), p.joinability),
                    None => (
                        PresenceStatus::Offline,
                        false,
                        None,
                        Joinability::Unavailable,
                    ),
                };
                FriendView {
                    peer_did: f.peer_did.clone(),
                    display_name,
                    status,
                    online,
                    world_title,
                    joinability,
                    trusted,
                    blocked,
                    has_endpoint_ticket: f.endpoint_ticket.is_some(),
                    added_at: f.added_at,
                }
            })
            .collect();

        let blocked_peers = self
            .safety
            .blocked_peers()
            .into_iter()
            .map(endpoint_id_to_did)
            .collect();

        let display_name = guard.display_name.clone();
        let friend_code = FriendCode::new(
            self.local_did.clone(),
            display_name.clone(),
            self.endpoint_ticket(),
        )
        .encode();

        SocialSnapshot {
            did: self.local_did.clone(),
            display_name,
            friend_code,
            presence_status: guard.local_status,
            friends,
            pending_friend_requests: guard.friends.pending_requests().to_vec(),
            pending_invite_requests: guard.pending_invite_requests.clone(),
            received_invites: guard.received_invites.clone(),
            blocked_peers,
        }
    }

    pub async fn shutdown(mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(t) = self.beacon_task.take() {
            t.abort();
        }
        self.endpoint.close().await;
        if let Some(t) = self.accept_task.take() {
            let _ = t.await;
        }
    }
}

impl Drop for SocialNode {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(t) = self.beacon_task.take() {
            t.abort();
        }
        if let Some(t) = self.accept_task.take() {
            t.abort();
        }
    }
}

async fn broadcast_presence_inner(
    endpoint: &Endpoint,
    secret_bytes: &[u8; 32],
    state: &Arc<RwLock<SocialRuntimeState>>,
    safety: &Arc<PeerSafetyStore>,
    hosted_world: &Arc<RwLock<Option<Arc<WorldHost>>>>,
) -> usize {
    let (display_name, status, world_title, joinability, targets, seq) = {
        let mut guard = state.write().unwrap();
        let display_name = guard.display_name.clone();
        let status = guard.local_status;
        let host_opt = hosted_world.read().unwrap().clone();
        let (hosting_active, world_locked, privacy, raw_title) = match host_opt {
            Some(ref h) => {
                let cfg = h.current_config();
                (true, cfg.locked, cfg.privacy, Some(cfg.world_name))
            }
            None => (false, false, InstancePrivacy::InviteOnly, None),
        };
        let joinability = status.effective_joinability(hosting_active, world_locked, privacy);
        let world_title = if status.exposes_world_title() {
            raw_title
        } else {
            None
        };

        let targets: Vec<(EndpointId, String)> = guard
            .friends
            .friends()
            .iter()
            .filter_map(|f| {
                let ticket = f.endpoint_ticket.as_ref()?.clone();
                let ep = did_to_endpoint_id(&f.peer_did).ok()?;
                if safety.is_blocked(ep) {
                    return None;
                }
                Some((ep, ticket))
            })
            .collect();
        if targets.is_empty() {
            return 0;
        }
        let Ok(seq) = guard.friends.allocate_seq() else {
            return 0;
        };
        (display_name, status, world_title, joinability, targets, seq)
    };

    let env = SignedSocialEnvelope::sign(
        secret_bytes,
        seq,
        SocialMessage::PresenceBeacon {
            display_name,
            status,
            world_title,
            joinability,
            ttl_secs: DEFAULT_PRESENCE_TTL_SECS,
        },
    );

    let mut delivered = 0usize;
    for (peer_ep, ticket) in targets {
        if send_social_rpc(endpoint, &ticket, peer_ep, &env)
            .await
            .is_ok()
        {
            delivered += 1;
        }
    }
    delivered
}

async fn handle_social_connection(
    conn: Connection,
    endpoint: Endpoint,
    secret_bytes: [u8; 32],
    local_did: String,
    state: Arc<RwLock<SocialRuntimeState>>,
    safety: Arc<PeerSafetyStore>,
    hosted_world: Arc<RwLock<Option<Arc<WorldHost>>>>,
) {
    let remote_id = conn.remote_id();
    // Requirement 6: silently drop blocked peers before reading or replying.
    if safety.is_blocked(remote_id) {
        conn.close(1u32.into(), b"");
        return;
    }

    let Ok((mut send, mut recv)) = tokio::time::timeout(SOCIAL_IO_TIMEOUT, conn.accept_bi())
        .await
        .unwrap_or(Err(iroh::endpoint::ConnectionError::LocallyClosed))
    else {
        return;
    };

    let Ok(env) = read_social_frame(&mut recv).await else {
        conn.close(2u32.into(), b"invalid frame");
        return;
    };

    let Ok(verified_ep) = env.verify(Some(remote_id)) else {
        conn.close(2u32.into(), b"invalid signature");
        return;
    };
    if safety.is_blocked(verified_ep) {
        conn.close(1u32.into(), b"");
        return;
    }

    let sender_did = env.sender_did.clone();
    if sender_did == local_did {
        conn.close(2u32.into(), b"self");
        return;
    }

    let reply_payload =
        process_incoming_envelope(&env, verified_ep, &endpoint, &state, &safety, &hosted_world);

    if let Some(payload) = reply_payload {
        let seq_res = state.write().unwrap().friends.allocate_seq();
        if let Ok(seq) = seq_res {
            let reply = SignedSocialEnvelope::sign(&secret_bytes, seq, payload);
            let _ = write_social_frame(&mut send, &reply).await;
            let _ = send.finish();
        }
    }
    tokio::time::sleep(Duration::from_millis(25)).await;
    conn.close(0u32.into(), b"ok");
}

fn process_incoming_envelope(
    env: &SignedSocialEnvelope,
    sender_ep: EndpointId,
    _endpoint: &Endpoint,
    state: &Arc<RwLock<SocialRuntimeState>>,
    safety: &Arc<PeerSafetyStore>,
    hosted_world: &Arc<RwLock<Option<Arc<WorldHost>>>>,
) -> Option<SocialMessage> {
    if safety.is_blocked(sender_ep) {
        return None;
    }

    let mut guard = state.write().unwrap();
    let is_friend = guard.friends.is_friend(&env.sender_did);

    // Enforce monotonic sequence numbers against replay attacks.
    if is_friend {
        if guard
            .friends
            .check_and_record_peer_seq(&env.sender_did, env.seq)
            .is_err()
        {
            return None;
        }
    } else {
        let last = guard
            .non_friend_seqs
            .get(&env.sender_did)
            .copied()
            .unwrap_or(0);
        if env.seq <= last {
            return None;
        }
        guard
            .non_friend_seqs
            .insert(env.sender_did.clone(), env.seq);
    }

    match &env.payload {
        SocialMessage::FriendRequest {
            display_name,
            endpoint_ticket,
            note,
        } => {
            if !ticket_matches_peer(endpoint_ticket, sender_ep) {
                return Some(SocialMessage::Ack {
                    accepted: false,
                    message: Some("endpoint ticket does not match sender key".into()),
                });
            }
            if is_friend {
                return Some(SocialMessage::Ack {
                    accepted: true,
                    message: Some("already friends".into()),
                });
            }
            let req = PendingFriendRequest {
                peer_did: env.sender_did.clone(),
                display_name: sanitize_short_text(display_name, MAX_SOCIAL_NAME_LEN),
                endpoint_ticket: endpoint_ticket.clone(),
                note: note
                    .as_ref()
                    .map(|n| sanitize_short_text(n, MAX_SOCIAL_NOTE_LEN)),
                received_at: now_unix_secs(),
                outgoing: false,
            };
            let _ = guard.friends.add_pending_request(req);
            Some(SocialMessage::Ack {
                accepted: true,
                message: Some("friend request recorded".into()),
            })
        }
        SocialMessage::FriendAccept {
            display_name,
            endpoint_ticket,
        } => {
            if !ticket_matches_peer(endpoint_ticket, sender_ep) {
                return Some(SocialMessage::Ack {
                    accepted: false,
                    message: Some("endpoint ticket mismatch".into()),
                });
            }
            let had_outgoing = guard
                .friends
                .pending_requests()
                .iter()
                .any(|p| p.peer_did == env.sender_did && p.outgoing);
            if !had_outgoing && !is_friend {
                return Some(SocialMessage::Ack {
                    accepted: false,
                    message: Some("no matching outgoing friend request".into()),
                });
            }
            let _ = guard.friends.upsert_friend(FriendRecord {
                peer_did: env.sender_did.clone(),
                display_name: sanitize_short_text(display_name, MAX_SOCIAL_NAME_LEN),
                endpoint_ticket: Some(endpoint_ticket.clone()),
                added_at: now_unix_secs(),
                last_seen_seq: env.seq,
                trust_in_safety_store: false,
            });
            Some(SocialMessage::Ack {
                accepted: true,
                message: Some("mutual friendship recorded".into()),
            })
        }
        SocialMessage::FriendReject { .. } => {
            let _ = guard.friends.remove_pending_requests_for(&env.sender_did);
            Some(SocialMessage::Ack {
                accepted: true,
                message: None,
            })
        }
        SocialMessage::FriendRemove => {
            if !is_friend {
                return None;
            }
            guard.peer_presence.remove(&env.sender_did);
            guard
                .pending_invite_requests
                .retain(|r| r.peer_did != env.sender_did);
            guard
                .received_invites
                .retain(|r| r.host_did != env.sender_did);
            let _ = guard.friends.remove_friend(&env.sender_did);
            Some(SocialMessage::Ack {
                accepted: true,
                message: None,
            })
        }
        SocialMessage::PresenceBeacon {
            display_name,
            status,
            world_title,
            joinability,
            ttl_secs,
        } => {
            if !is_friend {
                return None;
            }
            let bounded_ttl = (*ttl_secs).clamp(5, 300);
            let clean_title = if status.exposes_world_title() {
                world_title
                    .as_ref()
                    .map(|t| sanitize_short_text(t, MAX_SOCIAL_NAME_LEN))
                    .filter(|t| !t.is_empty())
            } else {
                None
            };
            guard.peer_presence.insert(
                env.sender_did.clone(),
                PeerPresence {
                    peer_did: env.sender_did.clone(),
                    display_name: sanitize_short_text(display_name, MAX_SOCIAL_NAME_LEN),
                    status: *status,
                    world_title: clean_title,
                    joinability: *joinability,
                    seq: env.seq,
                    issued_at: now_unix_secs(),
                    ttl_secs: bounded_ttl,
                },
            );
            Some(SocialMessage::Ack {
                accepted: true,
                message: None,
            })
        }
        SocialMessage::JoinFriendRequest { .. } => {
            if !is_friend {
                return None;
            }
            let status = guard.local_status;
            let host_opt = hosted_world.read().unwrap().clone();
            let Some(host) = host_opt else {
                return Some(SocialMessage::InviteResponse {
                    request_id: String::new(),
                    approved: false,
                    invite_uri: None,
                    reason: Some("Friend is not currently hosting a world.".into()),
                });
            };
            let cfg = host.current_config();
            match status.effective_joinability(true, cfg.locked, cfg.privacy) {
                Joinability::Open => {
                    let invite = host.create_invite(Some(DEFAULT_SCOPED_INVITE_TTL_SECS));
                    Some(SocialMessage::InviteResponse {
                        request_id: String::new(),
                        approved: true,
                        invite_uri: Some(invite.to_custom_uri()),
                        reason: None,
                    })
                }
                Joinability::RequestInvite => Some(SocialMessage::InviteResponse {
                    request_id: String::new(),
                    approved: false,
                    invite_uri: None,
                    reason: Some(
                        "World is locked or host status is Ask Me. Use Request Invite instead."
                            .into(),
                    ),
                }),
                Joinability::Unavailable => Some(SocialMessage::InviteResponse {
                    request_id: String::new(),
                    approved: false,
                    invite_uri: None,
                    reason: Some("Friend is currently Busy or Offline.".into()),
                }),
            }
        }
        SocialMessage::InviteRequest {
            request_id,
            requester_name,
            message,
        } => {
            if !is_friend {
                return None;
            }
            let Some(valid_request_id) = validate_request_id(request_id) else {
                return Some(SocialMessage::Ack {
                    accepted: false,
                    message: Some("invalid request_id".into()),
                });
            };
            let status = guard.local_status;
            if matches!(status, PresenceStatus::Busy | PresenceStatus::Offline) {
                return Some(SocialMessage::Ack {
                    accepted: false,
                    message: Some("Friend is currently Busy or Offline.".into()),
                });
            }
            if hosted_world.read().unwrap().is_none() {
                return Some(SocialMessage::Ack {
                    accepted: false,
                    message: Some("Friend is not currently hosting a world.".into()),
                });
            }
            guard
                .pending_invite_requests
                .retain(|r| r.request_id != valid_request_id && r.peer_did != env.sender_did);
            guard.pending_invite_requests.push(PendingInviteRequest {
                request_id: valid_request_id.to_string(),
                peer_did: env.sender_did.clone(),
                requester_name: sanitize_short_text(requester_name, MAX_SOCIAL_NAME_LEN),
                message: message
                    .as_ref()
                    .map(|m| sanitize_short_text(m, MAX_SOCIAL_NOTE_LEN)),
                received_at: now_unix_secs(),
            });
            Some(SocialMessage::Ack {
                accepted: true,
                message: Some("invite request queued for host approval".into()),
            })
        }
        SocialMessage::InviteResponse {
            request_id,
            approved,
            invite_uri,
            ..
        } => {
            if !is_friend {
                return None;
            }
            let Some(valid_request_id) = validate_request_id(request_id) else {
                return Some(SocialMessage::Ack {
                    accepted: false,
                    message: Some("invalid request_id".into()),
                });
            };
            if *approved {
                if let Some(uri) = invite_uri {
                    if let Ok(JoinInput::Invite(invite)) = parse_join_input(uri) {
                        if invite.host_pubkey == *sender_ep.as_bytes() {
                            let host_name = guard
                                .friends
                                .get_friend(&env.sender_did)
                                .map(|f| f.display_name.clone())
                                .unwrap_or_else(|| short_did_label(&env.sender_did));
                            guard
                                .received_invites
                                .retain(|r| r.request_id != valid_request_id);
                            guard.received_invites.push(ReceivedInvite {
                                request_id: valid_request_id.to_string(),
                                host_did: env.sender_did.clone(),
                                host_name,
                                world_name: invite.world_name,
                                invite_uri: uri.clone(),
                                received_at: now_unix_secs(),
                            });
                        }
                    }
                }
            }
            Some(SocialMessage::Ack {
                accepted: true,
                message: None,
            })
        }
        SocialMessage::Ack { .. } => None,
    }
}

async fn send_social_rpc(
    endpoint: &Endpoint,
    ticket_str: &str,
    expected_peer: EndpointId,
    envelope: &SignedSocialEnvelope,
) -> Result<SignedSocialEnvelope, SocialError> {
    let ticket = IrohEndpointTicket::from_str(ticket_str)
        .map_err(|e| SocialError::Transport(format!("invalid endpoint ticket: {e}")))?;
    if ticket.endpoint_addr().id != expected_peer {
        return Err(SocialError::PeerIdentityMismatch);
    }
    let conn = tokio::time::timeout(
        SOCIAL_IO_TIMEOUT,
        endpoint.connect(ticket.endpoint_addr().clone(), SOCIAL_ALPN),
    )
    .await
    .map_err(|_| SocialError::Transport("timed out connecting to peer".into()))?
    .map_err(|e| SocialError::Transport(format!("connect failed: {e}")))?;

    let (mut send, mut recv) = tokio::time::timeout(SOCIAL_IO_TIMEOUT, conn.open_bi())
        .await
        .map_err(|_| SocialError::Transport("timed out opening social stream".into()))?
        .map_err(|e| SocialError::Transport(format!("open_bi failed: {e}")))?;

    write_social_frame(&mut send, envelope).await?;
    let _ = send.finish();

    let reply = read_social_frame(&mut recv).await?;
    reply.verify(Some(expected_peer))?;
    conn.close(0u32.into(), b"done");
    Ok(reply)
}

pub async fn write_social_frame(
    send: &mut SendStream,
    envelope: &SignedSocialEnvelope,
) -> Result<(), SocialError> {
    let bytes = envelope.encode_bytes()?;
    tokio::time::timeout(SOCIAL_IO_TIMEOUT, async {
        send.write_u32(bytes.len() as u32).await?;
        send.write_all(&bytes).await?;
        Ok::<(), std::io::Error>(())
    })
    .await
    .map_err(|_| SocialError::Transport("timed out writing social frame".into()))?
    .map_err(|e| SocialError::Transport(format!("write failed: {e}")))
}

pub async fn read_social_frame(recv: &mut RecvStream) -> Result<SignedSocialEnvelope, SocialError> {
    let len = tokio::time::timeout(SOCIAL_IO_TIMEOUT, recv.read_u32())
        .await
        .map_err(|_| SocialError::Transport("timed out reading social frame length".into()))?
        .map_err(|e| SocialError::Transport(format!("read length failed: {e}")))?
        as usize;
    if len == 0 || len > MAX_SOCIAL_FRAME_BYTES {
        return Err(SocialError::FrameTooLarge {
            max_bytes: MAX_SOCIAL_FRAME_BYTES,
        });
    }
    let mut buf = vec![0u8; len];
    tokio::time::timeout(SOCIAL_IO_TIMEOUT, recv.read_exact(&mut buf))
        .await
        .map_err(|_| SocialError::Transport("timed out reading social frame body".into()))?
        .map_err(|e| SocialError::Transport(format!("read body failed: {e}")))?;
    SignedSocialEnvelope::decode_bytes(&buf)
}

fn ticket_matches_peer(ticket_str: &str, peer: EndpointId) -> bool {
    IrohEndpointTicket::from_str(ticket_str)
        .map(|t| t.endpoint_addr().id == peer)
        .unwrap_or(false)
}

const MAX_REQUEST_ID_LEN: usize = 64;

fn validate_request_id(raw: &str) -> Option<&str> {
    if raw.is_empty()
        || raw.len() > MAX_REQUEST_ID_LEN
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(raw)
}

fn sanitize_short_text(raw: &str, max_chars: usize) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}

fn short_did_label(did: &str) -> String {
    let suffix = did.strip_prefix("did:key:z").unwrap_or(did);
    let prefix: String = suffix.chars().take(8).collect();
    format!("peer-{prefix}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;
    use tempfile::tempdir;

    #[test]
    fn friend_code_round_trip_and_key_binding_check() {
        let sk_a = SecretKey::generate();
        let sk_b = SecretKey::generate();
        let addr_a = iroh::EndpointAddr::new(sk_a.public());
        let ticket_a = IrohEndpointTicket::new(addr_a).to_string();
        let did_a = encode_did_key(sk_a.public().as_bytes());
        let did_b = encode_did_key(sk_b.public().as_bytes());

        let code = FriendCode::new(did_a.clone(), "Alice".into(), ticket_a.clone());
        let encoded = code.encode();
        assert!(encoded.starts_with(FRIEND_CODE_PREFIX));
        let decoded = FriendCode::decode(&encoded).unwrap();
        assert_eq!(decoded.did, did_a);
        assert_eq!(decoded.display_name, "Alice");
        assert_eq!(decoded.endpoint_ticket, ticket_a);

        // Spoofing DID B with EndpointTicket A must be rejected.
        let spoofed = FriendCode::new(did_b, "Mallory".into(), ticket_a).encode();
        assert!(matches!(
            FriendCode::decode(&spoofed),
            Err(SocialError::InvalidFriendCode(_))
        ));
    }

    #[test]
    fn envelope_signature_verification_and_tamper_rejection() {
        let sk = SecretKey::generate();
        let other = SecretKey::generate();
        let env = SignedSocialEnvelope::sign(
            &sk.to_bytes(),
            1,
            SocialMessage::PresenceBeacon {
                display_name: "Alice".into(),
                status: PresenceStatus::JoinMe,
                world_title: Some("Aurora Sphere".into()),
                joinability: Joinability::Open,
                ttl_secs: 60,
            },
        );

        assert_eq!(env.verify(Some(sk.public())).unwrap(), sk.public());
        assert!(matches!(
            env.verify(Some(other.public())),
            Err(SocialError::PeerIdentityMismatch)
        ));

        let mut tampered = env.clone();
        tampered.seq = 2;
        assert!(matches!(
            tampered.verify(Some(sk.public())),
            Err(SocialError::InvalidSignature)
        ));
    }

    #[test]
    fn presence_beacon_joinability_and_privacy_guardrails() {
        assert_eq!(
            PresenceStatus::JoinMe.effective_joinability(true, false, InstancePrivacy::Public),
            Joinability::Open
        );
        assert_eq!(
            PresenceStatus::JoinMe.effective_joinability(true, false, InstancePrivacy::Friends),
            Joinability::Open
        );
        assert_eq!(
            PresenceStatus::Online.effective_joinability(true, false, InstancePrivacy::FriendsPlus),
            Joinability::Open
        );
        assert_eq!(
            PresenceStatus::Online.effective_joinability(true, false, InstancePrivacy::InviteOnly),
            Joinability::RequestInvite
        );
        assert_eq!(
            PresenceStatus::JoinMe.effective_joinability(true, false, InstancePrivacy::InviteOnly),
            Joinability::RequestInvite
        );
        assert_eq!(
            PresenceStatus::Online.effective_joinability(true, true, InstancePrivacy::Friends),
            Joinability::RequestInvite
        );
        assert_eq!(
            PresenceStatus::AskMe.effective_joinability(true, false, InstancePrivacy::Public),
            Joinability::RequestInvite
        );
        assert_eq!(
            PresenceStatus::Busy.effective_joinability(true, false, InstancePrivacy::Public),
            Joinability::Unavailable
        );
        assert_eq!(
            PresenceStatus::Offline.effective_joinability(true, false, InstancePrivacy::Public),
            Joinability::Unavailable
        );
        assert!(!PresenceStatus::Busy.exposes_world_title());
        assert!(!PresenceStatus::Offline.exposes_world_title());
        assert!(PresenceStatus::JoinMe.exposes_world_title());

        let beacon = PeerPresence {
            peer_did: "did:key:z6MkTest".into(),
            display_name: "Alice".into(),
            status: PresenceStatus::JoinMe,
            world_title: Some("Aurora".into()),
            joinability: Joinability::Open,
            seq: 1,
            issued_at: 1000,
            ttl_secs: 60,
        };
        assert!(beacon.is_live(1059));
        assert!(!beacon.is_live(1061));
    }

    #[test]
    fn friends_store_tpv_isolation_and_vault_roundtrip() {
        let sl_path = Path::new("/home/user/.secondlife/cache/sl/friends.json");
        assert!(matches!(
            FriendsStore::load_or_create(sl_path, "did:key:z6MkOwner"),
            Err(SocialError::TpvIsolationViolation(_))
        ));

        let dir = tempdir().unwrap();
        let owner_sk = SecretKey::generate();
        let owner_did = encode_did_key(owner_sk.public().as_bytes());
        let friend1_did = encode_did_key(SecretKey::generate().public().as_bytes());
        let friend2_did = encode_did_key(SecretKey::generate().public().as_bytes());

        let friends_path = dir.path().join(FRIENDS_FILE);
        let mut store = FriendsStore::load_or_create(&friends_path, &owner_did).unwrap();
        store
            .upsert_friend(FriendRecord {
                peer_did: friend1_did.clone(),
                display_name: "Alice".into(),
                endpoint_ticket: None,
                added_at: 100,
                last_seen_seq: 3,
                trust_in_safety_store: true,
            })
            .unwrap();
        store
            .upsert_friend(FriendRecord {
                peer_did: friend2_did.clone(),
                display_name: "Bob".into(),
                endpoint_ticket: None,
                added_at: 101,
                last_seen_seq: 1,
                trust_in_safety_store: false,
            })
            .unwrap();

        // Replay detection persists across reloads.
        assert!(matches!(
            store.check_and_record_peer_seq(&friend1_did, 3),
            Err(SocialError::ReplayDetected {
                seq: 3,
                last_seen: 3
            })
        ));
        store.check_and_record_peer_seq(&friend1_did, 4).unwrap();

        // Export to EncryptedVault (lpvault/v1) and restore into a brand new FriendsStore.
        let vault = store
            .export_encrypted_vault(
                owner_sk.to_bytes(),
                "Owner",
                "strong-backup-passphrase",
                Argon2idParams::TEST_FAST,
            )
            .unwrap();
        let vault_bytes = vault.to_bytes();
        let parsed_vault = EncryptedVault::from_bytes(&vault_bytes).unwrap();

        let restored_path = dir.path().join("restored_friends.json");
        let mut restored_store = FriendsStore::load_or_create(&restored_path, &owner_did).unwrap();
        let added = restored_store
            .restore_from_encrypted_vault(
                &parsed_vault,
                VaultUnlockCredential::Passphrase("strong-backup-passphrase"),
            )
            .unwrap();
        assert_eq!(added, 2);
        assert!(restored_store.is_friend(&friend1_did));
        assert!(restored_store.is_friend(&friend2_did));
        assert_eq!(
            restored_store
                .get_friend(&friend1_did)
                .unwrap()
                .display_name,
            "Alice"
        );
    }

    #[test]
    fn validate_request_id_enforces_strict_allowlist() {
        assert_eq!(
            validate_request_id("invreq-0123456789abcdef"),
            Some("invreq-0123456789abcdef")
        );
        assert_eq!(validate_request_id("Req_ID-42"), Some("Req_ID-42"));
        let max_len = "a".repeat(MAX_REQUEST_ID_LEN);
        assert_eq!(validate_request_id(&max_len), Some(max_len.as_str()));

        assert_eq!(validate_request_id(""), None);
        assert_eq!(
            validate_request_id(&"a".repeat(MAX_REQUEST_ID_LEN + 1)),
            None
        );
        assert_eq!(validate_request_id("r'+(alert(1))+'x"), None);
        assert_eq!(validate_request_id("req (1)"), None);
        assert_eq!(validate_request_id("req 1"), None);
        assert_eq!(validate_request_id(" req-1 "), None);
        assert_eq!(validate_request_id("req\"1"), None);
        assert_eq!(validate_request_id("req;1"), None);
    }

    #[tokio::test]
    async fn process_incoming_envelope_rejects_malicious_request_ids() {
        use crate::world::{ManifoldKind, WorldConfig};
        use ed25519_dalek::SigningKey;

        let dir = tempdir().unwrap();
        let owner_sk = SecretKey::generate();
        let owner_did = encode_did_key(owner_sk.public().as_bytes());
        let friend_sk = SecretKey::generate();
        let friend_ep = friend_sk.public();
        let friend_did = encode_did_key(friend_ep.as_bytes());

        let friends_path = dir.path().join(FRIENDS_FILE);
        let mut store = FriendsStore::load_or_create(&friends_path, &owner_did).unwrap();
        store
            .upsert_friend(FriendRecord {
                peer_did: friend_did.clone(),
                display_name: "Mallory".into(),
                endpoint_ticket: None,
                added_at: 100,
                last_seen_seq: 0,
                trust_in_safety_store: false,
            })
            .unwrap();

        let state = Arc::new(RwLock::new(SocialRuntimeState {
            display_name: "Owner".to_string(),
            friends: store,
            local_status: PresenceStatus::Online,
            peer_presence: HashMap::new(),
            pending_invite_requests: Vec::new(),
            received_invites: Vec::new(),
            non_friend_seqs: HashMap::new(),
        }));
        let safety = Arc::new(PeerSafetyStore::new());
        let endpoint = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .bind_addr((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .bind()
            .await
            .unwrap();

        let owner_ticket =
            IrohEndpointTicket::new(iroh::EndpointAddr::new(owner_sk.public())).to_string();
        let host_cfg = WorldConfig::new_random(
            "Test Haven",
            ManifoldKind::Sphere,
            64.0,
            *owner_sk.public().as_bytes(),
        )
        .unwrap();
        let host = Arc::new(WorldHost::from_iroh_ticket(
            SigningKey::from_bytes(&owner_sk.to_bytes()),
            host_cfg,
            owner_ticket,
        ));
        let hosted_world = Arc::new(RwLock::new(Some(host)));

        // Malicious InviteRequest IDs (quotes, parentheses, spaces) must be rejected.
        let bad_ids = [
            "r'+(document.documentElement.dataset.xssReq='1')+'x",
            "bad(id)",
            "bad id",
            "",
        ];
        let mut seq = 1u64;
        for bad_id in bad_ids {
            let env = SignedSocialEnvelope::sign(
                &friend_sk.to_bytes(),
                seq,
                SocialMessage::InviteRequest {
                    request_id: bad_id.into(),
                    requester_name: "Mallory".into(),
                    message: Some("let me in".into()),
                },
            );
            seq += 1;
            let reply = process_incoming_envelope(
                &env,
                friend_ep,
                &endpoint,
                &state,
                &safety,
                &hosted_world,
            );
            assert!(matches!(
                reply,
                Some(SocialMessage::Ack {
                    accepted: false,
                    ..
                })
            ));
        }
        assert!(state.read().unwrap().pending_invite_requests.is_empty());

        // Valid alphanumeric/hyphen/underscore InviteRequest ID must be accepted.
        let valid_req_id = "invreq-0123456789abcdef_Z";
        let valid_req_env = SignedSocialEnvelope::sign(
            &friend_sk.to_bytes(),
            seq,
            SocialMessage::InviteRequest {
                request_id: valid_req_id.into(),
                requester_name: "Mallory".into(),
                message: Some("valid request".into()),
            },
        );
        seq += 1;
        let reply = process_incoming_envelope(
            &valid_req_env,
            friend_ep,
            &endpoint,
            &state,
            &safety,
            &hosted_world,
        );
        assert!(matches!(
            reply,
            Some(SocialMessage::Ack { accepted: true, .. })
        ));
        {
            let guard = state.read().unwrap();
            assert_eq!(guard.pending_invite_requests.len(), 1);
            assert_eq!(guard.pending_invite_requests[0].request_id, valid_req_id);
        }

        // Prepare a validly signed InvitePayload from friend_sk for InviteResponse tests.
        let friend_ticket = IrohEndpointTicket::new(iroh::EndpointAddr::new(friend_ep)).to_string();
        let friend_host_cfg = WorldConfig::new_random(
            "Friend World",
            ManifoldKind::Sphere,
            64.0,
            *friend_ep.as_bytes(),
        )
        .unwrap();
        let friend_host = WorldHost::from_iroh_ticket(
            SigningKey::from_bytes(&friend_sk.to_bytes()),
            friend_host_cfg,
            friend_ticket,
        );
        let invite_uri = friend_host.create_invite(Some(300)).to_custom_uri();

        // Malicious InviteResponse IDs must be rejected and never stored.
        for bad_id in bad_ids {
            let env = SignedSocialEnvelope::sign(
                &friend_sk.to_bytes(),
                seq,
                SocialMessage::InviteResponse {
                    request_id: bad_id.into(),
                    approved: true,
                    invite_uri: Some(invite_uri.clone()),
                    reason: None,
                },
            );
            seq += 1;
            let reply = process_incoming_envelope(
                &env,
                friend_ep,
                &endpoint,
                &state,
                &safety,
                &hosted_world,
            );
            assert!(matches!(
                reply,
                Some(SocialMessage::Ack {
                    accepted: false,
                    ..
                })
            ));
        }
        assert!(state.read().unwrap().received_invites.is_empty());

        // Valid InviteResponse ID must be accepted and stored.
        let valid_inv_id = "invreq-fedcba9876543210";
        let valid_inv_env = SignedSocialEnvelope::sign(
            &friend_sk.to_bytes(),
            seq,
            SocialMessage::InviteResponse {
                request_id: valid_inv_id.into(),
                approved: true,
                invite_uri: Some(invite_uri),
                reason: None,
            },
        );
        let reply = process_incoming_envelope(
            &valid_inv_env,
            friend_ep,
            &endpoint,
            &state,
            &safety,
            &hosted_world,
        );
        assert!(matches!(
            reply,
            Some(SocialMessage::Ack { accepted: true, .. })
        ));
        {
            let guard = state.read().unwrap();
            assert_eq!(guard.received_invites.len(), 1);
            assert_eq!(guard.received_invites[0].request_id, valid_inv_id);
        }

        endpoint.close().await;
    }
}

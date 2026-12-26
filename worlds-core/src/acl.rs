use std::collections::BTreeMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use iroh::{EndpointId, SecretKey, Signature};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Parcel and world permission bitflags re-exported under canonical `acl`.
pub mod permissions {
    pub use crate::permissions::*;
}

const CAPABILITY_DOMAIN: &[u8] = b"linkpoint-worlds:capability-token:v1";

/// Role assigned to a peer in a personal world's host-owned ACL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Role {
    /// World host with full write, ACL management, and checkpoint restore authority.
    Owner,
    /// Trusted collaborator authorized via a host-signed `CapabilityToken` to mutate
    /// `scene` and `terrain`, but never `acl`.
    Builder,
    /// Default read-only role for new joiners. Can explore and send avatar position
    /// datagrams, but cannot mutate persistent CRDT world state.
    Visitor,
}

impl Role {
    /// Plain-language UI label surfaced to users (`Host`, `Builder`, `Visitor`).
    pub fn display_label(self) -> &'static str {
        match self {
            Role::Owner => "Host",
            Role::Builder => "Builder",
            Role::Visitor => "Visitor",
        }
    }

    /// Canonical string stored inside the `acl` LoroMap.
    pub fn as_crdt_str(self) -> &'static str {
        match self {
            Role::Owner => "Owner",
            Role::Builder => "Builder",
            Role::Visitor => "Visitor",
        }
    }

    /// Parse role from the `acl` LoroMap string value. Unknown values default to `Visitor`.
    pub fn from_crdt_str(s: &str) -> Self {
        match s {
            "Owner" => Role::Owner,
            "Builder" => Role::Builder,
            _ => Role::Visitor,
        }
    }

    /// Whether this role is allowed to write to `scene` / `terrain`.
    pub fn can_write(self) -> bool {
        matches!(self, Role::Owner | Role::Builder)
    }

    /// Whether this role can mutate the `acl` map or restore checkpoints.
    pub fn is_owner(self) -> bool {
        matches!(self, Role::Owner)
    }

    /// Plain-language status message suitable for HUD badges and CLI banners.
    pub fn status_message(self) -> &'static str {
        match self {
            Role::Owner => "Host — Full build, moderation, and checkpoint controls enabled.",
            Role::Builder => "Builder — You can sculpt terrain and place objects in this world.",
            Role::Visitor => {
                "View-only mode (Visitor) — You are exploring in view-only mode. Ask the Host for Builder access to edit."
            }
        }
    }

    /// Plain-language feedback shown when a read-only visitor attempts an edit.
    pub fn read_only_edit_feedback(self) -> &'static str {
        match self {
            Role::Visitor => {
                "You are exploring in view-only mode (Visitor). Terrain sculpting and object placement are disabled until the Host grants Builder access."
            }
            Role::Builder => "Builder access is active.",
            Role::Owner => "Host access is active.",
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_label())
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TokenError {
    #[error("capability token issuer {actual} does not match world host {expected}")]
    WrongIssuer {
        expected: EndpointId,
        actual: EndpointId,
    },
    #[error("capability token grantee {actual} does not match author {expected}")]
    WrongGrantee {
        expected: EndpointId,
        actual: EndpointId,
    },
    #[error("capability token signature verification failed")]
    InvalidSignature,
    #[error("capability token epoch {token_epoch} is revoked (current epoch is {min_epoch})")]
    RevokedEpoch { token_epoch: u64, min_epoch: u64 },
    #[error("capability token expired at {expires_at} (now is {now})")]
    Expired { expires_at: u64, now: u64 },
    #[error("capability token grants non-writable role {role}")]
    InsufficientRole { role: Role },
}

/// Host-signed Ed25519 capability token authorizing a specific `EndpointId` to build
/// at or above a given `acl_epoch` until `expires_at_unix_secs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityToken {
    pub host_id: EndpointId,
    pub grantee_id: EndpointId,
    pub role: Role,
    pub acl_epoch: u64,
    pub expires_at_unix_secs: u64,
    pub signature: Signature,
}

impl CapabilityToken {
    /// Build canonical domain-separated bytes signed by the host's Ed25519 key.
    pub fn signing_bytes(
        host_id: &EndpointId,
        grantee_id: &EndpointId,
        role: Role,
        acl_epoch: u64,
        expires_at_unix_secs: u64,
    ) -> Vec<u8> {
        let mut buf = Vec::with_capacity(CAPABILITY_DOMAIN.len() + 32 + 32 + 1 + 8 + 8);
        buf.extend_from_slice(CAPABILITY_DOMAIN);
        buf.extend_from_slice(host_id.as_bytes());
        buf.extend_from_slice(grantee_id.as_bytes());
        let role_tag = match role {
            Role::Owner => 0u8,
            Role::Builder => 1u8,
            Role::Visitor => 2u8,
        };
        buf.push(role_tag);
        buf.extend_from_slice(&acl_epoch.to_le_bytes());
        buf.extend_from_slice(&expires_at_unix_secs.to_le_bytes());
        buf
    }

    /// Issue a new host-signed capability token bound to `grantee_id`.
    pub fn issue(
        host_secret: &SecretKey,
        grantee_id: EndpointId,
        role: Role,
        acl_epoch: u64,
        expires_at_unix_secs: u64,
    ) -> Self {
        let host_id = host_secret.public();
        let payload =
            Self::signing_bytes(&host_id, &grantee_id, role, acl_epoch, expires_at_unix_secs);
        let signature = host_secret.sign(&payload);
        Self {
            host_id,
            grantee_id,
            role,
            acl_epoch,
            expires_at_unix_secs,
            signature,
        }
    }

    /// Verify token issuer, grantee binding, Ed25519 signature, revocation epoch, expiry, and role.
    pub fn verify(
        &self,
        expected_host_id: &EndpointId,
        expected_grantee_id: &EndpointId,
        min_acl_epoch: u64,
        now_unix_secs: u64,
    ) -> Result<(), TokenError> {
        if &self.host_id != expected_host_id {
            return Err(TokenError::WrongIssuer {
                expected: *expected_host_id,
                actual: self.host_id,
            });
        }
        if &self.grantee_id != expected_grantee_id {
            return Err(TokenError::WrongGrantee {
                expected: *expected_grantee_id,
                actual: self.grantee_id,
            });
        }
        let payload = Self::signing_bytes(
            &self.host_id,
            &self.grantee_id,
            self.role,
            self.acl_epoch,
            self.expires_at_unix_secs,
        );
        self.host_id
            .verify(&payload, &self.signature)
            .map_err(|_| TokenError::InvalidSignature)?;

        if self.acl_epoch < min_acl_epoch {
            return Err(TokenError::RevokedEpoch {
                token_epoch: self.acl_epoch,
                min_epoch: min_acl_epoch,
            });
        }
        if now_unix_secs > self.expires_at_unix_secs {
            return Err(TokenError::Expired {
                expires_at: self.expires_at_unix_secs,
                now: now_unix_secs,
            });
        }
        if !self.role.can_write() {
            return Err(TokenError::InsufficientRole { role: self.role });
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>, postcard::Error> {
        postcard::to_allocvec(self)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, postcard::Error> {
        postcard::from_bytes(bytes)
    }
}

/// In-memory view of the host-owned `acl` LoroMap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AclState {
    pub host_id: EndpointId,
    pub acl_epoch: u64,
    pub roles: BTreeMap<EndpointId, Role>,
}

impl AclState {
    pub fn new(host_id: EndpointId) -> Self {
        let mut roles = BTreeMap::new();
        roles.insert(host_id, Role::Owner);
        Self {
            host_id,
            acl_epoch: 1,
            roles,
        }
    }

    /// Returns the assigned role for `peer_id`, defaulting to `Role::Visitor` (least privilege).
    pub fn role_of(&self, peer_id: &EndpointId) -> Role {
        if peer_id == &self.host_id {
            return Role::Owner;
        }
        self.roles.get(peer_id).copied().unwrap_or(Role::Visitor)
    }
}

/// Current UNIX timestamp in seconds.
pub fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

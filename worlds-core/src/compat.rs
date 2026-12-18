//! Versioned Linkpoint Compatibility Contract schemas (`SCHEMA_VERSION = 1`).
//!
//! Ported from the retired `linkpoint-core` crate into canonical `worlds-core`
//! so `Linkpoint-Android`, iOS, desktop, and XR clients share one exact contract
//! for DID-to-Linkpoint identity mappings, portable avatar manifests,
//! cryptographic inventory receipts, and `linkpoint://world/join?v=1&...` deep links.

use std::collections::HashSet;
use std::str::FromStr;

use iroh_tickets::endpoint::EndpointTicket;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::manifold::Manifold;

/// Current version of the Linkpoint Compatibility Contract schemas.
///
/// All wire/storage schemas carry an explicit `schema_version` field so older
/// `Linkpoint-Android` clients can safely detect and handle future protocol changes.
pub const SCHEMA_VERSION: u32 = 1;

/// Deep-link URI prefix for joining a Linkpoint World from `Linkpoint-Android`.
pub const DEEP_LINK_PREFIX: &str = "linkpoint://world/join?";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CompatError {
    #[error("unsupported schema_version {found} (supported: {SCHEMA_VERSION})")]
    UnsupportedSchemaVersion { found: u32 },
    #[error("invalid DID format: {0}")]
    InvalidDid(String),
    #[error("invalid BLAKE3 asset hash: {0}")]
    InvalidAssetHash(String),
    #[error("invalid EndpointTicket: {0}")]
    InvalidTicket(String),
    #[error("invalid deep link URI: {0}")]
    InvalidDeepLink(String),
    #[error("missing required field: {0}")]
    MissingField(&'static str),
}

fn validate_schema_version(v: u32) -> Result<(), CompatError> {
    if v != SCHEMA_VERSION {
        return Err(CompatError::UnsupportedSchemaVersion { found: v });
    }
    Ok(())
}

fn validate_did(did: &str) -> Result<(), CompatError> {
    if !did.starts_with("did:key:z") || did.len() < 16 {
        return Err(CompatError::InvalidDid(did.to_string()));
    }
    Ok(())
}

fn validate_blake3_hash(hash: &str) -> Result<(), CompatError> {
    let hex_part = hash
        .strip_prefix("blake3:")
        .ok_or_else(|| CompatError::InvalidAssetHash(hash.to_string()))?;
    if hex_part.len() != 64 || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CompatError::InvalidAssetHash(hash.to_string()));
    }
    Ok(())
}

/// Optional, user-authorized signed claim linking a Worlds `did:key` to a
/// `Linkpoint-Android` viewer account/avatar UUID.
///
/// TPV isolation rule: Second Life credentials never appear here; this claim
/// binds only public identifiers and is revocable at any time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkpointIdentityClaim {
    pub schema_version: u32,
    pub linkpoint_grid_key: String,
    pub linkpoint_avatar_uuid: String,
    pub display_name: String,
    pub issued_at_unix: u64,
    /// Hex-encoded Ed25519 signature over canonical claim fields by the `did:key`.
    pub signature_hex: String,
}

/// Versioned DID-to-Linkpoint identity mapping record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityMapping {
    pub schema_version: u32,
    /// Canonical Worlds decentralized identifier (`did:key:z...` from Ed25519 public key).
    pub did: String,
    /// Corresponding `iroh::EndpointId` string.
    pub iroh_endpoint_id: String,
    pub display_name: String,
    pub avatar_manifest_hash: Option<String>,
    pub linkpoint_claim: Option<LinkpointIdentityClaim>,
}

impl IdentityMapping {
    pub fn validate(&self) -> Result<(), CompatError> {
        validate_schema_version(self.schema_version)?;
        validate_did(&self.did)?;
        if self.iroh_endpoint_id.trim().is_empty() {
            return Err(CompatError::MissingField("iroh_endpoint_id"));
        }
        if self.display_name.trim().is_empty() {
            return Err(CompatError::MissingField("display_name"));
        }
        if let Some(hash) = &self.avatar_manifest_hash {
            validate_blake3_hash(hash)?;
        }
        if let Some(claim) = &self.linkpoint_claim {
            validate_schema_version(claim.schema_version)?;
            if claim.linkpoint_avatar_uuid.trim().is_empty() {
                return Err(CompatError::MissingField(
                    "linkpoint_claim.linkpoint_avatar_uuid",
                ));
            }
            if claim.signature_hex.trim().is_empty() {
                return Err(CompatError::MissingField("linkpoint_claim.signature_hex"));
            }
        }
        Ok(())
    }
}

/// Rig profile for portable avatars across Filament and `Linkpoint-Android` shells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AvatarRigProfile {
    HumanoidGltf,
    Vrm1,
    CapsuleFallback,
}

/// Versioned portable avatar manifest referencing a content-addressed glTF/GLB asset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvatarManifest {
    pub schema_version: u32,
    pub owner_did: String,
    pub creator_did: String,
    /// BLAKE3 content hash (`blake3:<64-hex>`) of the `.glb` asset in `iroh-blobs`.
    pub glb_blake3: String,
    pub rig_profile: AvatarRigProfile,
    pub eye_height_meters: f32,
    /// Triangle count of LOD0 so Android clients can enforce mobile budgets.
    pub lod0_triangles: u32,
    pub creator_signature_hex: String,
}

impl AvatarManifest {
    pub fn validate(&self) -> Result<(), CompatError> {
        validate_schema_version(self.schema_version)?;
        validate_did(&self.owner_did)?;
        validate_did(&self.creator_did)?;
        validate_blake3_hash(&self.glb_blake3)?;
        if !self.eye_height_meters.is_finite() || self.eye_height_meters <= 0.1 {
            return Err(CompatError::MissingField("eye_height_meters"));
        }
        if self.creator_signature_hex.trim().is_empty() {
            return Err(CompatError::MissingField("creator_signature_hex"));
        }
        Ok(())
    }

    /// Parses and validates a JSON-encoded [`AvatarManifest`].
    pub fn from_json(json: &str) -> Result<Self, String> {
        let manifest: Self =
            serde_json::from_str(json).map_err(|e| format!("invalid AvatarManifest JSON: {e}"))?;
        manifest.validate().map_err(|e| e.to_string())?;
        Ok(manifest)
    }
}

impl AvatarRigProfile {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HumanoidGltf => "humanoid_gltf",
            Self::Vrm1 => "vrm1",
            Self::CapsuleFallback => "capsule_fallback",
        }
    }
}

/// Default client LOD0 triangle budget for custom avatars before falling back to `capsule_fallback`.
pub const DEFAULT_MAX_LOD0_TRIANGLES: u32 = 20_000;

/// Reason why the Avatar Safety Shield selected `capsule_fallback` for a peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AvatarFallbackReason {
    SafeMode,
    UntrustedPeer,
    MissingOrInvalidManifest,
    ManifestRequestsCapsuleFallback,
    TriangleBudgetExceeded {
        lod0_triangles: u32,
        max_triangles: u32,
    },
}

/// Resolved avatar rendering mode after applying `AvatarManifest` validation and
/// the Avatar Safety Shield.
#[derive(Debug, Clone, PartialEq)]
pub enum AvatarResolution {
    CustomRig {
        rig_profile: AvatarRigProfile,
        glb_blake3: String,
        eye_height_meters: f32,
        lod0_triangles: u32,
    },
    CapsuleFallback {
        reason: AvatarFallbackReason,
    },
}

impl AvatarResolution {
    pub const fn rig_profile(&self) -> AvatarRigProfile {
        match self {
            Self::CustomRig { rig_profile, .. } => *rig_profile,
            Self::CapsuleFallback { .. } => AvatarRigProfile::CapsuleFallback,
        }
    }
}

/// Local Avatar Safety Shield policy used by Godot 4, Android, and desktop clients
/// to enforce `lod0_triangles` budgets, Safe Mode, and trusted-peer rules without
/// restarting the active session.
#[derive(Debug, Clone)]
pub struct AvatarSafetyPolicy {
    pub max_lod0_triangles: u32,
    pub safe_mode: bool,
    trusted_peers: HashSet<String>,
}

impl Default for AvatarSafetyPolicy {
    fn default() -> Self {
        Self {
            max_lod0_triangles: DEFAULT_MAX_LOD0_TRIANGLES,
            safe_mode: false,
            trusted_peers: HashSet::new(),
        }
    }
}

impl AvatarSafetyPolicy {
    pub fn new(max_lod0_triangles: u32) -> Self {
        Self {
            max_lod0_triangles,
            ..Self::default()
        }
    }

    pub fn set_trusted(&mut self, peer_key: &str, trusted: bool) {
        if trusted {
            self.trusted_peers.insert(peer_key.to_string());
        } else {
            self.trusted_peers.remove(peer_key);
        }
    }

    pub fn is_trusted(&self, peer_key: &str) -> bool {
        self.trusted_peers.contains(peer_key)
    }

    /// Evaluates whether a peer's `AvatarManifest` can render its custom rig or must
    /// fall back to `capsule_fallback`.
    pub fn resolve_manifest(
        &self,
        peer_key: &str,
        manifest: Option<&AvatarManifest>,
        is_local: bool,
    ) -> AvatarResolution {
        let trusted = is_local || self.is_trusted(peer_key);
        if self.safe_mode && (!trusted || is_local) {
            return AvatarResolution::CapsuleFallback {
                reason: AvatarFallbackReason::SafeMode,
            };
        }
        if !trusted {
            return AvatarResolution::CapsuleFallback {
                reason: AvatarFallbackReason::UntrustedPeer,
            };
        }
        let Some(manifest) = manifest else {
            return AvatarResolution::CapsuleFallback {
                reason: AvatarFallbackReason::MissingOrInvalidManifest,
            };
        };
        if manifest.validate().is_err() {
            return AvatarResolution::CapsuleFallback {
                reason: AvatarFallbackReason::MissingOrInvalidManifest,
            };
        }
        if manifest.rig_profile == AvatarRigProfile::CapsuleFallback {
            return AvatarResolution::CapsuleFallback {
                reason: AvatarFallbackReason::ManifestRequestsCapsuleFallback,
            };
        }
        if manifest.lod0_triangles > self.max_lod0_triangles {
            return AvatarResolution::CapsuleFallback {
                reason: AvatarFallbackReason::TriangleBudgetExceeded {
                    lod0_triangles: manifest.lod0_triangles,
                    max_triangles: self.max_lod0_triangles,
                },
            };
        }
        AvatarResolution::CustomRig {
            rig_profile: manifest.rig_profile,
            glb_blake3: manifest.glb_blake3.clone(),
            eye_height_meters: manifest.eye_height_meters,
            lod0_triangles: manifest.lod0_triangles,
        }
    }

    /// Parses JSON and resolves the effective rig profile under the current safety policy.
    pub fn resolve_manifest_json(
        &self,
        peer_key: &str,
        manifest_json: &str,
        is_local: bool,
    ) -> AvatarResolution {
        match AvatarManifest::from_json(manifest_json) {
            Ok(manifest) => self.resolve_manifest(peer_key, Some(&manifest), is_local),
            Err(_) => {
                if self.safe_mode {
                    AvatarResolution::CapsuleFallback {
                        reason: AvatarFallbackReason::SafeMode,
                    }
                } else if !is_local && !self.is_trusted(peer_key) {
                    AvatarResolution::CapsuleFallback {
                        reason: AvatarFallbackReason::UntrustedPeer,
                    }
                } else {
                    AvatarResolution::CapsuleFallback {
                        reason: AvatarFallbackReason::MissingOrInvalidManifest,
                    }
                }
            }
        }
    }
}

/// Transfer / copy / modify rights on a federated UGC item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LicensePermissions {
    pub can_copy: bool,
    pub can_modify: bool,
    pub can_transfer: bool,
}

/// Versioned cryptographic ownership receipt for portable inventory items.
///
/// Second Life proprietary inventory is never represented here; every receipt
/// chains to a creator DID and BLAKE3 content hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InventoryReceipt {
    pub schema_version: u32,
    pub receipt_id: String,
    pub asset_blake3: String,
    pub creator_did: String,
    pub owner_did: String,
    pub issued_at_unix: u64,
    pub permissions: LicensePermissions,
    pub creator_signature_hex: String,
}

impl InventoryReceipt {
    pub fn validate(&self) -> Result<(), CompatError> {
        validate_schema_version(self.schema_version)?;
        if self.receipt_id.trim().is_empty() {
            return Err(CompatError::MissingField("receipt_id"));
        }
        validate_blake3_hash(&self.asset_blake3)?;
        validate_did(&self.creator_did)?;
        validate_did(&self.owner_did)?;
        if self.creator_signature_hex.trim().is_empty() {
            return Err(CompatError::MissingField("creator_signature_hex"));
        }
        Ok(())
    }
}

/// Versioned deep link wrapping an `iroh` `EndpointTicket` for `Linkpoint-Android`,
/// iOS, desktop, and XR clients.
///
/// URI format:
/// `linkpoint://world/join?v=1&ticket=<EndpointTicket>&world_id=<id>&manifold=<sphere|ring|flat>&name=<percent-encoded>`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldInviteLink {
    pub schema_version: u32,
    pub world_id: String,
    pub world_name: String,
    pub manifold: Manifold,
    pub ticket: String,
}

impl WorldInviteLink {
    pub fn new(
        world_id: impl Into<String>,
        world_name: impl Into<String>,
        manifold: Manifold,
        ticket: &EndpointTicket,
    ) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            world_id: world_id.into(),
            world_name: world_name.into(),
            manifold,
            ticket: ticket.to_string(),
        }
    }

    pub fn validate(&self) -> Result<(), CompatError> {
        validate_schema_version(self.schema_version)?;
        if self.world_id.trim().is_empty() {
            return Err(CompatError::MissingField("world_id"));
        }
        EndpointTicket::from_str(&self.ticket)
            .map_err(|e| CompatError::InvalidTicket(e.to_string()))?;
        Ok(())
    }

    pub fn to_deep_link_uri(&self) -> Result<String, CompatError> {
        self.validate()?;
        Ok(format!(
            "{DEEP_LINK_PREFIX}v={}&ticket={}&world_id={}&manifold={}&name={}",
            self.schema_version,
            percent_encode(&self.ticket),
            percent_encode(&self.world_id),
            self.manifold.as_str(),
            percent_encode(&self.world_name),
        ))
    }

    pub fn from_deep_link_uri(uri: &str) -> Result<Self, CompatError> {
        let query = uri
            .strip_prefix(DEEP_LINK_PREFIX)
            .ok_or_else(|| CompatError::InvalidDeepLink(uri.to_string()))?;

        let mut version: Option<u32> = None;
        let mut ticket: Option<String> = None;
        let mut world_id: Option<String> = None;
        let mut manifold = Manifold::Sphere;
        let mut world_name = String::new();

        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair
                .split_once('=')
                .ok_or_else(|| CompatError::InvalidDeepLink(uri.to_string()))?;
            let decoded =
                percent_decode(v).ok_or_else(|| CompatError::InvalidDeepLink(uri.to_string()))?;
            match k {
                "v" => {
                    let parsed = decoded
                        .parse::<u32>()
                        .map_err(|_| CompatError::InvalidDeepLink(uri.to_string()))?;
                    version = Some(parsed);
                }
                "ticket" => ticket = Some(decoded),
                "world_id" => world_id = Some(decoded),
                "manifold" => {
                    manifold = Manifold::parse(&decoded)
                        .ok_or_else(|| CompatError::InvalidDeepLink(uri.to_string()))?;
                }
                "name" => world_name = decoded,
                _ => {
                    // Forward-compatible: ignore unknown query parameters.
                }
            }
        }

        let schema_version = version.ok_or(CompatError::MissingField("v"))?;
        validate_schema_version(schema_version)?;

        let link = Self {
            schema_version,
            world_id: world_id.ok_or(CompatError::MissingField("world_id"))?,
            world_name,
            manifold,
            ticket: ticket.ok_or(CompatError::MissingField("ticket"))?,
        };
        link.validate()?;
        Ok(link)
    }

    pub fn parse_endpoint_ticket(&self) -> Result<EndpointTicket, CompatError> {
        EndpointTicket::from_str(&self.ticket)
            .map_err(|e| CompatError::InvalidTicket(e.to_string()))
    }
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_hash() -> String {
        format!("blake3:{}", "a".repeat(64))
    }

    #[test]
    fn validates_identity_mapping_and_rejects_bad_version() {
        let mut mapping = IdentityMapping {
            schema_version: SCHEMA_VERSION,
            did: "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK".into(),
            iroh_endpoint_id: "endpoint123".into(),
            display_name: "Kaleaon".into(),
            avatar_manifest_hash: Some(sample_hash()),
            linkpoint_claim: Some(LinkpointIdentityClaim {
                schema_version: SCHEMA_VERSION,
                linkpoint_grid_key: "agni".into(),
                linkpoint_avatar_uuid: "00000000-0000-0000-0000-000000000001".into(),
                display_name: "Kaleaon Resident".into(),
                issued_at_unix: 1_765_000_000,
                signature_hex: "deadbeef".into(),
            }),
        };
        assert!(mapping.validate().is_ok());

        mapping.schema_version = 99;
        assert_eq!(
            mapping.validate(),
            Err(CompatError::UnsupportedSchemaVersion { found: 99 })
        );
    }

    #[test]
    fn validates_avatar_manifest_and_inventory_receipt() {
        let avatar = AvatarManifest {
            schema_version: SCHEMA_VERSION,
            owner_did: "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK".into(),
            creator_did: "did:key:z6MkpTHR8VNsBxYAAWHut2Geadd9jSwuBV8xRoAnwWsdvktH".into(),
            glb_blake3: sample_hash(),
            rig_profile: AvatarRigProfile::HumanoidGltf,
            eye_height_meters: 1.62,
            lod0_triangles: 14_500,
            creator_signature_hex: "cafebabe".into(),
        };
        assert!(avatar.validate().is_ok());

        let receipt = InventoryReceipt {
            schema_version: SCHEMA_VERSION,
            receipt_id: "rcpt-001".into(),
            asset_blake3: sample_hash(),
            creator_did: avatar.creator_did.clone(),
            owner_did: avatar.owner_did.clone(),
            issued_at_unix: 1_765_000_000,
            permissions: LicensePermissions {
                can_copy: true,
                can_modify: false,
                can_transfer: true,
            },
            creator_signature_hex: "cafebabe".into(),
        };
        assert!(receipt.validate().is_ok());
    }

    #[test]
    fn avatar_safety_policy_enforces_trust_safe_mode_and_triangle_budget() {
        let light = AvatarManifest {
            schema_version: SCHEMA_VERSION,
            owner_did: "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK".into(),
            creator_did: "did:key:z6MkpTHR8VNsBxYAAWHut2Geadd9jSwuBV8xRoAnwWsdvktH".into(),
            glb_blake3: sample_hash(),
            rig_profile: AvatarRigProfile::HumanoidGltf,
            eye_height_meters: 1.65,
            lod0_triangles: 14_500,
            creator_signature_hex: "cafebabe".into(),
        };
        let heavy = AvatarManifest {
            lod0_triangles: 85_000,
            rig_profile: AvatarRigProfile::Vrm1,
            ..light.clone()
        };

        let mut policy = AvatarSafetyPolicy::new(20_000);
        let peer = "did:key:z6MkPeer1234567890";

        // Untrusted remote peer defaults to capsule_fallback.
        assert_eq!(
            policy.resolve_manifest(peer, Some(&light), false),
            AvatarResolution::CapsuleFallback {
                reason: AvatarFallbackReason::UntrustedPeer,
            }
        );

        // Trusting the peer allows the validated, within-budget manifest.
        policy.set_trusted(peer, true);
        assert_eq!(
            policy
                .resolve_manifest(peer, Some(&light), false)
                .rig_profile(),
            AvatarRigProfile::HumanoidGltf
        );

        // Over-budget manifest falls back to capsule_fallback.
        assert_eq!(
            policy.resolve_manifest(peer, Some(&heavy), false),
            AvatarResolution::CapsuleFallback {
                reason: AvatarFallbackReason::TriangleBudgetExceeded {
                    lod0_triangles: 85_000,
                    max_triangles: 20_000,
                },
            }
        );

        // Enabling Safe Mode immediately reverts local and untrusted avatars to capsule_fallback.
        policy.safe_mode = true;
        assert_eq!(
            policy.resolve_manifest(peer, Some(&light), true),
            AvatarResolution::CapsuleFallback {
                reason: AvatarFallbackReason::SafeMode,
            }
        );
        policy.set_trusted(peer, false);
        assert_eq!(
            policy.resolve_manifest(peer, Some(&light), false),
            AvatarResolution::CapsuleFallback {
                reason: AvatarFallbackReason::SafeMode,
            }
        );

        // Invalid JSON falls back safely.
        policy.safe_mode = false;
        policy.set_trusted(peer, true);
        assert_eq!(
            policy.resolve_manifest_json(peer, "{not-valid-json", false),
            AvatarResolution::CapsuleFallback {
                reason: AvatarFallbackReason::MissingOrInvalidManifest,
            }
        );
    }
}

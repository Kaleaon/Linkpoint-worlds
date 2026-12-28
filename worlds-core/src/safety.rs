use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::RwLock;

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use iroh::EndpointId;
use serde::{Deserialize, Serialize};

/// Format an Ed25519 `EndpointId` (32-byte public key) as `"ed25519:<base64url-unpadded>"`.
/// Matches `Ed25519ReportSigner.formatPublicKey` in `world-format`.
pub fn format_ed25519_key(peer: EndpointId) -> String {
    format!("ed25519:{}", URL_SAFE_NO_PAD.encode(peer.as_bytes()))
}

/// Parse an `"ed25519:<base64url-unpadded>"` key string back into an `EndpointId`.
pub fn parse_ed25519_key(formatted: &str) -> Result<EndpointId> {
    let raw_b64 = formatted
        .strip_prefix("ed25519:")
        .ok_or_else(|| anyhow!("key must start with 'ed25519:'"))?;
    let bytes = URL_SAFE_NO_PAD
        .decode(raw_b64)
        .context("invalid base64url in ed25519 key")?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| anyhow!("ed25519 key must be 32 bytes"))?;
    EndpointId::from_bytes(&arr).map_err(|e| anyhow!("invalid ed25519 public key: {e}"))
}

/// Per-peer avatar visibility override for the Avatar Safety Shield.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AvatarOverride {
    /// Explicitly allow rendering this peer's glTF avatar (unless Safe Mode is active for untrusted peers).
    ShowGltf,
    /// Force this peer to render as the safe capsule avatar.
    ForceCapsule,
}

/// Resolved rendering decision consumed by `PlanetRenderer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvatarRenderMode {
    /// Peer is locally blocked: drop datagrams and hide avatar completely.
    Hidden,
    /// Render safe capsule placeholder + nameplate (default for untrusted peers & Safe Mode).
    SafeCapsule,
    /// Render full B3 glTF avatar mesh.
    GltfAvatar,
}

#[derive(Debug, Default, Clone)]
struct PeerSafetyState {
    muted_peers: HashSet<EndpointId>,
    blocked_peers: HashSet<EndpointId>,
    trusted_peers: HashSet<EndpointId>,
    avatar_overrides: HashMap<EndpointId, AvatarOverride>,
    safe_mode: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedSafetyVault {
    version: u32,
    vault_namespace: String,
    muted_peers: Vec<String>,
    blocked_peers: Vec<String>,
    trusted_peers: Vec<String>,
    avatar_overrides: HashMap<String, AvatarOverride>,
    safe_mode: bool,
}

/// Thread-safe local peer safety store and Avatar Safety Shield state.
///
/// Persists strictly inside the segregated federated vault to preserve Second Life TPV isolation
/// (`docs/ARCHITECTURE.md` §4.3): never shares SL mute lists, credentials, or asset handles.
#[derive(Debug, Default)]
pub struct PeerSafetyStore {
    state: RwLock<PeerSafetyState>,
}

impl PeerSafetyStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mute_peer(&self, peer: EndpointId) {
        self.state.write().unwrap().muted_peers.insert(peer);
    }

    pub fn unmute_peer(&self, peer: EndpointId) {
        self.state.write().unwrap().muted_peers.remove(&peer);
    }

    pub fn is_muted(&self, peer: EndpointId) -> bool {
        self.state.read().unwrap().muted_peers.contains(&peer)
    }

    pub fn block_peer(&self, peer: EndpointId) {
        self.state.write().unwrap().blocked_peers.insert(peer);
    }

    pub fn unblock_peer(&self, peer: EndpointId) {
        self.state.write().unwrap().blocked_peers.remove(&peer);
    }

    pub fn is_blocked(&self, peer: EndpointId) -> bool {
        self.state.read().unwrap().blocked_peers.contains(&peer)
    }

    /// Checks whether an author key string (`"ed25519:..."` or raw hex/base32 `EndpointId` display)
    /// belongs to a locally blocked peer.
    pub fn is_blocked_key_str(&self, author_key: &str) -> bool {
        if let Ok(peer) = parse_ed25519_key(author_key) {
            return self.is_blocked(peer);
        }
        if let Ok(peer) = author_key.parse::<EndpointId>() {
            return self.is_blocked(peer);
        }
        false
    }

    /// Returns true if chat and voice from `peer` must be suppressed locally (muted OR blocked).
    pub fn is_chat_or_voice_suppressed(&self, peer: EndpointId) -> bool {
        let guard = self.state.read().unwrap();
        guard.muted_peers.contains(&peer) || guard.blocked_peers.contains(&peer)
    }

    pub fn set_trusted(&self, peer: EndpointId, trusted: bool) {
        let mut guard = self.state.write().unwrap();
        if trusted {
            guard.trusted_peers.insert(peer);
        } else {
            guard.trusted_peers.remove(&peer);
        }
    }

    pub fn is_trusted(&self, peer: EndpointId) -> bool {
        self.state.read().unwrap().trusted_peers.contains(&peer)
    }

    pub fn set_avatar_override(&self, peer: EndpointId, override_: Option<AvatarOverride>) {
        let mut guard = self.state.write().unwrap();
        match override_ {
            Some(ov) => {
                guard.avatar_overrides.insert(peer, ov);
            }
            None => {
                guard.avatar_overrides.remove(&peer);
            }
        }
    }

    pub fn avatar_override(&self, peer: EndpointId) -> Option<AvatarOverride> {
        self.state
            .read()
            .unwrap()
            .avatar_overrides
            .get(&peer)
            .copied()
    }

    /// One-tap Safe Mode toggle. Immediately replaces untrusted glTF avatars with safe capsules
    /// without restarting `WorldSession`.
    pub fn set_safe_mode(&self, enabled: bool) {
        self.state.write().unwrap().safe_mode = enabled;
    }

    pub fn is_safe_mode(&self) -> bool {
        self.state.read().unwrap().safe_mode
    }

    /// Resolve how `PlanetRenderer` should render `peer` right now.
    pub fn resolve_avatar_render_mode(&self, peer: EndpointId) -> AvatarRenderMode {
        let guard = self.state.read().unwrap();
        if guard.blocked_peers.contains(&peer) {
            return AvatarRenderMode::Hidden;
        }
        let trusted = guard.trusted_peers.contains(&peer);
        if guard.safe_mode && !trusted {
            return AvatarRenderMode::SafeCapsule;
        }
        match guard.avatar_overrides.get(&peer).copied() {
            Some(AvatarOverride::ForceCapsule) => AvatarRenderMode::SafeCapsule,
            Some(AvatarOverride::ShowGltf) => AvatarRenderMode::GltfAvatar,
            None => {
                if trusted {
                    AvatarRenderMode::GltfAvatar
                } else {
                    AvatarRenderMode::SafeCapsule
                }
            }
        }
    }

    pub fn muted_peers(&self) -> Vec<EndpointId> {
        self.state
            .read()
            .unwrap()
            .muted_peers
            .iter()
            .copied()
            .collect()
    }

    pub fn blocked_peers(&self) -> Vec<EndpointId> {
        self.state
            .read()
            .unwrap()
            .blocked_peers
            .iter()
            .copied()
            .collect()
    }

    pub fn trusted_peers(&self) -> Vec<EndpointId> {
        self.state
            .read()
            .unwrap()
            .trusted_peers
            .iter()
            .copied()
            .collect()
    }

    pub fn avatar_overrides(&self) -> HashMap<EndpointId, AvatarOverride> {
        self.state.read().unwrap().avatar_overrides.clone()
    }

    /// Enforce TPV isolation: refuse to read or write federated safety state inside
    /// Second Life credential or cache paths.
    fn assert_federated_vault_path(path: &Path) -> Result<()> {
        let normalized = path.to_string_lossy().to_lowercase().replace('\\', "/");
        for forbidden in [
            "cache/sl/",
            "/cache/sl",
            "secondlife",
            "sl_credentials",
            "sl_mutes",
        ] {
            if normalized.contains(forbidden) {
                bail!(
                    "TPV isolation violation: federated safety store must not use Second Life path '{}'",
                    path.display()
                );
            }
        }
        Ok(())
    }

    /// Persist local safety lists into the segregated federated vault (JSON).
    pub fn save_to_federated_vault(&self, path: &Path) -> Result<()> {
        Self::assert_federated_vault_path(path)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("failed to create federated vault dir {}", parent.display())
            })?;
        }
        let persisted = {
            let guard = self.state.read().unwrap();
            let mut muted: Vec<String> = guard
                .muted_peers
                .iter()
                .copied()
                .map(format_ed25519_key)
                .collect();
            let mut blocked: Vec<String> = guard
                .blocked_peers
                .iter()
                .copied()
                .map(format_ed25519_key)
                .collect();
            let mut trusted: Vec<String> = guard
                .trusted_peers
                .iter()
                .copied()
                .map(format_ed25519_key)
                .collect();
            muted.sort();
            blocked.sort();
            trusted.sort();
            let overrides: HashMap<String, AvatarOverride> = guard
                .avatar_overrides
                .iter()
                .map(|(&k, &v)| (format_ed25519_key(k), v))
                .collect();
            PersistedSafetyVault {
                version: 1,
                vault_namespace: "federated".to_string(),
                muted_peers: muted,
                blocked_peers: blocked,
                trusted_peers: trusted,
                avatar_overrides: overrides,
                safe_mode: guard.safe_mode,
            }
        };
        let json = serde_json::to_string_pretty(&persisted)?;
        std::fs::write(path, json).with_context(|| {
            format!("failed to write federated safety vault {}", path.display())
        })?;
        Ok(())
    }

    /// Load local safety lists from the segregated federated vault.
    pub fn load_from_federated_vault(path: &Path) -> Result<Self> {
        Self::assert_federated_vault_path(path)?;
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read federated safety vault {}", path.display()))?;
        let persisted: PersistedSafetyVault = serde_json::from_str(&raw)?;
        if persisted.vault_namespace != "federated" {
            bail!(
                "TPV isolation violation: expected vault_namespace='federated', got '{}'",
                persisted.vault_namespace
            );
        }
        let mut state = PeerSafetyState {
            safe_mode: persisted.safe_mode,
            ..Default::default()
        };
        for k in persisted.muted_peers {
            state.muted_peers.insert(parse_ed25519_key(&k)?);
        }
        for k in persisted.blocked_peers {
            state.blocked_peers.insert(parse_ed25519_key(&k)?);
        }
        for k in persisted.trusted_peers {
            state.trusted_peers.insert(parse_ed25519_key(&k)?);
        }
        for (k, v) in persisted.avatar_overrides {
            state.avatar_overrides.insert(parse_ed25519_key(&k)?, v);
        }
        Ok(Self {
            state: RwLock::new(state),
        })
    }
}

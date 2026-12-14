//! Persistent federated identity + on-disk state (B2 core side) and
//! Ed25519 `did:key` signing/verification for host-gated signed intents.
//!
//! The identity is an iroh keypair that belongs to Linkpoint Worlds only:
//! it is never derived from, linked to, or presented as a Second Life /
//! OpenSim credential (TPV isolation, ARCHITECTURE §9). The secret key
//! lives in the state dir with owner-only permissions and is never printed
//! or logged; only the public endpoint id is ever shown.
//!
//! State dir layout (default `~/.linkpoint-worlds`, `--state` overrides):
//! - `identity.key` — 32 raw secret bytes, mode 0600, created once.
//! - `profile.name` — display name, one line (optional).
//! - `world.loro` — hosted world snapshot (host side).
//! - `world.editors` — granted editor endpoint ids, one per line (host
//!   side; admission state is host-local, never taken from the CRDT).
//! - `guest-world.loro` — last joined world's document (joiner side), so
//!   a rejoin syncs by version-vector delta instead of full snapshot.

use std::path::{Path, PathBuf};

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use iroh::SecretKey;
use rand::rngs::OsRng;
use thiserror::Error;

use crate::net::BoxError;
use crate::world_doc::WorldDoc;

/// Multicodec prefix for Ed25519 public keys in `did:key` (`0xed 0x01`).
const ED25519_MULTICODEC_PREFIX: [u8; 2] = [0xed, 0x01];
const DID_KEY_PREFIX: &str = "did:key:z";

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum IdentityError {
    #[error("invalid DID format: {0}")]
    InvalidDidFormat(String),
    #[error("invalid base58btc encoding in DID: {0}")]
    InvalidBase58(String),
    #[error("unsupported multicodec prefix in DID")]
    UnsupportedMulticodec,
    #[error("invalid Ed25519 public key bytes")]
    InvalidPublicKey,
    #[error("invalid signature length: expected 64 bytes, got {0}")]
    InvalidSignatureLength(usize),
    #[error("cryptographic signature verification failed")]
    VerificationFailed,
}

/// Cryptographic Ed25519 identity keypair used for `did:key` authentication,
/// intent signing, diff signing, and delegation tokens.
#[derive(Clone)]
pub struct IdentityKeypair {
    signing_key: SigningKey,
    did: String,
}

impl std::fmt::Debug for IdentityKeypair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityKeypair")
            .field("did", &self.did)
            .finish()
    }
}

impl IdentityKeypair {
    /// Generates a fresh random Ed25519 identity keypair.
    pub fn generate() -> Self {
        let signing_key = SigningKey::generate(&mut OsRng);
        Self::from_signing_key(signing_key)
    }

    /// Creates an identity deterministically from a 32-byte seed (useful for tests).
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let signing_key = SigningKey::from_bytes(&seed);
        Self::from_signing_key(signing_key)
    }

    fn from_signing_key(signing_key: SigningKey) -> Self {
        let did = verifying_key_to_did(&signing_key.verifying_key());
        Self { signing_key, did }
    }

    /// Returns the `did:key:z...` string for this keypair.
    pub fn did(&self) -> &str {
        &self.did
    }

    /// Returns the raw 32-byte Ed25519 public key.
    pub fn public_key_bytes(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }

    /// Signs `payload` with a domain-separation prefix to prevent cross-protocol replay.
    pub fn sign_domain(&self, domain: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut msg = Vec::with_capacity(domain.len() + payload.len());
        msg.extend_from_slice(domain);
        msg.extend_from_slice(payload);
        self.signing_key.sign(&msg).to_bytes().to_vec()
    }
}

/// Encodes an Ed25519 verifying key as a standard `did:key:z...` identifier.
pub fn verifying_key_to_did(key: &VerifyingKey) -> String {
    let mut prefixed = Vec::with_capacity(2 + 32);
    prefixed.extend_from_slice(&ED25519_MULTICODEC_PREFIX);
    prefixed.extend_from_slice(key.as_bytes());
    format!("{DID_KEY_PREFIX}{}", bs58::encode(prefixed).into_string())
}

/// Parses a `did:key:z...` identifier back into its Ed25519 verifying key.
pub fn did_to_verifying_key(did: &str) -> Result<VerifyingKey, IdentityError> {
    let encoded = did
        .strip_prefix(DID_KEY_PREFIX)
        .ok_or_else(|| IdentityError::InvalidDidFormat(did.to_string()))?;
    let bytes = bs58::decode(encoded)
        .into_vec()
        .map_err(|e| IdentityError::InvalidBase58(e.to_string()))?;
    if bytes.len() != 34 || bytes[0..2] != ED25519_MULTICODEC_PREFIX {
        return Err(IdentityError::UnsupportedMulticodec);
    }
    let pk_bytes: [u8; 32] = bytes[2..34]
        .try_into()
        .map_err(|_| IdentityError::InvalidPublicKey)?;
    VerifyingKey::from_bytes(&pk_bytes).map_err(|_| IdentityError::InvalidPublicKey)
}

/// Verifies a domain-separated Ed25519 signature against a `did:key` string.
pub fn verify_domain(
    did: &str,
    domain: &[u8],
    payload: &[u8],
    signature_bytes: &[u8],
) -> Result<(), IdentityError> {
    let verifying_key = did_to_verifying_key(did)?;
    let sig_arr: [u8; 64] = signature_bytes
        .try_into()
        .map_err(|_| IdentityError::InvalidSignatureLength(signature_bytes.len()))?;
    let sig = Signature::from_bytes(&sig_arr);
    let mut msg = Vec::with_capacity(domain.len() + payload.len());
    msg.extend_from_slice(domain);
    msg.extend_from_slice(payload);
    verifying_key
        .verify(&msg, &sig)
        .map_err(|_| IdentityError::VerificationFailed)
}

pub const IDENTITY_FILE: &str = "identity.key";
pub const PROFILE_FILE: &str = "profile.name";
pub const WORLD_FILE: &str = "world.loro";
pub const EDITORS_FILE: &str = "world.editors";
pub const GUEST_WORLD_FILE: &str = "guest-world.loro";

/// Default state dir: `~/.linkpoint-worlds`.
pub fn default_state_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".linkpoint-worlds")
}

/// A persistent federated identity. `secret` must never be printed;
/// `id()` (the public endpoint id) is the only shareable form.
pub struct Identity {
    secret: SecretKey,
    pub display_name: String,
}

impl Identity {
    pub fn secret_key(&self) -> SecretKey {
        self.secret.clone()
    }

    /// Public endpoint id string — the admission/profile key everywhere.
    pub fn id(&self) -> String {
        self.secret.public().to_string()
    }

    /// Load the identity from `state_dir`, creating (and persisting) a
    /// fresh keypair on first use. `display_name`, when given, replaces
    /// the stored profile name; otherwise the stored name (or a short
    /// id-derived default) is kept.
    pub fn load_or_create(state_dir: &Path, display_name: Option<&str>) -> Result<Self, BoxError> {
        std::fs::create_dir_all(state_dir)?;
        let key_path = state_dir.join(IDENTITY_FILE);
        let secret = if key_path.exists() {
            let bytes = std::fs::read(&key_path)?;
            let arr: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
                format!(
                    "{}: expected 32 secret bytes, got {}",
                    key_path.display(),
                    bytes.len()
                )
            })?;
            // Tighten permissions on every load: a key file copied in
            // with loose modes must not stay world-readable.
            set_owner_only(&key_path)?;
            SecretKey::from_bytes(&arr)
        } else {
            let secret = SecretKey::generate();
            write_owner_only(&key_path, &secret.to_bytes())?;
            secret
        };
        let profile_path = state_dir.join(PROFILE_FILE);
        let display_name = match display_name {
            Some(name) => {
                let name = name.trim();
                if name.is_empty() {
                    return Err("display name must not be empty".into());
                }
                write_atomic(&profile_path, format!("{name}\n").as_bytes())?;
                name.to_string()
            }
            None => std::fs::read_to_string(&profile_path)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("traveler-{}", &secret.public().to_string()[..8])),
        };
        Ok(Self {
            secret,
            display_name,
        })
    }
}

/// Persist the hosted world snapshot + editor grants into the state dir.
pub fn save_hosted_world(state_dir: &Path, world: &WorldDoc) -> Result<(), BoxError> {
    std::fs::create_dir_all(state_dir)?;
    write_atomic(&state_dir.join(WORLD_FILE), &world.export_snapshot())?;
    let editors = world.editors().join("\n");
    let editors = if editors.is_empty() {
        editors
    } else {
        format!("{editors}\n")
    };
    write_atomic(&state_dir.join(EDITORS_FILE), editors.as_bytes())?;
    Ok(())
}

/// Load a previously hosted world, restoring editor grants. `None` when
/// no snapshot exists yet (first host run seeds a fresh world).
pub fn load_hosted_world(state_dir: &Path) -> Result<Option<WorldDoc>, BoxError> {
    let Some(mut world) = load_doc(&state_dir.join(WORLD_FILE))? else {
        return Ok(None);
    };
    if let Ok(text) = std::fs::read_to_string(state_dir.join(EDITORS_FILE)) {
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            world.grant_editor(line);
        }
    }
    Ok(Some(world))
}

/// Persist the joiner's copy of a joined world for delta rejoin.
pub fn save_guest_world(state_dir: &Path, world: &WorldDoc) -> Result<(), BoxError> {
    std::fs::create_dir_all(state_dir)?;
    write_atomic(&state_dir.join(GUEST_WORLD_FILE), &world.export_snapshot())
}

/// Load the joiner's cached world document, if any.
pub fn load_guest_world(state_dir: &Path) -> Result<Option<WorldDoc>, BoxError> {
    load_doc(&state_dir.join(GUEST_WORLD_FILE))
}

fn load_doc(path: &Path) -> Result<Option<WorldDoc>, BoxError> {
    if !path.exists() {
        return Ok(None);
    }
    let bytes = std::fs::read(path)?;
    let world = WorldDoc::from_doc(loro::LoroDoc::new());
    world
        .import_snapshot_as_guest(&bytes)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    // from_doc read the owner before import; re-wrap so owner/editors
    // reflect the loaded document.
    Ok(Some(WorldDoc::from_doc(world.doc().clone())))
}

/// Write via temp file + rename so a crash mid-write cannot truncate
/// the only copy of a world/identity.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), BoxError> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn write_owner_only(path: &Path, bytes: &[u8]) -> Result<(), BoxError> {
    write_atomic(path, bytes)?;
    set_owner_only(path)
}

#[cfg(unix)]
fn set_owner_only(path: &Path) -> Result<(), BoxError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_owner_only(_path: &Path) -> Result<(), BoxError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn did_key_round_trip_and_signature_verify() {
        let kp = IdentityKeypair::from_seed([7u8; 32]);
        assert!(kp.did().starts_with("did:key:z"));
        let vk = did_to_verifying_key(kp.did()).expect("valid did:key");
        assert_eq!(vk.to_bytes(), kp.public_key_bytes());

        let sig = kp.sign_domain(b"test-domain:", b"hello world");
        assert!(verify_domain(kp.did(), b"test-domain:", b"hello world", &sig).is_ok());
        assert!(verify_domain(kp.did(), b"other-domain:", b"hello world", &sig).is_err());
        assert!(verify_domain(kp.did(), b"test-domain:", b"tampered", &sig).is_err());
    }

    fn temp_state(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("linkpoint-worlds-b2-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn identity_stable_across_restarts_and_key_owner_only() {
        let dir = temp_state("identity");
        let first = Identity::load_or_create(&dir, Some("Joe's traveler")).unwrap();
        let id = first.id();
        assert_eq!(first.display_name, "Joe's traveler");
        drop(first);

        // "Restart": same state dir must yield the same identity + name.
        let second = Identity::load_or_create(&dir, None).unwrap();
        assert_eq!(second.id(), id);
        assert_eq!(second.display_name, "Joe's traveler");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(IDENTITY_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "secret key must be owner-only");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hosted_world_and_editors_survive_restart() {
        use crate::manifold::Manifold;
        use crate::terrain::PlanetParams;

        let dir = temp_state("world");
        let identity = Identity::load_or_create(&dir, None).unwrap();
        let mut world = WorldDoc::new(
            PlanetParams::default(),
            Manifold::Sphere,
            "My World",
            &identity.id(),
        );
        world.spawn_object(
            None,
            "blake3:aa",
            [0.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0; 3],
            &identity.id(),
        );
        world.grant_editor("editor-peer-id");
        save_hosted_world(&dir, &world).unwrap();
        drop(world);

        let loaded = load_hosted_world(&dir).unwrap().expect("world persisted");
        assert_eq!(loaded.scene_entity_count(), 1);
        assert_eq!(loaded.owner(), identity.id());
        assert!(loaded.can_write("editor-peer-id"), "editor grant restored");
        assert!(!loaded.can_write("some-guest"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

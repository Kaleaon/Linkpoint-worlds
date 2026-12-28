//! Signed, append-only key-state log per Root DID.
//!
//! Records:
//! - Genesis (Root DID public key + initial device subkey)
//! - Delegated device subkey authorizations (`EndpointId`)
//! - Device revocations (lost/stolen phones or desktops)
//! - Creator signing subkey authorizations and rotations
//!
//! Security invariants:
//! - ONLY the Root DID private key can sign log entries. A lost device subkey
//!   or creator subkey CANNOT sign rotations or revoke other paired devices.
//! - Entries are strictly contiguous (`seq = 0, 1, 2, ...`) and BLAKE3
//!   hash-chained (`prev_hash`).
//! - Conflicting entries at the same `seq` with different hashes are rejected
//!   as equivocation/forks.

use crate::crypto::blake3::blake3_hash;
use crate::crypto::ed25519::{
    did_key_to_pubkey, ed25519_verify, pubkey_to_did_key, Ed25519Keypair,
};
use core::fmt;
use std::collections::{HashMap, HashSet};

const LOG_SIGNING_DOMAIN: &[u8] = b"linkpoint-worlds/key-state-log/v1\0";
const ISSUANCE_ANCHOR_DOMAIN: &[u8] = b"linkpoint-worlds/issuance-anchor/v1\0";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevicePlatform {
    Desktop,
    Android,
    Ios,
    Xr,
    HeadlessHost,
}

impl DevicePlatform {
    fn to_u8(self) -> u8 {
        match self {
            DevicePlatform::Desktop => 1,
            DevicePlatform::Android => 2,
            DevicePlatform::Ios => 3,
            DevicePlatform::Xr => 4,
            DevicePlatform::HeadlessHost => 5,
        }
    }

    fn from_u8(v: u8) -> Result<Self, KeyLogError> {
        match v {
            1 => Ok(DevicePlatform::Desktop),
            2 => Ok(DevicePlatform::Android),
            3 => Ok(DevicePlatform::Ios),
            4 => Ok(DevicePlatform::Xr),
            5 => Ok(DevicePlatform::HeadlessHost),
            _ => Err(KeyLogError::MalformedEntry),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevocationReason {
    LostOrStolen,
    SuspectedCompromise,
    ScheduledRotation,
    DeviceRetired,
}

impl RevocationReason {
    /// Returns `true` when the key was revoked due to suspected compromise or
    /// theft, meaning unanchored signatures from this key can no longer be
    /// trusted because an attacker could backdate new signatures into the key's
    /// prior validity window.
    pub fn is_compromise(self) -> bool {
        matches!(
            self,
            RevocationReason::SuspectedCompromise | RevocationReason::LostOrStolen
        )
    }

    fn to_u8(self) -> u8 {
        match self {
            RevocationReason::LostOrStolen => 1,
            RevocationReason::SuspectedCompromise => 2,
            RevocationReason::ScheduledRotation => 3,
            RevocationReason::DeviceRetired => 4,
        }
    }

    fn from_u8(v: u8) -> Result<Self, KeyLogError> {
        match v {
            1 => Ok(RevocationReason::LostOrStolen),
            2 => Ok(RevocationReason::SuspectedCompromise),
            3 => Ok(RevocationReason::ScheduledRotation),
            4 => Ok(RevocationReason::DeviceRetired),
            _ => Err(KeyLogError::MalformedEntry),
        }
    }
}

/// Delegated device subkey grant (its Ed25519 public key is the `iroh` `EndpointId`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceGrant {
    pub endpoint_id: [u8; 32],
    pub label: String,
    pub platform: DevicePlatform,
}

/// Delegated creator asset-signing subkey grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatorKeyGrant {
    pub signing_pubkey: [u8; 32],
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyStateEvent {
    Genesis {
        root_pubkey: [u8; 32],
        initial_device: DeviceGrant,
    },
    AuthorizeDevice {
        device: DeviceGrant,
    },
    RevokeDevice {
        endpoint_id: [u8; 32],
        reason: RevocationReason,
    },
    AuthorizeCreatorKey {
        creator_key: CreatorKeyGrant,
    },
    RotateCreatorKey {
        old_pubkey: [u8; 32],
        new_key: CreatorKeyGrant,
        reason: RevocationReason,
    },
    /// Root-signed pre-revocation commitment anchoring a specific asset
    /// provenance or purchase receipt digest in the key-state log.
    AnchorIssuance {
        record_hash: [u8; 32],
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyStateEntry {
    pub seq: u64,
    pub prev_hash: [u8; 32],
    pub root_did: String,
    pub timestamp: u64,
    pub event: KeyStateEvent,
    pub root_signature: [u8; 64],
}

impl KeyStateEntry {
    /// Canonical unsigned bytes hashed/signed by the Root DID keypair.
    pub fn canonical_unsigned_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(LOG_SIGNING_DOMAIN);
        buf.extend_from_slice(&self.seq.to_le_bytes());
        buf.extend_from_slice(&self.prev_hash);
        write_str(&mut buf, &self.root_did);
        buf.extend_from_slice(&self.timestamp.to_le_bytes());
        match &self.event {
            KeyStateEvent::Genesis {
                root_pubkey,
                initial_device,
            } => {
                buf.push(1);
                buf.extend_from_slice(root_pubkey);
                encode_device_grant(&mut buf, initial_device);
            }
            KeyStateEvent::AuthorizeDevice { device } => {
                buf.push(2);
                encode_device_grant(&mut buf, device);
            }
            KeyStateEvent::RevokeDevice {
                endpoint_id,
                reason,
            } => {
                buf.push(3);
                buf.extend_from_slice(endpoint_id);
                buf.push(reason.to_u8());
            }
            KeyStateEvent::AuthorizeCreatorKey { creator_key } => {
                buf.push(4);
                encode_creator_grant(&mut buf, creator_key);
            }
            KeyStateEvent::RotateCreatorKey {
                old_pubkey,
                new_key,
                reason,
            } => {
                buf.push(5);
                buf.extend_from_slice(old_pubkey);
                encode_creator_grant(&mut buf, new_key);
                buf.push(reason.to_u8());
            }
            KeyStateEvent::AnchorIssuance { record_hash } => {
                buf.push(6);
                buf.extend_from_slice(record_hash);
            }
        }
        buf
    }

    /// Canonical full bytes including the Root DID signature.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut buf = self.canonical_unsigned_bytes();
        buf.extend_from_slice(&self.root_signature);
        buf
    }

    /// Content-addressed BLAKE3 hash of this signed entry.
    pub fn entry_hash(&self) -> [u8; 32] {
        blake3_hash(&self.to_bytes())
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, KeyLogError> {
        if !bytes.starts_with(LOG_SIGNING_DOMAIN) {
            return Err(KeyLogError::MalformedEntry);
        }
        let mut c = Cursor::new(&bytes[LOG_SIGNING_DOMAIN.len()..]);
        let seq = c.read_u64()?;
        let prev_hash: [u8; 32] = c.read_array()?;
        let root_did = c.read_str()?;
        let timestamp = c.read_u64()?;
        let tag = c.read_u8()?;
        let event = match tag {
            1 => {
                let root_pubkey: [u8; 32] = c.read_array()?;
                let initial_device = decode_device_grant(&mut c)?;
                KeyStateEvent::Genesis {
                    root_pubkey,
                    initial_device,
                }
            }
            2 => KeyStateEvent::AuthorizeDevice {
                device: decode_device_grant(&mut c)?,
            },
            3 => {
                let endpoint_id: [u8; 32] = c.read_array()?;
                let reason = RevocationReason::from_u8(c.read_u8()?)?;
                KeyStateEvent::RevokeDevice {
                    endpoint_id,
                    reason,
                }
            }
            4 => KeyStateEvent::AuthorizeCreatorKey {
                creator_key: decode_creator_grant(&mut c)?,
            },
            5 => {
                let old_pubkey: [u8; 32] = c.read_array()?;
                let new_key = decode_creator_grant(&mut c)?;
                let reason = RevocationReason::from_u8(c.read_u8()?)?;
                KeyStateEvent::RotateCreatorKey {
                    old_pubkey,
                    new_key,
                    reason,
                }
            }
            6 => {
                let record_hash: [u8; 32] = c.read_array()?;
                KeyStateEvent::AnchorIssuance { record_hash }
            }
            _ => return Err(KeyLogError::MalformedEntry),
        };
        let root_signature: [u8; 64] = c.read_array()?;
        if !c.is_empty() {
            return Err(KeyLogError::MalformedEntry);
        }
        Ok(Self {
            seq,
            prev_hash,
            root_did,
            timestamp,
            event,
            root_signature,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyLogError {
    EmptyLog,
    MalformedEntry,
    InvalidGenesis,
    RootDidMismatch,
    InvalidRootSignature,
    SequenceMismatch { expected: u64, found: u64 },
    PrevHashMismatch,
    EquivocationDetected { seq: u64 },
    KeyAlreadyRevoked,
    UnknownKeyToRotate,
}

impl fmt::Display for KeyLogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyLogError::EmptyLog => write!(f, "key-state log is empty"),
            KeyLogError::MalformedEntry => write!(f, "key-state log entry is malformed"),
            KeyLogError::InvalidGenesis => write!(f, "entry 0 must be a valid Genesis event"),
            KeyLogError::RootDidMismatch => {
                write!(f, "entry Root DID does not match the log's Root DID")
            }
            KeyLogError::InvalidRootSignature => write!(
                f,
                "invalid Root DID signature: delegated device or creator subkeys cannot sign key-state transitions"
            ),
            KeyLogError::SequenceMismatch { expected, found } => {
                write!(f, "expected log sequence {expected}, found {found}")
            }
            KeyLogError::PrevHashMismatch => write!(f, "entry prev_hash does not match log head"),
            KeyLogError::EquivocationDetected { seq } => {
                write!(f, "fork/equivocation detected at sequence {seq}")
            }
            KeyLogError::KeyAlreadyRevoked => write!(f, "cannot re-authorize a revoked key"),
            KeyLogError::UnknownKeyToRotate => {
                write!(f, "cannot rotate a creator key that was not active")
            }
        }
    }
}

impl std::error::Error for KeyLogError {}

/// Root-DID-signed pre-revocation anchor binding a specific asset provenance
/// manifest or purchase receipt digest to a log sequence and timestamp.
///
/// Because only the creator's Root DID private key can produce
/// `root_signature`, a compromised creator signing subkey cannot forge an
/// anchor for backdated records after revocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssuanceAnchor {
    pub record_hash: [u8; 32],
    pub anchored_at_seq: u64,
    pub anchored_at_ts: u64,
    pub root_signature: [u8; 64],
}

impl IssuanceAnchor {
    /// Sign a pre-revocation anchor for `record_hash` using the creator's Root
    /// DID keypair.
    pub fn sign(
        creator_root: &Ed25519Keypair,
        record_hash: [u8; 32],
        anchored_at_seq: u64,
        anchored_at_ts: u64,
    ) -> Self {
        let root_did = creator_root.to_did_key();
        let msg =
            issuance_anchor_signing_bytes(&root_did, &record_hash, anchored_at_seq, anchored_at_ts);
        let root_signature = creator_root.sign(&msg);
        Self {
            record_hash,
            anchored_at_seq,
            anchored_at_ts,
            root_signature,
        }
    }

    /// Verify that this anchor binds `expected_record_hash` and carries a valid
    /// Root DID signature for `root_did` / `root_pubkey`.
    pub fn verify(
        &self,
        root_did: &str,
        root_pubkey: &[u8; 32],
        expected_record_hash: &[u8; 32],
    ) -> bool {
        if &self.record_hash != expected_record_hash {
            return false;
        }
        let msg = issuance_anchor_signing_bytes(
            root_did,
            &self.record_hash,
            self.anchored_at_seq,
            self.anchored_at_ts,
        );
        ed25519_verify(root_pubkey, &msg, &self.root_signature)
    }
}

fn issuance_anchor_signing_bytes(
    root_did: &str,
    record_hash: &[u8; 32],
    anchored_at_seq: u64,
    anchored_at_ts: u64,
) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(ISSUANCE_ANCHOR_DOMAIN);
    write_str(&mut buf, root_did);
    buf.extend_from_slice(record_hash);
    buf.extend_from_slice(&anchored_at_seq.to_le_bytes());
    buf.extend_from_slice(&anchored_at_ts.to_le_bytes());
    buf
}

/// Validity window for a creator signing subkey.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatorKeyWindow {
    pub grant: CreatorKeyGrant,
    pub authorized_at_seq: u64,
    pub authorized_at_ts: u64,
    pub revoked_at_seq: Option<u64>,
    pub revoked_at_ts: Option<u64>,
    pub revocation_reason: Option<RevocationReason>,
}

/// Projected state derived by replaying a verified [`KeyStateLog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyStateView {
    pub root_did: String,
    pub root_pubkey: [u8; 32],
    pub head_seq: u64,
    pub head_hash: [u8; 32],
    pub active_devices: HashMap<[u8; 32], DeviceGrant>,
    pub revoked_devices: HashSet<[u8; 32]>,
    pub creator_keys: HashMap<[u8; 32], CreatorKeyWindow>,
    pub anchored_records: HashMap<[u8; 32], (u64, u64)>,
}

impl KeyStateView {
    pub fn is_device_active(&self, endpoint_id: &[u8; 32]) -> bool {
        self.active_devices.contains_key(endpoint_id) && !self.revoked_devices.contains(endpoint_id)
    }

    pub fn is_creator_key_active(&self, pubkey: &[u8; 32]) -> bool {
        self.creator_keys
            .get(pubkey)
            .is_some_and(|w| w.revoked_at_seq.is_none())
    }

    fn creator_key_window_at(
        &self,
        creator_pubkey: &[u8; 32],
        issued_at_seq: u64,
        issued_at_ts: u64,
    ) -> Option<&CreatorKeyWindow> {
        let window = self.creator_keys.get(creator_pubkey)?;
        if issued_at_seq < window.authorized_at_seq || issued_at_ts < window.authorized_at_ts {
            return None;
        }
        if let Some(rev_seq) = window.revoked_at_seq {
            if issued_at_seq >= rev_seq {
                return None;
            }
        }
        if let Some(rev_ts) = window.revoked_at_ts {
            if issued_at_ts >= rev_ts {
                return None;
            }
        }
        Some(window)
    }

    /// Check whether `creator_pubkey` was authorized to sign unanchored
    /// assets/receipts at `issued_at_seq` and `issued_at_ts`.
    ///
    /// Routine rotations (`ScheduledRotation`, `DeviceRetired`) allow unanchored
    /// historical records within `[authorized_at, revoked_at)`. Compromise
    /// revocations (`SuspectedCompromise`, `LostOrStolen`) fail this check and
    /// require a verifiable pre-revocation anchor via
    /// [`Self::is_creator_key_valid_at_with_anchor`].
    pub fn is_creator_key_valid_at(
        &self,
        creator_pubkey: &[u8; 32],
        issued_at_seq: u64,
        issued_at_ts: u64,
    ) -> bool {
        let Some(window) = self.creator_key_window_at(creator_pubkey, issued_at_seq, issued_at_ts)
        else {
            return false;
        };
        !window
            .revocation_reason
            .is_some_and(RevocationReason::is_compromise)
    }

    /// Check whether `creator_pubkey` was authorized to sign a record with
    /// digest `record_hash` at `issued_at_seq` and `issued_at_ts`, verifying a
    /// pre-revocation anchor whenever the key was revoked for compromise.
    pub fn is_creator_key_valid_at_with_anchor(
        &self,
        creator_pubkey: &[u8; 32],
        issued_at_seq: u64,
        issued_at_ts: u64,
        record_hash: &[u8; 32],
        anchor: Option<&IssuanceAnchor>,
    ) -> bool {
        let Some(window) = self.creator_key_window_at(creator_pubkey, issued_at_seq, issued_at_ts)
        else {
            return false;
        };
        if !window
            .revocation_reason
            .is_some_and(RevocationReason::is_compromise)
        {
            return true;
        }
        let (Some(rev_seq), Some(rev_ts)) = (window.revoked_at_seq, window.revoked_at_ts) else {
            return false;
        };

        if let Some(embedded) = anchor {
            if embedded.anchored_at_seq >= issued_at_seq
                && embedded.anchored_at_ts >= issued_at_ts
                && embedded.anchored_at_seq <= rev_seq
                && embedded.anchored_at_ts <= rev_ts
                && embedded.verify(&self.root_did, &self.root_pubkey, record_hash)
            {
                return true;
            }
        }

        if let Some(&(log_seq, log_ts)) = self.anchored_records.get(record_hash) {
            if log_seq >= issued_at_seq
                && log_ts >= issued_at_ts
                && log_seq < rev_seq
                && log_ts <= rev_ts
            {
                return true;
            }
        }

        false
    }
}

/// Verified, append-only key-state log for a single Root DID.
#[derive(Clone, Debug)]
pub struct KeyStateLog {
    entries: Vec<KeyStateEntry>,
    entry_hashes: Vec<[u8; 32]>,
    view: KeyStateView,
}

impl PartialEq for KeyStateLog {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

impl Eq for KeyStateLog {}

impl KeyStateLog {
    /// Create a new log with a Root-signed `Genesis` entry authorizing the initial device.
    pub fn create_genesis(
        root: &Ed25519Keypair,
        initial_device: DeviceGrant,
        timestamp: u64,
    ) -> Self {
        let root_did = root.to_did_key();
        let root_pubkey = root.public_key();
        let mut entry = KeyStateEntry {
            seq: 0,
            prev_hash: [0u8; 32],
            root_did: root_did.clone(),
            timestamp,
            event: KeyStateEvent::Genesis {
                root_pubkey,
                initial_device: initial_device.clone(),
            },
            root_signature: [0u8; 64],
        };
        let mut full_bytes = entry.canonical_unsigned_bytes();
        entry.root_signature = root.sign(&full_bytes);
        full_bytes.extend_from_slice(&entry.root_signature);
        let genesis_hash = blake3_hash(&full_bytes);

        let mut active_devices = HashMap::new();
        active_devices.insert(initial_device.endpoint_id, initial_device);

        let view = KeyStateView {
            root_did,
            root_pubkey,
            head_seq: 0,
            head_hash: genesis_hash,
            active_devices,
            revoked_devices: HashSet::new(),
            creator_keys: HashMap::new(),
            anchored_records: HashMap::new(),
        };

        Self {
            entries: vec![entry],
            entry_hashes: vec![genesis_hash],
            view,
        }
    }

    pub fn entries(&self) -> &[KeyStateEntry] {
        &self.entries
    }

    pub fn root_did(&self) -> &str {
        &self.view.root_did
    }

    pub fn head_seq(&self) -> u64 {
        self.view.head_seq
    }

    pub fn head_hash(&self) -> [u8; 32] {
        self.view.head_hash
    }

    /// Sign and append a new event using the Root DID keypair.
    ///
    /// Note: Passing any keypair other than the Root DID keypair (such as a
    /// delegated device subkey) fails verification with [`KeyLogError::InvalidRootSignature`].
    pub fn append_signed(
        &mut self,
        signer: &Ed25519Keypair,
        event: KeyStateEvent,
        timestamp: u64,
    ) -> Result<KeyStateEntry, KeyLogError> {
        let entry = self.build_signed_entry(signer, event, timestamp);
        self.verify_and_push(entry.clone())?;
        Ok(entry)
    }

    /// Construct a signed candidate entry without mutating the log (useful for
    /// testing unauthorized subkey signing attempts).
    pub fn build_signed_entry(
        &self,
        signer: &Ed25519Keypair,
        event: KeyStateEvent,
        timestamp: u64,
    ) -> KeyStateEntry {
        let mut entry = KeyStateEntry {
            seq: self.view.head_seq + 1,
            prev_hash: self.view.head_hash,
            root_did: self.view.root_did.clone(),
            timestamp,
            event,
            root_signature: [0u8; 64],
        };
        entry.root_signature = signer.sign(&entry.canonical_unsigned_bytes());
        entry
    }

    /// Verify and append an externally received entry.
    pub fn verify_and_push(&mut self, entry: KeyStateEntry) -> Result<(), KeyLogError> {
        let entry_hash = Self::apply_verified_entry(&mut self.view, &entry)?;
        self.entries.push(entry);
        self.entry_hashes.push(entry_hash);
        Ok(())
    }

    /// Reconstruct and verify a full log from a sequence of entries.
    pub fn from_entries(entries: Vec<KeyStateEntry>) -> Result<Self, KeyLogError> {
        let (view, entry_hashes) = Self::verify_chain(&entries)?;
        Ok(Self {
            entries,
            entry_hashes,
            view,
        })
    }

    /// Merge a newer log for the same Root DID, rejecting equivocation/forks.
    pub fn merge_from(&mut self, other: &KeyStateLog) -> Result<usize, KeyLogError> {
        if self.root_did() != other.root_did() {
            return Err(KeyLogError::RootDidMismatch);
        }
        for (seq, (lhs, rhs)) in self
            .entry_hashes
            .iter()
            .zip(other.entry_hashes.iter())
            .enumerate()
        {
            if lhs != rhs {
                return Err(KeyLogError::EquivocationDetected { seq: seq as u64 });
            }
        }
        if other.entries.len() > self.entries.len() {
            let common = self.entries.len();
            let added = other.entries.len() - common;
            self.entries.extend_from_slice(&other.entries[common..]);
            self.entry_hashes
                .extend_from_slice(&other.entry_hashes[common..]);
            self.view = other.view.clone();
            Ok(added)
        } else {
            Ok(0)
        }
    }

    /// Decode an `LPKL` v1 log blob, check prefix equivalence for forks without
    /// re-running Ed25519 verification on already-verified entries, and verify
    /// only new suffix entries.
    pub fn merge_from_bytes(&mut self, bytes: &[u8]) -> Result<usize, KeyLogError> {
        let slices = decode_raw_entry_slices(bytes)?;
        if slices.is_empty() {
            return Err(KeyLogError::EmptyLog);
        }

        for (seq, (existing_hash, raw_slice)) in
            self.entry_hashes.iter().zip(slices.iter()).enumerate()
        {
            if blake3_hash(raw_slice) != *existing_hash {
                let entry = KeyStateEntry::from_bytes(raw_slice)?;
                if seq == 0 && entry.root_did != self.view.root_did {
                    return Err(KeyLogError::RootDidMismatch);
                }
                return Err(KeyLogError::EquivocationDetected { seq: seq as u64 });
            }
        }

        let common = self.entries.len();
        if slices.len() <= common {
            return Ok(0);
        }

        let suffix_slices = &slices[common..];
        let added = suffix_slices.len();

        if added == 1 {
            let entry = KeyStateEntry::from_bytes(suffix_slices[0])?;
            let entry_hash = Self::apply_verified_entry(&mut self.view, &entry)?;
            self.entries.push(entry);
            self.entry_hashes.push(entry_hash);
            return Ok(1);
        }

        let mut staged_view = self.view.clone();
        let mut staged_entries = Vec::with_capacity(added);
        let mut staged_hashes = Vec::with_capacity(added);
        for raw_slice in suffix_slices {
            let entry = KeyStateEntry::from_bytes(raw_slice)?;
            let entry_hash = Self::apply_verified_entry(&mut staged_view, &entry)?;
            staged_entries.push(entry);
            staged_hashes.push(entry_hash);
        }

        self.view = staged_view;
        self.entries.extend(staged_entries);
        self.entry_hashes.extend(staged_hashes);
        Ok(added)
    }

    /// Project the current verified [`KeyStateView`].
    pub fn view(&self) -> KeyStateView {
        self.view.clone()
    }

    /// Borrow the current verified [`KeyStateView`] without cloning.
    pub fn view_ref(&self) -> &KeyStateView {
        &self.view
    }

    /// Serialize the entire log into a portable byte blob for `iroh-blobs`.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"LPKL");
        buf.push(1);
        buf.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for e in &self.entries {
            let eb = e.to_bytes();
            buf.extend_from_slice(&(eb.len() as u32).to_le_bytes());
            buf.extend_from_slice(&eb);
        }
        buf
    }

    /// Deserialize and cryptographically verify a log blob from `iroh-blobs`.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, KeyLogError> {
        let slices = decode_raw_entry_slices(bytes)?;
        let mut entries = Vec::with_capacity(slices.len());
        for slice in slices {
            entries.push(KeyStateEntry::from_bytes(slice)?);
        }
        Self::from_entries(entries)
    }

    /// Verify a single candidate entry against `view` and apply its state transition
    /// atomically. If any check fails, `view` is left unmodified.
    fn apply_verified_entry(
        view: &mut KeyStateView,
        entry: &KeyStateEntry,
    ) -> Result<[u8; 32], KeyLogError> {
        let expected_seq = view
            .head_seq
            .checked_add(1)
            .ok_or(KeyLogError::SequenceMismatch {
                expected: u64::MAX,
                found: entry.seq,
            })?;
        if entry.seq != expected_seq {
            return Err(KeyLogError::SequenceMismatch {
                expected: expected_seq,
                found: entry.seq,
            });
        }
        if entry.root_did != view.root_did {
            return Err(KeyLogError::RootDidMismatch);
        }
        if entry.prev_hash != view.head_hash {
            return Err(KeyLogError::PrevHashMismatch);
        }

        let mut full_bytes = entry.canonical_unsigned_bytes();
        if !ed25519_verify(&view.root_pubkey, &full_bytes, &entry.root_signature) {
            return Err(KeyLogError::InvalidRootSignature);
        }

        // Validate all event invariants before mutating `view` so failures are atomic.
        match &entry.event {
            KeyStateEvent::Genesis { .. } => return Err(KeyLogError::InvalidGenesis),
            KeyStateEvent::AuthorizeDevice { device } => {
                if view.revoked_devices.contains(&device.endpoint_id) {
                    return Err(KeyLogError::KeyAlreadyRevoked);
                }
                view.active_devices
                    .insert(device.endpoint_id, device.clone());
            }
            KeyStateEvent::RevokeDevice { endpoint_id, .. } => {
                view.active_devices.remove(endpoint_id);
                view.revoked_devices.insert(*endpoint_id);
            }
            KeyStateEvent::AuthorizeCreatorKey { creator_key } => {
                if let Some(existing) = view.creator_keys.get(&creator_key.signing_pubkey) {
                    if existing.revoked_at_seq.is_some() {
                        return Err(KeyLogError::KeyAlreadyRevoked);
                    }
                }
                view.creator_keys.insert(
                    creator_key.signing_pubkey,
                    CreatorKeyWindow {
                        grant: creator_key.clone(),
                        authorized_at_seq: entry.seq,
                        authorized_at_ts: entry.timestamp,
                        revoked_at_seq: None,
                        revoked_at_ts: None,
                        revocation_reason: None,
                    },
                );
            }
            KeyStateEvent::RotateCreatorKey {
                old_pubkey,
                new_key,
                reason,
            } => {
                let Some(old_window) = view.creator_keys.get(old_pubkey) else {
                    return Err(KeyLogError::UnknownKeyToRotate);
                };
                if old_window.revoked_at_seq.is_some() {
                    return Err(KeyLogError::UnknownKeyToRotate);
                }
                if old_pubkey == &new_key.signing_pubkey {
                    return Err(KeyLogError::KeyAlreadyRevoked);
                }
                if let Some(existing_new) = view.creator_keys.get(&new_key.signing_pubkey) {
                    if existing_new.revoked_at_seq.is_some() {
                        return Err(KeyLogError::KeyAlreadyRevoked);
                    }
                }

                let old_window = view
                    .creator_keys
                    .get_mut(old_pubkey)
                    .expect("old_pubkey verified active above");
                old_window.revoked_at_seq = Some(entry.seq);
                old_window.revoked_at_ts = Some(entry.timestamp);
                old_window.revocation_reason = Some(*reason);
                view.creator_keys.insert(
                    new_key.signing_pubkey,
                    CreatorKeyWindow {
                        grant: new_key.clone(),
                        authorized_at_seq: entry.seq,
                        authorized_at_ts: entry.timestamp,
                        revoked_at_seq: None,
                        revoked_at_ts: None,
                        revocation_reason: None,
                    },
                );
            }
            KeyStateEvent::AnchorIssuance { record_hash } => {
                view.anchored_records
                    .entry(*record_hash)
                    .or_insert((entry.seq, entry.timestamp));
            }
        }

        full_bytes.extend_from_slice(&entry.root_signature);
        let entry_hash = blake3_hash(&full_bytes);
        view.head_hash = entry_hash;
        view.head_seq = entry.seq;
        Ok(entry_hash)
    }

    fn verify_chain(
        entries: &[KeyStateEntry],
    ) -> Result<(KeyStateView, Vec<[u8; 32]>), KeyLogError> {
        let genesis = entries.first().ok_or(KeyLogError::EmptyLog)?;
        if genesis.seq != 0 || genesis.prev_hash != [0u8; 32] {
            return Err(KeyLogError::InvalidGenesis);
        }
        let (root_pubkey, initial_device) = match &genesis.event {
            KeyStateEvent::Genesis {
                root_pubkey,
                initial_device,
            } => (*root_pubkey, initial_device.clone()),
            _ => return Err(KeyLogError::InvalidGenesis),
        };
        let expected_did = pubkey_to_did_key(&root_pubkey);
        if genesis.root_did != expected_did {
            return Err(KeyLogError::RootDidMismatch);
        }
        if did_key_to_pubkey(&genesis.root_did).map_err(|_| KeyLogError::InvalidGenesis)?
            != root_pubkey
        {
            return Err(KeyLogError::InvalidGenesis);
        }
        let mut genesis_bytes = genesis.canonical_unsigned_bytes();
        if !ed25519_verify(&root_pubkey, &genesis_bytes, &genesis.root_signature) {
            return Err(KeyLogError::InvalidRootSignature);
        }
        genesis_bytes.extend_from_slice(&genesis.root_signature);
        let genesis_hash = blake3_hash(&genesis_bytes);

        let mut active_devices = HashMap::new();
        active_devices.insert(initial_device.endpoint_id, initial_device);

        let mut view = KeyStateView {
            root_did: expected_did,
            root_pubkey,
            head_seq: 0,
            head_hash: genesis_hash,
            active_devices,
            revoked_devices: HashSet::new(),
            creator_keys: HashMap::new(),
            anchored_records: HashMap::new(),
        };

        let mut entry_hashes = Vec::with_capacity(entries.len());
        entry_hashes.push(genesis_hash);

        for entry in entries.iter().skip(1) {
            let entry_hash = Self::apply_verified_entry(&mut view, entry)?;
            entry_hashes.push(entry_hash);
        }

        Ok((view, entry_hashes))
    }
}

fn decode_raw_entry_slices(bytes: &[u8]) -> Result<Vec<&[u8]>, KeyLogError> {
    if bytes.len() < 9 || &bytes[0..4] != b"LPKL" || bytes[4] != 1 {
        return Err(KeyLogError::MalformedEntry);
    }
    let mut c = Cursor::new(&bytes[5..]);
    let count = c.read_u32()? as usize;
    let mut slices = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        let len = c.read_u32()? as usize;
        slices.push(c.read_exact(len)?);
    }
    if !c.is_empty() {
        return Err(KeyLogError::MalformedEntry);
    }
    Ok(slices)
}

fn encode_device_grant(buf: &mut Vec<u8>, d: &DeviceGrant) {
    buf.extend_from_slice(&d.endpoint_id);
    write_str(buf, &d.label);
    buf.push(d.platform.to_u8());
}

fn decode_device_grant(c: &mut Cursor<'_>) -> Result<DeviceGrant, KeyLogError> {
    let endpoint_id: [u8; 32] = c.read_array()?;
    let label = c.read_str()?;
    let platform = DevicePlatform::from_u8(c.read_u8()?)?;
    Ok(DeviceGrant {
        endpoint_id,
        label,
        platform,
    })
}

fn encode_creator_grant(buf: &mut Vec<u8>, k: &CreatorKeyGrant) {
    buf.extend_from_slice(&k.signing_pubkey);
    write_str(buf, &k.label);
}

fn decode_creator_grant(c: &mut Cursor<'_>) -> Result<CreatorKeyGrant, KeyLogError> {
    let signing_pubkey: [u8; 32] = c.read_array()?;
    let label = c.read_str()?;
    Ok(CreatorKeyGrant {
        signing_pubkey,
        label,
    })
}

fn write_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn is_empty(&self) -> bool {
        self.pos == self.data.len()
    }

    fn read_exact(&mut self, n: usize) -> Result<&'a [u8], KeyLogError> {
        if self.pos + n > self.data.len() {
            return Err(KeyLogError::MalformedEntry);
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N], KeyLogError> {
        let s = self.read_exact(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(s);
        Ok(out)
    }

    fn read_u8(&mut self) -> Result<u8, KeyLogError> {
        Ok(self.read_exact(1)?[0])
    }

    fn read_u32(&mut self) -> Result<u32, KeyLogError> {
        Ok(u32::from_le_bytes(self.read_array::<4>()?))
    }

    fn read_u64(&mut self) -> Result<u64, KeyLogError> {
        Ok(u64::from_le_bytes(self.read_array::<8>()?))
    }

    fn read_str(&mut self) -> Result<String, KeyLogError> {
        let len = self.read_u32()? as usize;
        let bytes = self.read_exact(len)?.to_vec();
        String::from_utf8(bytes).map_err(|_| KeyLogError::MalformedEntry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegated_device_subkey_cannot_sign_revocation_or_rotation() {
        let root = Ed25519Keypair::from_seed([1u8; 32]);
        let desktop = Ed25519Keypair::from_seed([2u8; 32]);
        let phone = Ed25519Keypair::from_seed([3u8; 32]);

        let mut log = KeyStateLog::create_genesis(
            &root,
            DeviceGrant {
                endpoint_id: desktop.public_key(),
                label: "Desktop".to_string(),
                platform: DevicePlatform::Desktop,
            },
            1000,
        );
        log.append_signed(
            &root,
            KeyStateEvent::AuthorizeDevice {
                device: DeviceGrant {
                    endpoint_id: phone.public_key(),
                    label: "Pixel".to_string(),
                    platform: DevicePlatform::Android,
                },
            },
            1010,
        )
        .unwrap();

        // Stolen phone tries to revoke desktop -> MUST be rejected!
        let err = log
            .append_signed(
                &phone,
                KeyStateEvent::RevokeDevice {
                    endpoint_id: desktop.public_key(),
                    reason: RevocationReason::LostOrStolen,
                },
                1020,
            )
            .unwrap_err();
        assert_eq!(err, KeyLogError::InvalidRootSignature);
        assert!(log.view().is_device_active(&desktop.public_key()));
    }

    fn assert_matches_fresh_replay(log: &KeyStateLog) {
        let replayed = KeyStateLog::from_entries(log.entries().to_vec())
            .expect("verified log must replay cleanly");
        assert_eq!(log.view(), replayed.view());
        assert_eq!(log.view_ref(), replayed.view_ref());
        assert_eq!(log.head_seq(), replayed.head_seq());
        assert_eq!(log.head_hash(), replayed.head_hash());
        assert_eq!(
            log.head_hash(),
            log.entries().last().expect("non-empty log").entry_hash()
        );
        assert_eq!(log, &replayed);
    }

    #[test]
    fn cached_view_matches_fresh_replay_across_all_transitions_and_merges() {
        let root = Ed25519Keypair::from_seed([10u8; 32]);
        let dev1 = Ed25519Keypair::from_seed([11u8; 32]);
        let dev2 = Ed25519Keypair::from_seed([12u8; 32]);
        let dev3 = Ed25519Keypair::from_seed([13u8; 32]);
        let creator1 = Ed25519Keypair::from_seed([14u8; 32]);
        let creator2 = Ed25519Keypair::from_seed([15u8; 32]);

        let mut log = KeyStateLog::create_genesis(
            &root,
            DeviceGrant {
                endpoint_id: dev1.public_key(),
                label: "Desktop".to_string(),
                platform: DevicePlatform::Desktop,
            },
            1000,
        );
        assert_matches_fresh_replay(&log);

        // Clone a lagging replica at genesis before appending more entries.
        let mut replica_merge = log.clone();
        let mut replica_bytes = log.clone();

        log.append_signed(
            &root,
            KeyStateEvent::AuthorizeDevice {
                device: DeviceGrant {
                    endpoint_id: dev2.public_key(),
                    label: "Phone".to_string(),
                    platform: DevicePlatform::Android,
                },
            },
            1010,
        )
        .unwrap();
        assert_matches_fresh_replay(&log);

        // 1-entry suffix merge_from_bytes fast path.
        assert_eq!(replica_bytes.merge_from_bytes(&log.to_bytes()).unwrap(), 1);
        assert_matches_fresh_replay(&replica_bytes);
        assert_eq!(replica_bytes, log);

        log.append_signed(
            &root,
            KeyStateEvent::RevokeDevice {
                endpoint_id: dev2.public_key(),
                reason: RevocationReason::LostOrStolen,
            },
            1020,
        )
        .unwrap();
        assert_matches_fresh_replay(&log);

        log.append_signed(
            &root,
            KeyStateEvent::AuthorizeCreatorKey {
                creator_key: CreatorKeyGrant {
                    signing_pubkey: creator1.public_key(),
                    label: "Creator-v1".to_string(),
                },
            },
            1030,
        )
        .unwrap();
        assert_matches_fresh_replay(&log);

        log.append_signed(
            &root,
            KeyStateEvent::RotateCreatorKey {
                old_pubkey: creator1.public_key(),
                new_key: CreatorKeyGrant {
                    signing_pubkey: creator2.public_key(),
                    label: "Creator-v2".to_string(),
                },
                reason: RevocationReason::ScheduledRotation,
            },
            1040,
        )
        .unwrap();
        assert_matches_fresh_replay(&log);

        // Failed push must not diverge cached view from fresh replay.
        let err = log
            .append_signed(
                &dev1,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: dev3.public_key(),
                        label: "Unauthorized".to_string(),
                        platform: DevicePlatform::Ios,
                    },
                },
                1050,
            )
            .unwrap_err();
        assert_eq!(err, KeyLogError::InvalidRootSignature);
        assert_matches_fresh_replay(&log);

        // Multi-entry merge_from and merge_from_bytes.
        assert_eq!(replica_merge.merge_from(&log).unwrap(), 4);
        assert_matches_fresh_replay(&replica_merge);
        assert_eq!(replica_merge, log);

        assert_eq!(replica_bytes.merge_from_bytes(&log.to_bytes()).unwrap(), 3);
        assert_matches_fresh_replay(&replica_bytes);
        assert_eq!(replica_bytes, log);

        // Re-merging equal or shorter logs is a no-op.
        assert_eq!(replica_merge.merge_from(&log).unwrap(), 0);
        assert_eq!(replica_bytes.merge_from_bytes(&log.to_bytes()).unwrap(), 0);
        let shorter = KeyStateLog::from_entries(log.entries()[..2].to_vec()).unwrap();
        assert_eq!(replica_merge.merge_from(&shorter).unwrap(), 0);
        assert_eq!(
            replica_bytes.merge_from_bytes(&shorter.to_bytes()).unwrap(),
            0
        );
        assert_matches_fresh_replay(&replica_merge);
        assert_matches_fresh_replay(&replica_bytes);
    }

    #[test]
    fn verify_and_push_is_atomic_on_all_validation_failures() {
        let root = Ed25519Keypair::from_seed([20u8; 32]);
        let other_root = Ed25519Keypair::from_seed([21u8; 32]);
        let dev1 = Ed25519Keypair::from_seed([22u8; 32]);
        let dev2 = Ed25519Keypair::from_seed([23u8; 32]);
        let creator1 = Ed25519Keypair::from_seed([24u8; 32]);
        let creator2 = Ed25519Keypair::from_seed([25u8; 32]);
        let creator3 = Ed25519Keypair::from_seed([26u8; 32]);

        let mut log = KeyStateLog::create_genesis(
            &root,
            DeviceGrant {
                endpoint_id: dev1.public_key(),
                label: "Desktop".to_string(),
                platform: DevicePlatform::Desktop,
            },
            2000,
        );
        log.append_signed(
            &root,
            KeyStateEvent::AuthorizeDevice {
                device: DeviceGrant {
                    endpoint_id: dev2.public_key(),
                    label: "Phone".to_string(),
                    platform: DevicePlatform::Android,
                },
            },
            2010,
        )
        .unwrap();
        log.append_signed(
            &root,
            KeyStateEvent::RevokeDevice {
                endpoint_id: dev2.public_key(),
                reason: RevocationReason::LostOrStolen,
            },
            2020,
        )
        .unwrap();
        log.append_signed(
            &root,
            KeyStateEvent::AuthorizeCreatorKey {
                creator_key: CreatorKeyGrant {
                    signing_pubkey: creator1.public_key(),
                    label: "C1".to_string(),
                },
            },
            2030,
        )
        .unwrap();
        log.append_signed(
            &root,
            KeyStateEvent::RotateCreatorKey {
                old_pubkey: creator1.public_key(),
                new_key: CreatorKeyGrant {
                    signing_pubkey: creator2.public_key(),
                    label: "C2".to_string(),
                },
                reason: RevocationReason::ScheduledRotation,
            },
            2040,
        )
        .unwrap();

        let snapshot_view = log.view();
        let snapshot_entries = log.entries().to_vec();

        // 1. Invalid signature
        let bad_sig = log.build_signed_entry(
            &dev1,
            KeyStateEvent::RevokeDevice {
                endpoint_id: dev1.public_key(),
                reason: RevocationReason::DeviceRetired,
            },
            2050,
        );
        assert_eq!(
            log.verify_and_push(bad_sig),
            Err(KeyLogError::InvalidRootSignature)
        );
        assert_eq!(log.view(), snapshot_view);
        assert_eq!(log.entries(), snapshot_entries.as_slice());

        // 2. Wrong prev_hash
        let mut bad_prev = KeyStateEntry {
            seq: log.head_seq() + 1,
            prev_hash: [0xAB; 32],
            root_did: log.root_did().to_string(),
            timestamp: 2051,
            event: KeyStateEvent::RevokeDevice {
                endpoint_id: dev1.public_key(),
                reason: RevocationReason::DeviceRetired,
            },
            root_signature: [0u8; 64],
        };
        bad_prev.root_signature = root.sign(&bad_prev.canonical_unsigned_bytes());
        assert_eq!(
            log.verify_and_push(bad_prev),
            Err(KeyLogError::PrevHashMismatch)
        );
        assert_eq!(log.view(), snapshot_view);
        assert_eq!(log.entries(), snapshot_entries.as_slice());

        // 3. Wrong seq
        let mut bad_seq = KeyStateEntry {
            seq: log.head_seq() + 2,
            prev_hash: log.head_hash(),
            root_did: log.root_did().to_string(),
            timestamp: 2052,
            event: KeyStateEvent::RevokeDevice {
                endpoint_id: dev1.public_key(),
                reason: RevocationReason::DeviceRetired,
            },
            root_signature: [0u8; 64],
        };
        bad_seq.root_signature = root.sign(&bad_seq.canonical_unsigned_bytes());
        assert_eq!(
            log.verify_and_push(bad_seq),
            Err(KeyLogError::SequenceMismatch {
                expected: log.head_seq() + 1,
                found: log.head_seq() + 2,
            })
        );
        assert_eq!(log.view(), snapshot_view);
        assert_eq!(log.entries(), snapshot_entries.as_slice());

        // 4. Wrong root_did
        let mut bad_did = KeyStateEntry {
            seq: log.head_seq() + 1,
            prev_hash: log.head_hash(),
            root_did: other_root.to_did_key(),
            timestamp: 2053,
            event: KeyStateEvent::RevokeDevice {
                endpoint_id: dev1.public_key(),
                reason: RevocationReason::DeviceRetired,
            },
            root_signature: [0u8; 64],
        };
        bad_did.root_signature = root.sign(&bad_did.canonical_unsigned_bytes());
        assert_eq!(
            log.verify_and_push(bad_did),
            Err(KeyLogError::RootDidMismatch)
        );
        assert_eq!(log.view(), snapshot_view);
        assert_eq!(log.entries(), snapshot_entries.as_slice());

        // 5. Re-authorizing a revoked device
        let reauth_dev = log.build_signed_entry(
            &root,
            KeyStateEvent::AuthorizeDevice {
                device: DeviceGrant {
                    endpoint_id: dev2.public_key(),
                    label: "Phone-Reauth".to_string(),
                    platform: DevicePlatform::Android,
                },
            },
            2054,
        );
        assert_eq!(
            log.verify_and_push(reauth_dev),
            Err(KeyLogError::KeyAlreadyRevoked)
        );
        assert_eq!(log.view(), snapshot_view);
        assert_eq!(log.entries(), snapshot_entries.as_slice());

        // 6. RotateCreatorKey targeting an already-revoked new_key (creator1) MUST NOT revoke creator2!
        let rotate_to_revoked = log.build_signed_entry(
            &root,
            KeyStateEvent::RotateCreatorKey {
                old_pubkey: creator2.public_key(),
                new_key: CreatorKeyGrant {
                    signing_pubkey: creator1.public_key(),
                    label: "C1-Reused".to_string(),
                },
                reason: RevocationReason::ScheduledRotation,
            },
            2055,
        );
        assert_eq!(
            log.verify_and_push(rotate_to_revoked),
            Err(KeyLogError::KeyAlreadyRevoked)
        );
        assert!(log.view_ref().is_creator_key_active(&creator2.public_key()));
        assert_eq!(log.view(), snapshot_view);
        assert_eq!(log.entries(), snapshot_entries.as_slice());

        // 7. RotateCreatorKey rotating an active key onto itself MUST NOT revoke creator2!
        let rotate_self = log.build_signed_entry(
            &root,
            KeyStateEvent::RotateCreatorKey {
                old_pubkey: creator2.public_key(),
                new_key: CreatorKeyGrant {
                    signing_pubkey: creator2.public_key(),
                    label: "C2-Self".to_string(),
                },
                reason: RevocationReason::ScheduledRotation,
            },
            2056,
        );
        assert_eq!(
            log.verify_and_push(rotate_self),
            Err(KeyLogError::KeyAlreadyRevoked)
        );
        assert!(log.view_ref().is_creator_key_active(&creator2.public_key()));
        assert_eq!(log.view(), snapshot_view);
        assert_eq!(log.entries(), snapshot_entries.as_slice());

        // 8. RotateCreatorKey with unknown old_pubkey
        let rotate_unknown = log.build_signed_entry(
            &root,
            KeyStateEvent::RotateCreatorKey {
                old_pubkey: creator3.public_key(),
                new_key: CreatorKeyGrant {
                    signing_pubkey: creator3.public_key(),
                    label: "C3".to_string(),
                },
                reason: RevocationReason::ScheduledRotation,
            },
            2057,
        );
        assert_eq!(
            log.verify_and_push(rotate_unknown),
            Err(KeyLogError::UnknownKeyToRotate)
        );
        assert_eq!(log.view(), snapshot_view);
        assert_eq!(log.entries(), snapshot_entries.as_slice());
        assert_matches_fresh_replay(&log);
    }

    #[test]
    fn merge_from_bytes_is_atomic_when_later_suffix_entry_fails() {
        let root = Ed25519Keypair::from_seed([30u8; 32]);
        let dev1 = Ed25519Keypair::from_seed([31u8; 32]);
        let dev2 = Ed25519Keypair::from_seed([32u8; 32]);
        let dev3 = Ed25519Keypair::from_seed([33u8; 32]);

        let mut base = KeyStateLog::create_genesis(
            &root,
            DeviceGrant {
                endpoint_id: dev1.public_key(),
                label: "Desktop".to_string(),
                platform: DevicePlatform::Desktop,
            },
            3000,
        );
        let snapshot_view = base.view();
        let snapshot_entries = base.entries().to_vec();

        // Build a valid entry at seq 1, followed by an unauthorized entry at seq 2.
        let mut extended = base.clone();
        extended
            .append_signed(
                &root,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: dev2.public_key(),
                        label: "Valid-Phone".to_string(),
                        platform: DevicePlatform::Android,
                    },
                },
                3010,
            )
            .unwrap();
        let bad_entry_2 = extended.build_signed_entry(
            &dev1, // NOT root!
            KeyStateEvent::AuthorizeDevice {
                device: DeviceGrant {
                    endpoint_id: dev3.public_key(),
                    label: "Forged-Device".to_string(),
                    platform: DevicePlatform::Ios,
                },
            },
            3020,
        );

        let mut raw_entries = extended.entries().to_vec();
        raw_entries.push(bad_entry_2);
        let mut blob = Vec::new();
        blob.extend_from_slice(b"LPKL");
        blob.push(1);
        blob.extend_from_slice(&(raw_entries.len() as u32).to_le_bytes());
        for e in &raw_entries {
            let eb = e.to_bytes();
            blob.extend_from_slice(&(eb.len() as u32).to_le_bytes());
            blob.extend_from_slice(&eb);
        }

        assert_eq!(
            base.merge_from_bytes(&blob),
            Err(KeyLogError::InvalidRootSignature)
        );
        // Entry 1 MUST NOT have been committed.
        assert_eq!(base.entries(), snapshot_entries.as_slice());
        assert_eq!(base.view(), snapshot_view);
        assert!(!base.view_ref().is_device_active(&dev2.public_key()));
    }

    #[test]
    fn merge_from_and_merge_from_bytes_detect_forks_for_shorter_equal_and_longer_logs() {
        let root = Ed25519Keypair::from_seed([40u8; 32]);
        let dev0 = Ed25519Keypair::from_seed([41u8; 32]);
        let dev1 = Ed25519Keypair::from_seed([42u8; 32]);
        let dev2a = Ed25519Keypair::from_seed([43u8; 32]);
        let dev2b = Ed25519Keypair::from_seed([44u8; 32]);
        let dev3 = Ed25519Keypair::from_seed([45u8; 32]);
        let dev4 = Ed25519Keypair::from_seed([46u8; 32]);

        let mut common_prefix = KeyStateLog::create_genesis(
            &root,
            DeviceGrant {
                endpoint_id: dev0.public_key(),
                label: "Desktop".to_string(),
                platform: DevicePlatform::Desktop,
            },
            4000,
        );
        common_prefix
            .append_signed(
                &root,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: dev1.public_key(),
                        label: "Laptop".to_string(),
                        platform: DevicePlatform::Desktop,
                    },
                },
                4010,
            )
            .unwrap();

        // Main branch has 4 entries (seqs 0, 1, 2, 3), diverging at seq 2.
        let mut main_log = common_prefix.clone();
        main_log
            .append_signed(
                &root,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: dev2a.public_key(),
                        label: "BranchA-Seq2".to_string(),
                        platform: DevicePlatform::Android,
                    },
                },
                4020,
            )
            .unwrap();
        main_log
            .append_signed(
                &root,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: dev3.public_key(),
                        label: "BranchA-Seq3".to_string(),
                        platform: DevicePlatform::Ios,
                    },
                },
                4030,
            )
            .unwrap();

        // Shorter forked log (len 3: seqs 0, 1, 2b)
        let mut fork_shorter = common_prefix.clone();
        fork_shorter
            .append_signed(
                &root,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: dev2b.public_key(),
                        label: "BranchB-Seq2".to_string(),
                        platform: DevicePlatform::Xr,
                    },
                },
                4021,
            )
            .unwrap();

        // Equal-length forked log (len 4: seqs 0, 1, 2b, 3b)
        let mut fork_equal = fork_shorter.clone();
        fork_equal
            .append_signed(
                &root,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: dev3.public_key(),
                        label: "BranchB-Seq3".to_string(),
                        platform: DevicePlatform::Ios,
                    },
                },
                4031,
            )
            .unwrap();

        // Longer forked log (len 5: seqs 0, 1, 2b, 3b, 4b)
        let mut fork_longer = fork_equal.clone();
        fork_longer
            .append_signed(
                &root,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: dev4.public_key(),
                        label: "BranchB-Seq4".to_string(),
                        platform: DevicePlatform::HeadlessHost,
                    },
                },
                4041,
            )
            .unwrap();

        for forked in [&fork_shorter, &fork_equal, &fork_longer] {
            let mut target_merge = main_log.clone();
            assert_eq!(
                target_merge.merge_from(forked),
                Err(KeyLogError::EquivocationDetected { seq: 2 })
            );
            assert_eq!(target_merge, main_log);

            let mut target_bytes = main_log.clone();
            assert_eq!(
                target_bytes.merge_from_bytes(&forked.to_bytes()),
                Err(KeyLogError::EquivocationDetected { seq: 2 })
            );
            assert_eq!(target_bytes, main_log);
        }

        // Fork at seq 0 (same root DID, different genesis)
        let fork_genesis = KeyStateLog::create_genesis(
            &root,
            DeviceGrant {
                endpoint_id: dev0.public_key(),
                label: "Different-Genesis".to_string(),
                platform: DevicePlatform::Desktop,
            },
            4999,
        );
        assert_eq!(
            main_log.clone().merge_from(&fork_genesis),
            Err(KeyLogError::EquivocationDetected { seq: 0 })
        );
        assert_eq!(
            main_log.clone().merge_from_bytes(&fork_genesis.to_bytes()),
            Err(KeyLogError::EquivocationDetected { seq: 0 })
        );
    }

    #[test]
    fn compromise_revocation_tracks_reason_and_requires_pre_revocation_anchor() {
        let root = Ed25519Keypair::from_seed([90u8; 32]);
        let dev = Ed25519Keypair::from_seed([91u8; 32]);
        let k1 = Ed25519Keypair::from_seed([92u8; 32]);
        let k2 = Ed25519Keypair::from_seed([93u8; 32]);

        let mut log = KeyStateLog::create_genesis(
            &root,
            DeviceGrant {
                endpoint_id: dev.public_key(),
                label: "Desktop".to_string(),
                platform: DevicePlatform::Desktop,
            },
            1000,
        );
        log.append_signed(
            &root,
            KeyStateEvent::AuthorizeCreatorKey {
                creator_key: CreatorKeyGrant {
                    signing_pubkey: k1.public_key(),
                    label: "K1".to_string(),
                },
            },
            1010,
        )
        .unwrap();

        let log_anchored_hash = blake3_hash(b"record-anchored-in-log");
        let embedded_anchored_hash = blake3_hash(b"record-anchored-embedded");
        let unanchored_hash = blake3_hash(b"record-unanchored");

        // Subkey cannot append AnchorIssuance entries.
        assert_eq!(
            log.append_signed(
                &k1,
                KeyStateEvent::AnchorIssuance {
                    record_hash: log_anchored_hash,
                },
                1025,
            ),
            Err(KeyLogError::InvalidRootSignature)
        );

        // Root DID anchors record in log at seq=2, ts=1025.
        log.append_signed(
            &root,
            KeyStateEvent::AnchorIssuance {
                record_hash: log_anchored_hash,
            },
            1025,
        )
        .unwrap();

        // Rotate K1 -> K2 for SuspectedCompromise at seq=3, ts=1100.
        log.append_signed(
            &root,
            KeyStateEvent::RotateCreatorKey {
                old_pubkey: k1.public_key(),
                new_key: CreatorKeyGrant {
                    signing_pubkey: k2.public_key(),
                    label: "K2".to_string(),
                },
                reason: RevocationReason::SuspectedCompromise,
            },
            1100,
        )
        .unwrap();

        // Post-revocation AnchorIssuance at seq=4 must NOT validate K1.
        let post_rev_hash = blake3_hash(b"record-anchored-too-late");
        log.append_signed(
            &root,
            KeyStateEvent::AnchorIssuance {
                record_hash: post_rev_hash,
            },
            1110,
        )
        .unwrap();

        // Roundtrip through LPKL v1 bytes and verify cached view matches replay.
        let decoded = KeyStateLog::from_bytes(&log.to_bytes()).unwrap();
        assert_eq!(decoded.view(), log.view());
        assert_matches_fresh_replay(&decoded);

        let view = decoded.view_ref();
        assert_eq!(
            view.creator_keys[&k1.public_key()].revocation_reason,
            Some(RevocationReason::SuspectedCompromise)
        );
        assert_eq!(view.creator_keys[&k2.public_key()].revocation_reason, None);

        // Unanchored checks fail for compromise-revoked K1 even within [1, 3).
        assert!(!view.is_creator_key_valid_at(&k1.public_key(), 1, 1020));
        assert!(!view.is_creator_key_valid_at_with_anchor(
            &k1.public_key(),
            1,
            1020,
            &unanchored_hash,
            None,
        ));

        // Log-anchored pre-revocation record succeeds.
        assert!(view.is_creator_key_valid_at_with_anchor(
            &k1.public_key(),
            1,
            1020,
            &log_anchored_hash,
            None,
        ));
        // Log-anchored record whose claimed issuance is AFTER the anchor fails.
        assert!(!view.is_creator_key_valid_at_with_anchor(
            &k1.public_key(),
            1,
            1030,
            &log_anchored_hash,
            None,
        ));
        // Post-revocation log anchor fails.
        assert!(!view.is_creator_key_valid_at_with_anchor(
            &k1.public_key(),
            1,
            1020,
            &post_rev_hash,
            None,
        ));

        // Embedded Root-signed anchor within [issued_at, revoked_at] succeeds.
        let valid_anchor = IssuanceAnchor::sign(&root, embedded_anchored_hash, 1, 1021);
        assert!(view.is_creator_key_valid_at_with_anchor(
            &k1.public_key(),
            1,
            1020,
            &embedded_anchored_hash,
            Some(&valid_anchor),
        ));
        // Embedded anchor dated after revocation fails.
        let late_anchor = IssuanceAnchor::sign(&root, embedded_anchored_hash, 4, 1101);
        assert!(!view.is_creator_key_valid_at_with_anchor(
            &k1.public_key(),
            1,
            1020,
            &embedded_anchored_hash,
            Some(&late_anchor),
        ));
        // Embedded anchor dated earlier than issuance fails.
        let early_anchor = IssuanceAnchor::sign(&root, embedded_anchored_hash, 1, 1019);
        assert!(!view.is_creator_key_valid_at_with_anchor(
            &k1.public_key(),
            1,
            1020,
            &embedded_anchored_hash,
            Some(&early_anchor),
        ));
        // Embedded anchor signed by compromised subkey fails.
        let forged_anchor = IssuanceAnchor::sign(&k1, embedded_anchored_hash, 1, 1021);
        assert!(!view.is_creator_key_valid_at_with_anchor(
            &k1.public_key(),
            1,
            1020,
            &embedded_anchored_hash,
            Some(&forged_anchor),
        ));
    }
}

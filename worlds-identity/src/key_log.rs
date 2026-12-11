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
use crate::crypto::ed25519::{did_key_to_pubkey, ed25519_verify, pubkey_to_did_key, Ed25519Keypair};
use core::fmt;
use std::collections::{HashMap, HashSet};

const LOG_SIGNING_DOMAIN: &[u8] = b"linkpoint-worlds/key-state-log/v1\0";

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

/// Validity window for a creator signing subkey.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatorKeyWindow {
    pub grant: CreatorKeyGrant,
    pub authorized_at_seq: u64,
    pub authorized_at_ts: u64,
    pub revoked_at_seq: Option<u64>,
    pub revoked_at_ts: Option<u64>,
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
}

impl KeyStateView {
    pub fn is_device_active(&self, endpoint_id: &[u8; 32]) -> bool {
        self.active_devices.contains_key(endpoint_id)
            && !self.revoked_devices.contains(endpoint_id)
    }

    pub fn is_creator_key_active(&self, pubkey: &[u8; 32]) -> bool {
        self.creator_keys
            .get(pubkey)
            .is_some_and(|w| w.revoked_at_seq.is_none())
    }

    /// Check whether `creator_pubkey` was authorized to sign assets/receipts at
    /// `issued_at_seq` and `issued_at_ts`. Allows historical assets signed before
    /// a rotation to remain valid while rejecting anything signed after revocation.
    pub fn is_creator_key_valid_at(
        &self,
        creator_pubkey: &[u8; 32],
        issued_at_seq: u64,
        issued_at_ts: u64,
    ) -> bool {
        let Some(window) = self.creator_keys.get(creator_pubkey) else {
            return false;
        };
        if issued_at_seq < window.authorized_at_seq || issued_at_ts < window.authorized_at_ts {
            return false;
        }
        if let Some(rev_seq) = window.revoked_at_seq {
            if issued_at_seq >= rev_seq {
                return false;
            }
        }
        if let Some(rev_ts) = window.revoked_at_ts {
            if issued_at_ts >= rev_ts {
                return false;
            }
        }
        true
    }
}

/// Verified, append-only key-state log for a single Root DID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyStateLog {
    entries: Vec<KeyStateEntry>,
}

impl KeyStateLog {
    /// Create a new log with a Root-signed `Genesis` entry authorizing the initial device.
    pub fn create_genesis(
        root: &Ed25519Keypair,
        initial_device: DeviceGrant,
        timestamp: u64,
    ) -> Self {
        let root_did = root.to_did_key();
        let mut entry = KeyStateEntry {
            seq: 0,
            prev_hash: [0u8; 32],
            root_did,
            timestamp,
            event: KeyStateEvent::Genesis {
                root_pubkey: root.public_key(),
                initial_device,
            },
            root_signature: [0u8; 64],
        };
        entry.root_signature = root.sign(&entry.canonical_unsigned_bytes());
        Self {
            entries: vec![entry],
        }
    }

    pub fn entries(&self) -> &[KeyStateEntry] {
        &self.entries
    }

    pub fn root_did(&self) -> &str {
        &self.entries[0].root_did
    }

    pub fn head_seq(&self) -> u64 {
        self.entries.last().expect("non-empty log").seq
    }

    pub fn head_hash(&self) -> [u8; 32] {
        self.entries.last().expect("non-empty log").entry_hash()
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
        let last = self.entries.last().expect("non-empty log");
        let mut entry = KeyStateEntry {
            seq: last.seq + 1,
            prev_hash: last.entry_hash(),
            root_did: last.root_did.clone(),
            timestamp,
            event,
            root_signature: [0u8; 64],
        };
        entry.root_signature = signer.sign(&entry.canonical_unsigned_bytes());
        entry
    }

    /// Verify and append an externally received entry.
    pub fn verify_and_push(&mut self, entry: KeyStateEntry) -> Result<(), KeyLogError> {
        let mut candidate = self.entries.clone();
        candidate.push(entry);
        let _view = Self::verify_chain(&candidate)?;
        self.entries = candidate;
        Ok(())
    }

    /// Reconstruct and verify a full log from a sequence of entries.
    pub fn from_entries(entries: Vec<KeyStateEntry>) -> Result<Self, KeyLogError> {
        Self::verify_chain(&entries)?;
        Ok(Self { entries })
    }

    /// Merge a newer log for the same Root DID, rejecting equivocation/forks.
    pub fn merge_from(&mut self, other: &KeyStateLog) -> Result<usize, KeyLogError> {
        if self.root_did() != other.root_did() {
            return Err(KeyLogError::RootDidMismatch);
        }
        Self::verify_chain(&other.entries)?;
        let common = self.entries.len().min(other.entries.len());
        for i in 0..common {
            if self.entries[i].entry_hash() != other.entries[i].entry_hash() {
                return Err(KeyLogError::EquivocationDetected { seq: i as u64 });
            }
        }
        if other.entries.len() > self.entries.len() {
            let added = other.entries.len() - self.entries.len();
            self.entries = other.entries.clone();
            Ok(added)
        } else {
            Ok(0)
        }
    }

    /// Project the current verified [`KeyStateView`].
    pub fn view(&self) -> KeyStateView {
        Self::verify_chain(&self.entries).expect("KeyStateLog invariant holds")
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
        if bytes.len() < 9 || &bytes[0..4] != b"LPKL" || bytes[4] != 1 {
            return Err(KeyLogError::MalformedEntry);
        }
        let mut c = Cursor::new(&bytes[5..]);
        let count = c.read_u32()? as usize;
        let mut entries = Vec::with_capacity(count.min(1024));
        for _ in 0..count {
            let len = c.read_u32()? as usize;
            let slice = c.read_exact(len)?;
            entries.push(KeyStateEntry::from_bytes(slice)?);
        }
        if !c.is_empty() {
            return Err(KeyLogError::MalformedEntry);
        }
        Self::from_entries(entries)
    }

    fn verify_chain(entries: &[KeyStateEntry]) -> Result<KeyStateView, KeyLogError> {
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
        if !ed25519_verify(
            &root_pubkey,
            &genesis.canonical_unsigned_bytes(),
            &genesis.root_signature,
        ) {
            return Err(KeyLogError::InvalidRootSignature);
        }

        let mut active_devices = HashMap::new();
        let mut revoked_devices = HashSet::new();
        let mut creator_keys: HashMap<[u8; 32], CreatorKeyWindow> = HashMap::new();
        active_devices.insert(initial_device.endpoint_id, initial_device);

        let mut prev_hash = genesis.entry_hash();
        let mut head_seq = 0u64;

        for (idx, entry) in entries.iter().enumerate().skip(1) {
            let expected_seq = idx as u64;
            if entry.seq != expected_seq {
                return Err(KeyLogError::SequenceMismatch {
                    expected: expected_seq,
                    found: entry.seq,
                });
            }
            if entry.root_did != expected_did {
                return Err(KeyLogError::RootDidMismatch);
            }
            if entry.prev_hash != prev_hash {
                return Err(KeyLogError::PrevHashMismatch);
            }
            if !ed25519_verify(
                &root_pubkey,
                &entry.canonical_unsigned_bytes(),
                &entry.root_signature,
            ) {
                return Err(KeyLogError::InvalidRootSignature);
            }

            match &entry.event {
                KeyStateEvent::Genesis { .. } => return Err(KeyLogError::InvalidGenesis),
                KeyStateEvent::AuthorizeDevice { device } => {
                    if revoked_devices.contains(&device.endpoint_id) {
                        return Err(KeyLogError::KeyAlreadyRevoked);
                    }
                    active_devices.insert(device.endpoint_id, device.clone());
                }
                KeyStateEvent::RevokeDevice { endpoint_id, .. } => {
                    active_devices.remove(endpoint_id);
                    revoked_devices.insert(*endpoint_id);
                }
                KeyStateEvent::AuthorizeCreatorKey { creator_key } => {
                    if let Some(existing) = creator_keys.get(&creator_key.signing_pubkey) {
                        if existing.revoked_at_seq.is_some() {
                            return Err(KeyLogError::KeyAlreadyRevoked);
                        }
                    }
                    creator_keys.insert(
                        creator_key.signing_pubkey,
                        CreatorKeyWindow {
                            grant: creator_key.clone(),
                            authorized_at_seq: entry.seq,
                            authorized_at_ts: entry.timestamp,
                            revoked_at_seq: None,
                            revoked_at_ts: None,
                        },
                    );
                }
                KeyStateEvent::RotateCreatorKey {
                    old_pubkey,
                    new_key,
                    ..
                } => {
                    let old_window = creator_keys
                        .get_mut(old_pubkey)
                        .ok_or(KeyLogError::UnknownKeyToRotate)?;
                    if old_window.revoked_at_seq.is_some() {
                        return Err(KeyLogError::UnknownKeyToRotate);
                    }
                    old_window.revoked_at_seq = Some(entry.seq);
                    old_window.revoked_at_ts = Some(entry.timestamp);

                    if let Some(existing_new) = creator_keys.get(&new_key.signing_pubkey) {
                        if existing_new.revoked_at_seq.is_some() {
                            return Err(KeyLogError::KeyAlreadyRevoked);
                        }
                    }
                    creator_keys.insert(
                        new_key.signing_pubkey,
                        CreatorKeyWindow {
                            grant: new_key.clone(),
                            authorized_at_seq: entry.seq,
                            authorized_at_ts: entry.timestamp,
                            revoked_at_seq: None,
                            revoked_at_ts: None,
                        },
                    );
                }
            }

            prev_hash = entry.entry_hash();
            head_seq = entry.seq;
        }

        Ok(KeyStateView {
            root_did: expected_did,
            root_pubkey,
            head_seq,
            head_hash: prev_hash,
            active_devices,
            revoked_devices,
            creator_keys,
        })
    }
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
}

//! QR code + `iroh` ticket flow for delegated second-device pairing.
//!
//! Designed to complete in **<= 4 user actions** once both devices are online:
//! 1. Host (e.g., desktop) taps "Pair new device" -> displays short-lived QR URI
//!    `lpworld-pair://v1/<base64url(ticket)>`.
//! 2. New client (e.g., `Linkpoint-Android`) scans QR -> validates ticket TTL
//!    and signature, generates its own local Ed25519 keypair (never leaves device).
//! 3. New client connects over `iroh` to `host_endpoint_id` and sends a signed
//!    [`PairingRequest`] proving possession of its local device keypair.
//! 4. Host verifies the challenge signature, user taps "Approve" (unlocking
//!    Root DID locally), appends a Root-signed `AuthorizeDevice` entry to the
//!    [`KeyStateLog`], and returns [`PairingResponse`] with synced receipts and
//!    profile — **never** exporting the Root DID private key.

use crate::crypto::ed25519::{ed25519_verify, Ed25519Keypair};
use crate::crypto::rng::random_bytes;
use crate::crypto::{base64url_decode, base64url_encode};
use crate::key_log::{DeviceGrant, DevicePlatform, KeyLogError, KeyStateEvent, KeyStateLog};
use crate::vault::{AvatarProfile, StoredReceipt};
use core::fmt;
use std::collections::{HashMap, HashSet};

const TICKET_URI_PREFIX: &str = "lpworld-pair://v1/";
const TICKET_SIGN_DOMAIN: &[u8] = b"linkpoint-worlds/pairing-ticket/v1\0";
const REQUEST_SIGN_DOMAIN: &[u8] = b"linkpoint-worlds/pairing-request/v1\0";

/// Default pairing ticket lifetime: 5 minutes (300 seconds).
pub const DEFAULT_PAIRING_TTL_SECS: u64 = 300;

/// Short-lived pairing ticket encoded as a QR code URI (`lpworld-pair://v1/...`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingTicket {
    pub ticket_id: [u8; 16],
    pub root_did: String,
    pub host_endpoint_id: [u8; 32],
    pub relay_url: String,
    pub ephemeral_challenge: [u8; 32],
    pub expires_at: u64,
    pub host_signature: [u8; 64],
}

impl PairingTicket {
    fn unsigned_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(TICKET_SIGN_DOMAIN);
        buf.extend_from_slice(&self.ticket_id);
        write_str(&mut buf, &self.root_did);
        buf.extend_from_slice(&self.host_endpoint_id);
        write_str(&mut buf, &self.relay_url);
        buf.extend_from_slice(&self.ephemeral_challenge);
        buf.extend_from_slice(&self.expires_at.to_le_bytes());
        buf
    }

    pub fn to_qr_uri(&self) -> String {
        let mut buf = self.unsigned_bytes();
        buf.extend_from_slice(&self.host_signature);
        format!("{TICKET_URI_PREFIX}{}", base64url_encode(&buf))
    }

    pub fn from_qr_uri(uri: &str) -> Result<Self, PairingError> {
        let encoded = uri
            .strip_prefix(TICKET_URI_PREFIX)
            .ok_or(PairingError::MalformedTicket)?;
        let bytes = base64url_decode(encoded).map_err(|_| PairingError::MalformedTicket)?;
        if !bytes.starts_with(TICKET_SIGN_DOMAIN) {
            return Err(PairingError::MalformedTicket);
        }
        let mut c = Cursor::new(&bytes[TICKET_SIGN_DOMAIN.len()..]);
        let ticket_id: [u8; 16] = c.read_array()?;
        let root_did = c.read_str()?;
        let host_endpoint_id: [u8; 32] = c.read_array()?;
        let relay_url = c.read_str()?;
        let ephemeral_challenge: [u8; 32] = c.read_array()?;
        let expires_at = c.read_u64()?;
        let host_signature: [u8; 64] = c.read_array()?;
        if !c.is_empty() {
            return Err(PairingError::MalformedTicket);
        }
        let ticket = Self {
            ticket_id,
            root_did,
            host_endpoint_id,
            relay_url,
            ephemeral_challenge,
            expires_at,
            host_signature,
        };
        if !ticket.verify_signature() {
            return Err(PairingError::InvalidTicketSignature);
        }
        Ok(ticket)
    }

    pub fn verify_signature(&self) -> bool {
        ed25519_verify(
            &self.host_endpoint_id,
            &self.unsigned_bytes(),
            &self.host_signature,
        )
    }
}

/// Request sent by the joining device (e.g. `Linkpoint-Android`) over `iroh`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingRequest {
    pub ticket_id: [u8; 16],
    pub device_endpoint_id: [u8; 32],
    pub device_label: String,
    pub platform: DevicePlatform,
    pub challenge_signature: [u8; 64],
}

impl PairingRequest {
    /// Build a signed pairing request on the new device after scanning the QR URI.
    ///
    /// The new device signs `(ticket_id || ephemeral_challenge || device_endpoint_id)`
    /// with its local device private key (proof of possession).
    pub fn create_from_ticket(
        ticket: &PairingTicket,
        new_device_keypair: &Ed25519Keypair,
        device_label: String,
        platform: DevicePlatform,
        now: u64,
    ) -> Result<Self, PairingError> {
        if !ticket.verify_signature() {
            return Err(PairingError::InvalidTicketSignature);
        }
        if now > ticket.expires_at {
            return Err(PairingError::TicketExpired);
        }
        let msg = challenge_payload(
            &ticket.ticket_id,
            &ticket.ephemeral_challenge,
            &new_device_keypair.public_key(),
        );
        let challenge_signature = new_device_keypair.sign(&msg);
        Ok(Self {
            ticket_id: ticket.ticket_id,
            device_endpoint_id: new_device_keypair.public_key(),
            device_label,
            platform,
            challenge_signature,
        })
    }
}

/// Response returned by the host device after user approval.
///
/// Contains ONLY public key-state log, avatar profile, and synced purchase
/// receipts — NEVER the Root DID private key or recovery phrase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingResponse {
    pub root_did: String,
    pub key_state_log: KeyStateLog,
    pub profile: AvatarProfile,
    pub synced_receipts: Vec<StoredReceipt>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingError {
    MalformedTicket,
    InvalidTicketSignature,
    TicketExpired,
    UnknownOrConsumedTicket,
    InvalidDeviceChallengeSignature,
    RngFailed,
    KeyLog(KeyLogError),
}

impl fmt::Display for PairingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PairingError::MalformedTicket => {
                write!(f, "QR pairing code is invalid or corrupted. Generate a new pairing QR code on your signed-in device.")
            }
            PairingError::InvalidTicketSignature => {
                write!(f, "Pairing ticket signature could not be verified. Reject this code and generate a fresh QR code.")
            }
            PairingError::TicketExpired => {
                write!(f, "Pairing QR code has expired. Generate a fresh pairing code on your signed-in device.")
            }
            PairingError::UnknownOrConsumedTicket => {
                write!(f, "Pairing ticket was already used or not recognized. Generate a new pairing code.")
            }
            PairingError::InvalidDeviceChallengeSignature => {
                write!(
                    f,
                    "Joining device failed proof-of-possession check. Retry pairing."
                )
            }
            PairingError::RngFailed => {
                write!(f, "Failed to generate secure random pairing challenge.")
            }
            PairingError::KeyLog(e) => {
                write!(f, "Failed to authorize device in key-state log: {e}")
            }
        }
    }
}

impl std::error::Error for PairingError {}

/// Stateful host-side pairing coordinator with one-time ticket consumption and TTL.
pub struct PairingHost {
    pending: HashMap<[u8; 16], PairingTicket>,
    consumed: HashSet<[u8; 16]>,
}

impl Default for PairingHost {
    fn default() -> Self {
        Self::new()
    }
}

impl PairingHost {
    pub fn new() -> Self {
        Self {
            pending: HashMap::new(),
            consumed: HashSet::new(),
        }
    }

    /// Action 1 (Host): create a short-lived QR pairing ticket signed by the host's active device key.
    pub fn issue_ticket(
        &mut self,
        root_did: &str,
        host_device_keypair: &Ed25519Keypair,
        relay_url: String,
        now: u64,
        ttl_secs: u64,
    ) -> Result<PairingTicket, PairingError> {
        let ticket_id = random_bytes::<16>().map_err(|_| PairingError::RngFailed)?;
        let ephemeral_challenge = random_bytes::<32>().map_err(|_| PairingError::RngFailed)?;
        let mut ticket = PairingTicket {
            ticket_id,
            root_did: root_did.to_string(),
            host_endpoint_id: host_device_keypair.public_key(),
            relay_url,
            ephemeral_challenge,
            expires_at: now.saturating_add(ttl_secs),
            host_signature: [0u8; 64],
        };
        ticket.host_signature = host_device_keypair.sign(&ticket.unsigned_bytes());
        self.pending.insert(ticket_id, ticket.clone());
        Ok(ticket)
    }

    /// Action 4 (Host): verify the joining device's proof of possession, append
    /// a Root-signed `AuthorizeDevice` entry, and return the non-secret sync payload.
    pub fn approve_request(
        &mut self,
        request: &PairingRequest,
        root_keypair: &Ed25519Keypair,
        key_log: &mut KeyStateLog,
        profile: AvatarProfile,
        receipts: Vec<StoredReceipt>,
        now: u64,
    ) -> Result<PairingResponse, PairingError> {
        if self.consumed.contains(&request.ticket_id) {
            return Err(PairingError::UnknownOrConsumedTicket);
        }
        let ticket = self
            .pending
            .get(&request.ticket_id)
            .ok_or(PairingError::UnknownOrConsumedTicket)?
            .clone();
        if now > ticket.expires_at {
            self.pending.remove(&request.ticket_id);
            return Err(PairingError::TicketExpired);
        }

        let msg = challenge_payload(
            &ticket.ticket_id,
            &ticket.ephemeral_challenge,
            &request.device_endpoint_id,
        );
        if !ed25519_verify(
            &request.device_endpoint_id,
            &msg,
            &request.challenge_signature,
        ) {
            return Err(PairingError::InvalidDeviceChallengeSignature);
        }

        // Consume ticket so it cannot be replayed.
        self.pending.remove(&request.ticket_id);
        self.consumed.insert(request.ticket_id);

        key_log
            .append_signed(
                root_keypair,
                KeyStateEvent::AuthorizeDevice {
                    device: DeviceGrant {
                        endpoint_id: request.device_endpoint_id,
                        label: request.device_label.clone(),
                        platform: request.platform,
                    },
                },
                now,
            )
            .map_err(PairingError::KeyLog)?;

        Ok(PairingResponse {
            root_did: key_log.root_did().to_string(),
            key_state_log: key_log.clone(),
            profile,
            synced_receipts: receipts,
        })
    }
}

fn challenge_payload(
    ticket_id: &[u8; 16],
    ephemeral_challenge: &[u8; 32],
    device_endpoint_id: &[u8; 32],
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(REQUEST_SIGN_DOMAIN.len() + 16 + 32 + 32);
    buf.extend_from_slice(REQUEST_SIGN_DOMAIN);
    buf.extend_from_slice(ticket_id);
    buf.extend_from_slice(ephemeral_challenge);
    buf.extend_from_slice(device_endpoint_id);
    buf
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

    fn read_exact(&mut self, n: usize) -> Result<&'a [u8], PairingError> {
        if self.pos + n > self.data.len() {
            return Err(PairingError::MalformedTicket);
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N], PairingError> {
        let s = self.read_exact(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(s);
        Ok(out)
    }

    fn read_u32(&mut self) -> Result<u32, PairingError> {
        Ok(u32::from_le_bytes(self.read_array::<4>()?))
    }

    fn read_u64(&mut self) -> Result<u64, PairingError> {
        Ok(u64::from_le_bytes(self.read_array::<8>()?))
    }

    fn read_str(&mut self) -> Result<String, PairingError> {
        let len = self.read_u32()? as usize;
        let bytes = self.read_exact(len)?.to_vec();
        String::from_utf8(bytes).map_err(|_| PairingError::MalformedTicket)
    }
}

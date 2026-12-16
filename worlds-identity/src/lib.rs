//! Linkpoint Worlds — Encrypted Recovery Phrase Vault & Delegated Device Pairing.
//!
//! Zero-dependency pure-Rust implementation of the Linkpoint Worlds identity
//! layer:
//! - Root DID (`did:key:z6Mk...`) separated from delegated device subkeys
//!   (`iroh` `EndpointId`) and creator signing subkeys.
//! - 24-word BIP-39 recovery phrase generation, checksum validation, and
//!   deterministic Root DID derivation (`PBKDF2-HMAC-SHA512` + `HKDF-SHA256`).
//! - Client-side encrypted vault (`lpvault/v1`) using Argon2id (RFC 9106) or
//!   Passkey PRF + XChaCha20-Poly1305 AEAD.
//! - Short-lived QR code + `iroh` delegated device pairing without exporting
//!   the root private key.
//! - Root-signed, append-only BLAKE3 hash-chained key-state log with
//!   `iroh-blobs` replication, `EndpointId` revocation enforcement, and
//!   marketplace receipt/provenance verification across creator key rotations.
//! - Onboarding backup verification gate prior to paid purchases or creator
//!   asset uploads.

pub mod backup_gate;
pub mod crypto;
pub mod federation;
pub mod key_log;
pub mod mnemonic;
pub mod pairing;
pub mod vault;

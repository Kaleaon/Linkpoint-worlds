# worlds-identity

Encrypted recovery phrase vault, Root DID key-state log, and delegated device
pairing for Linkpoint Worlds. Spec:
[../docs/IDENTITY-RECOVERY.md](../docs/IDENTITY-RECOVERY.md).

## Layout

- `src/crypto/` — zero-dependency, RFC-verified pure-Rust cryptographic
  primitives:
  - `sha2.rs` — SHA-256, SHA-512, HMAC, HKDF-SHA256, PBKDF2-HMAC-SHA512
  - `blake2b.rs` — BLAKE2b (RFC 7693)
  - `blake3.rs` — BLAKE3 content addressing & log hash chaining
  - `argon2id.rs` — Argon2id (RFC 9106) memory-hard KDF
  - `chacha20poly1305.rs` — ChaCha20-Poly1305 & XChaCha20-Poly1305 AEAD (RFC 8439)
  - `ed25519.rs` — Ed25519 signatures (RFC 8032) & `did:key:z6Mk...` codec
  - `rng.rs` — OS CSPRNG (`/dev/urandom` on Unix, `BCryptGenRandom` on Windows)
- `src/mnemonic.rs` — 24-word BIP-39 recovery phrase generation, checksum
  validation, and deterministic Root DID derivation.
- `src/vault.rs` — `lpvault/v1` client-side encrypted vault (Argon2id passphrase
  or Passkey PRF + XChaCha20-Poly1305 with authenticated header AAD).
- `src/key_log.rs` — Root-signed, append-only BLAKE3 hash-chained key-state log
  (`Genesis`, `AuthorizeDevice`, `RevokeDevice`, `AuthorizeCreatorKey`,
  `RotateCreatorKey`) with Root-only signing enforcement and fork detection.
- `src/pairing.rs` — Short-lived QR code (`lpworld-pair://v1/...`) and `iroh`
  challenge-response delegated device pairing with replay protection and zero
  root private key export.
- `src/federation.rs` — BLAKE3 content-addressed `BlobStore` (`iroh-blobs`
  model), federated world `EndpointId` admission control, and marketplace
  verification of creator provenance & purchase receipts across key rotations.
- `src/backup_gate.rs` — Onboarding backup verification gate prior to first paid
  marketplace purchase or first creator asset upload.
- `tests/acceptance.rs` — End-to-end tests covering all 5 acceptance criteria.

## Verify

```sh
bash worlds-identity/verify.sh
```

Compiles with `-D warnings` and runs all unit tests (including official
NIST/RFC cryptographic test vectors) and acceptance tests offline with zero
external dependencies.

## Honest limits

- `Wordlist::from_official_bip39_english` verifies the canonical BIP-39 English
  wordlist SHA-256 digest (`2f5eed53...`); offline tests use
  `Wordlist::embedded_offline()` until `bip39-english.txt` is bundled by shells.
- `BlobStore` models `iroh-blobs` BLAKE3 content addressing in-memory; live QUIC
  transport wiring lands alongside `worlds-core` (Track B, slice B1/B2).
- Platform Keystore / Android Keystore and WebAuthn/CTAP2 Passkey PRF calls are
  provided by viewer shells at the FFI boundary.

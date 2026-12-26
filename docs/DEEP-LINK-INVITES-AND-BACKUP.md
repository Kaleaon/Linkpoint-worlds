# Deep-Link Invites & Identity Backup (Decision D19)

This document describes the deep-link world invite protocol, static HTTPS `#fragment` redirect page, and unified identity backup architecture implemented on top of the zero-dependency pure-Rust `worlds-identity` crate across `worlds-core/` (Rust), `crates/worlds-identity-wasm/` (WASM), and `web/invite-client/` (static web redirect + onboarding UI). See also `docs/DECISIONS.md` (Decision D19) and `docs/IDENTITY-RECOVERY.md`.

## 1. Silent First-Launch DID Identity & Delegated Device Subkeys

- On first launch, `worlds_core::identity::ensure_first_launch_identity` generates 256 bits of CSPRNG entropy (equivalent to a 24-word official BIP-39 recovery phrase) and stores it in the device's segregated federated keychain namespace `linkpoint.worlds.federated.did.v1` (preserving TPV isolation from Second Life credentials — never stored under `cache/sl/`).
- The permanent Root DID (`did:key:z6Mk...`, Ed25519 multicodec `0xed 0x01 || pubkey` in base58btc) is derived via `worlds-identity` (`RecoveryPhrase::to_root_keypair()` using PBKDF2-HMAC-SHA512 / BIP-39 seed derivation + domain-separated root key derivation).
- Network transport peers (`worlds-lobby` and `src/net.rs`) persist a delegated device subkey (`identity.key`, mode `0600`) alongside the segregated federated root key (`federated/root.key`, mode `0600`) and genesis `KeyStateLog`, preserving a stable `iroh::EndpointId` and Root DID across restarts.
- First-run onboarding never blocks a player from entering a world to configure backups. `worlds_identity::BackupGate` enforces backup completion only before high-value actions (paid purchases or creator asset uploads).

## 2. Deep-Link & HTTPS Fragment Invites

- Hosts start either a **1-to-1 (`direct`)** session or an **8+ player `iroh-gossip` (`gossip_swarm`)** session from the UI.
- `worlds_core::signed_invite::InvitePayload` packages the encoded host ticket (`lpticket1_...`), 32-byte `topic_id`, world name, manifold kind, radius, random `world_seed`, host Ed25519 public key, `issued_at`, optional `expires_at`, and an RFC 8032 Ed25519 signature into a compact URL-safe Base64 token:
  - **OS Deep Link**: `linkpoint://join#<compact>`
  - **HTTPS Redirect URL**: `https://linkpoint.world/join#<compact>`
  - **QR Code**: Crisp SVG encoding the HTTPS fragment URL (`render_qr_svg`).
- **Fragment privacy invariant**: The HTTPS URL always places the encoded payload strictly inside the URL fragment (`#<compact>`), never in the path or query string. Because browsers do not transmit URL fragments to HTTP servers, the static redirect host (`web/invite/index.html`) never observes or logs peer session addresses.
- **Pre-dial verification**: `worlds_core::signed_invite::parse_join_input` verifies payload size, protocol version (`v == 1`), metadata bounds, Ed25519 signature (before expiry checks and before dialing any peer), and expiration, while preserving backward-compatible parsing of raw `lpticket1_` tickets.
- **Plain-language UX**: User-facing labels and error states (expired host, invalid link, offline peer) use plain language with Retry / Paste Invite Code actions (`InviteRecoveryAction`) and never expose protocol jargon (`EndpointTicket`, `ALPN`, `TopicId`). Raw connection details are only visible inside a collapsed-by-default "Advanced" toggle.

## 3. Unified Backup & Recovery (`worlds-identity` / `lpvault/v1`)

All native Rust and browser WASM clients share one cryptographic implementation (`worlds-identity`, compiled to `wasm32-unknown-unknown` via `crates/worlds-identity-wasm` for `web/invite-client/`):

- **24-Word Official BIP-39 Recovery Phrase**:
  - Uses the official 2048-word English BIP-39 wordlist (256-bit entropy + 8-bit SHA-256 checksum).
  - Deterministically reconstructs the exact same Root DID (`did:key:z6Mk...`) across Rust desktop/mobile and browser WASM clients.
- **Encrypted Vault File (`.lpvault` — `lpvault/v1`)**:
  - **Passphrase mode**: Derives a 32-byte key via `Argon2id` (memory-hard KDF, `m=65536 KiB`, `t=3`, `p=1`) and encrypts the vault payload with `XChaCha20-Poly1305` authenticated against the vault header + Root DID.
  - **Passkey PRF mode**: Derives a 32-byte key from a WebAuthn/Passkey PRF output via domain-separated `HKDF-SHA256` and encrypts the vault payload with `XChaCha20-Poly1305`.
  - In `web/invite-client/`, Argon2id sealing and unlocking execute off the main thread inside a dedicated ES module Web Worker (`web/invite-client/crypto-worker.js`) loading the compiled WASM module so the UI remains responsive.
  - Plaintext private keys, recovery phrases, and passphrases never leave the client device.
- **Read-Only Legacy `.lpkey.json` Migration**:
  - New backups are **never** written in the deprecated `linkpoint-recovery-kit-v1` (`.lpkey.json`) PBKDF2/AES-GCM format.
  - Existing `.lpkey.json` files can still be imported read-only in both `worlds-core` (`import_legacy_recovery_kit`) and `web/invite-client/`, displaying a plain-language deprecation notice and prompting the user to immediately export a new 24-word BIP-39 phrase or `.lpvault` (`lpvault/v1`) backup.
- **Verified Restore**:
  - From the start screen's **"Restore Identity"** flow, every restore method decrypts/derives the Root DID, verifies a real Ed25519 sign+verify challenge (using `worlds-identity` in both Rust and WASM), persists the identity into the segregated federated storage, and unlocks avatar, inventory, and verified purchase receipts.

## 4. OS Deep-Link Handler Registration

`packaging/uri-handlers/` is the single source of OS scheme manifests for `linkpoint://join`:

- **Linux**: `packaging/uri-handlers/linux/linkpoint-worlds.desktop` + `install-linux.sh` (`MimeType=x-scheme-handler/linkpoint;`, `Exec=worlds-lobby %u`)
- **macOS**: `packaging/uri-handlers/macos/Info.plist` (`CFBundleURLTypes`, `app.linkpoint.worlds.invite`, `linkpoint`)
- **iOS**: `packaging/uri-handlers/ios/Info-iOS.plist` (`CFBundleURLTypes`, `app.linkpoint.worlds.invite`, `linkpoint`)
- **Windows**: `packaging/uri-handlers/windows/linkpoint-uri.reg` (`HKCU\Software\Classes\linkpoint`)
- **Android**: `packaging/uri-handlers/android/AndroidManifest-intent-filter.xml` (`<intent-filter>` for `linkpoint://join`)

## 5. Verification

```sh
# Zero-dependency identity crate (native + wasm32)
cargo test -p worlds-identity
cargo check -p worlds-identity --target wasm32-unknown-unknown

# Rust core crate unit + integration tests & clippy
cargo clippy -p worlds-core --all-targets -- -D warnings && cargo test -p worlds-core

# Rebuild WASM bundle for web/invite-client
./web/invite-client/build-wasm.sh

# Static web redirect & onboarding client
python3 -m http.server 8080 --directory web/invite-client
# Open http://127.0.0.1:8080/index.html
```

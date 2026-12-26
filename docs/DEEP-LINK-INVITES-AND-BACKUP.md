# Deep-Link Invites & Passkey DID Backup

This document describes the deep-link world invite protocol, static HTTPS `#fragment` redirect page, and passkey / local recovery kit DID backup implemented in `worlds-core/` (Rust) and `web/invite-client/` (static web redirect + onboarding UI).

## 1. Silent First-Launch DID Identity

- On first launch, `worlds_core::identity::ensure_first_launch_identity` generates a 128-bit `MasterSeed` via OS CSPRNG and stores it in the device's secure keychain under the segregated federated namespace `linkpoint.worlds.federated.did.v1` (preserving TPV isolation from Second Life credentials).
- The Ed25519 signing key is derived deterministically via `HKDF-SHA256(ikm=seed, salt="linkpoint-worlds:did:v1", info="ed25519-root-key")` and encoded as a W3C `did:key:z6Mk...` identifier (`0xed 0x01 || pubkey` in base58btc).
- First-run onboarding never blocks a player from entering a world to configure backups; the non-blocking **"Protect Your Identity"** prompt appears only after the player completes their first world session.

## 2. Deep-Link & HTTPS Fragment Invites

- Hosts start either a **1-to-1 (`direct`)** session or an **8+ player `iroh-gossip` (`gossip_swarm`)** session from the UI.
- `worlds_core::signed_invite::InvitePayload` packages the encoded host ticket (`lpticket1_...`), 32-byte `topic_id`, world name, manifold kind, radius, random `world_seed`, host Ed25519 public key, `issued_at`, optional `expires_at`, and an RFC 8032 Ed25519 signature into a compact URL-safe Base64 token:
  - **OS Deep Link**: `linkpoint://join#<compact>`
  - **HTTPS Redirect URL**: `https://linkpoint.world/join#<compact>`
  - **QR Code**: Crisp SVG encoding the HTTPS fragment URL (`render_qr_svg`).
- **Fragment privacy invariant**: The HTTPS URL always places the encoded payload strictly inside the URL fragment (`#<compact>`), never in the path or query string. Because browsers do not transmit URL fragments to HTTP servers, the static redirect host (`web/invite/index.html`) never observes or logs peer session addresses.
- **Pre-dial verification**: `worlds_core::signed_invite::parse_join_input` verifies payload size, protocol version (`v == 1`), metadata bounds, Ed25519 signature (before expiry checks and before dialing any peer), and expiration, while preserving backward-compatible parsing of raw `lpticket1_` tickets.
- **Plain-language UX**: User-facing labels and error states (expired host, invalid link, offline peer) use plain language with Retry / Paste Invite Code actions (`InviteRecoveryAction`) and never expose protocol jargon (`EndpointTicket`, `ALPN`, `TopicId`). Raw connection details are only visible inside a collapsed-by-default "Advanced" toggle.

## 3. Passkey PRF & Offline Recovery Kit Backup

- **Passkey PRF / OS Cloud Keychain (`PasskeyBackupEnvelope`)**:
  - Derives an AES-256-GCM key via `HKDF-SHA256(ikm=prf_secret, salt=random_16B, info="linkpoint-worlds:passkey-backup:v1")`.
  - Encrypts the 128-bit `MasterSeed` with `AAD = did` so the ciphertext is bound to the exact DID.
  - Safe to sync via OS cloud passkey storage; unencrypted private keys never leave the device.
- **Offline Local Recovery Kit**:
  - **12-word recovery phrase**: BIP-39 checksummed 12-word phrase (Rust) / checksummed 12-word phrase (Web) that deterministically reconstructs the exact same `MasterSeed` and `did:key`.
  - **Passphrase-encrypted file (`.lpkey.json`)**: `PBKDF2-HMAC-SHA256` (100,000 iterations) + `AES-256-GCM` with `AAD = did`.
- **Verified Restore**:
  - From the start screen's **"Restore Identity"** flow, every restore method decrypts/derives the DID, verifies a fresh Ed25519 sign+verify challenge, persists the seed into the segregated federated keychain, and unlocks avatar, inventory, and verified purchase receipts.

## 4. OS Deep-Link Handler Registration

`packaging/uri-handlers/` is the single source of OS scheme manifests for `linkpoint://join`:

- **Linux**: `packaging/uri-handlers/linux/linkpoint-worlds.desktop` + `install-linux.sh` (`MimeType=x-scheme-handler/linkpoint;`, `Exec=worlds-lobby %u`)
- **macOS**: `packaging/uri-handlers/macos/Info.plist` (`CFBundleURLTypes`, `app.linkpoint.worlds.invite`, `linkpoint`)
- **iOS**: `packaging/uri-handlers/ios/Info-iOS.plist` (`CFBundleURLTypes`, `app.linkpoint.worlds.invite`, `linkpoint`)
- **Windows**: `packaging/uri-handlers/windows/linkpoint-uri.reg` (`HKCU\Software\Classes\linkpoint`)
- **Android**: `packaging/uri-handlers/android/AndroidManifest-intent-filter.xml` (`<intent-filter>` for `linkpoint://join`)

## 5. Verification

```sh
# Rust core crate unit + integration tests & clippy
cd worlds-core && cargo clippy --all-targets -- -D warnings && cargo test

# Static web redirect & onboarding client
python3 -m http.server 8080 --directory web/invite-client
# Open http://127.0.0.1:8080/index.html
```

# Deep-Link Invites & Passkey DID Backup

This document describes the deep-link world invite protocol, static HTTPS `#fragment` redirect page, and passkey / local recovery kit DID backup implemented in `worlds-core/` (Rust) and `web/invite-client/` (static web redirect + onboarding UI).

## 1. Silent First-Launch DID Identity

- On first launch, `worlds_core::identity::ensure_first_launch_identity` generates a 128-bit `MasterSeed` via OS CSPRNG and stores it in the device's secure keychain under the segregated federated namespace `linkpoint.worlds.federated.did.v1` (preserving TPV isolation from Second Life credentials).
- The Ed25519 signing key is derived deterministically via `HKDF-SHA256(ikm=seed, salt="linkpoint-worlds:did:v1", info="ed25519-root-key")` and encoded as a W3C `did:key:z6Mk...` identifier (`0xed 0x01 || pubkey` in base58btc).
- First-run onboarding never blocks a player from entering a world to configure backups; the non-blocking **"Protect Your Identity"** prompt appears only after the player completes their first world session.

## 2. Deep-Link & HTTPS Fragment Invites

- Hosts start either a **1-to-1 (`direct`)** session or an **8+ player `iroh-gossip` (`gossip_swarm`)** session from the UI.
- `InvitePayload` packages the `iroh` ticket, session mode, optional `topic_id`, world name, host name, and optional expiration timestamp into a compact URL-safe Base64 token:
  - **OS Deep Link**: `linkpoint://join?t=<compact>`
  - **HTTPS Redirect URL**: `https://join.linkpoint.worlds/#t=<compact>`
  - **QR Code**: Crisp SVG encoding the HTTPS fragment URL.
- **Fragment privacy invariant**: The HTTPS URL always places the encoded payload strictly inside the URL fragment (`#t=...`), never in the path or query string. Because browsers do not transmit URL fragments to HTTP servers, the static redirect host (`web/invite-client/join.html`) never observes or logs peer session addresses.
- **Plain-language UX**: User-facing labels and error states (expired host, invalid link, offline peer) use plain language with Retry / Paste Invite Code actions and never expose protocol jargon (`EndpointTicket`, `ALPN`, `TopicId`). Raw connection details are only visible inside a collapsed-by-default "Advanced" toggle.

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

`worlds_core::deeplink` provides ready-to-use handler registration snippets for:

- **Linux**: XDG `.desktop` (`MimeType=x-scheme-handler/linkpoint;`)
- **macOS**: `Info.plist` `CFBundleURLTypes` (`linkpoint`)
- **Windows**: `HKCU\Software\Classes\linkpoint`
- **Android**: `AndroidManifest.xml` `<intent-filter>` for `linkpoint://join`

## 5. Verification

```sh
# Rust core crate unit + integration tests & clippy
cd worlds-core && cargo clippy --all-targets -- -D warnings && cargo test

# Static web redirect & onboarding client
python3 -m http.server 8080 --directory web/invite-client
# Open http://127.0.0.1:8080/index.html
```

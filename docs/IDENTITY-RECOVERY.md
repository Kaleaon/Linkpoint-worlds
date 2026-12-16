# Encrypted Recovery Phrase Vault & Delegated Device Pairing

Specification for Linkpoint Worlds player and creator identity lifecycle
across desktop, XR, and [Linkpoint-Android](https://github.com/Kaleaon/Linkpoint-Android).
Implemented and verified in the zero-dependency Rust crate
[`worlds-identity/`](../worlds-identity/README.md).

## 1. Problem & design goals

Binding avatars, social graphs, purchase receipts, and creator asset
provenance directly to a single raw device Ed25519 keypair creates four
failure modes:

1. **Permanent asset loss on device failure or keystore corruption.**
2. **Unsafe multi-device login** (manual raw root key copying between desktop,
   XR, and `Linkpoint-Android`).
3. **No stolen-device revocation** for compromised `iroh` `EndpointId` keys.
4. **Broken creator provenance** if a workstation signing key is compromised
   and must be rotated.

Linkpoint Worlds solves all four while remaining **serverless-first** (zero
central account database) and maintaining **TPV isolation** (federated keys
never mix with Second Life credentials or `cache/sl/`).

## 2. Key hierarchy: Root DID vs. delegated subkeys

Each player or creator identity is split into two distinct tiers:

```text
Root DID (did:key:z6Mk..., Ed25519)
  ├── Derived deterministically from 24-word BIP-39 recovery phrase
  ├── Sealed inside client-side encrypted vault (lpvault/v1)
  ├── ONLY key permitted to sign KeyStateLog transitions
  │
  ├── Delegated Device Subkeys (Ed25519; pubkey == iroh EndpointId)
  │     ├── Desktop client (platform keystore)
  │     ├── Linkpoint-Android (Android Keystore)
  │     └── XR / secondary clients
  │     (Cannot sign key-state rotations or revoke other devices)
  │
  └── Delegated Creator Signing Subkeys (Ed25519)
        ├── Signs BLAKE3 asset provenance manifests & purchase receipts
        └── Rotatable by Root DID without breaking historical provenance
```

- **Root DID encoding:** W3C `did:key` using multicodec prefix `0xed 0x01`
  (Ed25519 public key) and Base58btc multibase prefix `z` (`did:key:z6Mk...`).
- **Least privilege:** Delegated device subkeys authenticate QUIC / `iroh`
  connections, CRDT authorship, and ephemeral avatar datagrams. A lost or
  stolen device subkey **cannot** sign `KeyStateLog` entries, rotate keys, or
  revoke other paired devices.

## 3. 24-word recovery phrase derivation

During onboarding:

1. Generate 256 bits of entropy from the OS CSPRNG.
2. Append the 8-bit SHA-256 checksum (`264 bits = 24 × 11-bit indices`) and
   map to the standard 2048-word BIP-39 English wordlist (verified by its
   canonical SHA-256 digest `2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda`).
3. Derive the 64-byte BIP-39 master seed via `PBKDF2-HMAC-SHA512`
   (`salt = "mnemonic" || optional_passphrase`, `2048` iterations).
4. Derive the 32-byte Ed25519 Root DID seed via `HKDF-SHA256` with
   domain-separation info `"linkpoint-worlds/root-did/ed25519/v1"`.

Re-entering the 24-word phrase on any new client deterministically reproduces
the exact same Root DID and signing authority without contacting any server.

## 4. Client-side encrypted vault (`lpvault/v1`)

Before pinning a backup to `iroh-blobs` peer storage or user cloud storage
(iCloud, Google Drive, Nextcloud, SD card), the client encrypts the Root DID
seed together with avatar profile metadata, social graph contacts, purchase
receipts, and the latest `KeyStateLog` head hash:

- **Authenticated cipher:** `XChaCha20-Poly1305` (24-byte random nonce,
  16-byte Poly1305 authentication tag).
- **Authenticated header (AAD):** Magic `LPV1` + version (`1`) + `root_did` +
  KDF tag and parameters are bound into the AEAD Associated Data so header
  tampering is detected immediately.
- **Key derivation options:**
  - **Passphrase mode:** `Argon2id` (RFC 9106) with 16-byte random salt.
    Production defaults: `64 MiB` (`65536 KiB`), `3` iterations, `4` lanes
    to resist offline brute-force attacks.
  - **Platform Passkey mode:** WebAuthn / CTAP2 PRF extension output expanded
    via `HKDF-SHA256` with a 32-byte random vault salt and domain info
    `"linkpoint-worlds/vault/passkey-prf/v1"`.
- **Zero-knowledge & TPV isolation:** Plaintext private keys, recovery
  phrases, and passphrases never leave the client and never touch `cache/sl/`.
  Sensitive memory buffers are zeroized on drop and redacted in debug output.

## 5. QR code & `iroh` delegated device pairing (<= 4 actions)

Once both devices are online, pairing completes in **4 user actions or fewer**
without ever exporting the Root DID private key:

1. **Host (Desktop) — Action 1:** User taps *Pair new device*. Host generates
   a short-lived `PairingTicket` (5-minute TTL, random `ticket_id`, random
   32-byte `ephemeral_challenge`, `root_did`, `host_endpoint_id`, `relay_url`),
   signs it with its active device key, and displays a QR code encoding
   `lpworld-pair://v1/<base64url(ticket)>`.
2. **Joining client (`Linkpoint-Android`) — Action 2:** User taps *Sign in
   from another device* and scans the QR code. The phone verifies the ticket
   signature and TTL, generates its own Ed25519 device keypair inside Android
   Keystore (private key never leaves the phone), and connects to
   `host_endpoint_id` over `iroh`.
3. **Joining client — Automatic / Action 3:** Phone sends `PairingRequest`
   containing its new public `EndpointId`, device label, platform, and a
   proof-of-possession signature over `(ticket_id || ephemeral_challenge ||
   device_endpoint_id)`.
4. **Host (Desktop) — Action 4:** Host verifies proof of possession, prompts
   the user to tap *Approve* (unlocking the local Root DID via passkey or
   passphrase if locked), consumes the one-time `ticket_id` (preventing
   replay), appends a Root-signed `AuthorizeDevice` entry to the
   `KeyStateLog`, and returns `PairingResponse` (public `KeyStateLog`, avatar
   profile, and synced purchase receipts).

## 6. Signed, append-only key-state log & `iroh-blobs` replication

Every Root DID maintains a strictly monotonic, BLAKE3 hash-chained
`KeyStateLog`:

| Event | Fields | Effect |
|---|---|---|
| `Genesis` (`seq = 0`) | `root_pubkey`, `initial_device` | Anchors `root_did` and first `EndpointId` |
| `AuthorizeDevice` | `DeviceGrant { endpoint_id, label, platform }` | Admits a paired device `EndpointId` |
| `RevokeDevice` | `endpoint_id`, `RevocationReason` | Permanently revokes a lost/stolen `EndpointId` |
| `AuthorizeCreatorKey` | `CreatorKeyGrant { signing_pubkey, label }` | Authorizes a creator signing subkey |
| `RotateCreatorKey` | `old_pubkey`, `new_key`, `RevocationReason` | Closes `old_pubkey` validity window and opens `new_key` |

### Verification & replication rules

- **Root-only signatures:** Every entry must carry a valid Ed25519 signature
  from `root_pubkey` over domain-separated canonical bytes
  (`"linkpoint-worlds/key-state-log/v1\0"`). Entries signed by any device or
  creator subkey are rejected.
- **Equivocation detection:** Merging a remote log checks every overlapping
  sequence hash; conflicting hashes at the same `seq` fail with
  `EquivocationDetected`.
- **Single-cycle revocation:** When a player revokes a stolen device, the
  updated log is published as a BLAKE3-addressed blob (`iroh-blobs`) and
  announced via `(root_did, head_seq, log_blob_hash)`. Federated worlds and
  `iroh` peers pull the blob in one sync cycle and immediately reject
  connections from the revoked `EndpointId`.
- **Creator provenance & purchase receipts across rotation:** Each creator
  signing subkey has a validity window `[authorized_at_seq, revoked_at_seq)`
  and `[authorized_at_ts, revoked_at_ts)`. Marketplaces and worlds validate:
  - Prior assets and receipts signed by `old_pubkey` *before* rotation remain
    valid under `creator_root_did`.
  - New assets and receipts signed by `new_key` *after* rotation validate
    under the same `creator_root_did`.
  - Any asset or receipt signed by `old_pubkey` at or after its revocation
    sequence/timestamp is rejected.

## 7. Backup verification gate

Free world exploration and offline personal worlds require no friction.
Before a player's **first paid marketplace purchase** or a creator's **first
asset upload**, the client enforces `BackupGate`:

- The player must either pass a **3-word recovery phrase confirmation
  challenge** OR complete a **round-trip unlock of their exported encrypted
  vault**.
- Until verified, paid purchases and creator uploads are blocked with an
  actionable prompt explaining why backup protects receipts and catalog
  provenance.

## 8. Error handling & non-goals

- **Actionable, non-leaking errors:** Every error during recovery phrase
  entry (wrong word count, unknown word at 1-based position, checksum
  mismatch) or vault unlock (incorrect passphrase/passkey, KDF method
  mismatch, corrupted/truncated file, unsupported version) explains the exact
  failure and next step and **never** echoes recovery words, passphrases, or
  raw key bytes.
- **Out of scope:** Custodial support-assisted recovery for users who lose
  both their 24-word recovery phrase and their encrypted vault credentials is
  explicitly out of scope to preserve serverless-first self-custody.

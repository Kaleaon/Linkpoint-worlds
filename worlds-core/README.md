# worlds-core

Rust core crate for Linkpoint Worlds (Track B manifold worlds, per
[../docs/ARCHITECTURE.md](../docs/ARCHITECTURE.md)).

## What it implements

- **Cryptographic DID identity (`src/identity.rs`)**: Ed25519 `did:key:z...`
  encoding/decoding and domain-separated signing/verification.
- **Access control & Second Life-style permissions (`src/permissions.rs`)**:
  - World-level `Role` (`Host`, `Moderator`, `Builder`, `Visitor`, `Banned`),
    default `VisitorRules`, DID-to-role map, and named builder groups.
  - Per-object `PermissionFlags` bitmask (`PERM_COPY`, `PERM_MODIFY`,
    `PERM_TRANSFER`, `PERM_LOCKED`).
  - Parcel and chunk-level `TerrainEditPolicy` (`HostOnly`, `Builders`,
    `Group`, `AllowedDids`, `Anyone`).
- **Loro CRDT schema (`src/crdt.rs`)**:
  - `world` map stores `seed`, `gen_version`, `manifold`, `radius`, `host_did`,
    visitor rules, DID-to-role map, and full `WorldPolicy`.
  - `scene` tree stores `asset_hash`, atomic LWW binary transforms (`pos` 12B,
    `rot` 16B, `scale` 12B), `creator_did`, `owner_did`, optional `group_id`,
    and `permissions`.
  - `terrain` map stores sparse 16×16×16 voxel chunk deltas keyed by `"cx,cy,cz"`.
  - `return_notices` map records host-signed bulk object return receipts.
- **Host-gated signed intents & SFU delegation (`src/protocol.rs`, `src/authority.rs`)**:
  - Non-host peers sign build mutations as `SignedIntentEnvelope` (`MSG_BUILD_INTENT`)
    instead of broadcasting raw `MSG_CRDT_DIFF`.
  - `HostAuthority` verifies sender DID signature, checks world policy, object
    permissions, and parcel terrain rules, commits valid intents with `"remote:"`
    origin tags, and broadcasts host-signed `SignedDiffEnvelope` (`MSG_CRDT_DIFF`).
  - `DiffVerifier` verifies host or SFU-delegated signatures (via `DelegationToken`
    when visitor count > 30) on every incoming `MSG_CRDT_DIFF` **before** calling
    `doc.import`.
  - `HostAuthority::return_objects_for_owner` bulk-deletes all objects owned by a
    target visitor DID and emits a signed `ObjectReturnNotice` preserving provenance.
- **Loro `UndoManager` & optimistic preview rollback (`src/undo.rs`)**:
  - `BuildUndoController` pairs `WorldCrdt` with `loro::UndoManager`, groups
    multi-tick drags and multi-voxel brush strokes into single undoable transactions,
    and excludes `"remote:"` commits from other peers.
  - `ClientBuildSession` manages optimistic local previews, rolls back cleanly on
    host rejection or timeout, and emits signed inverse/redo intents on `undo()`/`redo()`.
- **Hardened networking loops (`src/session.rs`)**:
  - `run_session` (1-to-1 P2P) and `run_planet_swarm` (multi-peer gossip) both
    enforce signature verification before `doc.import` while keeping ephemeral
    20–30 Hz `AvatarPacket` / `AvatarFrame` traffic strictly outside `WorldCrdt`
    and intent signing.

## Verify

```sh
cd worlds-core
cargo test
```

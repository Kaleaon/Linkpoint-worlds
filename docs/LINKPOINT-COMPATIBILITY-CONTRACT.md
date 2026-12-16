# Linkpoint Compatibility Contract (v1)

- **Contract Version (`SCHEMA_VERSION`):** `1`
- **Status:** Approved
- **Canonical Implementation:** `crates/linkpoint-core/src/compat.rs` (exported to Kotlin via `crates/linkpoint-uniffi` and to Godot 4 via `crates/linkpoint-gdext`)
- **Target Companion Client:** [Linkpoint-Android](https://github.com/Kaleaon/Linkpoint-Android)

This document defines the versioned interoperability contract between Linkpoint Worlds (Godot 4 + `linkpoint-core`) and `Linkpoint-Android`. Both clients consume the exact same Rust validation, serialization, and transport logic so world invites, identities, avatars, inventory receipts, and P2P world updates exchange without protocol translation errors.

---

## 1. Versioning & Evolution Rules

1. **Explicit Version Field Required:** Every JSON envelope and deep-link URI includes an explicit integer version (`schema_version` in JSON, `v` in URIs). Current version is `1`.
2. **Strict Major Rejection:** Clients must reject payloads whose `schema_version` exceeds their maximum supported version (`CompatError::UnsupportedSchemaVersion`) with a user-facing upgrade prompt rather than silently misinterpreting data.
3. **Forward-Compatible Additive Evolution:** Within a major `schema_version`, unknown JSON keys and unknown URI query parameters are ignored so minor metadata additions never break older `Linkpoint-Android` releases.
4. **TPV Isolation Guardrail:** Second Life credentials never appear in any Worlds schema, ticket, or receipt. Worlds Ed25519 keys are stored in a segregated Android Keystore vault separate from Linden Lab sessions.

---

## 2. DID-to-Linkpoint Identity Mapping (`IdentityMapping`)

Players own their Worlds identity via an Ed25519 keypair represented as a `did:key` (`did:key:z...`). The same public key serves as their `iroh::EndpointId`, CRDT author key, and UGC signing identity.

Binding to an existing `Linkpoint-Android` account is **opt-in, revocable, and public-identifier-only** via `linkpoint_claim`.

```json
{
  "schema_version": 1,
  "did": "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK",
  "iroh_endpoint_id": "<iroh-endpoint-id>",
  "display_name": "Kaleaon",
  "avatar_manifest_hash": "blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "linkpoint_claim": {
    "schema_version": 1,
    "linkpoint_grid_key": "agni",
    "linkpoint_avatar_uuid": "00000000-0000-0000-0000-000000000001",
    "display_name": "Kaleaon Resident",
    "issued_at_unix": 1765000000,
    "signature_hex": "<ed25519-signature-hex>"
  }
}
```

### Validation Rules

- `schema_version` must equal `1`.
- `did` must start with `did:key:z` and be at least 16 characters.
- `iroh_endpoint_id` and `display_name` must be non-empty.
- `avatar_manifest_hash`, when present, must match `blake3:<64-hex-chars>`.
- `linkpoint_claim`, when present, must also carry `schema_version: 1`, non-empty `linkpoint_avatar_uuid`, and non-empty `signature_hex`.

---

## 3. Portable Avatar Manifest (`AvatarManifest`)

Avatars are portable glTF 2.0 / GLB assets content-addressed by BLAKE3 hash and fetched over `iroh-blobs`. Mobile clients inspect `lod0_triangles` before instancing to enforce Android performance budgets, falling back to `capsule_fallback` when an avatar exceeds device limits.

```json
{
  "schema_version": 1,
  "owner_did": "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK",
  "creator_did": "did:key:z6MkpTHR8VNsBxYAAWHut2Geadd9jSwuBV8xRoAnwWsdvktH",
  "glb_blake3": "blake3:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
  "rig_profile": "humanoid_gltf",
  "eye_height_meters": 1.62,
  "lod0_triangles": 14500,
  "creator_signature_hex": "<ed25519-signature-hex>"
}
```

Supported `rig_profile` values:

- `humanoid_gltf`: Standard glTF 2.0 humanoid rig.
- `vrm1`: VRM 1.0 humanoid avatar.
- `capsule_fallback`: Minimal procedural capsule + nameplate for constrained devices or unverified assets.

---

## 4. Inventory & Asset Ownership Receipts (`InventoryReceipt`)

Federated UGC items carry verifiable ownership receipts signed by the creator's DID. **Second Life proprietary inventory is explicitly excluded** to uphold Second Life ToS and creator rights; every Worlds inventory item begins with a clean BLAKE3 + DID provenance chain.

```json
{
  "schema_version": 1,
  "receipt_id": "rcpt-001",
  "asset_blake3": "blake3:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
  "creator_did": "did:key:z6MkpTHR8VNsBxYAAWHut2Geadd9jSwuBV8xRoAnwWsdvktH",
  "owner_did": "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK",
  "issued_at_unix": 1765000000,
  "permissions": {
    "can_copy": true,
    "can_modify": false,
    "can_transfer": true
  },
  "creator_signature_hex": "<ed25519-signature-hex>"
}
```

---

## 5. `EndpointTicket` Deep Links (`WorldInviteLink`)

To join a personal or hosted world from `Linkpoint-Android` (via chat link, share sheet, or QR code), `iroh`'s `EndpointTicket` is wrapped in a versioned deep-link URI:

```text
linkpoint://world/join?v=1&ticket=<percent-encoded-EndpointTicket>&world_id=<id>&manifold=<sphere|ring|flat>&name=<percent-encoded-title>
```

### Android Intent Filter & Handoff Flow

1. `Linkpoint-Android` registers an `ACTION_VIEW` intent filter for scheme `linkpoint`, host `world`, pathPrefix `/join`.
2. On tap or QR scan, `Linkpoint-Android` calls `parseWorldInviteDeepLink(uri)` in `linkpoint-uniffi`.
3. `linkpoint-uniffi` validates `v == 1`, decodes the `EndpointTicket`, and returns `FfiWorldInviteLink`.
4. The viewer authenticates using the local Ed25519 `did:key` from Android Keystore and dials the host over `iroh` (`ALPN = b"linkpoint-worlds/1"`).

---

## 6. Dual-Channel P2P Wire Contract

Persistent world state and ephemeral avatar movement are strictly separated:

| Channel | Transport (`iroh`) | Payload | Frequency | Notes |
| :--- | :--- | :--- | :--- | :--- |
| **Persistent World State** | Reliable bidirectional QUIC stream | `[u32 BE length][LoroDoc snapshot/diff bytes]` | On join + per edit | Max frame size 16 MiB. Contains `world` (`seed`, `manifold`, `radius`, `gen_version`), `scene` (`LoroTree`), `terrain` (sparse voxel chunks), and `profile`. |
| **Ephemeral Avatar Movement** | Unreliable QUIC datagram | Exact **32-byte** little-endian `AvatarPacket`: `pos [f32; 3]` (12 B) + `rot [f32; 4]` (16 B) + `tick u32` (4 B) | 20–30 Hz | Never written to `LoroDoc`. Out-of-order ticks (`tick <= last_tick`) are dropped on receipt. |

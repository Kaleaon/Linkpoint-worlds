# Linkpoint Worlds — Managed Hub with Federated DID Licenses

This document specifies the **Managed Reference Marketplace Hub** (`marketplace-hub/`) for Linkpoint Worlds. It delivers buyer discovery, RAM-only try-on demos, fiat checkout, pinned `iroh-blobs` redelivery, escrow payouts, and revocable federated DID licenses while preserving portable ownership without hub lock-in.

## 1. Architecture Overview

```text
┌─────────────────────────── Buyer / Creator Client ───────────────────────────┐
│  Catalog Search • RAM-Only Demo Viewport • Cart & Gift-to-DID • Orders      │
│  Client-Side AES-256-GCM Encryption + Ed25519 `did:key` Provenance Signing   │
└──────────────────────────────────┬───────────────────────────────────────────┘
                                   │ HTTPS / JSON API
                                   ▼
┌─────────────────── Linkpoint Worlds Managed Hub (Reference) ─────────────────┐
│  • CatalogService      — creator-signed index, sort, price filters, freebies │
│  • DemoService         — short-lived RAM-only tokens + 3D demo watermarks    │
│  • CheckoutService     — multi-item cart, gift-to-DID, freebie & fiat mint   │
│  • PinnedBlobStore     — BLAKE3 `iroh-blobs` encrypted mirror & redelivery   │
│  • PayoutService       — published fee schedule, 7-day escrow, auto payouts  │
│  • RevocationService   — refunds/chargebacks + signed Ed25519 CRL            │
│  • DelegatedPaymentGw  — tokenized intents, KYC/tax delegated (zero PANs)    │
└──────────┬──────────────────────────────────────────────────┬────────────────┘
           │ Delegated Fiat Rails (Tokens / Connect)          │ Public Signed CRL
           ▼                                                  ▼
┌──────────────────────────┐                   ┌───────────────────────────────┐
│ Compliant 3rd-Party      │                   │ Independent Third-Party World │
│ Payment Processor        │                   │ & Remote WASM Script Host     │
│ (Card custody, KYC, Tax) │                   │ (Offline DID + CRL Verifier)  │
└──────────────────────────┘                   └───────────────────────────────┘
```

## 2. Open Signed Schemas (No Hub Lock-In)

All cryptographic objects use canonical JSON (sorted keys) signed with Ed25519 (`did:key:z6Mk...` with multicodec prefix `0xed01` and base58btc encoding). Any third-party world or remote WASM host can verify receipts and revocation lists offline using only the issuer's public `did:key`.

### 2.1 Provenance Manifest (`linkpoint.worlds/provenance/v1`)

Required on every creator upload. The hub rejects any upload lacking a valid creator Ed25519 signature or whose BLAKE3 digest does not match the encrypted blob.

```json
{
  "schema": "linkpoint.worlds/provenance/v1",
  "creatorDid": "did:key:z6Mk...",
  "assetHash": "<64-hex-char BLAKE3 digest of encrypted blob>",
  "assetFormat": "glb",
  "encrypted": true,
  "encryptedSizeBytes": 14820,
  "title": "Solstice Holo-Visor",
  "permissions": { "copy": true, "modify": true, "transfer": false },
  "demoEnabled": true,
  "wasmScriptId": "wasm_visor_hud_v2",
  "createdAt": "2026-12-11T21:00:00.000Z",
  "signature": { "alg": "Ed25519", "signerDid": "did:key:z6Mk...", "value": "<base64url>" }
}
```

### 2.2 Federated DID License Receipt (`linkpoint.worlds/license/v1`)

Minted atomically **only after** fiat payment settlement succeeds (`ch_...` settlementRef), or directly with a `free_...` settlementRef for `$0.00` promotional freebies (bypassing fiat settlement and escrow). Supports Gift-to-DID (`buyerDid` = recipient, `purchaserDid` = payer).

```json
{
  "schema": "linkpoint.worlds/license/v1",
  "licenseId": "lic_...",
  "orderId": "ord_...",
  "listingId": "lst_...",
  "assetHash": "<BLAKE3 digest>",
  "buyerDid": "did:key:z6Mk...",
  "purchaserDid": "did:key:z6Mk...",
  "creatorDid": "did:key:z6Mk...",
  "issuerHubDid": "did:key:z6Mk...",
  "permissions": { "copy": true, "modify": true, "transfer": false },
  "wasmScriptId": "wasm_visor_hud_v2",
  "settlementRef": "ch_...",
  "issuedAt": "2026-12-11T21:05:00.000Z",
  "signature": { "alg": "Ed25519", "signerDid": "did:key:z6Mk...", "value": "<base64url>" }
}
```

### 2.3 Signed Cryptographic Revocation List (`linkpoint.worlds/revocation-list/v1`)

Monotonically versioned, Ed25519-signed list updated immediately on every refund or chargeback. Published at `GET /api/revocations`.

```json
{
  "schema": "linkpoint.worlds/revocation-list/v1",
  "issuerHubDid": "did:key:z6Mk...",
  "version": 1,
  "updatedAt": "2026-12-11T21:10:00.000Z",
  "entries": [
    {
      "licenseId": "lic_...",
      "assetHash": "<BLAKE3 digest>",
      "buyerDid": "did:key:z6Mk...",
      "reason": "refund",
      "revokedAt": "2026-12-11T21:10:00.000Z"
    }
  ],
  "signature": { "alg": "Ed25519", "signerDid": "did:key:z6Mk...", "value": "<base64url>" }
}
```

### 2.4 Demo Session Token (`linkpoint.worlds/demo-token/v1`)

Short-lived signed token granting volatile RAM-only encrypted streaming with an ephemeral HKDF-derived demo key (never exposing the persistent buyer key) and a visible 3D demo watermark.

## 3. Listing Lifecycle, Version History & Hub-Reissued Redelivery

Creators manage published listings in-place without creating duplicate catalog entries:

- **Lifecycle States (`active` | `unlisted`)**: Listings start `active`. Creators can edit metadata, pricing, permissions, demo availability, or toggle visibility via `PATCH /api/listings/:id` (enforcing creator DID ownership with HTTP `403` on unauthorized callers). Unlisting hides an item from public `GET /api/listings` search and blocks new cart additions, checkouts, and RAM demos with HTTP `409` (`LISTING_UNLISTED`), while keeping prior buyer licenses active and redeliverable. Editing price or permissions never alters past order totals, escrow amounts, or already-minted license permissions.
- **Append-Only Version History**: Creators publish patched asset versions via `POST /api/listings/:id/versions` (and inspect history via `GET /api/listings/:id/versions`). Every version upload enforces the same security guardrails as initial publication — rejecting raw unencrypted `.glb`/`.fbx` payloads and requiring a fresh Ed25519 `linkpoint.worlds/provenance/v1` signature matching the encrypted blob's BLAKE3 digest. All prior encrypted blobs remain pinned in `PinnedBlobStore` so buyers can roll back at any time.
- **Hub-Reissued Versioned Redelivery**: `POST /api/licenses/:id/redeliver` accepts an optional `version` parameter (defaulting to `listing.currentVersion`). When the requested version's `assetHash` or `wasmScriptId` differs from the buyer's current receipt, the hub streams the target pinned blob and re-signs a standard `linkpoint.worlds/license/v1` receipt preserving the original `licenseId`, `orderId`, `settlementRef`, `buyerDid`, and purchase-time `permissions`. Because the v1 schema and `licenseId` are preserved, `FederatedWorldVerifier` verifies reissued receipts offline with zero verifier changes, and a single CRL entry revokes all versions of a refunded license at once.

## 4. Security Guardrails

1. **No Raw Meshes on Hub or Buyer Disks**: `PinnedBlobStore` rejects any payload matching `.glb` (`glTF`), binary/ASCII `.fbx`, or unencrypted glTF JSON headers on both initial listing publication and every subsequent version upload. All streams set `Cache-Control: no-store` and `X-Storage-Policy: volatile-ram-only`.
2. **Mandatory Creator DID Provenance**: `CatalogService` verifies the Ed25519 provenance signature and BLAKE3 digest match before accepting any listing or new asset version.
3. **Delegated Fiat Custody**: `DelegatedPaymentGateway` accepts only processor-issued tokens (`pm_tok_*`) and rejects any payload containing raw card fields (`cardNumber`, `pan`, `cvv`, `expiry`, etc.). KYC and tax reporting (W-9/1099-K) are delegated to the processor.
4. **Offline Revocation Enforcement**: `FederatedWorldVerifier` verifies both the DID License Receipt and the Signed CRL offline before issuing decryption keys or running paid remote WASM scripts.

## 5. Running & Verifying Locally

```sh
# Run all cryptographic, service, guardrail, and HTTP API tests (zero dependencies)
bash marketplace-hub/verify.sh

# Launch the interactive Managed Hub UI & API server
node marketplace-hub/src/server.mjs
```

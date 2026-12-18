/**
 * Open Signed Schemas for Linkpoint Worlds Federated UGC Commerce.
 *
 * These schemas are intentionally hub-independent so any third-party world,
 * viewer shell, or remote WASM script host can verify provenance manifests,
 * DID license receipts, demo session tokens, and revocation lists offline
 * using only standard Ed25519 `did:key` verification.
 */

import { isValidDidKey, signObject, verifyObject } from '../crypto/did.mjs';

export const SCHEMA_IDS = Object.freeze({
  PROVENANCE_MANIFEST: 'linkpoint.worlds/provenance/v1',
  DID_LICENSE_RECEIPT: 'linkpoint.worlds/license/v1',
  REVOCATION_LIST: 'linkpoint.worlds/revocation-list/v1',
  REVOCATION_DELTA: 'linkpoint.worlds/revocation-delta/v1',
  DEMO_SESSION_TOKEN: 'linkpoint.worlds/demo-token/v1',
});

export const MATURITY_RATINGS = Object.freeze(['General', 'Moderate', 'Adult']);

export function normalizePermissions(perms = {}) {
  return {
    copy: Boolean(perms.copy),
    modify: Boolean(perms.modify),
    transfer: Boolean(perms.transfer),
  };
}

/**
 * Builds and signs a creator provenance manifest for an encrypted asset blob.
 */
export function createSignedProvenanceManifest({
  creatorIdentity,
  assetHash,
  assetFormat,
  encryptedSizeBytes,
  title,
  permissions,
  demoEnabled = true,
  wasmScriptId = null,
  createdAt = new Date().toISOString(),
}) {
  const payload = {
    schema: SCHEMA_IDS.PROVENANCE_MANIFEST,
    creatorDid: creatorIdentity.did,
    assetHash,
    assetFormat,
    encrypted: true,
    encryptedSizeBytes,
    title,
    permissions: normalizePermissions(permissions),
    demoEnabled: Boolean(demoEnabled),
    wasmScriptId: wasmScriptId || null,
    createdAt,
  };
  return signObject(payload, creatorIdentity);
}

/**
 * Validates and cryptographically verifies a signed Provenance Manifest.
 */
export function verifyProvenanceManifest(manifest, expectedAssetHash = null) {
  if (!manifest || typeof manifest !== 'object') {
    return { valid: false, reason: 'Provenance manifest is required' };
  }
  if (manifest.schema !== SCHEMA_IDS.PROVENANCE_MANIFEST) {
    return { valid: false, reason: `Invalid provenance schema: ${manifest.schema}` };
  }
  if (!isValidDidKey(manifest.creatorDid)) {
    return { valid: false, reason: 'Invalid creator DID in provenance manifest' };
  }
  if (typeof manifest.assetHash !== 'string' || !/^[0-9a-f]{64}$/.test(manifest.assetHash)) {
    return { valid: false, reason: 'Invalid BLAKE3 assetHash in provenance manifest' };
  }
  if (manifest.encrypted !== true) {
    return { valid: false, reason: 'Provenance manifest must attest encrypted=true' };
  }
  if (expectedAssetHash && manifest.assetHash !== expectedAssetHash) {
    return { valid: false, reason: 'Provenance assetHash does not match uploaded encrypted blob' };
  }
  return verifyObject(manifest, manifest.creatorDid);
}

/**
 * Builds and signs a portable, federated DID License Receipt upon payment settlement.
 */
export function createSignedLicenseReceipt({
  hubIdentity,
  licenseId,
  orderId,
  listingId,
  assetHash,
  buyerDid,
  purchaserDid,
  creatorDid,
  permissions,
  wasmScriptId = null,
  settlementRef,
  issuedAt = new Date().toISOString(),
}) {
  const payload = {
    schema: SCHEMA_IDS.DID_LICENSE_RECEIPT,
    licenseId,
    orderId,
    listingId,
    assetHash,
    buyerDid, // Recipient / owner DID (may differ from purchaserDid for gifts)
    purchaserDid: purchaserDid || buyerDid,
    creatorDid,
    issuerHubDid: hubIdentity.did,
    permissions: normalizePermissions(permissions),
    wasmScriptId: wasmScriptId || null,
    settlementRef,
    issuedAt,
  };
  return signObject(payload, hubIdentity);
}

/**
 * Verifies a DID License Receipt offline using the issuer hub's public DID.
 */
export function verifyLicenseReceipt(receipt, expectedHubDid = null) {
  if (!receipt || typeof receipt !== 'object') {
    return { valid: false, reason: 'License receipt is missing' };
  }
  if (receipt.schema !== SCHEMA_IDS.DID_LICENSE_RECEIPT) {
    return { valid: false, reason: `Invalid license schema: ${receipt.schema}` };
  }
  if (!isValidDidKey(receipt.buyerDid) || !isValidDidKey(receipt.creatorDid) || !isValidDidKey(receipt.issuerHubDid)) {
    return { valid: false, reason: 'License receipt contains invalid DID(s)' };
  }
  if (expectedHubDid && receipt.issuerHubDid !== expectedHubDid) {
    return { valid: false, reason: 'License issuerHubDid does not match trusted hub DID' };
  }
  if (!receipt.licenseId || !receipt.assetHash || !receipt.settlementRef) {
    return { valid: false, reason: 'License receipt missing required fields' };
  }
  return verifyObject(receipt, receipt.issuerHubDid);
}

/**
 * Builds and signs a Cryptographic Revocation List (CRL) snapshot.
 */
export function createSignedRevocationList({
  hubIdentity,
  version,
  entries,
  updatedAt = new Date().toISOString(),
}) {
  const payload = {
    schema: SCHEMA_IDS.REVOCATION_LIST,
    issuerHubDid: hubIdentity.did,
    version,
    updatedAt,
    entries: entries.map((e) => ({
      licenseId: e.licenseId,
      assetHash: e.assetHash,
      buyerDid: e.buyerDid,
      reason: e.reason,
      revokedAt: e.revokedAt,
    })),
  };
  return signObject(payload, hubIdentity);
}

/**
 * Verifies a Signed Cryptographic Revocation List offline.
 */
export function verifyRevocationList(crl, expectedHubDid = null) {
  if (!crl || typeof crl !== 'object') {
    return { valid: false, reason: 'Revocation list is missing' };
  }
  if (crl.schema !== SCHEMA_IDS.REVOCATION_LIST) {
    return { valid: false, reason: `Invalid revocation list schema: ${crl.schema}` };
  }
  if (!isValidDidKey(crl.issuerHubDid)) {
    return { valid: false, reason: 'Invalid issuerHubDid in revocation list' };
  }
  if (expectedHubDid && crl.issuerHubDid !== expectedHubDid) {
    return { valid: false, reason: 'Revocation list issuerHubDid mismatch' };
  }
  if (!Number.isInteger(crl.version) || crl.version < 0 || !Array.isArray(crl.entries)) {
    return { valid: false, reason: 'Malformed revocation list version or entries' };
  }
  return verifyObject(crl, crl.issuerHubDid);
}

/**
 * Builds and signs a Cryptographic Revocation List (CRL) delta containing
 * only entries added after `sinceVersion` up through `version`.
 */
export function createSignedRevocationDelta({
  hubIdentity,
  sinceVersion,
  version,
  entries,
  updatedAt = new Date().toISOString(),
}) {
  const payload = {
    schema: SCHEMA_IDS.REVOCATION_DELTA,
    issuerHubDid: hubIdentity.did,
    sinceVersion,
    version,
    updatedAt,
    entries: entries.map((e) => ({
      licenseId: e.licenseId,
      assetHash: e.assetHash,
      buyerDid: e.buyerDid,
      reason: e.reason,
      revokedAt: e.revokedAt,
    })),
  };
  return signObject(payload, hubIdentity);
}

/**
 * Verifies a Signed CRL Delta offline.
 */
export function verifyRevocationDelta(delta, expectedHubDid = null) {
  if (!delta || typeof delta !== 'object') {
    return { valid: false, reason: 'Revocation delta is missing' };
  }
  if (delta.schema !== SCHEMA_IDS.REVOCATION_DELTA) {
    return { valid: false, reason: `Invalid revocation delta schema: ${delta.schema}` };
  }
  if (!isValidDidKey(delta.issuerHubDid)) {
    return { valid: false, reason: 'Invalid issuerHubDid in revocation delta' };
  }
  if (expectedHubDid && delta.issuerHubDid !== expectedHubDid) {
    return { valid: false, reason: 'Revocation delta issuerHubDid mismatch' };
  }
  if (
    !Number.isInteger(delta.sinceVersion) ||
    delta.sinceVersion < 0 ||
    !Number.isInteger(delta.version) ||
    delta.version < delta.sinceVersion ||
    !Array.isArray(delta.entries)
  ) {
    return { valid: false, reason: 'Malformed revocation delta versions or entries' };
  }
  return verifyObject(delta, delta.issuerHubDid);
}

/**
 * Builds and signs a short-lived RAM-only Demo Session Token.
 */
export function createSignedDemoToken({
  hubIdentity,
  sessionId,
  listingId,
  assetHash,
  viewerDid,
  watermarkText,
  issuedAtMs = Date.now(),
  ttlSeconds = 300,
}) {
  const payload = {
    schema: SCHEMA_IDS.DEMO_SESSION_TOKEN,
    sessionId,
    listingId,
    assetHash,
    viewerDid,
    issuerHubDid: hubIdentity.did,
    watermarkText,
    volatileRamOnly: true,
    allowDiskPersistence: false,
    issuedAt: new Date(issuedAtMs).toISOString(),
    expiresAt: new Date(issuedAtMs + ttlSeconds * 1000).toISOString(),
  };
  return signObject(payload, hubIdentity);
}

/**
 * Verifies a Demo Session Token and checks expiration.
 */
export function verifyDemoToken(token, expectedHubDid = null, nowMs = Date.now()) {
  if (!token || typeof token !== 'object') {
    return { valid: false, reason: 'Demo token is missing' };
  }
  if (token.schema !== SCHEMA_IDS.DEMO_SESSION_TOKEN) {
    return { valid: false, reason: `Invalid demo token schema: ${token.schema}` };
  }
  if (token.volatileRamOnly !== true || token.allowDiskPersistence !== false) {
    return { valid: false, reason: 'Demo token violates volatile-RAM-only policy' };
  }
  const sig = verifyObject(token, expectedHubDid || token.issuerHubDid);
  if (!sig.valid) return sig;
  const expMs = Date.parse(token.expiresAt);
  if (Number.isNaN(expMs) || nowMs > expMs) {
    return { valid: false, reason: 'Demo session token has expired' };
  }
  return { valid: true, signerDid: sig.signerDid };
}

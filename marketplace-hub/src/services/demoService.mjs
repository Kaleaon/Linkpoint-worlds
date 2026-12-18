/**
 * RAM-Only Demo Session & Watermarked Streaming Service (Requirement 2).
 *
 * - Issues short-lived Ed25519-signed demo session tokens (`volatileRamOnly: true`).
 * - Streams encrypted assets into volatile RAM with a visible 3D demo watermark.
 * - Never writes or permits persistence of raw `.glb` / `.fbx` meshes to disk,
 *   and never exposes the persistent buyer decryption key.
 */

import crypto from 'node:crypto';
import { codedError } from '../errors.mjs';
import { deriveEphemeralDemoKey, encryptAssetBundle, decryptAssetBundle } from '../crypto/encryption.mjs';
import { createSignedDemoToken, verifyDemoToken } from '../schemas/openSchemas.mjs';

export class DemoService {
  constructor({ hubIdentity, catalogService, blobStore }) {
    this.hubIdentity = hubIdentity;
    this.catalogService = catalogService;
    this.blobStore = blobStore;
    this.demoMasterSecret = crypto.randomBytes(32);
    /** @type {Map<string, object>} sessionId -> session record */
    this.sessions = new Map();
  }

  createDemoSession({ listingId, viewerDid, ttlSeconds = 300, nowMs = Date.now() }) {
    const listing = this.catalogService.getListing(listingId);
    if (!listing) {
      throw codedError('LISTING_NOT_FOUND', `Listing not found: ${listingId}`);
    }
    if (listing.status === 'unlisted') {
      const err = new Error(`Listing ${listingId} is unlisted and demos are unavailable`);
      err.code = 'LISTING_UNLISTED';
      throw err;
    }
    if (!listing.demoEnabled) {
      throw codedError('DEMO_DISABLED', `Try-on demo is disabled for listing ${listingId}`);
    }

    const sessionId = `demo_${crypto.randomBytes(8).toString('hex')}`;
    const watermarkText = `DEMO ONLY | DO NOT DISTRIBUTE | ${listing.title} | ${viewerDid.slice(-10)}`;

    const token = createSignedDemoToken({
      hubIdentity: this.hubIdentity,
      sessionId,
      listingId: listing.listingId,
      assetHash: listing.assetHash,
      viewerDid,
      watermarkText,
      issuedAtMs: nowMs,
      ttlSeconds,
    });

    this.sessions.set(sessionId, {
      sessionId,
      listingId: listing.listingId,
      assetHash: listing.assetHash,
      viewerDid,
      token,
      createdAtMs: nowMs,
      expiresAtMs: nowMs + ttlSeconds * 1000,
    });

    return {
      sessionId,
      token,
      ttlSeconds,
      volatileRamOnly: true,
      allowDiskPersistence: false,
    };
  }

  /**
   * Streams an encrypted, watermarked demo payload for volatile RAM rendering.
   * Re-encrypts with an ephemeral demo-only session key so the persistent
   * content key is NEVER disclosed to non-buyers.
   */
  streamDemoAsset(token, nowMs = Date.now()) {
    const verification = verifyDemoToken(token, this.hubIdentity.did, nowMs);
    if (!verification.valid) {
      throw codedError('INVALID_DEMO_TOKEN', `Demo session rejected: ${verification.reason}`);
    }

    const session = this.sessions.get(token.sessionId);
    if (!session) {
      throw codedError('DEMO_SESSION_NOT_FOUND', 'Unknown or evicted demo session');
    }

    const listing = this.catalogService.getListing(token.listingId);
    const blob = this.blobStore.getBlobRecord(token.assetHash);
    if (!listing || !blob) {
      throw codedError('DEMO_ASSET_UNAVAILABLE', 'Demo asset unavailable');
    }

    // Re-wrap in volatile RAM with an ephemeral demo key + embedded 3D watermark header
    const rawInMemory = decryptAssetBundle(blob.blobBytes, blob.keyBase64Url, blob.aad);
    const watermarkedEnvelope = Buffer.from(
      JSON.stringify({
        mode: 'VOLATILE_RAM_DEMO',
        watermark: {
          visible3dOverlay: true,
          text: token.watermarkText,
          opacity: 0.42,
          geometryTag: `wm:${token.sessionId}`,
        },
        meshPreviewSpec: listing.previewMeshSpec,
        // Keep payload as digest + geometry summary in demo stream; never raw exportable file
        originalPayloadBytes: rawInMemory.length,
        ramBufferPreviewBase64: rawInMemory.subarray(0, Math.min(rawInMemory.length, 256)).toString('base64'),
      }),
      'utf8',
    );

    const ephemeralKey = deriveEphemeralDemoKey(
      this.demoMasterSecret,
      token.sessionId,
      token.viewerDid,
    );
    const reEncrypted = encryptAssetBundle(
      watermarkedEnvelope,
      ephemeralKey,
      `demo:${token.sessionId}`,
    );

    return {
      sessionId: token.sessionId,
      listingId: listing.listingId,
      assetHash: listing.assetHash,
      volatileRamOnly: true,
      allowDiskPersistence: false,
      expiresAt: token.expiresAt,
      watermarkText: token.watermarkText,
      encryptedStream: {
        algorithm: 'AES-256-GCM',
        aad: `demo:${token.sessionId}`,
        ephemeralRamKeyBase64Url: ephemeralKey,
        ciphertextBase64: reEncrypted.blobBytes.toString('base64'),
        sizeBytes: reEncrypted.sizeBytes,
      },
      headers: {
        'Cache-Control': 'no-store, no-cache, must-revalidate, private',
        Pragma: 'no-cache',
        'Content-Disposition': 'inline',
        'X-Storage-Policy': 'volatile-ram-only',
        'X-Allow-Disk-Persistence': 'false',
        'X-Demo-Watermark': token.watermarkText,
      },
    };
  }
}

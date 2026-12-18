/**
 * Pinned Encrypted `iroh-blobs` Mirror Service (Requirement 5).
 *
 * - Content-addresses every uploaded asset bundle by its BLAKE3 digest.
 * - Rejects any raw unencrypted `.glb`, `.gltf`, or `.fbx` payload.
 * - Pins encrypted copies on the managed hub so buyers can trigger
 *   self-service redelivery even when the creator's origin node is offline.
 */

import { blake3Hex } from '../crypto/blake3.mjs';
import { isRawUnencryptedMesh } from '../crypto/encryption.mjs';
import { codedError } from '../errors.mjs';

export class PinnedBlobStore {
  constructor() {
    /** @type {Map<string, { blake3Hash: string, blobBytes: Buffer, creatorDid: string, pinnedAt: string, sizeBytes: number, assetFormat: string, keyBase64Url: string, aad: string }>} */
    this.blobs = new Map();
    /** @type {Map<string, boolean>} creatorDid -> online status */
    this.creatorNodeOnline = new Map();
  }

  setCreatorNodeStatus(creatorDid, online) {
    this.creatorNodeOnline.set(creatorDid, Boolean(online));
  }

  isCreatorNodeOnline(creatorDid) {
    if (!this.creatorNodeOnline.has(creatorDid)) return true;
    return this.creatorNodeOnline.get(creatorDid);
  }

  /**
   * Pins an encrypted asset blob in the hub's `iroh-blobs` mirror.
   * Guardrail: refuses raw unencrypted `.glb`/`.fbx` payloads.
   */
  pinEncryptedBlob({ blobBytes, creatorDid, assetFormat, keyBase64Url, aad = 'linkpoint-worlds-asset-v1' }) {
    const buf = Buffer.isBuffer(blobBytes) ? blobBytes : Buffer.from(blobBytes);
    const rawCheck = isRawUnencryptedMesh(buf);
    if (rawCheck.isRaw) {
      throw codedError(
        'RAW_UNENCRYPTED_ASSET_REJECTED',
        `Rejected unencrypted ${rawCheck.format} asset: hub must never store or distribute raw meshes`,
      );
    }
    if (buf.length < 30 || buf[0] !== 0x01) {
      throw codedError(
        'INVALID_ENCRYPTED_ENVELOPE',
        'Blob must be a valid AES-256-GCM encrypted asset envelope',
      );
    }

    const blake3Hash = blake3Hex(buf);
    const record = {
      blake3Hash,
      blobBytes: Buffer.from(buf),
      creatorDid,
      assetFormat,
      keyBase64Url,
      aad,
      sizeBytes: buf.length,
      pinned: true,
      storageBackend: 'iroh-blobs-hub-pin',
      pinnedAt: new Date().toISOString(),
    };
    this.blobs.set(blake3Hash, record);
    if (!this.creatorNodeOnline.has(creatorDid)) {
      this.creatorNodeOnline.set(creatorDid, true);
    }
    return {
      blake3Hash,
      sizeBytes: record.sizeBytes,
      pinned: true,
      pinnedAt: record.pinnedAt,
      storageBackend: record.storageBackend,
    };
  }

  getBlobRecord(blake3Hash) {
    return this.blobs.get(blake3Hash) || null;
  }

  /**
   * Streams the encrypted asset from the hub's pinned `iroh-blobs` mirror.
   * Succeeds even when the creator's origin node is offline.
   */
  streamEncryptedAsset(blake3Hash) {
    const record = this.blobs.get(blake3Hash);
    if (!record) {
      throw codedError(
        'BLOB_NOT_FOUND',
        `Pinned blob not found for BLAKE3 hash ${blake3Hash}`,
      );
    }
    const creatorOnline = this.isCreatorNodeOnline(record.creatorDid);
    return {
      blake3Hash: record.blake3Hash,
      sizeBytes: record.sizeBytes,
      encrypted: true,
      algorithm: 'AES-256-GCM',
      aad: record.aad,
      assetFormat: record.assetFormat,
      servedFrom: creatorOnline ? 'iroh-blobs-hub-pin (origin online)' : 'iroh-blobs-hub-pin (creator node offline)',
      creatorNodeOnline: creatorOnline,
      // Returned as base64 ciphertext stream; never raw unencrypted mesh bytes
      ciphertextBase64: record.blobBytes.toString('base64'),
      blobBytes: Buffer.from(record.blobBytes),
      headers: {
        'Cache-Control': 'no-store, no-cache, must-revalidate, private',
        'X-Iroh-Blob-Hash': record.blake3Hash,
        'X-Asset-Encrypted': 'AES-256-GCM',
        'X-Storage-Policy': 'volatile-ram-only',
      },
    };
  }

  getContentKeyForAuthorizedLicense(blake3Hash) {
    const record = this.blobs.get(blake3Hash);
    if (!record) return null;
    return {
      keyBase64Url: record.keyBase64Url,
      aad: record.aad,
    };
  }
}

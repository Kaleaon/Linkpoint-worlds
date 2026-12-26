/**
 * Pinned Encrypted `iroh-blobs` Mirror Service (Requirement 5).
 *
 * - Content-addresses every uploaded asset bundle by its BLAKE3 digest.
 * - Rejects any raw unencrypted `.glb`, `.gltf`, or `.fbx` payload.
 * - Pins encrypted copies on the managed hub so buyers can trigger
 *   self-service redelivery even when the creator's origin node is offline.
 */

import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { blake3Hex } from '../crypto/blake3.mjs';
import { isRawUnencryptedMesh } from '../crypto/encryption.mjs';
import { codedError } from '../errors.mjs';

function writeFileAtomic(targetPath, data) {
  const tmpPath = `${targetPath}.${crypto.randomBytes(6).toString('hex')}.tmp`;
  fs.writeFileSync(tmpPath, data);
  fs.renameSync(tmpPath, targetPath);
}

export class PinnedBlobStore {
  constructor({ storageDir = null } = {}) {
    this.storageDir = storageDir ? path.resolve(storageDir) : null;
    /** @type {Map<string, { blake3Hash: string, blobBytes?: Buffer, filePath: string | null, creatorDid: string, pinnedAt: string, sizeBytes: number, assetFormat: string, keyBase64Url: string, aad: string, pinned: boolean, storageBackend: string }>} */
    this.blobs = new Map();
    /** @type {Map<string, boolean>} creatorDid -> online status */
    this.creatorNodeOnline = new Map();

    if (this.storageDir) {
      fs.mkdirSync(this.storageDir, { recursive: true });
      this._loadFromDisk();
    }
  }

  _loadFromDisk() {
    if (!this.storageDir || !fs.existsSync(this.storageDir)) return;
    const entries = fs.readdirSync(this.storageDir);
    for (const entry of entries) {
      if (!entry.endsWith('.meta.json')) continue;
      const metaPath = path.join(this.storageDir, entry);
      try {
        const meta = JSON.parse(fs.readFileSync(metaPath, 'utf8'));
        if (!meta || typeof meta.blake3Hash !== 'string' || !/^[0-9a-f]{64}$/.test(meta.blake3Hash)) {
          continue;
        }
        const blobPath = path.join(this.storageDir, `${meta.blake3Hash}.enc`);
        if (!fs.existsSync(blobPath)) continue;
        const buf = fs.readFileSync(blobPath);
        // Guardrail: never load raw unencrypted meshes or tampered envelopes from disk
        if (isRawUnencryptedMesh(buf).isRaw) continue;
        if (buf.length < 30 || buf[0] !== 0x01) continue;
        if (blake3Hex(buf) !== meta.blake3Hash) continue;

        this.blobs.set(meta.blake3Hash, {
          blake3Hash: meta.blake3Hash,
          filePath: blobPath,
          creatorDid: meta.creatorDid,
          assetFormat: meta.assetFormat || 'glb',
          keyBase64Url: meta.keyBase64Url,
          aad: meta.aad || 'linkpoint-worlds-asset-v1',
          sizeBytes: buf.length,
          pinned: true,
          storageBackend: meta.storageBackend || 'iroh-blobs-hub-pin',
          pinnedAt: meta.pinnedAt || new Date().toISOString(),
        });
        if (meta.creatorDid && !this.creatorNodeOnline.has(meta.creatorDid)) {
          this.creatorNodeOnline.set(meta.creatorDid, true);
        }
      } catch {
        // Skip corrupt metadata entries without crashing startup
      }
    }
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
    const pinnedAt = new Date().toISOString();
    let filePath = null;

    if (this.storageDir) {
      filePath = path.join(this.storageDir, `${blake3Hash}.enc`);
      const metaPath = path.join(this.storageDir, `${blake3Hash}.meta.json`);
      writeFileAtomic(filePath, buf);
      writeFileAtomic(
        metaPath,
        JSON.stringify(
          {
            blake3Hash,
            creatorDid,
            assetFormat,
            keyBase64Url,
            aad,
            sizeBytes: buf.length,
            pinned: true,
            storageBackend: 'iroh-blobs-hub-pin',
            pinnedAt,
          },
          null,
          2,
        ),
      );
    }

    const record = {
      blake3Hash,
      filePath,
      ...(filePath ? {} : { blobBytes: Buffer.from(buf) }),
      creatorDid,
      assetFormat,
      keyBase64Url,
      aad,
      sizeBytes: buf.length,
      pinned: true,
      storageBackend: 'iroh-blobs-hub-pin',
      pinnedAt,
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

  _readBlobBytes(record) {
    if (record.blobBytes) return record.blobBytes;
    if (record.filePath && fs.existsSync(record.filePath)) {
      return fs.readFileSync(record.filePath);
    }
    return null;
  }

  getBlobRecord(blake3Hash) {
    const record = this.blobs.get(blake3Hash);
    if (!record) return null;
    const blobBytes = this._readBlobBytes(record);
    if (!blobBytes) return null;
    return {
      ...record,
      blobBytes,
    };
  }

  /**
   * Streams the encrypted asset from the hub's pinned `iroh-blobs` mirror.
   * Succeeds even when the creator's origin node is offline.
   */
  streamEncryptedAsset(blake3Hash) {
    const record = this.getBlobRecord(blake3Hash);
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

/**
 * Authenticated AES-256-GCM encryption for 3D asset bundles.
 *
 * Guardrail enforcement: the managed hub NEVER stores or distributes raw
 * unencrypted `.glb` or `.fbx` payloads on buyer disks. Assets are encrypted
 * prior to pinning in `iroh-blobs` and decrypted strictly in volatile RAM
 * after license or demo-token verification.
 */

import crypto from 'node:crypto';
import { blake3Hex } from './blake3.mjs';

const GLB_MAGIC = Buffer.from('glTF', 'ascii'); // 0x67 0x6C 0x54 0x46
const FBX_BINARY_MAGIC = Buffer.from('Kaydara FBX Binary', 'ascii');
const FBX_ASCII_PREFIX = '; FBX ';

/**
 * Detects whether a raw buffer looks like an unencrypted `.glb`, `.gltf`, or `.fbx` asset.
 */
export function isRawUnencryptedMesh(buffer) {
  const buf = Buffer.isBuffer(buffer) ? buffer : Buffer.from(buffer);
  if (buf.length >= 4 && buf.subarray(0, 4).equals(GLB_MAGIC)) {
    return { isRaw: true, format: 'glb' };
  }
  if (
    buf.length >= FBX_BINARY_MAGIC.length &&
    buf.subarray(0, FBX_BINARY_MAGIC.length).equals(FBX_BINARY_MAGIC)
  ) {
    return { isRaw: true, format: 'fbx-binary' };
  }
  const headText = buf.subarray(0, Math.min(buf.length, 256)).toString('utf8').trimStart();
  if (headText.startsWith(FBX_ASCII_PREFIX)) {
    return { isRaw: true, format: 'fbx-ascii' };
  }
  if (headText.startsWith('{') && headText.includes('"asset"') && headText.includes('"version"')) {
    return { isRaw: true, format: 'gltf-json' };
  }
  return { isRaw: false, format: null };
}

export function generateContentKey() {
  return crypto.randomBytes(32);
}

/**
 * Encrypts a raw asset payload (e.g. a `.glb` mesh) into an authenticated
 * AES-256-GCM envelope and returns the envelope + BLAKE3 digest of the
 * serialized encrypted blob.
 */
export function encryptAssetBundle(rawBytes, contentKey = generateContentKey(), aad = 'linkpoint-worlds-asset-v1') {
  const plaintext = Buffer.isBuffer(rawBytes) ? rawBytes : Buffer.from(rawBytes);
  const key = Buffer.isBuffer(contentKey)
    ? contentKey
    : Buffer.from(contentKey, 'base64url');
  if (key.length !== 32) {
    throw new Error('Content encryption key must be 32 bytes (AES-256)');
  }

  const iv = crypto.randomBytes(12);
  const cipher = crypto.createCipheriv('aes-256-gcm', key, iv);
  cipher.setAAD(Buffer.from(aad, 'utf8'));
  const ciphertext = Buffer.concat([cipher.update(plaintext), cipher.final()]);
  const authTag = cipher.getAuthTag();

  // Wire envelope: [version:1][iv:12][authTag:16][ciphertext:N]
  const blobBytes = Buffer.concat([Buffer.from([0x01]), iv, authTag, ciphertext]);
  const blake3Hash = blake3Hex(blobBytes);

  return {
    encrypted: true,
    algorithm: 'AES-256-GCM',
    aad,
    blake3Hash,
    sizeBytes: blobBytes.length,
    blobBytes,
    keyBase64Url: key.toString('base64url'),
  };
}

/**
 * Decrypts an AES-256-GCM encrypted asset blob in volatile memory.
 */
export function decryptAssetBundle(blobBytes, keyBase64Url, aad = 'linkpoint-worlds-asset-v1') {
  const buf = Buffer.isBuffer(blobBytes) ? blobBytes : Buffer.from(blobBytes);
  if (buf.length < 30 || buf[0] !== 0x01) {
    throw new Error('Malformed encrypted asset envelope');
  }
  const iv = buf.subarray(1, 13);
  const authTag = buf.subarray(13, 29);
  const ciphertext = buf.subarray(29);
  const key = Buffer.from(keyBase64Url, 'base64url');

  const decipher = crypto.createDecipheriv('aes-256-gcm', key, iv);
  decipher.setAAD(Buffer.from(aad, 'utf8'));
  decipher.setAuthTag(authTag);
  return Buffer.concat([decipher.update(ciphertext), decipher.final()]);
}

/**
 * Derives an ephemeral demo-only session key using HKDF-SHA256 so that demo
 * sessions never expose the persistent license decryption key.
 */
export function deriveEphemeralDemoKey(masterSecret, sessionId, viewerDid) {
  const derived = crypto.hkdfSync(
    'sha256',
    Buffer.from(masterSecret),
    Buffer.from(sessionId, 'utf8'),
    Buffer.from(`linkpoint-demo-ram-only:${viewerDid}`, 'utf8'),
    32,
  );
  return Buffer.from(derived).toString('base64url');
}

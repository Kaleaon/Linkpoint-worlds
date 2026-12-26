/**
 * Disk-Backed Listing Media Store (Thumbnails & Gallery Images).
 *
 * - Validates image magic bytes strictly (PNG, JPEG, WebP only).
 * - Rejects SVG, HTML, executables, and any unrecognized binary formats.
 * - Content-addresses images by BLAKE3 hash and persists them on disk when
 *   `storageDir` is configured so restarts reload media without data loss.
 */

import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { blake3Hex } from '../crypto/blake3.mjs';
import { codedError } from '../errors.mjs';

export const DEFAULT_MAX_IMAGE_BYTES = 5 * 1024 * 1024; // 5 MiB

const PNG_MAGIC = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
const JPEG_MAGIC = Buffer.from([0xff, 0xd8, 0xff]);
const RIFF_MAGIC = Buffer.from('RIFF', 'ascii');
const WEBP_MAGIC = Buffer.from('WEBP', 'ascii');

/**
 * Detects an allowed raster image format from raw magic bytes.
 * Returns null for SVG, HTML, scripts, executables, or unknown formats.
 */
export function detectImageFormat(buffer) {
  const buf = Buffer.isBuffer(buffer) ? buffer : Buffer.from(buffer);
  if (buf.length >= PNG_MAGIC.length && buf.subarray(0, PNG_MAGIC.length).equals(PNG_MAGIC)) {
    return { format: 'png', mimeType: 'image/png', ext: '.png' };
  }
  if (buf.length >= JPEG_MAGIC.length && buf.subarray(0, JPEG_MAGIC.length).equals(JPEG_MAGIC)) {
    return { format: 'jpeg', mimeType: 'image/jpeg', ext: '.jpg' };
  }
  if (
    buf.length >= 12 &&
    buf.subarray(0, 4).equals(RIFF_MAGIC) &&
    buf.subarray(8, 12).equals(WEBP_MAGIC)
  ) {
    return { format: 'webp', mimeType: 'image/webp', ext: '.webp' };
  }
  return null;
}

function writeFileAtomic(targetPath, data) {
  const tmpPath = `${targetPath}.${crypto.randomBytes(6).toString('hex')}.tmp`;
  fs.writeFileSync(tmpPath, data);
  fs.renameSync(tmpPath, targetPath);
}

export class MediaStore {
  constructor({ storageDir = null, maxImageBytes = DEFAULT_MAX_IMAGE_BYTES } = {}) {
    this.storageDir = storageDir ? path.resolve(storageDir) : null;
    this.maxImageBytes = maxImageBytes;
    /** @type {Map<string, { mediaId: string, format: string, mimeType: string, ext: string, sizeBytes: number, uploaderDid: string, createdAt: string, filePath: string | null, imageBytes?: Buffer }>} */
    this.images = new Map();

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
        if (!meta || typeof meta.mediaId !== 'string' || !/^[0-9a-f]{64}$/.test(meta.mediaId)) {
          continue;
        }
        const ext = typeof meta.ext === 'string' && /^\.(png|jpg|webp)$/.test(meta.ext) ? meta.ext : null;
        if (!ext) continue;
        const filePath = path.join(this.storageDir, `${meta.mediaId}${ext}`);
        if (!fs.existsSync(filePath)) continue;
        const bytes = fs.readFileSync(filePath);
        const detected = detectImageFormat(bytes);
        if (!detected || detected.ext !== ext) continue;
        if (blake3Hex(bytes) !== meta.mediaId) continue;

        this.images.set(meta.mediaId, {
          mediaId: meta.mediaId,
          format: detected.format,
          mimeType: detected.mimeType,
          ext: detected.ext,
          sizeBytes: bytes.length,
          uploaderDid: meta.uploaderDid || 'unknown',
          createdAt: meta.createdAt || new Date().toISOString(),
          filePath,
        });
      } catch {
        // Skip corrupt metadata files without crashing hub startup
      }
    }
  }

  /**
   * Validates magic bytes & size, content-addresses by BLAKE3, and persists the image.
   */
  storeImage({ imageBytes, uploaderDid = 'unknown' }) {
    const buf = Buffer.isBuffer(imageBytes) ? imageBytes : Buffer.from(imageBytes);
    if (buf.length === 0) {
      throw codedError('INVALID_IMAGE_FORMAT', 'Image payload is empty', 400);
    }
    if (buf.length > this.maxImageBytes) {
      throw codedError(
        'PAYLOAD_TOO_LARGE',
        `Image exceeds maximum allowed size of ${this.maxImageBytes} bytes`,
        413,
      );
    }

    const detected = detectImageFormat(buf);
    if (!detected) {
      throw codedError(
        'INVALID_IMAGE_FORMAT',
        'Rejected image upload: only PNG, JPEG, and WebP files with valid magic bytes are allowed',
        400,
      );
    }

    const mediaId = blake3Hex(buf);
    const existing = this.images.get(mediaId);
    if (existing) {
      return {
        mediaId: existing.mediaId,
        url: `/api/media/${existing.mediaId}`,
        format: existing.format,
        mimeType: existing.mimeType,
        sizeBytes: existing.sizeBytes,
        createdAt: existing.createdAt,
      };
    }

    const createdAt = new Date().toISOString();
    let filePath = null;

    if (this.storageDir) {
      filePath = path.join(this.storageDir, `${mediaId}${detected.ext}`);
      const metaPath = path.join(this.storageDir, `${mediaId}.meta.json`);
      writeFileAtomic(filePath, buf);
      writeFileAtomic(
        metaPath,
        JSON.stringify(
          {
            mediaId,
            format: detected.format,
            mimeType: detected.mimeType,
            ext: detected.ext,
            sizeBytes: buf.length,
            uploaderDid,
            createdAt,
          },
          null,
          2,
        ),
      );
    }

    const record = {
      mediaId,
      format: detected.format,
      mimeType: detected.mimeType,
      ext: detected.ext,
      sizeBytes: buf.length,
      uploaderDid,
      createdAt,
      filePath,
      ...(filePath ? {} : { imageBytes: Buffer.from(buf) }),
    };
    this.images.set(mediaId, record);

    return {
      mediaId,
      url: `/api/media/${mediaId}`,
      format: record.format,
      mimeType: record.mimeType,
      sizeBytes: record.sizeBytes,
      createdAt: record.createdAt,
    };
  }

  hasImage(mediaId) {
    return typeof mediaId === 'string' && this.images.has(mediaId);
  }

  getImage(mediaId) {
    if (typeof mediaId !== 'string' || !/^[0-9a-f]{64}$/.test(mediaId)) {
      return null;
    }
    const record = this.images.get(mediaId);
    if (!record) return null;

    let imageBytes = record.imageBytes;
    if (!imageBytes && record.filePath) {
      if (!fs.existsSync(record.filePath)) return null;
      imageBytes = fs.readFileSync(record.filePath);
    }
    if (!imageBytes) return null;

    return {
      mediaId: record.mediaId,
      format: record.format,
      mimeType: record.mimeType,
      sizeBytes: record.sizeBytes,
      createdAt: record.createdAt,
      imageBytes,
    };
  }
}

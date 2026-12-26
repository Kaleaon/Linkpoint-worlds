/**
 * Marketplace Catalog, Storefront & Review Index (Requirement 1).
 *
 * - Rejects any asset upload lacking a valid creator DID provenance signature.
 * - Rejects any raw unencrypted `.glb` / `.fbx` payload via PinnedBlobStore.
 * - Indexes listings with category search, maturity ratings, permission
 *   filters, merchant storefronts, and buyer reviews.
 */

import crypto from 'node:crypto';
import { codedError } from '../errors.mjs';
import {
  MATURITY_RATINGS,
  normalizePermissions,
  verifyProvenanceManifest,
} from '../schemas/openSchemas.mjs';

export const LISTING_STATUSES = Object.freeze(['active', 'unlisted']);
export const SUPPORTED_ASSET_FORMATS = Object.freeze(['glb', 'gltf', 'vrm', 'fbx']);
const MEDIA_URL_RE = /^\/api\/media\/[0-9a-f]{64}$/;
const MAX_TAGS = 15;
const MAX_TAG_LENGTH = 32;
const MAX_GALLERY_IMAGES = 8;

export function normalizeAssetFormat(assetFormat, fallback = 'glb') {
  const fmt = String(assetFormat || fallback).trim().toLowerCase();
  if (!SUPPORTED_ASSET_FORMATS.includes(fmt)) {
    throw codedError(
      'INVALID_ASSET_FORMAT',
      `Unsupported 3D asset format: ${assetFormat}. Expected one of: ${SUPPORTED_ASSET_FORMATS.join(', ')}`,
      400,
    );
  }
  return fmt;
}

export function normalizeTags(rawTags) {
  if (rawTags === undefined || rawTags === null || rawTags === '') return [];
  const items = Array.isArray(rawTags)
    ? rawTags
    : typeof rawTags === 'string'
      ? rawTags.split(',')
      : [];
  const seen = new Set();
  const normalized = [];
  for (const item of items) {
    const cleaned = String(item ?? '')
      .trim()
      .replace(/^#+/, '')
      .replace(/\s+/g, ' ')
      .toLowerCase();
    if (!cleaned) continue;
    const bounded = cleaned.slice(0, MAX_TAG_LENGTH);
    if (seen.has(bounded)) continue;
    seen.add(bounded);
    normalized.push(bounded);
    if (normalized.length >= MAX_TAGS) break;
  }
  return normalized;
}

export function normalizeMediaUrl(url) {
  if (url === undefined || url === null || url === '') return null;
  const trimmed = String(url).trim();
  if (!trimmed) return null;
  if (!MEDIA_URL_RE.test(trimmed)) {
    throw codedError(
      'INVALID_MEDIA_URL',
      'Media URL must be a valid hub media reference (/api/media/<64-hex-hash>)',
      400,
    );
  }
  return trimmed;
}

export function normalizeGalleryUrls(urls) {
  if (urls === undefined || urls === null) return [];
  if (!Array.isArray(urls)) {
    throw codedError('INVALID_MEDIA_URL', 'galleryImages must be an array of media URLs', 400);
  }
  const seen = new Set();
  const result = [];
  for (const raw of urls) {
    const valid = normalizeMediaUrl(raw);
    if (!valid || seen.has(valid)) continue;
    seen.add(valid);
    result.push(valid);
    if (result.length >= MAX_GALLERY_IMAGES) break;
  }
  return result;
}

export class CatalogService {
  constructor({ blobStore, payoutService }) {
    this.blobStore = blobStore;
    this.payoutService = payoutService;
    /** @type {Map<string, object>} listingId -> listing */
    this.listings = new Map();
    /** @type {Map<string, object>} creatorDid -> storefront */
    this.storefronts = new Map();
    /** @type {Map<string, Array<object>>} listingId -> reviews[] */
    this.reviews = new Map();
    /** @type {Map<string, number>} listingId -> active sales count */
    this.salesCounts = new Map();
  }

  recordSale(listingId) {
    if (!this.listings.has(listingId)) return 0;
    const next = (this.salesCounts.get(listingId) || 0) + 1;
    this.salesCounts.set(listingId, next);
    return next;
  }

  recordSaleReversal(listingId) {
    if (!this.listings.has(listingId)) return 0;
    const next = Math.max(0, (this.salesCounts.get(listingId) || 0) - 1);
    this.salesCounts.set(listingId, next);
    return next;
  }

  registerStorefront({ creatorDid, name, slug, bio = '', processorAccountId }) {
    if (!creatorDid || !name) {
      throw new Error('creatorDid and storefront name are required');
    }
    const normalizedSlug =
      slug ||
      name
        .toLowerCase()
        .replace(/[^a-z0-9]+/g, '-')
        .replace(/^-|-$/g, '');
    const storefront = {
      creatorDid,
      name,
      slug: normalizedSlug,
      bio,
      processorAccountId: processorAccountId || `acct_delegated_${normalizedSlug}`,
      kycDelegatedToProcessor: true,
      createdAt: new Date().toISOString(),
    };
    this.storefronts.set(creatorDid, storefront);
    return storefront;
  }

  getStorefront(creatorDidOrSlug) {
    if (this.storefronts.has(creatorDidOrSlug)) {
      return this.storefronts.get(creatorDidOrSlug);
    }
    for (const sf of this.storefronts.values()) {
      if (sf.slug === creatorDidOrSlug) return sf;
    }
    return null;
  }

  listStorefronts() {
    return [...this.storefronts.values()].map((sf) => ({
      ...sf,
      creatorNodeOnline: this.blobStore.isCreatorNodeOnline(sf.creatorDid),
      listingCount: [...this.listings.values()].filter(
        (l) => l.creatorDid === sf.creatorDid && l.status === 'active',
      ).length,
    }));
  }

  /**
   * Publishes a creator-signed listing.
   * Guardrails:
   *  1. Rejects raw unencrypted `.glb` / `.fbx` payloads.
   *  2. Rejects any upload lacking a valid Ed25519 creator DID provenance signature.
   */
  publishListing({
    title,
    description,
    category,
    maturityRating = 'General',
    priceCents,
    currency = 'USD',
    permissions,
    demoEnabled = true,
    wasmScriptId = null,
    previewMeshSpec = null,
    encryptedBlobBytes = null,
    assetHash = null,
    contentKeyBase64Url,
    assetFormat = 'glb',
    provenanceManifest,
    tags = [],
    thumbnailUrl = null,
    galleryImages = [],
    releaseNotes = 'Initial release',
    createdAt = null,
  }) {
    if (!MATURITY_RATINGS.includes(maturityRating)) {
      throw codedError('INVALID_MATURITY_RATING', `Invalid maturityRating: ${maturityRating}`);
    }
    if (!Number.isInteger(priceCents) || (priceCents !== 0 && priceCents < 50)) {
      throw codedError(
        'INVALID_PRICE',
        'priceCents must be 0 (freebie) or an integer >= 50 ($0.50 minimum)',
      );
    }

    const resolvedFormat = normalizeAssetFormat(assetFormat || provenanceManifest?.assetFormat, 'glb');
    const normalizedTags = normalizeTags(tags);
    const normalizedThumbnail = normalizeMediaUrl(thumbnailUrl);
    const normalizedGallery = normalizeGalleryUrls(galleryImages);

    // Step 1: Verify creator DID provenance signature BEFORE pinning
    const provCheck = verifyProvenanceManifest(provenanceManifest);
    if (!provCheck.valid) {
      throw codedError(
        'INVALID_PROVENANCE_SIGNATURE',
        `Rejected upload: invalid creator DID provenance signature (${provCheck.reason})`,
      );
    }

    // Step 2: Use pre-pinned encrypted blob (binary upload) or pin inline encrypted bytes
    let pinResult;
    const hasInlineBytes =
      encryptedBlobBytes &&
      (Buffer.isBuffer(encryptedBlobBytes) ? encryptedBlobBytes.length > 0 : encryptedBlobBytes.byteLength > 0);
    if (assetHash && !hasInlineBytes) {
      const existingBlob = this.blobStore.getBlobRecord(assetHash);
      if (!existingBlob) {
        throw codedError('BLOB_NOT_FOUND', `Pinned blob not found for BLAKE3 hash ${assetHash}`);
      }
      if (existingBlob.creatorDid !== provenanceManifest.creatorDid) {
        throw codedError(
          'FORBIDDEN_CREATOR_MISMATCH',
          'Pre-pinned blob creatorDid does not match provenance manifest creatorDid',
        );
      }
      pinResult = {
        blake3Hash: existingBlob.blake3Hash,
        sizeBytes: existingBlob.sizeBytes,
        pinned: true,
        pinnedAt: existingBlob.pinnedAt,
        storageBackend: existingBlob.storageBackend,
      };
    } else {
      pinResult = this.blobStore.pinEncryptedBlob({
        blobBytes: encryptedBlobBytes || Buffer.alloc(0),
        creatorDid: provenanceManifest.creatorDid,
        assetFormat: resolvedFormat,
        keyBase64Url: contentKeyBase64Url,
      });
    }

    // Step 3: Verify BLAKE3 hash matches signed provenance manifest
    if (pinResult.blake3Hash !== provenanceManifest.assetHash) {
      throw codedError(
        'PROVENANCE_HASH_MISMATCH',
        `Rejected upload: encrypted blob BLAKE3 hash (${pinResult.blake3Hash}) does not match signed provenance (${provenanceManifest.assetHash})`,
      );
    }

    const storefront =
      this.storefronts.get(provenanceManifest.creatorDid) ||
      this.registerStorefront({
        creatorDid: provenanceManifest.creatorDid,
        name: `Creator ${provenanceManifest.creatorDid.slice(-8)}`,
      });

    const listingId = `lst_${crypto.randomBytes(6).toString('hex')}`;
    const feeBreakdown = this.payoutService.calculateFeeSplit(priceCents);
    const resolvedCreatedAt = createdAt || new Date().toISOString();
    const resolvedWasmScriptId = wasmScriptId || provenanceManifest.wasmScriptId || null;
    const resolvedPreviewMeshSpec = previewMeshSpec || { shape: 'wearable-visor', accentColor: '#38bdf8' };

    const initialVersion = {
      version: 1,
      assetHash: pinResult.blake3Hash,
      assetFormat: resolvedFormat,
      encryptedSizeBytes: pinResult.sizeBytes,
      wasmScriptId: resolvedWasmScriptId,
      previewMeshSpec: resolvedPreviewMeshSpec,
      provenanceManifest,
      releaseNotes: String(releaseNotes || 'Initial release').trim(),
      publishedAt: resolvedCreatedAt,
    };

    const listing = {
      listingId,
      title,
      description,
      category,
      maturityRating,
      priceCents,
      currency,
      permissions: normalizePermissions(permissions || provenanceManifest.permissions),
      demoEnabled: Boolean(demoEnabled),
      status: 'active',
      currentVersion: 1,
      versions: [initialVersion],
      tags: normalizedTags,
      thumbnailUrl: normalizedThumbnail,
      galleryImages: normalizedGallery,
      wasmScriptId: resolvedWasmScriptId,
      previewMeshSpec: resolvedPreviewMeshSpec,
      assetHash: pinResult.blake3Hash,
      assetFormat: resolvedFormat,
      encryptedSizeBytes: pinResult.sizeBytes,
      pinnedMirror: true,
      creatorDid: provenanceManifest.creatorDid,
      storefrontSlug: storefront.slug,
      storefrontName: storefront.name,
      provenanceManifest,
      feeBreakdown,
      createdAt: resolvedCreatedAt,
      updatedAt: resolvedCreatedAt,
    };

    this.listings.set(listingId, listing);
    this.reviews.set(listingId, []);
    this.salesCounts.set(listingId, 0);
    return this.enrichListing(listing);
  }

  /**
   * Updates listing metadata, price, permissions, demo toggle, or visibility status.
   * Does not alter past orders, escrow amounts, or already-minted license permissions.
   */
  updateListing({
    listingId,
    requesterDid,
    title,
    description,
    category,
    maturityRating,
    priceCents,
    permissions,
    demoEnabled,
    status,
    wasmScriptId,
    previewMeshSpec,
    tags,
    thumbnailUrl,
    galleryImages,
  }) {
    const listing = this.listings.get(listingId);
    if (!listing) {
      const err = new Error(`Listing not found: ${listingId}`);
      err.code = 'LISTING_NOT_FOUND';
      throw err;
    }
    if (!requesterDid || listing.creatorDid !== requesterDid) {
      const err = new Error('Only the listing creator DID can edit this listing');
      err.code = 'FORBIDDEN_CREATOR_MISMATCH';
      throw err;
    }

    if (title !== undefined) {
      const trimmed = String(title).trim();
      if (!trimmed) {
        const err = new Error('Listing title cannot be empty');
        err.code = 'INVALID_LISTING_UPDATE';
        throw err;
      }
      listing.title = trimmed;
    }
    if (description !== undefined) {
      listing.description = String(description);
    }
    if (category !== undefined) {
      const trimmed = String(category).trim();
      if (!trimmed) {
        const err = new Error('Listing category cannot be empty');
        err.code = 'INVALID_LISTING_UPDATE';
        throw err;
      }
      listing.category = trimmed;
    }
    if (maturityRating !== undefined) {
      if (!MATURITY_RATINGS.includes(maturityRating)) {
        const err = new Error(`Invalid maturityRating: ${maturityRating}`);
        err.code = 'INVALID_MATURITY_RATING';
        throw err;
      }
      listing.maturityRating = maturityRating;
    }
    if (priceCents !== undefined) {
      if (!Number.isInteger(priceCents) || (priceCents !== 0 && priceCents < 50)) {
        throw codedError(
          'INVALID_PRICE',
          'priceCents must be 0 (freebie) or an integer >= 50 ($0.50 minimum)',
        );
      }
      listing.priceCents = priceCents;
      listing.feeBreakdown = this.payoutService.calculateFeeSplit(priceCents);
    }
    if (permissions !== undefined) {
      listing.permissions = normalizePermissions(permissions);
    }
    if (demoEnabled !== undefined) {
      listing.demoEnabled = Boolean(demoEnabled);
    }
    if (status !== undefined) {
      if (!LISTING_STATUSES.includes(status)) {
        const err = new Error(`Invalid listing status: ${status}. Expected one of: ${LISTING_STATUSES.join(', ')}`);
        err.code = 'INVALID_LISTING_STATUS';
        throw err;
      }
      listing.status = status;
    }
    if (wasmScriptId !== undefined) {
      listing.wasmScriptId = wasmScriptId || null;
    }
    if (previewMeshSpec !== undefined && previewMeshSpec !== null) {
      listing.previewMeshSpec = previewMeshSpec;
    }
    if (tags !== undefined) {
      listing.tags = normalizeTags(tags);
    }
    if (thumbnailUrl !== undefined) {
      listing.thumbnailUrl = normalizeMediaUrl(thumbnailUrl);
    }
    if (galleryImages !== undefined) {
      listing.galleryImages = normalizeGalleryUrls(galleryImages);
    }

    listing.updatedAt = new Date().toISOString();
    return this.enrichListing(listing);
  }

  /**
   * Publishes a new patched asset version for an existing listing.
   * Guardrails:
   *  1. Enforces creator DID ownership.
   *  2. Requires a fresh valid Ed25519 provenance signature & BLAKE3 hash match.
   *  3. Rejects raw unencrypted `.glb`/`.fbx` payloads via PinnedBlobStore.
   *  4. Appends to `versions` and keeps all prior encrypted blobs pinned.
   */
  publishListingVersion({
    listingId,
    requesterDid,
    encryptedBlobBytes = null,
    assetHash = null,
    contentKeyBase64Url,
    assetFormat,
    provenanceManifest,
    wasmScriptId,
    previewMeshSpec,
    releaseNotes = '',
  }) {
    const listing = this.listings.get(listingId);
    if (!listing) {
      const err = new Error(`Listing not found: ${listingId}`);
      err.code = 'LISTING_NOT_FOUND';
      throw err;
    }
    if (!requesterDid || listing.creatorDid !== requesterDid) {
      const err = new Error('Only the listing creator DID can publish new versions');
      err.code = 'FORBIDDEN_CREATOR_MISMATCH';
      throw err;
    }

    // Step 1: Verify fresh creator DID provenance signature BEFORE pinning
    const provCheck = verifyProvenanceManifest(provenanceManifest);
    if (!provCheck.valid) {
      const err = new Error(`Rejected version upload: invalid creator DID provenance signature (${provCheck.reason})`);
      err.code = 'INVALID_PROVENANCE_SIGNATURE';
      throw err;
    }
    if (provenanceManifest.creatorDid !== listing.creatorDid) {
      const err = new Error('Provenance manifest creatorDid does not match listing creatorDid');
      err.code = 'FORBIDDEN_CREATOR_MISMATCH';
      throw err;
    }

    const resolvedFormat = normalizeAssetFormat(
      assetFormat || provenanceManifest.assetFormat || listing.assetFormat,
      'glb',
    );

    // Step 2: Use pre-pinned binary blob or pin inline encrypted bytes (prior blobs remain pinned)
    let pinResult;
    const hasInlineBytes =
      encryptedBlobBytes &&
      (Buffer.isBuffer(encryptedBlobBytes) ? encryptedBlobBytes.length > 0 : encryptedBlobBytes.byteLength > 0);
    if (assetHash && !hasInlineBytes) {
      const existingBlob = this.blobStore.getBlobRecord(assetHash);
      if (!existingBlob) {
        throw codedError('BLOB_NOT_FOUND', `Pinned blob not found for BLAKE3 hash ${assetHash}`);
      }
      if (existingBlob.creatorDid !== listing.creatorDid) {
        throw codedError(
          'FORBIDDEN_CREATOR_MISMATCH',
          'Pre-pinned blob creatorDid does not match listing creatorDid',
        );
      }
      pinResult = {
        blake3Hash: existingBlob.blake3Hash,
        sizeBytes: existingBlob.sizeBytes,
        pinned: true,
        pinnedAt: existingBlob.pinnedAt,
        storageBackend: existingBlob.storageBackend,
      };
    } else {
      pinResult = this.blobStore.pinEncryptedBlob({
        blobBytes: encryptedBlobBytes || Buffer.alloc(0),
        creatorDid: listing.creatorDid,
        assetFormat: resolvedFormat,
        keyBase64Url: contentKeyBase64Url,
      });
    }

    // Step 3: Verify BLAKE3 hash matches signed provenance manifest
    if (pinResult.blake3Hash !== provenanceManifest.assetHash) {
      const err = new Error(
        `Rejected version upload: encrypted blob BLAKE3 hash (${pinResult.blake3Hash}) does not match signed provenance (${provenanceManifest.assetHash})`,
      );
      err.code = 'PROVENANCE_HASH_MISMATCH';
      throw err;
    }

    const nextVersion = listing.currentVersion + 1;
    const publishedAt = new Date().toISOString();
    const resolvedWasmScriptId =
      wasmScriptId !== undefined
        ? wasmScriptId || null
        : provenanceManifest.wasmScriptId !== undefined
          ? provenanceManifest.wasmScriptId || null
          : listing.wasmScriptId;
    const resolvedPreviewMeshSpec = previewMeshSpec || listing.previewMeshSpec;

    const versionEntry = {
      version: nextVersion,
      assetHash: pinResult.blake3Hash,
      assetFormat: resolvedFormat,
      encryptedSizeBytes: pinResult.sizeBytes,
      wasmScriptId: resolvedWasmScriptId,
      previewMeshSpec: resolvedPreviewMeshSpec,
      provenanceManifest,
      releaseNotes: String(releaseNotes || `Version ${nextVersion} update`).trim(),
      publishedAt,
    };

    listing.versions.push(versionEntry);
    listing.currentVersion = nextVersion;
    listing.assetHash = pinResult.blake3Hash;
    listing.assetFormat = resolvedFormat;
    listing.encryptedSizeBytes = pinResult.sizeBytes;
    listing.wasmScriptId = resolvedWasmScriptId;
    listing.previewMeshSpec = resolvedPreviewMeshSpec;
    listing.provenanceManifest = provenanceManifest;
    listing.updatedAt = publishedAt;

    return {
      listing: this.enrichListing(listing),
      version: versionEntry,
    };
  }

  getListingVersions(listingId) {
    const listing = this.listings.get(listingId);
    if (!listing) return null;
    return listing.versions.map((v) => ({ ...v }));
  }

  getListing(listingId) {
    const listing = this.listings.get(listingId);
    return listing ? this.enrichListing(listing) : null;
  }

  enrichListing(listing) {
    const listingReviews = this.reviews.get(listing.listingId) || [];
    const avgRating =
      listingReviews.length > 0
        ? Number(
            (
              listingReviews.reduce((sum, r) => sum + r.rating, 0) /
              listingReviews.length
            ).toFixed(2),
          )
        : null;
    return {
      ...listing,
      tags: [...(listing.tags || [])],
      galleryImages: [...(listing.galleryImages || [])],
      versions: listing.versions.map((v) => ({ ...v })),
      creatorNodeOnline: this.blobStore.isCreatorNodeOnline(listing.creatorDid),
      reviewCount: listingReviews.length,
      averageRating: avgRating,
      salesCount: this.salesCounts.get(listing.listingId) || 0,
      reviews: listingReviews,
    };
  }

  /**
   * Search, filter, and sort listings by query, category, maturity rating,
   * permission flags (copy, modify, transfer), merchant storefront, demo availability,
   * price range (minPriceCents, maxPriceCents, freeOnly), and sort mode.
   * Excludes `unlisted` items unless `includeUnlisted` is truthy.
   */
  searchListings(filters = {}) {
    let items = [...this.listings.values()];
    const normalizedQuery = filters.q ? String(filters.q).trim().toLowerCase() : '';

    const includeUnlisted = filters.includeUnlisted === true || filters.includeUnlisted === 'true';
    if (!includeUnlisted) {
      items = items.filter((l) => l.status === 'active');
    }

    if (normalizedQuery) {
      items = items.filter(
        (l) =>
          l.title.toLowerCase().includes(normalizedQuery) ||
          l.description.toLowerCase().includes(normalizedQuery) ||
          l.category.toLowerCase().includes(normalizedQuery) ||
          l.storefrontName.toLowerCase().includes(normalizedQuery) ||
          (l.tags || []).some((t) => t.includes(normalizedQuery)),
      );
    }
    if (filters.tag) {
      const normalizedTag = String(filters.tag).trim().replace(/^#+/, '').toLowerCase();
      if (normalizedTag) {
        items = items.filter((l) => (l.tags || []).includes(normalizedTag));
      }
    }
    if (filters.category && filters.category !== 'All') {
      items = items.filter((l) => l.category.toLowerCase() === filters.category.toLowerCase());
    }
    if (filters.maturityRating && filters.maturityRating !== 'All') {
      items = items.filter((l) => l.maturityRating === filters.maturityRating);
    }
    if (filters.copy === true || filters.copy === 'true') {
      items = items.filter((l) => l.permissions.copy);
    }
    if (filters.modify === true || filters.modify === 'true') {
      items = items.filter((l) => l.permissions.modify);
    }
    if (filters.transfer === true || filters.transfer === 'true') {
      items = items.filter((l) => l.permissions.transfer);
    }
    if (filters.demoOnly === true || filters.demoOnly === 'true') {
      items = items.filter((l) => l.demoEnabled);
    }
    if (filters.storefront) {
      items = items.filter(
        (l) => l.storefrontSlug === filters.storefront || l.creatorDid === filters.storefront,
      );
    }
    if (filters.freeOnly === true || filters.freeOnly === 'true') {
      items = items.filter((l) => l.priceCents === 0);
    }
    if (
      filters.minPriceCents !== undefined &&
      filters.minPriceCents !== null &&
      filters.minPriceCents !== ''
    ) {
      const minPrice = Number(filters.minPriceCents);
      if (Number.isFinite(minPrice)) {
        items = items.filter((l) => l.priceCents >= minPrice);
      }
    }
    if (
      filters.maxPriceCents !== undefined &&
      filters.maxPriceCents !== null &&
      filters.maxPriceCents !== ''
    ) {
      const maxPrice = Number(filters.maxPriceCents);
      if (Number.isFinite(maxPrice)) {
        items = items.filter((l) => l.priceCents <= maxPrice);
      }
    }

    const enriched = items.map((l) => this.enrichListing(l));
    const sortMode = filters.sort || 'relevance';

    const relevanceScore = (listing) => {
      if (!normalizedQuery) return 0;
      const title = listing.title.toLowerCase();
      const storefront = listing.storefrontName.toLowerCase();
      const category = listing.category.toLowerCase();
      const desc = listing.description.toLowerCase();
      let score = 0;
      if (title === normalizedQuery) score += 100;
      else if (title.startsWith(normalizedQuery)) score += 60;
      else if (title.includes(normalizedQuery)) score += 40;
      if (storefront.includes(normalizedQuery)) score += 25;
      if (category.includes(normalizedQuery)) score += 20;
      const tags = listing.tags || [];
      if (tags.includes(normalizedQuery)) score += 35;
      else if (tags.some((t) => t.includes(normalizedQuery))) score += 18;
      if (desc.includes(normalizedQuery)) score += 10;
      return score;
    };

    const tieBreak = (a, b) => {
      const createdDiff = Date.parse(b.createdAt) - Date.parse(a.createdAt);
      if (createdDiff !== 0) return createdDiff;
      return a.listingId.localeCompare(b.listingId);
    };

    enriched.sort((a, b) => {
      switch (sortMode) {
        case 'price_asc': {
          const diff = a.priceCents - b.priceCents;
          return diff !== 0 ? diff : tieBreak(a, b);
        }
        case 'price_desc': {
          const diff = b.priceCents - a.priceCents;
          return diff !== 0 ? diff : tieBreak(a, b);
        }
        case 'newest': {
          return tieBreak(a, b);
        }
        case 'rating': {
          const ratingA = a.averageRating === null ? -1 : a.averageRating;
          const ratingB = b.averageRating === null ? -1 : b.averageRating;
          if (ratingB !== ratingA) return ratingB - ratingA;
          if (b.reviewCount !== a.reviewCount) return b.reviewCount - a.reviewCount;
          return tieBreak(a, b);
        }
        case 'best_selling': {
          const diff = b.salesCount - a.salesCount;
          return diff !== 0 ? diff : tieBreak(a, b);
        }
        case 'relevance':
        default: {
          const scoreDiff = relevanceScore(b) - relevanceScore(a);
          return scoreDiff !== 0 ? scoreDiff : tieBreak(a, b);
        }
      }
    });

    return enriched;
  }

  addReview({ listingId, buyerDid, buyerName, rating, comment, verifiedPurchase = false }) {
    if (!this.listings.has(listingId)) {
      throw codedError('LISTING_NOT_FOUND', `Listing not found: ${listingId}`);
    }
    if (!Number.isInteger(rating) || rating < 1 || rating > 5) {
      throw codedError('INVALID_RATING', 'Rating must be an integer between 1 and 5');
    }
    const review = {
      reviewId: `rev_${crypto.randomBytes(5).toString('hex')}`,
      listingId,
      buyerDid,
      buyerName: buyerName || buyerDid.slice(-10),
      rating,
      comment: String(comment || '').trim(),
      verifiedPurchase: Boolean(verifiedPurchase),
      createdAt: new Date().toISOString(),
    };
    this.reviews.get(listingId).unshift(review);
    return review;
  }
}

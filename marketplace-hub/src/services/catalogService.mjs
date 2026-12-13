/**
 * Marketplace Catalog, Storefront & Review Index (Requirement 1).
 *
 * - Rejects any asset upload lacking a valid creator DID provenance signature.
 * - Rejects any raw unencrypted `.glb` / `.fbx` payload via PinnedBlobStore.
 * - Indexes listings with category search, maturity ratings, permission
 *   filters, merchant storefronts, and buyer reviews.
 */

import crypto from 'node:crypto';
import {
  MATURITY_RATINGS,
  normalizePermissions,
  verifyProvenanceManifest,
} from '../schemas/openSchemas.mjs';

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
      listingCount: [...this.listings.values()].filter((l) => l.creatorDid === sf.creatorDid).length,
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
    encryptedBlobBytes,
    contentKeyBase64Url,
    assetFormat = 'glb',
    provenanceManifest,
  }) {
    if (!MATURITY_RATINGS.includes(maturityRating)) {
      const err = new Error(`Invalid maturityRating: ${maturityRating}`);
      err.code = 'INVALID_MATURITY_RATING';
      throw err;
    }
    if (!Number.isInteger(priceCents) || priceCents < 50) {
      const err = new Error('priceCents must be an integer >= 50 ($0.50 minimum)');
      err.code = 'INVALID_PRICE';
      throw err;
    }

    // Step 1: Verify creator DID provenance signature BEFORE pinning
    const provCheck = verifyProvenanceManifest(provenanceManifest);
    if (!provCheck.valid) {
      const err = new Error(`Rejected upload: invalid creator DID provenance signature (${provCheck.reason})`);
      err.code = 'INVALID_PROVENANCE_SIGNATURE';
      throw err;
    }

    // Step 2: Pin encrypted blob (also enforces raw unencrypted mesh rejection)
    const pinResult = this.blobStore.pinEncryptedBlob({
      blobBytes: encryptedBlobBytes,
      creatorDid: provenanceManifest.creatorDid,
      assetFormat,
      keyBase64Url: contentKeyBase64Url,
    });

    // Step 3: Verify BLAKE3 hash matches signed provenance manifest
    if (pinResult.blake3Hash !== provenanceManifest.assetHash) {
      const err = new Error(
        `Rejected upload: encrypted blob BLAKE3 hash (${pinResult.blake3Hash}) does not match signed provenance (${provenanceManifest.assetHash})`,
      );
      err.code = 'PROVENANCE_HASH_MISMATCH';
      throw err;
    }

    const storefront =
      this.storefronts.get(provenanceManifest.creatorDid) ||
      this.registerStorefront({
        creatorDid: provenanceManifest.creatorDid,
        name: `Creator ${provenanceManifest.creatorDid.slice(-8)}`,
      });

    const listingId = `lst_${crypto.randomBytes(6).toString('hex')}`;
    const feeBreakdown = this.payoutService.calculateFeeSplit(priceCents);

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
      wasmScriptId: wasmScriptId || provenanceManifest.wasmScriptId || null,
      previewMeshSpec: previewMeshSpec || { shape: 'wearable-visor', accentColor: '#38bdf8' },
      assetHash: pinResult.blake3Hash,
      assetFormat,
      encryptedSizeBytes: pinResult.sizeBytes,
      pinnedMirror: true,
      creatorDid: provenanceManifest.creatorDid,
      storefrontSlug: storefront.slug,
      storefrontName: storefront.name,
      provenanceManifest,
      feeBreakdown,
      createdAt: new Date().toISOString(),
    };

    this.listings.set(listingId, listing);
    this.reviews.set(listingId, []);
    return this.enrichListing(listing);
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
      creatorNodeOnline: this.blobStore.isCreatorNodeOnline(listing.creatorDid),
      reviewCount: listingReviews.length,
      averageRating: avgRating,
      reviews: listingReviews,
    };
  }

  /**
   * Search and filter listings by query, category, maturity rating,
   * permission flags (copy, modify, transfer), merchant storefront, and demo availability.
   */
  searchListings(filters = {}) {
    let items = [...this.listings.values()];

    if (filters.q) {
      const q = filters.q.toLowerCase();
      items = items.filter(
        (l) =>
          l.title.toLowerCase().includes(q) ||
          l.description.toLowerCase().includes(q) ||
          l.category.toLowerCase().includes(q) ||
          l.storefrontName.toLowerCase().includes(q),
      );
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

    return items.map((l) => this.enrichListing(l));
  }

  addReview({ listingId, buyerDid, buyerName, rating, comment, verifiedPurchase = false }) {
    if (!this.listings.has(listingId)) {
      const err = new Error(`Listing not found: ${listingId}`);
      err.code = 'LISTING_NOT_FOUND';
      throw err;
    }
    if (!Number.isInteger(rating) || rating < 1 || rating > 5) {
      const err = new Error('Rating must be an integer between 1 and 5');
      err.code = 'INVALID_RATING';
      throw err;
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

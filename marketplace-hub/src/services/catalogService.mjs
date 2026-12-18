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
    createdAt = null,
  }) {
    if (!MATURITY_RATINGS.includes(maturityRating)) {
      const err = new Error(`Invalid maturityRating: ${maturityRating}`);
      err.code = 'INVALID_MATURITY_RATING';
      throw err;
    }
    if (!Number.isInteger(priceCents) || (priceCents !== 0 && priceCents < 50)) {
      const err = new Error('priceCents must be 0 (freebie) or an integer >= 50 ($0.50 minimum)');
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
      createdAt: createdAt || new Date().toISOString(),
    };

    this.listings.set(listingId, listing);
    this.reviews.set(listingId, []);
    this.salesCounts.set(listingId, 0);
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
      salesCount: this.salesCounts.get(listing.listingId) || 0,
      reviews: listingReviews,
    };
  }

  /**
   * Search, filter, and sort listings by query, category, maturity rating,
   * permission flags (copy, modify, transfer), merchant storefront, demo availability,
   * price range (minPriceCents, maxPriceCents, freeOnly), and sort mode.
   */
  searchListings(filters = {}) {
    let items = [...this.listings.values()];
    const normalizedQuery = filters.q ? String(filters.q).trim().toLowerCase() : '';

    if (normalizedQuery) {
      items = items.filter(
        (l) =>
          l.title.toLowerCase().includes(normalizedQuery) ||
          l.description.toLowerCase().includes(normalizedQuery) ||
          l.category.toLowerCase().includes(normalizedQuery) ||
          l.storefrontName.toLowerCase().includes(normalizedQuery),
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

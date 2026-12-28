/**
 * Multi-Item Cart, Gift-to-DID Checkout, Atomic DID License Minting &
 * Self-Service Redelivery Service (Requirements 3 & 5).
 *
 * - Supports multi-item carts with per-item `giftToDid` recipients.
 * - Delegates fiat settlement to DelegatedPaymentGateway (zero raw card storage).
 * - Atomically mints signed DID License Receipts ONLY after settlement succeeds.
 * - Serves self-service redelivery streams from pinned `iroh-blobs` mirrors even
 *   when the creator's origin node is offline (blocking revoked licenses).
 */

import crypto from 'node:crypto';
import { isValidDidKey } from '../crypto/did.mjs';
import { codedError } from '../errors.mjs';
import { createSignedLicenseReceipt, verifyLicenseReceipt } from '../schemas/openSchemas.mjs';
import { assertNoRawCardData } from './paymentGateway.mjs';

export const MAX_GIFT_MESSAGE_LENGTH = 280;

export class CheckoutService {
  constructor({
    hubIdentity,
    catalogService,
    blobStore,
    paymentGateway,
    payoutService,
    revocationService,
    enforceFreebieClaimLimit = true,
  }) {
    this.hubIdentity = hubIdentity;
    this.catalogService = catalogService;
    this.blobStore = blobStore;
    this.paymentGateway = paymentGateway;
    this.payoutService = payoutService;
    this.revocationService = revocationService;
    this.enforceFreebieClaimLimit = enforceFreebieClaimLimit;

    /** @type {Map<string, Array<{ cartItemId: string, listingId: string, giftToDid: string | null, giftMessage: string | null }>>} */
    this.carts = new Map();
    /** @type {Map<string, Array<{ listingId: string, savedAt: string }>>} */
    this.wishlists = new Map();
    /** @type {Map<string, object>} orderId -> order */
    this.orders = new Map();
    /** @type {Map<string, object>} licenseId -> license record */
    this.licenses = new Map();
  }

  getWishlist(buyerDid) {
    const rawItems = this.wishlists.get(buyerDid) || [];
    const items = rawItems
      .map((entry) => {
        const listing = this.catalogService.getListing(entry.listingId);
        if (!listing) return null;
        return {
          listingId: listing.listingId,
          title: listing.title,
          description: listing.description,
          category: listing.category,
          maturityRating: listing.maturityRating,
          storefrontName: listing.storefrontName,
          creatorDid: listing.creatorDid,
          priceCents: listing.priceCents,
          currency: listing.currency,
          permissions: listing.permissions,
          demoEnabled: listing.demoEnabled,
          wasmScriptId: listing.wasmScriptId,
          status: listing.status,
          unlisted: listing.status === 'unlisted',
          averageRating: listing.averageRating,
          reviewCount: listing.reviewCount,
          savedAt: entry.savedAt,
        };
      })
      .filter(Boolean);

    return {
      buyerDid,
      items,
      itemCount: items.length,
    };
  }

  addToWishlist({ buyerDid, listingId }) {
    if (!isValidDidKey(buyerDid)) {
      throw codedError('INVALID_DID', 'Invalid buyerDid');
    }
    const listing = this.catalogService.getListing(listingId);
    if (!listing) {
      throw codedError('LISTING_NOT_FOUND', `Listing not found: ${listingId}`);
    }
    if (!this.wishlists.has(buyerDid)) {
      this.wishlists.set(buyerDid, []);
    }
    const entries = this.wishlists.get(buyerDid);
    if (entries.some((entry) => entry.listingId === listingId)) {
      return this.getWishlist(buyerDid);
    }
    if (listing.status === 'unlisted') {
      throw codedError(
        'LISTING_UNLISTED',
        `Listing ${listingId} is currently unlisted and cannot be added to wishlist`,
      );
    }
    entries.push({
      listingId,
      savedAt: new Date().toISOString(),
    });
    return this.getWishlist(buyerDid);
  }

  removeFromWishlist({ buyerDid, listingId }) {
    if (!isValidDidKey(buyerDid)) {
      throw codedError('INVALID_DID', 'Invalid buyerDid');
    }
    const entries = this.wishlists.get(buyerDid) || [];
    this.wishlists.set(
      buyerDid,
      entries.filter((entry) => entry.listingId !== listingId),
    );
    return this.getWishlist(buyerDid);
  }

  getCart(buyerDid) {
    const rawItems = this.carts.get(buyerDid) || [];
    const items = rawItems
      .map((item) => {
        const listing = this.catalogService.getListing(item.listingId);
        if (!listing) return null;
        return {
          cartItemId: item.cartItemId,
          listingId: listing.listingId,
          title: listing.title,
          storefrontName: listing.storefrontName,
          creatorDid: listing.creatorDid,
          priceCents: listing.priceCents,
          currency: listing.currency,
          permissions: listing.permissions,
          giftToDid: item.giftToDid,
          giftMessage: item.giftMessage || null,
          recipientDid: item.giftToDid || buyerDid,
          feeBreakdown: this.payoutService.calculateFeeSplit(listing.priceCents),
        };
      })
      .filter(Boolean);

    const totalCents = items.reduce((sum, i) => sum + i.priceCents, 0);
    return {
      buyerDid,
      items,
      itemCount: items.length,
      totalCents,
      currency: 'USD',
    };
  }

  addToCart({ buyerDid, listingId, giftToDid = null, giftMessage = null }) {
    if (!isValidDidKey(buyerDid)) {
      throw codedError('INVALID_DID', 'Invalid buyerDid');
    }

    let normalizedGiftToDid = null;
    if (giftToDid !== null && giftToDid !== undefined && giftToDid !== '') {
      if (typeof giftToDid !== 'string' || !isValidDidKey(giftToDid.trim())) {
        throw codedError('INVALID_GIFT_DID', 'Invalid giftToDid recipient DID');
      }
      normalizedGiftToDid = giftToDid.trim();
    }

    let normalizedGiftMessage = null;
    if (giftMessage !== null && giftMessage !== undefined) {
      if (typeof giftMessage !== 'string') {
        throw codedError('INVALID_GIFT_MESSAGE', 'Gift note must be a string', 400);
      }
      const trimmed = giftMessage.trim();
      if (trimmed.length > MAX_GIFT_MESSAGE_LENGTH) {
        throw codedError(
          'INVALID_GIFT_MESSAGE',
          `Gift note cannot exceed ${MAX_GIFT_MESSAGE_LENGTH} characters`,
          400,
        );
      }
      if (normalizedGiftToDid && trimmed.length > 0) {
        normalizedGiftMessage = trimmed;
      }
    }

    const listing = this.catalogService.getListing(listingId);
    if (!listing) {
      throw codedError('LISTING_NOT_FOUND', `Listing not found: ${listingId}`);
    }
    if (listing.status === 'unlisted') {
      const err = new Error(`Listing ${listingId} is currently unlisted and cannot be added to cart`);
      err.code = 'LISTING_UNLISTED';
      throw err;
    }
    if (!this.carts.has(buyerDid)) this.carts.set(buyerDid, []);
    this.carts.get(buyerDid).push({
      cartItemId: `ci_${crypto.randomBytes(4).toString('hex')}`,
      listingId,
      giftToDid: normalizedGiftToDid,
      giftMessage: normalizedGiftMessage,
    });
    return this.getCart(buyerDid);
  }

  removeFromCart({ buyerDid, cartItemId }) {
    const items = this.carts.get(buyerDid) || [];
    this.carts.set(
      buyerDid,
      items.filter((i) => i.cartItemId !== cartItemId),
    );
    return this.getCart(buyerDid);
  }

  clearCart(buyerDid) {
    this.carts.set(buyerDid, []);
    return this.getCart(buyerDid);
  }

  /**
   * Executes atomic cart checkout:
   * 1. Enforces PCI guard (no raw card fields) and validates non-empty cart.
   * 2. Enforces duplicate unrevoked freebie claim guard when enabled.
   * 3. For carts with totalCents > 0, settles fiat payment via DelegatedPaymentGateway.
   *    For $0.00 carts, bypasses fiat settlement and uses a `free_` settlementRef.
   * 4. Mints signed DID License Receipts for all items and records escrow ONLY for paid items.
   */
  checkoutCart({ buyerDid, paymentMethodToken = null, rawRequestPayload = null, nowMs = Date.now() }) {
    if (rawRequestPayload) {
      assertNoRawCardData(rawRequestPayload);
    }

    const cart = this.getCart(buyerDid);
    if (cart.items.length === 0) {
      throw codedError('EMPTY_CART', 'Cannot checkout an empty cart');
    }

    // Reject checkout before payment settlement if any cart item has been unlisted
    for (const item of cart.items) {
      const listing = this.catalogService.getListing(item.listingId);
      if (!listing) {
        throw codedError('LISTING_NOT_FOUND', `Listing not found: ${item.listingId}`);
      }
      if (listing.status === 'unlisted') {
        throw codedError(
          'LISTING_UNLISTED',
          `"${listing.title}" is currently unlisted and cannot be purchased. Remove it from your cart to continue.`,
          undefined,
          {
            listingId: listing.listingId,
            listingTitle: listing.title,
            cartItemId: item.cartItemId,
          },
        );
      }
    }

    if (this.enforceFreebieClaimLimit) {
      const seenFreebieKeys = new Set();
      for (const item of cart.items) {
        if (item.priceCents === 0) {
          const claimKey = `${item.recipientDid}::${item.listingId}`;
          const duplicateInCart = seenFreebieKeys.has(claimKey);
          if (duplicateInCart || this.hasActiveLicenseForRecipient(item.recipientDid, item.listingId)) {
            const isGift = Boolean(item.giftToDid && item.giftToDid !== buyerDid);
            let message;
            if (duplicateInCart) {
              message = isGift
                ? `"${item.title}" is a free item and is already in your cart for this recipient. Remove the duplicate copy to continue.`
                : `"${item.title}" is a free item and is already in your cart. Remove the duplicate copy to continue.`;
            } else {
              message = isGift
                ? `The selected recipient has already claimed "${item.title}". Remove it from your cart or choose another recipient.`
                : `You have already claimed "${item.title}". Remove it from your cart to continue.`;
            }
            throw codedError('FREEBIE_ALREADY_CLAIMED', message, undefined, {
              listingId: item.listingId,
              listingTitle: item.title,
              cartItemId: item.cartItemId,
              isGift,
            });
          }
          seenFreebieKeys.add(claimKey);
        }
      }
    }

    const orderId = `ord_${crypto.randomBytes(6).toString('hex')}`;
    const issuedAt = new Date(nowMs).toISOString();

    let settlement;
    if (cart.totalCents === 0) {
      const freeSettlementRef = `free_${crypto.randomBytes(8).toString('hex')}`;
      settlement = {
        settlementRef: freeSettlementRef,
        orderId,
        buyerDid,
        amountCents: 0,
        currency: cart.currency,
        processor: 'Zero-Cost Freebie Claim (No Fiat Settlement)',
        paymentMethodToken: null,
        status: 'settled_free',
        cardDataStored: false,
        settledAt: issuedAt,
      };
    } else {
      // Atomic gate: paid subtotal MUST settle before any license or ledger entry is created
      settlement = this.paymentGateway.settlePayment({
        orderId,
        buyerDid,
        amountCents: cart.totalCents,
        currency: cart.currency,
        paymentMethodToken,
        rawPayload: rawRequestPayload,
      });
    }

    const mintedLicenses = [];

    for (const item of cart.items) {
      const listing = this.catalogService.getListing(item.listingId);
      const licenseId = `lic_${crypto.randomBytes(8).toString('hex')}`;
      const isFreeItem = listing.priceCents === 0;
      const itemSettlementRef = isFreeItem
        ? cart.totalCents === 0
          ? settlement.settlementRef
          : `free_${crypto.randomBytes(8).toString('hex')}`
        : settlement.settlementRef;

      const receipt = createSignedLicenseReceipt({
        hubIdentity: this.hubIdentity,
        licenseId,
        orderId,
        listingId: listing.listingId,
        assetHash: listing.assetHash,
        buyerDid: item.recipientDid,
        purchaserDid: buyerDid,
        creatorDid: listing.creatorDid,
        permissions: listing.permissions,
        wasmScriptId: listing.wasmScriptId,
        settlementRef: itemSettlementRef,
        issuedAt,
      });

      const escrowEntry = isFreeItem
        ? null
        : this.payoutService.recordSaleEscrow({
            orderId,
            licenseId,
            listingId: listing.listingId,
            listingTitle: listing.title,
            creatorDid: listing.creatorDid,
            buyerDid: item.recipientDid,
            grossAmountCents: listing.priceCents,
            settlementRef: itemSettlementRef,
            nowMs,
          });

      const licenseRecord = {
        licenseId,
        orderId,
        listingId: listing.listingId,
        listingTitle: listing.title,
        storefrontName: listing.storefrontName,
        priceCents: listing.priceCents,
        assetHash: listing.assetHash,
        assetVersion: listing.currentVersion || 1,
        assetFormat: listing.assetFormat,
        buyerDid: item.recipientDid,
        purchaserDid: buyerDid,
        isGift: Boolean(item.giftToDid && item.giftToDid !== buyerDid),
        giftMessage: item.giftMessage || null,
        creatorDid: listing.creatorDid,
        wasmScriptId: listing.wasmScriptId,
        settlementRef: itemSettlementRef,
        escrowReleasesAt: escrowEntry ? escrowEntry.escrowReleasesAt : null,
        receipt,
        status: 'active',
        redeliveryCount: 0,
        issuedAt,
      };
      this.licenses.set(licenseId, licenseRecord);
      this.catalogService.recordSale(listing.listingId);
      mintedLicenses.push(licenseRecord);
    }

    const order = {
      orderId,
      buyerDid,
      totalCents: cart.totalCents,
      currency: cart.currency,
      settlementRef: settlement.settlementRef,
      processor: settlement.processor,
      status: cart.totalCents === 0 ? 'settled_free' : 'settled',
      createdAt: issuedAt,
      licenseIds: mintedLicenses.map((l) => l.licenseId),
    };
    this.orders.set(orderId, order);
    this.clearCart(buyerDid);

    return {
      order,
      settlement,
      licenses: mintedLicenses,
    };
  }

  hasActiveLicenseForRecipient(recipientDid, listingId) {
    for (const lic of this.licenses.values()) {
      if (
        lic.buyerDid === recipientDid &&
        lic.listingId === listingId &&
        !this.revocationService.isLicenseRevoked(lic.licenseId)
      ) {
        return true;
      }
    }
    return false;
  }

  getOrdersForBuyer(buyerDid) {
    return [...this.orders.values()]
      .filter((o) => o.buyerDid === buyerDid)
      .sort((a, b) => Date.parse(b.createdAt) - Date.parse(a.createdAt))
      .map((o) => ({
        ...o,
        licenses: o.licenseIds.map((id) => this.enrichLicense(this.licenses.get(id))),
      }));
  }

  getInventoryForDid(ownerDid) {
    return [...this.licenses.values()]
      .filter((l) => l.buyerDid === ownerDid || l.purchaserDid === ownerDid)
      .sort((a, b) => Date.parse(b.issuedAt) - Date.parse(a.issuedAt))
      .map((l) => this.enrichLicense(l));
  }

  getLicense(licenseId) {
    const rec = this.licenses.get(licenseId);
    return rec ? this.enrichLicense(rec) : null;
  }

  enrichLicense(rec) {
    if (!rec) return null;
    const revoked = this.revocationService.isLicenseRevoked(rec.licenseId);
    const listing = this.catalogService.getListing(rec.listingId);
    const ownedVersion = rec.assetVersion || 1;
    const latestVersion = listing ? listing.currentVersion : ownedVersion;
    const availableVersions = listing
      ? listing.versions.map((v) => ({
          version: v.version,
          assetHash: v.assetHash,
          wasmScriptId: v.wasmScriptId,
          releaseNotes: v.releaseNotes,
          publishedAt: v.publishedAt,
        }))
      : [
          {
            version: ownedVersion,
            assetHash: rec.assetHash,
            wasmScriptId: rec.wasmScriptId,
            releaseNotes: 'Purchased version',
            publishedAt: rec.issuedAt,
          },
        ];

    return {
      ...rec,
      ownedVersion,
      latestVersion,
      updateAvailable: latestVersion > ownedVersion,
      listingStatus: listing ? listing.status : 'active',
      availableVersions,
      status: revoked ? 'revoked' : rec.status,
      revoked,
      creatorNodeOnline: this.blobStore.isCreatorNodeOnline(rec.creatorDid),
    };
  }

  hasActivePurchase(buyerDid, listingId) {
    for (const lic of this.licenses.values()) {
      if (
        (lic.buyerDid === buyerDid || lic.purchaserDid === buyerDid) &&
        lic.listingId === listingId &&
        !this.revocationService.isLicenseRevoked(lic.licenseId)
      ) {
        return true;
      }
    }
    return false;
  }

  /**
   * Self-service redelivery from the hub's pinned `iroh-blobs` mirror (Requirement 5).
   * Works even when the creator's origin node is offline or the listing is unlisted,
   * while blocking revoked licenses. Supports optional `version` (defaults to
   * `listing.currentVersion`) and re-mints a `linkpoint.worlds/license/v1` receipt
   * preserving `licenseId` and original `permissions` when the asset version changes.
   */
  requestRedelivery({ licenseId, requesterDid, version = null }) {
    const rec = this.licenses.get(licenseId);
    if (!rec) {
      throw codedError('LICENSE_NOT_FOUND', `License not found: ${licenseId}`);
    }
    if (rec.buyerDid !== requesterDid && rec.purchaserDid !== requesterDid) {
      throw codedError('UNAUTHORIZED_REDELIVERY', 'Requester DID does not own this license');
    }
    const sigCheck = verifyLicenseReceipt(rec.receipt, this.hubIdentity.did);
    if (!sigCheck.valid) {
      throw codedError('INVALID_LICENSE', `License receipt signature invalid: ${sigCheck.reason}`);
    }
    if (this.revocationService.isLicenseRevoked(licenseId)) {
      throw codedError(
        'LICENSE_REVOKED',
        `Redelivery blocked: license ${licenseId} has been revoked`,
      );
    }

    const listing = this.catalogService.getListing(rec.listingId);
    let targetVersionNumber = listing ? listing.currentVersion : (rec.assetVersion || 1);

    if (version !== null && version !== undefined) {
      if (!Number.isInteger(version) || version < 1) {
        const err = new Error(`Invalid asset version requested: ${version}`);
        err.code = 'INVALID_VERSION';
        throw err;
      }
      targetVersionNumber = version;
    }

    let targetAssetHash = rec.assetHash;
    let targetWasmScriptId = rec.wasmScriptId;

    if (listing && Array.isArray(listing.versions) && listing.versions.length > 0) {
      const targetVersionEntry = listing.versions.find((v) => v.version === targetVersionNumber);
      if (!targetVersionEntry) {
        const err = new Error(
          `Version ${targetVersionNumber} not found for listing ${rec.listingId}`,
        );
        err.code = 'VERSION_NOT_FOUND';
        throw err;
      }
      targetAssetHash = targetVersionEntry.assetHash;
      targetWasmScriptId = targetVersionEntry.wasmScriptId;
    }

    const stream = this.blobStore.streamEncryptedAsset(targetAssetHash);
    const nowIso = new Date().toISOString();

    let receiptToReturn = rec.receipt;
    let receiptReissued = false;

    if (targetAssetHash !== rec.assetHash || targetWasmScriptId !== rec.wasmScriptId) {
      receiptToReturn = createSignedLicenseReceipt({
        hubIdentity: this.hubIdentity,
        licenseId: rec.licenseId,
        orderId: rec.orderId,
        listingId: rec.listingId,
        assetHash: targetAssetHash,
        buyerDid: rec.buyerDid,
        purchaserDid: rec.purchaserDid,
        creatorDid: rec.creatorDid,
        permissions: rec.receipt.permissions,
        wasmScriptId: targetWasmScriptId,
        settlementRef: rec.settlementRef,
        issuedAt: nowIso,
      });
      rec.receipt = receiptToReturn;
      rec.assetHash = targetAssetHash;
      rec.wasmScriptId = targetWasmScriptId;
      receiptReissued = true;
    }

    rec.assetVersion = targetVersionNumber;
    rec.redeliveryCount += 1;
    rec.lastRedeliveredAt = nowIso;

    return {
      licenseId,
      orderId: rec.orderId,
      listingTitle: rec.listingTitle,
      version: targetVersionNumber,
      latestVersion: listing ? listing.currentVersion : targetVersionNumber,
      receiptReissued,
      redeliveryCount: rec.redeliveryCount,
      redeliveredAt: rec.lastRedeliveredAt,
      creatorNodeOnline: stream.creatorNodeOnline,
      servedFrom: stream.servedFrom,
      encryptedStream: {
        blake3Hash: stream.blake3Hash,
        sizeBytes: stream.sizeBytes,
        encrypted: true,
        algorithm: stream.algorithm,
        aad: stream.aad,
        ciphertextBase64: stream.ciphertextBase64,
        headers: stream.headers,
      },
      licenseReceipt: receiptToReturn,
    };
  }
}

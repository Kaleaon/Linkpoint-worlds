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
import { createSignedLicenseReceipt, verifyLicenseReceipt } from '../schemas/openSchemas.mjs';

export class CheckoutService {
  constructor({
    hubIdentity,
    catalogService,
    blobStore,
    paymentGateway,
    payoutService,
    revocationService,
  }) {
    this.hubIdentity = hubIdentity;
    this.catalogService = catalogService;
    this.blobStore = blobStore;
    this.paymentGateway = paymentGateway;
    this.payoutService = payoutService;
    this.revocationService = revocationService;

    /** @type {Map<string, Array<{ cartItemId: string, listingId: string, giftToDid: string | null }>>} */
    this.carts = new Map();
    /** @type {Map<string, object>} orderId -> order */
    this.orders = new Map();
    /** @type {Map<string, object>} licenseId -> license record */
    this.licenses = new Map();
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

  addToCart({ buyerDid, listingId, giftToDid = null }) {
    if (!isValidDidKey(buyerDid)) {
      const err = new Error('Invalid buyerDid');
      err.code = 'INVALID_DID';
      throw err;
    }
    if (giftToDid && !isValidDidKey(giftToDid)) {
      const err = new Error('Invalid giftToDid recipient DID');
      err.code = 'INVALID_GIFT_DID';
      throw err;
    }
    const listing = this.catalogService.getListing(listingId);
    if (!listing) {
      const err = new Error(`Listing not found: ${listingId}`);
      err.code = 'LISTING_NOT_FOUND';
      throw err;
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
      giftToDid: giftToDid || null,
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
   * 1. Validates non-empty cart and delegated payment token (rejecting raw card fields).
   * 2. Settles fiat payment via DelegatedPaymentGateway.
   * 3. ONLY if settlement succeeds, mints signed DID License Receipts and records escrow.
   */
  checkoutCart({ buyerDid, paymentMethodToken, rawRequestPayload = null, nowMs = Date.now() }) {
    const cart = this.getCart(buyerDid);
    if (cart.items.length === 0) {
      const err = new Error('Cannot checkout an empty cart');
      err.code = 'EMPTY_CART';
      throw err;
    }

    // Reject checkout before payment settlement if any cart item has been unlisted
    for (const item of cart.items) {
      const listing = this.catalogService.getListing(item.listingId);
      if (!listing) {
        const err = new Error(`Listing not found: ${item.listingId}`);
        err.code = 'LISTING_NOT_FOUND';
        throw err;
      }
      if (listing.status === 'unlisted') {
        const err = new Error(`Listing "${listing.title}" (${listing.listingId}) is unlisted and cannot be purchased`);
        err.code = 'LISTING_UNLISTED';
        throw err;
      }
    }

    const orderId = `ord_${crypto.randomBytes(6).toString('hex')}`;

    // Atomic gate: payment MUST settle before any license or ledger entry is created
    const settlement = this.paymentGateway.settlePayment({
      orderId,
      buyerDid,
      amountCents: cart.totalCents,
      currency: cart.currency,
      paymentMethodToken,
      rawPayload: rawRequestPayload,
    });

    const mintedLicenses = [];
    const issuedAt = new Date(nowMs).toISOString();

    for (const item of cart.items) {
      const listing = this.catalogService.getListing(item.listingId);
      const licenseId = `lic_${crypto.randomBytes(8).toString('hex')}`;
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
        settlementRef: settlement.settlementRef,
        issuedAt,
      });

      const escrowEntry = this.payoutService.recordSaleEscrow({
        orderId,
        licenseId,
        listingId: listing.listingId,
        listingTitle: listing.title,
        creatorDid: listing.creatorDid,
        buyerDid: item.recipientDid,
        grossAmountCents: listing.priceCents,
        settlementRef: settlement.settlementRef,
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
        creatorDid: listing.creatorDid,
        wasmScriptId: listing.wasmScriptId,
        settlementRef: settlement.settlementRef,
        escrowReleasesAt: escrowEntry.escrowReleasesAt,
        receipt,
        status: 'active',
        redeliveryCount: 0,
        issuedAt,
      };
      this.licenses.set(licenseId, licenseRecord);
      mintedLicenses.push(licenseRecord);
    }

    const order = {
      orderId,
      buyerDid,
      totalCents: cart.totalCents,
      currency: cart.currency,
      settlementRef: settlement.settlementRef,
      processor: settlement.processor,
      status: 'settled',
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
      const err = new Error(`License not found: ${licenseId}`);
      err.code = 'LICENSE_NOT_FOUND';
      throw err;
    }
    if (rec.buyerDid !== requesterDid && rec.purchaserDid !== requesterDid) {
      const err = new Error('Requester DID does not own this license');
      err.code = 'UNAUTHORIZED_REDELIVERY';
      throw err;
    }
    const sigCheck = verifyLicenseReceipt(rec.receipt, this.hubIdentity.did);
    if (!sigCheck.valid) {
      const err = new Error(`License receipt signature invalid: ${sigCheck.reason}`);
      err.code = 'INVALID_LICENSE';
      throw err;
    }
    if (this.revocationService.isLicenseRevoked(licenseId)) {
      const err = new Error(`Redelivery blocked: license ${licenseId} has been revoked`);
      err.code = 'LICENSE_REVOKED';
      throw err;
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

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
import { assertNoRawCardData } from './paymentGateway.mjs';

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
      const err = new Error('Cannot checkout an empty cart');
      err.code = 'EMPTY_CART';
      throw err;
    }

    if (this.enforceFreebieClaimLimit) {
      const seenFreebieKeys = new Set();
      for (const item of cart.items) {
        if (item.priceCents === 0) {
          const claimKey = `${item.recipientDid}::${item.listingId}`;
          if (seenFreebieKeys.has(claimKey) || this.hasActiveLicenseForRecipient(item.recipientDid, item.listingId)) {
            const err = new Error(
              `Freebie listing ${item.listingId} already has an active unrevoked license for recipient ${item.recipientDid}`,
            );
            err.code = 'FREEBIE_ALREADY_CLAIMED';
            throw err;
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
        assetFormat: listing.assetFormat,
        buyerDid: item.recipientDid,
        purchaserDid: buyerDid,
        isGift: Boolean(item.giftToDid && item.giftToDid !== buyerDid),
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
    return {
      ...rec,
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
   * Works even when the creator's origin node is offline, while blocking revoked licenses.
   */
  requestRedelivery({ licenseId, requesterDid }) {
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

    const stream = this.blobStore.streamEncryptedAsset(rec.assetHash);
    rec.redeliveryCount += 1;
    rec.lastRedeliveredAt = new Date().toISOString();

    return {
      licenseId,
      orderId: rec.orderId,
      listingTitle: rec.listingTitle,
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
      licenseReceipt: rec.receipt,
    };
  }
}

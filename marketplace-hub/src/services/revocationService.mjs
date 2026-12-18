/**
 * Refund / Chargeback & Signed Cryptographic Revocation List (CRL) Service (Requirement 6).
 *
 * - Processes buyer refunds during the escrow window (and chargebacks at any time).
 * - Returns fiat funds via the delegated payment processor and reverses creator escrow.
 * - Appends revoked license IDs to a monotonically versioned, Ed25519-signed CRL
 *   so federated worlds and remote WASM hosts can invalidate licenses offline.
 */

import { createSignedRevocationList } from '../schemas/openSchemas.mjs';

export class RevocationService {
  constructor({ hubIdentity, paymentGateway, payoutService }) {
    this.hubIdentity = hubIdentity;
    this.paymentGateway = paymentGateway;
    this.payoutService = payoutService;
    this.checkoutService = null; // linked after construction
    this.version = 0;
    /** @type {Map<string, object>} licenseId -> revocation entry */
    this.entries = new Map();
    this.signedCrl = createSignedRevocationList({
      hubIdentity: this.hubIdentity,
      version: this.version,
      entries: [],
    });
  }

  attachCheckoutService(checkoutService) {
    this.checkoutService = checkoutService;
  }

  isLicenseRevoked(licenseId) {
    return this.entries.has(licenseId);
  }

  getRevocationEntry(licenseId) {
    return this.entries.get(licenseId) || null;
  }

  getSignedRevocationList() {
    return this.signedCrl;
  }

  /**
   * Processes a buyer refund (during escrow window) or processor chargeback,
   * returns fiat funds, reverses escrow, and publishes a newly signed CRL.
   */
  processRefundOrChargeback({
    licenseId,
    requesterDid,
    reason = 'refund', // 'refund' | 'chargeback'
    notes = '',
    nowMs = Date.now(),
    actorRole = 'user', // 'user' | 'operator' | 'payment_processor'
  }) {
    if (!this.checkoutService) {
      throw new Error('CheckoutService not attached to RevocationService');
    }
    if (reason !== 'refund' && reason !== 'chargeback') {
      const err = new Error(`Invalid revocation reason: ${reason}`);
      err.code = 'INVALID_REFUND_REASON';
      throw err;
    }
    if (reason === 'chargeback' && actorRole !== 'operator' && actorRole !== 'payment_processor') {
      const err = new Error('Chargeback revocations require operator or payment processor authorization');
      err.code = 'UNAUTHORIZED_CHARGEBACK';
      throw err;
    }
    const lic = this.checkoutService.licenses.get(licenseId);
    if (!lic) {
      const err = new Error(`License not found: ${licenseId}`);
      err.code = 'LICENSE_NOT_FOUND';
      throw err;
    }
    if (reason === 'refund' && lic.purchaserDid !== requesterDid && lic.buyerDid !== requesterDid) {
      const err = new Error('Only the purchaser or license owner may request a refund');
      err.code = 'UNAUTHORIZED_REFUND';
      throw err;
    }
    if (this.entries.has(licenseId)) {
      const err = new Error(`License ${licenseId} is already revoked`);
      err.code = 'ALREADY_REVOKED';
      throw err;
    }

    if (lic.priceCents === 0 || (typeof lic.settlementRef === 'string' && lic.settlementRef.startsWith('free_'))) {
      const err = new Error('Zero-cost freebie licenses do not have a fiat charge and cannot be refunded');
      err.code = 'FREE_LICENSE_NON_REFUNDABLE';
      throw err;
    }

    // Escrow window check applies to buyer refunds (chargebacks can occur post-escrow)
    if (reason === 'refund' && nowMs > Date.parse(lic.escrowReleasesAt)) {
      const err = new Error('Escrow refund window has expired for this license');
      err.code = 'ESCROW_WINDOW_EXPIRED';
      throw err;
    }

    const refundRecord = this.paymentGateway.refundPayment({
      settlementRef: lic.settlementRef,
      amountCents: lic.priceCents,
      reason: notes ? `${reason}: ${notes}` : reason,
    });

    this.payoutService.reverseEscrowForRefund(licenseId);
    this.checkoutService.catalogService?.recordSaleReversal?.(lic.listingId);
    lic.status = 'revoked';

    const revokedAt = new Date(nowMs).toISOString();
    const entry = {
      licenseId: lic.licenseId,
      assetHash: lic.assetHash,
      buyerDid: lic.buyerDid,
      reason,
      revokedAt,
    };
    this.entries.set(licenseId, entry);
    this.version += 1;

    this.signedCrl = createSignedRevocationList({
      hubIdentity: this.hubIdentity,
      version: this.version,
      entries: [...this.entries.values()],
      updatedAt: revokedAt,
    });

    return {
      refund: refundRecord,
      revocationEntry: entry,
      revocationList: this.signedCrl,
    };
  }
}

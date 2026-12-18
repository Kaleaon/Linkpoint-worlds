/**
 * Refund / Chargeback & Signed Cryptographic Revocation List (CRL) Service (Requirement 6).
 *
 * - Processes buyer refunds during the escrow window (and chargebacks at any time).
 * - Returns fiat funds via the delegated payment processor and reverses creator escrow.
 * - Appends revoked license IDs to a monotonically versioned, Ed25519-signed CRL
 *   so federated worlds and remote WASM hosts can invalidate licenses offline.
 */

import { codedError } from '../errors.mjs';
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
      throw codedError('INVALID_REFUND_REASON', `Invalid revocation reason: ${reason}`);
    }
    if (reason === 'chargeback' && actorRole !== 'operator' && actorRole !== 'payment_processor') {
      throw codedError(
        'UNAUTHORIZED_CHARGEBACK',
        'Chargeback revocations require operator or payment processor authorization',
      );
    }
    const lic = this.checkoutService.licenses.get(licenseId);
    if (!lic) {
      throw codedError('LICENSE_NOT_FOUND', `License not found: ${licenseId}`);
    }
    if (reason === 'refund' && lic.purchaserDid !== requesterDid && lic.buyerDid !== requesterDid) {
      throw codedError(
        'UNAUTHORIZED_REFUND',
        'Only the purchaser or license owner may request a refund',
      );
    }
    if (this.entries.has(licenseId)) {
      throw codedError('ALREADY_REVOKED', `License ${licenseId} is already revoked`);
    }

    if (lic.priceCents === 0 || (typeof lic.settlementRef === 'string' && lic.settlementRef.startsWith('free_'))) {
      throw codedError(
        'FREE_LICENSE_NON_REFUNDABLE',
        'Zero-cost freebie licenses do not have a fiat charge and cannot be refunded',
      );
    }

    // Escrow window check applies to buyer refunds (chargebacks can occur post-escrow)
    if (reason === 'refund' && nowMs > Date.parse(lic.escrowReleasesAt)) {
      throw codedError(
        'ESCROW_WINDOW_EXPIRED',
        'Escrow refund window has expired for this license',
      );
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

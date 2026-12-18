/**
 * Refund / Chargeback & Signed Cryptographic Revocation List (CRL) Service (Requirement 6).
 *
 * - Processes buyer refunds during the escrow window (and chargebacks at any time).
 * - Returns fiat funds via the delegated payment processor and reverses creator escrow.
 * - Appends revoked license IDs to a monotonically versioned, Ed25519-signed CRL
 *   so federated worlds and remote WASM hosts can invalidate licenses offline.
 */

import crypto from 'node:crypto';
import { canonicalJson } from '../crypto/did.mjs';
import { codedError } from '../errors.mjs';
import {
  SCHEMA_IDS,
  createSignedRevocationDelta,
} from '../schemas/openSchemas.mjs';

const CRL_CANONICAL_PREFIX = Buffer.from('{"entries":[', 'utf8');

export class RevocationService {
  constructor({ hubIdentity, paymentGateway, payoutService }) {
    this.hubIdentity = hubIdentity;
    this.paymentGateway = paymentGateway;
    this.payoutService = payoutService;
    this.checkoutService = null; // linked after construction
    this.version = 0;
    /** @type {Map<string, object>} licenseId -> revocation entry */
    this.entries = new Map();
    /** @type {Array<object>} append-only revocation entries in version order (index v-1 = version v) */
    this.versionedEntries = [];
    /** Incremental UTF-8 canonical JSON buffer for all revocation entries */
    this._canonicalEntriesBuf = Buffer.alloc(1024);
    this._canonicalEntriesLen = 0;
    /** Cached compact JSON payload & strong ETag for current signedCrl */
    this._cachedCompactSnapshot = null;
    this._canonicalSuffixPrefix = `],"issuerHubDid":${JSON.stringify(this.hubIdentity.did)},"schema":${JSON.stringify(SCHEMA_IDS.REVOCATION_LIST)},"updatedAt":`;
    this.signedCrl = this._signCurrentRevocationList(new Date().toISOString());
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
   * Returns a cached compact JSON Buffer and strong ETag for the full signed CRL.
   */
  getCompactRevocationSnapshot() {
    if (!this._cachedCompactSnapshot || this._cachedCompactSnapshot.version !== this.version) {
      const bodyBuf = Buffer.from(JSON.stringify({ revocationList: this.signedCrl }), 'utf8');
      const etag = `"${crypto.createHash('sha256').update(bodyBuf).digest('base64url')}"`;
      this._cachedCompactSnapshot = {
        version: this.version,
        bodyBuf,
        etag,
      };
    }
    return this._cachedCompactSnapshot;
  }

  /**
   * Returns a signed delta payload containing only revocation entries added
   * after `sinceVersion` up through the current CRL version.
   */
  getSignedRevocationDelta(sinceVersion) {
    if (!Number.isInteger(sinceVersion) || sinceVersion < 0 || sinceVersion > this.version) {
      throw codedError(
        'INVALID_SINCE_VERSION',
        `Invalid sinceVersion: expected an integer between 0 and ${this.version}`,
      );
    }
    const deltaEntries = this.versionedEntries.slice(sinceVersion);
    return createSignedRevocationDelta({
      hubIdentity: this.hubIdentity,
      sinceVersion,
      version: this.version,
      entries: deltaEntries,
      updatedAt: this.signedCrl.updatedAt,
    });
  }

  _appendCanonicalEntry(entry) {
    const entryJson = canonicalJson(entry);
    const chunk = Buffer.from(
      this._canonicalEntriesLen > 0 ? `,${entryJson}` : entryJson,
      'utf8',
    );
    const required = this._canonicalEntriesLen + chunk.length;
    if (required > this._canonicalEntriesBuf.length) {
      let nextCap = this._canonicalEntriesBuf.length;
      while (nextCap < required) {
        nextCap *= 2;
      }
      const nextBuf = Buffer.allocUnsafe(nextCap);
      this._canonicalEntriesBuf.copy(nextBuf, 0, 0, this._canonicalEntriesLen);
      this._canonicalEntriesBuf = nextBuf;
    }
    chunk.copy(this._canonicalEntriesBuf, this._canonicalEntriesLen);
    this._canonicalEntriesLen = required;
  }

  _signCurrentRevocationList(updatedAt) {
    const suffixBuf = Buffer.from(
      `${this._canonicalSuffixPrefix}${JSON.stringify(updatedAt)},"version":${this.version}}`,
      'utf8',
    );
    const message = Buffer.concat([
      CRL_CANONICAL_PREFIX,
      this._canonicalEntriesBuf.subarray(0, this._canonicalEntriesLen),
      suffixBuf,
    ]);
    const sig = crypto.sign(null, message, this.hubIdentity.privateKey);
    return Object.freeze({
      schema: SCHEMA_IDS.REVOCATION_LIST,
      issuerHubDid: this.hubIdentity.did,
      version: this.version,
      updatedAt,
      entries: Object.freeze(this.versionedEntries.slice()),
      signature: Object.freeze({
        alg: 'Ed25519',
        signerDid: this.hubIdentity.did,
        value: sig.toString('base64url'),
      }),
    });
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
    const entry = Object.freeze({
      licenseId: lic.licenseId,
      assetHash: lic.assetHash,
      buyerDid: lic.buyerDid,
      reason,
      revokedAt,
    });
    this.entries.set(licenseId, entry);
    this.versionedEntries.push(entry);
    this._appendCanonicalEntry(entry);
    this.version += 1;

    this.signedCrl = this._signCurrentRevocationList(revokedAt);
    this._cachedCompactSnapshot = null;

    return {
      refund: refundRecord,
      revocationEntry: entry,
      revocationList: this.signedCrl,
    };
  }
}

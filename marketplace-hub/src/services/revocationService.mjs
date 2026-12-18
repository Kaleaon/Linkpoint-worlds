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

  getRevocationEntry(licenseId) {
    return this.entries.get(licenseId) || null;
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
      const err = new Error(
        `Invalid sinceVersion: expected an integer between 0 and ${this.version}`,
      );
      err.code = 'INVALID_SINCE_VERSION';
      throw err;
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

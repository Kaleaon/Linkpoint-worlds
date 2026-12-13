/**
 * Delegated Third-Party Fiat Payment Processor Adapter (Requirements 3 & 4, Guardrail 4).
 *
 * Delegates card custody, KYC, and tax forms (1099-K / W-8BEN) to a compliant
 * third-party processor (e.g. Stripe Connect). Strictly rejects any request
 * containing raw card PAN, CVV, or expiry fields so card data never touches hub storage.
 */

import crypto from 'node:crypto';

const FORBIDDEN_CARD_FIELDS = [
  'cardNumber',
  'card_number',
  'pan',
  'cvv',
  'cvc',
  'securityCode',
  'expiry',
  'expMonth',
  'expYear',
  'rawCard',
];

export function assertNoRawCardData(payload) {
  if (!payload || typeof payload !== 'object') return;
  for (const key of Object.keys(payload)) {
    if (FORBIDDEN_CARD_FIELDS.includes(key)) {
      const err = new Error(
        `PCI Guardrail Violation: raw card field '${key}' rejected; card custody must be delegated to the compliant payment processor via tokenized payment methods`,
      );
      err.code = 'RAW_CARD_DATA_REJECTED';
      throw err;
    }
    if (payload[key] && typeof payload[key] === 'object') {
      assertNoRawCardData(payload[key]);
    }
  }
}

export class DelegatedPaymentGateway {
  constructor({ processorName = 'Stripe Connect (Managed Delegation)' } = {}) {
    this.processorName = processorName;
    /** @type {Map<string, object>} settlementRef -> charge record */
    this.charges = new Map();
    /** @type {Map<string, object>} payoutId -> payout record */
    this.payouts = new Map();
    /** @type {Map<string, object>} creatorDid -> connected account */
    this.connectedAccounts = new Map();
  }

  onboardCreatorAccount({ creatorDid, country = 'US', taxFormType = 'W-9 / 1099-K' }) {
    const account = {
      creatorDid,
      processor: this.processorName,
      processorAccountId: `acct_${crypto.randomBytes(6).toString('hex')}`,
      kycStatus: 'verified_by_processor',
      taxFormDelegated: taxFormType,
      country,
      payoutsEnabled: true,
      onboardedAt: new Date().toISOString(),
    };
    this.connectedAccounts.set(creatorDid, account);
    return account;
  }

  getConnectedAccount(creatorDid) {
    if (!this.connectedAccounts.has(creatorDid)) {
      return this.onboardCreatorAccount({ creatorDid });
    }
    return this.connectedAccounts.get(creatorDid);
  }

  /**
   * Authorizes and settles a tokenized fiat payment intent.
   * Tokens starting with `pm_tok_decline` deterministically simulate a declined card.
   */
  settlePayment({ orderId, buyerDid, amountCents, currency = 'USD', paymentMethodToken, rawPayload = null }) {
    if (rawPayload) assertNoRawCardData(rawPayload);

    if (typeof paymentMethodToken !== 'string' || !paymentMethodToken.startsWith('pm_tok_')) {
      const err = new Error(
        'Invalid paymentMethodToken: must be a processor-issued token (pm_tok_*)',
      );
      err.code = 'INVALID_PAYMENT_TOKEN';
      throw err;
    }

    if (paymentMethodToken.startsWith('pm_tok_decline')) {
      const err = new Error('Fiat payment declined by issuing bank');
      err.code = 'PAYMENT_DECLINED';
      throw err;
    }

    const settlementRef = `ch_${crypto.randomBytes(8).toString('hex')}`;
    const record = {
      settlementRef,
      orderId,
      buyerDid,
      amountCents,
      currency,
      processor: this.processorName,
      paymentMethodToken,
      status: 'settled',
      cardDataStored: false,
      settledAt: new Date().toISOString(),
    };
    this.charges.set(settlementRef, record);
    return record;
  }

  refundPayment({ settlementRef, amountCents, reason = 'buyer_refund' }) {
    const charge = this.charges.get(settlementRef);
    if (!charge) {
      const err = new Error(`Charge not found: ${settlementRef}`);
      err.code = 'CHARGE_NOT_FOUND';
      throw err;
    }
    const refundId = `re_${crypto.randomBytes(6).toString('hex')}`;
    const refund = {
      refundId,
      settlementRef,
      amountCents,
      currency: charge.currency,
      reason,
      processor: this.processorName,
      status: 'refunded',
      refundedAt: new Date().toISOString(),
    };
    charge.refundedCents = (charge.refundedCents || 0) + amountCents;
    return refund;
  }

  executeCreatorPayout({ creatorDid, amountCents, currency = 'USD', ledgerEntryIds }) {
    const account = this.getConnectedAccount(creatorDid);
    if (!account.payoutsEnabled) {
      const err = new Error(`Creator account ${creatorDid} is not enabled for payouts`);
      err.code = 'PAYOUTS_DISABLED';
      throw err;
    }
    const payoutId = `po_${crypto.randomBytes(6).toString('hex')}`;
    const payout = {
      payoutId,
      creatorDid,
      processorAccountId: account.processorAccountId,
      processor: this.processorName,
      amountCents,
      currency,
      ledgerEntryIds,
      status: 'paid',
      paidAt: new Date().toISOString(),
    };
    this.payouts.set(payoutId, payout);
    return payout;
  }
}

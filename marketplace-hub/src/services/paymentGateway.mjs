/**
 * Delegated Third-Party Fiat Payment Processor Adapter (Requirements 3 & 4, Guardrail 4).
 *
 * Delegates card custody, KYC, and tax forms (1099-K / W-8BEN) to a compliant
 * third-party processor (e.g. Stripe Connect). Strictly rejects any request
 * containing raw card PAN, CVV, or expiry fields so card data never touches hub storage.
 */

import crypto from 'node:crypto';
import { codedError } from '../errors.mjs';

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
      throw codedError(
        'RAW_CARD_DATA_REJECTED',
        `PCI Guardrail Violation: raw card field '${key}' rejected; card custody must be delegated to the compliant payment processor via tokenized payment methods`,
      );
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
      throw codedError(
        'INVALID_PAYMENT_TOKEN',
        'Invalid paymentMethodToken: must be a processor-issued token (pm_tok_*)',
      );
    }

    if (paymentMethodToken.startsWith('pm_tok_decline')) {
      throw codedError('PAYMENT_DECLINED', 'Fiat payment declined by issuing bank');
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
      throw codedError('CHARGE_NOT_FOUND', `Charge not found: ${settlementRef}`);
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
      throw codedError(
        'PAYOUTS_DISABLED',
        `Creator account ${creatorDid} is not enabled for payouts`,
      );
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

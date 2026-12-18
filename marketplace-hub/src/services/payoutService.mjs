/**
 * Commission Schedule, Escrow Hold & Automated Creator Payouts (Requirement 4).
 *
 * - Publishes an explicit, transparent commission schedule.
 * - Records every settled sale in an immutable creator ledger.
 * - Holds creator proceeds in escrow during the configurable refund window.
 * - Automatically disburses cleared balances via the delegated payment processor.
 */

import crypto from 'node:crypto';

export const DEFAULT_COMMISSION_SCHEDULE = Object.freeze({
  version: '2026-v1',
  platformCommissionBps: 1000, // 10.0%
  processorFeeBps: 290,        // 2.9%
  processorFixedFeeCents: 30,  // $0.30
  escrowWindowSeconds: 7 * 24 * 3600, // 7 days
  currency: 'USD',
  kycAndTaxProvider: 'Delegated Payment Processor (Stripe Connect)',
  description:
    '10.0% Linkpoint Worlds hub commission + 2.9% + $0.30 delegated fiat processor fee; net creator proceeds clear after the 7-day refund escrow window.',
});

export class PayoutService {
  constructor({ paymentGateway, schedule = DEFAULT_COMMISSION_SCHEDULE } = {}) {
    this.paymentGateway = paymentGateway;
    this.schedule = { ...schedule };
    /** @type {Array<object>} */
    this.ledger = [];
    /** @type {Array<object>} */
    this.payoutHistory = [];
  }

  getCommissionSchedule() {
    return { ...this.schedule };
  }

  calculateFeeSplit(grossAmountCents) {
    if (grossAmountCents === 0) {
      return {
        grossAmountCents: 0,
        platformFeeCents: 0,
        processorFeeCents: 0,
        creatorNetCents: 0,
        platformRatePct: this.schedule.platformCommissionBps / 100,
        processorRatePct: this.schedule.processorFeeBps / 100,
        processorFixedFeeCents: 0,
        currency: this.schedule.currency,
      };
    }
    const platformFeeCents = Math.round(
      (grossAmountCents * this.schedule.platformCommissionBps) / 10000,
    );
    const processorFeeCents =
      Math.round((grossAmountCents * this.schedule.processorFeeBps) / 10000) +
      this.schedule.processorFixedFeeCents;
    const creatorNetCents = Math.max(0, grossAmountCents - platformFeeCents - processorFeeCents);
    return {
      grossAmountCents,
      platformFeeCents,
      processorFeeCents,
      creatorNetCents,
      platformRatePct: this.schedule.platformCommissionBps / 100,
      processorRatePct: this.schedule.processorFeeBps / 100,
      processorFixedFeeCents: this.schedule.processorFixedFeeCents,
      currency: this.schedule.currency,
    };
  }

  recordSaleEscrow({
    orderId,
    licenseId,
    listingId,
    listingTitle,
    creatorDid,
    buyerDid,
    grossAmountCents,
    settlementRef,
    nowMs = Date.now(),
  }) {
    const split = this.calculateFeeSplit(grossAmountCents);
    const entry = {
      entryId: `led_${crypto.randomBytes(6).toString('hex')}`,
      orderId,
      licenseId,
      listingId,
      listingTitle,
      creatorDid,
      buyerDid,
      settlementRef,
      ...split,
      status: 'escrow_held', // escrow_held | refunded | paid_out
      createdAt: new Date(nowMs).toISOString(),
      escrowReleasesAt: new Date(
        nowMs + this.schedule.escrowWindowSeconds * 1000,
      ).toISOString(),
      payoutId: null,
    };
    this.ledger.unshift(entry);
    return entry;
  }

  getLedgerEntryByLicense(licenseId) {
    return this.ledger.find((e) => e.licenseId === licenseId) || null;
  }

  reverseEscrowForRefund(licenseId) {
    const entry = this.getLedgerEntryByLicense(licenseId);
    if (!entry) return null;
    entry.status = 'refunded';
    entry.refundedAt = new Date().toISOString();
    return entry;
  }

  getCreatorSummary(creatorDid, nowMs = Date.now()) {
    const entries = this.ledger.filter((e) => e.creatorDid === creatorDid);
    let escrowHeldCents = 0;
    let clearedReadyCents = 0;
    let paidOutCents = 0;
    let refundedCents = 0;

    for (const e of entries) {
      if (e.status === 'refunded') {
        refundedCents += e.grossAmountCents;
      } else if (e.status === 'paid_out') {
        paidOutCents += e.creatorNetCents;
      } else if (e.status === 'escrow_held') {
        if (nowMs >= Date.parse(e.escrowReleasesAt)) {
          clearedReadyCents += e.creatorNetCents;
        } else {
          escrowHeldCents += e.creatorNetCents;
        }
      }
    }

    return {
      creatorDid,
      connectedAccount: this.paymentGateway.getConnectedAccount(creatorDid),
      schedule: this.getCommissionSchedule(),
      balances: {
        escrowHeldCents,
        clearedReadyCents,
        paidOutCents,
        refundedCents,
        currency: this.schedule.currency,
      },
      ledger: entries,
      payouts: this.payoutHistory.filter((p) => p.creatorDid === creatorDid),
    };
  }

  /**
   * Automatically disburses all cleared (post-escrow) balances for a creator
   * (or all creators if creatorDid is omitted) via the delegated payment processor.
   */
  runAutomatedPayouts({ creatorDid = null, nowMs = Date.now() } = {}) {
    const eligible = this.ledger.filter(
      (e) =>
        e.status === 'escrow_held' &&
        nowMs >= Date.parse(e.escrowReleasesAt) &&
        (!creatorDid || e.creatorDid === creatorDid),
    );

    const byCreator = new Map();
    for (const entry of eligible) {
      if (!byCreator.has(entry.creatorDid)) byCreator.set(entry.creatorDid, []);
      byCreator.get(entry.creatorDid).push(entry);
    }

    const executed = [];
    for (const [cDid, entries] of byCreator.entries()) {
      const totalNetCents = entries.reduce((sum, e) => sum + e.creatorNetCents, 0);
      if (totalNetCents <= 0) continue;
      const payout = this.paymentGateway.executeCreatorPayout({
        creatorDid: cDid,
        amountCents: totalNetCents,
        currency: this.schedule.currency,
        ledgerEntryIds: entries.map((e) => e.entryId),
      });
      for (const e of entries) {
        e.status = 'paid_out';
        e.payoutId = payout.payoutId;
        e.paidOutAt = payout.paidAt;
      }
      this.payoutHistory.unshift(payout);
      executed.push(payout);
    }
    return executed;
  }
}

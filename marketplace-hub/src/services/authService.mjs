/**
 * DID Challenge-Response Authentication, Signed Bearer Tokens, Role Registry,
 * and Payment Processor Webhook HMAC Verification.
 *
 * Uses only Node.js built-in `node:crypto` and Ed25519 helpers in `src/crypto/did.mjs`
 * (zero external npm dependencies).
 */

import crypto from 'node:crypto';
import { isValidDidKey, verifyObject } from '../crypto/did.mjs';

const VALID_ROLES = new Set(['user', 'operator', 'world_host']);

function timingSafeEqualStrings(a, b) {
  if (typeof a !== 'string' || typeof b !== 'string') return false;
  const bufA = Buffer.from(a, 'utf8');
  const bufB = Buffer.from(b, 'utf8');
  if (bufA.length !== bufB.length) return false;
  return crypto.timingSafeEqual(bufA, bufB);
}

export class AuthService {
  constructor({
    tokenSecret = crypto.randomBytes(32),
    webhookSecret = crypto.randomBytes(32).toString('hex'),
    challengeTtlSeconds = 120,
    tokenTtlSeconds = 3600,
  } = {}) {
    this.tokenSecret = Buffer.isBuffer(tokenSecret)
      ? tokenSecret
      : Buffer.from(tokenSecret);
    this.webhookSecret = String(webhookSecret);
    this.challengeTtlSeconds = challengeTtlSeconds;
    this.tokenTtlSeconds = tokenTtlSeconds;
    /** @type {Map<string, { challengeId: string, nonce: string, did: string, issuedAt: string, expiresAt: string, expiresAtMs: number }>} */
    this.challenges = new Map();
    /** @type {Map<string, string>} did -> role */
    this.rolesByDid = new Map();
  }

  assignRole(did, role = 'user') {
    if (!isValidDidKey(did)) {
      const err = new Error(`Invalid DID for role assignment: ${did}`);
      err.code = 'INVALID_DID';
      throw err;
    }
    if (!VALID_ROLES.has(role)) {
      const err = new Error(`Unsupported role: ${role}`);
      err.code = 'INVALID_ROLE';
      throw err;
    }
    this.rolesByDid.set(did, role);
    return role;
  }

  getRole(did) {
    return this.rolesByDid.get(did) || 'user';
  }

  pruneExpiredChallenges(nowMs = Date.now()) {
    for (const [id, ch] of this.challenges.entries()) {
      if (nowMs > ch.expiresAtMs) {
        this.challenges.delete(id);
      }
    }
  }

  /**
   * Issues a short-lived single-use challenge nonce bound to a valid `did:key`.
   */
  issueChallenge(did, { ttlSeconds = this.challengeTtlSeconds, nowMs = Date.now() } = {}) {
    if (!isValidDidKey(did)) {
      const err = new Error('A valid Ed25519 did:key is required to request an auth challenge');
      err.code = 'INVALID_DID';
      throw err;
    }
    this.pruneExpiredChallenges(nowMs);

    const challengeId = `chl_${crypto.randomBytes(12).toString('hex')}`;
    const nonce = crypto.randomBytes(24).toString('base64url');
    const expiresAtMs = nowMs + ttlSeconds * 1000;
    const record = {
      challengeId,
      nonce,
      did,
      issuedAt: new Date(nowMs).toISOString(),
      expiresAt: new Date(expiresAtMs).toISOString(),
      expiresAtMs,
    };
    this.challenges.set(challengeId, record);

    return {
      challengeId: record.challengeId,
      nonce: record.nonce,
      did: record.did,
      issuedAt: record.issuedAt,
      expiresAt: record.expiresAt,
    };
  }

  /**
   * Verifies a client-signed Ed25519 challenge object using `verifyObject`
   * and returns a short-lived signed bearer token bound to `{ did, role, exp }`.
   */
  verifyChallengeAndIssueToken(
    signedChallenge,
    { ttlSeconds = this.tokenTtlSeconds, nowMs = Date.now() } = {},
  ) {
    if (!signedChallenge || typeof signedChallenge !== 'object') {
      const err = new Error('Signed challenge object is required');
      err.code = 'INVALID_CHALLENGE';
      throw err;
    }

    const challengeId = signedChallenge.challengeId;
    if (typeof challengeId !== 'string' || !this.challenges.has(challengeId)) {
      const err = new Error('Unknown, expired, or already used auth challenge');
      err.code = 'INVALID_CHALLENGE';
      throw err;
    }

    // Consume challenge immediately to enforce single-use replay protection
    const challenge = this.challenges.get(challengeId);
    this.challenges.delete(challengeId);

    if (nowMs > challenge.expiresAtMs) {
      const err = new Error('Auth challenge has expired');
      err.code = 'INVALID_CHALLENGE';
      throw err;
    }

    if (signedChallenge.did !== challenge.did || signedChallenge.nonce !== challenge.nonce) {
      const err = new Error('Signed challenge DID or nonce does not match issued challenge');
      err.code = 'INVALID_CHALLENGE';
      throw err;
    }

    const sigCheck = verifyObject(signedChallenge, challenge.did);
    if (!sigCheck.valid) {
      const err = new Error(`DID challenge signature verification failed: ${sigCheck.reason}`);
      err.code = 'INVALID_CHALLENGE';
      throw err;
    }

    const role = this.getRole(challenge.did);
    const iat = Math.floor(nowMs / 1000);
    const exp = iat + ttlSeconds;
    const payload = {
      did: challenge.did,
      role,
      iat,
      exp,
      jti: `tok_${crypto.randomBytes(8).toString('hex')}`,
    };

    const token = this.signTokenPayload(payload);
    return {
      token,
      tokenType: 'Bearer',
      did: payload.did,
      role: payload.role,
      expiresAt: new Date(exp * 1000).toISOString(),
    };
  }

  signTokenPayload(payload) {
    const encodedPayload = Buffer.from(JSON.stringify(payload), 'utf8').toString('base64url');
    const sig = crypto
      .createHmac('sha256', this.tokenSecret)
      .update(encodedPayload)
      .digest('base64url');
    return `${encodedPayload}.${sig}`;
  }

  /**
   * Verifies a signed bearer token and returns `{ valid, auth?, reason? }`.
   */
  verifyBearerToken(token, { nowMs = Date.now() } = {}) {
    if (typeof token !== 'string' || !token.includes('.')) {
      return { valid: false, reason: 'Malformed bearer token' };
    }
    const parts = token.split('.');
    if (parts.length !== 2) {
      return { valid: false, reason: 'Malformed bearer token' };
    }
    const [encodedPayload, providedSig] = parts;
    const expectedSig = crypto
      .createHmac('sha256', this.tokenSecret)
      .update(encodedPayload)
      .digest('base64url');

    if (!timingSafeEqualStrings(providedSig, expectedSig)) {
      return { valid: false, reason: 'Invalid bearer token signature' };
    }

    let payload;
    try {
      payload = JSON.parse(Buffer.from(encodedPayload, 'base64url').toString('utf8'));
    } catch {
      return { valid: false, reason: 'Corrupted bearer token payload' };
    }

    if (
      !payload ||
      typeof payload.did !== 'string' ||
      !isValidDidKey(payload.did) ||
      typeof payload.role !== 'string' ||
      !VALID_ROLES.has(payload.role) ||
      typeof payload.exp !== 'number'
    ) {
      return { valid: false, reason: 'Bearer token missing required claims' };
    }

    if (Math.floor(nowMs / 1000) >= payload.exp) {
      return { valid: false, reason: 'Bearer token has expired' };
    }

    return {
      valid: true,
      auth: {
        did: payload.did,
        role: payload.role,
        exp: payload.exp,
      },
    };
  }

  /**
   * Computes an HMAC-SHA256 webhook signature header (`sha256=<hex>`) over raw payload bytes.
   */
  signWebhookPayload(rawBody) {
    const buf = Buffer.isBuffer(rawBody) ? rawBody : Buffer.from(String(rawBody || ''), 'utf8');
    const hex = crypto
      .createHmac('sha256', this.webhookSecret)
      .update(buf)
      .digest('hex');
    return `sha256=${hex}`;
  }

  /**
   * Verifies `X-Payment-Webhook-Signature` using constant-time comparison.
   */
  verifyWebhookSignature(rawBody, signatureHeader) {
    if (typeof signatureHeader !== 'string' || !signatureHeader.trim()) {
      return false;
    }
    const normalized = signatureHeader.trim().startsWith('sha256=')
      ? signatureHeader.trim()
      : `sha256=${signatureHeader.trim()}`;
    const expected = this.signWebhookPayload(rawBody);
    return timingSafeEqualStrings(normalized, expected);
  }
}

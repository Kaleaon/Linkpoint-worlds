/**
 * Federated Third-Party World & Remote WASM Script Host Verifier (Requirement 7, Guardrail 3).
 *
 * Operates using ONLY the open signed schemas, the hub's public DID, and the
 * signed Cryptographic Revocation List (CRL) — zero hub lock-in required.
 *
 * Enforces:
 *  1. Offline Ed25519 verification of the DID License Receipt.
 *  2. Offline Ed25519 verification of the Signed CRL (rejects forged CRLs).
 *  3. Blocks decryption key issuance when the license is revoked.
 *  4. Blocks remote WASM script execution when the license is revoked.
 */

import { verifyLicenseReceipt, verifyRevocationList } from '../schemas/openSchemas.mjs';

export const DEFAULT_MAX_CRL_CACHE_SIZE = 16;

// Module-private Symbol preventing external callers from forging a pre-verified decision
const VERIFIED_DECISION = Symbol('FederatedWorldVerifier.verifiedDecision');

export class FederatedWorldVerifier {
  /**
   * @param {{ worldName: string, trustedHubDid: string, keyProvider?: (assetHash: string) => { keyBase64Url: string, aad: string } | null, maxCrlCacheSize?: number }} opts
   */
  constructor({
    worldName = 'Independent Manifold World',
    trustedHubDid,
    keyProvider = null,
    maxCrlCacheSize = DEFAULT_MAX_CRL_CACHE_SIZE,
  }) {
    this.worldName = worldName;
    this.trustedHubDid = trustedHubDid;
    this.keyProvider = keyProvider;
    this.maxCrlCacheSize =
      Number.isInteger(maxCrlCacheSize) && maxCrlCacheSize > 0
        ? maxCrlCacheSize
        : DEFAULT_MAX_CRL_CACHE_SIZE;
    /**
     * Bounded LRU cache keyed by exact `signedCrl` object identity.
     * Each entry stores structural invariants plus an O(1) `licenseId -> entry` Map.
     * @type {Map<object, { version: number, updatedAt: string, issuerHubDid: string, schema: string, entriesRef: Array<object>, entriesLength: number, signatureRef: object, signatureAlg: string, signatureSignerDid: string, signatureValue: string, revokedByLicenseId: Map<string, object> }>}
     */
    this._verifiedCrlCache = new Map();
  }

  /**
   * Returns a cached verified CRL snapshot if `signedCrl` is the exact verified
   * object identity with intact top-level/entries/signature invariants; otherwise
   * runs full offline Ed25519 verification and indexes entries in an O(1) Map.
   */
  _getVerifiedCrlSnapshot(signedCrl) {
    if (signedCrl && typeof signedCrl === 'object') {
      const cached = this._verifiedCrlCache.get(signedCrl);
      if (
        cached &&
        cached.version === signedCrl.version &&
        cached.updatedAt === signedCrl.updatedAt &&
        cached.issuerHubDid === signedCrl.issuerHubDid &&
        cached.schema === signedCrl.schema &&
        cached.entriesRef === signedCrl.entries &&
        Array.isArray(signedCrl.entries) &&
        cached.entriesLength === signedCrl.entries.length &&
        cached.signatureRef === signedCrl.signature &&
        signedCrl.signature &&
        cached.signatureAlg === signedCrl.signature.alg &&
        cached.signatureSignerDid === signedCrl.signature.signerDid &&
        cached.signatureValue === signedCrl.signature.value
      ) {
        // Refresh LRU recency
        this._verifiedCrlCache.delete(signedCrl);
        this._verifiedCrlCache.set(signedCrl, cached);
        return { valid: true, snapshot: cached };
      }
      if (cached) {
        // Object was mutated in-place after verification; drop stale cache entry
        this._verifiedCrlCache.delete(signedCrl);
      }
    }

    const crlCheck = verifyRevocationList(signedCrl, this.trustedHubDid);
    if (!crlCheck.valid) {
      return { valid: false, reason: crlCheck.reason };
    }

    const revokedByLicenseId = new Map();
    for (const entry of signedCrl.entries) {
      if (entry && typeof entry.licenseId === 'string' && !revokedByLicenseId.has(entry.licenseId)) {
        revokedByLicenseId.set(entry.licenseId, entry);
      }
    }

    const snapshot = {
      version: signedCrl.version,
      updatedAt: signedCrl.updatedAt,
      issuerHubDid: signedCrl.issuerHubDid,
      schema: signedCrl.schema,
      entriesRef: signedCrl.entries,
      entriesLength: signedCrl.entries.length,
      signatureRef: signedCrl.signature,
      signatureAlg: signedCrl.signature.alg,
      signatureSignerDid: signedCrl.signature.signerDid,
      signatureValue: signedCrl.signature.value,
      revokedByLicenseId,
    };

    if (this._verifiedCrlCache.size >= this.maxCrlCacheSize) {
      const oldestKey = this._verifiedCrlCache.keys().next().value;
      if (oldestKey !== undefined) {
        this._verifiedCrlCache.delete(oldestKey);
      }
    }
    this._verifiedCrlCache.set(signedCrl, snapshot);

    return { valid: true, snapshot };
  }

  _tagDecision(decision, meta) {
    Object.defineProperty(decision, VERIFIED_DECISION, {
      value: meta,
      enumerable: false,
      configurable: false,
      writable: false,
    });
    return decision;
  }

  _canReuseDecision(verifiedDecision, { licenseReceipt, signedCrl, presenterDid, expectedAssetHash, allowMatchingReceiptHash = false }) {
    const meta = verifiedDecision?.[VERIFIED_DECISION];
    if (!meta || meta.verifier !== this) {
      return false;
    }
    if (
      meta.licenseReceipt !== licenseReceipt ||
      meta.signedCrl !== signedCrl ||
      meta.presenterDid !== (presenterDid ?? null)
    ) {
      return false;
    }
    const normalizedHash = expectedAssetHash ?? null;
    if (meta.expectedAssetHash === normalizedHash) {
      return true;
    }
    if (
      allowMatchingReceiptHash &&
      normalizedHash === null &&
      licenseReceipt &&
      meta.expectedAssetHash === licenseReceipt.assetHash
    ) {
      return true;
    }
    return false;
  }

  /**
   * Core offline authorization check shared by both decryption key servers
   * and remote WASM execution hosts.
   */
  verifyLicenseAgainstCrl({ licenseReceipt, signedCrl, presenterDid = null, expectedAssetHash = null }) {
    const decisionMeta = {
      verifier: this,
      licenseReceipt,
      signedCrl,
      presenterDid: presenterDid ?? null,
      expectedAssetHash: expectedAssetHash ?? null,
    };

    // 1. Verify the signed CRL itself (or reuse verified cached snapshot for intact object identity)
    const crlResult = this._getVerifiedCrlSnapshot(signedCrl);
    if (!crlResult.valid) {
      return this._tagDecision(
        {
          authorized: false,
          code: 'INVALID_REVOCATION_LIST',
          reason: `Untrusted or invalid CRL: ${crlResult.reason}`,
        },
        decisionMeta,
      );
    }

    // 2. Verify the DID License Receipt signature & schema
    const licCheck = verifyLicenseReceipt(licenseReceipt, this.trustedHubDid);
    if (!licCheck.valid) {
      return this._tagDecision(
        {
          authorized: false,
          code: 'INVALID_LICENSE_RECEIPT',
          reason: `License receipt verification failed: ${licCheck.reason}`,
        },
        decisionMeta,
      );
    }

    // 3. Check presenter DID ownership if provided
    if (presenterDid && licenseReceipt.buyerDid !== presenterDid) {
      return this._tagDecision(
        {
          authorized: false,
          code: 'DID_OWNERSHIP_MISMATCH',
          reason: `License is bound to ${licenseReceipt.buyerDid}, not presenter ${presenterDid}`,
        },
        decisionMeta,
      );
    }

    // 4. Check asset BLAKE3 hash binding if provided
    if (expectedAssetHash && licenseReceipt.assetHash !== expectedAssetHash) {
      return this._tagDecision(
        {
          authorized: false,
          code: 'ASSET_HASH_MISMATCH',
          reason: 'License receipt does not match requested asset BLAKE3 hash',
        },
        decisionMeta,
      );
    }

    // 5. O(1) lookup of whether the license ID appears in the signed CRL
    const revEntry = crlResult.snapshot.revokedByLicenseId.get(licenseReceipt.licenseId);
    if (revEntry) {
      return this._tagDecision(
        {
          authorized: false,
          code: 'LICENSE_REVOKED',
          reason: `License ${licenseReceipt.licenseId} was revoked (${revEntry.reason}) at ${revEntry.revokedAt}`,
          revocationEntry: revEntry,
          crlVersion: crlResult.snapshot.version,
        },
        decisionMeta,
      );
    }

    return this._tagDecision(
      {
        authorized: true,
        code: 'AUTHORIZED',
        reason: `Verified offline against hub ${this.trustedHubDid} (CRL v${crlResult.snapshot.version})`,
        crlVersion: crlResult.snapshot.version,
      },
      decisionMeta,
    );
  }

  /**
   * Gates decryption key issuance for RAM-only rendering in a verified world.
   */
  requestDecryptionKey({ licenseReceipt, signedCrl, presenterDid, assetHash, verifiedDecision = null }) {
    if (typeof presenterDid !== 'string' || !presenterDid.trim()) {
      return {
        allowed: false,
        worldName: this.worldName,
        authorized: false,
        code: 'PRESENTER_DID_REQUIRED',
        reason: 'An authenticated presenterDid is required to request a decryption key',
        decryptionKey: null,
      };
    }
    const expectedAssetHash = assetHash || licenseReceipt?.assetHash || null;
    const check = this._canReuseDecision(verifiedDecision, {
      licenseReceipt,
      signedCrl,
      presenterDid,
      expectedAssetHash,
    })
      ? verifiedDecision
      : this.verifyLicenseAgainstCrl({
          licenseReceipt,
          signedCrl,
          presenterDid,
          expectedAssetHash,
        });
    if (!check.authorized) {
      return {
        allowed: false,
        worldName: this.worldName,
        ...check,
        decryptionKey: null,
      };
    }

    const keyInfo = this.keyProvider
      ? this.keyProvider(licenseReceipt.assetHash)
      : { keyBase64Url: 'verified-session-key', aad: 'linkpoint-worlds-asset-v1' };

    if (!keyInfo) {
      return {
        allowed: false,
        worldName: this.worldName,
        code: 'KEY_UNAVAILABLE',
        reason: 'Encrypted asset key not found',
        decryptionKey: null,
      };
    }

    return {
      allowed: true,
      worldName: this.worldName,
      code: 'DECRYPTION_KEY_ISSUED',
      reason: check.reason,
      crlVersion: check.crlVersion,
      storagePolicy: 'volatile-ram-only',
      decryptionKey: keyInfo,
    };
  }

  /**
   * Gates split-execution paid remote WASM scripts against the signed CRL.
   */
  executeRemoteWasmScript({
    licenseReceipt,
    signedCrl,
    presenterDid,
    scriptId,
    action = 'tick',
    verifiedDecision = null,
  }) {
    const check = this._canReuseDecision(verifiedDecision, {
      licenseReceipt,
      signedCrl,
      presenterDid,
      expectedAssetHash: null,
      allowMatchingReceiptHash: true,
    })
      ? verifiedDecision
      : this.verifyLicenseAgainstCrl({
          licenseReceipt,
          signedCrl,
          presenterDid,
        });
    if (!check.authorized) {
      return {
        executed: false,
        worldName: this.worldName,
        scriptId,
        action,
        ...check,
        output: null,
      };
    }

    if (licenseReceipt.wasmScriptId && scriptId && licenseReceipt.wasmScriptId !== scriptId) {
      return {
        executed: false,
        worldName: this.worldName,
        scriptId,
        action,
        code: 'SCRIPT_MISMATCH',
        reason: `License authorizes script ${licenseReceipt.wasmScriptId}, not ${scriptId}`,
        output: null,
      };
    }

    return {
      executed: true,
      worldName: this.worldName,
      scriptId: scriptId || licenseReceipt.wasmScriptId || 'wasm_default_runtime',
      action,
      code: 'WASM_EXECUTED',
      reason: check.reason,
      crlVersion: check.crlVersion,
      output: {
        status: 'ok',
        effect: `Executed remote WASM '${scriptId || licenseReceipt.wasmScriptId}' action='${action}' for ${licenseReceipt.buyerDid.slice(-10)}`,
        timestamp: new Date().toISOString(),
      },
    };
  }
}

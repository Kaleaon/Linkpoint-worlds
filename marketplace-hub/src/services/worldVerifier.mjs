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

export class FederatedWorldVerifier {
  /**
   * @param {{ worldName: string, trustedHubDid: string, keyProvider?: (assetHash: string) => { keyBase64Url: string, aad: string } | null }} opts
   */
  constructor({ worldName = 'Independent Manifold World', trustedHubDid, keyProvider = null }) {
    this.worldName = worldName;
    this.trustedHubDid = trustedHubDid;
    this.keyProvider = keyProvider;
  }

  /**
   * Core offline authorization check shared by both decryption key servers
   * and remote WASM execution hosts.
   */
  verifyLicenseAgainstCrl({ licenseReceipt, signedCrl, presenterDid = null, expectedAssetHash = null }) {
    // 1. Verify the signed CRL itself so a malicious peer cannot supply a forged empty CRL
    const crlCheck = verifyRevocationList(signedCrl, this.trustedHubDid);
    if (!crlCheck.valid) {
      return {
        authorized: false,
        code: 'INVALID_REVOCATION_LIST',
        reason: `Untrusted or invalid CRL: ${crlCheck.reason}`,
      };
    }

    // 2. Verify the DID License Receipt signature & schema
    const licCheck = verifyLicenseReceipt(licenseReceipt, this.trustedHubDid);
    if (!licCheck.valid) {
      return {
        authorized: false,
        code: 'INVALID_LICENSE_RECEIPT',
        reason: `License receipt verification failed: ${licCheck.reason}`,
      };
    }

    // 3. Check presenter DID ownership if provided
    if (presenterDid && licenseReceipt.buyerDid !== presenterDid) {
      return {
        authorized: false,
        code: 'DID_OWNERSHIP_MISMATCH',
        reason: `License is bound to ${licenseReceipt.buyerDid}, not presenter ${presenterDid}`,
      };
    }

    // 4. Check asset BLAKE3 hash binding if provided
    if (expectedAssetHash && licenseReceipt.assetHash !== expectedAssetHash) {
      return {
        authorized: false,
        code: 'ASSET_HASH_MISMATCH',
        reason: 'License receipt does not match requested asset BLAKE3 hash',
      };
    }

    // 5. Check whether the license ID appears in the signed CRL
    const revEntry = signedCrl.entries.find((e) => e.licenseId === licenseReceipt.licenseId);
    if (revEntry) {
      return {
        authorized: false,
        code: 'LICENSE_REVOKED',
        reason: `License ${licenseReceipt.licenseId} was revoked (${revEntry.reason}) at ${revEntry.revokedAt}`,
        revocationEntry: revEntry,
        crlVersion: signedCrl.version,
      };
    }

    return {
      authorized: true,
      code: 'AUTHORIZED',
      reason: `Verified offline against hub ${this.trustedHubDid} (CRL v${signedCrl.version})`,
      crlVersion: signedCrl.version,
    };
  }

  /**
   * Gates decryption key issuance for RAM-only rendering in a verified world.
   */
  requestDecryptionKey({ licenseReceipt, signedCrl, presenterDid, assetHash }) {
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
    const check = this.verifyLicenseAgainstCrl({
      licenseReceipt,
      signedCrl,
      presenterDid,
      expectedAssetHash: assetHash || licenseReceipt?.assetHash,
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
  executeRemoteWasmScript({ licenseReceipt, signedCrl, presenterDid, scriptId, action = 'tick' }) {
    const check = this.verifyLicenseAgainstCrl({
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

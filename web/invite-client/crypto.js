/**
 * Client-side cryptographic identity, deep-link invite codec, and canonical D19
 * backup/recovery utilities for Linkpoint Worlds (`web/invite-client`).
 *
 * Backed by the compiled `worlds-identity` Rust/WASM module:
 * - 256-bit entropy -> canonical 24-word official BIP-39 English phrase ->
 *   PBKDF2-HMAC-SHA512 -> HKDF-SHA256 ("linkpoint-worlds/root-did/ed25519/v1") ->
 *   real RFC 8032 Ed25519 -> W3C `did:key:z6Mk...`.
 * - Client-side encrypted `lpvault/v1` vaults (Argon2id in a Web Worker, or
 *   Passkey PRF + HKDF-SHA256, with XChaCha20-Poly1305 AEAD).
 * - Read-only legacy migration importer for deprecated `.lpkey.json`
 *   (`linkpoint-recovery-kit-v1`) files.
 * - Invite URLs keep encoded tickets strictly in the `#t=...` URL fragment.
 */
(function (global) {
  const LEGACY_DID_HKDF_SALT = new TextEncoder().encode("linkpoint-worlds:did:v1");
  const LEGACY_DID_HKDF_INFO = new TextEncoder().encode("ed25519-root-key");
  const LEGACY_RECOVERY_KIT_FORMAT = "linkpoint-recovery-kit-v1";
  const LEGACY_MIGRATION_WARNING =
    "This .lpkey.json recovery file uses a deprecated format (linkpoint-recovery-kit-v1). Your identity was imported in read-only migration mode. Please export a new lpvault/v1 backup immediately.";

  // Production D19 Argon2id defaults (RFC 9106): 64 MiB, 3 iterations, 4 lanes.
  const ARGON2ID_PRODUCTION = {
    memoryKib: 65536,
    iterations: 3,
    parallelism: 4,
  };

  let wasmModule = null;
  let wasmInitPromise = null;
  let workerInstance = null;
  let workerNextId = 1;
  const workerPending = new Map();

  function toBase64Url(bytes) {
    let bin = "";
    for (let i = 0; i < bytes.length; i++) {
      bin += String.fromCharCode(bytes[i]);
    }
    return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }

  function fromBase64Url(str) {
    const clean = (str || "").trim();
    const padded = clean.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((clean.length + 3) % 4);
    const bin = atob(padded);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  }

  function hexToBytes(hex) {
    const out = new Uint8Array(hex.length / 2);
    for (let i = 0; i < out.length; i++) {
      out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
    }
    return out;
  }

  async function ensureWasmReady() {
    if (wasmModule) return wasmModule;
    if (!wasmInitPromise) {
      wasmInitPromise = (async () => {
        const mod = await import("./wasm/worlds_identity_wasm.js");
        await mod.default();
        wasmModule = mod;
        return mod;
      })();
    }
    return wasmInitPromise;
  }

  function getCryptoWorker() {
    if (typeof Worker === "undefined") {
      return null;
    }
    if (!workerInstance) {
      workerInstance = new Worker(new URL("./crypto-worker.js", window.location.href), {
        type: "module",
      });
      workerInstance.onmessage = (event) => {
        const { id, ok, result, error } = event.data || {};
        const pending = workerPending.get(id);
        if (!pending) return;
        workerPending.delete(id);
        if (ok) pending.resolve(result);
        else pending.reject(new Error(error || "Vault worker operation failed."));
      };
      workerInstance.onerror = (err) => {
        const message = err && err.message ? err.message : "Vault worker error.";
        for (const [, pending] of workerPending) {
          pending.reject(new Error(message));
        }
        workerPending.clear();
      };
    }
    return workerInstance;
  }

  function callWorker(op, payload) {
    const worker = getCryptoWorker();
    if (!worker) {
      return null;
    }
    return new Promise((resolve, reject) => {
      const id = workerNextId++;
      workerPending.set(id, { resolve, reject });
      worker.postMessage({ id, op, payload });
    });
  }

  function generateEntropy() {
    return crypto.getRandomValues(new Uint8Array(32));
  }

  async function deriveIdentityFromEntropy(entropyBytes) {
    const wasm = await ensureWasmReady();
    const entropy = new Uint8Array(entropyBytes);
    const phrase = wasm.phrase_from_entropy(entropy);
    const rootSeedBytes = new Uint8Array(wasm.derive_root_seed_from_phrase(phrase, ""));
    const publicKeyBytes = new Uint8Array(wasm.root_seed_to_public_key(rootSeedBytes));
    const did = wasm.root_seed_to_did(rootSeedBytes);
    return {
      entropyBytes: entropy,
      rootSeedBytes,
      did,
      publicKeyBytes,
    };
  }

  async function deriveIdentityFromRootSeed(rootSeedBytes) {
    const wasm = await ensureWasmReady();
    const rootSeed = new Uint8Array(rootSeedBytes);
    const publicKeyBytes = new Uint8Array(wasm.root_seed_to_public_key(rootSeed));
    const did = wasm.root_seed_to_did(rootSeed);
    return {
      entropyBytes: null,
      rootSeedBytes: rootSeed,
      did,
      publicKeyBytes,
    };
  }

  async function verifyIdentityOwnership(identity) {
    if (!identity || !identity.rootSeedBytes || !identity.did) {
      return false;
    }
    const wasm = await ensureWasmReady();
    const challenge = crypto.getRandomValues(new Uint8Array(32));
    const signature = wasm.ed25519_sign_message(identity.rootSeedBytes, challenge);
    return Boolean(wasm.ed25519_verify_did_signature(identity.did, challenge, signature));
  }

  async function exportRecoveryPhrase(identity) {
    if (!identity || !identity.entropyBytes || identity.entropyBytes.length !== 32) {
      throw new Error(
        "This identity was restored from an encrypted vault and does not have raw recovery words cached on this device. Export a new lpvault/v1 backup instead."
      );
    }
    const wasm = await ensureWasmReady();
    return wasm.phrase_from_entropy(identity.entropyBytes);
  }

  async function restoreIdentityFromRecoveryPhrase(phrase) {
    const wasm = await ensureWasmReady();
    const entropyBytes = new Uint8Array(wasm.validate_recovery_phrase(phrase));
    const identity = await deriveIdentityFromEntropy(entropyBytes);
    const ok = await verifyIdentityOwnership(identity);
    if (!ok) {
      throw new Error("Could not verify Ed25519 ownership of the recovered identity.");
    }
    return identity;
  }

  async function sealVaultWithPassphrase(identity, passphrase, options = {}) {
    if (!passphrase || !passphrase.trim()) {
      throw new Error("Please enter a passphrase to protect your recovery vault.");
    }
    const salt = options.salt || crypto.getRandomValues(new Uint8Array(16));
    const nonce = options.nonce || crypto.getRandomValues(new Uint8Array(24));
    const avatarHash = options.avatarHash || new Uint8Array(32);
    const displayName = options.displayName || "Explorer";
    const memoryKib = options.memoryKib || ARGON2ID_PRODUCTION.memoryKib;
    const iterations = options.iterations || ARGON2ID_PRODUCTION.iterations;
    const parallelism = options.parallelism || ARGON2ID_PRODUCTION.parallelism;
    const updatedAt = options.updatedAt || Math.floor(Date.now() / 1000);

    const workerPromise = callWorker("seal_vault_passphrase", {
      rootSeed: identity.rootSeedBytes,
      displayName,
      avatarHash,
      passphrase,
      salt,
      nonce,
      memoryKib,
      iterations,
      parallelism,
      updatedAt,
    });
    if (workerPromise) {
      return new Uint8Array(await workerPromise);
    }
    const wasm = await ensureWasmReady();
    return new Uint8Array(
      wasm.seal_vault_passphrase(
        identity.rootSeedBytes,
        displayName,
        avatarHash,
        passphrase,
        salt,
        nonce,
        memoryKib,
        iterations,
        parallelism,
        BigInt(updatedAt)
      )
    );
  }

  async function unlockVaultWithPassphrase(vaultBytes, passphrase) {
    if (!passphrase || !passphrase.trim()) {
      throw new Error("Please enter the passphrase for this recovery vault.");
    }
    const bytes = new Uint8Array(vaultBytes);
    const workerPromise = callWorker("unlock_vault_passphrase", {
      vaultBytes: bytes,
      passphrase,
    });
    const jsonStr = workerPromise
      ? await workerPromise
      : (await ensureWasmReady()).unlock_vault_passphrase(bytes, passphrase);

    const payload = JSON.parse(jsonStr);
    const rootSeedBytes = hexToBytes(payload.root_seed_hex);
    const identity = await deriveIdentityFromRootSeed(rootSeedBytes);
    if (identity.did !== payload.did) {
      throw new Error("The recovered identity did not match this recovery vault.");
    }
    const ok = await verifyIdentityOwnership(identity);
    if (!ok) {
      throw new Error("Could not verify Ed25519 ownership of this identity.");
    }
    return { identity, payload };
  }

  async function encryptWithPasskeyPrf(identity, prfSecretBytes, credentialId, options = {}) {
    const wasm = await ensureWasmReady();
    const salt = options.salt || crypto.getRandomValues(new Uint8Array(32));
    const nonce = options.nonce || crypto.getRandomValues(new Uint8Array(24));
    const avatarHash = options.avatarHash || new Uint8Array(32);
    const displayName = options.displayName || "Explorer";
    const rpId = options.rpId || window.location.hostname || "worlds.linkpoint.app";
    const updatedAt = options.updatedAt || Math.floor(Date.now() / 1000);
    const credBytes = new TextEncoder().encode(String(credentialId || "os-passkey"));

    const vaultBytes = new Uint8Array(
      wasm.seal_vault_passkey_prf(
        identity.rootSeedBytes,
        displayName,
        avatarHash,
        credBytes,
        rpId,
        new Uint8Array(prfSecretBytes),
        salt,
        nonce,
        BigInt(updatedAt)
      )
    );
    return {
      format: "lpvault/v1",
      version: 1,
      did: identity.did,
      credential_id: credentialId,
      vault_b64: toBase64Url(vaultBytes),
      created_at: updatedAt,
    };
  }

  async function decryptWithPasskeyPrf(envelope, prfSecretBytes) {
    if (!envelope || envelope.format !== "lpvault/v1" || !envelope.vault_b64) {
      throw new Error("This passkey backup format is not supported.");
    }
    const wasm = await ensureWasmReady();
    const vaultBytes = fromBase64Url(envelope.vault_b64);
    const jsonStr = wasm.unlock_vault_passkey_prf(vaultBytes, new Uint8Array(prfSecretBytes));
    const payload = JSON.parse(jsonStr);
    const identity = await deriveIdentityFromRootSeed(hexToBytes(payload.root_seed_hex));
    if (identity.did !== envelope.did || identity.did !== payload.did) {
      throw new Error("The recovered identity did not match this passkey backup.");
    }
    const ok = await verifyIdentityOwnership(identity);
    if (!ok) {
      throw new Error("Could not verify Ed25519 ownership of the recovered identity.");
    }
    return identity;
  }

  /**
   * Read-only legacy migration importer for deprecated `.lpkey.json`
   * (`linkpoint-recovery-kit-v1`) files. Never writes new `.lpkey.json` files.
   */
  async function importLegacyRecoveryKitFile(kit, passphrase) {
    if (!kit || kit.format !== LEGACY_RECOVERY_KIT_FORMAT) {
      throw new Error("This file doesn't look like a legacy Linkpoint Worlds recovery kit.");
    }
    if (!passphrase || !passphrase.trim()) {
      throw new Error("Please enter the passphrase for this legacy recovery file.");
    }
    try {
      const salt = fromBase64Url(kit.salt_b64);
      const nonce = fromBase64Url(kit.nonce_b64);
      const ciphertext = fromBase64Url(kit.ciphertext_b64);
      const baseKey = await crypto.subtle.importKey(
        "raw",
        new TextEncoder().encode(passphrase),
        "PBKDF2",
        false,
        ["deriveKey"]
      );
      const aesKey = await crypto.subtle.deriveKey(
        { name: "PBKDF2", hash: "SHA-256", salt, iterations: kit.iterations || 100000 },
        baseKey,
        { name: "AES-GCM", length: 256 },
        false,
        ["decrypt"]
      );
      const aad = new TextEncoder().encode(kit.did);
      const pt = await crypto.subtle.decrypt(
        { name: "AES-GCM", iv: nonce, additionalData: aad },
        aesKey,
        ciphertext
      );
      const legacySeed16 = new Uint8Array(pt);
      const hkdfKey = await crypto.subtle.importKey("raw", legacySeed16, "HKDF", false, [
        "deriveBits",
      ]);
      const rootSeedBits = await crypto.subtle.deriveBits(
        {
          name: "HKDF",
          hash: "SHA-256",
          salt: LEGACY_DID_HKDF_SALT,
          info: LEGACY_DID_HKDF_INFO,
        },
        hkdfKey,
        256
      );
      const identity = await deriveIdentityFromRootSeed(new Uint8Array(rootSeedBits));
      if (identity.did !== kit.did) {
        throw new Error("The recovered identity did not match this legacy recovery file.");
      }
      const ok = await verifyIdentityOwnership(identity);
      if (!ok) {
        throw new Error("Could not verify Ed25519 ownership of this legacy identity.");
      }
      return {
        identity,
        deprecatedFormat: LEGACY_RECOVERY_KIT_FORMAT,
        migrationWarning: LEGACY_MIGRATION_WARNING,
        requiresVaultUpgrade: true,
      };
    } catch (err) {
      if (err && err.message && err.message.includes("did not match")) {
        throw err;
      }
      throw new Error(
        "That passphrase didn't unlock this legacy recovery file. Check your passphrase and try again."
      );
    }
  }

  // Invite codec (compatible with worlds-core InvitePayload)
  function encodeInvite(payload) {
    const json = new TextEncoder().encode(JSON.stringify(payload));
    return toBase64Url(json);
  }

  function buildInviteLinks(payload, redirectBase) {
    const code = encodeInvite(payload);
    const cleanBase = (redirectBase || "https://linkpoint.world/join").split("#")[0].split("?")[0];
    return {
      code,
      deepLink: `linkpoint://join#${code}`,
      httpsFragmentUrl: `${cleanBase}#${code}`,
    };
  }

  function parseInviteInput(input, nowUnix = Math.floor(Date.now() / 1000)) {
    const trimmed = (input || "").trim();
    if (!trimmed) {
      return {
        ok: false,
        errorCode: "invalid_link",
        message:
          "This invite link doesn't look right. Ask your friend for a fresh invite link or paste the invite code below.",
        action: "paste",
      };
    }

    let token = trimmed;
    if (trimmed.startsWith("linkpoint://")) {
      const hashIdx = trimmed.indexOf("#");
      const qIdx = trimmed.indexOf("?");
      if (hashIdx !== -1) {
        const frag = trimmed.slice(hashIdx + 1);
        token = frag.replace(/^(invite|p|t)=/, "").split("&")[0];
      } else if (qIdx !== -1) {
        const params = new URLSearchParams(trimmed.slice(qIdx + 1));
        token = params.get("t") || params.get("p") || params.get("invite") || "";
      } else {
        return {
          ok: false,
          errorCode: "invalid_link",
          message:
            "This invite link doesn't look right. Ask your friend for a fresh invite link or paste the invite code below.",
          action: "paste",
        };
      }
    } else if (trimmed.startsWith("https://") || trimmed.startsWith("http://")) {
      const hashIdx = trimmed.indexOf("#");
      if (hashIdx === -1) {
        return {
          ok: false,
          errorCode: "invalid_link",
          message: "This invite link is incomplete. Ask your friend to copy a fresh invite link.",
          action: "paste",
        };
      }
      const frag = trimmed.slice(hashIdx + 1);
      token = frag.replace(/^(invite|p|t)=/, "").split("&")[0];
    }

    try {
      const jsonStr = new TextDecoder().decode(fromBase64Url(token));
      const payload = JSON.parse(jsonStr);
      if (!payload || payload.v !== 1 || !payload.ticket || !payload.world_name) {
        throw new Error("invalid");
      }
      if (payload.mode === "gossip_swarm" && !payload.topic_id) {
        return {
          ok: false,
          errorCode: "invalid_link",
          message:
            "This group world invite is incomplete. Ask the host to copy a fresh invite link.",
          action: "paste",
        };
      }
      if (payload.expires_at && nowUnix > payload.expires_at) {
        return {
          ok: false,
          errorCode: "expired_host",
          message:
            "This invite has expired because the host's session ended. Ask your friend for a new invite link.",
          action: "paste",
        };
      }
      if (payload.offline_demo) {
        return {
          ok: false,
          errorCode: "offline_peer",
          message:
            "We couldn't reach your friend's world right now. Make sure they are still online and try again.",
          action: "retry",
        };
      }
      return { ok: true, payload, code: token };
    } catch (_) {
      return {
        ok: false,
        errorCode: "invalid_link",
        message:
          "This invite link doesn't look right. Ask your friend for a fresh invite link or paste the invite code below.",
        action: "paste",
      };
    }
  }

  global.LinkpointCrypto = {
    ARGON2ID_PRODUCTION,
    LEGACY_RECOVERY_KIT_FORMAT,
    LEGACY_MIGRATION_WARNING,
    ensureWasmReady,
    toBase64Url,
    fromBase64Url,
    generateEntropy,
    deriveIdentityFromEntropy,
    deriveIdentityFromRootSeed,
    verifyIdentityOwnership,
    exportRecoveryPhrase,
    restoreIdentityFromRecoveryPhrase,
    sealVaultWithPassphrase,
    unlockVaultWithPassphrase,
    encryptWithPasskeyPrf,
    decryptWithPasskeyPrf,
    importLegacyRecoveryKitFile,
    encodeInvite,
    buildInviteLinks,
    parseInviteInput,
  };
})(window);

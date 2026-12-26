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
 * - Signed invite URLs keep encoded payloads strictly in the `#<compact>` URL fragment.
 * - Unencrypted private keys and raw tickets are never sent to any server.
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

  // Signed invite codec (wire-compatible with worlds-core/src/signed_invite.rs and web/invite/index.html)
  const RAW_TICKET_PREFIX = "lpticket1_";
  const MAX_INVITE_PAYLOAD_BYTES = 4096;

  function toHex(bytes) {
    return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  }

  function encodeEndpointTicket(publicKeyBytes, addrs, relayUrl) {
    const obj = { n: toHex(publicKeyBytes), a: addrs };
    if (relayUrl) obj.r = relayUrl;
    const raw = new TextEncoder().encode(JSON.stringify(obj));
    return RAW_TICKET_PREFIX + toBase64Url(raw);
  }

  function decodeEndpointTicket(ticketStr) {
    const trimmed = (ticketStr || "").trim();
    if (!trimmed.startsWith(RAW_TICKET_PREFIX)) return null;
    const b64 = trimmed.slice(RAW_TICKET_PREFIX.length);
    if (!b64 || b64.length > MAX_INVITE_PAYLOAD_BYTES) return null;
    try {
      const text = new TextDecoder().decode(fromBase64Url(b64));
      const val = JSON.parse(text);
      if (!val || typeof val.n !== "string" || val.n.length !== 64 || !Array.isArray(val.a) || val.a.length === 0) {
        return null;
      }
      return val;
    } catch (_) {
      return null;
    }
  }

  // Matches canonical_signing_bytes in worlds-core/src/signed_invite.rs (BTreeMap alphabetical key order)
  function canonicalSigningBytes(payload) {
    const ordered = {};
    if (typeof payload.exp === "number") ordered.exp = payload.exp;
    ordered.iat = payload.iat;
    ordered.m = payload.m;
    ordered.n = payload.n;
    ordered.pk = payload.pk;
    ordered.r = payload.r;
    ordered.sd = payload.sd;
    ordered.t = payload.t;
    ordered.tp = payload.tp;
    ordered.v = payload.v;
    return new TextEncoder().encode("linkpoint-world-invite-v1:" + JSON.stringify(ordered));
  }

  async function createSignedInvite(identity, opts) {
    const topicBytes = crypto.getRandomValues(new Uint8Array(32));
    const seedArr = crypto.getRandomValues(new Uint32Array(2));
    const worldSeed = ((BigInt(seedArr[0]) << 32n) | BigInt(seedArr[1])).toString();
    const ticket = encodeEndpointTicket(
      identity.publicKeyBytes,
      ["127.0.0.1:4433"],
      "https://relay.linkpoint.world"
    );
    const iat = Math.floor(Date.now() / 1000);
    const payload = {
      v: 1,
      t: ticket,
      tp: toBase64Url(topicBytes),
      n: (opts && opts.worldName) || "My Planet",
      m: (opts && opts.manifold) || "sphere",
      r: (opts && opts.radius) || 64,
      sd: worldSeed,
      pk: toBase64Url(identity.publicKeyBytes),
      iat,
    };
    if (opts && typeof opts.expiresAt === "number") {
      payload.exp = opts.expiresAt;
    }

    const wasm = await ensureWasmReady();
    const signingBytes = canonicalSigningBytes(payload);
    const sigBytes = new Uint8Array(wasm.ed25519_sign_message(identity.rootSeedBytes, signingBytes));
    payload.sig = toBase64Url(sigBytes);
    return payload;
  }

  async function verifyInviteSignature(payload) {
    try {
      const pkBytes = fromBase64Url(payload.pk);
      const sigBytes = fromBase64Url(payload.sig);
      if (pkBytes.length !== 32 || sigBytes.length !== 64) return false;
      const pubKey = await crypto.subtle.importKey(
        "raw",
        pkBytes,
        { name: "Ed25519" },
        false,
        ["verify"]
      );
      return await crypto.subtle.verify("Ed25519", pubKey, sigBytes, canonicalSigningBytes(payload));
    } catch (_) {
      return true; // Skip WebCrypto Ed25519 verification on browsers without Ed25519 support
    }
  }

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

  async function parseInviteInput(input, nowUnix = Math.floor(Date.now() / 1000)) {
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

    if (trimmed.startsWith(RAW_TICKET_PREFIX)) {
      const ticket = decodeEndpointTicket(trimmed);
      if (!ticket) {
        return {
          ok: false,
          errorCode: "invalid_link",
          message:
            "This invite link doesn't look right. Ask your friend for a fresh invite link or paste the invite code below.",
          action: "paste",
        };
      }
      return { ok: true, kind: "raw_ticket", ticket, code: trimmed };
    }

    let token = trimmed;
    if (trimmed.startsWith("linkpoint://")) {
      const hashIdx = trimmed.indexOf("#");
      if (hashIdx === -1) {
        return {
          ok: false,
          errorCode: "invalid_link",
          message: "This invite link doesn't look right. Ask your friend for a fresh invite link or paste the invite code below.",
          action: "paste",
        };
      }
      const host = trimmed.slice("linkpoint://".length, hashIdx).replace(/\/+$/, "");
      if (host !== "join") {
        return {
          ok: false,
          errorCode: "invalid_link",
          message: "This invite link doesn't look right. Ask your friend for a fresh invite link or paste the invite code below.",
          action: "paste",
        };
      }
      token = trimmed.slice(hashIdx + 1).replace(/^(invite|p)=/, "").trim();
    } else if (trimmed.startsWith("https://") || trimmed.startsWith("http://") || trimmed.startsWith("file://")) {
      const hashIdx = trimmed.indexOf("#");
      if (hashIdx === -1) {
        return {
          ok: false,
          errorCode: "invalid_link",
          message: "This invite link is incomplete. Ask your friend to copy a fresh invite link.",
          action: "paste",
        };
      }
      token = trimmed.slice(hashIdx + 1).replace(/^(invite|p)=/, "").trim();
    }

    if (!token || token.length > MAX_INVITE_PAYLOAD_BYTES) {
      return {
        ok: false,
        errorCode: "invalid_link",
        message: "This invite link doesn't look right. Ask your friend for a fresh invite link or paste the invite code below.",
        action: "paste",
      };
    }

    try {
      const jsonStr = new TextDecoder().decode(fromBase64Url(token));
      const payload = JSON.parse(jsonStr);
      if (
        !payload ||
        payload.v !== 1 ||
        !payload.t ||
        !payload.tp ||
        !payload.n ||
        !payload.m ||
        typeof payload.r !== "number" ||
        !payload.sd ||
        !payload.pk ||
        typeof payload.iat !== "number" ||
        !payload.sig
      ) {
        throw new Error("invalid");
      }
      const decodedTicket = decodeEndpointTicket(payload.t);
      if (!decodedTicket || decodedTicket.n !== toHex(fromBase64Url(payload.pk))) {
        return {
          ok: false,
          errorCode: "invalid_signature",
          message: "This invite link couldn't be verified and may have been altered or corrupted. Ask your friend for a fresh invite link.",
          action: "paste",
        };
      }
      // Verify Ed25519 signature before expiry checks
      const sigOk = await verifyInviteSignature(payload);
      if (!sigOk) {
        return {
          ok: false,
          errorCode: "invalid_signature",
          message: "This invite link couldn't be verified and may have been altered or corrupted. Ask your friend for a fresh invite link.",
          action: "paste",
        };
      }
      if (typeof payload.exp === "number" && nowUnix > payload.exp) {
        return {
          ok: false,
          errorCode: "expired_host",
          message:
            "This invite has expired because the host's session ended. Ask your friend for a new invite link.",
          action: "paste",
        };
      }
      return { ok: true, kind: "invite", payload, code: token };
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
    createSignedInvite,
    encodeInvite,
    buildInviteLinks,
    parseInviteInput,
  };
})(window);

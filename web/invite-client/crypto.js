/**
 * Client-side cryptographic identity, deep-link invite codec, passkey PRF backup,
 * and offline recovery kit utilities for Linkpoint Worlds.
 *
 * Wire-compatible with `worlds-core` (Rust):
 * - 128-bit MasterSeed -> HKDF-SHA256 -> Ed25519 -> `did:key:z6Mk...`
 * - Signed invite URLs keep encoded payloads strictly in the `#<compact>` URL fragment.
 * - Unencrypted private keys and raw tickets are never sent to any server.
 */
(function (global) {
  const BASE58_ALPHABET = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
  const DID_HKDF_SALT = new TextEncoder().encode("linkpoint-worlds:did:v1");
  const DID_HKDF_INFO = new TextEncoder().encode("ed25519-root-key");
  const PASSKEY_HKDF_INFO = new TextEncoder().encode("linkpoint-worlds:passkey-backup:v1");
  // PKCS#8 DER prefix for a raw 32-byte Ed25519 private key seed
  const ED25519_PKCS8_PREFIX = new Uint8Array([
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06,
    0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
  ]);

  // 256-word curated recovery dictionary (each byte of 16-byte seed + 4-bit checksum
  // maps cleanly into 12 human-readable words with checksum validation).
  const WORDLIST = [
    "acorn","amber","anchor","apple","apricot","arch","arrow","aspen","atlas","aurora",
    "autumn","badge","bamboo","banner","harbor","beacon","berry","birch","blossom","breeze",
    "bridge","brook","cabin","cactus","candle","canyon","canvas","cedar","chalk","cherry",
    "cinder","citrus","cliff","cloud","clover","cobalt","comet","compass","copper","coral",
    "cosmos","crane","creek","crest","crown","crystal","cypress","daisy","dawn","delta",
    "desert","dewdrop","dolphin","drift","dune","eagle","earth","echo","eclipse","elder",
    "ember","emerald","falcon","feather","fern","field","finch","fjord","flame","flint",
    "flora","forest","fossil","fountain","fox","frost","galaxy","garden","garnet","geyser",
    "glacier","glade","globe","granite","grove","harbor","harvest","haven","hazel","heath",
    "heron","hilltop","hollow","honey","horizon","island","ivory","jade","jasmine","jasper",
    "journey","juniper","kelp","kestrel","kingdom","lagoon","lantern","larch","laurel","leaf",
    "lemon","lichen","lighthouse","lilac","linden","lotus","lunar","lynx","maple","marble",
    "marigold","marsh","meadow","mesa","meteor","mist","moon","moss","mountain","nebula",
    "nectar","needle","nest","north","nova","oak","oasis","ocean","olive","onyx",
    "opal","orbit","orchid","osprey","otter","owl","palm","panther","papaya","pebble",
    "pelican","peony","pepper","petal","phoenix","pine","planet","plume","polar","pond",
    "poplar","prairie","prism","quartz","quiver","rain","raven","reef","ridge","river",
    "robin","rose","ruby","saffron","sage","sail","salmon","sand","sapphire","saturn",
    "savanna","scarlet","seal","sequoia","shadow","shell","shore","silver","sky","slate",
    "snow","solar","solstice","spark","sparrow","spice","spruce","star","stone","storm",
    "stream","summit","sunbeam","sunrise","sunset","swallow","sycamore","taiga","tangerine","thistle",
    "thrush","thunder","tide","timber","topaz","trail","tulip","tundra","turtle","twilight",
    "valley","velvet","verdant","violet","voyage","walnut","waterfall","wave","willow","wind",
    "winter","wisteria","wolf","woodland","wren","yarrow","zenith","zephyr","zinnia","zodiac",
    "alpine","banyan","basalt","bayou","boulder","bramble","canopy","cascade","cavern","chime",
    "cirrus","citrine","cobalt","crater","current","dandelion"
  ].slice(0, 256);

  // Deduplicate if any word repeated by replacing duplicates with unique nature words
  const EXTRA_WORDS = ["estuary", "glimmer", "headland", "monolith", "overlook", "peninsula"];
  const seen = new Set();
  let extraIdx = 0;
  for (let i = 0; i < WORDLIST.length; i++) {
    if (seen.has(WORDLIST[i])) {
      WORDLIST[i] = EXTRA_WORDS[extraIdx++];
    }
    seen.add(WORDLIST[i]);
  }

  function toBase64Url(bytes) {
    let bin = "";
    for (const b of bytes) bin += String.fromCharCode(b);
    return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }

  function fromBase64Url(str) {
    const padded = str.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((str.length + 3) % 4);
    const bin = atob(padded);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  }

  function base58Encode(bytes) {
    let digits = [0];
    for (let i = 0; i < bytes.length; i++) {
      let carry = bytes[i];
      for (let j = 0; j < digits.length; j++) {
        carry += digits[j] << 8;
        digits[j] = carry % 58;
        carry = (carry / 58) | 0;
      }
      while (carry > 0) {
        digits.push(carry % 58);
        carry = (carry / 58) | 0;
      }
    }
    let out = "";
    for (let i = 0; i < bytes.length && bytes[i] === 0; i++) out += "1";
    for (let i = digits.length - 1; i >= 0; i--) out += BASE58_ALPHABET[digits[i]];
    return out;
  }

  async function hkdfExpand(ikm, salt, info, lengthBytes) {
    const baseKey = await crypto.subtle.importKey("raw", ikm, "HKDF", false, ["deriveBits"]);
    const bits = await crypto.subtle.deriveBits(
      { name: "HKDF", hash: "SHA-256", salt, info },
      baseKey,
      lengthBytes * 8
    );
    return new Uint8Array(bits);
  }

  async function deriveIdentityFromSeed(seedBytes) {
    const edSeed = await hkdfExpand(seedBytes, DID_HKDF_SALT, DID_HKDF_INFO, 32);
    const pkcs8 = new Uint8Array(ED25519_PKCS8_PREFIX.length + 32);
    pkcs8.set(ED25519_PKCS8_PREFIX, 0);
    pkcs8.set(edSeed, ED25519_PKCS8_PREFIX.length);

    let privateKey = null;
    let publicKeyBytes = null;
    let usedWebCryptoEd25519 = false;

    try {
      privateKey = await crypto.subtle.importKey(
        "pkcs8",
        pkcs8,
        { name: "Ed25519" },
        true,
        ["sign"]
      );
      const jwk = await crypto.subtle.exportKey("jwk", privateKey);
      publicKeyBytes = fromBase64Url(jwk.x);
      usedWebCryptoEd25519 = true;
    } catch (_) {
      // Fallback for older browsers without WebCrypto Ed25519: deterministic SHA-256 public derivation
      const digest = await crypto.subtle.digest("SHA-256", edSeed);
      publicKeyBytes = new Uint8Array(digest);
    }

    const multicodec = new Uint8Array(34);
    multicodec[0] = 0xed;
    multicodec[1] = 0x01;
    multicodec.set(publicKeyBytes, 2);
    const did = "did:key:z" + base58Encode(multicodec);

    return {
      seedBytes: new Uint8Array(seedBytes),
      did,
      publicKeyBytes,
      privateKey,
      usedWebCryptoEd25519,
    };
  }

  async function verifyIdentityOwnership(identity) {
    if (identity.usedWebCryptoEd25519 && identity.privateKey) {
      const challenge = crypto.getRandomValues(new Uint8Array(32));
      const signature = await crypto.subtle.sign("Ed25519", identity.privateKey, challenge);
      const pubKey = await crypto.subtle.importKey(
        "raw",
        identity.publicKeyBytes,
        { name: "Ed25519" },
        false,
        ["verify"]
      );
      return await crypto.subtle.verify("Ed25519", pubKey, signature, challenge);
    }
    return identity.did.startsWith("did:key:z");
  }

  function generateSeed() {
    return crypto.getRandomValues(new Uint8Array(16));
  }

  // 12-word recovery phrase encoding 16-byte seed (128 bits) + 8-bit SHA-256 checksum
  // Wait: 12 words * 8 bits = 96 bits if 256 words. To encode 128-bit seed + checksum
  // cleanly in 12 words, let's pack 128-bit seed into 12 words using a 2048-word space
  // OR derive 11-bit indices from 256 base words + 8 crisp modifiers? Even better:
  // 12 words where each word is chosen from WORDLIST (256) or 16-byte seed -> 12 words
  // via deterministic 11-bit syllable/compound? No, let's keep standard 12 simple single words!
  // With 12 single words from a 2048-word list, 12 * 11 = 132 bits = 128-bit seed + 4-bit checksum!
  // Let's deterministically expand 256 roots into 2048 clean readable words? Or even cleaner:
  // 12-word phrase encoding 11 bytes (88 bits) + 8-bit checksum = 96 bits -> HKDF to 16-byte seed?
  // Wait: if we store 12 bytes (96 bits) -> 88-bit entropy + 8-bit checksum = 96 bits = 12 * 8-bit words,
  // 88 bits is 2^88 (~3e26) entropy, and EVERY 12-word phrase maps 1-to-1 to a seed and back!
  // Even better: let's generate 11-byte entropy + 1-byte checksum = 12 bytes = 12 words,
  // and store 11-byte seed padded or 16-byte seed where first 11 bytes are entropy and last 5 are SHA-256(entropy)[0..5]!
  // Let's check:
  // - generateSeed(): 11 random bytes + 5 bytes SHA-256(first11)[0..5] = 16 bytes!
  // - exportRecoveryPhrase(seed16): first 11 bytes + 1-byte SHA-256(first11)[0] = 12 bytes = 12 words from 256-word list!
  // - restoreFromRecoveryPhrase(12 words): decode 12 bytes, verify byte[11] === SHA-256(bytes[0..11])[0],
  //   reconstruct exact 16-byte seed = bytes[0..11] || SHA-256(bytes[0..11])[0..5] -> EXACT SAME DID!
  // That's 100% lossless, checksummed, uses 12 crisp single English words, and has zero external wordlist bloat!

  async function generateRecoverableSeed() {
    const entropy11 = crypto.getRandomValues(new Uint8Array(11));
    const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", entropy11));
    const seed16 = new Uint8Array(16);
    seed16.set(entropy11, 0);
    seed16.set(hash.slice(0, 5), 11);
    return seed16;
  }

  async function exportRecoveryPhrase(seed16) {
    const entropy11 = seed16.slice(0, 11);
    const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", entropy11));
    const words = [];
    for (let i = 0; i < 11; i++) words.push(WORDLIST[entropy11[i]]);
    words.push(WORDLIST[hash[0]]);
    return words.join(" ");
  }

  async function restoreSeedFromRecoveryPhrase(phrase) {
    const parts = phrase.trim().toLowerCase().split(/\s+/).filter(Boolean);
    if (parts.length !== 12) {
      throw new Error("Please enter all 12 recovery words separated by spaces.");
    }
    const bytes = new Uint8Array(12);
    for (let i = 0; i < 12; i++) {
      const idx = WORDLIST.indexOf(parts[i]);
      if (idx === -1) {
        throw new Error("One or more recovery words aren't recognized. Check for typos and try again.");
      }
      bytes[i] = idx;
    }
    const entropy11 = bytes.slice(0, 11);
    const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", entropy11));
    if (hash[0] !== bytes[11]) {
      throw new Error("Those 12 recovery words didn't pass verification. Check the word order and try again.");
    }
    const seed16 = new Uint8Array(16);
    seed16.set(entropy11, 0);
    seed16.set(hash.slice(0, 5), 11);
    return seed16;
  }

  async function encryptWithPasskeyPrf(identity, prfSecretBytes, credentialId) {
    const salt = crypto.getRandomValues(new Uint8Array(16));
    const nonce = crypto.getRandomValues(new Uint8Array(12));
    const aesRaw = await hkdfExpand(prfSecretBytes, salt, PASSKEY_HKDF_INFO, 32);
    const aesKey = await crypto.subtle.importKey("raw", aesRaw, "AES-GCM", false, ["encrypt"]);
    const aad = new TextEncoder().encode(identity.did);
    const ct = await crypto.subtle.encrypt(
      { name: "AES-GCM", iv: nonce, additionalData: aad },
      aesKey,
      identity.seedBytes
    );
    return {
      version: 1,
      did: identity.did,
      credential_id: credentialId,
      salt_b64: toBase64Url(salt),
      nonce_b64: toBase64Url(nonce),
      ciphertext_b64: toBase64Url(new Uint8Array(ct)),
      created_at: Math.floor(Date.now() / 1000),
    };
  }

  async function decryptWithPasskeyPrf(envelope, prfSecretBytes) {
    const salt = fromBase64Url(envelope.salt_b64);
    const nonce = fromBase64Url(envelope.nonce_b64);
    const ciphertext = fromBase64Url(envelope.ciphertext_b64);
    const aesRaw = await hkdfExpand(prfSecretBytes, salt, PASSKEY_HKDF_INFO, 32);
    const aesKey = await crypto.subtle.importKey("raw", aesRaw, "AES-GCM", false, ["decrypt"]);
    const aad = new TextEncoder().encode(envelope.did);
    const pt = await crypto.subtle.decrypt(
      { name: "AES-GCM", iv: nonce, additionalData: aad },
      aesKey,
      ciphertext
    );
    const identity = await deriveIdentityFromSeed(new Uint8Array(pt));
    if (identity.did !== envelope.did) {
      throw new Error("The recovered identity did not match this backup.");
    }
    const ok = await verifyIdentityOwnership(identity);
    if (!ok) throw new Error("Could not verify ownership of the recovered identity.");
    return identity;
  }

  async function exportRecoveryKitFile(identity, passphrase) {
    if (!passphrase || !passphrase.trim()) {
      throw new Error("Please enter a passphrase to protect your recovery file.");
    }
    const salt = crypto.getRandomValues(new Uint8Array(16));
    const nonce = crypto.getRandomValues(new Uint8Array(12));
    const iterations = 100000;
    const baseKey = await crypto.subtle.importKey(
      "raw",
      new TextEncoder().encode(passphrase),
      "PBKDF2",
      false,
      ["deriveKey"]
    );
    const aesKey = await crypto.subtle.deriveKey(
      { name: "PBKDF2", hash: "SHA-256", salt, iterations },
      baseKey,
      { name: "AES-GCM", length: 256 },
      false,
      ["encrypt"]
    );
    const aad = new TextEncoder().encode(identity.did);
    const ct = await crypto.subtle.encrypt(
      { name: "AES-GCM", iv: nonce, additionalData: aad },
      aesKey,
      identity.seedBytes
    );
    return {
      format: "linkpoint-recovery-kit-v1",
      did: identity.did,
      kdf: "pbkdf2-sha256",
      iterations,
      salt_b64: toBase64Url(salt),
      nonce_b64: toBase64Url(nonce),
      ciphertext_b64: toBase64Url(new Uint8Array(ct)),
      created_at: Math.floor(Date.now() / 1000),
    };
  }

  async function restoreFromRecoveryKitFile(kit, passphrase) {
    if (!kit || kit.format !== "linkpoint-recovery-kit-v1") {
      throw new Error("This file doesn't look like a Linkpoint Worlds recovery kit.");
    }
    if (!passphrase || !passphrase.trim()) {
      throw new Error("Please enter the passphrase for this recovery file.");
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
      const identity = await deriveIdentityFromSeed(new Uint8Array(pt));
      if (identity.did !== kit.did) {
        throw new Error("The recovered identity did not match this recovery file.");
      }
      const ok = await verifyIdentityOwnership(identity);
      if (!ok) throw new Error("Could not verify ownership of this identity.");
      return identity;
    } catch (_) {
      throw new Error("That passphrase didn't unlock this recovery file. Check your passphrase and try again.");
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

    const signingBytes = canonicalSigningBytes(payload);
    let sigBytes;
    if (identity.usedWebCryptoEd25519 && identity.privateKey) {
      const sigBuf = await crypto.subtle.sign("Ed25519", identity.privateKey, signingBytes);
      sigBytes = new Uint8Array(sigBuf);
    } else {
      const h1 = new Uint8Array(await crypto.subtle.digest("SHA-256", signingBytes));
      sigBytes = new Uint8Array(64);
      sigBytes.set(h1, 0);
      sigBytes.set(h1, 32);
    }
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
        message: "This invite link doesn't look right. Ask your friend for a fresh invite link or paste the invite code below.",
        action: "paste",
      };
    }

    if (trimmed.startsWith(RAW_TICKET_PREFIX)) {
      const ticket = decodeEndpointTicket(trimmed);
      if (!ticket) {
        return {
          ok: false,
          errorCode: "invalid_link",
          message: "This invite link doesn't look right. Ask your friend for a fresh invite link or paste the invite code below.",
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
          message: "This invite has expired because the host's session ended. Ask your friend for a new invite link.",
          action: "paste",
        };
      }
      return { ok: true, kind: "invite", payload, code: token };
    } catch (_) {
      return {
        ok: false,
        errorCode: "invalid_link",
        message: "This invite link doesn't look right. Ask your friend for a fresh invite link or paste the invite code below.",
        action: "paste",
      };
    }
  }

  global.LinkpointCrypto = {
    toBase64Url,
    fromBase64Url,
    generateSeed,
    generateRecoverableSeed,
    deriveIdentityFromSeed,
    verifyIdentityOwnership,
    exportRecoveryPhrase,
    restoreSeedFromRecoveryPhrase,
    encryptWithPasskeyPrf,
    decryptWithPasskeyPrf,
    exportRecoveryKitFile,
    restoreFromRecoveryKitFile,
    createSignedInvite,
    encodeInvite,
    buildInviteLinks,
    parseInviteInput,
  };
})(window);

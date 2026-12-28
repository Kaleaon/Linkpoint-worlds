/**
 * Shared fail-closed browser & Node ES module for Linkpoint Worlds protocol v1
 * signed invite decoding, Ed25519 verification, and expiry gating.
 *
 * Wire-compatible with `worlds-core/src/signed_invite.rs`.
 * Zero bundler or WASM build step required.
 */

export const INVITE_PROTOCOL_VERSION = 1;
export const MAX_INVITE_PAYLOAD_BYTES = 4096;
export const RAW_TICKET_PREFIX = "lpticket1_";
export const MAX_WORLD_NAME_LEN = 64;
export const MIN_WORLD_RADIUS_METERS = 16;
export const MAX_WORLD_RADIUS_METERS = 1024;

const MAX_U64 = 18446744073709551615n;
const BASE64URL_RE = /^[A-Za-z0-9\-_]+={0,2}$/;
const HEX_64_RE = /^[0-9a-fA-F]{64}$/;
const UINT_RE = /^\d+$/;

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder("utf-8", { fatal: true });

export const MESSAGES = Object.freeze({
  malformed:
    "This invite link doesn't look right. Ask your friend to send a fresh invite link or paste the invite code below.",
  incomplete:
    "This invite link is incomplete. Ask your friend to copy a fresh invite link from Linkpoint Worlds.",
  tooLarge:
    "This invite link is too large to open. Ask your friend for a fresh invite link.",
  unsupportedVersion:
    "This invite was created with a newer version of Linkpoint Worlds. Please update the app and try again.",
  invalidSignature:
    "This invite link couldn't be verified and may have been altered or corrupted. Ask your friend to send a fresh invite link.",
  expired:
    "This invite has expired because the host's session ended. Ask your friend for a new invite link.",
  unverifiedBrowser:
    "This browser cannot verify the invite signature. Open this link in the Linkpoint Worlds desktop app, which will verify the signature before connecting.",
  legacyUnsigned:
    "This older invite link does not include a cryptographic signature. The Linkpoint Worlds desktop app will check the link before connecting.",
});

export function toBase64Url(bytes) {
  let bin = "";
  for (let i = 0; i < bytes.length; i++) {
    bin += String.fromCharCode(bytes[i]);
  }
  return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function fromBase64Url(str) {
  if (typeof str !== "string" || str.length === 0 || !BASE64URL_RE.test(str)) {
    throw new Error("invalid base64url");
  }
  const stripped = str.replace(/=+$/, "");
  if (stripped.length % 4 === 1) {
    throw new Error("invalid base64url length");
  }
  const padded =
    stripped.replace(/-/g, "+").replace(/_/g, "/") +
    "===".slice((stripped.length + 3) % 4);
  const bin = atob(padded);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) {
    out[i] = bin.charCodeAt(i);
  }
  return out;
}

export function toHex(bytes) {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

export function normalizeManifold(str) {
  if (typeof str !== "string") return null;
  switch (str.trim().toLowerCase()) {
    case "sphere":
    case "planet":
    case "planetoid":
      return "sphere";
    case "ring":
    case "ringworld":
    case "ring_world":
      return "ring";
    case "flat":
      return "flat";
    default:
      return null;
  }
}

export function manifoldDisplayLabel(manifold) {
  switch (manifold) {
    case "ring":
      return "Ring World";
    case "sphere":
      return "Sphere Planetoid";
    case "flat":
      return "Flat World";
    default:
      return String(manifold || "World");
  }
}

export function decodeEndpointTicket(ticketStr) {
  if (typeof ticketStr !== "string") return null;
  const trimmed = ticketStr.trim();
  if (!trimmed || trimmed.length > MAX_INVITE_PAYLOAD_BYTES) return null;
  if (!trimmed.startsWith(RAW_TICKET_PREFIX)) return null;
  const b64 = trimmed.slice(RAW_TICKET_PREFIX.length);
  if (!b64 || b64.length > MAX_INVITE_PAYLOAD_BYTES) return null;
  try {
    const bytes = fromBase64Url(b64);
    const text = textDecoder.decode(bytes);
    const val = JSON.parse(text);
    if (
      !val ||
      typeof val !== "object" ||
      typeof val.n !== "string" ||
      !HEX_64_RE.test(val.n) ||
      !Array.isArray(val.a) ||
      val.a.length === 0 ||
      !val.a.every((addr) => typeof addr === "string" && addr.length > 0)
    ) {
      return null;
    }
    return {
      n: val.n.toLowerCase(),
      a: val.a,
      r: typeof val.r === "string" ? val.r : undefined,
      nodeIdHex: val.n.toLowerCase(),
      addrs: val.a,
      relayUrl: typeof val.r === "string" ? val.r : null,
    };
  } catch (_) {
    return null;
  }
}

function normalizeJsonRadius(radius) {
  if (
    typeof radius === "number" &&
    Number.isFinite(radius) &&
    Number.isInteger(radius)
  ) {
    return Math.trunc(radius);
  }
  return radius;
}

/**
 * Matches `canonical_signing_bytes` in `worlds-core/src/signed_invite.rs`
 * (BTreeMap alphabetical key order, unpadded base64url for `pk` and `tp`).
 */
export function canonicalSigningBytes(payload) {
  const ordered = {};
  if (typeof payload.exp === "number") {
    ordered.exp = payload.exp;
  }
  ordered.iat = payload.iat;
  ordered.m = normalizeManifold(payload.m) || payload.m;
  ordered.n = typeof payload.n === "string" ? payload.n.trim() : payload.n;
  ordered.pk =
    typeof payload.pk === "string" ? payload.pk.replace(/=+$/, "") : payload.pk;
  ordered.r = normalizeJsonRadius(payload.r);
  ordered.sd = payload.sd;
  ordered.t = payload.t;
  ordered.tp =
    typeof payload.tp === "string" ? payload.tp.replace(/=+$/, "") : payload.tp;
  ordered.v = payload.v;
  return textEncoder.encode(
    "linkpoint-world-invite-v1:" + JSON.stringify(ordered)
  );
}

function isNonNegativeSafeInt(val) {
  return typeof val === "number" && Number.isSafeInteger(val) && val >= 0;
}

function isUnsupportedWebCryptoError(err) {
  if (!err) return true;
  const name = typeof err.name === "string" ? err.name : "";
  if (name === "DataError") return false;
  if (name === "NotSupportedError" || name === "TypeError") return true;
  const msg = typeof err.message === "string" ? err.message.toLowerCase() : "";
  return (
    msg.includes("not supported") ||
    msg.includes("unsupported") ||
    msg.includes("unrecognized") ||
    msg.includes("ed25519")
  );
}

/**
 * Fail-closed WebCrypto Ed25519 signature verifier.
 *
 * Returns `{ status: "verified" | "invalid_signature" | "unverified_browser", verified: boolean, message?: string }`.
 * Never returns `true` inside a catch block.
 */
export async function verifyInviteSignature(payload, options = {}) {
  let pkBytes;
  let sigBytes;
  try {
    if (!payload || typeof payload !== "object") {
      return {
        status: "invalid_signature",
        verified: false,
        message: MESSAGES.invalidSignature,
      };
    }
    pkBytes = fromBase64Url(payload.pk);
    sigBytes = fromBase64Url(payload.sig);
  } catch (_) {
    return {
      status: "invalid_signature",
      verified: false,
      message: MESSAGES.invalidSignature,
    };
  }

  if (pkBytes.length !== 32 || sigBytes.length !== 64) {
    return {
      status: "invalid_signature",
      verified: false,
      message: MESSAGES.invalidSignature,
    };
  }

  const subtle =
    options && "subtle" in options
      ? options.subtle
      : globalThis.crypto && globalThis.crypto.subtle;

  if (
    !subtle ||
    typeof subtle.importKey !== "function" ||
    typeof subtle.verify !== "function"
  ) {
    return {
      status: "unverified_browser",
      verified: false,
      message: MESSAGES.unverifiedBrowser,
    };
  }

  try {
    const pubKey = await subtle.importKey(
      "raw",
      pkBytes,
      { name: "Ed25519" },
      false,
      ["verify"]
    );
    const valid = await subtle.verify(
      "Ed25519",
      pubKey,
      sigBytes,
      canonicalSigningBytes(payload)
    );
    if (valid === true) {
      return { status: "verified", verified: true };
    }
    return {
      status: "invalid_signature",
      verified: false,
      message: MESSAGES.invalidSignature,
    };
  } catch (err) {
    if (isUnsupportedWebCryptoError(err)) {
      return {
        status: "unverified_browser",
        verified: false,
        message: MESSAGES.unverifiedBrowser,
      };
    }
    return {
      status: "invalid_signature",
      verified: false,
      message: MESSAGES.invalidSignature,
    };
  }
}

/**
 * Verifies a compact base64url invite fragment token.
 *
 * Returns structured result with `status`:
 * - `"verified"`: all checks passed (protocol v1 signed invite)
 * - `"unverified_browser"`: structure, pk-to-node_id, and expiry passed, but browser lacks WebCrypto Ed25519
 * - `"invalid_signature"`: pk mismatch or invalid Ed25519 signature
 * - `"expired"`: `nowUnix > exp`
 * - `"malformed"`: invalid encoding, oversized, unsupported version, or invalid metadata
 * - `"legacy"`: unsigned legacy invite (never verified)
 */
export async function verifyInviteToken(rawToken, options = {}) {
  const nowUnix =
    typeof options.nowUnix === "number"
      ? options.nowUnix
      : Math.floor(Date.now() / 1000);
  const token =
    typeof rawToken === "string"
      ? rawToken.replace(/^#/, "").trim().replace(/^(invite|p|t)=/, "").trim()
      : "";

  if (!token) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "missing_payload",
      message: MESSAGES.incomplete,
      action: "paste",
    };
  }

  if (token.length > MAX_INVITE_PAYLOAD_BYTES) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "payload_too_large",
      message: MESSAGES.tooLarge,
      action: "paste",
    };
  }

  let rawBytes;
  let data;
  try {
    rawBytes = fromBase64Url(token);
    if (rawBytes.length > MAX_INVITE_PAYLOAD_BYTES) {
      return {
        ok: false,
        verified: false,
        status: "malformed",
        errorCode: "payload_too_large",
        message: MESSAGES.tooLarge,
        action: "paste",
      };
    }
    const jsonStr = textDecoder.decode(rawBytes);
    data = JSON.parse(jsonStr);
  } catch (_) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }

  if (!data || typeof data !== "object" || Array.isArray(data)) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }

  if (!isNonNegativeSafeInt(data.v)) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }

  if (data.v !== INVITE_PROTOCOL_VERSION) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "unsupported_version",
      message: MESSAGES.unsupportedVersion,
      action: "paste",
    };
  }

  // Detect unsigned legacy payload (`world_name` + `ticket`, without signed fields)
  const looksLegacy =
    typeof data.world_name === "string" &&
    typeof data.ticket === "string" &&
    data.sig === undefined &&
    data.pk === undefined;

  if (looksLegacy) {
    const legacyName = data.world_name.trim();
    const legacyTicket = data.ticket.trim();
    if (!legacyName || !legacyTicket) {
      return {
        ok: false,
        verified: false,
        status: "malformed",
        errorCode: "invalid_link",
        message: MESSAGES.malformed,
        action: "paste",
      };
    }
    if (
      data.expires_at !== undefined &&
      data.expires_at !== null &&
      !isNonNegativeSafeInt(data.expires_at)
    ) {
      return {
        ok: false,
        verified: false,
        status: "malformed",
        errorCode: "invalid_link",
        message: MESSAGES.malformed,
        action: "paste",
      };
    }
    if (typeof data.expires_at === "number" && nowUnix > data.expires_at) {
      return {
        ok: false,
        verified: false,
        status: "expired",
        errorCode: "expired_host",
        message: MESSAGES.expired,
        action: "paste",
      };
    }
    return {
      ok: false,
      verified: false,
      status: "legacy",
      kind: "legacy",
      code: token,
      payload: {
        v: INVITE_PROTOCOL_VERSION,
        world_name: legacyName,
        host_name: typeof data.host_name === "string" ? data.host_name.trim() : "",
        mode: data.mode === "gossip_swarm" ? "gossip_swarm" : "direct",
        ticket: legacyTicket,
        expires_at: typeof data.expires_at === "number" ? data.expires_at : null,
      },
      message: MESSAGES.legacyUnsigned,
      action: "paste",
    };
  }

  // Canonical protocol v1 signed invite validation
  if (typeof data.t !== "string") {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }
  const decodedTicket = decodeEndpointTicket(data.t);
  if (!decodedTicket) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }

  let topicBytes;
  try {
    topicBytes = fromBase64Url(data.tp);
  } catch (_) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }
  if (topicBytes.length !== 32) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }

  if (typeof data.n !== "string") {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }
  const worldName = data.n.trim();
  const worldNameLen = [...worldName].length;
  if (worldNameLen === 0 || worldNameLen > MAX_WORLD_NAME_LEN) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }

  const manifold = normalizeManifold(data.m);
  if (!manifold) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }

  if (
    typeof data.r !== "number" ||
    !Number.isFinite(data.r) ||
    data.r < MIN_WORLD_RADIUS_METERS ||
    data.r > MAX_WORLD_RADIUS_METERS
  ) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }

  if (typeof data.sd !== "string" || !UINT_RE.test(data.sd)) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }
  try {
    if (BigInt(data.sd) > MAX_U64) {
      throw new Error("seed overflow");
    }
  } catch (_) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }

  let pkBytes;
  try {
    pkBytes = fromBase64Url(data.pk);
  } catch (_) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }
  if (pkBytes.length !== 32) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }

  // Bind host_pubkey (`pk`) to ticket `node_id` before checking signature or expiry.
  if (decodedTicket.nodeIdHex !== toHex(pkBytes)) {
    return {
      ok: false,
      verified: false,
      status: "invalid_signature",
      errorCode: "invalid_signature",
      message: MESSAGES.invalidSignature,
      action: "paste",
    };
  }

  if (!isNonNegativeSafeInt(data.iat)) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }

  let expiresAt = null;
  if (data.exp !== undefined && data.exp !== null) {
    if (!isNonNegativeSafeInt(data.exp)) {
      return {
        ok: false,
        verified: false,
        status: "malformed",
        errorCode: "invalid_link",
        message: MESSAGES.malformed,
        action: "paste",
      };
    }
    expiresAt = data.exp;
  }

  let sigBytes;
  try {
    sigBytes = fromBase64Url(data.sig);
  } catch (_) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }
  if (sigBytes.length !== 64) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }

  const normalizedPayload = {
    v: INVITE_PROTOCOL_VERSION,
    t: data.t,
    tp: toBase64Url(topicBytes),
    n: worldName,
    m: manifold,
    r: normalizeJsonRadius(data.r),
    sd: data.sd,
    pk: toBase64Url(pkBytes),
    iat: data.iat,
    sig: toBase64Url(sigBytes),
  };
  if (expiresAt !== null) {
    normalizedPayload.exp = expiresAt;
  }

  // Verify Ed25519 signature BEFORE checking expiry (matches worlds-core/src/signed_invite.rs).
  const sigResult = await verifyInviteSignature(normalizedPayload, options);
  if (sigResult.status === "invalid_signature") {
    return {
      ok: false,
      verified: false,
      status: "invalid_signature",
      errorCode: "invalid_signature",
      message: MESSAGES.invalidSignature,
      action: "paste",
    };
  }

  // Enforce expiration even if WebCrypto Ed25519 is unavailable.
  if (expiresAt !== null && nowUnix > expiresAt) {
    return {
      ok: false,
      verified: false,
      status: "expired",
      errorCode: "expired_host",
      message: MESSAGES.expired,
      action: "paste",
    };
  }

  if (sigResult.status === "unverified_browser") {
    return {
      ok: false,
      verified: false,
      status: "unverified_browser",
      errorCode: "unverified_browser",
      kind: "invite",
      payload: normalizedPayload,
      ticket: decodedTicket,
      code: token,
      message: MESSAGES.unverifiedBrowser,
      action: "paste",
    };
  }

  return {
    ok: true,
    verified: true,
    status: "verified",
    kind: "invite",
    payload: normalizedPayload,
    ticket: decodedTicket,
    code: token,
  };
}

/**
 * Parses and verifies a full invite link (`linkpoint://join#...`, `https://...#...`),
 * bare invite token, or raw ticket (`lpticket1_...`).
 */
export async function parseInviteInput(input, nowUnixOrOptions) {
  const options =
    typeof nowUnixOrOptions === "number"
      ? { nowUnix: nowUnixOrOptions }
      : nowUnixOrOptions || {};
  const trimmed = typeof input === "string" ? input.trim() : "";

  if (!trimmed) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }

  if (trimmed.startsWith(RAW_TICKET_PREFIX)) {
    const ticket = decodeEndpointTicket(trimmed);
    if (!ticket) {
      return {
        ok: false,
        verified: false,
        status: "malformed",
        errorCode: "invalid_link",
        message: MESSAGES.malformed,
        action: "paste",
      };
    }
    return {
      ok: true,
      verified: false,
      status: "raw_ticket",
      kind: "raw_ticket",
      ticket,
      code: trimmed,
    };
  }

  let token = trimmed;
  if (trimmed.startsWith("linkpoint://")) {
    const hashIdx = trimmed.indexOf("#");
    if (hashIdx === -1) {
      return {
        ok: false,
        verified: false,
        status: "malformed",
        errorCode: "invalid_link",
        message: MESSAGES.malformed,
        action: "paste",
      };
    }
    const host = trimmed
      .slice("linkpoint://".length, hashIdx)
      .replace(/\/+$/, "");
    if (host !== "join") {
      return {
        ok: false,
        verified: false,
        status: "malformed",
        errorCode: "invalid_link",
        message: MESSAGES.malformed,
        action: "paste",
      };
    }
    token = trimmed.slice(hashIdx + 1);
  } else if (
    trimmed.startsWith("https://") ||
    trimmed.startsWith("http://") ||
    trimmed.startsWith("file://")
  ) {
    const hashIdx = trimmed.indexOf("#");
    if (hashIdx === -1) {
      return {
        ok: false,
        verified: false,
        status: "malformed",
        errorCode: "missing_payload",
        message: MESSAGES.incomplete,
        action: "paste",
      };
    }
    token = trimmed.slice(hashIdx + 1);
  } else if (trimmed.includes("://")) {
    return {
      ok: false,
      verified: false,
      status: "malformed",
      errorCode: "invalid_link",
      message: MESSAGES.malformed,
      action: "paste",
    };
  }

  return await verifyInviteToken(token, options);
}

/**
 * Ed25519 `did:key` identity, canonical JSON serialization, and cryptographic
 * signing/verification for Linkpoint Worlds federated provenance, DID license
 * receipts, demo session tokens, and revocation lists.
 *
 * Uses W3C `did:key` format with Ed25519 multicodec prefix [0xed, 0x01] and
 * multibase base58btc ('z') encoding: `did:key:z6Mk...`
 */

import crypto from 'node:crypto';

const BASE58_ALPHABET =
  '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';
const BASE58_MAP = new Map(
  [...BASE58_ALPHABET].map((ch, idx) => [ch, BigInt(idx)]),
);

// ASN.1 SPKI prefix for 32-byte raw Ed25519 public key (12 bytes)
const ED25519_SPKI_PREFIX = Buffer.from('302a300506032b6570032100', 'hex');
// Multicodec varint prefix for Ed25519 public key (0xed, 0x01)
const ED25519_MULTICODEC_PREFIX = Buffer.from([0xed, 0x01]);

export function base58Encode(bytes) {
  const buf = Buffer.from(bytes);
  let num = 0n;
  for (const b of buf) {
    num = (num << 8n) + BigInt(b);
  }
  let encoded = '';
  while (num > 0n) {
    const rem = num % 58n;
    num = num / 58n;
    encoded = BASE58_ALPHABET[Number(rem)] + encoded;
  }
  for (const b of buf) {
    if (b === 0) encoded = '1' + encoded;
    else break;
  }
  return encoded || '1';
}

export function base58Decode(str) {
  if (typeof str !== 'string' || str.length === 0) {
    throw new Error('Invalid base58 string');
  }
  let num = 0n;
  for (const ch of str) {
    const val = BASE58_MAP.get(ch);
    if (val === undefined) {
      throw new Error(`Invalid base58 character: ${ch}`);
    }
    num = num * 58n + val;
  }
  const bytes = [];
  while (num > 0n) {
    bytes.push(Number(num & 0xffn));
    num >>= 8n;
  }
  bytes.reverse();
  let leadingZeros = 0;
  for (const ch of str) {
    if (ch === '1') leadingZeros += 1;
    else break;
  }
  return Buffer.concat([Buffer.alloc(leadingZeros), Buffer.from(bytes)]);
}

/**
 * Deterministic canonical JSON serializer (RFC 8785-style sorted object keys).
 * Ensures signatures verify identically across any runtime or third-party world.
 */
export function canonicalJson(value) {
  if (value === null || typeof value !== 'object') {
    return JSON.stringify(value);
  }
  if (Array.isArray(value)) {
    return '[' + value.map((item) => canonicalJson(item)).join(',') + ']';
  }
  const keys = Object.keys(value)
    .filter((k) => value[k] !== undefined)
    .sort();
  return (
    '{' +
    keys
      .map((k) => `${JSON.stringify(k)}:${canonicalJson(value[k])}`)
      .join(',') +
    '}'
  );
}

export function publicKeyToDid(publicKey) {
  const spki = publicKey.export({ type: 'spki', format: 'der' });
  if (
    spki.length !== 44 ||
    !spki.subarray(0, 12).equals(ED25519_SPKI_PREFIX)
  ) {
    throw new Error('Expected Ed25519 SPKI public key');
  }
  const rawPubKey = spki.subarray(12);
  const multicodec = Buffer.concat([ED25519_MULTICODEC_PREFIX, rawPubKey]);
  return `did:key:z${base58Encode(multicodec)}`;
}

export const DID_PUBLIC_KEY_CACHE_MAX = 10_000;

/** @type {Map<string, crypto.KeyObject>} */
const didPublicKeyCache = new Map();

export function clearDidPublicKeyCache() {
  didPublicKeyCache.clear();
}

export function getDidPublicKeyCacheSize() {
  return didPublicKeyCache.size;
}

export function didToPublicKey(did) {
  if (typeof did !== 'string' || !did.startsWith('did:key:z')) {
    throw new Error(`Unsupported or malformed DID: ${did}`);
  }
  const cached = didPublicKeyCache.get(did);
  if (cached !== undefined) {
    // Refresh LRU recency
    didPublicKeyCache.delete(did);
    didPublicKeyCache.set(did, cached);
    return cached;
  }
  const decoded = base58Decode(did.slice('did:key:z'.length));
  if (
    decoded.length !== 34 ||
    decoded[0] !== 0xed ||
    decoded[1] !== 0x01
  ) {
    throw new Error(`DID is not an Ed25519 did:key: ${did}`);
  }
  const rawPubKey = decoded.subarray(2);
  const spki = Buffer.concat([ED25519_SPKI_PREFIX, rawPubKey]);
  const keyObject = crypto.createPublicKey({ key: spki, format: 'der', type: 'spki' });
  if (didPublicKeyCache.size >= DID_PUBLIC_KEY_CACHE_MAX) {
    const oldestKey = didPublicKeyCache.keys().next().value;
    if (oldestKey !== undefined) {
      didPublicKeyCache.delete(oldestKey);
    }
  }
  didPublicKeyCache.set(did, keyObject);
  return keyObject;
}

export function isValidDidKey(did) {
  if (typeof did !== 'string') {
    return false;
  }
  try {
    didToPublicKey(did);
    return true;
  } catch {
    return false;
  }
}

export function generateDidIdentity(label = 'unnamed') {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const did = publicKeyToDid(publicKey);
  return {
    label,
    did,
    publicKey,
    privateKey,
  };
}

/**
 * Signs an unsigned payload object (excluding any `signature` property) with
 * an Ed25519 identity and returns a new signed envelope containing `signature`.
 */
export function signObject(payload, identity) {
  const unsigned = { ...payload };
  delete unsigned.signature;
  const message = Buffer.from(canonicalJson(unsigned), 'utf8');
  const sig = crypto.sign(null, message, identity.privateKey);
  return {
    ...unsigned,
    signature: {
      alg: 'Ed25519',
      signerDid: identity.did,
      value: sig.toString('base64url'),
    },
  };
}

/**
 * Verifies a signed object offline against either an expected DID or the
 * embedded `signature.signerDid`. Returns `{ valid, reason?, signerDid? }`.
 */
export function verifyObject(signedObj, expectedDid = null) {
  if (!signedObj || typeof signedObj !== 'object') {
    return { valid: false, reason: 'Signed object is missing or not an object' };
  }
  const { signature, ...unsigned } = signedObj;
  if (
    !signature ||
    signature.alg !== 'Ed25519' ||
    typeof signature.signerDid !== 'string' ||
    typeof signature.value !== 'string'
  ) {
    return { valid: false, reason: 'Missing or malformed Ed25519 signature envelope' };
  }
  if (expectedDid && signature.signerDid !== expectedDid) {
    return {
      valid: false,
      reason: `Signer DID mismatch: expected ${expectedDid}, got ${signature.signerDid}`,
    };
  }
  try {
    const publicKey = didToPublicKey(signature.signerDid);
    const message = Buffer.from(canonicalJson(unsigned), 'utf8');
    const sigBytes = Buffer.from(signature.value, 'base64url');
    const ok = crypto.verify(null, message, publicKey, sigBytes);
    if (!ok) {
      return { valid: false, reason: 'Ed25519 signature verification failed' };
    }
    return { valid: true, signerDid: signature.signerDid };
  } catch (err) {
    return { valid: false, reason: `Signature verification error: ${err.message}` };
  }
}

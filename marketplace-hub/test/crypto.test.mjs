import test from 'node:test';
import assert from 'node:assert/strict';
import { blake3Hex, Blake3Hasher } from '../src/crypto/blake3.mjs';
import {
  clearDidPublicKeyCache,
  didToPublicKey,
  generateDidIdentity,
  getDidPublicKeyCacheSize,
  isValidDidKey,
  signObject,
  verifyObject,
} from '../src/crypto/did.mjs';
import {
  encryptAssetBundle,
  decryptAssetBundle,
  isRawUnencryptedMesh,
} from '../src/crypto/encryption.mjs';

test('BLAKE3 matches official test vectors and multi-chunk streaming equivalence', () => {
  // Official BLAKE3 test vectors
  assert.equal(
    blake3Hex(''),
    'af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262',
  );
  assert.equal(
    blake3Hex('abc'),
    '6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85',
  );

  // Multi-chunk streaming equivalence (> 2048 bytes crosses 3 chunks & parent merge)
  const buf = new Uint8Array(3000);
  for (let i = 0; i < buf.length; i++) buf[i] = i % 251;
  const singleShot = blake3Hex(buf);
  const streamed = new Blake3Hasher()
    .update(buf.subarray(0, 777))
    .update(buf.subarray(777, 1999))
    .update(buf.subarray(1999))
    .digestHex();
  assert.equal(streamed, singleShot);
  assert.match(singleShot, /^[0-9a-f]{64}$/);
});

test('Ed25519 did:key generation, canonical signing, and tamper rejection', () => {
  const id = generateDidIdentity('creator-test');
  assert.ok(id.did.startsWith('did:key:z6Mk'), `Expected did:key:z6Mk..., got ${id.did}`);
  assert.equal(isValidDidKey(id.did), true);
  assert.equal(isValidDidKey('did:key:invalid'), false);

  const signed = signObject({ b: 2, a: 1, nested: { z: true, a: 'ok' } }, id);
  assert.equal(verifyObject(signed, id.did).valid, true);

  // Tamper with payload
  const tampered = { ...signed, a: 999 };
  assert.equal(verifyObject(tampered, id.did).valid, false);

  // Wrong expected signer DID
  const other = generateDidIdentity('other');
  assert.equal(verifyObject(signed, other.did).valid, false);
});

test('AES-256-GCM asset encryption round-trip and raw GLB/FBX detection', () => {
  const rawGlb = Buffer.concat([Buffer.from('glTF', 'ascii'), Buffer.from([2, 0, 0, 0, 99, 100])]);
  const rawFbx = Buffer.from('Kaydara FBX Binary  \x00\x1a\x00', 'ascii');

  assert.equal(isRawUnencryptedMesh(rawGlb).isRaw, true);
  assert.equal(isRawUnencryptedMesh(rawGlb).format, 'glb');
  assert.equal(isRawUnencryptedMesh(rawFbx).isRaw, true);
  assert.equal(isRawUnencryptedMesh(rawFbx).format, 'fbx-binary');

  const enc = encryptAssetBundle(rawGlb);
  assert.equal(enc.encrypted, true);
  assert.equal(isRawUnencryptedMesh(enc.blobBytes).isRaw, false);
  assert.match(enc.blake3Hash, /^[0-9a-f]{64}$/);

  const dec = decryptAssetBundle(enc.blobBytes, enc.keyBase64Url, enc.aad);
  assert.deepEqual(dec, rawGlb);

  // Tampering with ciphertext fails authentication
  const mutated = Buffer.from(enc.blobBytes);
  mutated[mutated.length - 1] ^= 0xff;
  assert.throws(() => decryptAssetBundle(mutated, enc.keyBase64Url, enc.aad));
});

test('DID key parsing caches KeyObject instances and rejects malformed DIDs without polluting cache', () => {
  clearDidPublicKeyCache();
  assert.equal(getDidPublicKeyCacheSize(), 0);

  const id1 = generateDidIdentity('cache-test-1');
  const id2 = generateDidIdentity('cache-test-2');

  const key1First = didToPublicKey(id1.did);
  const key1Second = didToPublicKey(id1.did);
  assert.equal(key1First, key1Second, 'Expected cached KeyObject reference on repeat lookup');
  assert.equal(getDidPublicKeyCacheSize(), 1);

  assert.equal(isValidDidKey(id2.did), true);
  assert.equal(getDidPublicKeyCacheSize(), 2);

  // Malformed DIDs must not pollute the cache
  assert.equal(isValidDidKey('did:key:not-valid'), false);
  assert.equal(isValidDidKey(null), false);
  assert.equal(getDidPublicKeyCacheSize(), 2);
});

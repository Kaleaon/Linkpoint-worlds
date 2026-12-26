import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createHubServer } from '../src/server.mjs';
import { createSeededHub, ManagedMarketplaceHub } from '../src/hub.mjs';
import { signObject } from '../src/crypto/did.mjs';
import { decryptAssetBundle, encryptAssetBundle, isRawUnencryptedMesh } from '../src/crypto/encryption.mjs';
import { createSignedProvenanceManifest } from '../src/schemas/openSchemas.mjs';

// Minimal valid magic-byte fixtures for PNG, JPEG, and WebP
const SAMPLE_PNG = Buffer.from([
  0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a,
  0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
  0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
  0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
  0xde, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e,
  0x44, 0xae, 0x42, 0x60, 0x82,
]);
const SAMPLE_JPEG = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0xff, 0xd9]);
const SAMPLE_WEBP = Buffer.concat([
  Buffer.from('RIFF', 'ascii'),
  Buffer.from([0x14, 0x00, 0x00, 0x00]),
  Buffer.from('WEBP', 'ascii'),
  Buffer.from('VP8 ', 'ascii'),
  Buffer.from([0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]),
]);

function makeSampleGlb(label) {
  return Buffer.concat([
    Buffer.from('glTF', 'ascii'),
    Buffer.from([0x02, 0x00, 0x00, 0x00]),
    Buffer.from(JSON.stringify({ asset: { version: '2.0' }, mesh: label }), 'utf8'),
  ]);
}

function makeSampleFbxBinary(label) {
  return Buffer.concat([
    Buffer.from('Kaydara FBX Binary  \0', 'ascii'),
    Buffer.from([0x1a, 0x00, 0xe8, 0x1c, 0x00, 0x00]),
    Buffer.from(`mesh:${label}`, 'utf8'),
  ]);
}

async function authenticateAs(base, identity) {
  const chRes = await fetch(`${base}/api/auth/challenge`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ did: identity.did }),
  });
  assert.equal(chRes.status, 200);
  const challenge = await chRes.json();

  const signedChallenge = signObject(challenge, identity);
  const verRes = await fetch(`${base}/api/auth/verify`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ signedChallenge }),
  });
  assert.equal(verRes.status, 200);
  return verRes.json();
}

test('Binary blob upload, media upload, tags, version update, and decrypted buyer redelivery end-to-end', async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'linkpoint-hub-e2e-'));
  const seeded = createSeededHub({ dataDir: tmpDir });
  const { server, actors } = createHubServer(seeded);
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    const creatorSession = await authenticateAs(base, actors.creatorNova);
    const buyerSession = await authenticateAs(base, actors.buyerMaya);

    // 1. Encrypt real .glb bytes client-side and upload via POST /api/blobs
    const rawGlbV1 = makeSampleGlb('Chrono-Wings v1');
    const encV1 = encryptAssetBundle(rawGlbV1);

    const blobRes = await fetch(`${base}/api/blobs`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/octet-stream',
        Authorization: `Bearer ${creatorSession.token}`,
        'X-Content-Key': encV1.keyBase64Url,
        'X-Asset-Format': 'glb',
      },
      body: encV1.blobBytes,
    });
    assert.equal(blobRes.status, 201);
    const blobBody = await blobRes.json();
    assert.equal(blobBody.blake3Hash, encV1.blake3Hash);
    assert.equal(blobBody.assetFormat, 'glb');
    assert.equal(blobBody.pinned, true);

    // 2. Upload cover thumbnail (PNG) and gallery screenshots (JPEG, WebP)
    const thumbRes = await fetch(`${base}/api/media`, {
      method: 'POST',
      headers: {
        'Content-Type': 'image/png',
        Authorization: `Bearer ${creatorSession.token}`,
      },
      body: SAMPLE_PNG,
    });
    assert.equal(thumbRes.status, 201);
    const { media: thumbMedia } = await thumbRes.json();
    assert.match(thumbMedia.url, /^\/api\/media\/[0-9a-f]{64}$/);
    assert.equal(thumbMedia.mimeType, 'image/png');

    const gallery1Res = await fetch(`${base}/api/media`, {
      method: 'POST',
      headers: {
        'Content-Type': 'image/jpeg',
        Authorization: `Bearer ${creatorSession.token}`,
      },
      body: SAMPLE_JPEG,
    });
    assert.equal(gallery1Res.status, 201);
    const { media: gallery1 } = await gallery1Res.json();

    const gallery2Res = await fetch(`${base}/api/media`, {
      method: 'POST',
      headers: {
        'Content-Type': 'image/webp',
        Authorization: `Bearer ${creatorSession.token}`,
      },
      body: SAMPLE_WEBP,
    });
    assert.equal(gallery2Res.status, 201);
    const { media: gallery2 } = await gallery2Res.json();

    // 3. Verify GET /api/media/:id serves image with nosniff and exact bytes
    const fetchThumb = await fetch(`${base}${thumbMedia.url}`);
    assert.equal(fetchThumb.status, 200);
    assert.equal(fetchThumb.headers.get('content-type'), 'image/png');
    assert.equal(fetchThumb.headers.get('x-content-type-options'), 'nosniff');
    const fetchedThumbBytes = Buffer.from(await fetchThumb.arrayBuffer());
    assert.equal(fetchedThumbBytes.equals(SAMPLE_PNG), true);

    // 4. Publish listing referencing pre-pinned assetHash, media URLs, and tags (no base64 in JSON)
    const provenanceV1 = createSignedProvenanceManifest({
      creatorIdentity: actors.creatorNova,
      assetHash: encV1.blake3Hash,
      assetFormat: 'glb',
      encryptedSizeBytes: encV1.sizeBytes,
      title: 'Chrono-Wings Pack',
      permissions: { copy: true, modify: true, transfer: false },
      demoEnabled: true,
    });
    const pubRes = await fetch(`${base}/api/listings`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${creatorSession.token}`,
      },
      body: JSON.stringify({
        title: 'Chrono-Wings Pack',
        description: 'Rigged mechanical wings with glowing feathers',
        category: 'Wearables',
        maturityRating: 'General',
        priceCents: 1999,
        permissions: { copy: true, modify: true, transfer: false },
        demoEnabled: true,
        assetFormat: 'glb',
        assetHash: blobBody.blake3Hash,
        provenanceManifest: provenanceV1,
        tags: [' #Steampunk ', 'WINGS', 'steampunk', 'rigged-mesh'],
        thumbnailUrl: thumbMedia.url,
        galleryImages: [gallery1.url, gallery2.url],
      }),
    });
    assert.equal(pubRes.status, 201);
    const { listing } = await pubRes.json();
    assert.deepEqual(listing.tags, ['steampunk', 'wings', 'rigged-mesh']);
    assert.equal(listing.thumbnailUrl, thumbMedia.url);
    assert.deepEqual(listing.galleryImages, [gallery1.url, gallery2.url]);

    // 5. Search catalog by tag
    const searchRes = await fetch(`${base}/api/listings?q=steampunk`);
    assert.equal(searchRes.status, 200);
    const searchBody = await searchRes.json();
    assert.equal(searchBody.listings.length, 1);
    assert.equal(searchBody.listings[0].listingId, listing.listingId);

    // 6. Buyer purchases listing
    const addCartRes = await fetch(`${base}/api/cart/items`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${buyerSession.token}`,
      },
      body: JSON.stringify({ listingId: listing.listingId }),
    });
    assert.equal(addCartRes.status, 200);

    const checkoutRes = await fetch(`${base}/api/checkout`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${buyerSession.token}`,
      },
      body: JSON.stringify({ paymentMethodToken: 'pm_tok_visa_4242' }),
    });
    assert.equal(checkoutRes.status, 201);
    const { licenses } = await checkoutRes.json();
    const licenseId = licenses[0].licenseId;

    // 7. Creator uploads patched v2 .fbx file via POST /api/blobs + POST /api/listings/:id/versions
    const rawFbxV2 = makeSampleFbxBinary('Chrono-Wings v2 FBX patch');
    const encV2 = encryptAssetBundle(rawFbxV2);

    const blobV2Res = await fetch(`${base}/api/blobs`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/octet-stream',
        Authorization: `Bearer ${creatorSession.token}`,
        'X-Content-Key': encV2.keyBase64Url,
        'X-Asset-Format': 'fbx',
      },
      body: encV2.blobBytes,
    });
    assert.equal(blobV2Res.status, 201);

    const provenanceV2 = createSignedProvenanceManifest({
      creatorIdentity: actors.creatorNova,
      assetHash: encV2.blake3Hash,
      assetFormat: 'fbx',
      encryptedSizeBytes: encV2.sizeBytes,
      title: listing.title,
      permissions: listing.permissions,
      demoEnabled: listing.demoEnabled,
    });
    const verRes = await fetch(`${base}/api/listings/${listing.listingId}/versions`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${creatorSession.token}`,
      },
      body: JSON.stringify({
        assetFormat: 'fbx',
        assetHash: encV2.blake3Hash,
        provenanceManifest: provenanceV2,
        releaseNotes: 'Shipped FBX rigging patch',
      }),
    });
    assert.equal(verRes.status, 201);
    const { version } = await verRes.json();
    assert.equal(version.version, 2);
    assert.equal(version.assetFormat, 'fbx');

    // 8. Buyer redelivers latest version (v2) and decrypts exact uploaded FBX bytes
    const redelV2Res = await fetch(`${base}/api/licenses/${licenseId}/redeliver`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${buyerSession.token}`,
      },
      body: JSON.stringify({}),
    });
    assert.equal(redelV2Res.status, 200);
    const redelV2 = await redelV2Res.json();
    assert.equal(redelV2.version, 2);
    assert.equal(redelV2.receiptReissued, true);
    const redeliveredV2Ciphertext = Buffer.from(redelV2.encryptedStream.ciphertextBase64, 'base64');
    const decryptedV2 = decryptAssetBundle(redeliveredV2Ciphertext, encV2.keyBase64Url, redelV2.encryptedStream.aad);
    assert.equal(decryptedV2.equals(rawFbxV2), true);

    // 9. Older v1 remains pinned on disk and decrypts to original GLB bytes on rollback
    const redelV1Res = await fetch(`${base}/api/licenses/${licenseId}/redeliver`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${buyerSession.token}`,
      },
      body: JSON.stringify({ version: 1 }),
    });
    assert.equal(redelV1Res.status, 200);
    const redelV1 = await redelV1Res.json();
    assert.equal(redelV1.version, 1);
    const decryptedV1 = decryptAssetBundle(
      Buffer.from(redelV1.encryptedStream.ciphertextBase64, 'base64'),
      encV1.keyBase64Url,
      redelV1.encryptedStream.aad,
    );
    assert.equal(decryptedV1.equals(rawGlbV1), true);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test('Guardrails: raw unencrypted GLB/FBX rejected on POST /api/blobs, SVG/executable rejected on POST /api/media, and payload size caps enforce 413', async () => {
  const { server, actors } = createHubServer(createSeededHub(), {
    maxJsonBytes: 4096,
    maxBlobBytes: 8192,
    maxImageBytes: 2048,
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    const creatorSession = await authenticateAs(base, actors.creatorNova);
    const dummyKey = Buffer.alloc(32, 0x42).toString('base64url');

    // 1. Raw unencrypted GLB rejected with RAW_UNENCRYPTED_ASSET_REJECTED
    const rawGlbRes = await fetch(`${base}/api/blobs`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/octet-stream',
        Authorization: `Bearer ${creatorSession.token}`,
        'X-Content-Key': dummyKey,
        'X-Asset-Format': 'glb',
      },
      body: makeSampleGlb('unencrypted-leak'),
    });
    assert.equal(rawGlbRes.status, 400);
    const rawGlbBody = await rawGlbRes.json();
    assert.equal(rawGlbBody.code, 'RAW_UNENCRYPTED_ASSET_REJECTED');

    // 2. Raw unencrypted FBX rejected with RAW_UNENCRYPTED_ASSET_REJECTED
    const rawFbxRes = await fetch(`${base}/api/blobs`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/octet-stream',
        Authorization: `Bearer ${creatorSession.token}`,
        'X-Content-Key': dummyKey,
        'X-Asset-Format': 'fbx',
      },
      body: makeSampleFbxBinary('unencrypted-fbx'),
    });
    assert.equal(rawFbxRes.status, 400);
    const rawFbxBody = await rawFbxRes.json();
    assert.equal(rawFbxBody.code, 'RAW_UNENCRYPTED_ASSET_REJECTED');

    // 3. SVG rejected on POST /api/media even if Content-Type lies as image/png
    const svgRes = await fetch(`${base}/api/media`, {
      method: 'POST',
      headers: {
        'Content-Type': 'image/png',
        Authorization: `Bearer ${creatorSession.token}`,
      },
      body: Buffer.from('<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>', 'utf8'),
    });
    assert.equal(svgRes.status, 400);
    const svgBody = await svgRes.json();
    assert.equal(svgBody.code, 'INVALID_IMAGE_FORMAT');

    // 4. Executable (ELF header) rejected on POST /api/media
    const elfRes = await fetch(`${base}/api/media`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/octet-stream',
        Authorization: `Bearer ${creatorSession.token}`,
      },
      body: Buffer.from([0x7f, 0x45, 0x4c, 0x46, 0x02, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00]),
    });
    assert.equal(elfRes.status, 400);
    assert.equal((await elfRes.json()).code, 'INVALID_IMAGE_FORMAT');

    // 5. Payload size caps: oversized JSON -> 413
    const bigJsonRes = await fetch(`${base}/api/listings`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${creatorSession.token}`,
      },
      body: JSON.stringify({ title: 'x'.repeat(5000) }),
    });
    assert.equal(bigJsonRes.status, 413);
    assert.equal((await bigJsonRes.json()).code, 'PAYLOAD_TOO_LARGE');

    // 6. Payload size caps: oversized binary blob -> 413
    const bigBlobRes = await fetch(`${base}/api/blobs`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/octet-stream',
        Authorization: `Bearer ${creatorSession.token}`,
        'X-Content-Key': dummyKey,
        'X-Asset-Format': 'glb',
      },
      body: Buffer.alloc(9000, 0x01),
    });
    assert.equal(bigBlobRes.status, 413);
    assert.equal((await bigBlobRes.json()).code, 'PAYLOAD_TOO_LARGE');

    // 7. Payload size caps: oversized image -> 413
    const bigImgRes = await fetch(`${base}/api/media`, {
      method: 'POST',
      headers: {
        'Content-Type': 'image/png',
        Authorization: `Bearer ${creatorSession.token}`,
      },
      body: Buffer.concat([SAMPLE_PNG, Buffer.alloc(3000)]),
    });
    assert.equal(bigImgRes.status, 413);
    assert.equal((await bigImgRes.json()).code, 'PAYLOAD_TOO_LARGE');
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

test('Disk persistence: restarting ManagedMarketplaceHub reloads pinned encrypted blobs and listing media without data loss', () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'linkpoint-hub-restart-'));
  try {
    // First hub instance pins an encrypted .glb and stores PNG + WebP media
    const hub1 = new ManagedMarketplaceHub({ dataDir: tmpDir });
    const creator = hub1.registerIdentity('Disk Persistence Creator');
    const rawMesh = makeSampleGlb('Persistent-Helmet-v1');
    const enc = encryptAssetBundle(rawMesh);

    const pinned = hub1.blobStore.pinEncryptedBlob({
      blobBytes: enc.blobBytes,
      creatorDid: creator.did,
      assetFormat: 'glb',
      keyBase64Url: enc.keyBase64Url,
    });
    const storedPng = hub1.mediaStore.storeImage({ imageBytes: SAMPLE_PNG, uploaderDid: creator.did });
    const storedWebp = hub1.mediaStore.storeImage({ imageBytes: SAMPLE_WEBP, uploaderDid: creator.did });

    // Verify encrypted file on disk is NOT raw unencrypted mesh
    const diskBlobPath = path.join(tmpDir, 'blobs', `${pinned.blake3Hash}.enc`);
    assert.equal(fs.existsSync(diskBlobPath), true);
    const diskBytes = fs.readFileSync(diskBlobPath);
    assert.equal(isRawUnencryptedMesh(diskBytes).isRaw, false);

    // Simulate hub restart with a brand new ManagedMarketplaceHub pointing to the same dataDir
    const hub2 = new ManagedMarketplaceHub({ dataDir: tmpDir });
    const reloadedStream = hub2.blobStore.streamEncryptedAsset(pinned.blake3Hash);
    assert.equal(reloadedStream.blake3Hash, pinned.blake3Hash);
    assert.equal(reloadedStream.encrypted, true);
    const reloadedDecrypted = decryptAssetBundle(
      Buffer.from(reloadedStream.ciphertextBase64, 'base64'),
      enc.keyBase64Url,
      reloadedStream.aad,
    );
    assert.equal(reloadedDecrypted.equals(rawMesh), true);

    const reloadedPng = hub2.mediaStore.getImage(storedPng.mediaId);
    assert.ok(reloadedPng);
    assert.equal(reloadedPng.mimeType, 'image/png');
    assert.equal(reloadedPng.imageBytes.equals(SAMPLE_PNG), true);

    const reloadedWebp = hub2.mediaStore.getImage(storedWebp.mediaId);
    assert.ok(reloadedWebp);
    assert.equal(reloadedWebp.mimeType, 'image/webp');
    assert.equal(reloadedWebp.imageBytes.equals(SAMPLE_WEBP), true);
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test('Web UI upload markup exposes 3D file inputs, media uploaders, tags, and gallery modal', async () => {
  const { server } = createHubServer();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    const html = await (await fetch(`${base}/`)).text();
    assert.match(html, /id="pubAssetFile"[^>]*accept="\.glb,\.gltf,\.vrm,\.fbx"/);
    assert.match(html, /id="pubThumbnailFile"[^>]*accept="image\/png,image\/jpeg,image\/webp"/);
    assert.match(html, /id="pubGalleryFiles"[^>]*accept="image\/png,image\/jpeg,image\/webp"[^>]*multiple/);
    assert.match(html, /id="pubTags"/);
    assert.match(html, /id="verAssetFile"[^>]*accept="\.glb,\.gltf,\.vrm,\.fbx"/);
    assert.equal(html.includes('id="verMeshPayload"'), false, 'verMeshPayload text input must be replaced by file input');
    assert.match(html, /id="galleryModal"/);
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

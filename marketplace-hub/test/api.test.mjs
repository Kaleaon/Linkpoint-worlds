import test from 'node:test';
import assert from 'node:assert/strict';
import { createHubServer } from '../src/server.mjs';
import { signObject } from '../src/crypto/did.mjs';
import { encryptAssetBundle } from '../src/crypto/encryption.mjs';
import {
  createSignedProvenanceManifest,
  verifyRevocationDelta,
  verifyRevocationList,
} from '../src/schemas/openSchemas.mjs';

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
  const session = await verRes.json();
  assert.equal(session.did, identity.did);
  assert.ok(session.token);
  return session;
}

function authHeaders(token) {
  return {
    'Content-Type': 'application/json',
    Authorization: `Bearer ${token}`,
  };
}

test('HTTP API end-to-end flow: catalog -> demo -> cart -> checkout -> offline redelivery -> refund -> CRL world block', async () => {
  const { server, actors } = createHubServer();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    // Authenticate buyer and creator via Ed25519 DID challenge-response
    const buyerSession = await authenticateAs(base, actors.buyerMaya);
    const creatorNovaSession = await authenticateAs(base, actors.creatorNova);

    // 1. Catalog search (public read-only)
    const catRes = await fetch(`${base}/api/listings?category=Wearables&copy=true`);
    assert.equal(catRes.status, 200);
    const { listings } = await catRes.json();
    assert.ok(listings.length >= 1);
    const target = listings[0];

    // 2. RAM-only demo session (authenticated)
    const demoRes = await fetch(`${base}/api/demos/session`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ listingId: target.listingId }),
    });
    assert.equal(demoRes.status, 200);
    assert.equal(demoRes.headers.get('x-storage-policy'), 'volatile-ram-only');
    assert.equal(demoRes.headers.get('x-allow-disk-persistence'), 'false');

    // 3. Add to cart & reject raw card data on checkout
    const cartRes = await fetch(`${base}/api/cart/items`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ listingId: target.listingId }),
    });
    assert.equal(cartRes.status, 200);

    const badCardRes = await fetch(`${base}/api/checkout`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({
        paymentMethodToken: 'pm_tok_visa_4242',
        cardNumber: '4242424242424242',
      }),
    });
    assert.equal(badCardRes.status, 400);

    // 4. Valid tokenized checkout
    const checkoutRes = await fetch(`${base}/api/checkout`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({
        paymentMethodToken: 'pm_tok_visa_4242',
      }),
    });
    assert.equal(checkoutRes.status, 201);
    const { licenses } = await checkoutRes.json();
    const licenseId = licenses[0].licenseId;

    // 5. Creator toggles own node offline & buyer triggers self-service redelivery
    const nodeRes = await fetch(`${base}/api/creators/node-status`, {
      method: 'POST',
      headers: authHeaders(creatorNovaSession.token),
      body: JSON.stringify({ creatorDid: target.creatorDid, online: false }),
    });
    assert.equal(nodeRes.status, 200);

    const redelRes = await fetch(`${base}/api/licenses/${licenseId}/redeliver`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({}),
    });
    assert.equal(redelRes.status, 200);
    const redelBody = await redelRes.json();
    assert.equal(redelBody.creatorNodeOnline, false);
    assert.equal(redelBody.encryptedStream.encrypted, true);

    // 6. Verify license works in federated world before refund (authenticated license holder)
    const verifyBefore = await fetch(`${base}/api/world/verify`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ licenseId }),
    });
    assert.equal(verifyBefore.status, 200);
    const vbBody = await verifyBefore.json();
    assert.equal(vbBody.decryptionKeyCheck.allowed, true);
    assert.ok(vbBody.decryptionKeyCheck.decryptionKey?.keyBase64Url);
    assert.equal(vbBody.remoteWasmCheck.executed, true);

    // 7. Process buyer refund and verify CRL blocks decryption & remote WASM
    const refundRes = await fetch(`${base}/api/licenses/${licenseId}/refund`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ reason: 'refund' }),
    });
    assert.equal(refundRes.status, 200);

    const verifyAfter = await fetch(`${base}/api/world/verify`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ licenseId }),
    });
    assert.equal(verifyAfter.status, 200);
    const vaBody = await verifyAfter.json();
    assert.equal(vaBody.decryptionKeyCheck.allowed, false);
    assert.equal(vaBody.decryptionKeyCheck.code, 'LICENSE_REVOKED');
    assert.equal(vaBody.decryptionKeyCheck.decryptionKey, null);
    assert.equal(vaBody.remoteWasmCheck.executed, false);
    assert.equal(vaBody.remoteWasmCheck.code, 'LICENSE_REVOKED');
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

test('Security: unauthenticated requests return 401 and public routes stay readable without private keys', async () => {
  const { server, hub, actors } = createHubServer();
  const listings = hub.catalogService.searchListings();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    // Public routes remain accessible
    for (const pubPath of ['/api/bootstrap', '/api/listings', '/api/revocations']) {
      const res = await fetch(`${base}${pubPath}`);
      assert.equal(res.status, 200, `Expected 200 for public route ${pubPath}`);
      const text = await res.text();
      assert.equal(text.includes('privateKey'), false);
    }

    // All protected routes must reject unauthenticated requests with 401
    const protectedCalls = [
      ['POST', '/api/listings', { signWithSandboxCreatorDid: actors.creatorNova.did, title: 'canary', priceCents: 100 }],
      ['POST', `/api/listings/${listings[0].listingId}/reviews`, { rating: 5, comment: 'unauth' }],
      ['POST', '/api/demos/session', { listingId: listings[0].listingId }],
      ['GET', '/api/cart', null],
      ['POST', '/api/cart/items', { listingId: listings[0].listingId }],
      ['DELETE', '/api/cart/items/ci_fake', null],
      ['POST', '/api/checkout', { paymentMethodToken: 'pm_tok_visa_4242' }],
      ['GET', '/api/orders', null],
      ['POST', '/api/licenses/lic_fake/redeliver', {}],
      ['POST', '/api/licenses/lic_fake/refund', { reason: 'chargeback', requesterDid: 'did:key:zCanary' }],
      ['POST', '/api/creators/node-status', { creatorDid: actors.creatorNova.did, online: false }],
      ['GET', '/api/creators/payouts', null],
      ['POST', '/api/creators/payouts/run', { fastForwardDays: 10 }],
      ['POST', '/api/world/verify', { licenseId: 'lic_fake' }],
      ['POST', '/api/webhooks/chargeback', { licenseId: 'lic_fake' }],
    ];

    for (const [method, route, body] of protectedCalls) {
      const res = await fetch(`${base}${route}`, {
        method,
        headers: { 'Content-Type': 'application/json' },
        ...(body !== null ? { body: JSON.stringify(body) } : {}),
      });
      assert.equal(res.status, 401, `Expected 401 for unauthenticated ${method} ${route}, got ${res.status}`);
    }
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

test('Security: challenge replay/forgery rejected, cross-DID isolation enforced, operator & webhook guards work', async () => {
  const { server, hub, actors } = createHubServer();
  const listings = hub.catalogService.searchListings();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    // 1. Forged challenge signature rejected with 401
    const chRes = await fetch(`${base}/api/auth/challenge`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ did: actors.buyerMaya.did }),
    });
    const challenge = await chRes.json();
    const wrongSigned = signObject(challenge, actors.friendDevon);
    const badVerify = await fetch(`${base}/api/auth/verify`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ signedChallenge: wrongSigned }),
    });
    assert.equal(badVerify.status, 401);

    // 2. Single-use challenge replay rejected with 401
    const chRes2 = await fetch(`${base}/api/auth/challenge`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ did: actors.buyerMaya.did }),
    });
    const ch2 = await chRes2.json();
    const validSigned = signObject(ch2, actors.buyerMaya);
    const firstVerify = await fetch(`${base}/api/auth/verify`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ signedChallenge: validSigned }),
    });
    assert.equal(firstVerify.status, 200);
    const mayaSession = await firstVerify.json();

    const replayVerify = await fetch(`${base}/api/auth/verify`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ signedChallenge: validSigned }),
    });
    assert.equal(replayVerify.status, 401);

    // Authenticate Devon, Creator Nova, Operator, and World Host
    const devonSession = await authenticateAs(base, actors.friendDevon);
    const novaSession = await authenticateAs(base, actors.creatorNova);
    const operatorSession = await authenticateAs(base, actors.operator);
    const worldHostSession = await authenticateAs(base, actors.worldHost);

    // Maya buys a listing so we have a real active license
    await fetch(`${base}/api/cart/items`, {
      method: 'POST',
      headers: authHeaders(mayaSession.token),
      body: JSON.stringify({ listingId: listings[0].listingId }),
    });
    const checkoutRes = await fetch(`${base}/api/checkout`, {
      method: 'POST',
      headers: authHeaders(mayaSession.token),
      body: JSON.stringify({ paymentMethodToken: 'pm_tok_visa_4242' }),
    });
    assert.equal(checkoutRes.status, 201);
    const { licenses } = await checkoutRes.json();
    const mayaLicenseId = licenses[0].licenseId;

    // 3. Cross-DID isolation (HTTP 403): Devon cannot read Maya's orders
    const stealOrdersRes = await fetch(
      `${base}/api/orders?buyerDid=${encodeURIComponent(actors.buyerMaya.did)}`,
      { headers: authHeaders(devonSession.token) },
    );
    assert.equal(stealOrdersRes.status, 403);

    // Devon cannot redeliver or refund Maya's license
    const stealRedelRes = await fetch(`${base}/api/licenses/${mayaLicenseId}/redeliver`, {
      method: 'POST',
      headers: authHeaders(devonSession.token),
      body: JSON.stringify({}),
    });
    assert.equal(stealRedelRes.status, 403);

    const stealRefundRes = await fetch(`${base}/api/licenses/${mayaLicenseId}/refund`, {
      method: 'POST',
      headers: authHeaders(devonSession.token),
      body: JSON.stringify({ reason: 'refund' }),
    });
    assert.equal(stealRefundRes.status, 403);

    // Maya cannot pass reason='chargeback' on buyer refund endpoint
    const chargebackAsBuyerRes = await fetch(`${base}/api/licenses/${mayaLicenseId}/refund`, {
      method: 'POST',
      headers: authHeaders(mayaSession.token),
      body: JSON.stringify({ reason: 'chargeback' }),
    });
    assert.equal(chargebackAsBuyerRes.status, 403);

    // Devon cannot extract Maya's decryption key via /api/world/verify
    const stealKeyRes = await fetch(`${base}/api/world/verify`, {
      method: 'POST',
      headers: authHeaders(devonSession.token),
      body: JSON.stringify({ licenseId: mayaLicenseId }),
    });
    assert.equal(stealKeyRes.status, 403);
    const stealKeyBody = await stealKeyRes.json();
    assert.equal(stealKeyBody.decryptionKeyCheck?.decryptionKey, null);

    // 4. Listing publication guards:
    // 4a. signWithSandboxCreatorDid is disabled by default even when authenticated
    const sandboxSignRes = await fetch(`${base}/api/listings`, {
      method: 'POST',
      headers: authHeaders(novaSession.token),
      body: JSON.stringify({
        signWithSandboxCreatorDid: actors.creatorNova.did,
        title: 'Sandbox Attempt',
        priceCents: 1000,
      }),
    });
    assert.equal(sandboxSignRes.status, 403);

    // 4b. Authenticated buyer cannot publish a listing signed by another creator DID (403)
    const enc = encryptAssetBundle(Buffer.from('synthetic-mesh:impersonate', 'utf8'));
    const novaManifest = createSignedProvenanceManifest({
      creatorIdentity: actors.creatorNova,
      assetHash: enc.blake3Hash,
      assetFormat: 'glb',
      encryptedSizeBytes: enc.sizeBytes,
      title: 'Impersonated Listing',
      permissions: { copy: true, modify: false, transfer: false },
    });
    const impersonatePubRes = await fetch(`${base}/api/listings`, {
      method: 'POST',
      headers: authHeaders(devonSession.token),
      body: JSON.stringify({
        title: 'Impersonated Listing',
        description: 'Should be rejected',
        category: 'Wearables',
        priceCents: 1000,
        assetFormat: 'glb',
        encryptedBlobBase64: enc.blobBytes.toString('base64'),
        contentKeyBase64Url: enc.keyBase64Url,
        provenanceManifest: novaManifest,
      }),
    });
    assert.equal(impersonatePubRes.status, 403);

    // 4c. Authenticated creator CAN publish their own client-signed listing (201)
    const legitPubRes = await fetch(`${base}/api/listings`, {
      method: 'POST',
      headers: authHeaders(novaSession.token),
      body: JSON.stringify({
        title: 'Legit Client-Signed Listing',
        description: 'Signed by authenticated creator',
        category: 'Wearables',
        priceCents: 1200,
        assetFormat: 'glb',
        encryptedBlobBase64: enc.blobBytes.toString('base64'),
        contentKeyBase64Url: enc.keyBase64Url,
        provenanceManifest: novaManifest,
      }),
    });
    assert.equal(legitPubRes.status, 201);

    // 5. Payouts: non-operator gets 403; operator succeeds but fastForwardDays is ignored
    const payoutBuyerRes = await fetch(`${base}/api/creators/payouts/run`, {
      method: 'POST',
      headers: authHeaders(mayaSession.token),
      body: JSON.stringify({ fastForwardDays: 10 }),
    });
    assert.equal(payoutBuyerRes.status, 403);

    const payoutOpRes = await fetch(`${base}/api/creators/payouts/run`, {
      method: 'POST',
      headers: authHeaders(operatorSession.token),
      body: JSON.stringify({ fastForwardDays: 10 }),
    });
    assert.equal(payoutOpRes.status, 200);
    const payoutOpBody = await payoutOpRes.json();
    assert.equal(payoutOpBody.executed.length, 0, 'fastForwardDays must be ignored so escrow is not bypassed');

    // 6. World host verification requires explicit presenterDid matching receipt.buyerDid
    const whMissingPresenter = await fetch(`${base}/api/world/verify`, {
      method: 'POST',
      headers: authHeaders(worldHostSession.token),
      body: JSON.stringify({ licenseId: mayaLicenseId }),
    });
    assert.equal(whMissingPresenter.status, 400);

    const whWrongPresenter = await fetch(`${base}/api/world/verify`, {
      method: 'POST',
      headers: authHeaders(worldHostSession.token),
      body: JSON.stringify({ licenseId: mayaLicenseId, presenterDid: actors.friendDevon.did }),
    });
    assert.equal(whWrongPresenter.status, 200);
    const whWrongBody = await whWrongPresenter.json();
    assert.equal(whWrongBody.decryptionKeyCheck.allowed, false);
    assert.equal(whWrongBody.decryptionKeyCheck.code, 'DID_OWNERSHIP_MISMATCH');
    assert.equal(whWrongBody.decryptionKeyCheck.decryptionKey, null);

    const whValidPresenter = await fetch(`${base}/api/world/verify`, {
      method: 'POST',
      headers: authHeaders(worldHostSession.token),
      body: JSON.stringify({ licenseId: mayaLicenseId, presenterDid: actors.buyerMaya.did }),
    });
    assert.equal(whValidPresenter.status, 200);
    const whValidBody = await whValidPresenter.json();
    assert.equal(whValidBody.decryptionKeyCheck.allowed, true);
    assert.ok(whValidBody.decryptionKeyCheck.decryptionKey?.keyBase64Url);

    // 7. Payment processor HMAC webhook authorizes chargeback; buyer token gets 403
    const webhookBuyerRes = await fetch(`${base}/api/webhooks/chargeback`, {
      method: 'POST',
      headers: authHeaders(mayaSession.token),
      body: JSON.stringify({ licenseId: mayaLicenseId }),
    });
    assert.equal(webhookBuyerRes.status, 403);

    const webhookPayload = JSON.stringify({
      licenseId: mayaLicenseId,
      notes: 'Issuer dispute confirmed',
    });
    const webhookSig = hub.authService.signWebhookPayload(webhookPayload);
    const webhookOkRes = await fetch(`${base}/api/webhooks/chargeback`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'X-Payment-Webhook-Signature': webhookSig,
      },
      body: webhookPayload,
    });
    assert.equal(webhookOkRes.status, 200);
    const webhookOkBody = await webhookOkRes.json();
    assert.equal(webhookOkBody.revocationEntry.reason, 'chargeback');
    assert.equal(webhookOkBody.revocationEntry.licenseId, mayaLicenseId);
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

test('HTTP API listing lifecycle: PATCH edits, unlist 409 guards, POST/GET versions, versioned redelivery & cross-version CRL revocation', async () => {
  const { server, hub, actors } = createHubServer(undefined, { allowSandboxSigning: true });
  const target = hub.catalogService
    .searchListings()
    .find((l) => l.creatorDid === actors.creatorNova.did && l.priceCents > 0);
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    // Unauthenticated PATCH / POST versions / includeUnlisted must return 401
    const unauthPatch = await fetch(`${base}/api/listings/${target.listingId}`, {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ title: 'No Auth' }),
    });
    assert.equal(unauthPatch.status, 401);

    const unauthVer = await fetch(`${base}/api/listings/${target.listingId}/versions`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ releaseNotes: 'No Auth' }),
    });
    assert.equal(unauthVer.status, 401);

    const unauthIncludeUnlisted = await fetch(`${base}/api/listings?includeUnlisted=true`);
    assert.equal(unauthIncludeUnlisted.status, 401);

    // Authenticate buyer, creator Nova, and creator Kestrel
    const buyerSession = await authenticateAs(base, actors.buyerMaya);
    const novaSession = await authenticateAs(base, actors.creatorNova);
    const kestrelSession = await authenticateAs(base, actors.creatorKestrel);

    // Buyer purchases v1
    await fetch(`${base}/api/cart/items`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ listingId: target.listingId }),
    });
    const checkoutRes = await fetch(`${base}/api/checkout`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ paymentMethodToken: 'pm_tok_visa_4242' }),
    });
    assert.equal(checkoutRes.status, 201);
    const { licenses } = await checkoutRes.json();
    const licenseId = licenses[0].licenseId;
    const v1Receipt = licenses[0].receipt;

    // 1. Unauthorized DID receives HTTP 403 on PATCH /api/listings/:id
    const forbiddenPatch = await fetch(`${base}/api/listings/${target.listingId}`, {
      method: 'PATCH',
      headers: authHeaders(kestrelSession.token),
      body: JSON.stringify({ title: 'Unauthorized Edit' }),
    });
    assert.equal(forbiddenPatch.status, 403);

    // 2. Owner edits metadata, price, permissions, and demo toggle via PATCH /api/listings/:id
    const editRes = await fetch(`${base}/api/listings/${target.listingId}`, {
      method: 'PATCH',
      headers: authHeaders(novaSession.token),
      body: JSON.stringify({
        title: 'Solstice Holo-Visor (Edition 2)',
        description: 'Refined fit and shaders',
        category: 'Wearables',
        maturityRating: 'Moderate',
        priceCents: 1999,
        permissions: { copy: true, modify: false, transfer: false },
        demoEnabled: true,
      }),
    });
    assert.equal(editRes.status, 200);
    const editBody = await editRes.json();
    assert.equal(editBody.listing.title, 'Solstice Holo-Visor (Edition 2)');
    assert.equal(editBody.listing.priceCents, 1999);
    assert.equal(editBody.listing.maturityRating, 'Moderate');

    // 3. Unlisting hides from public GET /api/listings, blocks cart & demos with HTTP 409, keeps prior redelivery working
    const unlistRes = await fetch(`${base}/api/listings/${target.listingId}`, {
      method: 'PATCH',
      headers: authHeaders(novaSession.token),
      body: JSON.stringify({ status: 'unlisted' }),
    });
    assert.equal(unlistRes.status, 200);
    assert.equal((await unlistRes.json()).listing.status, 'unlisted');

    const publicListRes = await fetch(`${base}/api/listings`);
    const publicListBody = await publicListRes.json();
    assert.equal(publicListBody.listings.some((l) => l.listingId === target.listingId), false);

    // Creator can still see own unlisted listing via includeUnlisted=true
    const myListRes = await fetch(
      `${base}/api/listings?storefront=${encodeURIComponent(actors.creatorNova.did)}&includeUnlisted=true`,
      { headers: authHeaders(novaSession.token) },
    );
    assert.equal(myListRes.status, 200);
    assert.equal((await myListRes.json()).listings.some((l) => l.listingId === target.listingId), true);

    // Other creator cannot list Nova's unlisted items (403)
    const otherUnlistedRes = await fetch(
      `${base}/api/listings?storefront=${encodeURIComponent(actors.creatorNova.did)}&includeUnlisted=true`,
      { headers: authHeaders(kestrelSession.token) },
    );
    assert.equal(otherUnlistedRes.status, 403);

    // Cart add & demo session return HTTP 409 for unlisted listing
    const unlistedCartRes = await fetch(`${base}/api/cart/items`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ listingId: target.listingId }),
    });
    assert.equal(unlistedCartRes.status, 409);

    const unlistedDemoRes = await fetch(`${base}/api/demos/session`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ listingId: target.listingId }),
    });
    assert.equal(unlistedDemoRes.status, 409);

    // Prior buyer can still redeliver unlisted listing (200)
    const unlistedRedeliverRes = await fetch(`${base}/api/licenses/${licenseId}/redeliver`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({}),
    });
    assert.equal(unlistedRedeliverRes.status, 200);

    // 4. Publish version 2: reject raw unencrypted .glb (400) and invalid signature (400)
    const rawGlb = Buffer.concat([Buffer.from('glTF', 'ascii'), Buffer.from([2, 0, 0, 0, 1, 2, 3, 4])]);
    const rawManifest = createSignedProvenanceManifest({
      creatorIdentity: actors.creatorNova,
      assetHash: 'c'.repeat(64),
      assetFormat: 'glb',
      encryptedSizeBytes: rawGlb.length,
      title: 'Solstice Holo-Visor (Edition 2)',
      permissions: { copy: true, modify: false, transfer: false },
    });
    const rawUploadRes = await fetch(`${base}/api/listings/${target.listingId}/versions`, {
      method: 'POST',
      headers: authHeaders(novaSession.token),
      body: JSON.stringify({
        assetFormat: 'glb',
        encryptedBlobBase64: rawGlb.toString('base64'),
        contentKeyBase64Url: 'unused',
        provenanceManifest: rawManifest,
      }),
    });
    assert.equal(rawUploadRes.status, 400);

    const encV2 = encryptAssetBundle(Buffer.from('patched-mesh-v2-rigging-fix', 'utf8'));
    const badSigRes = await fetch(`${base}/api/listings/${target.listingId}/versions`, {
      method: 'POST',
      headers: authHeaders(novaSession.token),
      body: JSON.stringify({
        assetFormat: 'glb',
        encryptedBlobBase64: encV2.blobBytes.toString('base64'),
        contentKeyBase64Url: encV2.keyBase64Url,
        provenanceManifest: {
          schema: 'linkpoint.worlds/provenance/v1',
          creatorDid: actors.creatorNova.did,
          assetHash: encV2.blake3Hash,
          encrypted: true,
          signature: { alg: 'Ed25519', signerDid: actors.creatorNova.did, value: 'bad-sig' },
        },
      }),
    });
    assert.equal(badSigRes.status, 400);

    // Valid client-signed v2 upload succeeds (201)
    const v2Manifest = createSignedProvenanceManifest({
      creatorIdentity: actors.creatorNova,
      assetHash: encV2.blake3Hash,
      assetFormat: 'glb',
      encryptedSizeBytes: encV2.sizeBytes,
      title: 'Solstice Holo-Visor (Edition 2)',
      permissions: { copy: true, modify: false, transfer: false },
      wasmScriptId: 'wasm_visor_hud_v3',
    });
    const v2UploadRes = await fetch(`${base}/api/listings/${target.listingId}/versions`, {
      method: 'POST',
      headers: authHeaders(novaSession.token),
      body: JSON.stringify({
        assetFormat: 'glb',
        encryptedBlobBase64: encV2.blobBytes.toString('base64'),
        contentKeyBase64Url: encV2.keyBase64Url,
        provenanceManifest: v2Manifest,
        wasmScriptId: 'wasm_visor_hud_v3',
        releaseNotes: 'Patched rigging weights and HUD v3',
      }),
    });
    assert.equal(v2UploadRes.status, 201);
    const v2UploadBody = await v2UploadRes.json();
    assert.equal(v2UploadBody.listing.currentVersion, 2);
    assert.equal(v2UploadBody.version.version, 2);

    // Sandbox creator signing path also works when allowSandboxSigning is enabled (v3)
    const v3SandboxRes = await fetch(`${base}/api/listings/${target.listingId}/versions`, {
      method: 'POST',
      headers: authHeaders(novaSession.token),
      body: JSON.stringify({
        signWithSandboxCreatorDid: actors.creatorNova.did,
        rawMeshText: 'patched-mesh-v3-sandbox',
        wasmScriptId: 'wasm_visor_hud_v4',
        releaseNotes: 'Sandbox signed v3',
      }),
    });
    assert.equal(v3SandboxRes.status, 201);
    const v3Body = await v3SandboxRes.json();
    assert.equal(v3Body.listing.currentVersion, 3);

    // GET /api/listings/:id/versions accessible to prior buyer even while unlisted
    const versionsRes = await fetch(`${base}/api/listings/${target.listingId}/versions`, {
      headers: authHeaders(buyerSession.token),
    });
    assert.equal(versionsRes.status, 200);
    const versionsBody = await versionsRes.json();
    assert.equal(versionsBody.currentVersion, 3);
    assert.equal(versionsBody.versions.length, 3);

    // 5. Redeliver v2 explicitly and verify re-signed v1 receipt passes POST /api/world/verify
    const redeliverV2Res = await fetch(`${base}/api/licenses/${licenseId}/redeliver`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ version: 2 }),
    });
    assert.equal(redeliverV2Res.status, 200);
    const redeliverV2Body = await redeliverV2Res.json();
    assert.equal(redeliverV2Body.version, 2);
    assert.equal(redeliverV2Body.receiptReissued, true);
    assert.equal(redeliverV2Body.encryptedStream.blake3Hash, encV2.blake3Hash);
    const v2Receipt = redeliverV2Body.licenseReceipt;
    assert.equal(v2Receipt.assetHash, encV2.blake3Hash);
    assert.equal(v2Receipt.wasmScriptId, 'wasm_visor_hud_v3');

    const verifyV2Res = await fetch(`${base}/api/world/verify`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ licenseReceipt: v2Receipt, scriptId: 'wasm_visor_hud_v3' }),
    });
    assert.equal(verifyV2Res.status, 200);
    const verifyV2Body = await verifyV2Res.json();
    assert.equal(verifyV2Body.decryptionKeyCheck.allowed, true);
    assert.equal(verifyV2Body.remoteWasmCheck.executed, true);

    // 6. Refund revokes BOTH v1 and v2 receipts in POST /api/world/verify
    const refundRes = await fetch(`${base}/api/licenses/${licenseId}/refund`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ reason: 'refund' }),
    });
    assert.equal(refundRes.status, 200);

    for (const receipt of [v1Receipt, v2Receipt]) {
      const verifyRevoked = await fetch(`${base}/api/world/verify`, {
        method: 'POST',
        headers: authHeaders(buyerSession.token),
        body: JSON.stringify({ licenseReceipt: receipt }),
      });
      assert.equal(verifyRevoked.status, 200);
      const vrBody = await verifyRevoked.json();
      assert.equal(vrBody.decryptionKeyCheck.allowed, false);
      assert.equal(vrBody.decryptionKeyCheck.code, 'LICENSE_REVOKED');
      assert.equal(vrBody.remoteWasmCheck.executed, false);
      assert.equal(vrBody.remoteWasmCheck.code, 'LICENSE_REVOKED');
    }
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

test('HTTP API: catalog sort & price filters, $0.00 freebie publish, tokenless checkout, world verify, and refund rejection', async () => {
  const { server, actors } = createHubServer();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    const buyerSession = await authenticateAs(base, actors.buyerMaya);
    const creatorSession = await authenticateAs(base, actors.creatorNova);

    // 1. Sort & price filter query params on GET /api/listings
    const ascRes = await fetch(`${base}/api/listings?sort=price_asc`);
    assert.equal(ascRes.status, 200);
    const { listings: ascListings } = await ascRes.json();
    assert.equal(ascListings[0].priceCents, 0);
    for (let i = 1; i < ascListings.length; i++) {
      assert.ok(ascListings[i].priceCents >= ascListings[i - 1].priceCents);
    }

    const freeOnlyRes = await fetch(`${base}/api/listings?freeOnly=true`);
    assert.equal(freeOnlyRes.status, 200);
    const { listings: freeListings } = await freeOnlyRes.json();
    assert.ok(freeListings.length >= 1);
    assert.ok(freeListings.every((l) => l.priceCents === 0));

    const rangeRes = await fetch(`${base}/api/listings?minPriceCents=1500&maxPriceCents=2500&sort=price_desc`);
    assert.equal(rangeRes.status, 200);
    const { listings: rangeListings } = await rangeRes.json();
    assert.ok(rangeListings.length >= 1);
    assert.ok(rangeListings.every((l) => l.priceCents >= 1500 && l.priceCents <= 2500));

    // 2. Creator publishes a $0.00 freebie via POST /api/listings (and 25 cents is rejected with 400)
    const enc = encryptAssetBundle(Buffer.from('synthetic-mesh:api-freebie', 'utf8'));
    const manifest = createSignedProvenanceManifest({
      creatorIdentity: actors.creatorNova,
      assetHash: enc.blake3Hash,
      assetFormat: 'glb',
      encryptedSizeBytes: enc.sizeBytes,
      title: 'API Promo Freebie',
      permissions: { copy: true, modify: true, transfer: false },
    });

    const badPriceRes = await fetch(`${base}/api/listings`, {
      method: 'POST',
      headers: authHeaders(creatorSession.token),
      body: JSON.stringify({
        title: 'API Promo Freebie',
        description: 'Invalid 25c price',
        category: 'Wearables',
        priceCents: 25,
        assetFormat: 'glb',
        encryptedBlobBase64: enc.blobBytes.toString('base64'),
        contentKeyBase64Url: enc.keyBase64Url,
        provenanceManifest: manifest,
      }),
    });
    assert.equal(badPriceRes.status, 400);

    const pubFreeRes = await fetch(`${base}/api/listings`, {
      method: 'POST',
      headers: authHeaders(creatorSession.token),
      body: JSON.stringify({
        title: 'API Promo Freebie',
        description: 'Zero-cost starter wearable',
        category: 'Wearables',
        priceCents: 0,
        assetFormat: 'glb',
        encryptedBlobBase64: enc.blobBytes.toString('base64'),
        contentKeyBase64Url: enc.keyBase64Url,
        provenanceManifest: manifest,
      }),
    });
    assert.equal(pubFreeRes.status, 201);
    const { listing: publishedFreebie } = await pubFreeRes.json();
    assert.equal(publishedFreebie.priceCents, 0);
    assert.equal(publishedFreebie.feeBreakdown.platformFeeCents, 0);
    assert.equal(publishedFreebie.feeBreakdown.processorFeeCents, 0);
    assert.equal(publishedFreebie.feeBreakdown.creatorNetCents, 0);

    // 3. Add freebie to cart and checkout WITHOUT paymentMethodToken
    const addRes = await fetch(`${base}/api/cart/items`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ listingId: publishedFreebie.listingId }),
    });
    assert.equal(addRes.status, 200);

    const checkoutRes = await fetch(`${base}/api/checkout`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({}),
    });
    assert.equal(checkoutRes.status, 201);
    const checkoutBody = await checkoutRes.json();
    assert.equal(checkoutBody.order.totalCents, 0);
    assert.ok(checkoutBody.settlement.settlementRef.startsWith('free_'));
    const freeLicenseId = checkoutBody.licenses[0].licenseId;

    // 4. Freebie license passes POST /api/world/verify
    const verifyRes = await fetch(`${base}/api/world/verify`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ licenseId: freeLicenseId }),
    });
    assert.equal(verifyRes.status, 200);
    const verifyBody = await verifyRes.json();
    assert.equal(verifyBody.decryptionKeyCheck.allowed, true);
    assert.ok(verifyBody.decryptionKeyCheck.decryptionKey?.keyBase64Url);

    // 5. Refund request on $0.00 license is rejected with 400 FREE_LICENSE_NON_REFUNDABLE
    const refundRes = await fetch(`${base}/api/licenses/${freeLicenseId}/refund`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ reason: 'refund' }),
    });
    assert.equal(refundRes.status, 400);
    const refundBody = await refundRes.json();
    assert.equal(refundBody.code, 'FREE_LICENSE_NON_REFUNDABLE');
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

test('CRL HTTP sync: compact JSON, strong ETag, 304 Not Modified, signed delta sync, and single-pass /api/world/verify', async () => {
  const { server, hub, actors } = createHubServer();
  const listings = hub.catalogService.searchListings();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    const buyerSession = await authenticateAs(base, actors.buyerMaya);

    // 1. GET /api/revocations returns compact JSON with strong ETag
    const revRes0 = await fetch(`${base}/api/revocations`);
    assert.equal(revRes0.status, 200);
    const etag0 = revRes0.headers.get('etag');
    assert.ok(etag0 && etag0.startsWith('"') && etag0.endsWith('"'), `Expected strong ETag, got ${etag0}`);
    const revText0 = await revRes0.text();
    assert.equal(revText0.includes('\n  '), false, 'GET /api/revocations must return compact JSON');
    const revBody0 = JSON.parse(revText0);
    assert.equal(revBody0.revocationList.version, 0);
    assert.equal(verifyRevocationList(revBody0.revocationList, hub.hubIdentity.did).valid, true);

    // 2. If-None-Match with current ETag returns 304 Not Modified
    const notMod0 = await fetch(`${base}/api/revocations`, {
      headers: { 'If-None-Match': etag0 },
    });
    assert.equal(notMod0.status, 304);
    assert.equal(notMod0.headers.get('etag'), etag0);
    assert.equal(await notMod0.text(), '');

    // 3. Buy two licenses and refund one to advance CRL to version 1
    for (let i = 0; i < 2; i++) {
      await fetch(`${base}/api/cart/items`, {
        method: 'POST',
        headers: authHeaders(buyerSession.token),
        body: JSON.stringify({ listingId: listings[0].listingId }),
      });
    }
    const checkoutRes = await fetch(`${base}/api/checkout`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ paymentMethodToken: 'pm_tok_visa_4242' }),
    });
    assert.equal(checkoutRes.status, 201);
    const { licenses } = await checkoutRes.json();
    const [licToRefund, licActive] = licenses;

    const refundRes = await fetch(`${base}/api/licenses/${licToRefund.licenseId}/refund`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ reason: 'refund' }),
    });
    assert.equal(refundRes.status, 200);

    // 4. Stale ETag now returns 200 with updated CRL and new ETag
    const revRes1 = await fetch(`${base}/api/revocations`, {
      headers: { 'If-None-Match': etag0 },
    });
    assert.equal(revRes1.status, 200);
    const etag1 = revRes1.headers.get('etag');
    assert.notEqual(etag1, etag0);
    const revText1 = await revRes1.text();
    assert.equal(revText1.includes('\n  '), false);

    // 5. Delta sync via ?sinceVersion=0 returns only the 1 new signed entry
    const deltaRes = await fetch(`${base}/api/revocations?sinceVersion=0`);
    assert.equal(deltaRes.status, 200);
    const deltaEtag = deltaRes.headers.get('etag');
    assert.ok(deltaEtag && deltaEtag.startsWith('"') && deltaEtag.endsWith('"'));
    const deltaText = await deltaRes.text();
    assert.equal(deltaText.includes('\n  '), false);
    const { revocationDelta } = JSON.parse(deltaText);
    assert.equal(revocationDelta.sinceVersion, 0);
    assert.equal(revocationDelta.version, 1);
    assert.equal(revocationDelta.entries.length, 1);
    assert.equal(revocationDelta.entries[0].licenseId, licToRefund.licenseId);
    assert.equal(verifyRevocationDelta(revocationDelta, hub.hubIdentity.did).valid, true);

    // Matching If-None-Match on delta returns 304 Not Modified
    const deltaNotMod = await fetch(`${base}/api/revocations?sinceVersion=0`, {
      headers: { 'If-None-Match': deltaEtag },
    });
    assert.equal(deltaNotMod.status, 304);

    // Invalid sinceVersion values return 400
    for (const badVal of ['-1', 'abc', '99']) {
      const badDelta = await fetch(`${base}/api/revocations?sinceVersion=${badVal}`);
      assert.equal(badDelta.status, 400, `Expected 400 for sinceVersion=${badVal}`);
    }

    // 6. POST /api/world/verify runs verifyLicenseAgainstCrl exactly once per request
    let verifyCalls = 0;
    const origVerify = hub.worldVerifier.verifyLicenseAgainstCrl.bind(hub.worldVerifier);
    hub.worldVerifier.verifyLicenseAgainstCrl = (...args) => {
      verifyCalls += 1;
      return origVerify(...args);
    };

    const verifyRes = await fetch(`${base}/api/world/verify`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ licenseId: licActive.licenseId }),
    });
    assert.equal(verifyRes.status, 200);
    const verifyBody = await verifyRes.json();
    assert.equal(verifyBody.decryptionKeyCheck.allowed, true);
    assert.equal(verifyBody.remoteWasmCheck.executed, true);
    assert.equal(verifyCalls, 1, 'POST /api/world/verify must verify license and CRL exactly once');
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

test('HTTP API: FREEBIE_ALREADY_CLAIMED returns structured details without raw DID/listingId and EMPTY_CART omits details', async () => {
  const { server, hub, actors } = createHubServer();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    const buyerSession = await authenticateAs(base, actors.buyerMaya);
    const freebie = hub.catalogService.searchListings({ freeOnly: true })[0];
    const paidListing = hub.catalogService.searchListings().find((l) => l.priceCents > 0);
    assert.ok(freebie && paidListing);

    // 1. Empty cart checkout returns 400 EMPTY_CART with { error, code } and no details key
    const emptyRes = await fetch(`${base}/api/checkout`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({}),
    });
    assert.equal(emptyRes.status, 400);
    const emptyBody = await emptyRes.json();
    assert.equal(emptyBody.code, 'EMPTY_CART');
    assert.equal('details' in emptyBody, false);

    // 2. Claim freebie once
    await fetch(`${base}/api/cart/items`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ listingId: freebie.listingId }),
    });
    const firstClaim = await fetch(`${base}/api/checkout`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({}),
    });
    assert.equal(firstClaim.status, 201);

    // 3. Mixed cart with paid item + duplicate freebie fails with 409 FREEBIE_ALREADY_CLAIMED without charging
    await fetch(`${base}/api/cart/items`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ listingId: paidListing.listingId }),
    });
    const dupAddRes = await fetch(`${base}/api/cart/items`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ listingId: freebie.listingId }),
    });
    const { cart: mixedCart } = await dupAddRes.json();
    const conflictItem = mixedCart.items.find((i) => i.listingId === freebie.listingId);
    assert.ok(conflictItem);

    const chargesBefore = hub.paymentGateway.charges.size;
    const dupCheckoutRes = await fetch(`${base}/api/checkout`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ paymentMethodToken: 'pm_tok_visa_4242' }),
    });
    assert.equal(dupCheckoutRes.status, 409);
    assert.equal(hub.paymentGateway.charges.size, chargesBefore, 'Must not charge payment gateway on conflict');
    const dupBody = await dupCheckoutRes.json();
    assert.equal(dupBody.code, 'FREEBIE_ALREADY_CLAIMED');
    assert.ok(dupBody.error.includes(freebie.title));
    assert.equal(dupBody.error.includes('did:key'), false);
    assert.equal(dupBody.error.includes(freebie.listingId), false);
    assert.deepEqual(dupBody.details, {
      listingId: freebie.listingId,
      listingTitle: freebie.title,
      cartItemId: conflictItem.cartItemId,
      isGift: false,
    });
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

test('HTTP API: public GET /api/listings/:id returns enriched listing with reviews, 404 for unknown, and guards unlisted', async () => {
  const { server, actors, hub } = createHubServer();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    const allListings = hub.catalogService.searchListings();
    const target = allListings.find((l) => l.reviews.length > 0);
    assert.ok(target, 'Expected a seeded listing with reviews');

    // 1. Public unauthenticated GET /api/listings/:id returns 200 with seeded reviews
    const getRes = await fetch(`${base}/api/listings/${target.listingId}`);
    assert.equal(getRes.status, 200);
    const { listing } = await getRes.json();
    assert.equal(listing.listingId, target.listingId);
    assert.equal(listing.title, target.title);
    assert.ok(Array.isArray(listing.reviews) && listing.reviews.length >= 1);
    assert.equal(listing.reviews[0].buyerName, 'Devon');
    assert.equal(listing.reviews[0].verifiedPurchase, true);

    // 2. Non-existent listing returns 404 LISTING_NOT_FOUND
    const notFoundRes = await fetch(`${base}/api/listings/lst_does_not_exist`);
    assert.equal(notFoundRes.status, 404);
    const notFoundBody = await notFoundRes.json();
    assert.equal(notFoundBody.code, 'LISTING_NOT_FOUND');

    // 3. Submitting a review is reflected by GET /api/listings/:id
    const buyerSession = await authenticateAs(base, actors.buyerMaya);
    const postRevRes = await fetch(`${base}/api/listings/${target.listingId}/reviews`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({
        rating: 4,
        comment: 'Looks great in the storefront preview.',
        buyerName: 'Maya Explorer',
      }),
    });
    assert.equal(postRevRes.status, 201);
    const { review } = await postRevRes.json();
    assert.equal(review.verifiedPurchase, false);

    const updatedRes = await fetch(`${base}/api/listings/${target.listingId}`);
    assert.equal(updatedRes.status, 200);
    const updatedBody = await updatedRes.json();
    assert.equal(updatedBody.listing.reviewCount, listing.reviewCount + 1);
    assert.equal(updatedBody.listing.reviews[0].reviewId, review.reviewId);

    // 4. Unlisted listing requires creator/operator/prior-buyer auth
    const creatorSession = await authenticateAs(base, actors.creatorNova);
    const novaListing = allListings.find((l) => l.creatorDid === actors.creatorNova.did);
    assert.ok(novaListing);

    const unlistRes = await fetch(`${base}/api/listings/${novaListing.listingId}`, {
      method: 'PATCH',
      headers: authHeaders(creatorSession.token),
      body: JSON.stringify({ status: 'unlisted' }),
    });
    assert.equal(unlistRes.status, 200);

    const unauthUnlisted = await fetch(`${base}/api/listings/${novaListing.listingId}`);
    assert.equal(unauthUnlisted.status, 401);

    const otherUserUnlisted = await fetch(`${base}/api/listings/${novaListing.listingId}`, {
      headers: authHeaders(buyerSession.token),
    });
    assert.equal(otherUserUnlisted.status, 403);

    const creatorUnlisted = await fetch(`${base}/api/listings/${novaListing.listingId}`, {
      headers: authHeaders(creatorSession.token),
    });
    assert.equal(creatorUnlisted.status, 200);
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

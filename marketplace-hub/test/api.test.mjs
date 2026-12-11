import test from 'node:test';
import assert from 'node:assert/strict';
import { createHubServer } from '../src/server.mjs';

test('HTTP API end-to-end flow: catalog -> demo -> cart -> checkout -> offline redelivery -> refund -> CRL world block', async () => {
  const { server, actors } = createHubServer();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    // 1. Catalog search
    const catRes = await fetch(`${base}/api/listings?category=Wearables&copy=true`);
    assert.equal(catRes.status, 200);
    const { listings } = await catRes.json();
    assert.ok(listings.length >= 1);
    const target = listings[0];

    // 2. RAM-only demo session
    const demoRes = await fetch(`${base}/api/demos/session`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ listingId: target.listingId, viewerDid: actors.buyerMaya.did }),
    });
    assert.equal(demoRes.status, 200);
    assert.equal(demoRes.headers.get('x-storage-policy'), 'volatile-ram-only');
    assert.equal(demoRes.headers.get('x-allow-disk-persistence'), 'false');

    // 3. Add to cart & reject raw card data on checkout
    await fetch(`${base}/api/cart/items`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ buyerDid: actors.buyerMaya.did, listingId: target.listingId }),
    });

    const badCardRes = await fetch(`${base}/api/checkout`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        buyerDid: actors.buyerMaya.did,
        paymentMethodToken: 'pm_tok_visa_4242',
        cardNumber: '4242424242424242',
      }),
    });
    assert.equal(badCardRes.status, 400);

    // 4. Valid tokenized checkout
    const checkoutRes = await fetch(`${base}/api/checkout`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        buyerDid: actors.buyerMaya.did,
        paymentMethodToken: 'pm_tok_visa_4242',
      }),
    });
    assert.equal(checkoutRes.status, 201);
    const { licenses } = await checkoutRes.json();
    const licenseId = licenses[0].licenseId;

    // 5. Toggle creator node offline & trigger self-service redelivery
    await fetch(`${base}/api/creators/node-status`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ creatorDid: target.creatorDid, online: false }),
    });
    const redelRes = await fetch(`${base}/api/licenses/${licenseId}/redeliver`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ requesterDid: actors.buyerMaya.did }),
    });
    assert.equal(redelRes.status, 200);
    const redelBody = await redelRes.json();
    assert.equal(redelBody.creatorNodeOnline, false);
    assert.equal(redelBody.encryptedStream.encrypted, true);

    // 6. Verify license works in federated world before refund
    const verifyBefore = await fetch(`${base}/api/world/verify`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ licenseId }),
    });
    const vbBody = await verifyBefore.json();
    assert.equal(vbBody.decryptionKeyCheck.allowed, true);
    assert.equal(vbBody.remoteWasmCheck.executed, true);

    // 7. Process refund and verify CRL blocks decryption & remote WASM
    const refundRes = await fetch(`${base}/api/licenses/${licenseId}/refund`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ requesterDid: actors.buyerMaya.did }),
    });
    assert.equal(refundRes.status, 200);

    const verifyAfter = await fetch(`${base}/api/world/verify`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ licenseId }),
    });
    const vaBody = await verifyAfter.json();
    assert.equal(vaBody.decryptionKeyCheck.allowed, false);
    assert.equal(vaBody.decryptionKeyCheck.code, 'LICENSE_REVOKED');
    assert.equal(vaBody.remoteWasmCheck.executed, false);
    assert.equal(vaBody.remoteWasmCheck.code, 'LICENSE_REVOKED');
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

import test from 'node:test';
import assert from 'node:assert/strict';
import vm from 'node:vm';
import { createSeededHub } from '../src/hub.mjs';
import { createHubServer } from '../src/server.mjs';
import { generateDidIdentity, signObject } from '../src/crypto/did.mjs';
import { verifyLicenseReceipt } from '../src/schemas/openSchemas.mjs';
import { MAX_GIFT_MESSAGE_LENGTH } from '../src/services/checkoutService.mjs';
import { blake3Hex } from '../src/crypto/blake3.mjs';
import { createTabsController } from '../src/public/components/tabs.js';
import { renderListPreservingFocus } from '../src/public/components/list-focus.js';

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

test('CheckoutService wishlist: per-DID isolation, deduplication, unlisted handling, and removal', () => {
  const { hub, actors, listings } = createSeededHub();
  const [listing1, listing2] = listings;

  // Initially empty
  assert.equal(hub.checkoutService.getWishlist(actors.buyerMaya.did).itemCount, 0);

  // Save listing1 for Maya and deduplicate repeated saves
  const w1 = hub.checkoutService.addToWishlist({
    buyerDid: actors.buyerMaya.did,
    listingId: listing1.listingId,
  });
  assert.equal(w1.itemCount, 1);
  assert.equal(w1.items[0].listingId, listing1.listingId);
  assert.equal(w1.items[0].unlisted, false);

  const w1Dup = hub.checkoutService.addToWishlist({
    buyerDid: actors.buyerMaya.did,
    listingId: listing1.listingId,
  });
  assert.equal(w1Dup.itemCount, 1, 'Repeated save must not create duplicate wishlist entries');

  // Per-DID isolation: Devon has an empty wishlist
  assert.equal(hub.checkoutService.getWishlist(actors.friendDevon.did).itemCount, 0);

  // Creator unlists listing1 -> wishlist reflects unlisted=true and allows removal
  hub.catalogService.updateListing({
    listingId: listing1.listingId,
    requesterDid: actors.creatorNova.did,
    status: 'unlisted',
  });
  const wUnlisted = hub.checkoutService.getWishlist(actors.buyerMaya.did);
  assert.equal(wUnlisted.itemCount, 1);
  assert.equal(wUnlisted.items[0].status, 'unlisted');
  assert.equal(wUnlisted.items[0].unlisted, true);

  // Newly saving an unlisted listing for another buyer fails with LISTING_UNLISTED
  assert.throws(
    () =>
      hub.checkoutService.addToWishlist({
        buyerDid: actors.friendDevon.did,
        listingId: listing1.listingId,
      }),
    (err) => err.code === 'LISTING_UNLISTED',
  );

  // Removing the unlisted listing succeeds
  const wRemoved = hub.checkoutService.removeFromWishlist({
    buyerDid: actors.buyerMaya.did,
    listingId: listing1.listingId,
  });
  assert.equal(wRemoved.itemCount, 0);

  // Unknown listing fails with LISTING_NOT_FOUND
  assert.throws(
    () =>
      hub.checkoutService.addToWishlist({
        buyerDid: actors.buyerMaya.did,
        listingId: 'lst_nonexistent',
      }),
    (err) => err.code === 'LISTING_NOT_FOUND',
  );

  // Valid second listing still saves cleanly
  const w2 = hub.checkoutService.addToWishlist({
    buyerDid: actors.buyerMaya.did,
    listingId: listing2.listingId,
  });
  assert.equal(w2.itemCount, 1);
  assert.equal(w2.items[0].listingId, listing2.listingId);
});

test('CheckoutService custom DID gifting: validates giftToDid and giftMessage without altering signed receipt schema', () => {
  const { hub, actors, listings } = createSeededHub();
  const customRecipient = generateDidIdentity('Custom Friend');
  const listing = listings[0];

  // Malformed recipient DID rejected with INVALID_GIFT_DID
  assert.throws(
    () =>
      hub.checkoutService.addToCart({
        buyerDid: actors.buyerMaya.did,
        listingId: listing.listingId,
        giftToDid: 'not-a-valid-did',
        giftMessage: 'Happy birthday!',
      }),
    (err) => err.code === 'INVALID_GIFT_DID',
  );

  // Oversized gift note (>280 chars) rejected with INVALID_GIFT_MESSAGE
  assert.throws(
    () =>
      hub.checkoutService.addToCart({
        buyerDid: actors.buyerMaya.did,
        listingId: listing.listingId,
        giftToDid: customRecipient.did,
        giftMessage: 'a'.repeat(MAX_GIFT_MESSAGE_LENGTH + 1),
      }),
    (err) => err.code === 'INVALID_GIFT_MESSAGE' && err.statusCode === 400,
  );

  // Non-string gift note rejected
  assert.throws(
    () =>
      hub.checkoutService.addToCart({
        buyerDid: actors.buyerMaya.did,
        listingId: listing.listingId,
        giftToDid: customRecipient.did,
        giftMessage: 12345,
      }),
    (err) => err.code === 'INVALID_GIFT_MESSAGE' && err.statusCode === 400,
  );

  // Valid custom did:key and trimmed gift note (exact 280 chars allowed)
  const note = `  Happy Birthday! ${'★'.repeat(20)}  `;
  const cart = hub.checkoutService.addToCart({
    buyerDid: actors.buyerMaya.did,
    listingId: listing.listingId,
    giftToDid: `  ${customRecipient.did}  `,
    giftMessage: note,
  });
  assert.equal(cart.items.length, 1);
  assert.equal(cart.items[0].giftToDid, customRecipient.did);
  assert.equal(cart.items[0].recipientDid, customRecipient.did);
  assert.equal(cart.items[0].giftMessage, note.trim());

  // Checkout mints license with giftMessage on license record, NOT in signed receipt payload
  const { licenses } = hub.checkoutService.checkoutCart({
    buyerDid: actors.buyerMaya.did,
    paymentMethodToken: 'pm_tok_visa_4242',
  });
  assert.equal(licenses.length, 1);
  const lic = licenses[0];
  assert.equal(lic.isGift, true);
  assert.equal(lic.buyerDid, customRecipient.did);
  assert.equal(lic.purchaserDid, actors.buyerMaya.did);
  assert.equal(lic.giftMessage, note.trim());

  // Signed receipt must remain backward-compatible (no giftMessage field) and verify offline
  assert.equal('giftMessage' in lic.receipt, false, 'Signed receipt payload must not include giftMessage');
  const receiptCheck = verifyLicenseReceipt(lic.receipt, hub.hubIdentity.did);
  assert.equal(receiptCheck.valid, true);

  // Recipient inventory shows the gift with giftMessage
  const recipientInv = hub.checkoutService.getInventoryForDid(customRecipient.did);
  assert.equal(recipientInv.length, 1);
  assert.equal(recipientInv[0].isGift, true);
  assert.equal(recipientInv[0].purchaserDid, actors.buyerMaya.did);
  assert.equal(recipientInv[0].giftMessage, note.trim());
});

test('HTTP API: authenticated wishlist routes, DID guards, and custom DID gift notes end-to-end', async () => {
  const { server, hub, actors } = createHubServer();
  const listings = hub.catalogService.searchListings();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    const listing = listings[0];

    // 1. Unauthenticated wishlist requests return 401
    for (const [method, urlPath, body] of [
      ['GET', '/api/wishlist', null],
      ['POST', '/api/wishlist/items', { listingId: listing.listingId }],
      ['DELETE', `/api/wishlist/items/${listing.listingId}`, null],
    ]) {
      const res = await fetch(`${base}${urlPath}`, {
        method,
        headers: body ? { 'Content-Type': 'application/json' } : undefined,
        body: body ? JSON.stringify(body) : undefined,
      });
      assert.equal(res.status, 401, `Expected 401 for unauthenticated ${method} ${urlPath}`);
    }

    const buyerSession = await authenticateAs(base, actors.buyerMaya);
    const customFriend = generateDidIdentity('External Resident');
    const customFriendSession = await authenticateAs(base, customFriend);

    // 2. DID mismatch guard returns 403
    const mismatchGet = await fetch(
      `${base}/api/wishlist?buyerDid=${encodeURIComponent(actors.friendDevon.did)}`,
      { headers: authHeaders(buyerSession.token) },
    );
    assert.equal(mismatchGet.status, 403);

    const mismatchPost = await fetch(`${base}/api/wishlist/items`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({
        buyerDid: actors.friendDevon.did,
        listingId: listing.listingId,
      }),
    });
    assert.equal(mismatchPost.status, 403);

    // 3. Save item to wishlist, verify dedup and GET persistence
    const saveRes1 = await fetch(`${base}/api/wishlist/items`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ listingId: listing.listingId }),
    });
    assert.equal(saveRes1.status, 200);
    const saveData1 = await saveRes1.json();
    assert.equal(saveData1.wishlist.itemCount, 1);

    const saveRes2 = await fetch(`${base}/api/wishlist/items`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ listingId: listing.listingId }),
    });
    assert.equal(saveRes2.status, 200);
    const saveData2 = await saveRes2.json();
    assert.equal(saveData2.wishlist.itemCount, 1);

    const getWishlistRes = await fetch(`${base}/api/wishlist`, {
      headers: authHeaders(buyerSession.token),
    });
    assert.equal(getWishlistRes.status, 200);
    const getWishlistData = await getWishlistRes.json();
    assert.equal(getWishlistData.wishlist.itemCount, 1);
    assert.equal(getWishlistData.wishlist.items[0].listingId, listing.listingId);

    // 4. Delete from wishlist
    const delRes = await fetch(
      `${base}/api/wishlist/items/${encodeURIComponent(listing.listingId)}`,
      {
        method: 'DELETE',
        headers: authHeaders(buyerSession.token),
      },
    );
    assert.equal(delRes.status, 200);
    const delData = await delRes.json();
    assert.equal(delData.wishlist.itemCount, 0);

    // 5. Reject malformed giftToDid (400 INVALID_GIFT_DID)
    const badDidRes = await fetch(`${base}/api/cart/items`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({
        listingId: listing.listingId,
        giftToDid: 'did:key:invalid',
        giftMessage: 'Enjoy!',
      }),
    });
    assert.equal(badDidRes.status, 400);
    const badDidBody = await badDidRes.json();
    assert.equal(badDidBody.code, 'INVALID_GIFT_DID');

    // 6. Reject oversized giftMessage (400 INVALID_GIFT_MESSAGE)
    const longNoteRes = await fetch(`${base}/api/cart/items`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({
        listingId: listing.listingId,
        giftToDid: customFriend.did,
        giftMessage: 'x'.repeat(281),
      }),
    });
    assert.equal(longNoteRes.status, 400);
    const longNoteBody = await longNoteRes.json();
    assert.equal(longNoteBody.code, 'INVALID_GIFT_MESSAGE');

    // 7. Add custom DID gift with personal note, checkout, and verify recipient inventory
    const giftNote = 'Happy Birthday from Maya! Hope you enjoy this visor.';
    const addGiftRes = await fetch(`${base}/api/cart/items`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({
        listingId: listing.listingId,
        giftToDid: customFriend.did,
        giftMessage: `  ${giftNote}  `,
      }),
    });
    assert.equal(addGiftRes.status, 200);
    const addGiftBody = await addGiftRes.json();
    assert.equal(addGiftBody.cart.items[0].giftToDid, customFriend.did);
    assert.equal(addGiftBody.cart.items[0].giftMessage, giftNote);

    const checkoutRes = await fetch(`${base}/api/checkout`, {
      method: 'POST',
      headers: authHeaders(buyerSession.token),
      body: JSON.stringify({ paymentMethodToken: 'pm_tok_visa_4242' }),
    });
    assert.equal(checkoutRes.status, 201);

    const recipientOrdersRes = await fetch(`${base}/api/orders`, {
      headers: authHeaders(customFriendSession.token),
    });
    assert.equal(recipientOrdersRes.status, 200);
    const recipientOrders = await recipientOrdersRes.json();
    assert.equal(recipientOrders.inventory.length, 1);
    assert.equal(recipientOrders.inventory[0].isGift, true);
    assert.equal(recipientOrders.inventory[0].purchaserDid, actors.buyerMaya.did);
    assert.equal(recipientOrders.inventory[0].giftMessage, giftNote);
    assert.equal('giftMessage' in recipientOrders.inventory[0].receipt, false);
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

test('Security: gift notes with HTML payloads render strictly as plain text in cart and inventory', async () => {
  const { server, hub } = createHubServer();
  const listings = hub.catalogService.searchListings();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  const NOTE_CANARY = 'Enjoy <img src=x onerror=alert(1)> & <script>evil()</script>!';

  try {
    const appJsRes = await fetch(`${base}/app.js`);
    const appJsSource = (await appJsRes.text())
      .replace(/^import\s+.*?;\s*$/gm, '')
      .replace(/^export\s+/gm, '');

    const escapeText = (s) =>
      String(s).replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;');

    class TextNode {
      constructor(data) {
        this.nodeType = 3;
        this.data = String(data);
      }
      get textContent() { return this.data; }
      set textContent(v) { this.data = String(v); }
      serialize() { return escapeText(this.data); }
    }

    class ElementNode {
      constructor(tagName, id = '') {
        this.nodeType = 1;
        this.tagName = tagName.toUpperCase();
        this.id = id;
        this.className = '';
        this.children = [];
        this.style = {};
        this.value = '';
        this.checked = false;
        this.disabled = false;
        this.attrs = Object.create(null);
        this.dataset = Object.create(null);
        this.classList = { add() {}, remove() {}, toggle() {} };
      }
      get firstChild() { return this.children[0] || null; }
      appendChild(child) { this.children.push(child); return child; }
      removeChild(child) {
        const i = this.children.indexOf(child);
        if (i >= 0) this.children.splice(i, 1);
        return child;
      }
      get textContent() { return this.children.map((c) => c.textContent).join(''); }
      set textContent(v) { this.children = [new TextNode(v)]; }
      get innerHTML() { return this.children.map((c) => c.serialize()).join(''); }
      set innerHTML(_v) { throw new Error('innerHTML forbidden'); }
      setAttribute(k, v) { this.attrs[k] = String(v); }
      getAttribute(k) { return this.attrs[k] ?? null; }
      removeAttribute(k) { delete this.attrs[k]; }
      addEventListener() {}
      querySelectorAll() { return []; }
      focus() {}
      serialize() {
        const t = this.tagName.toLowerCase();
        return `<${t}>${this.innerHTML}</${t}>`;
      }
    }

    const elementsById = new Map();
    const reg = (id, tag = 'div', props = {}) => {
      const node = Object.assign(new ElementNode(tag, id), props);
      elementsById.set(id, node);
      return node;
    };
    for (const id of [
      'toast', 'activeBuyerName', 'roleBuyerBtn', 'roleCreatorBtn', 'buyerTabs', 'creatorTabs',
      'devInspectorToggle', 'closeDevInspectorBtn', 'devInspectorDrawer', 'filterStorefront',
      'pubCreatorDid', 'ledgerCreatorSelect', 'searchQuery', 'filterCategory', 'filterMaturity',
      'filterSort', 'filterMinPrice', 'filterMaxPrice', 'filterFreeOnly', 'filterCopy',
      'filterModify', 'filterTransfer', 'filterDemo', 'catalogGrid', 'wishlistCountBadge',
      'wishlistGrid', 'cartCountBadge', 'cartItemsList', 'checkoutTotals', 'paymentMethodField',
      'paymentMethodSelect', 'checkoutBtn', 'checkoutResult', 'inventoryList', 'redeliveryOutput',
      'publishForm', 'pubPrice', 'liveFeeSplit', 'demoModal', 'toggleDemoAnimBtn', 'closeDemoBtn',
      'demoBuyNowBtn', 'giftModal', 'giftModalItemSummary', 'closeGiftBtn', 'cancelGiftBtn',
      'giftForm', 'giftRecipientSelect', 'giftCustomDidField', 'giftCustomDidInput',
      'giftMessageInput', 'giftMessageCounter', 'giftModalError', 'devTestCheckoutBtn',
      'runPayoutBtn', 'runVerifyBtn',
    ]) {
      reg(id);
    }
    elementsById.get('paymentMethodSelect').value = 'visa_4242';
    elementsById.get('filterCategory').value = 'All';
    elementsById.get('filterMaturity').value = 'All';
    elementsById.get('filterSort').value = 'relevance';

    const document = {
      getElementById: (id) => elementsById.get(id) || null,
      querySelectorAll: () => [],
      createElement: (tag) => new ElementNode(tag),
      createTextNode: (text) => new TextNode(text),
      addEventListener: () => {},
    };

    const context = vm.createContext({
      document,
      window: { location: { search: '' } },
      HTMLElement: class HTMLElement {},
      fetch: (url, opts) => fetch(url.startsWith('http') ? url : `${base}${url}`, opts),
      blake3Hex,
      createTabsController,
      renderListPreservingFocus,
      announceStatus: () => {},
      announceAlert: () => {},
      AbortController,
      crypto: globalThis.crypto,
      btoa: globalThis.btoa,
      TextEncoder,
      Uint8Array,
      BigInt,
      URLSearchParams,
      Date,
      Math,
      Number,
      String,
      JSON,
      Promise,
      setTimeout,
      clearTimeout,
      requestAnimationFrame: () => 0,
      cancelAnimationFrame: () => {},
    });

    const runnableSource = appJsSource.replace(
      /if \(typeof document !== 'undefined'\)\s*\{\s*init\(\);\s*\}/,
      'globalThis.__app = { init, addToCart, handleBuyerCheckout, loadOrders };',
    );
    vm.runInContext(runnableSource, context);
    const app = context.__app;
    await app.init();

    const customFriend = generateDidIdentity('XSS Test Friend');
    const res = await app.addToCart(listings[0].listingId, customFriend.did, 'Friend', NOTE_CANARY);
    assert.equal(res.ok, true);

    const cartHtml = elementsById.get('cartItemsList').innerHTML;
    assert.equal(cartHtml.includes('<img src=x'), false);
    assert.equal(cartHtml.includes('<script>'), false);
    assert.ok(elementsById.get('cartItemsList').textContent.includes(NOTE_CANARY));

    await app.handleBuyerCheckout();
    const invHtml = elementsById.get('inventoryList').innerHTML;
    assert.equal(invHtml.includes('<img src=x'), false);
    assert.equal(invHtml.includes('<script>'), false);
    assert.ok(elementsById.get('inventoryList').textContent.includes(NOTE_CANARY));
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

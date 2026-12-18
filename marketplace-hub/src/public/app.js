import { blake3Hex } from '/crypto/blake3.mjs';
import { announceStatus, announceAlert } from '/announcer.js';

const BASE58_ALPHABET = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';

function base58Encode(bytes) {
  let num = 0n;
  for (const b of bytes) {
    num = (num << 8n) + BigInt(b);
  }
  let encoded = '';
  while (num > 0n) {
    const rem = num % 58n;
    num = num / 58n;
    encoded = BASE58_ALPHABET[Number(rem)] + encoded;
  }
  for (const b of bytes) {
    if (b === 0) encoded = '1' + encoded;
    else break;
  }
  return encoded || '1';
}

function bytesToBase64(bytes) {
  let binary = '';
  for (const b of bytes) binary += String.fromCharCode(b);
  return btoa(binary);
}

function bytesToBase64Url(bytes) {
  return bytesToBase64(bytes).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '');
}

function canonicalJson(value) {
  if (value === null || typeof value !== 'object') {
    return JSON.stringify(value);
  }
  if (Array.isArray(value)) {
    return '[' + value.map((item) => canonicalJson(item)).join(',') + ']';
  }
  const keys = Object.keys(value)
    .filter((k) => value[k] !== undefined)
    .sort();
  return '{' + keys.map((k) => `${JSON.stringify(k)}:${canonicalJson(value[k])}`).join(',') + '}';
}

async function generateBrowserDidIdentity() {
  const keyPair = await crypto.subtle.generateKey('Ed25519', true, ['sign', 'verify']);
  const rawPub = new Uint8Array(await crypto.subtle.exportKey('raw', keyPair.publicKey));
  const multicodec = new Uint8Array(2 + rawPub.length);
  multicodec[0] = 0xed;
  multicodec[1] = 0x01;
  multicodec.set(rawPub, 2);
  const did = `did:key:z${base58Encode(multicodec)}`;
  return { did, keyPair };
}

async function signObjectInBrowser(payload, identity) {
  const unsigned = { ...payload };
  delete unsigned.signature;
  const message = new TextEncoder().encode(canonicalJson(unsigned));
  const sigBuf = await crypto.subtle.sign('Ed25519', identity.keyPair.privateKey, message);
  return {
    ...unsigned,
    signature: {
      alg: 'Ed25519',
      signerDid: identity.did,
      value: bytesToBase64Url(new Uint8Array(sigBuf)),
    },
  };
}

async function encryptAssetInBrowser(rawBytes, aad = 'linkpoint-worlds-asset-v1') {
  const rawKey = crypto.getRandomValues(new Uint8Array(32));
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const aesKey = await crypto.subtle.importKey('raw', rawKey, { name: 'AES-GCM' }, false, ['encrypt']);
  const encryptedBuf = await crypto.subtle.encrypt(
    { name: 'AES-GCM', iv, additionalData: new TextEncoder().encode(aad), tagLength: 128 },
    aesKey,
    rawBytes,
  );
  const combined = new Uint8Array(encryptedBuf);
  const ciphertext = combined.subarray(0, combined.length - 16);
  const authTag = combined.subarray(combined.length - 16);

  // Wire envelope matches src/crypto/encryption.mjs: [version:1][iv:12][authTag:16][ciphertext:N]
  const blobBytes = new Uint8Array(1 + 12 + 16 + ciphertext.length);
  blobBytes[0] = 0x01;
  blobBytes.set(iv, 1);
  blobBytes.set(authTag, 13);
  blobBytes.set(ciphertext, 29);

  return {
    blobBytes,
    blake3Hash: blake3Hex(blobBytes),
    sizeBytes: blobBytes.length,
    keyBase64Url: bytesToBase64Url(rawKey),
    encryptedBlobBase64: bytesToBase64(blobBytes),
  };
}

const state = {
  bootstrap: null,
  identity: null,
  authToken: null,
  authRole: null,
  listings: [],
  myListings: [],
  lastCatalogCount: null,
  catalogRequestSeq: 0,
  cart: { items: [], totalCents: 0 },
  inventory: [],
  demoAnimId: null,
  demoAnimPaused: false,
  demoAnimAngle: 0,
  demoAccentColor: '#38bdf8',
  demoOpener: null,
  demoSkipFocusRestore: false,
  activeDemoListingId: null,
};

const fmtUsd = (cents) => `$${(cents / 100).toFixed(2)}`;
const shortDid = (did) => (did ? `${did.slice(0, 16)}…${did.slice(-8)}` : '—');
function escapeHtml(value) {
  return String(value ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

function renderCodeBlock(data, ariaLabel) {
  const text = typeof data === 'string' ? data : JSON.stringify(data, null, 2);
  return `<pre class="code-block" tabindex="0" role="region" aria-label="${escapeHtml(ariaLabel)}">${escapeHtml(text)}</pre>`;
}

async function api(path, options = {}) {
  const headers = {
    'Content-Type': 'application/json',
    ...(state.authToken ? { Authorization: `Bearer ${state.authToken}` } : {}),
    ...(options.headers || {}),
  };
  const res = await fetch(path, {
    ...options,
    headers,
  });
  const data = await res.json();
  if (!res.ok) {
    throw new Error(data.error || `HTTP ${res.status}`);
  }
  return data;
}

async function authenticateBrowserSession() {
  state.identity = await generateBrowserDidIdentity();
  const challenge = await api('/api/auth/challenge', {
    method: 'POST',
    body: JSON.stringify({ did: state.identity.did }),
  });
  const signedChallenge = await signObjectInBrowser(challenge, state.identity);
  const session = await api('/api/auth/verify', {
    method: 'POST',
    body: JSON.stringify({ signedChallenge }),
  });
  state.authToken = session.token;
  state.authRole = session.role;
}

function showToast(msg, isError = false, { announce = true } = {}) {
  const el = document.getElementById('toast');
  el.textContent = msg;
  el.style.borderColor = isError ? '#ef4444' : '#38bdf8';
  el.classList.remove('hidden');
  clearTimeout(el._timer);
  el._timer = setTimeout(() => el.classList.add('hidden'), 4200);
  if (announce) {
    if (isError) {
      announceAlert(msg);
    } else {
      announceStatus(msg);
    }
  }
}

function switchTab(tabId) {
  document.querySelectorAll('.tab').forEach((t) => {
    t.classList.toggle('active', t.dataset.tab === tabId);
  });
  document.querySelectorAll('.panel').forEach((p) => {
    p.classList.toggle('active', p.id === `tab-${tabId}`);
  });
  if (tabId === 'cart') loadCart();
  if (tabId === 'orders') loadOrders();
  if (tabId === 'creator') {
    loadCreatorPayouts();
    loadMyListings();
  }
  if (tabId === 'verifier') loadVerifierView();
}

async function init() {
  state.bootstrap = await api('/api/bootstrap');
  await authenticateBrowserSession();
  document.getElementById('activeBuyerDid').textContent = shortDid(state.identity.did);
  document.getElementById('crlHubDid').textContent = state.bootstrap.hubDid;

  // Populate storefront filter and authenticated creator selects
  const sfSelect = document.getElementById('filterStorefront');
  const pubSelect = document.getElementById('pubCreatorDid');
  const ledSelect = document.getElementById('ledgerCreatorSelect');
  for (const c of state.bootstrap.actors.creators) {
    sfSelect.insertAdjacentHTML('beforeend', `<option value="${c.slug}">${c.label}</option>`);
  }
  pubSelect.innerHTML = `<option value="${state.identity.did}">My Authenticated DID (${shortDid(state.identity.did)})</option>`;
  ledSelect.innerHTML = `<option value="${state.identity.did}">My Creator Ledger (${shortDid(state.identity.did)})</option>`;

  document.querySelectorAll('.tab').forEach((btn) => {
    btn.addEventListener('click', () => switchTab(btn.dataset.tab));
  });

  ['searchQuery', 'filterCategory', 'filterMaturity', 'filterStorefront', 'filterCopy', 'filterModify', 'filterTransfer', 'filterDemo'].forEach((id) => {
    const el = document.getElementById(id);
    const onFilterChange = () => loadCatalog({ announce: true });
    el.addEventListener('input', onFilterChange);
    el.addEventListener('change', onFilterChange);
  });

  const demoModal = document.getElementById('demoModal');
  document.getElementById('checkoutBtn').addEventListener('click', handleCheckout);
  document.getElementById('toggleDemoAnimBtn').addEventListener('click', toggleDemoAnimation);
  document.getElementById('closeDemoBtn').addEventListener('click', () => closeDemoModal());
  demoModal.addEventListener('close', handleDemoModalClose);
  demoModal.addEventListener('click', (event) => {
    if (event.target === demoModal) {
      closeDemoModal();
    }
  });
  document.getElementById('demoBuyNowBtn').addEventListener('click', async () => {
    if (state.activeDemoListingId) {
      await addToCart(state.activeDemoListingId, null);
      closeDemoModal({ skipFocusRestore: true });
      switchTab('cart');
    }
  });
  document.getElementById('pubPrice').addEventListener('input', () => updateLiveFeePreview({ announce: true }));
  document.getElementById('publishForm').addEventListener('submit', handlePublishListing);
  document.getElementById('ledgerCreatorSelect').addEventListener('change', loadCreatorPayouts);
  document.getElementById('runPayoutBtn').addEventListener('click', handleRunPayout);
  document.getElementById('runVerifyBtn').addEventListener('click', handleWorldVerify);
  document.getElementById('refreshMyListingsBtn').addEventListener('click', loadMyListings);
  document.getElementById('closeEditListingBtn').addEventListener('click', closeEditListingModal);
  document.getElementById('cancelEditListingBtn').addEventListener('click', closeEditListingModal);
  document.getElementById('editListingForm').addEventListener('submit', handleSaveListingEdit);
  document.getElementById('closePubVersionBtn').addEventListener('click', closePublishVersionModal);
  document.getElementById('cancelPubVersionBtn').addEventListener('click', closePublishVersionModal);
  document.getElementById('publishVersionForm').addEventListener('submit', handlePublishListingVersion);

  updateLiveFeePreview();
  await Promise.all([loadCatalog(), loadCart(), loadOrders(), loadVerifierView(), loadMyListings()]);
}

async function loadCatalog({ announce = false } = {}) {
  const requestSeq = ++state.catalogRequestSeq;
  const params = new URLSearchParams();
  const q = document.getElementById('searchQuery').value.trim();
  if (q) params.set('q', q);
  params.set('category', document.getElementById('filterCategory').value);
  params.set('maturityRating', document.getElementById('filterMaturity').value);
  const sf = document.getElementById('filterStorefront').value;
  if (sf) params.set('storefront', sf);
  if (document.getElementById('filterCopy').checked) params.set('copy', 'true');
  if (document.getElementById('filterModify').checked) params.set('modify', 'true');
  if (document.getElementById('filterTransfer').checked) params.set('transfer', 'true');
  if (document.getElementById('filterDemo').checked) params.set('demoOnly', 'true');

  const data = await api(`/api/listings?${params.toString()}`);
  if (requestSeq !== state.catalogRequestSeq) return;

  const prevCount = state.lastCatalogCount;
  state.listings = data.listings;
  state.lastCatalogCount = state.listings.length;

  if (announce && prevCount !== null && state.listings.length !== prevCount) {
    const count = state.listings.length;
    const summary =
      count === 0
        ? 'No listings match your filters.'
        : `Showing ${count} ${count === 1 ? 'listing' : 'listings'}.`;
    announceStatus(summary, { debounceMs: 350 });
  }

  const grid = document.getElementById('catalogGrid');
  if (!state.listings.length) {
    grid.innerHTML = `<div class="card muted">No creator-signed listings match your filters.</div>`;
    return;
  }

  grid.innerHTML = state.listings
    .map((l) => {
      const perms = [
        l.permissions.copy ? 'Copy' : 'No-Copy',
        l.permissions.modify ? 'Modify' : 'No-Mod',
        l.permissions.transfer ? 'Transfer' : 'No-Trans',
      ];
      const ratingText = l.averageRating ? `★ ${l.averageRating} (${l.reviewCount})` : 'No reviews yet';
      return `
        <article class="listing-card">
          <div>
            <div class="listing-header">
              <h3 class="listing-title">${l.title}</h3>
              <span class="price">${fmtUsd(l.priceCents)}</span>
            </div>
            <p class="muted">By <strong>${l.storefrontName}</strong> • ${l.category} • ${ratingText}</p>
            <p class="muted">${l.description}</p>
            <div class="tags" style="margin-top:8px;">
              <span class="badge">v${l.currentVersion || 1}</span>
              <span class="badge">${l.maturityRating}</span>
              ${perms.map((p) => `<span class="badge purple">${p}</span>`).join('')}
              ${l.wasmScriptId ? `<span class="badge amber">Remote WASM</span>` : ''}
              <span class="badge green">DID Signed + Pinned</span>
            </div>
            <p class="muted" style="margin-top:8px;font-size:0.78rem;">
              BLAKE3: <code>${l.assetHash.slice(0, 18)}…</code>
            </p>
          </div>
          <div class="card-actions">
            ${l.demoEnabled ? `<button class="btn secondary" data-demo="${l.listingId}">Try-On RAM Demo</button>` : `<span class="muted">Demo disabled</span>`}
            <button class="btn primary" data-add="${l.listingId}">Add to Cart</button>
            <button class="btn" data-gift="${l.listingId}">Gift to Friend DID</button>
          </div>
        </article>
      `;
    })
    .join('');

  grid.querySelectorAll('[data-demo]').forEach((b) =>
    b.addEventListener('click', (event) => openDemoModal(b.dataset.demo, event.currentTarget)),
  );
  grid.querySelectorAll('[data-add]').forEach((b) =>
    b.addEventListener('click', () => addToCart(b.dataset.add, null)),
  );
  grid.querySelectorAll('[data-gift]').forEach((b) =>
    b.addEventListener('click', () => addToCart(b.dataset.gift, state.bootstrap.actors.friend.did)),
  );
}

async function openDemoModal(listingId, openerEl = document.activeElement) {
  const opener = openerEl instanceof HTMLElement ? openerEl : document.activeElement;
  try {
    const { session, stream } = await api('/api/demos/session', {
      method: 'POST',
      body: JSON.stringify({
        listingId,
        ttlSeconds: 300,
      }),
    });
    const listing = state.listings.find((l) => l.listingId === listingId);
    const listingTitle = listing?.title || listingId;
    state.activeDemoListingId = listingId;
    state.demoOpener = opener instanceof HTMLElement ? opener : null;
    state.demoSkipFocusRestore = false;
    document.getElementById('demoModalTitle').textContent = `RAM Try-On Demo — ${listingTitle}`;
    document.getElementById('demoModalMeta').textContent = `Session ${session.sessionId} • Expires ${new Date(session.token.expiresAt).toLocaleTimeString()} • Cache-Control: no-store`;
    document.getElementById('demoWatermarkOverlay').textContent = stream.watermarkText;
    document.getElementById('demoTokenDetails').innerHTML = `
      <div><strong>Policy:</strong> <code>volatile-ram-only</code></div>
      <div><strong>Disk Save:</strong> <code>false</code> (Blocked)</div>
      <div><strong>Cipher:</strong> <code>${stream.encryptedStream.algorithm}</code></div>
      <div><strong>Ephemeral Key:</strong> <code>${stream.encryptedStream.ephemeralRamKeyBase64Url.slice(0, 14)}…</code></div>
    `;
    const canvas = document.getElementById('demoCanvas');
    const canvasDesc = `Interactive 3D wireframe preview of ${listingTitle} (${listing?.category || '3D asset'}) streamed in volatile RAM`;
    canvas.setAttribute('aria-label', canvasDesc);
    canvas.textContent = `${canvasDesc}.`;

    const demoModal = document.getElementById('demoModal');
    if (!demoModal.open) {
      demoModal.showModal();
    }
    document.getElementById('closeDemoBtn').focus();
    startDemoCanvas(listing?.previewMeshSpec?.accentColor || '#38bdf8');
  } catch (err) {
    showToast(err.message, true);
  }
}

function stopDemoAnimation() {
  if (state.demoAnimId !== null) {
    cancelAnimationFrame(state.demoAnimId);
    state.demoAnimId = null;
  }
}

function updateToggleDemoAnimBtn() {
  const btn = document.getElementById('toggleDemoAnimBtn');
  if (!btn) return;
  btn.setAttribute('aria-pressed', String(state.demoAnimPaused));
  btn.textContent = state.demoAnimPaused ? 'Resume animation' : 'Pause animation';
}

function drawDemoCanvasFrame(canvas, ctx, accentColor, angle) {
  ctx.fillStyle = '#020617';
  ctx.fillRect(0, 0, canvas.width, canvas.height);

  // Draw subtle manifold horizon grid
  ctx.strokeStyle = 'rgba(56, 189, 248, 0.14)';
  ctx.lineWidth = 1;
  for (let x = 0; x < canvas.width; x += 32) {
    ctx.beginPath(); ctx.moveTo(x, 0); ctx.lineTo(x, canvas.height); ctx.stroke();
  }
  for (let y = 0; y < canvas.height; y += 32) {
    ctx.beginPath(); ctx.moveTo(0, y); ctx.lineTo(canvas.width, y); ctx.stroke();
  }

  // Draw rotating wireframe 3D wearable mesh preview
  const cx = canvas.width / 2;
  const cy = canvas.height / 2;
  ctx.strokeStyle = accentColor;
  ctx.lineWidth = 2;
  for (let i = 0; i < 6; i++) {
    const a = angle + (i * Math.PI) / 3;
    const rx = 95 * Math.cos(a);
    const ry = 54;
    ctx.beginPath();
    ctx.ellipse(cx, cy, Math.abs(rx) + 18, ry, 0, 0, Math.PI * 2);
    ctx.stroke();
  }
  ctx.beginPath();
  ctx.arc(cx, cy, 34, 0, Math.PI * 2);
  ctx.stroke();
}

function stepDemoCanvas() {
  if (state.demoAnimPaused) {
    state.demoAnimId = null;
    return;
  }
  const canvas = document.getElementById('demoCanvas');
  const ctx = canvas.getContext('2d');
  state.demoAnimAngle += 0.015;
  drawDemoCanvasFrame(canvas, ctx, state.demoAccentColor, state.demoAnimAngle);
  state.demoAnimId = requestAnimationFrame(stepDemoCanvas);
}

function startDemoCanvas(accentColor) {
  const canvas = document.getElementById('demoCanvas');
  const ctx = canvas.getContext('2d');
  stopDemoAnimation();
  state.demoAccentColor = accentColor;
  state.demoAnimAngle = 0;

  const prefersReducedMotion = Boolean(
    window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches,
  );
  state.demoAnimPaused = prefersReducedMotion;
  updateToggleDemoAnimBtn();

  drawDemoCanvasFrame(canvas, ctx, state.demoAccentColor, state.demoAnimAngle);
  if (!state.demoAnimPaused) {
    state.demoAnimId = requestAnimationFrame(stepDemoCanvas);
  }
}

function toggleDemoAnimation() {
  if (state.demoAnimPaused) {
    state.demoAnimPaused = false;
    updateToggleDemoAnimBtn();
    state.demoAnimId = requestAnimationFrame(stepDemoCanvas);
  } else {
    state.demoAnimPaused = true;
    stopDemoAnimation();
    updateToggleDemoAnimBtn();
  }
}

function handleDemoModalClose() {
  stopDemoAnimation();
  const opener = state.demoOpener;
  const skipRestore = state.demoSkipFocusRestore;
  state.demoOpener = null;
  state.demoSkipFocusRestore = false;
  if (!skipRestore) {
    if (opener?.isConnected) {
      opener.focus();
    } else {
      document.getElementById('searchQuery')?.focus();
    }
  }
}

function closeDemoModal({ skipFocusRestore = false } = {}) {
  state.demoSkipFocusRestore = skipFocusRestore;
  const demoModal = document.getElementById('demoModal');
  if (demoModal.open) {
    demoModal.close();
  } else {
    stopDemoAnimation();
  }
}

async function addToCart(listingId, giftToDid) {
  try {
    const { cart } = await api('/api/cart/items', {
      method: 'POST',
      body: JSON.stringify({
        listingId,
        giftToDid,
      }),
    });
    state.cart = cart;
    renderCart();
    showToast(giftToDid ? 'Added as Gift-to-DID item in cart!' : 'Added item to cart!');
  } catch (err) {
    showToast(err.message, true);
  }
}

async function loadCart() {
  const { cart } = await api('/api/cart');
  state.cart = cart;
  renderCart();
}

function renderCart() {
  document.getElementById('cartCountBadge').textContent = String(state.cart.itemCount || 0);
  const listEl = document.getElementById('cartItemsList');
  const totalsEl = document.getElementById('checkoutTotals');
  if (!state.cart.items.length) {
    listEl.innerHTML = `<p class="muted">Your cart is empty. Browse the Marketplace Catalog to try a RAM demo or add items.</p>`;
    totalsEl.innerHTML = `<strong>Total: $0.00</strong>`;
    return;
  }

  listEl.innerHTML = state.cart.items
    .map(
      (i) => `
      <div class="status-card" style="margin-bottom:10px;">
        <div class="row-between">
          <div>
            <strong>${i.title}</strong>
            <div class="muted">${i.storefrontName} • Recipient: <code>${shortDid(i.recipientDid)}</code> ${i.giftToDid ? '<span class="badge purple">Gift-to-DID</span>' : ''}</div>
          </div>
          <div style="display:flex;align-items:center;gap:10px;">
            <span class="price">${fmtUsd(i.priceCents)}</span>
            <button class="btn danger" data-remove-cart="${i.cartItemId}">Remove</button>
          </div>
        </div>
      </div>
    `,
    )
    .join('');

  listEl.querySelectorAll('[data-remove-cart]').forEach((b) =>
    b.addEventListener('click', async () => {
      try {
        const removed = state.cart.items.find((i) => i.cartItemId === b.dataset.removeCart);
        const { cart } = await api(
          `/api/cart/items/${b.dataset.removeCart}`,
          { method: 'DELETE' },
        );
        state.cart = cart;
        renderCart();
        const remaining = cart.itemCount || 0;
        const remainingText =
          remaining === 0
            ? 'Cart is now empty.'
            : `${remaining} ${remaining === 1 ? 'item' : 'items'} remaining in cart.`;
        announceStatus(`Removed ${removed ? removed.title : 'item'} from cart. ${remainingText}`);
      } catch (err) {
        showToast(err.message, true);
      }
    }),
  );

  const platformFees = state.cart.items.reduce((s, i) => s + i.feeBreakdown.platformFeeCents, 0);
  const procFees = state.cart.items.reduce((s, i) => s + i.feeBreakdown.processorFeeCents, 0);
  const creatorNet = state.cart.items.reduce((s, i) => s + i.feeBreakdown.creatorNetCents, 0);

  totalsEl.innerHTML = `
    <div class="row-between"><span>Items (${state.cart.itemCount})</span><strong>${fmtUsd(state.cart.totalCents)}</strong></div>
    <div class="row-between muted"><span>Hub Commission (10%)</span><span>${fmtUsd(platformFees)}</span></div>
    <div class="row-between muted"><span>Delegated Processor Fee</span><span>${fmtUsd(procFees)}</span></div>
    <div class="row-between muted"><span>Creator Net (7d Escrow)</span><span>${fmtUsd(creatorNet)}</span></div>
  `;
}

async function handleCheckout() {
  const token = document.getElementById('paymentTokenSelect').value;
  const resultBox = document.getElementById('checkoutResult');
  try {
    const data = await api('/api/checkout', {
      method: 'POST',
      body: JSON.stringify({
        paymentMethodToken: token,
      }),
    });
    resultBox.classList.remove('hidden');
    resultBox.innerHTML = `
      <div class="badge green">Payment Settled (${data.settlement.settlementRef})</div>
      <p class="muted" style="margin-top:8px;">Atomically minted <strong>${data.licenses.length}</strong> Ed25519-signed DID License Receipt(s):</p>
      ${renderCodeBlock(data.licenses[0].receipt, 'Signed DID license receipt JSON')}
    `;
    const licCount = data.licenses.length;
    showToast(`Order ${data.order.orderId} settled and DID licenses minted!`, false, { announce: false });
    announceStatus(
      `Payment settled for order ${data.order.orderId}. Minted ${licCount} DID ${licCount === 1 ? 'license' : 'licenses'}.`,
    );
    await Promise.all([loadCart(), loadOrders(), loadVerifierView()]);
  } catch (err) {
    resultBox.classList.remove('hidden');
    resultBox.innerHTML = `<div class="badge red">Checkout Declined — Atomic Rollback</div><p class="muted">${err.message}. Zero DID licenses were minted.</p>`;
    showToast(err.message, true, { announce: false });
    announceAlert(`Checkout declined: ${err.message}. Zero DID licenses were minted.`);
  }
}

async function loadOrders() {
  const data = await api('/api/orders');
  state.inventory = data.inventory;

  // Render creator node online/offline toggles
  const bootstrapFresh = await api('/api/bootstrap');
  const toggleEl = document.getElementById('creatorNodeToggles');
  toggleEl.innerHTML = bootstrapFresh.storefronts
    .map(
      (sf) => `
      <button class="btn" data-toggle-node="${sf.creatorDid}" data-online="${sf.creatorNodeOnline}">
        <span class="dot ${sf.creatorNodeOnline ? 'online' : 'offline'}"></span>
        ${sf.name} Node: <strong>${sf.creatorNodeOnline ? 'ONLINE' : 'OFFLINE'}</strong>
      </button>
    `,
    )
    .join('');

  toggleEl.querySelectorAll('[data-toggle-node]').forEach((b) =>
    b.addEventListener('click', async () => {
      try {
        const nextOnline = b.dataset.online !== 'true';
        await api('/api/creators/node-status', {
          method: 'POST',
          body: JSON.stringify({ creatorDid: b.dataset.toggleNode, online: nextOnline }),
        });
        showToast(`Creator node switched ${nextOnline ? 'ONLINE' : 'OFFLINE'}`);
        await loadOrders();
      } catch (err) {
        showToast(err.message, true);
      }
    }),
  );

  const listEl = document.getElementById('inventoryList');
  if (!state.inventory.length) {
    listEl.innerHTML = `<div class="card muted">No purchased DID licenses yet. Complete checkout in Tab 2 to test redelivery and refunds.</div>`;
    return;
  }

  listEl.innerHTML = state.inventory
    .map((lic) => {
      const versions = Array.isArray(lic.availableVersions) && lic.availableVersions.length
        ? lic.availableVersions
        : [{ version: lic.ownedVersion || 1, releaseNotes: 'Purchased version' }];
      const ownedVersion = lic.ownedVersion || 1;
      const latestVersion = lic.latestVersion || ownedVersion;
      const versionOptions = versions
        .slice()
        .sort((a, b) => b.version - a.version)
        .map(
          (v) =>
            `<option value="${v.version}" ${v.version === latestVersion ? 'selected' : ''}>v${v.version}${v.version === latestVersion ? ' (Latest)' : ''}${v.version === ownedVersion ? ' [Owned]' : ''} — ${escapeHtml(v.releaseNotes || 'Release')}</option>`,
        )
        .join('');

      return `
      <div class="card">
        <div class="row-between">
          <div>
            <h3 style="margin:0;">${escapeHtml(lic.listingTitle)}
              <span class="badge ${lic.revoked ? 'red' : 'green'}">${lic.revoked ? 'REVOKED (REFUNDED)' : 'ACTIVE DID LICENSE'}</span>
              ${lic.isGift ? '<span class="badge purple">GIFT</span>' : ''}
              ${lic.updateAvailable ? `<span class="badge amber">UPDATE AVAILABLE (v${latestVersion})</span>` : ''}
              ${lic.listingStatus === 'unlisted' ? '<span class="badge">UNLISTED • REDELIVERY ACTIVE</span>' : ''}
            </h3>
            <p class="muted">
              License: <code>${lic.licenseId}</code> • Order: <code>${lic.orderId}</code> •
              Owner DID: <code>${shortDid(lic.buyerDid)}</code> •
              Owned: <strong>v${ownedVersion}</strong> / Latest: <strong>v${latestVersion}</strong> •
              Creator Node: <strong>${lic.creatorNodeOnline ? 'Online' : 'Offline (Hub Mirror Active)'}</strong>
            </p>
          </div>
          <div class="card-actions version-controls">
            <select class="version-select" data-version-select="${lic.licenseId}" aria-label="Select asset version for redelivery">
              ${versionOptions}
            </select>
            <button class="btn primary" data-redeliver="${lic.licenseId}">Self-Service Redelivery</button>
            ${!lic.revoked ? `<button class="btn danger" data-refund="${lic.licenseId}">Request Refund (Escrow)</button>` : ''}
          </div>
        </div>
        <details style="margin-top:10px;">
          <summary>View Signed DID License Receipt (<code>linkpoint.worlds/license/v1</code>)</summary>
          ${renderCodeBlock(lic.receipt, `Signed DID license receipt JSON for ${lic.listingTitle}`)}
        </details>
      </div>
    `;
    })
    .join('');

  listEl.querySelectorAll('[data-redeliver]').forEach((b) =>
    b.addEventListener('click', () => {
      const sel = listEl.querySelector(`[data-version-select="${b.dataset.redeliver}"]`);
      const version = sel ? Number(sel.value) : null;
      handleRedelivery(b.dataset.redeliver, version);
    }),
  );
  listEl.querySelectorAll('[data-refund]').forEach((b) =>
    b.addEventListener('click', () => handleRefund(b.dataset.refund)),
  );
}

async function handleRedelivery(licenseId, version = null) {
  const out = document.getElementById('redeliveryOutput');
  try {
    const payload = version ? { version } : {};
    const res = await api(`/api/licenses/${licenseId}/redeliver`, {
      method: 'POST',
      body: JSON.stringify(payload),
    });
    out.classList.remove('hidden');
    out.innerHTML = `
      <div class="tags">
        <span class="badge green">Encrypted Stream Delivered (v${res.version})</span>
        ${res.receiptReissued ? '<span class="badge purple">Re-signed linkpoint.worlds/license/v1 Receipt</span>' : ''}
      </div>
      <h3 style="margin:8px 0 4px;">${escapeHtml(res.listingTitle)} — v${res.version} (Redelivery #${res.redeliveryCount})</h3>
      <p class="muted">Source: <strong>${escapeHtml(res.servedFrom)}</strong> • Cipher: <code>${res.encryptedStream.algorithm}</code> • BLAKE3: <code>${res.encryptedStream.blake3Hash.slice(0, 24)}…</code> • Size: ${res.encryptedStream.sizeBytes} bytes</p>
    `;
    showToast(
      `Redelivered v${res.version}${res.receiptReissued ? ' with re-signed v1 license receipt' : ''} from ${res.servedFrom}`,
      false,
      { announce: false },
    );
    announceStatus(
      `Redelivered ${res.listingTitle} v${res.version}${res.receiptReissued ? ' with re-signed v1 license receipt' : ''} from ${res.servedFrom} (redelivery #${res.redeliveryCount}).`,
    );
    await Promise.all([loadOrders(), loadVerifierView()]);
  } catch (err) {
    out.classList.remove('hidden');
    out.innerHTML = `<div class="badge red">Redelivery Blocked</div><p class="muted">${escapeHtml(err.message)}</p>`;
    showToast(err.message, true, { announce: false });
    announceAlert(`Redelivery blocked: ${err.message}`);
  }
}

async function handleRefund(licenseId) {
  try {
    const res = await api(`/api/licenses/${licenseId}/refund`, {
      method: 'POST',
      body: JSON.stringify({
        reason: 'refund',
        notes: 'Remote WASM script failure during escrow window',
      }),
    });
    showToast(`Refund ${res.refund.refundId} processed — CRL updated to v${res.revocationList.version}`);
    await Promise.all([loadOrders(), loadVerifierView(), loadCreatorPayouts()]);
  } catch (err) {
    showToast(err.message, true);
  }
}

function updateLiveFeePreview({ announce = false } = {}) {
  const rawPrice = Number(document.getElementById('pubPrice').value || 0);
  const cents = Number.isFinite(rawPrice) ? Math.round(rawPrice * 100) : 0;
  const platformFee = Math.round(cents * 0.1);
  const procFee = Math.round(cents * 0.029) + 30;
  const net = Math.max(0, cents - platformFee - procFee);
  document.getElementById('liveFeeSplit').innerHTML = `
    <strong>Published Fee Split Preview:</strong>
    Gross ${fmtUsd(cents)} → Hub Fee (10%): ${fmtUsd(platformFee)} • Processor (2.9%+$0.30): ${fmtUsd(procFee)} •
    <strong>Creator Net: ${fmtUsd(net)}</strong>
  `;
  if (announce) {
    announceStatus(
      `Fee preview updated: Gross ${fmtUsd(cents)}, Hub Fee ${fmtUsd(platformFee)}, Processor ${fmtUsd(procFee)}, Creator Net ${fmtUsd(net)}.`,
      { debounceMs: 350 },
    );
  }
}

async function handlePublishListing(e) {
  e.preventDefault();
  try {
    const title = document.getElementById('pubTitle').value;
    const description = document.getElementById('pubDesc').value;
    const category = document.getElementById('pubCategory').value;
    const maturityRating = document.getElementById('pubMaturity').value;
    const priceCents = Math.round(Number(document.getElementById('pubPrice').value) * 100);
    const permissions = {
      copy: document.getElementById('pubCopy').checked,
      modify: document.getElementById('pubModify').checked,
      transfer: document.getElementById('pubTransfer').checked,
    };
    const demoEnabled = document.getElementById('pubDemo').checked;

    const rawMeshBytes = new TextEncoder().encode(`synthetic-mesh:${title}`);
    const encrypted = await encryptAssetInBrowser(rawMeshBytes);
    const provenanceManifest = await signObjectInBrowser(
      {
        schema: 'linkpoint.worlds/provenance/v1',
        creatorDid: state.identity.did,
        assetHash: encrypted.blake3Hash,
        assetFormat: 'glb',
        encrypted: true,
        encryptedSizeBytes: encrypted.sizeBytes,
        title,
        permissions,
        demoEnabled,
        wasmScriptId: null,
        createdAt: new Date().toISOString(),
      },
      state.identity,
    );

    const { listing } = await api('/api/listings', {
      method: 'POST',
      body: JSON.stringify({
        title,
        description,
        category,
        maturityRating,
        priceCents,
        permissions,
        demoEnabled,
        assetFormat: 'glb',
        encryptedBlobBase64: encrypted.encryptedBlobBase64,
        contentKeyBase64Url: encrypted.keyBase64Url,
        provenanceManifest,
      }),
    });
    showToast(`Published '${listing.title}' with Ed25519 provenance & pinned BLAKE3 blob!`);
    await Promise.all([loadCatalog(), loadMyListings()]);
  } catch (err) {
    showToast(err.message, true);
  }
}

async function loadMyListings() {
  const container = document.getElementById('myListingsTable');
  if (!container || !state.identity) return;
  try {
    const params = new URLSearchParams({
      storefront: state.identity.did,
      includeUnlisted: 'true',
    });
    const { listings } = await api(`/api/listings?${params.toString()}`);
    state.myListings = listings;
    if (!listings.length) {
      container.innerHTML = `<p class="muted">You haven't published any listings under this DID yet. Publish an asset above to manage its metadata, visibility, and patched versions here.</p>`;
      return;
    }

    container.innerHTML = listings
      .map((l) => {
        const isUnlisted = l.status === 'unlisted';
        const perms = [
          l.permissions.copy ? 'Copy' : 'No-Copy',
          l.permissions.modify ? 'Modify' : 'No-Mod',
          l.permissions.transfer ? 'Transfer' : 'No-Trans',
        ].join(' / ');
        const latestNotes =
          Array.isArray(l.versions) && l.versions.length
            ? l.versions[l.versions.length - 1].releaseNotes
            : 'Initial release';
        return `
        <div class="status-card my-listing-row">
          <div>
            <div class="tags" style="margin-bottom: 6px;">
              <strong>${escapeHtml(l.title)}</strong>
              <span class="badge ${isUnlisted ? 'amber' : 'green'}">${isUnlisted ? 'UNLISTED' : 'ACTIVE'}</span>
              <span class="badge">v${l.currentVersion || 1}</span>
              <span class="badge purple">${fmtUsd(l.priceCents)}</span>
            </div>
            <div class="muted">
              ${escapeHtml(l.category)} • ${escapeHtml(l.maturityRating)} • ${perms} • Demo: ${l.demoEnabled ? 'On' : 'Off'}
              ${l.wasmScriptId ? ` • WASM: <code>${escapeHtml(l.wasmScriptId)}</code>` : ''}
            </div>
            <div class="muted" style="font-size:0.78rem;">
              BLAKE3: <code>${l.assetHash.slice(0, 18)}…</code> • Latest note: ${escapeHtml(latestNotes)}
            </div>
          </div>
          <div class="card-actions">
            <button class="btn" data-edit-listing="${l.listingId}">Edit</button>
            <button class="btn ${isUnlisted ? 'primary' : 'danger'}" data-toggle-status="${l.listingId}" data-next-status="${isUnlisted ? 'active' : 'unlisted'}">
              ${isUnlisted ? 'Relist' : 'Unlist'}
            </button>
            <button class="btn secondary" data-publish-version="${l.listingId}">Publish New Version</button>
          </div>
        </div>
      `;
      })
      .join('');

    container.querySelectorAll('[data-edit-listing]').forEach((b) =>
      b.addEventListener('click', () => openEditListingModal(b.dataset.editListing)),
    );
    container.querySelectorAll('[data-toggle-status]').forEach((b) =>
      b.addEventListener('click', () =>
        handleToggleListingStatus(b.dataset.toggleStatus, b.dataset.nextStatus),
      ),
    );
    container.querySelectorAll('[data-publish-version]').forEach((b) =>
      b.addEventListener('click', () => openPublishVersionModal(b.dataset.publishVersion)),
    );
  } catch (err) {
    container.innerHTML = `<p class="muted">Unable to load creator listings: ${escapeHtml(err.message)}</p>`;
  }
}

function openEditListingModal(listingId) {
  const listing = state.myListings.find((l) => l.listingId === listingId);
  if (!listing) return;
  document.getElementById('editListingId').value = listing.listingId;
  document.getElementById('editTitle').value = listing.title;
  document.getElementById('editDesc').value = listing.description || '';
  document.getElementById('editCategory').value = listing.category;
  document.getElementById('editMaturity').value = listing.maturityRating;
  document.getElementById('editPrice').value = (listing.priceCents / 100).toFixed(2);
  document.getElementById('editCopy').checked = Boolean(listing.permissions?.copy);
  document.getElementById('editModify').checked = Boolean(listing.permissions?.modify);
  document.getElementById('editTransfer').checked = Boolean(listing.permissions?.transfer);
  document.getElementById('editDemo').checked = Boolean(listing.demoEnabled);
  document.getElementById('editListingModal').classList.remove('hidden');
}

function closeEditListingModal() {
  document.getElementById('editListingModal').classList.add('hidden');
}

async function handleSaveListingEdit(e) {
  e.preventDefault();
  const listingId = document.getElementById('editListingId').value;
  try {
    const payload = {
      title: document.getElementById('editTitle').value.trim(),
      description: document.getElementById('editDesc').value,
      category: document.getElementById('editCategory').value,
      maturityRating: document.getElementById('editMaturity').value,
      priceCents: Math.round(Number(document.getElementById('editPrice').value) * 100),
      permissions: {
        copy: document.getElementById('editCopy').checked,
        modify: document.getElementById('editModify').checked,
        transfer: document.getElementById('editTransfer').checked,
      },
      demoEnabled: document.getElementById('editDemo').checked,
    };
    const { listing } = await api(`/api/listings/${listingId}`, {
      method: 'PATCH',
      body: JSON.stringify(payload),
    });
    closeEditListingModal();
    showToast(`Updated '${listing.title}' (${fmtUsd(listing.priceCents)})`);
    await Promise.all([loadMyListings(), loadCatalog()]);
  } catch (err) {
    showToast(err.message, true);
  }
}

async function handleToggleListingStatus(listingId, nextStatus) {
  try {
    const { listing } = await api(`/api/listings/${listingId}`, {
      method: 'PATCH',
      body: JSON.stringify({ status: nextStatus }),
    });
    showToast(
      nextStatus === 'unlisted'
        ? `Unlisted '${listing.title}' — hidden from catalog, prior buyer redelivery remains active.`
        : `Relisted '${listing.title}' — now visible in Marketplace Catalog.`,
    );
    await Promise.all([loadMyListings(), loadCatalog(), loadOrders()]);
  } catch (err) {
    showToast(err.message, true);
  }
}

function openPublishVersionModal(listingId) {
  const listing = state.myListings.find((l) => l.listingId === listingId);
  if (!listing) return;
  const nextVer = (listing.currentVersion || 1) + 1;
  document.getElementById('pubVersionListingId').value = listing.listingId;
  document.getElementById('pubVersionModalTitle').textContent = `Publish v${nextVer} — ${listing.title}`;
  document.getElementById('pubVersionNotes').value = `Version ${nextVer} rigging & script patch`;
  document.getElementById('pubVersionWasmId').value = listing.wasmScriptId || '';
  document.getElementById('pubVersionMeshPayload').value = `patched-mesh:${listing.title}:v${nextVer}`;
  document.getElementById('publishVersionModal').classList.remove('hidden');
}

function closePublishVersionModal() {
  document.getElementById('publishVersionModal').classList.add('hidden');
}

async function handlePublishListingVersion(e) {
  e.preventDefault();
  const listingId = document.getElementById('pubVersionListingId').value;
  const listing = state.myListings.find((l) => l.listingId === listingId);
  if (!listing) return;
  try {
    const releaseNotes = document.getElementById('pubVersionNotes').value.trim();
    const wasmScriptId = document.getElementById('pubVersionWasmId').value.trim() || null;
    const rawText = document.getElementById('pubVersionMeshPayload').value || `patched:${listingId}`;
    const rawMeshBytes = new TextEncoder().encode(rawText);
    const encrypted = await encryptAssetInBrowser(rawMeshBytes);
    const provenanceManifest = await signObjectInBrowser(
      {
        schema: 'linkpoint.worlds/provenance/v1',
        creatorDid: state.identity.did,
        assetHash: encrypted.blake3Hash,
        assetFormat: listing.assetFormat || 'glb',
        encrypted: true,
        encryptedSizeBytes: encrypted.sizeBytes,
        title: listing.title,
        permissions: listing.permissions,
        demoEnabled: listing.demoEnabled,
        wasmScriptId,
        createdAt: new Date().toISOString(),
      },
      state.identity,
    );

    const res = await api(`/api/listings/${listingId}/versions`, {
      method: 'POST',
      body: JSON.stringify({
        assetFormat: listing.assetFormat || 'glb',
        encryptedBlobBase64: encrypted.encryptedBlobBase64,
        contentKeyBase64Url: encrypted.keyBase64Url,
        provenanceManifest,
        wasmScriptId,
        releaseNotes,
      }),
    });
    closePublishVersionModal();
    showToast(`Published v${res.version.version} of '${res.listing.title}' — buyers can now self-redeliver!`);
    await Promise.all([loadMyListings(), loadCatalog(), loadOrders()]);
  } catch (err) {
    showToast(err.message, true);
  }
}

async function loadCreatorPayouts() {
  const summary = await api('/api/creators/payouts');
  document.getElementById('feeScheduleBox').innerHTML = `
    <strong>Commission Schedule (${summary.schedule.version}):</strong> ${summary.schedule.description}<br/>
    <span class="muted">Connected Processor Account: <code>${summary.connectedAccount.processorAccountId}</code> (${summary.connectedAccount.kycStatus} • ${summary.connectedAccount.taxFormDelegated})</span>
  `;
  document.getElementById('creatorBalances').innerHTML = `
    <div class="kpi"><div class="label">Escrow Held (7d Window)</div><div class="val">${fmtUsd(summary.balances.escrowHeldCents)}</div></div>
    <div class="kpi"><div class="label">Paid Out via Processor</div><div class="val" style="color:#4ade80;">${fmtUsd(summary.balances.paidOutCents)}</div></div>
    <div class="kpi"><div class="label">Cleared Ready</div><div class="val">${fmtUsd(summary.balances.clearedReadyCents)}</div></div>
    <div class="kpi"><div class="label">Refunded / Reversed</div><div class="val" style="color:#f87171;">${fmtUsd(summary.balances.refundedCents)}</div></div>
  `;
  const listEl = document.getElementById('creatorLedgerList');
  if (!summary.ledger.length) {
    listEl.innerHTML = `<p class="muted">No sales recorded for this creator yet.</p>`;
  } else {
    listEl.innerHTML = summary.ledger
      .map(
        (e) => `
        <div class="status-card">
          <div class="row-between">
            <strong>${e.listingTitle}</strong>
            <span class="badge ${e.status === 'paid_out' ? 'green' : e.status === 'refunded' ? 'red' : 'amber'}">${e.status.toUpperCase()}</span>
          </div>
          <div class="muted">Gross ${fmtUsd(e.grossAmountCents)} • Net ${fmtUsd(e.creatorNetCents)} • License <code>${e.licenseId}</code></div>
        </div>
      `,
      )
      .join('');
  }
}

async function handleRunPayout() {
  try {
    const { executed } = await api('/api/creators/payouts/run', {
      method: 'POST',
      body: JSON.stringify({}),
    });
    if (!executed.length) {
      showToast('No cleared escrow balances ready to pay out.');
    } else {
      showToast(`Automated payout ${executed[0].payoutId} paid ${fmtUsd(executed[0].amountCents)} to processor account!`);
    }
    await loadCreatorPayouts();
  } catch (err) {
    showToast(err.message, true);
  }
}

async function loadVerifierView() {
  const [{ revocationList }, { inventory }] = await Promise.all([
    api('/api/revocations'),
    api('/api/orders'),
  ]);
  state.inventory = inventory;

  document.getElementById('crlVersionBadge').textContent = `CRL v${revocationList.version}`;
  document.getElementById('crlRawJson').textContent = JSON.stringify(revocationList, null, 2);

  const crlList = document.getElementById('crlEntriesList');
  if (!revocationList.entries.length) {
    crlList.innerHTML = `<p class="muted">No revoked licenses yet. Process a refund in Tab 3 to append to the signed CRL.</p>`;
  } else {
    crlList.innerHTML = revocationList.entries
      .map(
        (e) => `
        <div class="status-card blocked">
          <strong>Revoked License: <code>${e.licenseId}</code></strong>
          <div class="muted">Reason: <strong>${e.reason}</strong> • Revoked at ${new Date(e.revokedAt).toLocaleTimeString()}</div>
        </div>
      `,
      )
      .join('');
  }

  const sel = document.getElementById('verifyLicenseSelect');
  const prev = sel.value;
  sel.innerHTML = inventory.length
    ? inventory
        .map(
          (l) =>
            `<option value="${l.licenseId}">${l.listingTitle} (${l.licenseId}) — ${l.revoked ? 'REVOKED' : 'ACTIVE'}</option>`,
        )
        .join('')
    : `<option value="">(Purchase an item first to test verification)</option>`;
  if (prev && inventory.some((l) => l.licenseId === prev)) sel.value = prev;
}

async function handleWorldVerify() {
  const licenseId = document.getElementById('verifyLicenseSelect').value;
  if (!licenseId) return showToast('Purchase an item first to verify a DID license.', true);
  try {
    const data = await api('/api/world/verify', {
      method: 'POST',
      body: JSON.stringify({ licenseId }),
    });

    const k = data.decryptionKeyCheck;
    const w = data.remoteWasmCheck;
    document.getElementById('verifierResults').innerHTML = `
      <div class="status-card ${k.allowed ? 'ok' : 'blocked'}">
        <div class="row-between">
          <strong>Decryption Key Request (${data.worldName})</strong>
          <span class="badge ${k.allowed ? 'green' : 'red'}">${k.code}</span>
        </div>
        <p class="muted">${k.reason}</p>
      </div>
      <div class="status-card ${w.executed ? 'ok' : 'blocked'}">
        <div class="row-between">
          <strong>Remote WASM Script Execution (<code>${w.scriptId}</code>)</strong>
          <span class="badge ${w.executed ? 'green' : 'red'}">${w.code}</span>
        </div>
        <p class="muted">${w.executed ? w.output.effect : w.reason}</p>
      </div>
    `;

    const keySummary = k.allowed
      ? `Decryption key allowed (${k.code})`
      : `Decryption key blocked (${k.code})`;
    const wasmSummary = w.executed
      ? `Remote WASM executed (${w.code})`
      : `Remote WASM blocked (${w.code})`;
    announceStatus(`Verification for ${data.worldName}: ${keySummary}. ${wasmSummary}.`);
  } catch (err) {
    showToast(err.message, true);
  }
}

init();

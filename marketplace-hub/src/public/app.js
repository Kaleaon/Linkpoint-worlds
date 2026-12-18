import { blake3Hex } from '../crypto/blake3.mjs';
import { announceStatus, announceAlert } from './announcer.js';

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
  lastCatalogCount: null,
  catalogRequestSeq: 0,
  cart: { items: [], totalCents: 0 },
  inventory: [],
  demoAnimId: null,
  activeDemoListingId: null,
};

const fmtUsd = (cents) => `$${(cents / 100).toFixed(2)}`;
const shortDid = (did) => (did ? `${did.slice(0, 16)}…${did.slice(-8)}` : '—');

const HTML_ESCAPE_MAP = {
  '&': '&amp;',
  '<': '&lt;',
  '>': '&gt;',
  '"': '&quot;',
  "'": '&#39;',
};

export function escapeHtml(value) {
  return String(value ?? '').replace(/[&<>"']/g, (ch) => HTML_ESCAPE_MAP[ch]);
}

function clearChildren(node) {
  while (node.firstChild) {
    node.removeChild(node.firstChild);
  }
}

function appendChildren(parent, children) {
  for (const child of children) {
    if (child === null || child === undefined || child === false) continue;
    if (Array.isArray(child)) {
      appendChildren(parent, child);
    } else if (typeof child === 'string' || typeof child === 'number') {
      parent.appendChild(document.createTextNode(String(child)));
    } else {
      parent.appendChild(child);
    }
  }
}

function el(tag, options = {}, ...children) {
  const node = document.createElement(tag);
  if (options.className) node.className = options.className;
  if (options.text !== undefined) node.textContent = String(options.text);
  if (options.value !== undefined) node.value = String(options.value);
  if (options.style) {
    for (const [prop, val] of Object.entries(options.style)) {
      node.style[prop] = val;
    }
  }
  if (options.dataset) {
    for (const [key, val] of Object.entries(options.dataset)) {
      node.dataset[key] = String(val);
    }
  }
  if (options.onClick) {
    node.addEventListener('click', options.onClick);
  }
  appendChildren(node, children);
  return node;
}

function createOption(value, label) {
  const opt = document.createElement('option');
  opt.value = String(value ?? '');
  opt.textContent = String(label ?? '');
  return opt;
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
  const toastEl = document.getElementById('toast');
  toastEl.textContent = msg;
  toastEl.style.borderColor = isError ? '#ef4444' : '#38bdf8';
  toastEl.classList.remove('hidden');
  clearTimeout(toastEl._timer);
  toastEl._timer = setTimeout(() => toastEl.classList.add('hidden'), 4200);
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
  if (tabId === 'creator') loadCreatorPayouts();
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
    sfSelect.appendChild(createOption(c.slug, c.label));
  }
  clearChildren(pubSelect);
  pubSelect.appendChild(
    createOption(state.identity.did, `My Authenticated DID (${shortDid(state.identity.did)})`),
  );
  clearChildren(ledSelect);
  ledSelect.appendChild(
    createOption(state.identity.did, `My Creator Ledger (${shortDid(state.identity.did)})`),
  );

  document.querySelectorAll('.tab').forEach((btn) => {
    btn.addEventListener('click', () => switchTab(btn.dataset.tab));
  });

  ['searchQuery', 'filterCategory', 'filterMaturity', 'filterStorefront', 'filterCopy', 'filterModify', 'filterTransfer', 'filterDemo'].forEach((id) => {
    const el = document.getElementById(id);
    const onFilterChange = () => loadCatalog({ announce: true });
    el.addEventListener('input', onFilterChange);
    el.addEventListener('change', onFilterChange);
  });

  document.getElementById('checkoutBtn').addEventListener('click', handleCheckout);
  document.getElementById('closeDemoBtn').addEventListener('click', closeDemoModal);
  document.getElementById('demoBuyNowBtn').addEventListener('click', async () => {
    if (state.activeDemoListingId) {
      await addToCart(state.activeDemoListingId, null);
      closeDemoModal();
      switchTab('cart');
    }
  });
  document.getElementById('pubPrice').addEventListener('input', () => updateLiveFeePreview({ announce: true }));
  document.getElementById('publishForm').addEventListener('submit', handlePublishListing);
  document.getElementById('ledgerCreatorSelect').addEventListener('change', loadCreatorPayouts);
  document.getElementById('runPayoutBtn').addEventListener('click', handleRunPayout);
  document.getElementById('runVerifyBtn').addEventListener('click', handleWorldVerify);

  updateLiveFeePreview();
  await Promise.all([loadCatalog(), loadCart(), loadOrders(), loadVerifierView()]);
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
  clearChildren(grid);

  if (!state.listings.length) {
    grid.appendChild(
      el('div', {
        className: 'card muted',
        text: 'No creator-signed listings match your filters.',
      }),
    );
    return;
  }

  for (const l of state.listings) {
    const perms = [
      l.permissions.copy ? 'Copy' : 'No-Copy',
      l.permissions.modify ? 'Modify' : 'No-Mod',
      l.permissions.transfer ? 'Transfer' : 'No-Trans',
    ];
    const ratingText = l.averageRating ? `★ ${l.averageRating} (${l.reviewCount})` : 'No reviews yet';

    const card = el(
      'article',
      { className: 'listing-card' },
      el(
        'div',
        {},
        el(
          'div',
          { className: 'listing-header' },
          el('h3', { className: 'listing-title', text: l.title }),
          el('span', { className: 'price', text: fmtUsd(l.priceCents) }),
        ),
        el(
          'p',
          { className: 'muted' },
          'By ',
          el('strong', { text: l.storefrontName }),
          ` • ${l.category} • ${ratingText}`,
        ),
        el('p', { className: 'muted', text: l.description }),
        el(
          'div',
          { className: 'tags', style: { marginTop: '8px' } },
          el('span', { className: 'badge', text: l.maturityRating }),
          perms.map((p) => el('span', { className: 'badge purple', text: p })),
          l.wasmScriptId ? el('span', { className: 'badge amber', text: 'Remote WASM' }) : null,
          el('span', { className: 'badge green', text: 'DID Signed + Pinned' }),
        ),
        el(
          'p',
          { className: 'muted', style: { marginTop: '8px', fontSize: '0.78rem' } },
          'BLAKE3: ',
          el('code', { text: `${String(l.assetHash || '').slice(0, 18)}…` }),
        ),
      ),
      el(
        'div',
        { className: 'card-actions' },
        l.demoEnabled
          ? el('button', {
              className: 'btn secondary',
              dataset: { demo: l.listingId },
              text: 'Try-On RAM Demo',
              onClick: () => openDemoModal(l.listingId),
            })
          : el('span', { className: 'muted', text: 'Demo disabled' }),
        el('button', {
          className: 'btn primary',
          dataset: { add: l.listingId },
          text: 'Add to Cart',
          onClick: () => addToCart(l.listingId, null),
        }),
        el('button', {
          className: 'btn',
          dataset: { gift: l.listingId },
          text: 'Gift to Friend DID',
          onClick: () => addToCart(l.listingId, state.bootstrap.actors.friend.did),
        }),
      ),
    );
    grid.appendChild(card);
  }
}

async function openDemoModal(listingId) {
  try {
    const { session, stream } = await api('/api/demos/session', {
      method: 'POST',
      body: JSON.stringify({
        listingId,
        ttlSeconds: 300,
      }),
    });
    const listing = state.listings.find((l) => l.listingId === listingId);
    state.activeDemoListingId = listingId;
    document.getElementById('demoModalTitle').textContent = `RAM Try-On Demo — ${listing?.title || listingId}`;
    document.getElementById('demoModalMeta').textContent = `Session ${session.sessionId} • Expires ${new Date(session.token.expiresAt).toLocaleTimeString()} • Cache-Control: no-store`;
    document.getElementById('demoWatermarkOverlay').textContent = stream.watermarkText;

    const detailsEl = document.getElementById('demoTokenDetails');
    clearChildren(detailsEl);
    appendChildren(detailsEl, [
      el('div', {}, el('strong', { text: 'Policy:' }), ' ', el('code', { text: 'volatile-ram-only' })),
      el('div', {}, el('strong', { text: 'Disk Save:' }), ' ', el('code', { text: 'false' }), ' (Blocked)'),
      el(
        'div',
        {},
        el('strong', { text: 'Cipher:' }),
        ' ',
        el('code', { text: stream.encryptedStream.algorithm }),
      ),
      el(
        'div',
        {},
        el('strong', { text: 'Ephemeral Key:' }),
        ' ',
        el('code', { text: `${String(stream.encryptedStream.ephemeralRamKeyBase64Url || '').slice(0, 14)}…` }),
      ),
    ]);

    document.getElementById('demoModal').classList.remove('hidden');
    startDemoCanvas(listing?.previewMeshSpec?.accentColor || '#38bdf8');
  } catch (err) {
    showToast(err.message, true);
  }
}

function startDemoCanvas(accentColor) {
  const canvas = document.getElementById('demoCanvas');
  const ctx = canvas.getContext('2d');
  let angle = 0;
  cancelAnimationFrame(state.demoAnimId);

  function frame() {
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

    angle += 0.015;
    state.demoAnimId = requestAnimationFrame(frame);
  }
  frame();
}

function closeDemoModal() {
  cancelAnimationFrame(state.demoAnimId);
  document.getElementById('demoModal').classList.add('hidden');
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
  clearChildren(listEl);
  clearChildren(totalsEl);

  if (!state.cart.items.length) {
    listEl.appendChild(
      el('p', {
        className: 'muted',
        text: 'Your cart is empty. Browse the Marketplace Catalog to try a RAM demo or add items.',
      }),
    );
    totalsEl.appendChild(el('strong', { text: 'Total: $0.00' }));
    return;
  }

  for (const i of state.cart.items) {
    const card = el(
      'div',
      { className: 'status-card', style: { marginBottom: '10px' } },
      el(
        'div',
        { className: 'row-between' },
        el(
          'div',
          {},
          el('strong', { text: i.title }),
          el(
            'div',
            { className: 'muted' },
            `${i.storefrontName} • Recipient: `,
            el('code', { text: shortDid(i.recipientDid) }),
            i.giftToDid ? [' ', el('span', { className: 'badge purple', text: 'Gift-to-DID' })] : null,
          ),
        ),
        el(
          'div',
          { style: { display: 'flex', alignItems: 'center', gap: '10px' } },
          el('span', { className: 'price', text: fmtUsd(i.priceCents) }),
          el('button', {
            className: 'btn danger',
            dataset: { removeCart: i.cartItemId },
            text: 'Remove',
            onClick: async () => {
              try {
                const { cart } = await api(
                  `/api/cart/items/${encodeURIComponent(i.cartItemId)}`,
                  { method: 'DELETE' },
                );
                state.cart = cart;
                renderCart();
                const remaining = cart.itemCount || 0;
                const remainingText =
                  remaining === 0
                    ? 'Cart is now empty.'
                    : `${remaining} ${remaining === 1 ? 'item' : 'items'} remaining in cart.`;
                announceStatus(`Removed ${i.title || 'item'} from cart. ${remainingText}`);
              } catch (err) {
                showToast(err.message, true);
              }
            },
          }),
        ),
      ),
    );
    listEl.appendChild(card);
  }

  const platformFees = state.cart.items.reduce((s, i) => s + i.feeBreakdown.platformFeeCents, 0);
  const procFees = state.cart.items.reduce((s, i) => s + i.feeBreakdown.processorFeeCents, 0);
  const creatorNet = state.cart.items.reduce((s, i) => s + i.feeBreakdown.creatorNetCents, 0);

  appendChildren(totalsEl, [
    el(
      'div',
      { className: 'row-between' },
      el('span', { text: `Items (${state.cart.itemCount})` }),
      el('strong', { text: fmtUsd(state.cart.totalCents) }),
    ),
    el(
      'div',
      { className: 'row-between muted' },
      el('span', { text: 'Hub Commission (10%)' }),
      el('span', { text: fmtUsd(platformFees) }),
    ),
    el(
      'div',
      { className: 'row-between muted' },
      el('span', { text: 'Delegated Processor Fee' }),
      el('span', { text: fmtUsd(procFees) }),
    ),
    el(
      'div',
      { className: 'row-between muted' },
      el('span', { text: 'Creator Net (7d Escrow)' }),
      el('span', { text: fmtUsd(creatorNet) }),
    ),
  ]);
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
    clearChildren(resultBox);
    const receiptPre = el('pre', { className: 'code-block' });
    receiptPre.textContent = JSON.stringify(data.licenses[0].receipt, null, 2);
    appendChildren(resultBox, [
      el('div', { className: 'badge green', text: `Payment Settled (${data.settlement.settlementRef})` }),
      el(
        'p',
        { className: 'muted', style: { marginTop: '8px' } },
        'Atomically minted ',
        el('strong', { text: String(data.licenses.length) }),
        ' Ed25519-signed DID License Receipt(s):',
      ),
      receiptPre,
    ]);
    const licCount = data.licenses.length;
    showToast(`Order ${data.order.orderId} settled and DID licenses minted!`, false, { announce: false });
    announceStatus(
      `Payment settled for order ${data.order.orderId}. Minted ${licCount} DID ${licCount === 1 ? 'license' : 'licenses'}.`,
    );
    await Promise.all([loadCart(), loadOrders(), loadVerifierView()]);
  } catch (err) {
    resultBox.classList.remove('hidden');
    clearChildren(resultBox);
    appendChildren(resultBox, [
      el('div', { className: 'badge red', text: 'Checkout Declined — Atomic Rollback' }),
      el('p', { className: 'muted', text: `${err.message}. Zero DID licenses were minted.` }),
    ]);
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
  clearChildren(toggleEl);

  for (const sf of bootstrapFresh.storefronts) {
    const btn = el(
      'button',
      {
        className: 'btn',
        dataset: { toggleNode: sf.creatorDid, online: String(sf.creatorNodeOnline) },
        onClick: async () => {
          try {
            const nextOnline = btn.dataset.online !== 'true';
            await api('/api/creators/node-status', {
              method: 'POST',
              body: JSON.stringify({ creatorDid: btn.dataset.toggleNode, online: nextOnline }),
            });
            showToast(`Creator node switched ${nextOnline ? 'ONLINE' : 'OFFLINE'}`);
            await loadOrders();
          } catch (err) {
            showToast(err.message, true);
          }
        },
      },
      el('span', { className: `dot ${sf.creatorNodeOnline ? 'online' : 'offline'}` }),
      ` ${sf.name} Node: `,
      el('strong', { text: sf.creatorNodeOnline ? 'ONLINE' : 'OFFLINE' }),
    );
    toggleEl.appendChild(btn);
  }

  const listEl = document.getElementById('inventoryList');
  clearChildren(listEl);

  if (!state.inventory.length) {
    listEl.appendChild(
      el('div', {
        className: 'card muted',
        text: 'No purchased DID licenses yet. Complete checkout in Tab 2 to test redelivery and refunds.',
      }),
    );
    return;
  }

  for (const lic of state.inventory) {
    const receiptPre = el('pre', { className: 'code-block' });
    receiptPre.textContent = JSON.stringify(lic.receipt, null, 2);

    const card = el(
      'div',
      { className: 'card' },
      el(
        'div',
        { className: 'row-between' },
        el(
          'div',
          {},
          el(
            'h3',
            { style: { margin: '0' } },
            `${lic.listingTitle} `,
            el('span', {
              className: `badge ${lic.revoked ? 'red' : 'green'}`,
              text: lic.revoked ? 'REVOKED (REFUNDED)' : 'ACTIVE DID LICENSE',
            }),
            lic.isGift ? [' ', el('span', { className: 'badge purple', text: 'GIFT' })] : null,
          ),
          el(
            'p',
            { className: 'muted' },
            'License: ',
            el('code', { text: lic.licenseId }),
            ' • Order: ',
            el('code', { text: lic.orderId }),
            ' • Owner DID: ',
            el('code', { text: shortDid(lic.buyerDid) }),
            ' • Creator Node: ',
            el('strong', { text: lic.creatorNodeOnline ? 'Online' : 'Offline (Hub Mirror Active)' }),
          ),
        ),
        el(
          'div',
          { className: 'card-actions' },
          el('button', {
            className: 'btn primary',
            dataset: { redeliver: lic.licenseId },
            text: 'Self-Service Redelivery',
            onClick: () => handleRedelivery(lic.licenseId),
          }),
          !lic.revoked
            ? el('button', {
                className: 'btn danger',
                dataset: { refund: lic.licenseId },
                text: 'Request Refund (Escrow)',
                onClick: () => handleRefund(lic.licenseId),
              })
            : null,
        ),
      ),
      el(
        'details',
        { style: { marginTop: '10px' } },
        el(
          'summary',
          {},
          'View Signed DID License Receipt (',
          el('code', { text: 'linkpoint.worlds/license/v1' }),
          ')',
        ),
        receiptPre,
      ),
    );
    listEl.appendChild(card);
  }
}

async function handleRedelivery(licenseId) {
  const out = document.getElementById('redeliveryOutput');
  try {
    const res = await api(`/api/licenses/${encodeURIComponent(licenseId)}/redeliver`, {
      method: 'POST',
      body: JSON.stringify({}),
    });
    out.classList.remove('hidden');
    clearChildren(out);
    appendChildren(out, [
      el('div', { className: 'badge green', text: 'Encrypted Stream Delivered from Pinned Mirror' }),
      el('h3', {
        style: { margin: '8px 0 4px' },
        text: `${res.listingTitle} (Redelivery #${res.redeliveryCount})`,
      }),
      el(
        'p',
        { className: 'muted' },
        'Source: ',
        el('strong', { text: res.servedFrom }),
        ' • Cipher: ',
        el('code', { text: res.encryptedStream.algorithm }),
        ' • BLAKE3: ',
        el('code', { text: `${String(res.encryptedStream.blake3Hash || '').slice(0, 24)}…` }),
        ` • Size: ${res.encryptedStream.sizeBytes} bytes`,
      ),
    ]);
    showToast(`Redelivered encrypted asset from ${res.servedFrom}`, false, { announce: false });
    announceStatus(
      `Redelivered ${res.listingTitle} from ${res.servedFrom} (redelivery #${res.redeliveryCount}).`,
    );
    await loadOrders();
  } catch (err) {
    out.classList.remove('hidden');
    clearChildren(out);
    appendChildren(out, [
      el('div', { className: 'badge red', text: 'Redelivery Blocked' }),
      el('p', { className: 'muted', text: err.message }),
    ]);
    showToast(err.message, true, { announce: false });
    announceAlert(`Redelivery blocked: ${err.message}`);
  }
}

async function handleRefund(licenseId) {
  try {
    const res = await api(`/api/licenses/${encodeURIComponent(licenseId)}/refund`, {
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
  const feeEl = document.getElementById('liveFeeSplit');
  clearChildren(feeEl);
  appendChildren(feeEl, [
    el('strong', { text: 'Published Fee Split Preview:' }),
    ` Gross ${fmtUsd(cents)} → Hub Fee (10%): ${fmtUsd(platformFee)} • Processor (2.9%+$0.30): ${fmtUsd(procFee)} • `,
    el('strong', { text: `Creator Net: ${fmtUsd(net)}` }),
  ]);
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
    await loadCatalog();
  } catch (err) {
    showToast(err.message, true);
  }
}

async function loadCreatorPayouts() {
  const summary = await api('/api/creators/payouts');

  const feeScheduleBox = document.getElementById('feeScheduleBox');
  clearChildren(feeScheduleBox);
  appendChildren(feeScheduleBox, [
    el('strong', { text: `Commission Schedule (${summary.schedule.version}):` }),
    ` ${summary.schedule.description}`,
    el('br'),
    el(
      'span',
      { className: 'muted' },
      'Connected Processor Account: ',
      el('code', { text: summary.connectedAccount.processorAccountId }),
      ` (${summary.connectedAccount.kycStatus} • ${summary.connectedAccount.taxFormDelegated})`,
    ),
  ]);

  const balancesEl = document.getElementById('creatorBalances');
  clearChildren(balancesEl);
  appendChildren(balancesEl, [
    el(
      'div',
      { className: 'kpi' },
      el('div', { className: 'label', text: 'Escrow Held (7d Window)' }),
      el('div', { className: 'val', text: fmtUsd(summary.balances.escrowHeldCents) }),
    ),
    el(
      'div',
      { className: 'kpi' },
      el('div', { className: 'label', text: 'Paid Out via Processor' }),
      el('div', {
        className: 'val',
        style: { color: '#4ade80' },
        text: fmtUsd(summary.balances.paidOutCents),
      }),
    ),
    el(
      'div',
      { className: 'kpi' },
      el('div', { className: 'label', text: 'Cleared Ready' }),
      el('div', { className: 'val', text: fmtUsd(summary.balances.clearedReadyCents) }),
    ),
    el(
      'div',
      { className: 'kpi' },
      el('div', { className: 'label', text: 'Refunded / Reversed' }),
      el('div', {
        className: 'val',
        style: { color: '#f87171' },
        text: fmtUsd(summary.balances.refundedCents),
      }),
    ),
  ]);
  const listEl = document.getElementById('creatorLedgerList');
  clearChildren(listEl);
  if (!summary.ledger.length) {
    listEl.appendChild(el('p', { className: 'muted', text: 'No sales recorded for this creator yet.' }));
  } else {
    for (const e of summary.ledger) {
      const badgeTone = e.status === 'paid_out' ? 'green' : e.status === 'refunded' ? 'red' : 'amber';
      listEl.appendChild(
        el(
          'div',
          { className: 'status-card' },
          el(
            'div',
            { className: 'row-between' },
            el('strong', { text: e.listingTitle }),
            el('span', { className: `badge ${badgeTone}`, text: String(e.status || '').toUpperCase() }),
          ),
          el(
            'div',
            { className: 'muted' },
            `Gross ${fmtUsd(e.grossAmountCents)} • Net ${fmtUsd(e.creatorNetCents)} • License `,
            el('code', { text: e.licenseId }),
          ),
        ),
      );
    }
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
  clearChildren(crlList);
  if (!revocationList.entries.length) {
    crlList.appendChild(
      el('p', {
        className: 'muted',
        text: 'No revoked licenses yet. Process a refund in Tab 3 to append to the signed CRL.',
      }),
    );
  } else {
    for (const e of revocationList.entries) {
      crlList.appendChild(
        el(
          'div',
          { className: 'status-card blocked' },
          el('strong', {}, 'Revoked License: ', el('code', { text: e.licenseId })),
          el(
            'div',
            { className: 'muted' },
            'Reason: ',
            el('strong', { text: e.reason }),
            ` • Revoked at ${new Date(e.revokedAt).toLocaleTimeString()}`,
          ),
        ),
      );
    }
  }

  const sel = document.getElementById('verifyLicenseSelect');
  const prev = sel.value;
  clearChildren(sel);
  if (inventory.length) {
    for (const l of inventory) {
      sel.appendChild(
        createOption(
          l.licenseId,
          `${l.listingTitle} (${l.licenseId}) — ${l.revoked ? 'REVOKED' : 'ACTIVE'}`,
        ),
      );
    }
  } else {
    sel.appendChild(createOption('', '(Purchase an item first to test verification)'));
  }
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
    const resultsEl = document.getElementById('verifierResults');
    clearChildren(resultsEl);
    appendChildren(resultsEl, [
      el(
        'div',
        { className: `status-card ${k.allowed ? 'ok' : 'blocked'}` },
        el(
          'div',
          { className: 'row-between' },
          el('strong', { text: `Decryption Key Request (${data.worldName})` }),
          el('span', { className: `badge ${k.allowed ? 'green' : 'red'}`, text: k.code }),
        ),
        el('p', { className: 'muted', text: k.reason }),
      ),
      el(
        'div',
        { className: `status-card ${w.executed ? 'ok' : 'blocked'}` },
        el(
          'div',
          { className: 'row-between' },
          el('strong', {}, 'Remote WASM Script Execution (', el('code', { text: w.scriptId }), ')'),
          el('span', { className: `badge ${w.executed ? 'green' : 'red'}`, text: w.code }),
        ),
        el('p', { className: 'muted', text: w.executed ? w.output.effect : w.reason }),
      ),
    ]);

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

if (typeof document !== 'undefined') {
  init();
}

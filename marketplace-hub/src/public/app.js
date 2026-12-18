import { blake3Hex } from '/crypto/blake3.mjs';
import { createTabsController } from '/components/tabs.js';
import { announceStatus, announceAlert } from '/announcer.js';

const BASE58_ALPHABET = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';

const PAYMENT_METHOD_TOKENS = {
  visa_4242: 'pm_tok_visa_4242',
  apple_pay: 'pm_tok_applepay_9911',
};

const DEV_TEST_PAYMENT_TOKENS = [
  { value: 'pm_tok_visa_4242', label: 'pm_tok_visa_4242 — Visa ending 4242 (Settles)' },
  { value: 'pm_tok_applepay_9911', label: 'pm_tok_applepay_9911 — Apple Pay Token (Settles)' },
  { value: 'pm_tok_decline_0002', label: 'pm_tok_decline_0002 — Declined Card (Tests Atomic Rollback)' },
];

function escapeHtml(value) {
  return String(value ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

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
  activeRole: 'buyer',
  activeTabByRole: {
    buyer: 'catalog',
    creator: 'creator-publish',
  },
  devInspectorOpen: false,
  listings: [],
  lastCatalogCount: null,
  cart: { items: [], totalCents: 0, itemCount: 0 },
  inventory: [],
  demoAnimId: null,
  demoAnimPaused: false,
  demoAnimAngle: 0,
  demoAccentColor: '#38bdf8',
  demoOpener: null,
  demoSkipFocusRestore: false,
  activeDemoListingId: null,
  activeGiftListingId: null,
};

const fmtUsd = (cents) => `$${(cents / 100).toFixed(2)}`;

function cleanContactLabel(label) {
  return String(label || '').replace(/\s*\(Gift Recipient\)\s*$/i, '').trim() || 'Friend';
}

function getGiftContacts() {
  if (!state.bootstrap?.actors) return [];
  const contacts = [];
  if (state.bootstrap.actors.friend) {
    contacts.push({
      did: state.bootstrap.actors.friend.did,
      label: cleanContactLabel(state.bootstrap.actors.friend.label),
    });
  }
  for (const creator of state.bootstrap.actors.creators || []) {
    contacts.push({
      did: creator.did,
      label: creator.label,
    });
  }
  return contacts;
}

function resolveDisplayName(did) {
  if (!did) return 'Marketplace Member';
  const buyerLabel = state.bootstrap?.actors?.buyer?.label || 'Maya Explorer';
  if (did === state.identity?.did || did === state.bootstrap?.actors?.buyer?.did) {
    return buyerLabel;
  }
  if (did === state.bootstrap?.actors?.friend?.did) {
    return cleanContactLabel(state.bootstrap.actors.friend.label);
  }
  const creator = (state.bootstrap?.actors?.creators || []).find((c) => c.did === did);
  if (creator) return creator.label;
  return 'Marketplace Member';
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

const panelLoadState = new Map();

function beginPanelLoad(key) {
  const prev = panelLoadState.get(key);
  if (prev) {
    prev.controller.abort();
  }
  const seq = (prev?.seq || 0) + 1;
  const controller = new AbortController();
  panelLoadState.set(key, { seq, controller });
  return {
    signal: controller.signal,
    isStale: () => controller.signal.aborted || panelLoadState.get(key)?.seq !== seq,
  };
}

const tabsControllers = {
  buyer: null,
  creator: null,
};

function hideRolePanels(role) {
  const navId = role === 'creator' ? 'creatorTabs' : 'buyerTabs';
  const nav = document.getElementById(navId);
  if (!nav) return;
  nav.querySelectorAll('[role="tab"]').forEach((tab) => {
    const panelId = tab.getAttribute('aria-controls');
    const panel = panelId ? document.getElementById(panelId) : null;
    if (panel) {
      panel.classList.remove('active');
      panel.hidden = true;
      panel.setAttribute('hidden', '');
    }
  });
}

function handleTabActivated(role, tabId) {
  state.activeTabByRole[role] = tabId;
  if (!state.authToken) return;
  if (tabId === 'cart') loadCart();
  if (tabId === 'orders') loadOrders();
  if (tabId === 'creator-payouts') loadCreatorPayouts();
}

function switchRole(role, { tabId = null, focus = false } = {}) {
  const nextRole = role === 'creator' ? 'creator' : 'buyer';
  const prevRole = nextRole === 'creator' ? 'buyer' : 'creator';
  state.activeRole = nextRole;
  const isBuyer = state.activeRole === 'buyer';

  const buyerBtn = document.getElementById('roleBuyerBtn');
  const creatorBtn = document.getElementById('roleCreatorBtn');
  buyerBtn.classList.toggle('active', isBuyer);
  buyerBtn.setAttribute('aria-pressed', String(isBuyer));
  creatorBtn.classList.toggle('active', !isBuyer);
  creatorBtn.setAttribute('aria-pressed', String(!isBuyer));

  document.getElementById('buyerTabs').classList.toggle('hidden', !isBuyer);
  document.getElementById('creatorTabs').classList.toggle('hidden', isBuyer);

  hideRolePanels(prevRole);
  switchTab(tabId || state.activeTabByRole[state.activeRole], { focus });
}

async function setDevInspectorOpen(open) {
  state.devInspectorOpen = Boolean(open);
  const drawer = document.getElementById('devInspectorDrawer');
  const toggleBtn = document.getElementById('devInspectorToggle');
  drawer.classList.toggle('hidden', !state.devInspectorOpen);
  drawer.setAttribute('aria-hidden', String(!state.devInspectorOpen));
  toggleBtn.setAttribute('aria-expanded', String(state.devInspectorOpen));

  if (state.devInspectorOpen) {
    renderDevInspectorStaticInfo();
    await Promise.all([loadCreatorNodeToggles(), loadVerifierView()]);
    drawer.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
  }
}

function renderDevInspectorStaticInfo() {
  document.getElementById('devSessionDid').textContent = state.identity?.did || '—';
  document.getElementById('devSessionRole').textContent = state.authRole || 'user';
  document.getElementById('devHubDid').textContent = state.bootstrap?.hubDid || '—';
  document.getElementById('crlHubDid').textContent = state.bootstrap?.hubDid || '—';

  const tokenSelect = document.getElementById('devPaymentTokenSelect');
  if (!tokenSelect.options.length) {
    tokenSelect.innerHTML = DEV_TEST_PAYMENT_TOKENS.map(
      (opt) => `<option value="${escapeHtml(opt.value)}">${escapeHtml(opt.label)}</option>`,
    ).join('');
  }
}

function switchTab(tabId, options = {}) {
  const activeController = tabsControllers[state.activeRole];
  if (activeController?.activate(tabId, options)) {
    return;
  }
  for (const [role, controller] of Object.entries(tabsControllers)) {
    if (role !== state.activeRole && controller?.activate(tabId, options)) {
      return;
    }
  }
}

async function init() {
  const buyerTablist = document.getElementById('buyerTabs');
  if (buyerTablist) {
    tabsControllers.buyer = createTabsController(buyerTablist, {
      onActivate: (tabId) => handleTabActivated('buyer', tabId),
    });
  }
  const creatorTablist = document.getElementById('creatorTabs');
  if (creatorTablist) {
    tabsControllers.creator = createTabsController(creatorTablist, {
      onActivate: (tabId) => handleTabActivated('creator', tabId),
    });
  }
  hideRolePanels('creator');

  state.bootstrap = await api('/api/bootstrap');
  await authenticateBrowserSession();

  const buyerLabel = state.bootstrap.actors.buyer.label;
  document.getElementById('activeBuyerName').textContent = buyerLabel;

  // Populate storefront filter and creator selects with human-readable names
  const sfSelect = document.getElementById('filterStorefront');
  const pubSelect = document.getElementById('pubCreatorDid');
  const ledSelect = document.getElementById('ledgerCreatorSelect');
  for (const c of state.bootstrap.actors.creators) {
    sfSelect.insertAdjacentHTML('beforeend', `<option value="${escapeHtml(c.slug)}">${escapeHtml(c.label)}</option>`);
  }
  pubSelect.innerHTML = `<option value="${escapeHtml(state.identity.did)}">My Storefront (${escapeHtml(buyerLabel)})</option>`;
  ledSelect.innerHTML = `<option value="${escapeHtml(state.identity.did)}">My Storefront (${escapeHtml(buyerLabel)})</option>`;

  // Role switcher
  document.getElementById('roleBuyerBtn').addEventListener('click', () => switchRole('buyer'));
  document.getElementById('roleCreatorBtn').addEventListener('click', () => switchRole('creator'));

  // Catalog filters
  [
    'searchQuery',
    'filterCategory',
    'filterMaturity',
    'filterStorefront',
    'filterSort',
    'filterMinPrice',
    'filterMaxPrice',
    'filterFreeOnly',
    'filterCopy',
    'filterModify',
    'filterTransfer',
    'filterDemo',
  ].forEach((id) => {
    const el = document.getElementById(id);
    const onFilterChange = () => loadCatalog({ announce: true });
    el.addEventListener('input', onFilterChange);
    el.addEventListener('change', onFilterChange);
  });

  // Buyer Checkout & Modals
  const demoModal = document.getElementById('demoModal');
  document.getElementById('checkoutBtn').addEventListener('click', handleBuyerCheckout);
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
      switchRole('buyer', { tabId: 'cart', focus: true });
    }
  });
  // Gift Modal
  document.getElementById('closeGiftBtn').addEventListener('click', closeGiftModal);
  document.getElementById('cancelGiftBtn').addEventListener('click', closeGiftModal);
  document.getElementById('giftModal').addEventListener('click', (e) => {
    if (e.target.id === 'giftModal') closeGiftModal();
  });
  document.getElementById('giftForm').addEventListener('submit', handleConfirmGift);

  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') {
      closeGiftModal();
    }
  });

  // Creator Studio
  document.getElementById('pubPrice').addEventListener('input', () => updateLiveFeePreview({ announce: true }));
  document.getElementById('publishForm').addEventListener('submit', handlePublishListing);
  document.getElementById('ledgerCreatorSelect').addEventListener('change', loadCreatorPayouts);

  // Developer Inspector
  document.getElementById('devInspectorToggle').addEventListener('click', () => {
    setDevInspectorOpen(!state.devInspectorOpen);
  });
  document.getElementById('closeDevInspectorBtn').addEventListener('click', () => {
    setDevInspectorOpen(false);
  });
  document.getElementById('devTestCheckoutBtn').addEventListener('click', handleDevTestCheckout);
  document.getElementById('runPayoutBtn').addEventListener('click', handleRunPayout);
  document.getElementById('runVerifyBtn').addEventListener('click', handleWorldVerify);

  updateLiveFeePreview();
  await Promise.all([loadCatalog(), loadCart(), loadOrders()]);

  // Open Developer Inspector automatically when ?dev=1 is present
  const urlParams = new URLSearchParams(window.location.search);
  if (urlParams.get('dev') === '1') {
    await setDevInspectorOpen(true);
  }
}

async function loadCatalog({ announce = false } = {}) {
  const { signal, isStale } = beginPanelLoad('catalog');
  const params = new URLSearchParams();
  const q = document.getElementById('searchQuery').value.trim();
  if (q) params.set('q', q);
  params.set('category', document.getElementById('filterCategory').value);
  params.set('maturityRating', document.getElementById('filterMaturity').value);
  const sf = document.getElementById('filterStorefront').value;
  if (sf) params.set('storefront', sf);
  const sort = document.getElementById('filterSort').value;
  if (sort) params.set('sort', sort);
  const minPriceVal = document.getElementById('filterMinPrice').value.trim();
  if (minPriceVal !== '' && Number.isFinite(Number(minPriceVal)) && Number(minPriceVal) >= 0) {
    params.set('minPriceCents', String(Math.round(Number(minPriceVal) * 100)));
  }
  const maxPriceVal = document.getElementById('filterMaxPrice').value.trim();
  if (maxPriceVal !== '' && Number.isFinite(Number(maxPriceVal)) && Number(maxPriceVal) >= 0) {
    params.set('maxPriceCents', String(Math.round(Number(maxPriceVal) * 100)));
  }
  if (document.getElementById('filterFreeOnly').checked) params.set('freeOnly', 'true');
  if (document.getElementById('filterCopy').checked) params.set('copy', 'true');
  if (document.getElementById('filterModify').checked) params.set('modify', 'true');
  if (document.getElementById('filterTransfer').checked) params.set('transfer', 'true');
  if (document.getElementById('filterDemo').checked) params.set('demoOnly', 'true');

  let data;
  try {
    data = await api(`/api/listings?${params.toString()}`, { signal });
  } catch (err) {
    if (err.name === 'AbortError') return;
    throw err;
  }
  if (isStale()) return;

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
    grid.innerHTML = `<div class="card muted">No listings match your filters.</div>`;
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
      const isFree = l.priceCents === 0;
      return `
        <article class="listing-card">
          <div>
            <div class="listing-header">
              <h3 class="listing-title">${escapeHtml(l.title)}</h3>
              <span class="price ${isFree ? 'free' : ''}">${isFree ? 'FREE' : fmtUsd(l.priceCents)}</span>
            </div>
            <p class="muted">By <strong>${escapeHtml(l.storefrontName)}</strong> • ${escapeHtml(l.category)} • ${escapeHtml(ratingText)}</p>
            <p class="muted">${escapeHtml(l.description)}</p>
            <div class="tags" style="margin-top:8px;">
              ${isFree ? '<span class="badge green">Free</span>' : ''}
              <span class="badge">${escapeHtml(l.maturityRating)}</span>
              ${perms.map((p) => `<span class="badge purple">${escapeHtml(p)}</span>`).join('')}
              ${l.wasmScriptId ? `<span class="badge amber">Interactive</span>` : ''}
              <span class="badge green">Verified Creator</span>
            </div>
          </div>
          <div class="card-actions">
            ${l.demoEnabled ? `<button class="btn secondary" data-demo="${escapeHtml(l.listingId)}">Try On</button>` : `<span class="muted">Preview unavailable</span>`}
            <button class="btn primary" data-add="${escapeHtml(l.listingId)}">Add to Cart</button>
            <button class="btn" data-gift="${escapeHtml(l.listingId)}">Gift</button>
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
    b.addEventListener('click', () => openGiftModal(b.dataset.gift)),
  );
}

async function openDemoModal(listingId, openerEl = document.activeElement) {
  const opener = openerEl instanceof HTMLElement ? openerEl : document.activeElement;
  try {
    const { session } = await api('/api/demos/session', {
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
    const perms = listing
      ? [
          listing.permissions.copy ? 'Copy' : 'No-Copy',
          listing.permissions.modify ? 'Modify' : 'No-Mod',
          listing.permissions.transfer ? 'Transfer' : 'No-Trans',
        ].join(' / ')
      : 'Standard';

    document.getElementById('demoModalTitle').textContent = `Try-On Preview — ${listingTitle}`;
    document.getElementById('demoModalMeta').textContent = `Live preview • Available until ${new Date(session.token.expiresAt).toLocaleTimeString()}`;
    document.getElementById('demoWatermarkOverlay').textContent = 'PREVIEW';
    document.getElementById('demoItemDetails').innerHTML = `
      <div><strong>Creator:</strong> ${escapeHtml(listing?.storefrontName || 'Verified Creator')}</div>
      <div><strong>Category:</strong> ${escapeHtml(listing?.category || '3D Item')}</div>
      <div><strong>Price:</strong> ${listing ? fmtUsd(listing.priceCents) : '—'}</div>
      <div><strong>Permissions:</strong> ${escapeHtml(perms)}</div>
    `;
    const canvas = document.getElementById('demoCanvas');
    const canvasDesc = `Interactive 3D wireframe preview of ${listingTitle} (${listing?.category || '3D asset'})`;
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

function openGiftModal(listingId) {
  const listing = state.listings.find((l) => l.listingId === listingId);
  if (!listing) return;
  state.activeGiftListingId = listingId;

  const contacts = getGiftContacts();
  const selectEl = document.getElementById('giftRecipientSelect');
  selectEl.innerHTML = contacts
    .map((c) => `<option value="${escapeHtml(c.did)}">${escapeHtml(c.label)}</option>`)
    .join('');

  document.getElementById('giftModalItemSummary').textContent = `${listing.title} (${fmtUsd(listing.priceCents)}) — Select a recipient below.`;
  document.getElementById('giftModal').classList.remove('hidden');
}

function closeGiftModal() {
  state.activeGiftListingId = null;
  document.getElementById('giftModal').classList.add('hidden');
}

async function handleConfirmGift(e) {
  e.preventDefault();
  if (!state.activeGiftListingId) return;
  const selectEl = document.getElementById('giftRecipientSelect');
  const recipientDid = selectEl.value;
  const recipientName = selectEl.options[selectEl.selectedIndex]?.textContent || 'your friend';
  const listingId = state.activeGiftListingId;
  closeGiftModal();
  await addToCart(listingId, recipientDid, recipientName);
}

async function addToCart(listingId, giftToDid, recipientName = null) {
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
    if (giftToDid) {
      const targetName = recipientName || resolveDisplayName(giftToDid);
      showToast(`Added gift for ${targetName} to your cart!`);
    } else {
      showToast('Added item to your cart!');
    }
  } catch (err) {
    showToast(err.message, true);
  }
}

async function loadCart() {
  const { signal, isStale } = beginPanelLoad('cart');
  let cart;
  try {
    ({ cart } = await api('/api/cart', { signal }));
  } catch (err) {
    if (err.name === 'AbortError') return;
    throw err;
  }
  if (isStale()) return;
  state.cart = cart;
  renderCart();
}

function renderCart() {
  document.getElementById('cartCountBadge').textContent = String(state.cart.itemCount || 0);
  const listEl = document.getElementById('cartItemsList');
  const totalsEl = document.getElementById('checkoutTotals');
  const paymentMethodField = document.getElementById('paymentMethodField');
  const checkoutBtn = document.getElementById('checkoutBtn');

  if (!state.cart.items.length) {
    listEl.innerHTML = `<p class="muted">Your cart is empty. Browse the Catalog to try on items or add them to your cart.</p>`;
    totalsEl.innerHTML = `
      <div class="row-between"><span>Subtotal (0 items)</span><span>$0.00</span></div>
      <div class="row-between total-divider"><strong>Total</strong><strong>$0.00</strong></div>
    `;
    if (paymentMethodField) paymentMethodField.classList.remove('hidden');
    checkoutBtn.textContent = 'Complete Purchase';
    return;
  }

  const isFreeCart = state.cart.totalCents === 0;
  if (paymentMethodField) paymentMethodField.classList.toggle('hidden', isFreeCart);
  checkoutBtn.textContent = isFreeCart ? 'Claim Free Items' : 'Complete Purchase';

  listEl.innerHTML = state.cart.items
    .map((i) => {
      const recipientName = resolveDisplayName(i.recipientDid);
      const recipientText = i.giftToDid
        ? `Gift for: <strong>${escapeHtml(recipientName)}</strong> <span class="badge purple">Gift</span>`
        : `For: <strong>${escapeHtml(recipientName)}</strong>`;
      const isFree = i.priceCents === 0;
      return `
        <div class="status-card" style="margin-bottom:10px;">
          <div class="row-between">
            <div>
              <strong>${escapeHtml(i.title)}</strong>
              <div class="muted">${escapeHtml(i.storefrontName)} • ${recipientText} ${isFree ? '<span class="badge green">Free</span>' : ''}</div>
            </div>
            <div style="display:flex;align-items:center;gap:10px;">
              <span class="price ${isFree ? 'free' : ''}">${isFree ? 'FREE' : fmtUsd(i.priceCents)}</span>
              <button class="btn danger" data-remove-cart="${escapeHtml(i.cartItemId)}">Remove</button>
            </div>
          </div>
        </div>
      `;
    })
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

  const itemLabel = state.cart.itemCount === 1 ? '1 item' : `${state.cart.itemCount} items`;
  totalsEl.innerHTML = `
    <div class="row-between"><span>Subtotal (${itemLabel})</span><span>${fmtUsd(state.cart.totalCents)}</span></div>
    <div class="row-between total-divider"><strong>Total</strong><strong>${fmtUsd(state.cart.totalCents)}</strong></div>
  `;
}

async function executeCheckout(paymentMethodToken, targetResultBox) {
  const resultBox = targetResultBox || document.getElementById('checkoutResult');
  try {
    const payload = paymentMethodToken ? { paymentMethodToken } : {};
    const data = await api('/api/checkout', {
      method: 'POST',
      body: JSON.stringify(payload),
    });
    const isFreeOrder = data.order.totalCents === 0;
    const itemCount = data.licenses.length;
    const itemWord = itemCount === 1 ? 'item has' : 'items have';
    resultBox.classList.remove('hidden');
    resultBox.innerHTML = `
      <div class="badge green">${isFreeOrder ? 'Free Items Claimed' : 'Order Confirmed'}</div>
      <p class="muted" style="margin-top:8px;">
        ${isFreeOrder ? 'Your free order' : 'Thank you for your purchase! Order'} <strong>${escapeHtml(data.order.orderId)}</strong> is complete, and ${itemCount} ${itemWord} been delivered to your inventory.
      </p>
      <details style="margin-top:10px;">
        <summary>Order receipt details</summary>
        ${renderCodeBlock(data.licenses[0].receipt, 'Order receipt JSON')}
      </details>
    `;
    showToast(
      isFreeOrder
        ? `Free items claimed! ${itemCount} ${itemWord} been added to your inventory.`
        : `Order confirmed! ${itemCount} ${itemWord} been added to your inventory.`,
      false,
      { announce: false },
    );
    announceStatus(
      `Order ${data.order.orderId} confirmed. ${itemCount} ${itemWord} been delivered to your inventory.`,
    );
    await Promise.all([
      loadCart(),
      loadOrders(),
      loadCatalog(),
      state.devInspectorOpen ? loadVerifierView() : Promise.resolve(),
    ]);
  } catch (err) {
    resultBox.classList.remove('hidden');
    resultBox.innerHTML = `
      <div class="badge red">Payment Declined</div>
      <p class="muted" style="margin-top:8px;">${escapeHtml(err.message)}. Your cart was not charged and no items were issued.</p>
    `;
    showToast(err.message, true, { announce: false });
    announceAlert(`Payment declined: ${err.message}. Your cart was not charged and no items were issued.`);
  }
}

async function handleBuyerCheckout() {
  const isFreeCart = state.cart.items.length > 0 && state.cart.totalCents === 0;
  if (isFreeCart) {
    await executeCheckout(null, document.getElementById('checkoutResult'));
    return;
  }
  const methodKey = document.getElementById('paymentMethodSelect').value;
  const token = PAYMENT_METHOD_TOKENS[methodKey] || PAYMENT_METHOD_TOKENS.visa_4242;
  await executeCheckout(token, document.getElementById('checkoutResult'));
}

async function handleDevTestCheckout() {
  const token = document.getElementById('devPaymentTokenSelect').value;
  await executeCheckout(token, document.getElementById('devCheckoutResult'));
}

async function loadOrders() {
  const { signal, isStale } = beginPanelLoad('orders');
  let data;
  try {
    data = await api('/api/orders', { signal });
  } catch (err) {
    if (err.name === 'AbortError') return;
    throw err;
  }
  if (isStale()) return;
  state.inventory = data.inventory;

  const listEl = document.getElementById('inventoryList');
  if (!state.inventory.length) {
    listEl.innerHTML = `<div class="card muted">You haven't purchased any items yet. Browse the Catalog to find something you like.</div>`;
    return;
  }

  listEl.innerHTML = state.inventory
    .map(
      (lic) => `
      <div class="card">
        <div class="row-between">
          <div>
            <h3 style="margin:0;">${escapeHtml(lic.listingTitle)}
              <span class="badge ${lic.revoked ? 'red' : 'green'}">${lic.revoked ? 'Refunded' : 'Active'}</span>
              ${lic.priceCents === 0 ? '<span class="badge green">Free</span>' : ''}
              ${lic.isGift ? '<span class="badge purple">Gift</span>' : ''}
            </h3>
            <p class="muted">
              Order ${escapeHtml(lic.orderId)} • Owner: <strong>${escapeHtml(resolveDisplayName(lic.buyerDid))}</strong>
            </p>
          </div>
          <div class="card-actions">
            <button class="btn primary" data-redeliver="${escapeHtml(lic.licenseId)}">Redeliver Item</button>
            ${!lic.revoked && lic.priceCents > 0 ? `<button class="btn danger" data-refund="${escapeHtml(lic.licenseId)}">Request Refund</button>` : ''}
          </div>
        </div>
        <details style="margin-top:10px;">
          <summary>Receipt details</summary>
          ${renderCodeBlock(lic.receipt, `Receipt JSON for ${lic.listingTitle}`)}
        </details>
      </div>
    `,
    )
    .join('');

  listEl.querySelectorAll('[data-redeliver]').forEach((b) =>
    b.addEventListener('click', () => handleRedelivery(b.dataset.redeliver)),
  );
  listEl.querySelectorAll('[data-refund]').forEach((b) =>
    b.addEventListener('click', () => handleRefund(b.dataset.refund)),
  );
}

async function handleRedelivery(licenseId) {
  const out = document.getElementById('redeliveryOutput');
  try {
    const res = await api(`/api/licenses/${licenseId}/redeliver`, {
      method: 'POST',
      body: JSON.stringify({}),
    });
    out.classList.remove('hidden');
    out.innerHTML = `
      <div class="badge green">Item Redelivered</div>
      <h3 style="margin:8px 0 4px;">${escapeHtml(res.listingTitle)} (Delivery #${res.redeliveryCount})</h3>
      <p class="muted">Your item has been redelivered and is ready to use in your inventory.</p>
    `;
    showToast(`Redelivered "${res.listingTitle}" to your inventory.`, false, { announce: false });
    announceStatus(
      `Redelivered ${res.listingTitle} to your inventory (delivery #${res.redeliveryCount}).`,
    );
    await loadOrders();
  } catch (err) {
    out.classList.remove('hidden');
    out.innerHTML = `<div class="badge red">Redelivery Unavailable</div><p class="muted">${escapeHtml(err.message)}</p>`;
    showToast(err.message, true, { announce: false });
    announceAlert(`Redelivery unavailable: ${err.message}`);
  }
}

async function handleRefund(licenseId) {
  try {
    await api(`/api/licenses/${licenseId}/refund`, {
      method: 'POST',
      body: JSON.stringify({
        reason: 'refund',
        notes: 'Buyer requested refund within 7-day window',
      }),
    });
    showToast('Refund processed and your inventory has been updated.');
    await Promise.all([
      loadOrders(),
      loadCreatorPayouts(),
      state.devInspectorOpen ? loadVerifierView() : Promise.resolve(),
    ]);
  } catch (err) {
    showToast(err.message, true);
  }
}

function updateLiveFeePreview({ announce = false } = {}) {
  const rawStr = document.getElementById('pubPrice').value.trim();
  const rawPrice = Number(rawStr || 0);
  const cents = Number.isFinite(rawPrice) && rawPrice > 0 ? Math.round(rawPrice * 100) : 0;
  const previewEl = document.getElementById('liveFeeSplit');

  if (rawStr !== '' && Number.isFinite(rawPrice) && cents > 0 && cents < 50) {
    previewEl.innerHTML = `
      <strong>Invalid Price:</strong> Paid listings must be at least <strong>$0.50</strong> (or set <strong>$0.00</strong> to publish a freebie).
    `;
    if (announce) {
      announceStatus('Invalid price: paid listings must be at least $0.50, or $0.00 for a freebie.', {
        debounceMs: 350,
      });
    }
    return;
  }

  const platformFee = cents > 0 ? Math.round(cents * 0.1) : 0;
  const procFee = cents > 0 ? Math.round(cents * 0.029) + 30 : 0;
  const net = Math.max(0, cents - platformFee - procFee);
  const freeLabel = rawStr !== '' && cents === 0 ? ' (Freebie)' : '';
  previewEl.innerHTML = `
    <strong>Estimated Earnings Preview${freeLabel}:</strong>
    List Price ${fmtUsd(cents)} → Marketplace Fee (10%): ${fmtUsd(platformFee)} • Processing Fee: ${fmtUsd(procFee)} •
    <strong>Your Estimated Earnings: ${fmtUsd(net)}</strong>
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
    const title = document.getElementById('pubTitle').value.trim();
    const description = document.getElementById('pubDesc').value.trim();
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
    showToast(`Published "${listing.title}" to the marketplace!`);
    document.getElementById('publishForm').reset();
    updateLiveFeePreview();
    await loadCatalog();
  } catch (err) {
    showToast(err.message, true);
  }
}

async function loadCreatorPayouts() {
  const { signal, isStale } = beginPanelLoad('creator');
  let summary;
  try {
    summary = await api('/api/creators/payouts', { signal });
  } catch (err) {
    if (err.name === 'AbortError') return;
    throw err;
  }
  if (isStale()) return;
  document.getElementById('feeScheduleBox').innerHTML = `
    <strong>Marketplace Commission:</strong> 10% platform fee plus standard payment processing fees.<br/>
    <span class="muted">Earnings are held for a 7-day refund window before automatic payout to your connected payout account.</span>
  `;
  document.getElementById('creatorBalances').innerHTML = `
    <div class="kpi"><div class="label">Pending (7-Day Hold)</div><div class="val">${fmtUsd(summary.balances.escrowHeldCents)}</div></div>
    <div class="kpi"><div class="label">Paid Out</div><div class="val" style="color:#4ade80;">${fmtUsd(summary.balances.paidOutCents)}</div></div>
    <div class="kpi"><div class="label">Ready for Payout</div><div class="val">${fmtUsd(summary.balances.clearedReadyCents)}</div></div>
    <div class="kpi"><div class="label">Refunded</div><div class="val" style="color:#f87171;">${fmtUsd(summary.balances.refundedCents)}</div></div>
  `;
  const listEl = document.getElementById('creatorLedgerList');
  if (!summary.ledger.length) {
    listEl.innerHTML = `<p class="muted">No sales recorded for your storefront yet.</p>`;
  } else {
    listEl.innerHTML = summary.ledger
      .map((e) => {
        const statusLabel = e.status === 'paid_out' ? 'Paid Out' : e.status === 'refunded' ? 'Refunded' : 'Pending';
        const statusClass = e.status === 'paid_out' ? 'green' : e.status === 'refunded' ? 'red' : 'amber';
        return `
          <div class="status-card">
            <div class="row-between">
              <strong>${escapeHtml(e.listingTitle)}</strong>
              <span class="badge ${statusClass}">${statusLabel}</span>
            </div>
            <div class="muted">Sale ${fmtUsd(e.grossAmountCents)} • Your Earnings ${fmtUsd(e.creatorNetCents)}</div>
          </div>
        `;
      })
      .join('');
  }
}

/* --- Developer Inspector Controls --- */

async function loadCreatorNodeToggles() {
  const bootstrapFresh = await api('/api/bootstrap');
  const toggleEl = document.getElementById('creatorNodeToggles');
  toggleEl.innerHTML = bootstrapFresh.storefronts
    .map(
      (sf) => `
      <button class="btn" data-toggle-node="${escapeHtml(sf.creatorDid)}" data-online="${sf.creatorNodeOnline}">
        <span class="dot ${sf.creatorNodeOnline ? 'online' : 'offline'}"></span>
        ${escapeHtml(sf.name)} Node: <strong>${sf.creatorNodeOnline ? 'ONLINE' : 'OFFLINE'}</strong>
      </button>
    `,
    )
    .join('');

  toggleEl.querySelectorAll('[data-toggle-node]').forEach((b) =>
    b.addEventListener('click', async () => {
      const noteEl = document.getElementById('devNodeResult');
      try {
        const nextOnline = b.dataset.online !== 'true';
        await api('/api/creators/node-status', {
          method: 'POST',
          body: JSON.stringify({ creatorDid: b.dataset.toggleNode, online: nextOnline }),
        });
        noteEl.textContent = `Creator node switched ${nextOnline ? 'ONLINE' : 'OFFLINE'}.`;
        showToast(`Creator node switched ${nextOnline ? 'ONLINE' : 'OFFLINE'}`);
        await loadCreatorNodeToggles();
      } catch (err) {
        noteEl.textContent = `Server response: ${err.message}`;
        showToast(err.message, true);
      }
    }),
  );
}

async function handleRunPayout() {
  const resultEl = document.getElementById('devPayoutResult');
  try {
    const { executed } = await api('/api/creators/payouts/run', {
      method: 'POST',
      body: JSON.stringify({ fastForwardDays: 8 }),
    });
    if (!executed.length) {
      resultEl.textContent = 'No cleared escrow balances ready to pay out.';
      showToast('No cleared escrow balances ready to pay out.');
    } else {
      const msg = `Automated payout ${executed[0].payoutId} paid ${fmtUsd(executed[0].amountCents)} to processor account!`;
      resultEl.textContent = msg;
      showToast(msg);
    }
    await loadCreatorPayouts();
  } catch (err) {
    resultEl.textContent = `Server response: ${err.message}`;
    showToast(err.message, true);
  }
}

async function loadVerifierView() {
  const { signal, isStale } = beginPanelLoad('verifier');
  let revocationList;
  let inventory;
  try {
    [{ revocationList }, { inventory }] = await Promise.all([
      api('/api/revocations', { signal }),
      api('/api/orders', { signal }),
    ]);
  } catch (err) {
    if (err.name === 'AbortError') return;
    throw err;
  }
  if (isStale()) return;
  state.inventory = inventory;

  document.getElementById('crlVersionBadge').textContent = `CRL v${revocationList.version}`;
  document.getElementById('crlRawJson').textContent = JSON.stringify(revocationList, null, 2);

  const crlList = document.getElementById('crlEntriesList');
  if (!revocationList.entries.length) {
    crlList.innerHTML = `<p class="muted">No revoked licenses yet. Process a refund in Inventory to append to the signed CRL.</p>`;
  } else {
    crlList.innerHTML = revocationList.entries
      .map(
        (e) => `
        <div class="status-card blocked">
          <strong>Revoked License: <code>${escapeHtml(e.licenseId)}</code></strong>
          <div class="muted">Reason: <strong>${escapeHtml(e.reason)}</strong> • Revoked at ${new Date(e.revokedAt).toLocaleTimeString()}</div>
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
            `<option value="${escapeHtml(l.licenseId)}">${escapeHtml(l.listingTitle)} (${escapeHtml(l.licenseId)}) — ${l.revoked ? 'REVOKED' : 'ACTIVE'}${l.isGift ? ' • GIFT' : ''}</option>`,
        )
        .join('')
    : `<option value="">(Purchase an item first to test verification)</option>`;
  if (prev && inventory.some((l) => l.licenseId === prev)) {
    sel.value = prev;
  } else {
    const ownLicense = inventory.find((l) => !l.isGift);
    if (ownLicense) sel.value = ownLicense.licenseId;
  }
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
          <strong>Decryption Key Request (${escapeHtml(data.worldName)})</strong>
          <span class="badge ${k.allowed ? 'green' : 'red'}">${escapeHtml(k.code)}</span>
        </div>
        <p class="muted">${escapeHtml(k.reason)}</p>
      </div>
      <div class="status-card ${w.executed ? 'ok' : 'blocked'}">
        <div class="row-between">
          <strong>Remote WASM Script Execution (<code>${escapeHtml(w.scriptId)}</code>)</strong>
          <span class="badge ${w.executed ? 'green' : 'red'}">${escapeHtml(w.code)}</span>
        </div>
        <p class="muted">${escapeHtml(w.executed ? w.output.effect : w.reason)}</p>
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
    document.getElementById('verifierResults').innerHTML = `
      <div class="status-card blocked">
        <div class="row-between">
          <strong>Verification Rejected</strong>
          <span class="badge red">ERROR</span>
        </div>
        <p class="muted">${escapeHtml(err.message)}</p>
      </div>
    `;
    showToast(err.message, true);
  }
}

init();

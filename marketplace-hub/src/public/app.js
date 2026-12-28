import { blake3Hex } from '../crypto/blake3.mjs';
import { createTabsController } from './components/tabs.js';
import { renderListPreservingFocus } from './components/list-focus.js';
import { announceStatus, announceAlert } from './announcer.js';

const BASE58_ALPHABET = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';
const BROWSER_DID_STORAGE_KEY = 'linkpoint_hub_browser_did_v1';
const CUSTOM_GIFT_OPTION_VALUE = '__custom__';
const MAX_GIFT_MESSAGE_LENGTH = 280;

const PAYMENT_METHOD_TOKENS = {
  visa_4242: 'pm_tok_visa_4242',
  apple_pay: 'pm_tok_applepay_9911',
};

const DEV_TEST_PAYMENT_TOKENS = [
  { value: 'pm_tok_visa_4242', label: 'pm_tok_visa_4242 — Visa ending 4242 (Settles)' },
  { value: 'pm_tok_applepay_9911', label: 'pm_tok_applepay_9911 — Apple Pay Token (Settles)' },
  { value: 'pm_tok_decline_0002', label: 'pm_tok_decline_0002 — Declined Card (Tests Atomic Rollback)' },
];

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

async function didFromPublicKey(publicKey) {
  const rawPub = new Uint8Array(await crypto.subtle.exportKey('raw', publicKey));
  const multicodec = new Uint8Array(2 + rawPub.length);
  multicodec[0] = 0xed;
  multicodec[1] = 0x01;
  multicodec.set(rawPub, 2);
  return `did:key:z${base58Encode(multicodec)}`;
}

async function generateBrowserDidIdentity() {
  if (typeof localStorage !== 'undefined') {
    try {
      const storedRaw = localStorage.getItem(BROWSER_DID_STORAGE_KEY);
      if (storedRaw) {
        const stored = JSON.parse(storedRaw);
        if (stored?.privateJwk && stored?.publicJwk) {
          const [privateKey, publicKey] = await Promise.all([
            crypto.subtle.importKey('jwk', stored.privateJwk, { name: 'Ed25519' }, true, ['sign']),
            crypto.subtle.importKey('jwk', stored.publicJwk, { name: 'Ed25519' }, true, ['verify']),
          ]);
          const did = await didFromPublicKey(publicKey);
          return { did, keyPair: { privateKey, publicKey } };
        }
      }
    } catch {
      // Fall through to fresh key generation if storage is unavailable or corrupted
    }
  }

  const keyPair = await crypto.subtle.generateKey('Ed25519', true, ['sign', 'verify']);
  const did = await didFromPublicKey(keyPair.publicKey);

  if (typeof localStorage !== 'undefined') {
    try {
      const [privateJwk, publicJwk] = await Promise.all([
        crypto.subtle.exportKey('jwk', keyPair.privateKey),
        crypto.subtle.exportKey('jwk', keyPair.publicKey),
      ]);
      localStorage.setItem(BROWSER_DID_STORAGE_KEY, JSON.stringify({ did, privateJwk, publicJwk }));
    } catch {
      // Ignore storage quota / privacy mode failures
    }
  }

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
    get encryptedBlobBase64() {
      return bytesToBase64(blobBytes);
    },
  };
}

function detect3dAssetFormat(bytes, fileName = '') {
  if (!bytes || bytes.length < 4) {
    throw new Error('Selected 3D file is empty or too small to be a valid 3D asset.');
  }
  const lowerName = String(fileName || '').toLowerCase();
  const ext = lowerName.includes('.') ? lowerName.slice(lowerName.lastIndexOf('.')) : '';

  // GLB / VRM binary header: "glTF" (0x67 0x6C 0x54 0x46)
  if (bytes[0] === 0x67 && bytes[1] === 0x6c && bytes[2] === 0x54 && bytes[3] === 0x46) {
    return ext === '.vrm' ? 'vrm' : 'glb';
  }

  // Binary FBX header: "Kaydara FBX Binary"
  const fbxBinaryPrefix = 'Kaydara FBX Binary';
  if (bytes.length >= fbxBinaryPrefix.length) {
    let matchesBinaryFbx = true;
    for (let i = 0; i < fbxBinaryPrefix.length; i += 1) {
      if (bytes[i] !== fbxBinaryPrefix.charCodeAt(i)) {
        matchesBinaryFbx = false;
        break;
      }
    }
    if (matchesBinaryFbx) return 'fbx';
  }

  // Inspect leading UTF-8 text for ASCII FBX or JSON glTF
  const headText = new TextDecoder('utf-8', { fatal: false })
    .decode(bytes.subarray(0, Math.min(bytes.length, 512)))
    .trimStart();
  if (headText.startsWith('; FBX ')) {
    return 'fbx';
  }
  if (headText.startsWith('{') && headText.includes('"asset"') && headText.includes('"version"')) {
    return 'gltf';
  }

  throw new Error(
    'Unsupported or invalid 3D file. Please upload a valid .glb, .gltf, .vrm, or .fbx asset.',
  );
}

function detectImageMimeInBrowser(bytes) {
  if (!bytes || bytes.length < 8) return null;
  if (
    bytes[0] === 0x89 &&
    bytes[1] === 0x50 &&
    bytes[2] === 0x4e &&
    bytes[3] === 0x47 &&
    bytes[4] === 0x0d &&
    bytes[5] === 0x0a &&
    bytes[6] === 0x1a &&
    bytes[7] === 0x0a
  ) {
    return 'image/png';
  }
  if (bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff) {
    return 'image/jpeg';
  }
  if (
    bytes.length >= 12 &&
    bytes[0] === 0x52 &&
    bytes[1] === 0x49 &&
    bytes[2] === 0x46 &&
    bytes[3] === 0x46 &&
    bytes[8] === 0x57 &&
    bytes[9] === 0x45 &&
    bytes[10] === 0x42 &&
    bytes[11] === 0x50
  ) {
    return 'image/webp';
  }
  return null;
}

function parseTagsInput(raw) {
  return String(raw || '')
    .split(',')
    .map((t) => t.trim().replace(/^#+/, '').toLowerCase())
    .filter(Boolean);
}

function formatFileSize(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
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
  creatorListings: [],
  editingListingId: null,
  versioningListingId: null,
  lastCatalogCount: null,
  wishlist: { items: [], itemCount: 0 },
  cart: { items: [], totalCents: 0, itemCount: 0 },
  inventory: [],
  demoAnimId: null,
  demoAnimPaused: false,
  demoAnimAngle: 0,
  demoAccentColor: '#38bdf8',
  activeDemoListingId: null,
  activeGiftListingId: null,
  activeReviewsListingId: null,
  galleryTitle: '',
  galleryImages: [],
  galleryIndex: 0,
};

const dialogRegistry = new WeakMap();

const FOCUSABLE_SELECTOR = [
  'a[href]',
  'button:not([disabled])',
  'input:not([disabled]):not([type="hidden"])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  '[tabindex]:not([tabindex="-1"])',
].join(', ');

function getDialogFocusableElements(dialogEl) {
  return Array.from(dialogEl.querySelectorAll(FOCUSABLE_SELECTOR)).filter(
    (el) => el instanceof HTMLElement && !el.hidden && el.offsetParent !== null,
  );
}

function findByDataset(containerId, dataKey, expectedValue) {
  const container = document.getElementById(containerId);
  if (!container) return null;
  for (const btn of container.querySelectorAll('button')) {
    if (btn.dataset?.[dataKey] === expectedValue) return btn;
  }
  return null;
}

function handleDialogClose(event) {
  const dialogEl = event.currentTarget;
  const meta = dialogRegistry.get(dialogEl);
  if (!meta) return;
  const { opener, skipFocusRestore, fallbackFocus, onClose } = meta;
  meta.opener = null;
  meta.skipFocusRestore = false;
  meta.fallbackFocus = null;
  meta.onClose = null;
  if (typeof onClose === 'function') {
    onClose();
  }
  if (!skipFocusRestore) {
    if (opener?.isConnected && typeof opener.focus === 'function') {
      opener.focus();
    } else {
      const fallback = typeof fallbackFocus === 'function' ? fallbackFocus() : null;
      if (fallback?.isConnected && typeof fallback.focus === 'function') {
        fallback.focus();
      }
    }
  }
}

function setupDialog(dialogEl) {
  if (!dialogEl || dialogRegistry.has(dialogEl)) return;
  dialogRegistry.set(dialogEl, {
    opener: null,
    skipFocusRestore: false,
    fallbackFocus: null,
    onClose: null,
  });
  dialogEl.addEventListener('close', handleDialogClose);
  dialogEl.addEventListener('click', (event) => {
    if (event.target === dialogEl) {
      closeDialog(dialogEl);
    }
  });
  dialogEl.addEventListener('keydown', (event) => {
    if (event.key !== 'Tab' || !dialogEl.open) return;
    const focusables = getDialogFocusableElements(dialogEl);
    if (!focusables.length) {
      event.preventDefault();
      return;
    }
    const first = focusables[0];
    const last = focusables[focusables.length - 1];
    const active = document.activeElement;
    if (event.shiftKey) {
      if (active === first || !dialogEl.contains(active)) {
        event.preventDefault();
        last.focus();
      }
    } else if (active === last || !dialogEl.contains(active)) {
      event.preventDefault();
      first.focus();
    }
  });
}

function openDialog(
  dialogEl,
  { openerEl = document.activeElement, initialFocusEl = null, fallbackFocus = null, onClose = null } = {},
) {
  if (!dialogEl) return;
  setupDialog(dialogEl);
  const meta = dialogRegistry.get(dialogEl);
  const opener = openerEl instanceof HTMLElement ? openerEl : document.activeElement;
  meta.opener = opener instanceof HTMLElement ? opener : null;
  meta.skipFocusRestore = false;
  meta.fallbackFocus = fallbackFocus;
  meta.onClose = onClose;
  if (!dialogEl.open) {
    dialogEl.showModal();
  }
  const target =
    initialFocusEl instanceof HTMLElement
      ? initialFocusEl
      : dialogEl.querySelector('button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])');
  target?.focus();
}

function closeDialog(dialogEl, { skipFocusRestore = false } = {}) {
  if (!dialogEl) return;
  const meta = dialogRegistry.get(dialogEl);
  if (meta) {
    meta.skipFocusRestore = Boolean(skipFocusRestore);
  }
  if (dialogEl.open) {
    dialogEl.close();
  } else if (meta?.onClose) {
    const onClose = meta.onClose;
    meta.onClose = null;
    onClose();
  }
}

const fmtUsd = (cents) => `$${(cents / 100).toFixed(2)}`;
const fmtPrice = (cents) => (cents === 0 ? 'FREE' : fmtUsd(cents));

function hasOwnedActiveLicense(listingId) {
  const myDid = state.identity?.did;
  if (!myDid) return false;
  return state.inventory.some(
    (lic) => lic.listingId === listingId && lic.buyerDid === myDid && !lic.revoked,
  );
}

function hasActiveLicenseForRecipientInInventory(listingId, recipientDid) {
  if (!recipientDid) return false;
  return state.inventory.some(
    (lic) => lic.listingId === listingId && lic.buyerDid === recipientDid && !lic.revoked,
  );
}

function isFreebieInCartForRecipient(listingId, recipientDid = state.identity?.did) {
  if (!recipientDid) return false;
  return state.cart.items.some(
    (item) => item.listingId === listingId && item.priceCents === 0 && item.recipientDid === recipientDid,
  );
}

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
  if (typeof did === 'string' && did.length > 24) {
    return `${did.slice(0, 16)}…${did.slice(-6)}`;
  }
  return String(did);
}

function renderCodeBlock(data, ariaLabel) {
  const text = typeof data === 'string' ? data : JSON.stringify(data, null, 2);
  return el('pre', {
    className: 'code-block',
    attrs: {
      tabindex: '0',
      role: 'region',
      'aria-label': String(ariaLabel ?? ''),
    },
    text,
  });
}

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
  if (options.disabled !== undefined) node.disabled = Boolean(options.disabled);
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
  if (options.attrs) {
    for (const [attr, val] of Object.entries(options.attrs)) {
      node.setAttribute(attr, String(val));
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
  let data = {};
  try {
    data = await res.json();
  } catch {
    data = {};
  }
  if (!res.ok) {
    const err = new Error(data.error || `HTTP ${res.status}`);
    err.status = res.status;
    if (data.code !== undefined) err.code = data.code;
    if (data.details !== undefined) err.details = data.details;
    throw err;
  }
  return data;
}

async function uploadEncryptedBlob(encrypted, assetFormat) {
  const res = await fetch('/api/blobs', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/octet-stream',
      ...(state.authToken ? { Authorization: `Bearer ${state.authToken}` } : {}),
      'X-Content-Key': encrypted.keyBase64Url,
      'X-Asset-Format': assetFormat,
    },
    body: encrypted.blobBytes,
  });
  const data = await res.json();
  if (!res.ok) {
    throw new Error(data.error || `Blob upload failed (HTTP ${res.status})`);
  }
  return data;
}

async function uploadMediaImage(file) {
  const bytes = new Uint8Array(await file.arrayBuffer());
  const mimeType = detectImageMimeInBrowser(bytes);
  if (!mimeType) {
    throw new Error(`"${file.name}" is not a valid PNG, JPEG, or WebP image.`);
  }
  const res = await fetch('/api/media', {
    method: 'POST',
    headers: {
      'Content-Type': mimeType,
      ...(state.authToken ? { Authorization: `Bearer ${state.authToken}` } : {}),
    },
    body: bytes,
  });
  const data = await res.json();
  if (!res.ok) {
    throw new Error(data.error || `Image upload failed (HTTP ${res.status})`);
  }
  return data.media;
}

function renderSelectedFileBadges(inputEl, previewContainer) {
  if (!inputEl || !previewContainer) return;
  clearChildren(previewContainer);
  const files = Array.from(inputEl.files || []);
  for (const file of files) {
    previewContainer.appendChild(
      el('span', {
        className: 'badge',
        text: `${file.name} (${formatFileSize(file.size)})`,
      }),
    );
  }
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

function showToast(msg, isError = false, { announce = true, variant = null } = {}) {
  const toastEl = document.getElementById('toast');
  toastEl.textContent = msg;
  const resolvedVariant = variant || (isError ? 'error' : 'info');
  toastEl.style.borderColor =
    resolvedVariant === 'error' ? '#ef4444' : resolvedVariant === 'warning' ? '#f59e0b' : '#38bdf8';
  toastEl.classList.remove('hidden');
  clearTimeout(toastEl._timer);
  toastEl._timer = setTimeout(() => toastEl.classList.add('hidden'), 4200);
  if (announce) {
    if (resolvedVariant === 'error') {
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
  if (tabId === 'wishlist') loadWishlist();
  if (tabId === 'cart') loadCart();
  if (tabId === 'orders') loadOrders();
  if (tabId === 'creator-publish') loadCreatorListings();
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

async function setDevInspectorOpen(open, { focus = true } = {}) {
  const nextOpen = Boolean(open);
  const drawer = document.getElementById('devInspectorDrawer');
  const toggleBtn = document.getElementById('devInspectorToggle');
  const closeBtn = document.getElementById('closeDevInspectorBtn');
  const focusWasInsideDrawer = Boolean(
    drawer && document.activeElement && drawer.contains(document.activeElement),
  );

  state.devInspectorOpen = nextOpen;
  drawer.classList.toggle('hidden', !state.devInspectorOpen);
  drawer.setAttribute('aria-hidden', String(!state.devInspectorOpen));
  toggleBtn.setAttribute('aria-expanded', String(state.devInspectorOpen));

  if (state.devInspectorOpen) {
    renderDevInspectorStaticInfo();
    if (focus) {
      closeBtn?.focus();
    }
    await Promise.all([loadCreatorNodeToggles(), loadVerifierView()]);
    if (state.devInspectorOpen) {
      drawer.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
    }
  } else if (focus && focusWasInsideDrawer) {
    toggleBtn?.focus();
  }
}

function renderDevInspectorStaticInfo() {
  document.getElementById('devSessionDid').textContent = state.identity?.did || '—';
  document.getElementById('devSessionRole').textContent = state.authRole || 'user';
  document.getElementById('devHubDid').textContent = state.bootstrap?.hubDid || '—';
  document.getElementById('crlHubDid').textContent = state.bootstrap?.hubDid || '—';

  const tokenSelect = document.getElementById('devPaymentTokenSelect');
  if (!tokenSelect.children.length) {
    for (const opt of DEV_TEST_PAYMENT_TOKENS) {
      tokenSelect.appendChild(createOption(opt.value, opt.label));
    }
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
    sfSelect.appendChild(createOption(c.slug, c.label));
  }
  clearChildren(pubSelect);
  pubSelect.appendChild(createOption(state.identity.did, `My Storefront (${buyerLabel})`));
  clearChildren(ledSelect);
  ledSelect.appendChild(createOption(state.identity.did, `My Storefront (${buyerLabel})`));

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
  setupDialog(document.getElementById('demoModal'));
  setupDialog(document.getElementById('reviewsModal'));
  setupDialog(document.getElementById('giftModal'));
  setupDialog(document.getElementById('editListingModal'));
  setupDialog(document.getElementById('publishVersionModal'));

  document.getElementById('checkoutBtn').addEventListener('click', handleBuyerCheckout);
  document.getElementById('toggleDemoAnimBtn').addEventListener('click', toggleDemoAnimation);
  document.getElementById('closeDemoBtn').addEventListener('click', () => closeDemoModal());
  document.getElementById('demoBuyNowBtn').addEventListener('click', async () => {
    if (state.activeDemoListingId) {
      const added = await addToCart(state.activeDemoListingId, null);
      if (added?.ok) {
        closeDemoModal({ skipFocusRestore: true });
        switchRole('buyer', { tabId: 'cart', focus: true });
      }
    }
  });

  // Reviews Modal
  document.getElementById('closeReviewsBtn')?.addEventListener('click', () => closeReviewsModal());
  document.getElementById('reviewsAddToCartBtn')?.addEventListener('click', async () => {
    if (state.activeReviewsListingId) {
      await addToCart(state.activeReviewsListingId, null);
      closeReviewsModal({ skipFocusRestore: true });
      switchRole('buyer', { tabId: 'cart', focus: true });
    }
  });
  document.getElementById('reviewForm')?.addEventListener('submit', handleSubmitReview);
  document.getElementById('reviewRating')?.addEventListener('change', () => setReviewFormError(''));
  // Gift Modal
  document.getElementById('closeGiftBtn').addEventListener('click', () => closeGiftModal());
  document.getElementById('cancelGiftBtn').addEventListener('click', () => closeGiftModal());
  document.getElementById('giftRecipientSelect')?.addEventListener('change', updateGiftRecipientVisibility);
  document.getElementById('giftMessageInput')?.addEventListener('input', updateGiftMessageCounter);
  document.getElementById('giftForm').addEventListener('submit', handleConfirmGift);

  // Creator Studio
  document.getElementById('pubPrice').addEventListener('input', () => updateLiveFeePreview({ announce: true }));
  document.getElementById('publishForm').addEventListener('submit', handlePublishListing);
  document.getElementById('pubThumbnailFile')?.addEventListener('change', (e) => {
    renderSelectedFileBadges(e.currentTarget, document.getElementById('pubThumbnailPreview'));
  });
  document.getElementById('pubGalleryFiles')?.addEventListener('change', (e) => {
    renderSelectedFileBadges(e.currentTarget, document.getElementById('pubGalleryPreview'));
  });
  document.getElementById('ledgerCreatorSelect').addEventListener('change', loadCreatorPayouts);

  // Gallery Modal
  const galleryModal = document.getElementById('galleryModal');
  document.getElementById('closeGalleryBtn')?.addEventListener('click', closeGalleryModal);
  document.getElementById('galleryPrevBtn')?.addEventListener('click', () => stepGalleryModal(-1));
  document.getElementById('galleryNextBtn')?.addEventListener('click', () => stepGalleryModal(1));
  galleryModal?.addEventListener('click', (event) => {
    if (event.target === galleryModal) closeGalleryModal();
  });

  // Edit Listing & Publish Version Modals
  document.getElementById('closeEditListingBtn')?.addEventListener('click', () => closeEditListingModal());
  document.getElementById('cancelEditListingBtn')?.addEventListener('click', () => closeEditListingModal());
  document.getElementById('editListingForm')?.addEventListener('submit', handleSaveListingEdit);

  document.getElementById('closePublishVersionBtn')?.addEventListener('click', () => closePublishVersionModal());
  document.getElementById('cancelPublishVersionBtn')?.addEventListener('click', () => closePublishVersionModal());
  document.getElementById('publishVersionForm')?.addEventListener('submit', handlePublishListingVersion);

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
  await Promise.all([loadWishlist(), loadCart(), loadOrders()]);
  await loadCatalog();

  // Open Developer Inspector automatically when ?dev=1 is present
  const urlParams = new URLSearchParams(window.location.search);
  if (urlParams.get('dev') === '1') {
    await setDevInspectorOpen(true, { focus: false });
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

  renderCatalog();
}

function renderCatalog() {
  const grid = document.getElementById('catalogGrid');
  if (!grid) return;
  clearChildren(grid);

  if (!state.listings.length) {
    grid.appendChild(
      el('div', {
        className: 'card muted',
        text: 'No listings match your filters.',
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
    const ratingAriaLabel = l.averageRating
      ? `Read ${l.reviewCount} ${l.reviewCount === 1 ? 'review' : 'reviews'} for ${l.title}, rated ${l.averageRating} out of 5`
      : `Read or write reviews for ${l.title}`;
    const isFree = l.priceCents === 0;
    const isClaimedFreebie = isFree && hasOwnedActiveLicense(l.listingId);
    const isInCartFreebie = isFree && !isClaimedFreebie && isFreebieInCartForRecipient(l.listingId);
    const selfAddDisabled = isClaimedFreebie || isInCartFreebie;
    const selfAddLabel = isClaimedFreebie ? 'Claimed' : isInCartFreebie ? 'In Cart' : 'Add to Cart';
    const allImages = [];
    if (l.thumbnailUrl) allImages.push(l.thumbnailUrl);
    for (const imgUrl of l.galleryImages || []) {
      if (imgUrl && !allImages.includes(imgUrl)) allImages.push(imgUrl);
    }
    const formatLabel = String(l.assetFormat || 'glb').toUpperCase();

    const thumbSection = el(
      'div',
      { className: 'listing-thumb-wrap' },
      allImages.length > 0
        ? el(
            'button',
            {
              className: 'listing-thumb-btn',
              attrs: {
                type: 'button',
                'aria-label': `View gallery for ${l.title}`,
              },
              onClick: () => openGalleryModal(l, 0),
            },
            el('img', {
              className: 'listing-thumb',
              attrs: {
                src: allImages[0],
                alt: `${l.title} cover preview`,
                loading: 'lazy',
              },
            }),
            allImages.length > 1
              ? el('span', {
                  className: 'listing-gallery-count',
                  text: `${allImages.length} photos`,
                })
              : null,
          )
        : el(
            'div',
            { className: 'listing-thumb-placeholder' },
            el('span', { className: 'badge', text: `${formatLabel} 3D` }),
            el('span', { text: l.category }),
          ),
    );

    const card = el(
      'article',
      { className: 'listing-card' },
      el(
        'div',
        {},
        thumbSection,
        el(
          'div',
          { className: 'listing-header' },
          el('h3', { className: 'listing-title', text: l.title }),
          el('span', {
            className: isFree ? 'price free' : 'price',
            text: fmtPrice(l.priceCents),
          }),
        ),
        el(
          'div',
          { className: 'muted listing-meta' },
          el('span', {}, 'By ', el('strong', { text: l.storefrontName }), ` • ${l.category} •`),
          el('button', {
            className: 'rating-trigger',
            dataset: { reviews: l.listingId },
            attrs: {
              type: 'button',
              'aria-label': ratingAriaLabel,
            },
            text: ratingText,
            onClick: (event) =>
              openReviewsModal(l.listingId, {
                openerEl: event.currentTarget,
                focusForm: false,
                source: 'catalog',
              }),
          }),
        ),
        el('p', { className: 'muted', text: l.description }),
        el(
          'div',
          { className: 'tags', style: { marginTop: '8px' } },
          isFree ? el('span', { className: 'badge green', text: 'Free' }) : null,
          isClaimedFreebie ? el('span', { className: 'badge green', text: 'Claimed' }) : null,
          isInCartFreebie ? el('span', { className: 'badge', text: 'In Cart' }) : null,
          el('span', { className: 'badge', text: formatLabel }),
          el('span', { className: 'badge', text: l.maturityRating }),
          perms.map((p) => el('span', { className: 'badge purple', text: p })),
          l.wasmScriptId ? el('span', { className: 'badge amber', text: 'Interactive' }) : null,
          el('span', { className: 'badge green', text: 'Verified Creator' }),
        ),
        Array.isArray(l.tags) && l.tags.length > 0
          ? el(
              'div',
              { className: 'tag-list' },
              l.tags.map((tag) =>
                el('button', {
                  className: 'tag-badge',
                  attrs: { type: 'button', 'aria-label': `Filter by tag ${tag}` },
                  dataset: { tag },
                  text: `#${tag}`,
                  onClick: () => {
                    const searchInput = document.getElementById('searchQuery');
                    if (searchInput) {
                      searchInput.value = tag;
                      loadCatalog({ announce: true });
                    }
                  },
                }),
              ),
            )
          : null,
      ),
      el(
        'div',
        { className: 'card-actions' },
        allImages.length > 0
          ? el('button', {
              className: 'btn ghost',
              attrs: { type: 'button' },
              dataset: { gallery: l.listingId },
              text: allImages.length > 1 ? `Gallery (${allImages.length})` : 'Inspect Image',
              onClick: () => openGalleryModal(l, 0),
            })
          : null,
        l.demoEnabled
          ? el('button', {
              className: 'btn secondary',
              dataset: { demo: l.listingId },
              text: 'Try On',
              onClick: (event) => openDemoModal(l.listingId, event.currentTarget),
            })
          : el('span', { className: 'muted', text: 'Preview unavailable' }),
        el('button', {
          className: 'btn primary',
          dataset: { add: l.listingId },
          disabled: selfAddDisabled,
          text: selfAddLabel,
          onClick: () => addToCart(l.listingId, null),
        }),
        el('button', {
          className: isWishlisted(l.listingId) ? 'btn secondary' : 'btn',
          dataset: { wishlistToggle: l.listingId },
          attrs: { 'aria-pressed': String(isWishlisted(l.listingId)) },
          text: isWishlisted(l.listingId) ? 'Saved' : 'Save',
          onClick: () => toggleWishlist(l.listingId, l.title),
        }),
        el('button', {
          className: 'btn',
          dataset: { gift: l.listingId },
          text: 'Gift',
          onClick: (event) => openGiftModal(l.listingId, event.currentTarget),
        }),
      ),
    );
    grid.appendChild(card);
  }
}

function isWishlisted(listingId) {
  return (state.wishlist?.items || []).some((item) => item.listingId === listingId);
}

function syncCatalogWishlistButtons() {
  const grid = document.getElementById('catalogGrid');
  if (!grid || typeof grid.querySelectorAll !== 'function') return;
  grid.querySelectorAll('[data-wishlist-toggle]').forEach((btn) => {
    const saved = isWishlisted(btn.dataset.wishlistToggle);
    btn.className = saved ? 'btn secondary' : 'btn';
    btn.setAttribute('aria-pressed', String(saved));
    btn.textContent = saved ? 'Saved' : 'Save';
  });
}

async function loadWishlist() {
  const { signal, isStale } = beginPanelLoad('wishlist');
  let wishlist;
  try {
    ({ wishlist } = await api('/api/wishlist', { signal }));
  } catch (err) {
    if (err.name === 'AbortError') return;
    throw err;
  }
  if (isStale()) return;
  state.wishlist = wishlist;
  renderWishlist();
  syncCatalogWishlistButtons();
}

async function toggleWishlist(listingId, title = 'item') {
  const currentlySaved = isWishlisted(listingId);
  try {
    const { wishlist } = currentlySaved
      ? await api(`/api/wishlist/items/${encodeURIComponent(listingId)}`, { method: 'DELETE' })
      : await api('/api/wishlist/items', {
          method: 'POST',
          body: JSON.stringify({ listingId }),
        });
    state.wishlist = wishlist;
    renderWishlist();
    syncCatalogWishlistButtons();
    showToast(
      currentlySaved
        ? `Removed "${title}" from your wishlist.`
        : `Saved "${title}" to your wishlist!`,
    );
  } catch (err) {
    showToast(err.message, true);
  }
}

async function saveCartItemForLater(cartItem) {
  try {
    const { wishlist } = await api('/api/wishlist/items', {
      method: 'POST',
      body: JSON.stringify({ listingId: cartItem.listingId }),
    });
    const { cart } = await api(
      `/api/cart/items/${encodeURIComponent(cartItem.cartItemId)}`,
      { method: 'DELETE' },
    );
    state.wishlist = wishlist;
    state.cart = cart;
    renderWishlist();
    renderCart();
    syncCatalogWishlistButtons();
    showToast(`Saved "${cartItem.title || 'item'}" for later in your wishlist.`);
  } catch (err) {
    showToast(err.message, true);
  }
}

async function moveWishlistItemToCart(item) {
  try {
    const { cart } = await api('/api/cart/items', {
      method: 'POST',
      body: JSON.stringify({ listingId: item.listingId, giftToDid: null }),
    });
    const { wishlist } = await api(
      `/api/wishlist/items/${encodeURIComponent(item.listingId)}`,
      { method: 'DELETE' },
    );
    state.cart = cart;
    state.wishlist = wishlist;
    renderCart();
    renderWishlist();
    syncCatalogWishlistButtons();
    showToast(`Moved "${item.title}" to your cart!`);
  } catch (err) {
    showToast(err.message, true);
  }
}

function renderWishlist() {
  const badge = document.getElementById('wishlistCountBadge');
  if (badge) badge.textContent = String(state.wishlist?.itemCount || 0);
  const grid = document.getElementById('wishlistGrid');
  if (!grid) return;
  clearChildren(grid);

  const items = state.wishlist?.items || [];
  if (!items.length) {
    grid.appendChild(
      el('div', {
        className: 'card muted',
        text: 'Your wishlist is empty. Click Save on any catalog item to bookmark it for later.',
      }),
    );
    return;
  }

  for (const item of items) {
    const isUnlisted = item.unlisted || item.status === 'unlisted';
    const isFree = item.priceCents === 0;
    const perms = [
      item.permissions?.copy ? 'Copy' : 'No-Copy',
      item.permissions?.modify ? 'Modify' : 'No-Mod',
      item.permissions?.transfer ? 'Transfer' : 'No-Trans',
    ];

    const card = el(
      'article',
      {
        className: `listing-card${isUnlisted ? ' unlisted' : ''}`,
        dataset: { wishlistItem: item.listingId },
      },
      el(
        'div',
        {},
        el(
          'div',
          { className: 'listing-header' },
          el('h3', { className: 'listing-title', text: item.title }),
          el('span', {
            className: isFree ? 'price free' : 'price',
            text: isFree ? 'FREE' : fmtUsd(item.priceCents),
          }),
        ),
        el(
          'p',
          { className: 'muted' },
          'By ',
          el('strong', { text: item.storefrontName }),
          ` • ${item.category}`,
        ),
        el('p', { className: 'muted', text: item.description }),
        isUnlisted
          ? el('p', {
              className: 'muted',
              text: 'This item has been unlisted by the creator and is currently unavailable to purchase.',
            })
          : null,
        el(
          'div',
          { className: 'tags', style: { marginTop: '8px' } },
          isUnlisted ? el('span', { className: 'badge amber', text: 'Unlisted' }) : null,
          isFree ? el('span', { className: 'badge green', text: 'Free' }) : null,
          el('span', { className: 'badge', text: item.maturityRating }),
          perms.map((p) => el('span', { className: 'badge purple', text: p })),
        ),
      ),
      el(
        'div',
        { className: 'card-actions' },
        el('button', {
          className: 'btn primary',
          disabled: isUnlisted,
          dataset: { wishlistMoveCart: item.listingId },
          text: 'Move to Cart',
          onClick: () => moveWishlistItemToCart(item),
        }),
        el('button', {
          className: 'btn',
          disabled: isUnlisted,
          dataset: { wishlistGift: item.listingId },
          text: 'Gift',
          onClick: (event) => openGiftModal(item.listingId, event.currentTarget),
        }),
        el('button', {
          className: 'btn danger',
          dataset: { wishlistRemove: item.listingId },
          text: 'Remove',
          onClick: () => toggleWishlist(item.listingId, item.title),
        }),
      ),
    );
    grid.appendChild(card);
  }
}

function openGalleryModal(listing, startIndex = 0) {
  const modal = document.getElementById('galleryModal');
  if (!modal) return;
  const images = [];
  if (listing.thumbnailUrl) images.push(listing.thumbnailUrl);
  for (const imgUrl of listing.galleryImages || []) {
    if (imgUrl && !images.includes(imgUrl)) images.push(imgUrl);
  }
  if (!images.length) return;

  state.galleryTitle = listing.title;
  state.galleryImages = images;
  state.galleryIndex = Math.max(0, Math.min(startIndex, images.length - 1));

  document.getElementById('galleryModalTitle').textContent = listing.title;
  document.getElementById('galleryModalMeta').textContent = `${listing.storefrontName} • ${listing.category}`;
  renderGalleryModalFrame();

  if (!modal.open && typeof modal.showModal === 'function') {
    modal.showModal();
  }
  document.getElementById('closeGalleryBtn')?.focus();
}

function closeGalleryModal() {
  const modal = document.getElementById('galleryModal');
  if (modal?.open && typeof modal.close === 'function') {
    modal.close();
  }
}

function stepGalleryModal(delta) {
  if (!state.galleryImages.length) return;
  const len = state.galleryImages.length;
  state.galleryIndex = (state.galleryIndex + delta + len) % len;
  renderGalleryModalFrame();
}

function renderGalleryModalFrame() {
  const images = state.galleryImages;
  if (!images.length) return;
  const activeImg = document.getElementById('galleryActiveImage');
  const counterEl = document.getElementById('galleryCounter');
  const prevBtn = document.getElementById('galleryPrevBtn');
  const nextBtn = document.getElementById('galleryNextBtn');
  const stripEl = document.getElementById('galleryThumbStrip');

  const currentUrl = images[state.galleryIndex];
  if (activeImg) {
    activeImg.setAttribute('src', currentUrl);
    activeImg.setAttribute('alt', `${state.galleryTitle} — image ${state.galleryIndex + 1} of ${images.length}`);
  }
  if (counterEl) {
    counterEl.textContent = `${state.galleryIndex + 1} / ${images.length}`;
  }
  const hasMultiple = images.length > 1;
  if (prevBtn) prevBtn.disabled = !hasMultiple;
  if (nextBtn) nextBtn.disabled = !hasMultiple;

  if (stripEl) {
    clearChildren(stripEl);
    images.forEach((url, idx) => {
      stripEl.appendChild(
        el(
          'button',
          {
            className: `gallery-strip-btn${idx === state.galleryIndex ? ' active' : ''}`,
            attrs: {
              type: 'button',
              'aria-label': `Show image ${idx + 1} of ${images.length}`,
            },
            onClick: () => {
              state.galleryIndex = idx;
              renderGalleryModalFrame();
            },
          },
          el('img', {
            attrs: {
              src: url,
              alt: `${state.galleryTitle} thumbnail ${idx + 1}`,
            },
          }),
        ),
      );
    });
  }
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

    const detailsEl = document.getElementById('demoItemDetails');
    clearChildren(detailsEl);
    appendChildren(detailsEl, [
      el('div', {}, el('strong', { text: 'Creator:' }), ` ${listing?.storefrontName || 'Verified Creator'}`),
      el('div', {}, el('strong', { text: 'Category:' }), ` ${listing?.category || '3D Item'}`),
      el('div', {}, el('strong', { text: 'Price:' }), ` ${listing ? fmtPrice(listing.priceCents) : '—'}`),
      el('div', {}, el('strong', { text: 'Permissions:' }), ` ${perms}`),
    ]);

    const demoBuyNowBtn = document.getElementById('demoBuyNowBtn');
    if (demoBuyNowBtn) {
      const isFree = listing?.priceCents === 0;
      const isClaimed = isFree && hasOwnedActiveLicense(listingId);
      const isInCart = isFree && !isClaimed && isFreebieInCartForRecipient(listingId);
      demoBuyNowBtn.disabled = isClaimed || isInCart;
      demoBuyNowBtn.textContent = isClaimed ? 'Already Claimed' : isInCart ? 'In Cart' : 'Add to Cart';
    }

    const canvas = document.getElementById('demoCanvas');
    const canvasDesc = `Interactive 3D wireframe preview of ${listingTitle} (${listing?.category || '3D asset'})`;
    canvas.setAttribute('aria-label', canvasDesc);
    canvas.textContent = `${canvasDesc}.`;

    const demoModal = document.getElementById('demoModal');
    openDialog(demoModal, {
      openerEl: opener,
      initialFocusEl: document.getElementById('closeDemoBtn'),
      fallbackFocus: () => document.getElementById('searchQuery'),
      onClose: () => {
        stopDemoAnimation();
      },
    });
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

function closeDemoModal({ skipFocusRestore = false } = {}) {
  closeDialog(document.getElementById('demoModal'), { skipFocusRestore });
}

function setGiftModalError(message = '') {
  const errEl = document.getElementById('giftModalError');
  if (!errEl) return;
  if (message) {
    errEl.textContent = message;
    errEl.classList.remove('hidden');
  } else {
    errEl.textContent = '';
    errEl.classList.add('hidden');
  }
}

function updateGiftRecipientVisibility() {
  const selectEl = document.getElementById('giftRecipientSelect');
  const customField = document.getElementById('giftCustomDidField');
  const customInput = document.getElementById('giftCustomDidInput');
  if (!selectEl || !customField || !customInput) return;
  const isCustom = selectEl.value === CUSTOM_GIFT_OPTION_VALUE;
  customField.classList.toggle('hidden', !isCustom);
  customInput.required = isCustom;
  setGiftModalError('');
  if (isCustom) {
    customInput.focus();
  }
}

function updateGiftMessageCounter() {
  const inputEl = document.getElementById('giftMessageInput');
  const counterEl = document.getElementById('giftMessageCounter');
  if (!inputEl || !counterEl) return;
  const len = inputEl.value.trim().length;
  counterEl.textContent = `${len} / ${MAX_GIFT_MESSAGE_LENGTH} characters`;
  counterEl.classList.toggle('over-limit', len > MAX_GIFT_MESSAGE_LENGTH);
}

function formatStarIcons(rating) {
  const clamped = Math.max(0, Math.min(5, Math.round(Number(rating) || 0)));
  return '★'.repeat(clamped) + '☆'.repeat(5 - clamped);
}

function setReviewFormError(message) {
  const errEl = document.getElementById('reviewFormError');
  if (!errEl) return;
  if (message) {
    errEl.textContent = message;
    errEl.classList.remove('hidden');
  } else {
    errEl.textContent = '';
    errEl.classList.add('hidden');
  }
}

function renderReviewsModalContent(listing) {
  const titleEl = document.getElementById('reviewsModalTitle');
  const summaryEl = document.getElementById('reviewsModalSummary');
  const summaryBar = document.getElementById('reviewsSummaryBar');
  const listEl = document.getElementById('reviewsList');
  const addToCartBtn = document.getElementById('reviewsAddToCartBtn');

  const reviewCount = listing.reviewCount || 0;
  const reviewWord = reviewCount === 1 ? 'review' : 'reviews';
  const avgDisplay = listing.averageRating ? `${listing.averageRating} / 5` : 'No ratings yet';

  titleEl.textContent = `Reviews — ${listing.title}`;
  summaryEl.textContent = `By ${listing.storefrontName} • ${reviewCount} ${reviewWord}`;

  if (addToCartBtn) {
    addToCartBtn.classList.toggle('hidden', listing.status === 'unlisted');
  }

  clearChildren(summaryBar);
  appendChildren(summaryBar, [
    el(
      'div',
      {},
      el('div', {
        className: 'reviews-avg-score',
        text: listing.averageRating
          ? `${formatStarIcons(listing.averageRating)} ${avgDisplay}`
          : '☆☆☆☆☆ No ratings yet',
      }),
      el('div', {
        className: 'muted',
        text: `${reviewCount} ${reviewWord} • Storefront: ${listing.storefrontName}`,
      }),
    ),
    el('span', {
      className: listing.priceCents === 0 ? 'price free' : 'price',
      text: listing.priceCents === 0 ? 'FREE' : fmtUsd(listing.priceCents),
    }),
  ]);

  clearChildren(listEl);
  const reviews = Array.isArray(listing.reviews) ? listing.reviews : [];
  if (!reviews.length) {
    listEl.appendChild(
      el('p', {
        className: 'muted',
        text: 'No reviews yet. Be the first to share your feedback on this item!',
      }),
    );
    return;
  }

  for (const rev of reviews) {
    const timestamp = rev.createdAt ? new Date(rev.createdAt).toLocaleString() : '';
    const card = el(
      'article',
      { className: 'review-card', dataset: { reviewId: rev.reviewId || '' } },
      el(
        'div',
        { className: 'review-card-header' },
        el(
          'div',
          { className: 'review-author-group' },
          el('strong', { text: rev.buyerName || 'Marketplace Member' }),
          rev.verifiedPurchase
            ? el('span', { className: 'badge green', text: 'Verified Purchase' })
            : el('span', { className: 'badge', text: 'Unverified Purchase' }),
        ),
        el('span', {
          className: 'review-stars',
          attrs: { 'aria-label': `Rated ${rev.rating} out of 5 stars` },
          text: `${formatStarIcons(rev.rating)} (${rev.rating}/5)`,
        }),
      ),
      timestamp ? el('div', { className: 'review-timestamp', text: timestamp }) : null,
      el('p', {
        className: rev.comment ? 'review-comment' : 'muted',
        text: rev.comment || 'No written comment provided.',
      }),
    );
    listEl.appendChild(card);
  }
}

async function openReviewsModal(
  listingId,
  { openerEl = document.activeElement, focusForm = false, source = 'catalog' } = {},
) {
  const opener = openerEl instanceof HTMLElement ? openerEl : document.activeElement;
  const reviewsModal = document.getElementById('reviewsModal');
  if (!reviewsModal) return;

  try {
    const { listing } = await api(`/api/listings/${encodeURIComponent(listingId)}`);
    state.activeReviewsListingId = listing.listingId;

    setReviewFormError('');
    document.getElementById('reviewForm')?.reset();
    renderReviewsModalContent(listing);

    openDialog(reviewsModal, {
      openerEl: opener,
      initialFocusEl: focusForm
        ? document.getElementById('reviewRating')
        : document.getElementById('closeReviewsBtn'),
      fallbackFocus: () => {
        const selector =
          source === 'inventory'
            ? `[data-review-listing="${CSS.escape(listing.listingId)}"]`
            : `[data-reviews="${CSS.escape(listing.listingId)}"]`;
        return document.querySelector(selector) || document.getElementById('searchQuery');
      },
      onClose: () => {
        state.activeReviewsListingId = null;
      },
    });
  } catch (err) {
    showToast(err.message, true);
  }
}

async function handleSubmitReview(e) {
  e.preventDefault();
  const listingId = state.activeReviewsListingId;
  if (!listingId) return;

  const ratingSelect = document.getElementById('reviewRating');
  const commentEl = document.getElementById('reviewComment');
  const submitBtn = document.getElementById('reviewSubmitBtn');

  const rating = Number(ratingSelect.value);
  if (!Number.isInteger(rating) || rating < 1 || rating > 5) {
    const msg = 'Please select a star rating between 1 and 5 before submitting your review.';
    setReviewFormError(msg);
    announceAlert(msg);
    ratingSelect.focus();
    return;
  }

  setReviewFormError('');
  if (submitBtn) submitBtn.disabled = true;

  try {
    const comment = commentEl.value.trim();
    const buyerName = resolveDisplayName(state.identity?.did);
    await api(`/api/listings/${encodeURIComponent(listingId)}/reviews`, {
      method: 'POST',
      body: JSON.stringify({
        rating,
        comment,
        buyerName,
      }),
    });

    document.getElementById('reviewForm')?.reset();
    const [{ listing }] = await Promise.all([
      api(`/api/listings/${encodeURIComponent(listingId)}`),
      loadCatalog(),
    ]);
    renderReviewsModalContent(listing);

    const statusMsg = `Review submitted for ${listing.title} (${rating} out of 5 stars).`;
    showToast(statusMsg, false, { announce: false });
    announceStatus(statusMsg);
  } catch (err) {
    const errMsg = err.message || 'Unable to submit review.';
    setReviewFormError(errMsg);
    announceAlert(errMsg);
  } finally {
    if (submitBtn) submitBtn.disabled = false;
  }
}

function closeReviewsModal({ skipFocusRestore = false } = {}) {
  closeDialog(document.getElementById('reviewsModal'), { skipFocusRestore });
}

function openGiftModal(listingId, openerEl = document.activeElement) {
  const listing =
    state.listings.find((l) => l.listingId === listingId) ||
    (state.wishlist?.items || []).find((l) => l.listingId === listingId);
  const modal = document.getElementById('giftModal');
  if (!listing || !modal) return;
  state.activeGiftListingId = listingId;

  const contacts = getGiftContacts();
  const selectEl = document.getElementById('giftRecipientSelect');
  clearChildren(selectEl);
  for (const c of contacts) {
    selectEl.appendChild(createOption(c.did, c.label));
  }
  selectEl.appendChild(createOption(CUSTOM_GIFT_OPTION_VALUE, 'Enter custom resident ID...'));

  const customInput = document.getElementById('giftCustomDidInput');
  if (customInput) customInput.value = '';
  const msgInput = document.getElementById('giftMessageInput');
  if (msgInput) msgInput.value = '';
  setGiftModalError('');
  updateGiftRecipientVisibility();
  updateGiftMessageCounter();

  document.getElementById('giftModalItemSummary').textContent = `${listing.title} (${fmtPrice(listing.priceCents)}) — Select a recipient or enter a custom resident ID below.`;
  openDialog(modal, {
    openerEl,
    initialFocusEl: selectEl,
    fallbackFocus: () =>
      findByDataset('catalogGrid', 'gift', listingId) ||
      findByDataset('wishlistGrid', 'wishlistGift', listingId) ||
      document.getElementById('searchQuery'),
    onClose: () => {
      state.activeGiftListingId = null;
      setGiftModalError('');
    },
  });
}

function closeGiftModal({ skipFocusRestore = false } = {}) {
  closeDialog(document.getElementById('giftModal'), { skipFocusRestore });
}

async function handleConfirmGift(e) {
  e.preventDefault();
  if (!state.activeGiftListingId) return;
  const selectEl = document.getElementById('giftRecipientSelect');
  const isCustom = selectEl.value === CUSTOM_GIFT_OPTION_VALUE;
  const customInput = document.getElementById('giftCustomDidInput');
  const recipientDid = isCustom ? (customInput?.value || '').trim() : selectEl.value;
  if (!recipientDid) {
    setGiftModalError('Please enter a valid recipient ID.');
    return;
  }
  const recipientName = isCustom
    ? resolveDisplayName(recipientDid)
    : selectEl.options[selectEl.selectedIndex]?.textContent || 'your friend';
  const giftMessage = document.getElementById('giftMessageInput')?.value ?? '';
  const listingId = state.activeGiftListingId;

  setGiftModalError('');
  const result = await addToCart(listingId, recipientDid, recipientName, giftMessage);
  if (result.ok) {
    closeGiftModal();
  } else {
    setGiftModalError(result.error);
  }
}

async function addToCart(listingId, giftToDid, recipientName = null, giftMessage = null) {
  const listing =
    state.listings.find((l) => l.listingId === listingId) ||
    (state.wishlist?.items || []).find((l) => l.listingId === listingId) ||
    state.cart.items.find((i) => i.listingId === listingId);
  const isFree = listing?.priceCents === 0;
  const recipientDid = giftToDid || state.identity?.did;
  const isSelf = !giftToDid || giftToDid === state.identity?.did;
  const listingTitle = listing?.title || 'This free item';

  if (isFree) {
    if (isSelf && hasOwnedActiveLicense(listingId)) {
      const msg = `You have already claimed "${listingTitle}". You can still gift it to a friend.`;
      showToast(msg, false, { variant: 'warning' });
      return { ok: false, error: msg };
    }
    if (isFreebieInCartForRecipient(listingId, recipientDid)) {
      const targetName = recipientName || resolveDisplayName(giftToDid);
      const msg = isSelf
        ? `"${listingTitle}" is already in your cart.`
        : `"${listingTitle}" is already in your cart for ${targetName}.`;
      showToast(msg, false, { variant: 'warning' });
      return { ok: false, error: msg };
    }
    if (!isSelf && hasActiveLicenseForRecipientInInventory(listingId, recipientDid)) {
      const targetName = recipientName || resolveDisplayName(giftToDid);
      const msg = `${targetName} has already claimed "${listingTitle}".`;
      showToast(msg, false, { variant: 'warning' });
      return { ok: false, error: msg };
    }
  }
  try {
    const payload = {
      listingId,
      giftToDid,
    };
    if (giftMessage !== null && giftMessage !== undefined && giftMessage !== '') {
      payload.giftMessage = giftMessage;
    }
    const { cart } = await api('/api/cart/items', {
      method: 'POST',
      body: JSON.stringify(payload),
    });
    state.cart = cart;
    renderCart();
    if (isFree && isSelf && state.listings.length) renderCatalog();
    if (giftToDid) {
      const targetName = recipientName || resolveDisplayName(giftToDid);
      showToast(`Added gift for ${targetName} to your cart!`);
    } else {
      showToast('Added item to your cart!');
    }
    return { ok: true, cart };
  } catch (err) {
    showToast(err.message, true);
    return { ok: false, error: err.message };
  }
}

async function removeCartItemById(cartItemId, itemTitle = 'item') {
  try {
    const { cart } = await api(`/api/cart/items/${encodeURIComponent(cartItemId)}`, {
      method: 'DELETE',
    });
    state.cart = cart;
    renderCart();
    if (state.listings.length) renderCatalog();
    const checkoutResult = document.getElementById('checkoutResult');
    if (checkoutResult) {
      checkoutResult.classList.add('hidden');
      clearChildren(checkoutResult);
    }
    const remaining = cart.itemCount || 0;
    const remainingText =
      remaining === 0
        ? 'Cart is now empty.'
        : `${remaining} ${remaining === 1 ? 'item' : 'items'} remaining in cart.`;
    announceStatus(`Removed ${itemTitle || 'item'} from cart. ${remainingText}`);
    return true;
  } catch (err) {
    showToast(err.message, true);
    return false;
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
  if (state.listings.length) renderCatalog();
}

function renderCart() {
  document.getElementById('cartCountBadge').textContent = String(state.cart.itemCount || 0);
  const listEl = document.getElementById('cartItemsList');
  const totalsEl = document.getElementById('checkoutTotals');
  const paymentSecurityBanner = document.getElementById('paymentSecurityBanner');
  const paymentMethodField = document.getElementById('paymentMethodField');
  const checkoutBtn = document.getElementById('checkoutBtn');
  clearChildren(totalsEl);

  renderListPreservingFocus(listEl, () => {
    clearChildren(listEl);

    if (!state.cart.items.length) {
      listEl.appendChild(
        el('p', {
          className: 'muted',
          attrs: { tabindex: '-1', 'data-empty-state': 'cart' },
          text: 'Your cart is empty. Browse the Catalog to try on items or add them to your cart.',
        }),
      );
      return;
    }

    for (const i of state.cart.items) {
      const recipientName = resolveDisplayName(i.recipientDid);
      const isFree = i.priceCents === 0;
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
              `${i.storefrontName} • `,
              i.giftToDid ? 'Gift for: ' : 'For: ',
              el('strong', { text: recipientName }),
              i.giftToDid ? [' ', el('span', { className: 'badge purple', text: 'Gift' })] : null,
              isFree ? [' ', el('span', { className: 'badge green', text: 'Free' })] : null,
            ),
            i.giftMessage
              ? el('div', { className: 'gift-note-preview' }, el('strong', { text: 'Gift note: ' }), i.giftMessage)
              : null,
          ),
          el(
            'div',
            { className: 'cart-row-actions' },
            el('span', {
              className: isFree ? 'price free' : 'price',
              text: fmtPrice(i.priceCents),
            }),
            el('button', {
              className: 'btn',
              dataset: { saveForLater: i.cartItemId },
              text: 'Save for Later',
              onClick: () => saveCartItemForLater(i),
            }),
            el('button', {
              className: 'btn danger',
              dataset: { removeCart: i.cartItemId },
              text: 'Remove',
              onClick: () => removeCartItemById(i.cartItemId, i.title),
            }),
          ),
        ),
      );
      listEl.appendChild(card);
    }
  });

  if (!state.cart.items.length) {
    appendChildren(totalsEl, [
      el(
        'div',
        { className: 'row-between' },
        el('span', { text: 'Subtotal (0 items)' }),
        el('span', { text: '$0.00' }),
      ),
      el(
        'div',
        { className: 'row-between total-divider' },
        el('strong', { text: 'Total' }),
        el('strong', { text: '$0.00' }),
      ),
    ]);
    if (paymentSecurityBanner) paymentSecurityBanner.classList.add('hidden');
    if (paymentMethodField) paymentMethodField.classList.add('hidden');
    checkoutBtn.disabled = true;
    checkoutBtn.textContent = 'Complete Purchase';
    return;
  }

  const isFreeCart = state.cart.totalCents === 0;
  if (paymentSecurityBanner) paymentSecurityBanner.classList.toggle('hidden', isFreeCart);
  if (paymentMethodField) paymentMethodField.classList.toggle('hidden', isFreeCart);
  checkoutBtn.disabled = false;
  checkoutBtn.textContent = isFreeCart ? 'Claim Free Items' : 'Complete Purchase';

  const itemLabel = state.cart.itemCount === 1 ? '1 item' : `${state.cart.itemCount} items`;
  const formattedTotal = fmtPrice(state.cart.totalCents);
  appendChildren(totalsEl, [
    el(
      'div',
      { className: 'row-between' },
      el('span', { text: `Subtotal (${itemLabel})` }),
      el('span', { className: isFreeCart ? 'price free' : undefined, text: formattedTotal }),
    ),
    el(
      'div',
      { className: 'row-between total-divider' },
      el('strong', { text: 'Total' }),
      el('strong', { className: isFreeCart ? 'price free' : undefined, text: formattedTotal }),
    ),
  ]);
}

function formatCheckoutErrorPresentation(err) {
  const rawMessage = String(err?.message || 'Unable to complete checkout').trim();
  const normalizedMessage = rawMessage.endsWith('.') ? rawMessage : `${rawMessage}.`;
  const details = err?.details && typeof err.details === 'object' ? err.details : null;

  switch (err?.code) {
    case 'PAYMENT_DECLINED':
      return {
        badgeClass: 'badge red',
        badgeText: 'Payment Declined',
        bodyText: `${normalizedMessage} Your cart was not charged and no items were issued.`,
        toastText: rawMessage,
        alertText: `Payment declined: ${normalizedMessage} Your cart was not charged and no items were issued.`,
        action: null,
      };
    case 'FREEBIE_ALREADY_CLAIMED': {
      const title = details?.listingTitle || null;
      const fallbackBody = title
        ? `You have already claimed "${title}". Remove it from your cart to continue.`
        : normalizedMessage;
      const bodyCore = rawMessage.includes('did:key') ? fallbackBody : normalizedMessage;
      const hasCartItem =
        Boolean(details?.cartItemId) &&
        state.cart.items.some((item) => item.cartItemId === details.cartItemId);
      return {
        badgeClass: 'badge amber',
        badgeText: 'Already Claimed',
        bodyText: `${bodyCore} Your cart was not charged and no items were issued.`,
        toastText: bodyCore,
        alertText: `Already claimed: ${bodyCore} Your cart was not charged and no items were issued.`,
        action: hasCartItem
          ? {
              type: 'remove-item',
              cartItemId: details.cartItemId,
              listingTitle: title || 'item',
              label: title ? `Remove "${title}" from Cart` : 'Remove Conflicting Item',
            }
          : null,
      };
    }
    case 'EMPTY_CART':
      return {
        badgeClass: 'badge amber',
        badgeText: 'Cart Empty',
        bodyText: 'Your cart is empty. Add an item from the Catalog before checking out.',
        toastText: 'Your cart is empty. Add an item from the Catalog first.',
        alertText: 'Cart empty: Your cart is empty. Add an item from the Catalog before checking out.',
        action: { type: 'browse-catalog', label: 'Browse Catalog' },
      };
    case 'LISTING_UNLISTED': {
      const title = details?.listingTitle || null;
      const hasCartItem =
        Boolean(details?.cartItemId) &&
        state.cart.items.some((item) => item.cartItemId === details.cartItemId);
      return {
        badgeClass: 'badge amber',
        badgeText: 'Item Unavailable',
        bodyText: `${normalizedMessage} Your cart was not charged and no items were issued.`,
        toastText: rawMessage,
        alertText: `Item unavailable: ${normalizedMessage} Your cart was not charged and no items were issued.`,
        action: hasCartItem
          ? {
              type: 'remove-item',
              cartItemId: details.cartItemId,
              listingTitle: title || 'item',
              label: title ? `Remove "${title}" from Cart` : 'Remove Unavailable Item',
            }
          : null,
      };
    }
    default:
      return {
        badgeClass: 'badge red',
        badgeText: 'Checkout Unavailable',
        bodyText: `${normalizedMessage} Your cart was not charged and no items were issued.`,
        toastText: rawMessage,
        alertText: `Checkout unavailable: ${normalizedMessage} Your cart was not charged and no items were issued.`,
        action: null,
      };
  }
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
    clearChildren(resultBox);
    appendChildren(resultBox, [
      el('div', {
        className: 'badge green',
        text: isFreeOrder ? 'Free Items Claimed' : 'Order Confirmed',
      }),
      el(
        'p',
        { className: 'muted', style: { marginTop: '8px' } },
        `${isFreeOrder ? 'Your free order' : 'Thank you for your purchase! Order'} `,
        el('strong', { text: data.order.orderId }),
        ` is complete, and ${itemCount} ${itemWord} been delivered to your inventory.`,
      ),
      el(
        'details',
        { style: { marginTop: '10px' } },
        el('summary', { text: 'Order receipt details' }),
        renderCodeBlock(data.licenses[0].receipt, 'Order receipt JSON'),
      ),
    ]);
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
    const presentation = formatCheckoutErrorPresentation(err);
    resultBox.classList.remove('hidden');
    clearChildren(resultBox);

    let recoveryEl = null;
    if (presentation.action?.type === 'remove-item') {
      const { cartItemId, listingTitle, label } = presentation.action;
      recoveryEl = el(
        'div',
        { className: 'row-actions', style: { marginBottom: '0' } },
        el('button', {
          className: 'btn danger btn-sm',
          dataset: { recoveryRemove: cartItemId },
          text: label,
          onClick: async () => {
            const removed = await removeCartItemById(cartItemId, listingTitle);
            if (removed && resultBox !== document.getElementById('checkoutResult')) {
              resultBox.classList.add('hidden');
              clearChildren(resultBox);
            }
          },
        }),
      );
    } else if (presentation.action?.type === 'browse-catalog') {
      recoveryEl = el(
        'div',
        { className: 'row-actions', style: { marginBottom: '0' } },
        el('button', {
          className: 'btn secondary btn-sm',
          text: presentation.action.label,
          onClick: () => switchRole('buyer', { tabId: 'catalog', focus: true }),
        }),
      );
    }

    appendChildren(resultBox, [
      el('div', { className: presentation.badgeClass, text: presentation.badgeText }),
      el('p', {
        className: 'muted',
        style: { marginTop: '8px' },
        text: presentation.bodyText,
      }),
      recoveryEl,
    ]);
    showToast(presentation.toastText, true, { announce: false });
    announceAlert(presentation.alertText);
  }
}

async function handleBuyerCheckout() {
  if (!state.cart.items.length) return;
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
  if (state.listings.length) renderCatalog();

  const listEl = document.getElementById('inventoryList');
  renderListPreservingFocus(listEl, () => {
    clearChildren(listEl);

    if (!state.inventory.length) {
      listEl.appendChild(
        el('div', {
          className: 'card muted',
          attrs: { tabindex: '-1', 'data-empty-state': 'inventory' },
          text: "You haven't purchased any items yet. Browse the Catalog to find something you like.",
        }),
      );
      return;
    }

    for (const lic of state.inventory) {
      const ownedVer = lic.ownedVersion || 1;
      const latestVer = lic.latestVersion || ownedVer;
      const versions = Array.isArray(lic.availableVersions) && lic.availableVersions.length
        ? [...lic.availableVersions].sort((a, b) => b.version - a.version)
        : [{ version: ownedVer, releaseNotes: 'Installed version' }];

      const versionSelect = el('select', {
        className: 'version-select',
        attrs: { 'aria-label': `Select version to redeliver for ${lic.listingTitle}` },
      });
      for (const v of versions) {
        const tags = [];
        if (v.version === latestVer) tags.push('Latest');
        if (v.version === ownedVer) tags.push('Installed');
        const suffix = tags.length ? ` (${tags.join(', ')})` : '';
        versionSelect.appendChild(createOption(String(v.version), `v${v.version}${suffix}`));
      }
      versionSelect.value = String(latestVer);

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
                text: lic.revoked ? 'Refunded' : 'Active',
              }),
              ' ',
              el('span', { className: 'badge', text: `v${ownedVer}` }),
              lic.updateAvailable
                ? [' ', el('span', { className: 'badge amber', text: `Update Available (v${latestVer})` })]
                : null,
              lic.listingStatus === 'unlisted'
                ? [' ', el('span', { className: 'badge', text: 'Unlisted' })]
                : null,
              lic.priceCents === 0 ? [' ', el('span', { className: 'badge green', text: 'Free' })] : null,
              lic.isGift ? [' ', el('span', { className: 'badge purple', text: 'Gift' })] : null,
            ),
            el(
              'p',
              { className: 'muted' },
              `Order ${lic.orderId} • Owner: `,
              el('strong', { text: resolveDisplayName(lic.buyerDid) }),
              lic.isGift
                ? [' • From: ', el('strong', { text: resolveDisplayName(lic.purchaserDid) })]
                : null,
            ),
            lic.giftMessage
              ? el('p', { className: 'gift-note-box' }, el('strong', { text: 'Gift note: ' }), lic.giftMessage)
              : null,
          ),
          el(
            'div',
            { className: 'card-actions' },
            versions.length > 1 ? versionSelect : null,
            el('button', {
              className: 'btn primary',
              dataset: { redeliver: lic.licenseId },
              text: lic.updateAvailable ? `Update to v${latestVer}` : 'Redeliver Item',
              onClick: () => handleRedelivery(lic.licenseId, Number(versionSelect.value) || null),
            }),
            !lic.revoked
              ? el('button', {
                  className: 'btn secondary',
                  dataset: { reviewListing: lic.listingId },
                  attrs: { type: 'button' },
                  text: 'Write a Review',
                  onClick: (event) =>
                    openReviewsModal(lic.listingId, {
                      openerEl: event.currentTarget,
                      focusForm: true,
                      source: 'inventory',
                    }),
                })
              : null,
            !lic.revoked && lic.priceCents > 0
              ? el('button', {
                  className: 'btn danger',
                  dataset: { refund: lic.licenseId },
                  text: 'Request Refund',
                  onClick: () => handleRefund(lic.licenseId),
                })
              : null,
          ),
        ),
        el(
          'details',
          { style: { marginTop: '10px' } },
          el('summary', { text: 'Receipt details' }),
          renderCodeBlock(lic.receipt, `Receipt JSON for ${lic.listingTitle}`),
        ),
      );
      listEl.appendChild(card);
    }
  });
}

async function handleRedelivery(licenseId, version = null) {
  const out = document.getElementById('redeliveryOutput');
  try {
    const payload = version !== null && Number.isInteger(version) ? { version } : {};
    const res = await api(`/api/licenses/${encodeURIComponent(licenseId)}/redeliver`, {
      method: 'POST',
      body: JSON.stringify(payload),
    });
    out.classList.remove('hidden');
    clearChildren(out);
    appendChildren(out, [
      el('div', { className: 'badge green', text: `Item Redelivered (v${res.version || 1})` }),
      el('h3', {
        style: { margin: '8px 0 4px' },
        text: `${res.listingTitle} (Delivery #${res.redeliveryCount})`,
      }),
      el('p', {
        className: 'muted',
        text: res.receiptReissued
          ? `Delivered version v${res.version} and reissued your license receipt for this version.`
          : `Version v${res.version || 1} has been redelivered and is ready to use in your inventory.`,
      }),
    ]);
    showToast(`Redelivered "${res.listingTitle}" (v${res.version || 1}) to your inventory.`, false, { announce: false });
    announceStatus(
      `Redelivered ${res.listingTitle} version ${res.version || 1} to your inventory (delivery #${res.redeliveryCount}).`,
    );
    await loadOrders();
  } catch (err) {
    out.classList.remove('hidden');
    clearChildren(out);
    appendChildren(out, [
      el('div', { className: 'badge red', text: 'Redelivery Unavailable' }),
      el('p', { className: 'muted', text: err.message }),
    ]);
    showToast(err.message, true, { announce: false });
    announceAlert(`Redelivery unavailable: ${err.message}`);
  }
}

async function handleRefund(licenseId) {
  try {
    await api(`/api/licenses/${encodeURIComponent(licenseId)}/refund`, {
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
    clearChildren(previewEl);
    appendChildren(previewEl, [
      el('strong', { text: 'Invalid Price:' }),
      ' Paid listings must be at least ',
      el('strong', { text: '$0.50' }),
      ' (or set ',
      el('strong', { text: '$0.00' }),
      ' to publish a freebie).',
    ]);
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
  clearChildren(previewEl);
  appendChildren(previewEl, [
    el('strong', { text: `Estimated Earnings Preview${freeLabel}:` }),
    ` List Price ${fmtUsd(cents)} → Marketplace Fee (10%): ${fmtUsd(platformFee)} • Processing Fee: ${fmtUsd(procFee)} • `,
    el('strong', { text: `Your Estimated Earnings: ${fmtUsd(net)}` }),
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
    const tags = parseTagsInput(document.getElementById('pubTags')?.value || '');

    const assetFileInput = document.getElementById('pubAssetFile');
    const assetFile = assetFileInput?.files?.[0];
    if (!assetFile) {
      throw new Error('Please select a 3D asset file (.glb, .gltf, .vrm, or .fbx) to publish.');
    }

    const rawMeshBytes = new Uint8Array(await assetFile.arrayBuffer());
    const assetFormat = detect3dAssetFormat(rawMeshBytes, assetFile.name);
    const encrypted = await encryptAssetInBrowser(rawMeshBytes);
    const provenanceManifest = await signObjectInBrowser(
      {
        schema: 'linkpoint.worlds/provenance/v1',
        creatorDid: state.identity.did,
        assetHash: encrypted.blake3Hash,
        assetFormat,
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

    const uploadedBlob = await uploadEncryptedBlob(encrypted, assetFormat);

    let thumbnailUrl = null;
    const thumbFile = document.getElementById('pubThumbnailFile')?.files?.[0];
    if (thumbFile) {
      const uploadedThumb = await uploadMediaImage(thumbFile);
      thumbnailUrl = uploadedThumb.url;
    }

    const galleryImages = [];
    const galleryFiles = Array.from(document.getElementById('pubGalleryFiles')?.files || []).slice(0, 8);
    for (const imgFile of galleryFiles) {
      const uploadedImg = await uploadMediaImage(imgFile);
      galleryImages.push(uploadedImg.url);
    }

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
        assetFormat,
        assetHash: uploadedBlob.blake3Hash,
        provenanceManifest,
        tags,
        thumbnailUrl,
        galleryImages,
      }),
    });
    showToast(`Published "${listing.title}" (${assetFormat.toUpperCase()}) to the marketplace!`);
    document.getElementById('publishForm').reset();
    const thumbPreview = document.getElementById('pubThumbnailPreview');
    const galleryPreview = document.getElementById('pubGalleryPreview');
    if (thumbPreview) clearChildren(thumbPreview);
    if (galleryPreview) clearChildren(galleryPreview);
    updateLiveFeePreview();
    await Promise.all([loadCatalog(), loadCreatorListings()]);
  } catch (err) {
    showToast(err.message, true);
  }
}

async function loadCreatorListings() {
  const listEl = document.getElementById('creatorListingsList');
  if (!listEl) return;
  try {
    const data = await api('/api/listings?includeUnlisted=true');
    state.creatorListings = data.listings || [];
    renderListPreservingFocus(listEl, () => {
      clearChildren(listEl);

      if (!state.creatorListings.length) {
        listEl.appendChild(
          el('p', {
            className: 'muted',
            attrs: { tabindex: '-1', 'data-empty-state': 'creator-listings' },
            text: 'No listings published from your storefront yet. Use the form above to publish your first item.',
          }),
        );
        return;
      }

      for (const l of state.creatorListings) {
        const isUnlisted = l.status === 'unlisted';
        const isFree = l.priceCents === 0;
        const card = el(
          'div',
          { className: `status-card${isUnlisted ? ' unlisted' : ''}` },
          el(
            'div',
            { className: 'row-between' },
            el(
              'div',
              {},
              el('strong', { text: l.title }),
              ' ',
              el('span', { className: 'badge', text: `v${l.currentVersion || 1}` }),
              ' ',
              el('span', {
                className: `badge ${isUnlisted ? 'amber' : 'green'}`,
                text: isUnlisted ? 'Unlisted' : 'Active',
              }),
              el(
                'div',
                { className: 'muted' },
                `${l.category} • ${l.maturityRating} • ${isFree ? 'FREE' : fmtUsd(l.priceCents)}`,
              ),
            ),
            el(
              'div',
              { className: 'card-actions' },
              el('button', {
                className: 'btn secondary',
                dataset: { editListing: l.listingId },
                text: 'Edit',
                onClick: (event) => openEditListingModal(l.listingId, event.currentTarget),
              }),
              el('button', {
                className: 'btn primary',
                dataset: { publishVersion: l.listingId },
                text: 'Publish Update',
                onClick: (event) => openPublishVersionModal(l.listingId, event.currentTarget),
              }),
              el('button', {
                className: isUnlisted ? 'btn secondary' : 'btn danger',
                dataset: { toggleStatus: l.listingId },
                text: isUnlisted ? 'Relist' : 'Unlist',
                onClick: () => handleToggleListingStatus(l.listingId, isUnlisted ? 'active' : 'unlisted'),
              }),
            ),
          ),
        );
        listEl.appendChild(card);
      }
    });
  } catch (err) {
    showToast(err.message, true);
  }
}

function openEditListingModal(listingId, openerEl = document.activeElement) {
  const listing = state.creatorListings.find((l) => l.listingId === listingId);
  const modal = document.getElementById('editListingModal');
  if (!listing || !modal) return;
  state.editingListingId = listingId;
  const titleInput = document.getElementById('editTitle');
  titleInput.value = listing.title;
  document.getElementById('editDesc').value = listing.description || '';
  const editTagsEl = document.getElementById('editTags');
  if (editTagsEl) editTagsEl.value = (listing.tags || []).join(', ');
  document.getElementById('editCategory').value = listing.category;
  document.getElementById('editMaturity').value = listing.maturityRating;
  document.getElementById('editPrice').value = (listing.priceCents / 100).toFixed(2);
  document.getElementById('editCopy').checked = Boolean(listing.permissions?.copy);
  document.getElementById('editModify').checked = Boolean(listing.permissions?.modify);
  document.getElementById('editTransfer').checked = Boolean(listing.permissions?.transfer);
  document.getElementById('editDemo').checked = Boolean(listing.demoEnabled);
  openDialog(modal, {
    openerEl,
    initialFocusEl: titleInput,
    fallbackFocus: () =>
      findByDataset('creatorListingsList', 'editListing', listingId) || document.getElementById('pubTitle'),
    onClose: () => {
      state.editingListingId = null;
    },
  });
}

function closeEditListingModal({ skipFocusRestore = false } = {}) {
  closeDialog(document.getElementById('editListingModal'), { skipFocusRestore });
}

async function handleSaveListingEdit(e) {
  e.preventDefault();
  if (!state.editingListingId) return;
  try {
    const listingId = state.editingListingId;
    await api(`/api/listings/${encodeURIComponent(listingId)}`, {
      method: 'PATCH',
      body: JSON.stringify({
        title: document.getElementById('editTitle').value.trim(),
        description: document.getElementById('editDesc').value.trim(),
        tags: parseTagsInput(document.getElementById('editTags')?.value || ''),
        category: document.getElementById('editCategory').value,
        maturityRating: document.getElementById('editMaturity').value,
        priceCents: Math.round(Number(document.getElementById('editPrice').value) * 100),
        permissions: {
          copy: document.getElementById('editCopy').checked,
          modify: document.getElementById('editModify').checked,
          transfer: document.getElementById('editTransfer').checked,
        },
        demoEnabled: document.getElementById('editDemo').checked,
      }),
    });
    await Promise.all([loadCreatorListings(), loadCatalog(), loadWishlist(), loadOrders()]);
    closeEditListingModal();
    showToast('Listing updated!');
  } catch (err) {
    showToast(err.message, true);
  }
}

async function handleToggleListingStatus(listingId, nextStatus) {
  try {
    await api(`/api/listings/${encodeURIComponent(listingId)}`, {
      method: 'PATCH',
      body: JSON.stringify({ status: nextStatus }),
    });
    showToast(nextStatus === 'unlisted' ? 'Listing unlisted from public catalog.' : 'Listing relisted in public catalog.');
    await Promise.all([loadCreatorListings(), loadCatalog(), loadWishlist(), loadOrders()]);
  } catch (err) {
    showToast(err.message, true);
  }
}

function openPublishVersionModal(listingId, openerEl = document.activeElement) {
  const listing = state.creatorListings.find((l) => l.listingId === listingId);
  const modal = document.getElementById('publishVersionModal');
  if (!listing || !modal) return;
  state.versioningListingId = listingId;
  const nextVer = (listing.currentVersion || 1) + 1;
  document.getElementById('publishVersionSummary').textContent = `${listing.title} — Publishing v${nextVer}`;
  const releaseNotesInput = document.getElementById('verReleaseNotes');
  releaseNotesInput.value = '';
  document.getElementById('verWasmScriptId').value = listing.wasmScriptId || '';
  const verAssetFile = document.getElementById('verAssetFile');
  if (verAssetFile) verAssetFile.value = '';
  openDialog(modal, {
    openerEl,
    initialFocusEl: releaseNotesInput,
    fallbackFocus: () =>
      findByDataset('creatorListingsList', 'publishVersion', listingId) || document.getElementById('pubTitle'),
    onClose: () => {
      state.versioningListingId = null;
    },
  });
}

function closePublishVersionModal({ skipFocusRestore = false } = {}) {
  closeDialog(document.getElementById('publishVersionModal'), { skipFocusRestore });
}

async function handlePublishListingVersion(e) {
  e.preventDefault();
  if (!state.versioningListingId) return;
  const listing = state.creatorListings.find((l) => l.listingId === state.versioningListingId);
  if (!listing) return;
  try {
    const releaseNotes = document.getElementById('verReleaseNotes').value.trim();
    const wasmScriptId = document.getElementById('verWasmScriptId').value.trim() || null;
    const assetFile = document.getElementById('verAssetFile')?.files?.[0];
    if (!assetFile) {
      throw new Error('Please select an updated 3D asset file (.glb, .gltf, .vrm, or .fbx).');
    }

    const rawMeshBytes = new Uint8Array(await assetFile.arrayBuffer());
    const assetFormat = detect3dAssetFormat(rawMeshBytes, assetFile.name);
    const encrypted = await encryptAssetInBrowser(rawMeshBytes);
    const provenanceManifest = await signObjectInBrowser(
      {
        schema: 'linkpoint.worlds/provenance/v1',
        creatorDid: state.identity.did,
        assetHash: encrypted.blake3Hash,
        assetFormat,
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

    const uploadedBlob = await uploadEncryptedBlob(encrypted, assetFormat);

    const { version } = await api(`/api/listings/${encodeURIComponent(listing.listingId)}/versions`, {
      method: 'POST',
      body: JSON.stringify({
        assetFormat,
        assetHash: uploadedBlob.blake3Hash,
        provenanceManifest,
        wasmScriptId,
        releaseNotes,
      }),
    });
    await Promise.all([loadCreatorListings(), loadCatalog(), loadOrders()]);
    closePublishVersionModal();
    showToast(`Published v${version.version} (${assetFormat.toUpperCase()}) for "${listing.title}"!`);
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
  const feeScheduleBox = document.getElementById('feeScheduleBox');
  clearChildren(feeScheduleBox);
  appendChildren(feeScheduleBox, [
    el('strong', { text: 'Marketplace Commission:' }),
    ' 10% platform fee plus standard payment processing fees.',
    el('br'),
    el('span', {
      className: 'muted',
      text: 'Earnings are held for a 7-day refund window before automatic payout to your connected payout account.',
    }),
  ]);

  const balancesEl = document.getElementById('creatorBalances');
  clearChildren(balancesEl);
  appendChildren(balancesEl, [
    el(
      'div',
      { className: 'kpi' },
      el('div', { className: 'label', text: 'Pending (7-Day Hold)' }),
      el('div', { className: 'val', text: fmtUsd(summary.balances.escrowHeldCents) }),
    ),
    el(
      'div',
      { className: 'kpi' },
      el('div', { className: 'label', text: 'Paid Out' }),
      el('div', {
        className: 'val',
        style: { color: '#4ade80' },
        text: fmtUsd(summary.balances.paidOutCents),
      }),
    ),
    el(
      'div',
      { className: 'kpi' },
      el('div', { className: 'label', text: 'Ready for Payout' }),
      el('div', { className: 'val', text: fmtUsd(summary.balances.clearedReadyCents) }),
    ),
    el(
      'div',
      { className: 'kpi' },
      el('div', { className: 'label', text: 'Refunded' }),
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
    listEl.appendChild(el('p', { className: 'muted', text: 'No sales recorded for your storefront yet.' }));
  } else {
    for (const e of summary.ledger) {
      const statusLabel = e.status === 'paid_out' ? 'Paid Out' : e.status === 'refunded' ? 'Refunded' : 'Pending';
      const statusClass = e.status === 'paid_out' ? 'green' : e.status === 'refunded' ? 'red' : 'amber';
      listEl.appendChild(
        el(
          'div',
          { className: 'status-card' },
          el(
            'div',
            { className: 'row-between' },
            el('strong', { text: e.listingTitle }),
            el('span', { className: `badge ${statusClass}`, text: statusLabel }),
          ),
          el('div', {
            className: 'muted',
            text: `Sale ${fmtUsd(e.grossAmountCents)} • Your Earnings ${fmtUsd(e.creatorNetCents)}`,
          }),
        ),
      );
    }
  }
}

/* --- Developer Inspector Controls --- */

async function loadCreatorNodeToggles() {
  const bootstrapFresh = await api('/api/bootstrap');
  const toggleEl = document.getElementById('creatorNodeToggles');
  renderListPreservingFocus(
    toggleEl,
    () => {
      clearChildren(toggleEl);

      for (const sf of bootstrapFresh.storefronts) {
        const btn = el(
          'button',
          {
            className: 'btn',
            dataset: { toggleNode: sf.creatorDid, online: String(sf.creatorNodeOnline) },
            onClick: async () => {
              const noteEl = document.getElementById('devNodeResult');
              try {
                const nextOnline = btn.dataset.online !== 'true';
                await api('/api/creators/node-status', {
                  method: 'POST',
                  body: JSON.stringify({ creatorDid: btn.dataset.toggleNode, online: nextOnline }),
                });
                noteEl.textContent = `Creator node switched ${nextOnline ? 'ONLINE' : 'OFFLINE'}.`;
                showToast(`Creator node switched ${nextOnline ? 'ONLINE' : 'OFFLINE'}`);
                await loadCreatorNodeToggles();
              } catch (err) {
                noteEl.textContent = `Server response: ${err.message}`;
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
    },
    { fallbackTarget: toggleEl },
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
  clearChildren(crlList);
  if (!revocationList.entries.length) {
    crlList.appendChild(
      el('p', {
        className: 'muted',
        text: 'No revoked licenses yet. Process a refund in Inventory to append to the signed CRL.',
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
          `${l.listingTitle} (${l.licenseId}) — ${l.revoked ? 'REVOKED' : 'ACTIVE'}${l.isGift ? ' • GIFT' : ''}`,
        ),
      );
    }
  } else {
    sel.appendChild(createOption('', '(Purchase an item first to test verification)'));
  }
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
    const resultsEl = document.getElementById('verifierResults');
    clearChildren(resultsEl);
    appendChildren(resultsEl, [
      el(
        'div',
        { className: 'status-card blocked' },
        el(
          'div',
          { className: 'row-between' },
          el('strong', { text: 'Verification Rejected' }),
          el('span', { className: 'badge red', text: 'ERROR' }),
        ),
        el('p', { className: 'muted', text: err.message }),
      ),
    ]);
    showToast(err.message, true);
  }
}

if (typeof document !== 'undefined') {
  init();
}

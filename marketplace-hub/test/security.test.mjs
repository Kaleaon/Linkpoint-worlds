import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import { createHubServer } from '../src/server.mjs';
import { blake3Hex } from '../src/crypto/blake3.mjs';
import { createTabsController } from '../src/public/components/tabs.js';
import { renderListPreservingFocus } from '../src/public/components/list-focus.js';
import { escapeHtml } from '../src/public/app.js';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const APP_JS_PATH = path.resolve(__dirname, '../src/public/app.js');

function escapeTextForSerialization(str) {
  return String(str)
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;');
}

function escapeAttrForSerialization(str) {
  return escapeTextForSerialization(str).replaceAll('"', '&quot;');
}

/**
 * Lightweight zero-dependency DOM harness for exercising public/app.js in Node
 * without jsdom. Serializes text nodes and attributes using standard HTML escaping
 * and tracks event listeners so interactive flows can be triggered end-to-end.
 */
function createMockDom() {
  class TextNode {
    constructor(data) {
      this.nodeType = 3;
      this.data = String(data);
    }
    get textContent() {
      return this.data;
    }
    set textContent(v) {
      this.data = String(v);
    }
    serialize() {
      return escapeTextForSerialization(this.data);
    }
  }

  class ElementNode {
    constructor(tagName, id = '') {
      this.nodeType = 1;
      this.tagName = tagName.toUpperCase();
      this.id = id;
      this.className = '';
      this.children = [];
      this.listeners = new Map();
      this.style = {};
      this.value = '';
      this.checked = false;
      this.attrs = Object.create(null);
      this._dataset = Object.create(null);
      this.dataset = new Proxy(this._dataset, {
        set: (target, prop, val) => {
          target[String(prop)] = String(val);
          return true;
        },
        get: (target, prop) => target[String(prop)],
      });
      this.classList = {
        add: (...cls) => {
          const set = new Set(this.className.split(/\s+/).filter(Boolean));
          for (const c of cls) set.add(c);
          this.className = [...set].join(' ');
        },
        remove: (...cls) => {
          const set = new Set(this.className.split(/\s+/).filter(Boolean));
          for (const c of cls) set.delete(c);
          this.className = [...set].join(' ');
        },
        toggle: (c, force) => {
          const set = new Set(this.className.split(/\s+/).filter(Boolean));
          if (force === undefined ? !set.has(c) : force) set.add(c);
          else set.delete(c);
          this.className = [...set].join(' ');
        },
      };
    }

    get firstChild() {
      return this.children[0] || null;
    }

    appendChild(child) {
      this.children.push(child);
      if (this.tagName === 'SELECT' && child.tagName === 'OPTION' && this.children.length === 1) {
        this.value = child.value;
      }
      return child;
    }

    removeChild(child) {
      const idx = this.children.indexOf(child);
      if (idx >= 0) this.children.splice(idx, 1);
      return child;
    }

    get textContent() {
      return this.children.map((c) => c.textContent).join('');
    }

    set textContent(v) {
      this.children = [new TextNode(v)];
    }

    get innerHTML() {
      return this.children.map((c) => c.serialize()).join('');
    }

    set innerHTML(_v) {
      throw new Error('Unexpected innerHTML assignment in app.js');
    }

    insertAdjacentHTML() {
      throw new Error('Unexpected insertAdjacentHTML call in app.js');
    }

    setAttribute(name, value) {
      this.attrs[String(name)] = String(value);
    }

    getAttribute(name) {
      return Object.prototype.hasOwnProperty.call(this.attrs, name) ? this.attrs[name] : null;
    }

    removeAttribute(name) {
      delete this.attrs[String(name)];
    }

    querySelectorAll() {
      return [];
    }

    focus() {}

    scrollIntoView() {}

    showModal() {
      this.open = true;
    }

    close() {
      this.open = false;
    }

    addEventListener(type, fn) {
      if (!this.listeners.has(type)) this.listeners.set(type, []);
      this.listeners.get(type).push(fn);
    }

    async click() {
      const fns = this.listeners.get('click') || [];
      for (const fn of fns) {
        await fn({ preventDefault() {} });
      }
    }

    findAll(predicate, out = []) {
      for (const child of this.children) {
        if (child.nodeType === 1) {
          if (predicate(child)) out.push(child);
          child.findAll(predicate, out);
        }
      }
      return out;
    }

    serialize() {
      const tag = this.tagName.toLowerCase();
      const attrs = [];
      if (this.id) attrs.push(`id="${escapeAttrForSerialization(this.id)}"`);
      if (this.className) attrs.push(`class="${escapeAttrForSerialization(this.className)}"`);
      if (tag === 'option') attrs.push(`value="${escapeAttrForSerialization(this.value)}"`);
      for (const [k, v] of Object.entries(this._dataset)) {
        const attrName = `data-${k.replace(/[A-Z]/g, (m) => `-${m.toLowerCase()}`)}`;
        attrs.push(`${attrName}="${escapeAttrForSerialization(v)}"`);
      }
      for (const [k, v] of Object.entries(this.attrs)) {
        attrs.push(`${k}="${escapeAttrForSerialization(v)}"`);
      }
      const open = attrs.length ? `<${tag} ${attrs.join(' ')}>` : `<${tag}>`;
      if (tag === 'br') return open;
      return `${open}${this.innerHTML}</${tag}>`;
    }
  }

  const elementsById = new Map();
  const register = (id, tag = 'div', initProps = {}) => {
    const node = new ElementNode(tag, id);
    Object.assign(node, initProps);
    elementsById.set(id, node);
    return node;
  };

  register('toast');
  register('activeBuyerName', 'div');
  register('roleBuyerBtn', 'button');
  register('roleCreatorBtn', 'button');
  register('buyerTabs', 'nav');
  register('creatorTabs', 'nav');
  register('devInspectorToggle', 'button');
  register('closeDevInspectorBtn', 'button');
  register('devInspectorDrawer', 'aside');
  register('devSessionDid', 'code');
  register('devSessionRole', 'code');
  register('devHubDid', 'code');
  register('devPaymentTokenSelect', 'select', { value: 'pm_tok_visa_4242' });
  register('devTestCheckoutBtn', 'button');
  register('devCheckoutResult');
  register('devNodeResult');
  register('devPayoutResult');
  register('crlHubDid', 'code');
  const filterStorefront = register('filterStorefront', 'select', { value: '' });
  const allStorefrontsOpt = new ElementNode('option');
  allStorefrontsOpt.value = '';
  allStorefrontsOpt.textContent = 'All Creators';
  filterStorefront.appendChild(allStorefrontsOpt);
  register('pubCreatorDid', 'select', { value: '' });
  register('ledgerCreatorSelect', 'select', { value: '' });
  register('searchQuery', 'input', { value: '' });
  register('filterCategory', 'select', { value: 'All' });
  register('filterMaturity', 'select', { value: 'All' });
  register('filterSort', 'select', { value: 'relevance' });
  register('filterMinPrice', 'input', { value: '' });
  register('filterMaxPrice', 'input', { value: '' });
  register('filterFreeOnly', 'input', { checked: false });
  register('filterCopy', 'input', { checked: false });
  register('filterModify', 'input', { checked: false });
  register('filterTransfer', 'input', { checked: false });
  register('filterDemo', 'input', { checked: false });
  register('catalogGrid');
  register('cartCountBadge', 'span');
  register('cartItemsList');
  register('checkoutTotals');
  register('paymentMethodField', 'label');
  register('paymentMethodSelect', 'select', { value: 'visa_4242' });
  register('checkoutBtn', 'button');
  register('checkoutResult');
  register('creatorNodeToggles');
  register('inventoryList');
  register('redeliveryOutput');
  register('publishForm', 'form');
  register('pubTitle', 'input', { value: '' });
  register('pubDesc', 'textarea', { value: '' });
  register('pubCategory', 'select', { value: 'Wearables' });
  register('pubMaturity', 'select', { value: 'General' });
  register('pubPrice', 'input', { value: '19.99' });
  register('pubCopy', 'input', { checked: true });
  register('pubModify', 'input', { checked: false });
  register('pubTransfer', 'input', { checked: false });
  register('pubDemo', 'input', { checked: true });
  register('liveFeeSplit');
  register('feeScheduleBox');
  register('creatorBalances');
  register('creatorLedgerList');
  register('runPayoutBtn', 'button');
  register('crlVersionBadge', 'span');
  register('crlRawJson', 'pre');
  register('crlEntriesList');
  register('verifyLicenseSelect', 'select', { value: '' });
  register('runVerifyBtn', 'button');
  register('verifierResults');
  register('demoModal', 'dialog');
  register('demoModalTitle', 'h2');
  register('demoModalMeta', 'p');
  register('demoWatermarkOverlay');
  register('demoItemDetails');
  register('demoCanvas', 'canvas');
  register('toggleDemoAnimBtn', 'button');
  register('closeDemoBtn', 'button');
  register('demoBuyNowBtn', 'button');
  register('giftModal');
  register('giftModalItemSummary', 'p');
  register('closeGiftBtn', 'button');
  register('cancelGiftBtn', 'button');
  register('giftForm', 'form');
  register('giftRecipientSelect', 'select', { value: '' });

  const document = {
    getElementById: (id) => elementsById.get(id) || null,
    querySelectorAll: () => [],
    createElement: (tag) => new ElementNode(tag),
    createTextNode: (text) => new TextNode(text),
    addEventListener: () => {},
  };

  return { document, elementsById };
}

test('escapeHtml escapes all HTML-special characters', () => {
  assert.equal(
    escapeHtml(`<b data-xss="1">'&'</b>`),
    '&lt;b data-xss=&quot;1&quot;&gt;&#39;&amp;&#39;&lt;/b&gt;',
  );
  assert.equal(escapeHtml(null), '');
  assert.equal(escapeHtml(undefined), '');
});

test('app.js contains zero innerHTML or insertAdjacentHTML sinks', () => {
  const source = fs.readFileSync(APP_JS_PATH, 'utf8');
  assert.equal(/\binnerHTML\b/.test(source), false, 'app.js must not use innerHTML');
  assert.equal(/\binsertAdjacentHTML\b/.test(source), false, 'app.js must not use insertAdjacentHTML');
});

test('GET / and static UI assets return a strict Content-Security-Policy header', async () => {
  const { server } = createHubServer();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    for (const staticPath of ['/', '/app.js', '/announcer.js', '/styles.css', '/crypto/blake3.mjs']) {
      const res = await fetch(`${base}${staticPath}`);
      assert.equal(res.status, 200);
      const csp = res.headers.get('content-security-policy');
      assert.ok(csp, `Expected Content-Security-Policy header on ${staticPath}`);
      assert.match(csp, /default-src 'self'/);
      assert.match(csp, /script-src 'self'/);
      assert.match(csp, /object-src 'none'/);
      assert.match(csp, /base-uri 'self'/);
      assert.equal(csp.includes('unsafe-inline'), false, 'CSP must not allow unsafe-inline');
      assert.equal(csp.includes('unsafe-eval'), false, 'CSP must not allow unsafe-eval');
      assert.equal(res.headers.get('x-content-type-options'), 'nosniff');
    }
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

test('Inert HTML canaries submitted via POST /api/listings render safely across catalog, cart, checkout, orders, payouts, and verifier views', async () => {
  const { server } = createHubServer();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  const TITLE_CANARY = 'Canary <b data-xss-canary="1">bold</b>';
  const DESC_CANARY = 'Desc <i data-xss-canary="desc">italic</i>';
  const SCRIPT_CANARY = 'wasm_<img src=x onerror=alert(1)>';

  try {
    const appJsRes = await fetch(`${base}/app.js`);
    assert.equal(appJsRes.status, 200);
    const appJsSource = (await appJsRes.text())
      .replace(/^import\s+.*?;\s*$/gm, '')
      .replace(/^export\s+/gm, '');

    const { document, elementsById } = createMockDom();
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

    // Execute app.js without top-level auto-init, then drive each view explicitly
    const runnableSource = appJsSource.replace(
      /if \(typeof document !== 'undefined'\)\s*\{\s*init\(\);\s*\}/,
      'globalThis.__app = { state, api, encryptAssetInBrowser, signObjectInBrowser, init, loadCatalog, addToCart, renderCart, handleBuyerCheckout, loadOrders, handleRedelivery, loadCreatorPayouts, loadVerifierView, handleWorldVerify };',
    );
    vm.runInContext(runnableSource, context);
    const app = context.__app;

    // Authenticate browser session via Ed25519 DID challenge-response
    await app.init();

    // Publish inert HTML canary listing signed by the authenticated browser DID
    const rawMeshBytes = new TextEncoder().encode(`synthetic-mesh:${TITLE_CANARY}`);
    const encrypted = await app.encryptAssetInBrowser(rawMeshBytes);
    const provenanceManifest = await app.signObjectInBrowser(
      {
        schema: 'linkpoint.worlds/provenance/v1',
        creatorDid: app.state.identity.did,
        assetHash: encrypted.blake3Hash,
        assetFormat: 'glb',
        encrypted: true,
        encryptedSizeBytes: encrypted.sizeBytes,
        title: TITLE_CANARY,
        permissions: { copy: true, modify: false, transfer: false },
        demoEnabled: true,
        wasmScriptId: SCRIPT_CANARY,
        createdAt: new Date().toISOString(),
      },
      app.state.identity,
    );
    const { listing } = await app.api('/api/listings', {
      method: 'POST',
      body: JSON.stringify({
        title: TITLE_CANARY,
        description: DESC_CANARY,
        category: 'Wearables',
        maturityRating: 'General',
        priceCents: 1299,
        permissions: { copy: true, modify: false, transfer: false },
        demoEnabled: true,
        wasmScriptId: SCRIPT_CANARY,
        assetFormat: 'glb',
        encryptedBlobBase64: encrypted.encryptedBlobBase64,
        contentKeyBase64Url: encrypted.keyBase64Url,
        provenanceManifest,
      }),
    });
    assert.ok(listing.listingId);

    // 1. Catalog view
    await app.loadCatalog();
    const catalogGrid = elementsById.get('catalogGrid');
    assert.equal(catalogGrid.innerHTML.includes('<b data-xss-canary="1">bold</b>'), false);
    assert.equal(catalogGrid.innerHTML.includes('<i data-xss-canary="desc">italic</i>'), false);
    assert.ok(catalogGrid.textContent.includes(TITLE_CANARY));
    assert.ok(catalogGrid.textContent.includes(DESC_CANARY));

    // 2. Cart view
    await app.addToCart(listing.listingId, null);
    const cartList = elementsById.get('cartItemsList');
    assert.equal(cartList.innerHTML.includes('<b data-xss-canary="1">bold</b>'), false);
    assert.ok(cartList.textContent.includes(TITLE_CANARY));

    // 3. Checkout & Orders/Inventory view (including receipt JSON <pre>)
    await app.handleBuyerCheckout();
    const checkoutResult = elementsById.get('checkoutResult');
    assert.equal(checkoutResult.innerHTML.includes('<b data-xss-canary="1">bold</b>'), false);
    assert.equal(checkoutResult.innerHTML.includes('<img src=x'), false);

    const inventoryList = elementsById.get('inventoryList');
    assert.equal(inventoryList.innerHTML.includes('<b data-xss-canary="1">bold</b>'), false);
    assert.equal(inventoryList.innerHTML.includes('<img src=x'), false);
    assert.ok(inventoryList.textContent.includes(TITLE_CANARY));

    // 4. Redelivery view
    const redeliverBtn = inventoryList.findAll((n) => Boolean(n.dataset.redeliver))[0];
    assert.ok(redeliverBtn, 'Expected redeliver button');
    await app.handleRedelivery(redeliverBtn.dataset.redeliver);
    const redeliveryOut = elementsById.get('redeliveryOutput');
    assert.equal(redeliveryOut.innerHTML.includes('<b data-xss-canary="1">bold</b>'), false);
    assert.ok(redeliveryOut.textContent.includes(TITLE_CANARY));

    // 5. Creator payouts ledger view (authenticated creator DID)
    await app.loadCreatorPayouts();
    const ledgerList = elementsById.get('creatorLedgerList');
    assert.equal(ledgerList.innerHTML.includes('<b data-xss-canary="1">bold</b>'), false);
    assert.ok(ledgerList.textContent.includes(TITLE_CANARY));

    // 6. Federated world & WASM verifier view
    await app.loadVerifierView();
    const verifySelect = elementsById.get('verifyLicenseSelect');
    assert.equal(verifySelect.innerHTML.includes('<b data-xss-canary="1">bold</b>'), false);
    assert.ok(verifySelect.textContent.includes(TITLE_CANARY));

    await app.handleWorldVerify();
    const verifierResults = elementsById.get('verifierResults');
    assert.equal(verifierResults.innerHTML.includes('<img src=x'), false);
    assert.ok(verifierResults.textContent.includes(SCRIPT_CANARY));
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

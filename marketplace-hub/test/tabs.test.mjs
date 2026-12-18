import test from 'node:test';
import assert from 'node:assert/strict';
import { createTabsController } from '../src/public/components/tabs.js';
import { createHubServer } from '../src/server.mjs';

class FakeClassList {
  constructor(initial = []) {
    this._set = new Set(initial);
  }
  contains(cls) {
    return this._set.has(cls);
  }
  toggle(cls, force) {
    if (force === undefined) {
      if (this._set.has(cls)) {
        this._set.delete(cls);
        return false;
      }
      this._set.add(cls);
      return true;
    }
    if (force) this._set.add(cls);
    else this._set.delete(cls);
    return Boolean(force);
  }
}

class FakeElement {
  constructor({ id = '', attrs = {}, classes = [], dataset = {} } = {}) {
    this.id = id;
    this.attrs = new Map(Object.entries(attrs));
    this.classList = new FakeClassList(classes);
    this.dataset = { ...dataset };
    this.hidden = this.attrs.has('hidden');
    this.parentNode = null;
    this.focusedCount = 0;
    this._listeners = new Map();
  }
  getAttribute(name) {
    return this.attrs.has(name) ? String(this.attrs.get(name)) : null;
  }
  setAttribute(name, value) {
    this.attrs.set(name, String(value));
    if (name === 'hidden') this.hidden = true;
  }
  removeAttribute(name) {
    this.attrs.delete(name);
    if (name === 'hidden') this.hidden = false;
  }
  hasAttribute(name) {
    return this.attrs.has(name);
  }
  focus() {
    this.focusedCount += 1;
  }
  addEventListener(type, fn) {
    if (!this._listeners.has(type)) this._listeners.set(type, new Set());
    this._listeners.get(type).add(fn);
  }
  removeEventListener(type, fn) {
    this._listeners.get(type)?.delete(fn);
  }
  dispatch(type, event) {
    for (const fn of this._listeners.get(type) || []) {
      fn(event);
    }
  }
}

function createFakeTabsFixture() {
  const ids = ['catalog', 'cart', 'orders', 'creator', 'verifier'];
  const tabs = [];
  const panels = new Map();

  const tablist = new FakeElement({ attrs: { role: 'tablist' } });
  const root = {
    getElementById(id) {
      return panels.get(id) || null;
    },
  };
  tablist.ownerDocument = root;
  tablist.querySelectorAll = (selector) => (selector === '[role="tab"]' ? tabs : []);

  ids.forEach((key, idx) => {
    const isFirst = idx === 0;
    const tab = new FakeElement({
      id: `tab-btn-${key}`,
      attrs: {
        role: 'tab',
        'data-tab': key,
        'aria-selected': isFirst ? 'true' : 'false',
        'aria-controls': `tab-${key}`,
        tabindex: isFirst ? '0' : '-1',
      },
      classes: isFirst ? ['tab', 'active'] : ['tab'],
      dataset: { tab: key },
    });
    tab.parentNode = tablist;
    tabs.push(tab);

    const panel = new FakeElement({
      id: `tab-${key}`,
      attrs: {
        role: 'tabpanel',
        'aria-labelledby': `tab-btn-${key}`,
        tabindex: '0',
        ...(isFirst ? {} : { hidden: '' }),
      },
      classes: isFirst ? ['panel', 'active'] : ['panel'],
    });
    panels.set(panel.id, panel);
  });

  return { tablist, tabs, panels, root };
}

function keyEvent(key, target, modifiers = {}) {
  let prevented = false;
  return {
    key,
    target,
    altKey: Boolean(modifiers.altKey),
    ctrlKey: Boolean(modifiers.ctrlKey),
    metaKey: Boolean(modifiers.metaKey),
    preventDefault() {
      prevented = true;
    },
    get defaultPrevented() {
      return prevented;
    },
  };
}

test('createTabsController synchronizes ARIA state on init and activate()', () => {
  const { tablist, tabs, panels } = createFakeTabsFixture();
  const activated = [];
  const controller = createTabsController(tablist, {
    onActivate: (tabId, ctx) => activated.push({ tabId, prev: ctx.previousTabId }),
  });

  assert.equal(controller.getActiveTabId(), 'catalog');
  assert.equal(activated.length, 0);

  const ok = controller.activate('cart', { focus: true });
  assert.equal(ok, true);
  assert.equal(controller.getActiveTabId(), 'cart');
  assert.deepEqual(activated, [{ tabId: 'cart', prev: 'catalog' }]);

  assert.equal(tabs[0].getAttribute('aria-selected'), 'false');
  assert.equal(tabs[0].getAttribute('tabindex'), '-1');
  assert.equal(tabs[0].classList.contains('active'), false);
  assert.equal(panels.get('tab-catalog').hidden, true);
  assert.equal(panels.get('tab-catalog').hasAttribute('hidden'), true);

  assert.equal(tabs[1].getAttribute('aria-selected'), 'true');
  assert.equal(tabs[1].getAttribute('tabindex'), '0');
  assert.equal(tabs[1].classList.contains('active'), true);
  assert.equal(tabs[1].focusedCount, 1);
  assert.equal(panels.get('tab-cart').hidden, false);
  assert.equal(panels.get('tab-cart').hasAttribute('hidden'), false);

  assert.equal(controller.activate('nonexistent'), false);
  controller.destroy();
});

test('createTabsController supports ArrowRight, ArrowLeft, Home, and End with wrap-around', () => {
  const { tablist, tabs, panels } = createFakeTabsFixture();
  const controller = createTabsController(tablist);

  // ArrowLeft from first tab wraps to last tab (verifier)
  const leftWrap = keyEvent('ArrowLeft', tabs[0]);
  tablist.dispatch('keydown', leftWrap);
  assert.equal(leftWrap.defaultPrevented, true);
  assert.equal(controller.getActiveTabId(), 'verifier');
  assert.equal(tabs[4].getAttribute('aria-selected'), 'true');
  assert.equal(tabs[4].getAttribute('tabindex'), '0');
  assert.equal(tabs[4].focusedCount, 1);
  assert.equal(panels.get('tab-verifier').hidden, false);

  // ArrowRight from last tab wraps to first tab (catalog)
  const rightWrap = keyEvent('ArrowRight', tabs[4]);
  tablist.dispatch('keydown', rightWrap);
  assert.equal(rightWrap.defaultPrevented, true);
  assert.equal(controller.getActiveTabId(), 'catalog');
  assert.equal(tabs[0].focusedCount, 1);

  // End jumps to last tab
  const endEvt = keyEvent('End', tabs[0]);
  tablist.dispatch('keydown', endEvt);
  assert.equal(endEvt.defaultPrevented, true);
  assert.equal(controller.getActiveTabId(), 'verifier');

  // Home jumps to first tab
  const homeEvt = keyEvent('Home', tabs[4]);
  tablist.dispatch('keydown', homeEvt);
  assert.equal(homeEvt.defaultPrevented, true);
  assert.equal(controller.getActiveTabId(), 'catalog');

  // Modifier keys are ignored
  const modEvt = keyEvent('ArrowRight', tabs[0], { ctrlKey: true });
  tablist.dispatch('keydown', modEvt);
  assert.equal(modEvt.defaultPrevented, false);
  assert.equal(controller.getActiveTabId(), 'catalog');

  // Click on a nested child inside a tab activates that tab
  const badge = new FakeElement({ id: 'cartCountBadge' });
  badge.parentNode = tabs[1];
  tablist.dispatch('click', { target: badge });
  assert.equal(controller.getActiveTabId(), 'cart');

  // destroy() detaches listeners
  controller.destroy();
  const afterDestroy = keyEvent('ArrowRight', tabs[1]);
  tablist.dispatch('keydown', afterDestroy);
  assert.equal(afterDestroy.defaultPrevented, false);
  assert.equal(controller.getActiveTabId(), 'cart');
});

test('Hub server serves /components/tabs.js and accessible tablist markup in index.html', async () => {
  const { server } = createHubServer();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    const jsRes = await fetch(`${base}/components/tabs.js`);
    assert.equal(jsRes.status, 200);
    assert.match(jsRes.headers.get('content-type') || '', /javascript/);
    const jsBody = await jsRes.text();
    assert.match(jsBody, /export function createTabsController/);

    const htmlRes = await fetch(`${base}/`);
    assert.equal(htmlRes.status, 200);
    const html = await htmlRes.text();
    assert.match(html, /role="tablist"[^>]*aria-label="/);
    assert.equal((html.match(/role="tab"/g) || []).length, 5);
    assert.equal((html.match(/role="tabpanel"/g) || []).length, 5);
    assert.match(html, /<section id="tab-catalog"[^>]*role="tabpanel"[^>]*aria-labelledby="tab-btn-catalog"[^>]*tabindex="0">/);
    assert.match(html, /<h2 class="panel-heading">Marketplace Catalog<\/h2>/);
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

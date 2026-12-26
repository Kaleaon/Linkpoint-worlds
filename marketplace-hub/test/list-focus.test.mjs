import test from 'node:test';
import assert from 'node:assert/strict';
import {
  DEFAULT_CONTROL_ATTRIBUTES,
  captureListFocus,
  restoreListFocus,
  renderListPreservingFocus,
} from '../src/public/components/list-focus.js';
import { createHubServer } from '../src/server.mjs';

class FakeElement {
  constructor(tagName, { id = '', attrs = {}, dataset = {}, doc = null } = {}) {
    this.tagName = tagName.toUpperCase();
    this.id = id;
    this.attrs = new Map(Object.entries(attrs));
    this.dataset = { ...dataset };
    this.children = [];
    this.parentNode = null;
    this.ownerDocument = doc;
    this.disabled = false;
    this.hidden = false;
    this.focusedCount = 0;
  }

  appendChild(child) {
    child.parentNode = this;
    child.ownerDocument = this.ownerDocument;
    this.children.push(child);
    return child;
  }

  clear() {
    for (const child of this.children) {
      child.parentNode = null;
    }
    this.children = [];
  }

  contains(node) {
    let cur = node;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode || null;
    }
    return false;
  }

  getAttribute(name) {
    return this.attrs.has(name) ? String(this.attrs.get(name)) : null;
  }

  setAttribute(name, value) {
    this.attrs.set(name, String(value));
  }

  hasAttribute(name) {
    return this.attrs.has(name);
  }

  matchesSingleSelector(sel) {
    const attrEq = sel.match(/^\[([a-zA-Z0-9_-]+)="([^"]*)"\]$/);
    if (attrEq) {
      return this.getAttribute(attrEq[1]) === attrEq[2];
    }
    const attrOnly = sel.match(/^\[([a-zA-Z0-9_-]+)\]$/);
    if (attrOnly) {
      return this.hasAttribute(attrOnly[1]);
    }
    return false;
  }

  matches(selector) {
    return selector
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean)
      .some((part) => this.matchesSingleSelector(part));
  }

  querySelectorAll(selector) {
    const out = [];
    const walk = (node) => {
      for (const child of node.children) {
        if (child.matches(selector)) out.push(child);
        walk(child);
      }
    };
    walk(this);
    return out;
  }

  querySelector(selector) {
    return this.querySelectorAll(selector)[0] || null;
  }

  focus() {
    this.focusedCount += 1;
    if (this.ownerDocument) {
      this.ownerDocument.activeElement = this;
    }
  }
}

function createFakeDoc() {
  const doc = { activeElement: null };
  doc.body = new FakeElement('body', { doc });
  doc.activeElement = doc.body;
  return doc;
}

function makeButton(doc, attrs) {
  return new FakeElement('button', { attrs, doc });
}

test('renderListPreservingFocus restores exact control key match after re-render', () => {
  const doc = createFakeDoc();
  const list = new FakeElement('div', { id: 'creatorListingsList', doc });

  const renderListings = (items) => {
    list.clear();
    for (const item of items) {
      const card = new FakeElement('div', { doc });
      card.appendChild(makeButton(doc, { 'data-toggle-status': item.id }));
      list.appendChild(card);
    }
  };

  renderListings([{ id: 'list-1' }, { id: 'list-2' }, { id: 'list-3' }]);
  const beforeBtn = list.querySelectorAll('[data-toggle-status]')[1];
  beforeBtn.focus();
  assert.equal(doc.activeElement, beforeBtn);

  // Re-render with items reordered; exact key match should follow list-2
  const focused = renderListPreservingFocus(list, () => {
    renderListings([{ id: 'list-3' }, { id: 'list-1' }, { id: 'list-2' }]);
  });

  const afterBtns = list.querySelectorAll('[data-toggle-status]');
  assert.equal(focused, afterBtns[2]);
  assert.equal(doc.activeElement, afterBtns[2]);
  assert.equal(doc.activeElement.getAttribute('data-toggle-status'), 'list-2');
});

test('renderListPreservingFocus falls back to same-item control when active control is removed', () => {
  const doc = createFakeDoc();
  const list = new FakeElement('div', { id: 'inventoryList', doc });

  const renderInventory = (licenses) => {
    list.clear();
    for (const lic of licenses) {
      const card = new FakeElement('div', { doc });
      card.appendChild(makeButton(doc, { 'data-redeliver': lic.id }));
      if (!lic.revoked) {
        card.appendChild(makeButton(doc, { 'data-refund': lic.id }));
      }
      list.appendChild(card);
    }
  };

  renderInventory([
    { id: 'lic-1', revoked: false },
    { id: 'lic-2', revoked: false },
  ]);

  const refundLic2 = list.querySelector('[data-refund="lic-2"]');
  refundLic2.focus();
  assert.equal(doc.activeElement, refundLic2);

  // Refunding lic-2 removes [data-refund="lic-2"] while keeping [data-redeliver="lic-2"]
  const focused = renderListPreservingFocus(list, () => {
    renderInventory([
      { id: 'lic-1', revoked: false },
      { id: 'lic-2', revoked: true },
    ]);
  });

  const redeliverLic2 = list.querySelector('[data-redeliver="lic-2"]');
  assert.equal(focused, redeliverLic2);
  assert.equal(doc.activeElement, redeliverLic2);
  assert.equal(doc.activeElement.getAttribute('data-redeliver'), 'lic-2');
});

test('renderListPreservingFocus falls back to same or previous index when item is removed', () => {
  const doc = createFakeDoc();
  const list = new FakeElement('div', { id: 'cartItemsList', doc });

  const renderCartItems = (ids) => {
    list.clear();
    for (const id of ids) {
      const card = new FakeElement('div', { doc });
      card.appendChild(makeButton(doc, { 'data-remove-cart': id }));
      list.appendChild(card);
    }
  };

  // Removing first of 3 items -> focuses new index 0 (cart-2)
  renderCartItems(['cart-1', 'cart-2', 'cart-3']);
  list.querySelector('[data-remove-cart="cart-1"]').focus();
  renderListPreservingFocus(list, () => renderCartItems(['cart-2', 'cart-3']));
  assert.equal(doc.activeElement.getAttribute('data-remove-cart'), 'cart-2');

  // Removing last of 2 items -> focuses previous index 0 (cart-2)
  list.querySelector('[data-remove-cart="cart-3"]').focus();
  renderListPreservingFocus(list, () => renderCartItems(['cart-2']));
  assert.equal(doc.activeElement.getAttribute('data-remove-cart'), 'cart-2');
});

test('renderListPreservingFocus moves focus to tabindex="-1" empty-state fallback when list becomes empty', () => {
  const doc = createFakeDoc();
  const list = new FakeElement('div', { id: 'cartItemsList', doc });

  const card = new FakeElement('div', { doc });
  const removeBtn = makeButton(doc, { 'data-remove-cart': 'cart-only' });
  card.appendChild(removeBtn);
  list.appendChild(card);
  removeBtn.focus();

  let emptyEl = null;
  const focused = renderListPreservingFocus(list, () => {
    list.clear();
    emptyEl = new FakeElement('p', {
      attrs: { tabindex: '-1', 'data-empty-state': 'cart' },
      doc,
    });
    list.appendChild(emptyEl);
  });

  assert.equal(focused, emptyEl);
  assert.equal(doc.activeElement, emptyEl);
  assert.equal(emptyEl.getAttribute('tabindex'), '-1');

  // If no explicit empty-state node exists, falls back to container with tabindex="-1" (never positive)
  const nodeList = new FakeElement('div', { id: 'creatorNodeToggles', doc });
  const nodeBtn = makeButton(doc, { 'data-toggle-node': 'did:key:z1' });
  nodeList.appendChild(nodeBtn);
  nodeBtn.focus();

  const containerFallback = renderListPreservingFocus(nodeList, () => {
    nodeList.clear();
  });

  assert.equal(containerFallback, nodeList);
  assert.equal(doc.activeElement, nodeList);
  assert.equal(nodeList.getAttribute('tabindex'), '-1');
});

test('renderListPreservingFocus never steals focus when activeElement is outside container', () => {
  const doc = createFakeDoc();
  const list = new FakeElement('div', { id: 'inventoryList', doc });
  const outsideInput = new FakeElement('input', { id: 'searchQuery', doc });

  const btn = makeButton(doc, { 'data-redeliver': 'lic-1' });
  list.appendChild(btn);

  outsideInput.focus();
  assert.equal(doc.activeElement, outsideInput);

  let rendered = false;
  const focused = renderListPreservingFocus(list, () => {
    rendered = true;
    list.clear();
    list.appendChild(makeButton(doc, { 'data-redeliver': 'lic-1' }));
  });

  assert.equal(rendered, true);
  assert.equal(focused, null);
  assert.equal(doc.activeElement, outsideInput);
  assert.equal(list.querySelector('[data-redeliver="lic-1"]').focusedCount, 0);

  // Also verify captureListFocus / restoreListFocus return null when outside
  assert.equal(captureListFocus(list), null);
  assert.equal(restoreListFocus(list, null), null);
});

test('DEFAULT_CONTROL_ATTRIBUTES includes all five Marketplace Hub list action controls', () => {
  assert.deepEqual([...DEFAULT_CONTROL_ATTRIBUTES], [
    'data-remove-cart',
    'data-redeliver',
    'data-refund',
    'data-toggle-status',
    'data-toggle-node',
  ]);
});

test('Hub server serves /components/list-focus.js with JavaScript MIME type and CSP headers', async () => {
  const { server } = createHubServer();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    const res = await fetch(`${base}/components/list-focus.js`);
    assert.equal(res.status, 200);
    assert.match(res.headers.get('content-type') || '', /javascript/);
    assert.match(res.headers.get('content-security-policy') || '', /script-src 'self'/);
    const body = await res.text();
    assert.match(body, /export function renderListPreservingFocus/);
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

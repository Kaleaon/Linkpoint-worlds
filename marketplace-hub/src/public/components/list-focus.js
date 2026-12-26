/**
 * Zero-dependency focus-preserving list render helper ES module.
 *
 * Preserves keyboard focus across destructive `clearChildren` list re-renders
 * in Marketplace Hub (WCAG 2.2 SC 2.4.3 Focus Order, Technique G59):
 * - Captures `document.activeElement` only when it is inside `container`,
 *   ensuring background refreshes and tab switches never steal focus.
 * - Resolves the post-render focus target in priority order:
 *   1. Exact control key match (`data-remove-cart`, `data-redeliver`,
 *      `data-refund`, `data-toggle-status`, `data-toggle-node`, or custom).
 *   2. Same-item fallback control (e.g. `[data-refund]` -> `[data-redeliver]`
 *      for the same `licenseId`).
 *   3. Control at the same or previous positional index inside `container`.
 *   4. Container empty-state fallback target with `tabindex="-1"` (never
 *      positive `tabindex`, avoiding WCAG Common Failure F44).
 */

export const DEFAULT_CONTROL_ATTRIBUTES = Object.freeze([
  'data-remove-cart',
  'data-redeliver',
  'data-refund',
  'data-toggle-status',
  'data-toggle-node',
]);

const NATIVELY_FOCUSABLE_TAGS = new Set(['BUTTON', 'A', 'INPUT', 'SELECT', 'TEXTAREA', 'SUMMARY']);

function dataAttrToDatasetKey(attr) {
  return attr
    .replace(/^data-/, '')
    .replace(/-([a-z])/g, (_, ch) => ch.toUpperCase());
}

function readControlAttribute(element, attr) {
  if (!element) return null;
  if (typeof element.getAttribute === 'function') {
    const val = element.getAttribute(attr);
    if (val !== null && val !== '') return val;
  }
  if (element.dataset) {
    const key = dataAttrToDatasetKey(attr);
    const val = element.dataset[key];
    if (val !== undefined && val !== null && val !== '') return String(val);
  }
  return null;
}

function defaultGetControlKey(element, controlAttributes) {
  for (const attr of controlAttributes) {
    const val = readControlAttribute(element, attr);
    if (val !== null) {
      return `${attr}:${val}`;
    }
  }
  return null;
}

function defaultGetItemKey(element, container, controlAttributes) {
  let node = element;
  while (node && node !== container) {
    const explicit =
      readControlAttribute(node, 'data-focus-item') || readControlAttribute(node, 'data-item-key');
    if (explicit !== null) return explicit;
    node = node.parentNode || null;
  }
  for (const attr of controlAttributes) {
    const val = readControlAttribute(element, attr);
    if (val !== null) return val;
  }
  return null;
}

function isControlFocusable(element) {
  if (!element) return false;
  if (element.disabled === true || element.hidden === true) return false;
  if (typeof element.hasAttribute === 'function') {
    if (element.hasAttribute('disabled') || element.hasAttribute('hidden')) return false;
  }
  return true;
}

function queryControls(container, selector) {
  if (!container || typeof container.querySelectorAll !== 'function' || !selector) {
    return [];
  }
  return Array.from(container.querySelectorAll(selector)).filter(isControlFocusable);
}

function resolveActiveControl(activeElement, container, controls, selector) {
  if (!activeElement) return null;
  if (controls.includes(activeElement)) return activeElement;
  if (typeof activeElement.closest === 'function' && selector) {
    const match = activeElement.closest(selector);
    if (match && controls.includes(match)) return match;
  }
  let node = activeElement.parentNode || null;
  while (node && node !== container) {
    if (controls.includes(node)) return node;
    node = node.parentNode || null;
  }
  return null;
}

function resolveFallbackTarget(container, options, doc) {
  let target = null;
  if (typeof options.fallbackTarget === 'function') {
    target = options.fallbackTarget(container);
  } else if (options.fallbackTarget) {
    target = options.fallbackTarget;
  } else if (typeof options.fallbackSelector === 'string') {
    if (typeof container.querySelector === 'function') {
      target = container.querySelector(options.fallbackSelector);
    }
    if (!target && doc && typeof doc.querySelector === 'function') {
      target = doc.querySelector(options.fallbackSelector);
    }
  } else if (typeof container.querySelector === 'function') {
    target =
      container.querySelector('[data-empty-state]') ||
      container.querySelector('[tabindex="-1"]');
  }

  if (!target) {
    target = container;
  }

  // Ensure non-interactive fallback targets can receive programmatic focus
  // without entering the normal Tab sequence (never assign positive tabindex).
  const tagName = String(target.tagName || '').toUpperCase();
  const hasTabindex =
    typeof target.hasAttribute === 'function'
      ? target.hasAttribute('tabindex')
      : typeof target.getAttribute === 'function' && target.getAttribute('tabindex') !== null;

  if (!hasTabindex && !NATIVELY_FOCUSABLE_TAGS.has(tagName) && typeof target.setAttribute === 'function') {
    target.setAttribute('tabindex', '-1');
  }

  return target;
}

/**
 * Captures the focused control state inside `container` prior to re-rendering.
 * Returns `null` if `document.activeElement` is outside `container`.
 *
 * @param {HTMLElement} container
 * @param {object} [options]
 */
export function captureListFocus(container, options = {}) {
  if (!container) return null;

  const doc =
    options.document ||
    container.ownerDocument ||
    (typeof document !== 'undefined' ? document : null);
  const activeElement = doc?.activeElement || null;

  if (!activeElement || typeof container.contains !== 'function' || !container.contains(activeElement)) {
    return null;
  }

  const controlAttributes = options.controlAttributes || DEFAULT_CONTROL_ATTRIBUTES;
  const selector =
    options.controlSelector || controlAttributes.map((attr) => `[${attr}]`).join(', ');
  const controls = queryControls(container, selector);
  const activeControl = resolveActiveControl(activeElement, container, controls, selector);

  const getControlKey =
    typeof options.getControlKey === 'function'
      ? options.getControlKey
      : (el) => defaultGetControlKey(el, controlAttributes);
  const getItemKey =
    typeof options.getItemKey === 'function'
      ? options.getItemKey
      : (el) => defaultGetItemKey(el, container, controlAttributes);

  const keySource = activeControl || activeElement;
  return {
    controlKey: getControlKey(keySource),
    itemKey: getItemKey(keySource),
    index: activeControl ? controls.indexOf(activeControl) : -1,
  };
}

/**
 * Restores focus inside `container` using a snapshot returned by `captureListFocus`.
 *
 * @param {HTMLElement} container
 * @param {{ controlKey: string | null, itemKey: string | null, index: number } | null} snapshot
 * @param {object} [options]
 * @returns {HTMLElement | null} The focused element, or `null` when no focus change occurred.
 */
export function restoreListFocus(container, snapshot, options = {}) {
  if (!container || !snapshot) return null;

  const doc =
    options.document ||
    container.ownerDocument ||
    (typeof document !== 'undefined' ? document : null);
  const controlAttributes = options.controlAttributes || DEFAULT_CONTROL_ATTRIBUTES;
  const selector =
    options.controlSelector || controlAttributes.map((attr) => `[${attr}]`).join(', ');
  const afterControls = queryControls(container, selector);

  const getControlKey =
    typeof options.getControlKey === 'function'
      ? options.getControlKey
      : (el) => defaultGetControlKey(el, controlAttributes);
  const getItemKey =
    typeof options.getItemKey === 'function'
      ? options.getItemKey
      : (el) => defaultGetItemKey(el, container, controlAttributes);

  let target = null;

  // 1. Exact control key match
  if (snapshot.controlKey !== null && snapshot.controlKey !== undefined) {
    target = afterControls.find((ctrl) => getControlKey(ctrl) === snapshot.controlKey) || null;
  }

  // 2. Same-item fallback control
  if (!target && snapshot.itemKey !== null && snapshot.itemKey !== undefined) {
    if (typeof options.resolveSameItemFallback === 'function') {
      target = options.resolveSameItemFallback(container, snapshot, afterControls) || null;
    } else {
      target = afterControls.find((ctrl) => getItemKey(ctrl) === snapshot.itemKey) || null;
    }
  }

  // 3. Control at the same or previous positional index
  if (!target && afterControls.length > 0 && snapshot.index >= 0) {
    const nextIndex = Math.min(snapshot.index, afterControls.length - 1);
    target = afterControls[nextIndex] || null;
  }

  // 4. Container empty-state fallback target with tabindex="-1"
  if (!target) {
    target = resolveFallbackTarget(container, options, doc);
  }

  if (target && typeof target.focus === 'function') {
    target.focus();
    return target;
  }

  return null;
}

/**
 * Executes `renderFn` to rebuild `container` while preserving keyboard focus
 * when `document.activeElement` was inside `container` before rendering.
 *
 * @param {HTMLElement} container - The list container being rebuilt.
 * @param {() => void} renderFn - Synchronous callback that clears and repopulates `container`.
 * @param {object} [options]
 * @returns {HTMLElement | null} The focused element after rendering, or `null` if focus was untouched.
 */
export function renderListPreservingFocus(container, renderFn, options = {}) {
  if (typeof renderFn !== 'function') {
    throw new TypeError('renderListPreservingFocus requires a render function');
  }
  if (!container) {
    renderFn();
    return null;
  }

  const snapshot = captureListFocus(container, options);
  renderFn();
  if (!snapshot) {
    return null;
  }

  return restoreListFocus(container, snapshot, options);
}

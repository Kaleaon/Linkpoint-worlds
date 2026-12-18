/**
 * Zero-dependency reusable ARIA tabs controller ES module.
 *
 * Implements the WAI-ARIA Tabs pattern with automatic activation:
 * - Synchronizes `aria-selected`, roving `tabindex`, `.active` class, and
 *   linked tabpanel `hidden` state on every transition.
 * - Supports `ArrowRight`, `ArrowLeft`, `Home`, and `End` with wrap-around.
 * - Exposes `activate(tabId, { focus })`, `getActiveTabId()`, and `destroy()`.
 */

function getTabId(tab) {
  return tab.dataset?.tab || tab.getAttribute('data-tab') || tab.id || '';
}

function resolveTabFromTarget(target, tablist, tabs) {
  if (!target) return null;
  if (typeof target.closest === 'function') {
    const match = target.closest('[role="tab"]');
    return match && tabs.includes(match) ? match : null;
  }
  let node = target;
  while (node && node !== tablist) {
    if (tabs.includes(node)) return node;
    node = node.parentNode || null;
  }
  return null;
}

function resolvePanel(tab, root) {
  const panelId = tab.getAttribute('aria-controls');
  if (!panelId) return null;
  if (root && typeof root.getElementById === 'function') {
    return root.getElementById(panelId);
  }
  if (root && typeof root.querySelector === 'function') {
    return root.querySelector(`#${panelId}`);
  }
  return null;
}

/**
 * Initializes an ARIA tabs controller for a `[role="tablist"]` container.
 *
 * @param {HTMLElement} tablist - The `[role="tablist"]` container element.
 * @param {object} [options]
 * @param {(tabId: string, ctx: { tab: HTMLElement, panel: HTMLElement | null, previousTabId: string | null }) => void} [options.onActivate]
 * @param {Document | HTMLElement} [options.root] - Root used to resolve `aria-controls` panels.
 */
export function createTabsController(tablist, options = {}) {
  if (!tablist) {
    throw new TypeError('createTabsController requires a tablist element');
  }

  const { onActivate = null, root = tablist.ownerDocument || (typeof document !== 'undefined' ? document : null) } =
    options;

  const getTabs = () => Array.from(tablist.querySelectorAll('[role="tab"]'));

  let activeTabId = null;

  function applyState(targetTab, { focus = false, notify = true } = {}) {
    const tabs = getTabs();
    if (!targetTab || !tabs.includes(targetTab)) {
      return false;
    }

    const previousTabId = activeTabId;
    const nextTabId = getTabId(targetTab);
    let activePanel = null;

    for (const tab of tabs) {
      const isSelected = tab === targetTab;
      tab.setAttribute('aria-selected', isSelected ? 'true' : 'false');
      tab.setAttribute('tabindex', isSelected ? '0' : '-1');
      if (tab.classList) {
        tab.classList.toggle('active', isSelected);
      }

      const panel = resolvePanel(tab, root);
      if (panel) {
        if (panel.classList) {
          panel.classList.toggle('active', isSelected);
        }
        panel.hidden = !isSelected;
        if (isSelected) {
          panel.removeAttribute('hidden');
          activePanel = panel;
        } else {
          panel.setAttribute('hidden', '');
        }
      }
    }

    activeTabId = nextTabId;

    if (focus && typeof targetTab.focus === 'function') {
      targetTab.focus();
    }

    if (notify && typeof onActivate === 'function') {
      onActivate(nextTabId, { tab: targetTab, panel: activePanel, previousTabId });
    }

    return true;
  }

  function findTab(tabId) {
    const tabs = getTabs();
    return tabs.find((tab) => getTabId(tab) === tabId || tab.id === tabId) || null;
  }

  function activate(tabId, { focus = false } = {}) {
    const targetTab = findTab(tabId);
    return applyState(targetTab, { focus, notify: true });
  }

  function handleClick(event) {
    const tabs = getTabs();
    const tab = resolveTabFromTarget(event.target, tablist, tabs);
    if (!tab) return;
    applyState(tab, { focus: false, notify: true });
  }

  function handleKeydown(event) {
    if (event.altKey || event.ctrlKey || event.metaKey) return;

    const tabs = getTabs();
    if (!tabs.length) return;

    const currentTab = resolveTabFromTarget(event.target, tablist, tabs);
    if (!currentTab) return;

    const currentIndex = tabs.indexOf(currentTab);
    let nextIndex = -1;

    switch (event.key) {
      case 'ArrowRight':
        nextIndex = (currentIndex + 1) % tabs.length;
        break;
      case 'ArrowLeft':
        nextIndex = (currentIndex - 1 + tabs.length) % tabs.length;
        break;
      case 'Home':
        nextIndex = 0;
        break;
      case 'End':
        nextIndex = tabs.length - 1;
        break;
      default:
        return;
    }

    event.preventDefault();
    applyState(tabs[nextIndex], { focus: true, notify: true });
  }

  // Synchronize initial DOM state without stealing focus or double-firing loaders.
  const initialTabs = getTabs();
  if (initialTabs.length > 0) {
    const initialTab =
      initialTabs.find((t) => t.getAttribute('aria-selected') === 'true') ||
      initialTabs.find((t) => t.classList?.contains('active')) ||
      initialTabs[0];
    applyState(initialTab, { focus: false, notify: false });
  }

  tablist.addEventListener('click', handleClick);
  tablist.addEventListener('keydown', handleKeydown);

  return {
    activate,
    getActiveTabId: () => activeTabId,
    destroy() {
      tablist.removeEventListener('click', handleClick);
      tablist.removeEventListener('keydown', handleKeydown);
    },
  };
}

/**
 * Shared accessibility widget helpers for Linkpoint Worlds Invite Client.
 * Provides native <dialog> focus management and roving-tabindex keyboard
 * controllers for ARIA radiogroups and tablists.
 */
(function () {
  const FOCUSABLE_SELECTOR = [
    "a[href]",
    "button:not([disabled])",
    "input:not([disabled]):not([type='hidden'])",
    "select:not([disabled])",
    "textarea:not([disabled])",
    "summary",
    "[tabindex]:not([tabindex='-1'])",
  ].join(", ");

  function isElementVisible(el) {
    if (!(el instanceof HTMLElement) || !el.isConnected) return false;
    if (el.hidden || el.closest(".hidden")) return false;
    const style = window.getComputedStyle(el);
    if (style.display === "none" || style.visibility === "hidden") return false;
    return el.getClientRects().length > 0;
  }

  function isElementFocusable(el) {
    if (!isElementVisible(el)) return false;
    if ("disabled" in el && el.disabled) return false;
    return true;
  }

  function focusElement(el) {
    if (!isElementFocusable(el)) return false;
    if (el.tabIndex < 0 && !el.hasAttribute("tabindex")) {
      el.setAttribute("tabindex", "-1");
    }
    el.focus();
    return document.activeElement === el;
  }

  function resolveFallback(fallbackFocus) {
    if (!fallbackFocus) return [];
    const list = typeof fallbackFocus === "function" ? fallbackFocus() : fallbackFocus;
    const items = Array.isArray(list) ? list : [list];
    const resolved = [];
    items.forEach((item) => {
      if (!item) return;
      if (typeof item === "string") {
        const el = document.querySelector(item);
        if (el) resolved.push(el);
      } else if (item instanceof HTMLElement) {
        resolved.push(item);
      }
    });
    return resolved;
  }

  /**
   * Controls a native <dialog> element with showModal(), backdrop click close,
   * initial focus assurance, and reliable focus restoration on close.
   */
  function createDialogController(dialog, options = {}) {
    if (!dialog) {
      throw new Error("createDialogController requires a <dialog> element.");
    }

    let lastTrigger = null;

    function getFocusableElements() {
      return Array.from(dialog.querySelectorAll(FOCUSABLE_SELECTOR)).filter(isElementFocusable);
    }

    function open(triggerEl) {
      if (!dialog.open) {
        lastTrigger =
          triggerEl instanceof HTMLElement
            ? triggerEl
            : document.activeElement instanceof HTMLElement
              ? document.activeElement
              : null;
        dialog.showModal();
      }

      if (!dialog.contains(document.activeElement)) {
        const firstFocusable = getFocusableElements()[0];
        if (firstFocusable) {
          firstFocusable.focus();
        } else {
          focusElement(dialog);
        }
      }
    }

    function close() {
      if (dialog.open) {
        dialog.close();
      }
    }

    dialog.addEventListener("keydown", (ev) => {
      if (!dialog.open || ev.key !== "Tab") return;
      const focusables = getFocusableElements();
      if (!focusables.length) {
        ev.preventDefault();
        focusElement(dialog);
        return;
      }
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      const active = document.activeElement;
      if (ev.shiftKey) {
        if (active === first || !dialog.contains(active)) {
          ev.preventDefault();
          last.focus();
        }
      } else if (active === last || !dialog.contains(active)) {
        ev.preventDefault();
        first.focus();
      }
    });

    dialog.addEventListener("click", (ev) => {
      if (ev.target === dialog) {
        close();
      }
    });

    dialog.addEventListener("close", () => {
      const trigger = lastTrigger;
      lastTrigger = null;

      if (trigger && isElementFocusable(trigger)) {
        trigger.focus();
        return;
      }

      const fallbacks = resolveFallback(options.fallbackFocus);
      for (const candidate of fallbacks) {
        if (focusElement(candidate)) {
          return;
        }
      }
    });

    return {
      open,
      close,
      isOpen: () => dialog.open,
    };
  }

  /**
   * Initializes a roving-tabindex ARIA radiogroup with arrow-key selection.
   */
  function initRadioGroup(container, options = {}) {
    if (!container) return null;
    const selector = options.itemSelector || '[role="radio"]';
    const items = Array.from(container.querySelectorAll(selector));
    if (!items.length) return null;

    function select(targetEl, { focus = false, silent = false } = {}) {
      if (!targetEl || !items.includes(targetEl)) return;
      items.forEach((el) => {
        const checked = el === targetEl;
        el.setAttribute("aria-checked", checked ? "true" : "false");
        el.tabIndex = checked ? 0 : -1;
        el.classList.toggle("active", checked);
      });
      if (focus) {
        targetEl.focus();
      }
      if (!silent && typeof options.onSelect === "function") {
        options.onSelect(targetEl);
      }
    }

    items.forEach((el) => {
      el.addEventListener("click", () => select(el));
    });

    container.addEventListener("keydown", (ev) => {
      const currentIdx = items.indexOf(document.activeElement);
      if (currentIdx === -1) return;

      let nextIdx = null;
      if (ev.key === "ArrowRight" || ev.key === "ArrowDown") {
        nextIdx = (currentIdx + 1) % items.length;
      } else if (ev.key === "ArrowLeft" || ev.key === "ArrowUp") {
        nextIdx = (currentIdx - 1 + items.length) % items.length;
      } else if (ev.key === "Home") {
        nextIdx = 0;
      } else if (ev.key === "End") {
        nextIdx = items.length - 1;
      } else if (ev.key === " " || ev.key === "Enter") {
        ev.preventDefault();
        select(items[currentIdx], { focus: true });
        return;
      }

      if (nextIdx !== null) {
        ev.preventDefault();
        select(items[nextIdx], { focus: true });
      }
    });

    const initial =
      items.find((el) => el.getAttribute("aria-checked") === "true") ||
      items.find((el) => el.classList.contains("active")) ||
      items[0];
    select(initial, { focus: false, silent: true });

    return {
      select,
      selectByPredicate: (pred, opts) => {
        const match = items.find(pred);
        if (match) select(match, opts);
      },
    };
  }

  /**
   * Initializes a roving-tabindex ARIA tablist with ArrowLeft/ArrowRight/Home/End navigation.
   */
  function initTabs(tablist, options = {}) {
    if (!tablist) return null;
    const tabs = Array.from(tablist.querySelectorAll('[role="tab"]'));
    if (!tabs.length) return null;

    function activate(targetTab, { focus = false, silent = false } = {}) {
      if (!targetTab || !tabs.includes(targetTab)) return;
      tabs.forEach((tab) => {
        const selected = tab === targetTab;
        tab.setAttribute("aria-selected", selected ? "true" : "false");
        tab.tabIndex = selected ? 0 : -1;
        tab.classList.toggle("active", selected);

        const panelId = tab.getAttribute("aria-controls");
        const panel = panelId ? document.getElementById(panelId) : null;
        if (panel) {
          panel.classList.toggle("hidden", !selected);
        }
      });

      if (focus) {
        targetTab.focus();
      }
      if (!silent && typeof options.onChange === "function") {
        options.onChange(targetTab);
      }
    }

    tabs.forEach((tab) => {
      tab.addEventListener("click", () => activate(tab));
    });

    tablist.addEventListener("keydown", (ev) => {
      const currentIdx = tabs.indexOf(document.activeElement);
      if (currentIdx === -1) return;

      let nextIdx = null;
      if (ev.key === "ArrowRight") {
        nextIdx = (currentIdx + 1) % tabs.length;
      } else if (ev.key === "ArrowLeft") {
        nextIdx = (currentIdx - 1 + tabs.length) % tabs.length;
      } else if (ev.key === "Home") {
        nextIdx = 0;
      } else if (ev.key === "End") {
        nextIdx = tabs.length - 1;
      }

      if (nextIdx !== null) {
        ev.preventDefault();
        activate(tabs[nextIdx], { focus: true });
      }
    });

    const initial =
      tabs.find((tab) => tab.getAttribute("aria-selected") === "true") ||
      tabs.find((tab) => tab.classList.contains("active")) ||
      tabs[0];
    activate(initial, { focus: false, silent: true });

    return {
      activate,
      activateById: (tabId, opts) => {
        const match = tabs.find((tab) => tab.id === tabId);
        if (match) activate(match, opts);
      },
    };
  }

  window.LinkpointA11y = {
    createDialogController,
    initRadioGroup,
    initTabs,
  };
})();

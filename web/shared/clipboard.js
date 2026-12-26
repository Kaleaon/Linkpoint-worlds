/**
 * Shared clipboard helper with selectable manual-copy fallback.
 *
 * Never reports false success when `navigator.clipboard.writeText` fails or is unavailable.
 */

/**
 * Attempts to copy `text` to the clipboard. On failure, reveals and selects the
 * provided manual fallback input instead of reporting success.
 *
 * @param {string} text
 * @param {object} [options]
 * @param {{ writeText?: (value: string) => Promise<void> } | null} [options.clipboard]
 * @param {HTMLElement | null} [options.fallbackContainer]
 * @param {HTMLInputElement | HTMLTextAreaElement | null} [options.fallbackInput]
 * @param {() => void} [options.onSuccess]
 * @param {() => void} [options.onFallback]
 * @returns {Promise<{ copied: boolean, usedFallback: boolean }>}
 */
export async function copyTextWithFallback(text, options = {}) {
  const {
    clipboard = typeof navigator !== "undefined" ? navigator.clipboard : null,
    fallbackContainer = null,
    fallbackInput = null,
    onSuccess = null,
    onFallback = null,
  } = options;

  let copied = false;
  try {
    if (clipboard && typeof clipboard.writeText === "function") {
      await clipboard.writeText(text);
      copied = true;
    }
  } catch (_) {
    copied = false;
  }

  if (copied) {
    if (fallbackContainer && fallbackContainer.classList) {
      fallbackContainer.classList.add("hidden");
    }
    if (typeof onSuccess === "function") {
      onSuccess();
    }
    return { copied: true, usedFallback: false };
  }

  if (fallbackInput) {
    fallbackInput.value = text;
  }
  if (fallbackContainer && fallbackContainer.classList) {
    fallbackContainer.classList.remove("hidden");
  }
  if (fallbackInput) {
    if (typeof fallbackInput.focus === "function") fallbackInput.focus();
    if (typeof fallbackInput.select === "function") fallbackInput.select();
  }
  if (typeof onFallback === "function") {
    onFallback();
  }
  return { copied: false, usedFallback: true };
}

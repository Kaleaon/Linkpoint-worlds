/**
 * Centralized ARIA live-region announcer for Linkpoint Worlds Managed Hub.
 *
 * Routes polite status updates (ARIA22: role="status", aria-live="polite")
 * and assertive error alerts (ARIA19: role="alert", aria-live="assertive")
 * through permanently mounted, visually hidden live regions without moving
 * keyboard focus.
 */

const defaultScheduleFrame = (cb) =>
  typeof globalThis.requestAnimationFrame === 'function'
    ? globalThis.requestAnimationFrame(cb)
    : setTimeout(cb, 0);

const defaultCancelFrame = (id) => {
  if (typeof globalThis.cancelAnimationFrame === 'function') {
    globalThis.cancelAnimationFrame(id);
  } else {
    clearTimeout(id);
  }
};

export class LiveAnnouncer {
  constructor({
    statusEl = null,
    alertEl = null,
    statusId = 'srStatusRegion',
    alertId = 'srAlertRegion',
    scheduleFrame = defaultScheduleFrame,
    cancelFrame = defaultCancelFrame,
    setTimer = (cb, ms) => setTimeout(cb, ms),
    clearTimer = (id) => clearTimeout(id),
    defaultDebounceMs = 0,
  } = {}) {
    this._statusEl = statusEl;
    this._alertEl = alertEl;
    this._statusId = statusId;
    this._alertId = alertId;
    this._scheduleFrame = scheduleFrame;
    this._cancelFrame = cancelFrame;
    this._setTimer = setTimer;
    this._clearTimer = clearTimer;
    this._defaultDebounceMs = defaultDebounceMs;

    this._channels = {
      status: { timerId: null, frameId: null },
      alert: { timerId: null, frameId: null },
    };
  }

  _resolveRegion(channel) {
    if (channel === 'alert') {
      if (this._alertEl) return this._alertEl;
      if (typeof document !== 'undefined') {
        this._alertEl =
          document.getElementById(this._alertId) ||
          document.querySelector('[role="alert"][aria-live="assertive"]');
        return this._alertEl;
      }
      return null;
    }

    if (this._statusEl) return this._statusEl;
    if (typeof document !== 'undefined') {
      this._statusEl =
        document.getElementById(this._statusId) ||
        document.querySelector('[role="status"][aria-live="polite"]');
      return this._statusEl;
    }
    return null;
  }

  _cancelPending(channel) {
    const state = this._channels[channel];
    if (state.timerId !== null) {
      this._clearTimer(state.timerId);
      state.timerId = null;
    }
    if (state.frameId !== null) {
      this._cancelFrame(state.frameId);
      state.frameId = null;
    }
  }

  _commit(channel, text) {
    const region = this._resolveRegion(channel);
    if (!region) return;

    const state = this._channels[channel];
    if (state.frameId !== null) {
      this._cancelFrame(state.frameId);
      state.frameId = null;
    }

    // Clear synchronously, then apply text on a subsequent animation frame so
    // repeated identical messages are still announced by assistive technologies.
    region.textContent = '';
    state.frameId = this._scheduleFrame(() => {
      state.frameId = null;
      region.textContent = text;
    });
  }

  _announce(channel, message, options = {}) {
    const text = String(message ?? '').trim();
    if (!text) return;

    const debounceMs =
      typeof options.debounceMs === 'number' && options.debounceMs >= 0
        ? options.debounceMs
        : this._defaultDebounceMs;

    this._cancelPending(channel);

    if (debounceMs > 0) {
      const state = this._channels[channel];
      state.timerId = this._setTimer(() => {
        state.timerId = null;
        this._commit(channel, text);
      }, debounceMs);
      return;
    }

    this._commit(channel, text);
  }

  announceStatus(message, options = {}) {
    this._announce('status', message, options);
  }

  announceAlert(message, options = {}) {
    this._announce('alert', message, options);
  }

  clear() {
    for (const channel of ['status', 'alert']) {
      this._cancelPending(channel);
      const region = this._resolveRegion(channel);
      if (region) region.textContent = '';
    }
  }
}

export function createLiveAnnouncer(options) {
  return new LiveAnnouncer(options);
}

export const liveAnnouncer = new LiveAnnouncer();

export function announceStatus(message, options) {
  liveAnnouncer.announceStatus(message, options);
}

export function announceAlert(message, options) {
  liveAnnouncer.announceAlert(message, options);
}

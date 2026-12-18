import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { LiveAnnouncer, createLiveAnnouncer } from '../src/public/announcer.js';
import { createHubServer } from '../src/server.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PUBLIC_DIR = path.join(__dirname, '..', 'src', 'public');

function createManualScheduler() {
  let nextFrameId = 1;
  let nextTimerId = 1;
  const frames = new Map();
  const timers = new Map();

  return {
    scheduleFrame(cb) {
      const id = nextFrameId++;
      frames.set(id, cb);
      return id;
    },
    cancelFrame(id) {
      frames.delete(id);
    },
    flushFrames() {
      const batch = [...frames.entries()];
      frames.clear();
      for (const [, cb] of batch) cb();
    },
    setTimer(cb, ms) {
      const id = nextTimerId++;
      timers.set(id, { cb, ms });
      return id;
    },
    clearTimer(id) {
      timers.delete(id);
    },
    flushTimers() {
      const batch = [...timers.entries()];
      timers.clear();
      for (const [, entry] of batch) entry.cb();
    },
    pendingFrames: () => frames.size,
    pendingTimers: () => timers.size,
  };
}

test('index.html and styles.css define persistent sr-only status and alert live regions', () => {
  const html = fs.readFileSync(path.join(PUBLIC_DIR, 'index.html'), 'utf8');
  const css = fs.readFileSync(path.join(PUBLIC_DIR, 'styles.css'), 'utf8');

  const statusMatch = html.match(/<div\b[^>]*id="srStatusRegion"[^>]*>/);
  assert.ok(statusMatch, 'Expected #srStatusRegion element in index.html');
  assert.match(statusMatch[0], /\bclass="[^"]*\bsr-only\b[^"]*"/);
  assert.match(statusMatch[0], /\brole="status"/);
  assert.match(statusMatch[0], /\baria-live="polite"/);
  assert.match(statusMatch[0], /\baria-atomic="true"/);
  assert.doesNotMatch(statusMatch[0], /\bhidden\b/);

  const alertMatch = html.match(/<div\b[^>]*id="srAlertRegion"[^>]*>/);
  assert.ok(alertMatch, 'Expected #srAlertRegion element in index.html');
  assert.match(alertMatch[0], /\bclass="[^"]*\bsr-only\b[^"]*"/);
  assert.match(alertMatch[0], /\brole="alert"/);
  assert.match(alertMatch[0], /\baria-live="assertive"/);
  assert.match(alertMatch[0], /\baria-atomic="true"/);
  assert.doesNotMatch(alertMatch[0], /\bhidden\b/);

  const srOnlyMatch = css.match(/\.sr-only\s*\{([^}]+)\}/);
  assert.ok(srOnlyMatch, 'Expected .sr-only rule in styles.css');
  assert.doesNotMatch(srOnlyMatch[1], /display\s*:\s*none/i);
  assert.match(srOnlyMatch[1], /position\s*:\s*absolute/i);
  assert.match(srOnlyMatch[1], /overflow\s*:\s*hidden/i);
});

test('LiveAnnouncer clears target region and applies text on a subsequent animation frame for repeated messages', () => {
  const scheduler = createManualScheduler();
  const statusHistory = [];
  const alertHistory = [];
  const statusEl = {
    _text: '',
    get textContent() {
      return this._text;
    },
    set textContent(v) {
      this._text = v;
      statusHistory.push(v);
    },
  };
  const alertEl = {
    _text: '',
    get textContent() {
      return this._text;
    },
    set textContent(v) {
      this._text = v;
      alertHistory.push(v);
    },
  };

  const announcer = new LiveAnnouncer({
    statusEl,
    alertEl,
    scheduleFrame: scheduler.scheduleFrame,
    cancelFrame: scheduler.cancelFrame,
    setTimer: scheduler.setTimer,
    clearTimer: scheduler.clearTimer,
  });

  announcer.announceStatus('Added item to cart!');
  assert.equal(statusEl.textContent, '');
  assert.equal(scheduler.pendingFrames(), 1);

  scheduler.flushFrames();
  assert.equal(statusEl.textContent, 'Added item to cart!');

  // Repeated identical message clears first and re-applies on next animation frame
  announcer.announceStatus('Added item to cart!');
  assert.equal(statusEl.textContent, '');
  scheduler.flushFrames();
  assert.equal(statusEl.textContent, 'Added item to cart!');
  assert.deepEqual(statusHistory, ['', 'Added item to cart!', '', 'Added item to cart!']);

  // Assertive channel is independent from polite status channel
  announcer.announceAlert('Card declined');
  assert.equal(alertEl.textContent, '');
  assert.equal(statusEl.textContent, 'Added item to cart!');
  scheduler.flushFrames();
  assert.equal(alertEl.textContent, 'Card declined');
  assert.deepEqual(alertHistory, ['', 'Card declined']);
});

test('LiveAnnouncer debounces rapid input updates and cancels superseded timers', () => {
  const scheduler = createManualScheduler();
  const statusEl = { textContent: '' };
  const alertEl = { textContent: '' };
  const announcer = createLiveAnnouncer({
    statusEl,
    alertEl,
    scheduleFrame: scheduler.scheduleFrame,
    cancelFrame: scheduler.cancelFrame,
    setTimer: scheduler.setTimer,
    clearTimer: scheduler.clearTimer,
  });

  announcer.announceStatus('Fee preview: $1.00', { debounceMs: 350 });
  announcer.announceStatus('Fee preview: $12.00', { debounceMs: 350 });
  announcer.announceStatus('Fee preview: $123.45', { debounceMs: 350 });

  assert.equal(scheduler.pendingTimers(), 1);
  assert.equal(scheduler.pendingFrames(), 0);
  assert.equal(statusEl.textContent, '');

  scheduler.flushTimers();
  assert.equal(scheduler.pendingFrames(), 1);
  scheduler.flushFrames();
  assert.equal(statusEl.textContent, 'Fee preview: $123.45');

  // Empty/whitespace messages are ignored
  announcer.announceStatus('   ');
  assert.equal(scheduler.pendingFrames(), 0);
  assert.equal(statusEl.textContent, 'Fee preview: $123.45');
});

test('HTTP server serves /announcer.js with JavaScript content type', async () => {
  const { server } = createHubServer();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  try {
    const res = await fetch(`http://127.0.0.1:${port}/announcer.js`);
    assert.equal(res.status, 200);
    assert.match(res.headers.get('content-type') || '', /application\/javascript/);
    const body = await res.text();
    assert.match(body, /export class LiveAnnouncer/);
    assert.match(body, /export function announceStatus/);
    assert.match(body, /export function announceAlert/);
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

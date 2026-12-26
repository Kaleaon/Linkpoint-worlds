import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawn } from 'node:child_process';
import { createHubServer } from '../src/server.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));

function findChromeBinary() {
  const candidates = [
    process.env.CHROME_BIN,
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ].filter(Boolean);
  for (const bin of candidates) {
    if (fs.existsSync(bin)) return bin;
  }
  return null;
}

class CdpClient {
  constructor(ws) {
    this.ws = ws;
    this.nextId = 1;
    this.pending = new Map();
    ws.addEventListener('message', (event) => {
      const msg = JSON.parse(String(event.data));
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) {
          reject(new Error(`CDP ${msg.error.code}: ${msg.error.message}`));
        } else {
          resolve(msg.result);
        }
      }
    });
  }

  static async connect(wsUrl) {
    const ws = new WebSocket(wsUrl);
    await new Promise((resolve, reject) => {
      ws.addEventListener('open', resolve, { once: true });
      ws.addEventListener('error', reject, { once: true });
    });
    return new CdpClient(ws);
  }

  send(method, params = {}) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async evaluate(expression) {
    const res = await this.send('Runtime.evaluate', {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    if (res.exceptionDetails) {
      throw new Error(`Page evaluation error: ${res.exceptionDetails.text}`);
    }
    return res.result?.value;
  }

  async waitFor(expression, timeoutMs = 5000) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const value = await this.evaluate(expression);
      if (value) return value;
      await new Promise((r) => setTimeout(r, 40));
    }
    throw new Error(`Timed out waiting for condition: ${expression}`);
  }

  async pressKey(key, { shift = false } = {}) {
    const keyCodes = {
      Escape: 27,
      Tab: 9,
      Enter: 13,
    };
    const vk = keyCodes[key] || 0;
    const modifiers = shift ? 8 : 0;
    await this.send('Input.dispatchKeyEvent', {
      type: 'rawKeyDown',
      key,
      code: key,
      modifiers,
      windowsVirtualKeyCode: vk,
      nativeVirtualKeyCode: vk,
    });
    await this.send('Input.dispatchKeyEvent', {
      type: 'keyUp',
      key,
      code: key,
      modifiers,
      windowsVirtualKeyCode: vk,
      nativeVirtualKeyCode: vk,
    });
  }

  async clickAt(x, y) {
    await this.send('Input.dispatchMouseEvent', {
      type: 'mousePressed',
      x,
      y,
      button: 'left',
      clickCount: 1,
    });
    await this.send('Input.dispatchMouseEvent', {
      type: 'mouseReleased',
      x,
      y,
      button: 'left',
      clickCount: 1,
    });
  }

  close() {
    if (this.ws.readyState === WebSocket.OPEN) {
      this.ws.close();
    }
  }
}

async function launchHeadlessChrome(chromeBin) {
  const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'linkpoint-modals-a11y-'));
  const proc = spawn(
    chromeBin,
    [
      '--headless=new',
      '--no-sandbox',
      '--disable-gpu',
      '--disable-dev-shm-usage',
      '--remote-debugging-port=0',
      `--user-data-dir=${userDataDir}`,
      'about:blank',
    ],
    { stdio: ['ignore', 'pipe', 'pipe'], detached: true },
  );

  const debugPort = await new Promise((resolve, reject) => {
    let stderr = '';
    const timer = setTimeout(() => {
      reject(new Error(`Timed out waiting for Chrome DevTools port. stderr: ${stderr}`));
    }, 10000);

    proc.stderr.on('data', (chunk) => {
      stderr += chunk.toString('utf8');
      const match = stderr.match(/DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)\//);
      if (match) {
        clearTimeout(timer);
        resolve(Number(match[1]));
      }
    });
    proc.once('exit', (code) => {
      clearTimeout(timer);
      reject(new Error(`Chrome exited early with code ${code}. stderr: ${stderr}`));
    });
  });

  const targetsRes = await fetch(`http://127.0.0.1:${debugPort}/json/list`);
  const targets = await targetsRes.json();
  const pageTarget = targets.find((t) => t.type === 'page' && t.webSocketDebuggerUrl);
  assert.ok(pageTarget, 'Expected a Chrome page debugging target');

  const cdp = await CdpClient.connect(pageTarget.webSocketDebuggerUrl);
  await cdp.send('Page.enable');
  await cdp.send('Runtime.enable');
  await cdp.send('Accessibility.enable');
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width: 1280,
    height: 900,
    deviceScaleFactor: 1,
    mobile: false,
  });

  return {
    cdp,
    async cleanup() {
      try {
        await Promise.race([
          cdp.send('Browser.close').catch(() => {}),
          new Promise((r) => setTimeout(r, 500).unref()),
        ]);
      } catch {
        // Ignore CDP shutdown errors
      }
      cdp.close();
      if (proc.exitCode === null) {
        try {
          process.kill(-proc.pid, 'SIGTERM');
        } catch {
          proc.kill('SIGTERM');
        }
        await new Promise((resolve) => {
          const timer = setTimeout(() => {
            if (proc.exitCode === null) {
              try {
                process.kill(-proc.pid, 'SIGKILL');
              } catch {
                proc.kill('SIGKILL');
              }
            }
            resolve();
          }, 1500);
          timer.unref();
          proc.once('exit', () => {
            clearTimeout(timer);
            resolve();
          });
        });
      }
      proc.stdout?.destroy();
      proc.stderr?.destroy();
      proc.unref();
      try {
        fs.rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
      } catch {
        // Ignore transient temp dir cleanup errors
      }
    },
  };
}

async function waitForDialogClose(cdp, modalId) {
  await cdp.waitFor(`(() => {
    const modal = document.getElementById(${JSON.stringify(modalId)});
    return Boolean(modal && modal.open === false && (window.__dialogCloseSeq?.[${JSON.stringify(modalId)}] || 0) > (window.__dialogLastSeenCloseSeq?.[${JSON.stringify(modalId)}] || 0));
  })()`);
  await cdp.evaluate(`(() => {
    window.__dialogLastSeenCloseSeq = window.__dialogLastSeenCloseSeq || {};
    window.__dialogLastSeenCloseSeq[${JSON.stringify(modalId)}] = window.__dialogCloseSeq[${JSON.stringify(modalId)}];
  })()`);
}

async function assertFocusTrappedInDialog(cdp, modalId, steps = 8) {
  for (let i = 0; i < steps; i++) {
    await cdp.pressKey('Tab');
    const inside = await cdp.evaluate(`(() => {
      const modal = document.getElementById(${JSON.stringify(modalId)});
      return Boolean(modal && document.activeElement && modal.contains(document.activeElement));
    })()`);
    assert.equal(inside, true, `Tab step ${i + 1} must keep focus inside #${modalId}`);
  }
  for (let i = 0; i < 4; i++) {
    await cdp.pressKey('Tab', { shift: true });
    const inside = await cdp.evaluate(`(() => {
      const modal = document.getElementById(${JSON.stringify(modalId)});
      return Boolean(modal && document.activeElement && modal.contains(document.activeElement));
    })()`);
    assert.equal(inside, true, `Shift+Tab step ${i + 1} must keep focus inside #${modalId}`);
  }
}

test('Static contract: all modals use native <dialog>, #closeGiftBtn has type="button", and .modal:not(dialog) is removed', () => {
  const html = fs.readFileSync(path.resolve(__dirname, '../src/public/index.html'), 'utf8');
  const css = fs.readFileSync(path.resolve(__dirname, '../src/public/styles.css'), 'utf8');

  for (const [id, labelledBy] of [
    ['demoModal', 'demoModalTitle'],
    ['giftModal', 'giftModalTitle'],
    ['editListingModal', 'editListingModalTitle'],
    ['publishVersionModal', 'publishVersionModalTitle'],
  ]) {
    const tagMatch = html.match(new RegExp(`<dialog\\s+id="${id}"[^>]*>`));
    assert.ok(tagMatch, `Expected #${id} to be a native <dialog> element`);
    assert.match(tagMatch[0], /class="modal"/);
    assert.match(tagMatch[0], new RegExp(`aria-labelledby="${labelledBy}"`));
    assert.doesNotMatch(tagMatch[0], /\brole="dialog"/, `#${id} should not have redundant role="dialog"`);
    assert.doesNotMatch(tagMatch[0], /\baria-modal="true"/, `#${id} should not have redundant aria-modal="true"`);
    assert.doesNotMatch(tagMatch[0], /\bhidden\b/, `#${id} should not use .hidden class`);
  }

  assert.match(html, /<button[^>]*id="closeGiftBtn"[^>]*type="button"/);
  assert.doesNotMatch(css, /\.modal:not\(dialog\)/, 'Obsolete .modal:not(dialog) CSS rule must be removed');
});

test('Native <dialog> modals and Developer Inspector drawer keyboard focus lifecycle (WCAG 2.2 SC 2.4.3 / 2.1.1 / 2.1.2)', async (t) => {
  const chromeBin = findChromeBinary();
  if (!chromeBin) {
    t.skip('Headless Chrome binary not available in this environment');
    return;
  }

  const { server } = createHubServer();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const baseUrl = `http://127.0.0.1:${port}`;

  const chrome = await launchHeadlessChrome(chromeBin);
  const { cdp } = chrome;

  try {
    await cdp.send('Page.navigate', { url: baseUrl });
    await cdp.waitFor(`Boolean(document.querySelector('[data-gift]'))`);

    // 1. Verify all three migrated modals start closed as native <dialog> elements
    const initialModals = await cdp.evaluate(`(() => {
      window.__dialogCloseSeq = {};
      window.__dialogLastSeenCloseSeq = {};
      return ['giftModal', 'editListingModal', 'publishVersionModal'].map((id) => {
        const el = document.getElementById(id);
        window.__dialogCloseSeq[id] = 0;
        window.__dialogLastSeenCloseSeq[id] = 0;
        el.addEventListener('close', () => {
          window.__dialogCloseSeq[id] += 1;
        });
        return {
          id,
          tagName: el.tagName,
          open: el.open,
          display: getComputedStyle(el).display,
        };
      });
    })()`);
    for (const m of initialModals) {
      assert.equal(m.tagName, 'DIALOG', `#${m.id} must be a DIALOG`);
      assert.equal(m.open, false, `#${m.id} must start closed`);
      assert.equal(m.display, 'none', `#${m.id} must have display: none when closed`);
    }

    // 2. #giftModal: open, AX dialog name, Tab/Shift+Tab trap, card click does not close, Escape/Cancel/Close/backdrop/submit restore focus
    await cdp.evaluate(`(() => {
      const btn = document.querySelector('[data-gift]');
      window.__giftOpener = btn;
      btn.focus();
      btn.click();
    })()`);
    await cdp.waitFor(`document.getElementById('giftModal').open === true`);

    assert.equal(await cdp.evaluate(`document.activeElement?.id`), 'giftRecipientSelect');
    const giftAxTree = await cdp.send('Accessibility.getFullAXTree');
    const giftDialogAx = giftAxTree.nodes.find((n) => n.role?.value === 'dialog' && n.name?.value === 'Send as a Gift');
    assert.ok(giftDialogAx, 'Expected #giftModal to expose dialog role with accessible name "Send as a Gift"');

    await assertFocusTrappedInDialog(cdp, 'giftModal', 6);

    // Click inside .modal-card must NOT close the dialog
    const giftCardCenter = await cdp.evaluate(`(() => {
      const rect = document.querySelector('#giftModal .modal-card').getBoundingClientRect();
      return { x: Math.round(rect.left + rect.width / 2), y: Math.round(rect.top + 16) };
    })()`);
    await cdp.clickAt(giftCardCenter.x, giftCardCenter.y);
    assert.equal(await cdp.evaluate(`document.getElementById('giftModal').open`), true);

    // Escape closes and restores focus to opener
    await cdp.pressKey('Escape');
    await waitForDialogClose(cdp, 'giftModal');
    assert.equal(await cdp.evaluate(`document.activeElement === window.__giftOpener`), true);

    // Cancel button closes and restores focus
    await cdp.evaluate(`window.__giftOpener.click()`);
    await cdp.waitFor(`document.getElementById('giftModal').open === true`);
    await cdp.evaluate(`document.getElementById('cancelGiftBtn').click()`);
    await waitForDialogClose(cdp, 'giftModal');
    assert.equal(await cdp.evaluate(`document.activeElement === window.__giftOpener`), true);

    // Close button closes and restores focus
    await cdp.evaluate(`window.__giftOpener.click()`);
    await cdp.waitFor(`document.getElementById('giftModal').open === true`);
    await cdp.evaluate(`document.getElementById('closeGiftBtn').click()`);
    await waitForDialogClose(cdp, 'giftModal');
    assert.equal(await cdp.evaluate(`document.activeElement === window.__giftOpener`), true);

    // Backdrop click closes and restores focus
    await cdp.evaluate(`window.__giftOpener.click()`);
    await cdp.waitFor(`document.getElementById('giftModal').open === true`);
    await cdp.clickAt(10, 10);
    await waitForDialogClose(cdp, 'giftModal');
    assert.equal(await cdp.evaluate(`document.activeElement === window.__giftOpener`), true);

    // Form submit closes, adds gift to cart, and restores focus to opener
    await cdp.evaluate(`window.__giftOpener.click()`);
    await cdp.waitFor(`document.getElementById('giftModal').open === true`);
    await cdp.evaluate(`document.querySelector('#giftForm button[type="submit"]').click()`);
    await waitForDialogClose(cdp, 'giftModal');
    await cdp.waitFor(`document.getElementById('cartCountBadge').textContent === '1'`);
    assert.equal(await cdp.evaluate(`document.activeElement === window.__giftOpener`), true);

    // 3. Switch to Creator Studio and publish a listing owned by this session
    await cdp.evaluate(`document.getElementById('roleCreatorBtn').click()`);
    await cdp.waitFor(`document.getElementById('tab-creator-publish').classList.contains('active')`);
    await cdp.evaluate(`(() => {
      document.getElementById('pubTitle').value = 'Keyboard Test Wings';
      document.getElementById('pubDesc').value = 'Created for native dialog focus tests';
      document.getElementById('pubPrice').value = '12.50';
      const dt = new DataTransfer();
      const glbBytes = new Uint8Array([0x67, 0x6c, 0x54, 0x46, 0x02, 0x00, 0x00, 0x00, 0x7b, 0x7d]);
      dt.items.add(new File([glbBytes], 'keyboard-test-wings.glb', { type: 'model/gltf-binary' }));
      document.getElementById('pubAssetFile').files = dt.files;
      document.querySelector('#publishForm button[type="submit"]').click();
    })()`);
    await cdp.waitFor(`Array.from(document.querySelectorAll('#creatorListingsList strong')).some((el) => el.textContent === 'Keyboard Test Wings')`);

    // 4. #editListingModal: focus entry, Tab trap, Escape/Cancel/Close/backdrop, and post-save re-render focus restoration
    const editedListingId = await cdp.evaluate(`(() => {
      const cards = Array.from(document.querySelectorAll('#creatorListingsList .status-card'));
      const targetCard = cards.find((c) => c.textContent.includes('Keyboard Test Wings'));
      const editBtn = targetCard.querySelector('[data-edit-listing]');
      window.__editOpener = editBtn;
      editBtn.focus();
      editBtn.click();
      return editBtn.dataset.editListing;
    })()`);
    await cdp.waitFor(`document.getElementById('editListingModal').open === true`);
    assert.equal(await cdp.evaluate(`document.activeElement?.id`), 'editTitle');

    const editAxTree = await cdp.send('Accessibility.getFullAXTree');
    const editDialogAx = editAxTree.nodes.find((n) => n.role?.value === 'dialog' && n.name?.value === 'Edit Listing');
    assert.ok(editDialogAx, 'Expected #editListingModal to expose dialog role with accessible name "Edit Listing"');

    await assertFocusTrappedInDialog(cdp, 'editListingModal', 10);

    // Escape restores focus
    await cdp.pressKey('Escape');
    await waitForDialogClose(cdp, 'editListingModal');
    assert.equal(await cdp.evaluate(`document.activeElement === window.__editOpener`), true);

    // Cancel restores focus
    await cdp.evaluate(`window.__editOpener.click()`);
    await cdp.waitFor(`document.getElementById('editListingModal').open === true`);
    await cdp.evaluate(`document.getElementById('cancelEditListingBtn').click()`);
    await waitForDialogClose(cdp, 'editListingModal');
    assert.equal(await cdp.evaluate(`document.activeElement === window.__editOpener`), true);

    // Close button restores focus
    await cdp.evaluate(`window.__editOpener.click()`);
    await cdp.waitFor(`document.getElementById('editListingModal').open === true`);
    await cdp.evaluate(`document.getElementById('closeEditListingBtn').click()`);
    await waitForDialogClose(cdp, 'editListingModal');
    assert.equal(await cdp.evaluate(`document.activeElement === window.__editOpener`), true);

    // Backdrop click restores focus
    await cdp.evaluate(`window.__editOpener.click()`);
    await cdp.waitFor(`document.getElementById('editListingModal').open === true`);
    await cdp.clickAt(10, 10);
    await waitForDialogClose(cdp, 'editListingModal');
    assert.equal(await cdp.evaluate(`document.activeElement === window.__editOpener`), true);

    // Save Changes re-renders #creatorListingsList and restores focus to replacement [data-edit-listing] button
    await cdp.evaluate(`window.__editOpener.click()`);
    await cdp.waitFor(`document.getElementById('editListingModal').open === true`);
    await cdp.evaluate(`(() => {
      document.getElementById('editTitle').value = 'Keyboard Test Wings Updated';
      document.querySelector('#editListingForm button[type="submit"]').click();
    })()`);
    await waitForDialogClose(cdp, 'editListingModal');

    const postSaveEditFocus = await cdp.evaluate(`(() => ({
      tagName: document.activeElement?.tagName,
      editListingId: document.activeElement?.dataset?.editListing || null,
      isConnected: Boolean(document.activeElement?.isConnected),
      isOldOpener: document.activeElement === window.__editOpener,
    }))()`);
    assert.equal(postSaveEditFocus.tagName, 'BUTTON');
    assert.equal(postSaveEditFocus.editListingId, editedListingId);
    assert.equal(postSaveEditFocus.isConnected, true);
    assert.equal(postSaveEditFocus.isOldOpener, false);

    // 5. #publishVersionModal: focus entry, Tab trap, Escape/Cancel/Close/backdrop, and post-submit re-render focus restoration
    await cdp.evaluate(`(() => {
      const btn = Array.from(document.querySelectorAll('#creatorListingsList [data-publish-version]'))
        .find((el) => el.dataset.publishVersion === ${JSON.stringify(editedListingId)});
      window.__verOpener = btn;
      btn.focus();
      btn.click();
    })()`);
    await cdp.waitFor(`document.getElementById('publishVersionModal').open === true`);
    assert.equal(await cdp.evaluate(`document.activeElement?.id`), 'verReleaseNotes');

    const verAxTree = await cdp.send('Accessibility.getFullAXTree');
    const verDialogAx = verAxTree.nodes.find((n) => n.role?.value === 'dialog' && n.name?.value === 'Publish Asset Update');
    assert.ok(verDialogAx, 'Expected #publishVersionModal to expose dialog role with accessible name "Publish Asset Update"');

    await assertFocusTrappedInDialog(cdp, 'publishVersionModal', 8);

    // Escape restores focus
    await cdp.pressKey('Escape');
    await waitForDialogClose(cdp, 'publishVersionModal');
    assert.equal(await cdp.evaluate(`document.activeElement === window.__verOpener`), true);

    // Cancel restores focus
    await cdp.evaluate(`window.__verOpener.click()`);
    await cdp.waitFor(`document.getElementById('publishVersionModal').open === true`);
    await cdp.evaluate(`document.getElementById('cancelPublishVersionBtn').click()`);
    await waitForDialogClose(cdp, 'publishVersionModal');
    assert.equal(await cdp.evaluate(`document.activeElement === window.__verOpener`), true);

    // Close button restores focus
    await cdp.evaluate(`window.__verOpener.click()`);
    await cdp.waitFor(`document.getElementById('publishVersionModal').open === true`);
    await cdp.evaluate(`document.getElementById('closePublishVersionBtn').click()`);
    await waitForDialogClose(cdp, 'publishVersionModal');
    assert.equal(await cdp.evaluate(`document.activeElement === window.__verOpener`), true);

    // Backdrop click restores focus
    await cdp.evaluate(`window.__verOpener.click()`);
    await cdp.waitFor(`document.getElementById('publishVersionModal').open === true`);
    await cdp.clickAt(10, 10);
    await waitForDialogClose(cdp, 'publishVersionModal');
    assert.equal(await cdp.evaluate(`document.activeElement === window.__verOpener`), true);

    // Submit re-renders #creatorListingsList and restores focus to replacement [data-publish-version] button
    await cdp.evaluate(`window.__verOpener.click()`);
    await cdp.waitFor(`document.getElementById('publishVersionModal').open === true`);
    await cdp.evaluate(`(() => {
      document.getElementById('verReleaseNotes').value = 'Improved LODs and focus order';
      const dt = new DataTransfer();
      const glbBytes = new Uint8Array([0x67, 0x6c, 0x54, 0x46, 0x02, 0x00, 0x00, 0x00, 0x7b, 0x7d]);
      dt.items.add(new File([glbBytes], 'keyboard-test-wings-v2.glb', { type: 'model/gltf-binary' }));
      document.getElementById('verAssetFile').files = dt.files;
      document.querySelector('#publishVersionForm button[type="submit"]').click();
    })()`);
    await waitForDialogClose(cdp, 'publishVersionModal');

    const postSaveVerFocus = await cdp.evaluate(`(() => ({
      tagName: document.activeElement?.tagName,
      publishVersionId: document.activeElement?.dataset?.publishVersion || null,
      isConnected: Boolean(document.activeElement?.isConnected),
      isOldOpener: document.activeElement === window.__verOpener,
    }))()`);
    assert.equal(postSaveVerFocus.tagName, 'BUTTON');
    assert.equal(postSaveVerFocus.publishVersionId, editedListingId);
    assert.equal(postSaveVerFocus.isConnected, true);
    assert.equal(postSaveVerFocus.isOldOpener, false);

    // 6. #devInspectorDrawer: user-triggered open moves focus to #closeDevInspectorBtn; close restores focus to #devInspectorToggle
    await cdp.evaluate(`(() => {
      const toggle = document.getElementById('devInspectorToggle');
      toggle.focus();
      toggle.click();
    })()`);
    await cdp.waitFor(`!document.getElementById('devInspectorDrawer').classList.contains('hidden')`);

    const devOpenState = await cdp.evaluate(`(() => ({
      activeElementId: document.activeElement?.id,
      expanded: document.getElementById('devInspectorToggle').getAttribute('aria-expanded'),
      ariaHidden: document.getElementById('devInspectorDrawer').getAttribute('aria-hidden'),
    }))()`);
    assert.equal(devOpenState.activeElementId, 'closeDevInspectorBtn');
    assert.equal(devOpenState.expanded, 'true');
    assert.equal(devOpenState.ariaHidden, 'false');

    await cdp.evaluate(`document.getElementById('closeDevInspectorBtn').click()`);
    await cdp.waitFor(`document.getElementById('devInspectorDrawer').classList.contains('hidden')`);

    const devCloseState = await cdp.evaluate(`(() => ({
      activeElementId: document.activeElement?.id,
      expanded: document.getElementById('devInspectorToggle').getAttribute('aria-expanded'),
      ariaHidden: document.getElementById('devInspectorDrawer').getAttribute('aria-hidden'),
    }))()`);
    assert.equal(devCloseState.activeElementId, 'devInspectorToggle');
    assert.equal(devCloseState.expanded, 'false');
    assert.equal(devCloseState.ariaHidden, 'true');

    // 7. ?dev=1 auto-open leaves initial page focus outside #devInspectorDrawer
    await cdp.send('Page.navigate', { url: `${baseUrl}/?dev=1` });
    await cdp.waitFor(`!document.getElementById('devInspectorDrawer').classList.contains('hidden')`);

    const devAutoOpenState = await cdp.evaluate(`(() => {
      const drawer = document.getElementById('devInspectorDrawer');
      return {
        expanded: document.getElementById('devInspectorToggle').getAttribute('aria-expanded'),
        ariaHidden: drawer.getAttribute('aria-hidden'),
        focusInsideDrawer: Boolean(document.activeElement && drawer.contains(document.activeElement)),
      };
    })()`);
    assert.equal(devAutoOpenState.expanded, 'true');
    assert.equal(devAutoOpenState.ariaHidden, 'false');
    assert.equal(devAutoOpenState.focusInsideDrawer, false, '?dev=1 auto-open must not steal initial page focus');
  } finally {
    try {
      await chrome.cleanup();
    } finally {
      server.closeAllConnections?.();
      await new Promise((resolve) => server.close(resolve));
    }
  }
});

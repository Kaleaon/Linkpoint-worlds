import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { createHubServer } from '../src/server.mjs';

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

  close() {
    if (this.ws.readyState === WebSocket.OPEN) {
      this.ws.close();
    }
  }
}

async function launchHeadlessChrome(chromeBin) {
  const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'linkpoint-reviews-a11y-'));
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

test('Reviews modal E2E & accessibility: seeded reviews, validation, unpurchased & verified Inventory submissions, focus restoration, and responsive layout', async (t) => {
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
    await cdp.waitFor(`Boolean(document.querySelector('[data-reviews]'))`);

    // 1. Verify native <dialog id="reviewsModal"> starts closed
    const initialState = await cdp.evaluate(`(() => {
      const modal = document.getElementById('reviewsModal');
      return {
        tagName: modal.tagName,
        open: modal.open,
        display: getComputedStyle(modal).display,
        ariaLabelledby: modal.getAttribute('aria-labelledby'),
        ariaDescribedby: modal.getAttribute('aria-describedby'),
      };
    })()`);
    assert.equal(initialState.tagName, 'DIALOG');
    assert.equal(initialState.open, false);
    assert.equal(initialState.display, 'none');
    assert.equal(initialState.ariaLabelledby, 'reviewsModalTitle');
    assert.equal(initialState.ariaDescribedby, 'reviewsModalSummary');

    // 2. Click rating button on Solstice Holo-Visor (seeded with Devon's 5-star Verified Purchase review)
    const targetListingId = await cdp.evaluate(`(() => {
      const btn = [...document.querySelectorAll('[data-reviews]')].find((b) =>
        b.textContent.includes('★ 5 (1)'),
      );
      window.__catalogReviewTrigger = btn;
      btn.focus();
      btn.click();
      return btn.dataset.reviews;
    })()`);
    assert.ok(targetListingId, 'Expected a catalog card with seeded 5-star review');
    await cdp.waitFor(`document.getElementById('reviewsModal').open === true`);

    const seededModalState = await cdp.evaluate(`(() => {
      const title = document.getElementById('reviewsModalTitle').textContent.trim();
      const summary = document.getElementById('reviewsModalSummary').textContent.trim();
      const reviewCards = [...document.querySelectorAll('#reviewsList .review-card')];
      return {
        activeElementId: document.activeElement?.id,
        title,
        summary,
        reviewCount: reviewCards.length,
        firstReviewText: reviewCards[0]?.textContent || '',
      };
    })()`);

    assert.equal(seededModalState.activeElementId, 'closeReviewsBtn');
    assert.ok(seededModalState.title.includes('Solstice Holo-Visor'));
    assert.ok(seededModalState.summary.includes('Nova Atelier'));
    assert.equal(seededModalState.reviewCount, 1);
    assert.ok(seededModalState.firstReviewText.includes('Devon'));
    assert.ok(seededModalState.firstReviewText.includes('Verified Purchase'));
    assert.ok(seededModalState.firstReviewText.includes('zero clipping on my avatar'));

    // 3. Verify dialog accessible name in Chrome Accessibility tree
    const axTree = await cdp.send('Accessibility.getFullAXTree');
    const dialogAxNode = axTree.nodes.find((n) => n.role?.value === 'dialog');
    assert.ok(dialogAxNode, 'Expected accessibility node with role "dialog"');
    assert.equal(dialogAxNode.name?.value, seededModalState.title);

    // 4. Verify Escape dismissal restores focus to triggering catalog rating button
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'rawKeyDown',
      key: 'Escape',
      code: 'Escape',
      windowsVirtualKeyCode: 27,
      nativeVirtualKeyCode: 27,
    });
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'keyUp',
      key: 'Escape',
      code: 'Escape',
      windowsVirtualKeyCode: 27,
      nativeVirtualKeyCode: 27,
    });
    await cdp.waitFor(`document.getElementById('reviewsModal').open === false`);
    const focusedAfterEscape = await cdp.evaluate(`document.activeElement === window.__catalogReviewTrigger`);
    assert.equal(focusedAfterEscape, true, 'Escape must restore focus to catalog rating button');

    // 5. Re-open modal and verify invalid (empty) rating shows inline error and triggers announceAlert
    await cdp.evaluate(`window.__catalogReviewTrigger.click()`);
    await cdp.waitFor(`document.getElementById('reviewsModal').open === true`);

    await cdp.evaluate(`(() => {
      document.getElementById('reviewRating').value = '';
      document.getElementById('reviewSubmitBtn').click();
    })()`);
    await cdp.waitFor(`!document.getElementById('reviewFormError').classList.contains('hidden')`);
    await cdp.waitFor(`document.getElementById('srAlertRegion').textContent.trim().length > 0`);

    const validationState = await cdp.evaluate(`({
      errorText: document.getElementById('reviewFormError').textContent.trim(),
      alertText: document.getElementById('srAlertRegion').textContent.trim(),
      activeElementId: document.activeElement?.id,
    })`);
    assert.ok(validationState.errorText.includes('1 and 5'));
    assert.ok(validationState.alertText.includes('1 and 5'));
    assert.equal(validationState.activeElementId, 'reviewRating');

    // 6. Submit a review on an unpurchased item with an XSS canary string
    const xssComment = '<img src=x onerror="window.__xssTriggered=true"> Looks sharp!';
    await cdp.evaluate(`(() => {
      document.getElementById('reviewRating').value = '3';
      document.getElementById('reviewComment').value = ${JSON.stringify(xssComment)};
      document.getElementById('reviewSubmitBtn').click();
    })()`);
    await cdp.waitFor(`document.querySelectorAll('#reviewsList .review-card').length === 2`);
    await cdp.waitFor(`document.getElementById('srStatusRegion').textContent.includes('Review submitted')`);

    const unpurchasedState = await cdp.evaluate(`(() => {
      const firstCard = document.querySelector('#reviewsList .review-card');
      const catalogBtn = document.querySelector('[data-reviews="${targetListingId}"]');
      return {
        xssTriggered: Boolean(window.__xssTriggered),
        imgCount: firstCard.querySelectorAll('img').length,
        firstCardText: firstCard.textContent,
        catalogBtnText: catalogBtn?.textContent.trim(),
      };
    })()`);
    assert.equal(unpurchasedState.xssTriggered, false, 'XSS payload must not execute');
    assert.equal(unpurchasedState.imgCount, 0, 'HTML tags in review comment must render as text');
    assert.ok(unpurchasedState.firstCardText.includes('Unverified Purchase'));
    assert.ok(unpurchasedState.firstCardText.includes(xssComment));
    assert.equal(unpurchasedState.catalogBtnText, '★ 4 (2)');

    // Closing via Close button restores focus to the re-rendered catalog rating button
    await cdp.evaluate(`(() => {
      window.__reviewsCloseCount = (window.__reviewsCloseCount || 0);
      document.getElementById('reviewsModal').addEventListener('close', () => {
        window.__reviewsCloseCount += 1;
      }, { once: true });
      document.getElementById('closeReviewsBtn').click();
    })()`);
    await cdp.waitFor(`document.getElementById('reviewsModal').open === false && window.__reviewsCloseCount === 1`);
    const focusedListingAfterClose = await cdp.evaluate(`document.activeElement?.dataset?.reviews || null`);
    assert.equal(focusedListingAfterClose, targetListingId);

    // 7. Purchase the listing, switch to Inventory, click "Write a Review", and submit a Verified Purchase review
    await cdp.evaluate(`document.querySelector('[data-add="${targetListingId}"]').click()`);
    await cdp.waitFor(`document.getElementById('cartCountBadge').textContent.trim() === '1'`);
    await cdp.evaluate(`document.getElementById('tab-btn-cart').click()`);
    await cdp.waitFor(`!document.getElementById('tab-cart').hidden`);
    await cdp.evaluate(`document.getElementById('checkoutBtn').click()`);
    await cdp.waitFor(`document.getElementById('cartCountBadge').textContent.trim() === '0'`);

    await cdp.evaluate(`document.getElementById('tab-btn-orders').click()`);
    await cdp.waitFor(`Boolean(document.querySelector('[data-review-listing="${targetListingId}"]'))`);

    await cdp.evaluate(`(() => {
      const btn = document.querySelector('[data-review-listing="${targetListingId}"]');
      window.__inventoryReviewTrigger = btn;
      btn.focus();
      btn.click();
    })()`);
    await cdp.waitFor(`document.getElementById('reviewsModal').open === true`);

    const inventoryModalFocus = await cdp.evaluate(`document.activeElement?.id`);
    assert.equal(inventoryModalFocus, 'reviewRating', 'Write a Review from Inventory must focus the rating selector');

    await cdp.evaluate(`(() => {
      document.getElementById('reviewRating').value = '5';
      document.getElementById('reviewComment').value = 'Purchased and tested in-world — zero lag!';
      document.getElementById('reviewSubmitBtn').click();
    })()`);
    await cdp.waitFor(`document.querySelectorAll('#reviewsList .review-card').length === 3`);

    const verifiedState = await cdp.evaluate(`(() => {
      const firstCard = document.querySelector('#reviewsList .review-card');
      const catalogBtn = document.querySelector('[data-reviews="${targetListingId}"]');
      return {
        firstCardText: firstCard.textContent,
        catalogBtnText: catalogBtn?.textContent.trim(),
      };
    })()`);
    assert.ok(verifiedState.firstCardText.includes('Verified Purchase'));
    assert.ok(verifiedState.firstCardText.includes('Purchased and tested in-world'));
    assert.equal(verifiedState.catalogBtnText, '★ 4.33 (3)');

    // 8. Responsive check at 480px and 320px viewports while #reviewsModal is open
    for (const width of [480, 320]) {
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width,
        height: 800,
        deviceScaleFactor: 1,
        mobile: true,
      });
      const overflow = await cdp.evaluate(`(() => {
        const card = document.querySelector('#reviewsModal .modal-card');
        const rect = card.getBoundingClientRect();
        return {
          docScrollWidth: document.documentElement.scrollWidth,
          cardRight: Math.round(rect.right),
          cardScrollWidth: card.scrollWidth,
          cardClientWidth: card.clientWidth,
        };
      })()`);
      assert.ok(
        overflow.cardRight <= width + 1,
        `Expected modal card right (${overflow.cardRight}) <= viewport width (${width})`,
      );
      assert.ok(
        overflow.cardScrollWidth <= overflow.cardClientWidth + 1,
        `Expected no horizontal overflow inside modal card at ${width}px`,
      );
    }

    // Close modal and verify focus returns to the Inventory "Write a Review" button
    await cdp.evaluate(`(() => {
      document.getElementById('reviewsModal').addEventListener('close', () => {
        window.__reviewsCloseCount += 1;
      }, { once: true });
      document.getElementById('closeReviewsBtn').click();
    })()`);
    await cdp.waitFor(`document.getElementById('reviewsModal').open === false && window.__reviewsCloseCount === 2`);
    const restoredToInventoryBtn = await cdp.evaluate(
      `document.activeElement === window.__inventoryReviewTrigger`,
    );
    assert.equal(restoredToInventoryBtn, true, 'Closing modal must restore focus to Write a Review button');
  } finally {
    await chrome.cleanup();
    await new Promise((resolve) => server.close(resolve));
  }
});

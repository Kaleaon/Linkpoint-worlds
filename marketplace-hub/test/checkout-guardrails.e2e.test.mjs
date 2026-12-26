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
  const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'linkpoint-checkout-e2e-'));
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
      try {
        process.kill(-proc.pid, 'SIGKILL');
      } catch {
        // Already exited
      }
      fs.rmSync(userDataDir, { recursive: true, force: true });
    },
  };
}

test('Storefront E2E: empty cart guard, FREE pricing, freebie claim/duplicate guards, and structured checkout error routing', async (t) => {
  const chromeBin = findChromeBinary();
  if (!chromeBin) {
    t.skip('No headless Chrome/Chromium binary available in this environment');
    return;
  }

  const { server, hub } = createHubServer();
  const freebie = hub.catalogService.searchListings({ freeOnly: true })[0];
  const paidListing = hub.catalogService.searchListings().find((l) => l.priceCents > 0);
  assert.ok(freebie && paidListing, 'Expected seeded freebie and paid listing');

  let checkoutRequestCount = 0;
  server.on('request', (req) => {
    if (req.url === '/api/checkout' && req.method === 'POST') {
      checkoutRequestCount += 1;
    }
  });

  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const baseUrl = `http://127.0.0.1:${port}/`;

  let browser;
  try {
    browser = await launchHeadlessChrome(chromeBin);
    const { cdp } = browser;

    await cdp.send('Page.navigate', { url: baseUrl });
    await cdp.waitFor('document.querySelectorAll("#catalogGrid .listing-card").length > 0');

    // 1. Empty cart disables #checkoutBtn and hides .security-banner and #paymentMethodField
    await cdp.evaluate('document.getElementById("tab-btn-cart").click()');
    const emptyState = await cdp.evaluate(`(() => {
      const btn = document.getElementById('checkoutBtn');
      const banner = document.getElementById('paymentSecurityBanner');
      const pm = document.getElementById('paymentMethodField');
      btn.click();
      return {
        disabled: btn.disabled,
        bannerHidden: banner.classList.contains('hidden'),
        pmHidden: pm.classList.contains('hidden'),
      };
    })()`);
    assert.equal(emptyState.disabled, true);
    assert.equal(emptyState.bannerHidden, true);
    assert.equal(emptyState.pmHidden, true);
    assert.equal(checkoutRequestCount, 0, 'Clicking disabled empty-cart checkout button must not call /api/checkout');

    // 2. Developer Inspector checkout on empty cart shows Cart Empty (not Payment Declined)
    await cdp.evaluate('document.getElementById("devInspectorToggle").click()');
    await cdp.waitFor('!document.getElementById("devInspectorDrawer").classList.contains("hidden")');
    await cdp.evaluate('document.getElementById("devTestCheckoutBtn").click()');
    await cdp.waitFor('!document.getElementById("devCheckoutResult").classList.contains("hidden")');
    const emptyDevErr = await cdp.evaluate(`(() => ({
      badge: document.querySelector('#devCheckoutResult .badge')?.textContent?.trim(),
      text: document.getElementById('devCheckoutResult').textContent,
    }))()`);
    assert.equal(emptyDevErr.badge, 'Cart Empty');
    assert.equal(emptyDevErr.text.includes('Payment Declined'), false);

    // 3. Try-On modal and Gift modal show FREE for $0 listing
    await cdp.evaluate('document.getElementById("tab-btn-catalog").click()');
    await cdp.evaluate(`document.querySelector('button[data-demo="${freebie.listingId}"]').click()`);
    await cdp.waitFor('document.getElementById("demoModal").open === true');
    const demoPriceText = await cdp.evaluate('document.getElementById("demoItemDetails").textContent');
    assert.ok(demoPriceText.includes('Price: FREE'), `Expected "Price: FREE" in Try-On modal, got: ${demoPriceText}`);
    assert.equal(demoPriceText.includes('$0.00'), false);
    await cdp.evaluate('document.getElementById("closeDemoBtn").click()');
    await cdp.waitFor('document.getElementById("demoModal").open === false');

    await cdp.evaluate(`document.querySelector('button[data-gift="${freebie.listingId}"]').click()`);
    await cdp.waitFor('!document.getElementById("giftModal").classList.contains("hidden")');
    const giftSummary = await cdp.evaluate('document.getElementById("giftModalItemSummary").textContent');
    assert.ok(giftSummary.includes('(FREE)'), `Expected "(FREE)" in Gift modal, got: ${giftSummary}`);
    assert.equal(giftSummary.includes('$0.00'), false);

    // 4. Adding a freebie gift twice for the same recipient shows informative notice and does not duplicate
    await cdp.evaluate('document.querySelector("#giftForm button[type=submit]").click()');
    await cdp.waitFor('document.getElementById("cartCountBadge").textContent === "1"');
    await cdp.evaluate(`document.querySelector('button[data-gift="${freebie.listingId}"]').click()`);
    await cdp.waitFor('!document.getElementById("giftModal").classList.contains("hidden")');
    await cdp.evaluate('document.querySelector("#giftForm button[type=submit]").click()');
    const dupGiftState = await cdp.evaluate(`(() => ({
      cartCount: document.getElementById('cartCountBadge').textContent,
      toast: document.getElementById('toast').textContent,
    }))()`);
    assert.equal(dupGiftState.cartCount, '1', 'Duplicate freebie gift must not create a second cart item');
    assert.match(dupGiftState.toast, /already in your cart/i);

    // Remove the gift so we can test self-claim flow cleanly
    await cdp.evaluate('document.getElementById("tab-btn-cart").click()');
    await cdp.evaluate('document.querySelector("#cartItemsList button[data-remove-cart]").click()');
    await cdp.waitFor('document.getElementById("cartCountBadge").textContent === "0"');

    // 5. Add freebie for self: catalog shows In Cart, cart shows FREE totals, Claim Free Items, hidden security banner
    await cdp.evaluate('document.getElementById("tab-btn-catalog").click()');
    await cdp.evaluate(`document.querySelector('button[data-add="${freebie.listingId}"]').click()`);
    await cdp.waitFor('document.getElementById("cartCountBadge").textContent === "1"');

    const inCartCard = await cdp.evaluate(`(() => {
      const addBtn = document.querySelector('button[data-add="${freebie.listingId}"]');
      const giftBtn = document.querySelector('button[data-gift="${freebie.listingId}"]');
      return {
        addDisabled: addBtn.disabled,
        addText: addBtn.textContent.trim(),
        giftDisabled: giftBtn.disabled,
      };
    })()`);
    assert.equal(inCartCard.addDisabled, true);
    assert.equal(inCartCard.addText, 'In Cart');
    assert.equal(inCartCard.giftDisabled, false);

    await cdp.evaluate('document.getElementById("tab-btn-cart").click()');
    const freeCartState = await cdp.evaluate(`(() => ({
      totalsText: document.getElementById('checkoutTotals').textContent,
      btnText: document.getElementById('checkoutBtn').textContent.trim(),
      btnDisabled: document.getElementById('checkoutBtn').disabled,
      bannerHidden: document.getElementById('paymentSecurityBanner').classList.contains('hidden'),
      pmHidden: document.getElementById('paymentMethodField').classList.contains('hidden'),
    }))()`);
    assert.ok(freeCartState.totalsText.includes('FREE'), `Expected FREE in totals: ${freeCartState.totalsText}`);
    assert.equal(freeCartState.totalsText.includes('$0.00'), false);
    assert.equal(freeCartState.btnText, 'Claim Free Items');
    assert.equal(freeCartState.btnDisabled, false);
    assert.equal(freeCartState.bannerHidden, true);
    assert.equal(freeCartState.pmHidden, true);

    // 6. Claim the freebie -> catalog shows Claimed badge, disabled self-add, active Gift button
    await cdp.evaluate('document.getElementById("checkoutBtn").click()');
    await cdp.waitFor('document.getElementById("cartCountBadge").textContent === "0"');
    await cdp.evaluate('document.getElementById("tab-btn-catalog").click()');
    await cdp.waitFor(`document.querySelector('button[data-add="${freebie.listingId}"]')?.textContent?.trim() === 'Claimed'`);
    const claimedCard = await cdp.evaluate(`(() => {
      const addBtn = document.querySelector('button[data-add="${freebie.listingId}"]');
      const giftBtn = document.querySelector('button[data-gift="${freebie.listingId}"]');
      const card = addBtn.closest('.listing-card');
      const badges = [...card.querySelectorAll('.badge')].map((b) => b.textContent.trim());
      return {
        addDisabled: addBtn.disabled,
        addText: addBtn.textContent.trim(),
        giftDisabled: giftBtn.disabled,
        hasClaimedBadge: badges.includes('Claimed'),
      };
    })()`);
    assert.equal(claimedCard.addDisabled, true);
    assert.equal(claimedCard.addText, 'Claimed');
    assert.equal(claimedCard.giftDisabled, false);
    assert.equal(claimedCard.hasClaimedBadge, true);

    // 7. Mixed cart (paid item + already-claimed freebie injected server-side) -> FREEBIE_ALREADY_CLAIMED shows Already Claimed + recovery button without did:key or listingId
    const buyerDid = await cdp.evaluate('document.getElementById("devSessionDid").textContent.trim()');
    hub.checkoutService.addToCart({ buyerDid, listingId: paidListing.listingId });
    hub.checkoutService.addToCart({ buyerDid, listingId: freebie.listingId });

    await cdp.evaluate('document.getElementById("tab-btn-cart").click()');
    await cdp.waitFor('document.getElementById("cartCountBadge").textContent === "2"');
    const paidBannerVisible = await cdp.evaluate(
      '!document.getElementById("paymentSecurityBanner").classList.contains("hidden")',
    );
    assert.equal(paidBannerVisible, true, 'Payment security banner should be visible for paid/mixed carts');

    await cdp.evaluate('document.getElementById("checkoutBtn").click()');
    await cdp.waitFor(
      'document.querySelector("#checkoutResult .badge")?.textContent?.trim() === "Already Claimed" && document.getElementById("srAlertRegion").textContent.trim().length > 0',
    );
    const conflictResult = await cdp.evaluate(`(() => ({
      badge: document.querySelector('#checkoutResult .badge')?.textContent?.trim(),
      body: document.getElementById('checkoutResult').textContent,
      alertText: document.getElementById('srAlertRegion').textContent,
      hasRecoveryBtn: Boolean(document.querySelector('#checkoutResult button[data-recovery-remove]')),
    }))()`);
    assert.equal(conflictResult.badge, 'Already Claimed');
    assert.ok(conflictResult.body.includes(freebie.title));
    assert.equal(conflictResult.body.includes('did:key'), false);
    assert.equal(conflictResult.body.includes(freebie.listingId), false);
    assert.equal(conflictResult.alertText.includes('did:key'), false);
    assert.equal(conflictResult.hasRecoveryBtn, true);

    // Click recovery button to remove the conflicting freebie
    await cdp.evaluate('document.querySelector("#checkoutResult button[data-recovery-remove]").click()');
    await cdp.waitFor('document.getElementById("cartCountBadge").textContent === "1"');

    // 8. Test declined payment token in Developer Inspector -> renders Payment Declined
    await cdp.evaluate(`(() => {
      const sel = document.getElementById('devPaymentTokenSelect');
      sel.value = 'pm_tok_decline_0002';
      document.getElementById('devTestCheckoutBtn').click();
    })()`);
    await cdp.waitFor(
      'document.querySelector("#devCheckoutResult .badge")?.textContent?.trim() === "Payment Declined" && /^Payment declined:/i.test(document.getElementById("srAlertRegion").textContent.trim())',
    );
    const declinedResult = await cdp.evaluate(`(() => ({
      badge: document.querySelector('#devCheckoutResult .badge')?.textContent?.trim(),
      alertText: document.getElementById('srAlertRegion').textContent,
    }))()`);
    assert.equal(declinedResult.badge, 'Payment Declined');
    assert.match(declinedResult.alertText, /^Payment declined:/i);
  } finally {
    if (browser) {
      await browser.cleanup();
    }
    await new Promise((resolve) => server.close(resolve));
  }
});

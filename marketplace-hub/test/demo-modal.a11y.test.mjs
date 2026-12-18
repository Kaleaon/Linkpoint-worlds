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
  const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'linkpoint-a11y-chrome-'));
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

test('Demo modal native <dialog> accessibility: dialog name, focus lifecycle, Escape, canvas alt text, and reduced motion', async (t) => {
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
    await cdp.waitFor(`Boolean(document.querySelector('[data-demo]'))`);

    // 1. Verify native <dialog> starts closed and hidden without .hidden class
    const initialDialogState = await cdp.evaluate(`(() => {
      const modal = document.getElementById('demoModal');
      return {
        tagName: modal.tagName,
        open: modal.open,
        display: getComputedStyle(modal).display,
        ariaLabelledby: modal.getAttribute('aria-labelledby'),
        ariaDescribedby: modal.getAttribute('aria-describedby'),
      };
    })()`);
    assert.equal(initialDialogState.tagName, 'DIALOG');
    assert.equal(initialDialogState.open, false);
    assert.equal(initialDialogState.display, 'none');
    assert.equal(initialDialogState.ariaLabelledby, 'demoModalTitle');
    assert.equal(initialDialogState.ariaDescribedby, 'demoModalMeta');

    // 2. Open modal from the first catalog demo trigger and verify focus entry
    await cdp.evaluate(`(() => {
      const btn = document.querySelector('[data-demo]');
      window.__firstDemoOpener = btn;
      btn.focus();
      btn.click();
    })()`);
    await cdp.waitFor(`document.getElementById('demoModal').open === true`);

    const openState = await cdp.evaluate(`(() => {
      const modal = document.getElementById('demoModal');
      const title = document.getElementById('demoModalTitle').textContent.trim();
      const meta = document.getElementById('demoModalMeta').textContent.trim();
      const canvas = document.getElementById('demoCanvas');
      const toggleBtn = document.getElementById('toggleDemoAnimBtn');
      return {
        activeElementId: document.activeElement?.id,
        display: getComputedStyle(modal).display,
        title,
        meta,
        canvasRole: canvas.getAttribute('role'),
        canvasAriaLabel: canvas.getAttribute('aria-label'),
        canvasFallbackText: canvas.textContent.trim(),
        togglePressed: toggleBtn.getAttribute('aria-pressed'),
        toggleText: toggleBtn.textContent.trim(),
      };
    })()`);

    assert.equal(openState.activeElementId, 'closeDemoBtn');
    assert.equal(openState.display, 'grid');
    assert.ok(openState.title.startsWith('RAM Try-On Demo — '));
    assert.ok(openState.meta.length > 0);
    assert.equal(openState.canvasRole, 'img');
    assert.ok(openState.canvasAriaLabel.includes('Interactive 3D wireframe preview of '));
    assert.ok(openState.canvasFallbackText.includes('Interactive 3D wireframe preview of '));
    assert.equal(openState.togglePressed, 'false');
    assert.equal(openState.toggleText, 'Pause animation');

    // 3. Verify zero aria-dialog-name issues in Chrome's Accessibility tree
    const axTree = await cdp.send('Accessibility.getFullAXTree');
    const dialogAxNode = axTree.nodes.find((n) => n.role?.value === 'dialog');
    assert.ok(dialogAxNode, 'Expected an accessibility node with role "dialog"');
    assert.equal(
      dialogAxNode.name?.value,
      openState.title,
      'Dialog must expose non-empty accessible name via aria-labelledby (no aria-dialog-name violation)',
    );

    const canvasAxNode = axTree.nodes.find(
      (n) => (n.role?.value === 'image' || n.role?.value === 'img') && n.name?.value === openState.canvasAriaLabel,
    );
    assert.ok(canvasAxNode, 'Canvas must expose role="img" and accessible name in accessibility tree');

    // 4. Verify Pause / Resume animation button stops and resumes canvas updates
    await cdp.evaluate(`document.getElementById('toggleDemoAnimBtn').click()`);
    const pausedState = await cdp.evaluate(`(() => {
      const btn = document.getElementById('toggleDemoAnimBtn');
      return {
        pressed: btn.getAttribute('aria-pressed'),
        text: btn.textContent.trim(),
        frame1: document.getElementById('demoCanvas').toDataURL(),
      };
    })()`);
    assert.equal(pausedState.pressed, 'true');
    assert.equal(pausedState.text, 'Resume animation');

    await new Promise((r) => setTimeout(r, 150));
    const frame2Paused = await cdp.evaluate(`document.getElementById('demoCanvas').toDataURL()`);
    assert.equal(frame2Paused, pausedState.frame1, 'Canvas should not animate while paused');

    await cdp.evaluate(`document.getElementById('toggleDemoAnimBtn').click()`);
    const resumedState = await cdp.evaluate(`(() => {
      const btn = document.getElementById('toggleDemoAnimBtn');
      return {
        pressed: btn.getAttribute('aria-pressed'),
        text: btn.textContent.trim(),
      };
    })()`);
    assert.equal(resumedState.pressed, 'false');
    assert.equal(resumedState.text, 'Pause animation');

    // 5. Verify Escape dismissal and focus return to opener
    await cdp.evaluate(`(() => {
      window.__modalCloseCount = (window.__modalCloseCount || 0);
      document.getElementById('demoModal').addEventListener('close', () => {
        window.__modalCloseCount += 1;
      }, { once: true });
    })()`);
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
    await cdp.waitFor(`document.getElementById('demoModal').open === false && window.__modalCloseCount === 1`);

    const restoredToOpener = await cdp.evaluate(`document.activeElement === window.__firstDemoOpener`);
    assert.equal(restoredToOpener, true, 'Escape dismissal must restore focus to the opener button');

    // 6. Verify detached opener fallback to #searchQuery
    await cdp.evaluate(`(() => {
      window.__firstDemoOpener.click();
    })()`);
    await cdp.waitFor(`document.getElementById('demoModal').open === true`);
    await cdp.evaluate(`(() => {
      window.__firstDemoOpener.remove();
      document.getElementById('demoModal').addEventListener('close', () => {
        window.__modalCloseCount += 1;
      }, { once: true });
    })()`);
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
    await cdp.waitFor(`document.getElementById('demoModal').open === false && window.__modalCloseCount === 2`);

    const fallbackFocusId = await cdp.evaluate(`document.activeElement?.id`);
    assert.equal(fallbackFocusId, 'searchQuery', 'Detached opener must fall back to #searchQuery');

    // 7. Verify prefers-reduced-motion: reduce renders one static frame and starts paused
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'prefers-reduced-motion', value: 'reduce' }],
    });
    await cdp.evaluate(`(() => {
      const btn = document.querySelector('[data-demo]');
      window.__secondDemoOpener = btn;
      btn.click();
    })()`);
    await cdp.waitFor(`document.getElementById('demoModal').open === true`);

    const reducedMotionState = await cdp.evaluate(`(() => {
      const btn = document.getElementById('toggleDemoAnimBtn');
      const canvas = document.getElementById('demoCanvas');
      const ctx = canvas.getContext('2d');
      const pixels = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
      let nonBackgroundPixels = 0;
      for (let i = 0; i < pixels.length; i += 4) {
        if (pixels[i] !== 2 || pixels[i + 1] !== 6 || pixels[i + 2] !== 23) {
          nonBackgroundPixels++;
        }
      }
      return {
        matchesReducedMotion: window.matchMedia('(prefers-reduced-motion: reduce)').matches,
        pressed: btn.getAttribute('aria-pressed'),
        text: btn.textContent.trim(),
        nonBackgroundPixels,
        frame1: canvas.toDataURL(),
      };
    })()`);
    assert.equal(reducedMotionState.matchesReducedMotion, true);
    assert.equal(reducedMotionState.pressed, 'true');
    assert.equal(reducedMotionState.text, 'Resume animation');
    assert.ok(reducedMotionState.nonBackgroundPixels > 100, 'Static preview frame must be rendered');

    await new Promise((r) => setTimeout(r, 150));
    const frame2Reduced = await cdp.evaluate(`document.getElementById('demoCanvas').toDataURL()`);
    assert.equal(frame2Reduced, reducedMotionState.frame1, 'Canvas must remain static under prefers-reduced-motion');

    // 8. Verify #demoBuyNowBtn closes modal, switches to Cart tab, and skips restoring focus to hidden catalog trigger
    await cdp.evaluate(`document.getElementById('demoBuyNowBtn').click()`);
    await cdp.waitFor(`document.getElementById('demoModal').open === false && document.getElementById('tab-cart').classList.contains('active')`);

    const buyNowFocusState = await cdp.evaluate(`(() => ({
      activeIsHiddenOpener: document.activeElement === window.__secondDemoOpener,
      cartActive: document.getElementById('tab-cart').classList.contains('active'),
    }))()`);
    assert.equal(buyNowFocusState.cartActive, true);
    assert.equal(buyNowFocusState.activeIsHiddenOpener, false);
  } finally {
    try {
      await chrome.cleanup();
    } finally {
      server.closeAllConnections?.();
      await new Promise((resolve) => server.close(resolve));
    }
  }
});

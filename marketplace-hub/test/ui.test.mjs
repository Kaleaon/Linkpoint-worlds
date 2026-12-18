import test from 'node:test';
import assert from 'node:assert/strict';
import { createHubServer } from '../src/server.mjs';

test('Web UI static contract: role-scoped storefront defaults, empty creator inputs, and collapsed Developer Inspector', async () => {
  const { server } = createHubServer();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const base = `http://127.0.0.1:${port}`;

  try {
    const res = await fetch(`${base}/`);
    assert.equal(res.status, 200);
    const html = await res.text();

    // Split out the hidden Developer Inspector drawer to verify default storefront markup stays jargon-free
    const drawerStart = html.indexOf('<aside id="devInspectorDrawer"');
    const drawerEnd = html.indexOf('</aside>', drawerStart);
    assert.ok(drawerStart > 0 && drawerEnd > drawerStart, 'Expected collapsible Developer Inspector aside');

    const devDrawerHtml = html.slice(drawerStart, drawerEnd + '</aside>'.length);
    const defaultStorefrontHtml = html.slice(0, drawerStart) + html.slice(drawerEnd + '</aside>'.length);

    // Developer Inspector must be hidden by default
    assert.match(devDrawerHtml, /id="devInspectorDrawer"[^>]*class="[^"]*\bhidden\b/);
    assert.match(devDrawerHtml, /aria-hidden="true"/);

    // Role switcher and role-scoped tabs exist
    assert.match(defaultStorefrontHtml, /id="roleBuyerBtn"[^>]*>Buyer Storefront</);
    assert.match(defaultStorefrontHtml, /id="roleCreatorBtn"[^>]*>Creator Studio</);
    assert.match(defaultStorefrontHtml, /id="buyerTabs"/);
    assert.match(defaultStorefrontHtml, /<nav[^>]*class="[^"]*\bhidden\b[^"]*"[^>]*id="creatorTabs"/);

    // No protocol jargon or test payment tokens in default storefront HTML
    for (const forbidden of ['did:key', 'BLAKE3', 'pm_tok_', 'iroh-blobs', 'Signed CRL', 'RAM-ONLY', 'Active Buyer DID', 'Authenticated Session DID', 'Fast-Forward Escrow', 'Operator Only']) {
      assert.equal(
        defaultStorefrontHtml.includes(forbidden),
        false,
        `Default storefront HTML should not contain "${forbidden}"`,
      );
    }

    // Creator Studio publish inputs start empty with placeholders
    assert.match(defaultStorefrontHtml, /id="pubTitle"[^>]*value=""[^>]*placeholder=/);
    assert.match(defaultStorefrontHtml, /id="pubPrice"[^>]*value=""[^>]*placeholder=/);
    assert.match(defaultStorefrontHtml, /id="pubDesc"[^>]*placeholder=[^>]*><\/textarea>/);

    // Gift recipient modal exists
    assert.match(defaultStorefrontHtml, /id="giftModal"/);
    assert.match(defaultStorefrontHtml, /id="giftRecipientSelect"/);

    // Footer toggle exists
    assert.match(defaultStorefrontHtml, /id="devInspectorToggle"/);

    // Developer Inspector contains expected protocol/test tools
    assert.match(devDrawerHtml, /id="creatorNodeToggles"/);
    assert.match(devDrawerHtml, /id="devPaymentTokenSelect"/);
    assert.match(devDrawerHtml, /id="runPayoutBtn"/);
    assert.match(devDrawerHtml, /id="verifyLicenseSelect"/);
    assert.match(devDrawerHtml, /id="crlRawJson"/);
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});

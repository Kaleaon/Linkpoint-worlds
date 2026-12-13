const state = {
  bootstrap: null,
  listings: [],
  cart: { items: [], totalCents: 0 },
  inventory: [],
  orders: [],
  crl: null,
  demoAnimId: null,
  activeDemoListingId: null,
};

const fmtUsd = (cents) => `$${(cents / 100).toFixed(2)}`;
const shortDid = (did) => (did ? `${did.slice(0, 16)}…${did.slice(-8)}` : '—');

async function api(path, options = {}) {
  const res = await fetch(path, {
    headers: { 'Content-Type': 'application/json', ...(options.headers || {}) },
    ...options,
  });
  const data = await res.json();
  if (!res.ok) {
    throw new Error(data.error || `HTTP ${res.status}`);
  }
  return data;
}

function showToast(msg, isError = false) {
  const el = document.getElementById('toast');
  el.textContent = msg;
  el.style.borderColor = isError ? '#ef4444' : '#38bdf8';
  el.classList.remove('hidden');
  clearTimeout(el._timer);
  el._timer = setTimeout(() => el.classList.add('hidden'), 4200);
}

function switchTab(tabId) {
  document.querySelectorAll('.tab').forEach((t) => {
    t.classList.toggle('active', t.dataset.tab === tabId);
  });
  document.querySelectorAll('.panel').forEach((p) => {
    p.classList.toggle('active', p.id === `tab-${tabId}`);
  });
  if (tabId === 'cart') loadCart();
  if (tabId === 'orders') loadOrders();
  if (tabId === 'creator') loadCreatorPayouts();
  if (tabId === 'verifier') loadVerifierView();
}

async function init() {
  state.bootstrap = await api('/api/bootstrap');
  document.getElementById('activeBuyerDid').textContent = shortDid(state.bootstrap.actors.buyer.did);
  document.getElementById('crlHubDid').textContent = state.bootstrap.hubDid;

  // Populate storefront & creator selects
  const sfSelect = document.getElementById('filterStorefront');
  const pubSelect = document.getElementById('pubCreatorDid');
  const ledSelect = document.getElementById('ledgerCreatorSelect');
  for (const c of state.bootstrap.actors.creators) {
    sfSelect.insertAdjacentHTML('beforeend', `<option value="${c.slug}">${c.label}</option>`);
    pubSelect.insertAdjacentHTML('beforeend', `<option value="${c.did}">${c.label}</option>`);
    ledSelect.insertAdjacentHTML('beforeend', `<option value="${c.did}">${c.label}</option>`);
  }

  document.querySelectorAll('.tab').forEach((btn) => {
    btn.addEventListener('click', () => switchTab(btn.dataset.tab));
  });

  ['searchQuery', 'filterCategory', 'filterMaturity', 'filterStorefront', 'filterCopy', 'filterModify', 'filterTransfer', 'filterDemo'].forEach((id) => {
    document.getElementById(id).addEventListener('input', loadCatalog);
    document.getElementById(id).addEventListener('change', loadCatalog);
  });

  document.getElementById('checkoutBtn').addEventListener('click', handleCheckout);
  document.getElementById('closeDemoBtn').addEventListener('click', closeDemoModal);
  document.getElementById('demoBuyNowBtn').addEventListener('click', async () => {
    if (state.activeDemoListingId) {
      await addToCart(state.activeDemoListingId, null);
      closeDemoModal();
      switchTab('cart');
    }
  });
  document.getElementById('pubPrice').addEventListener('input', updateLiveFeePreview);
  document.getElementById('publishForm').addEventListener('submit', handlePublishListing);
  document.getElementById('ledgerCreatorSelect').addEventListener('change', loadCreatorPayouts);
  document.getElementById('runPayoutBtn').addEventListener('click', handleRunPayout);
  document.getElementById('runVerifyBtn').addEventListener('click', handleWorldVerify);

  updateLiveFeePreview();
  await Promise.all([loadCatalog(), loadCart(), loadOrders(), loadVerifierView()]);
}

async function loadCatalog() {
  const params = new URLSearchParams();
  const q = document.getElementById('searchQuery').value.trim();
  if (q) params.set('q', q);
  params.set('category', document.getElementById('filterCategory').value);
  params.set('maturityRating', document.getElementById('filterMaturity').value);
  const sf = document.getElementById('filterStorefront').value;
  if (sf) params.set('storefront', sf);
  if (document.getElementById('filterCopy').checked) params.set('copy', 'true');
  if (document.getElementById('filterModify').checked) params.set('modify', 'true');
  if (document.getElementById('filterTransfer').checked) params.set('transfer', 'true');
  if (document.getElementById('filterDemo').checked) params.set('demoOnly', 'true');

  const data = await api(`/api/listings?${params.toString()}`);
  state.listings = data.listings;
  const grid = document.getElementById('catalogGrid');
  if (!state.listings.length) {
    grid.innerHTML = `<div class="card muted">No creator-signed listings match your filters.</div>`;
    return;
  }

  grid.innerHTML = state.listings
    .map((l) => {
      const perms = [
        l.permissions.copy ? 'Copy' : 'No-Copy',
        l.permissions.modify ? 'Modify' : 'No-Mod',
        l.permissions.transfer ? 'Transfer' : 'No-Trans',
      ];
      const ratingText = l.averageRating ? `★ ${l.averageRating} (${l.reviewCount})` : 'No reviews yet';
      return `
        <article class="listing-card">
          <div>
            <div class="listing-header">
              <h3 class="listing-title">${l.title}</h3>
              <span class="price">${fmtUsd(l.priceCents)}</span>
            </div>
            <p class="muted">By <strong>${l.storefrontName}</strong> • ${l.category} • ${ratingText}</p>
            <p class="muted">${l.description}</p>
            <div class="tags" style="margin-top:8px;">
              <span class="badge">${l.maturityRating}</span>
              ${perms.map((p) => `<span class="badge purple">${p}</span>`).join('')}
              ${l.wasmScriptId ? `<span class="badge amber">Remote WASM</span>` : ''}
              <span class="badge green">DID Signed + Pinned</span>
            </div>
            <p class="muted" style="margin-top:8px;font-size:0.78rem;">
              BLAKE3: <code>${l.assetHash.slice(0, 18)}…</code>
            </p>
          </div>
          <div class="card-actions">
            ${l.demoEnabled ? `<button class="btn secondary" data-demo="${l.listingId}">Try-On RAM Demo</button>` : `<span class="muted">Demo disabled</span>`}
            <button class="btn primary" data-add="${l.listingId}">Add to Cart</button>
            <button class="btn" data-gift="${l.listingId}">Gift to Friend DID</button>
          </div>
        </article>
      `;
    })
    .join('');

  grid.querySelectorAll('[data-demo]').forEach((b) =>
    b.addEventListener('click', () => openDemoModal(b.dataset.demo)),
  );
  grid.querySelectorAll('[data-add]').forEach((b) =>
    b.addEventListener('click', () => addToCart(b.dataset.add, null)),
  );
  grid.querySelectorAll('[data-gift]').forEach((b) =>
    b.addEventListener('click', () => addToCart(b.dataset.gift, state.bootstrap.actors.friend.did)),
  );
}

async function openDemoModal(listingId) {
  try {
    const { session, stream } = await api('/api/demos/session', {
      method: 'POST',
      body: JSON.stringify({
        listingId,
        viewerDid: state.bootstrap.actors.buyer.did,
        ttlSeconds: 300,
      }),
    });
    const listing = state.listings.find((l) => l.listingId === listingId);
    state.activeDemoListingId = listingId;
    document.getElementById('demoModalTitle').textContent = `RAM Try-On Demo — ${listing?.title || listingId}`;
    document.getElementById('demoModalMeta').textContent = `Session ${session.sessionId} • Expires ${new Date(session.token.expiresAt).toLocaleTimeString()} • Cache-Control: no-store`;
    document.getElementById('demoWatermarkOverlay').textContent = stream.watermarkText;
    document.getElementById('demoTokenDetails').innerHTML = `
      <div><strong>Policy:</strong> <code>volatile-ram-only</code></div>
      <div><strong>Disk Save:</strong> <code>false</code> (Blocked)</div>
      <div><strong>Cipher:</strong> <code>${stream.encryptedStream.algorithm}</code></div>
      <div><strong>Ephemeral Key:</strong> <code>${stream.encryptedStream.ephemeralRamKeyBase64Url.slice(0, 14)}…</code></div>
    `;
    document.getElementById('demoModal').classList.remove('hidden');
    startDemoCanvas(listing?.previewMeshSpec?.accentColor || '#38bdf8');
  } catch (err) {
    showToast(err.message, true);
  }
}

function startDemoCanvas(accentColor) {
  const canvas = document.getElementById('demoCanvas');
  const ctx = canvas.getContext('2d');
  let angle = 0;
  cancelAnimationFrame(state.demoAnimId);

  function frame() {
    ctx.fillStyle = '#020617';
    ctx.fillRect(0, 0, canvas.width, canvas.height);

    // Draw subtle manifold horizon grid
    ctx.strokeStyle = 'rgba(56, 189, 248, 0.14)';
    ctx.lineWidth = 1;
    for (let x = 0; x < canvas.width; x += 32) {
      ctx.beginPath(); ctx.moveTo(x, 0); ctx.lineTo(x, canvas.height); ctx.stroke();
    }
    for (let y = 0; y < canvas.height; y += 32) {
      ctx.beginPath(); ctx.moveTo(0, y); ctx.lineTo(canvas.width, y); ctx.stroke();
    }

    // Draw rotating wireframe 3D wearable mesh preview
    const cx = canvas.width / 2;
    const cy = canvas.height / 2;
    ctx.strokeStyle = accentColor;
    ctx.lineWidth = 2;
    for (let i = 0; i < 6; i++) {
      const a = angle + (i * Math.PI) / 3;
      const rx = 95 * Math.cos(a);
      const ry = 54;
      ctx.beginPath();
      ctx.ellipse(cx, cy, Math.abs(rx) + 18, ry, 0, 0, Math.PI * 2);
      ctx.stroke();
    }
    ctx.beginPath();
    ctx.arc(cx, cy, 34, 0, Math.PI * 2);
    ctx.stroke();

    angle += 0.015;
    state.demoAnimId = requestAnimationFrame(frame);
  }
  frame();
}

function closeDemoModal() {
  cancelAnimationFrame(state.demoAnimId);
  document.getElementById('demoModal').classList.add('hidden');
}

async function addToCart(listingId, giftToDid) {
  try {
    const { cart } = await api('/api/cart/items', {
      method: 'POST',
      body: JSON.stringify({
        buyerDid: state.bootstrap.actors.buyer.did,
        listingId,
        giftToDid,
      }),
    });
    state.cart = cart;
    renderCart();
    showToast(giftToDid ? 'Added as Gift-to-DID item in cart!' : 'Added item to cart!');
  } catch (err) {
    showToast(err.message, true);
  }
}

async function loadCart() {
  const { cart } = await api(`/api/cart?buyerDid=${encodeURIComponent(state.bootstrap.actors.buyer.did)}`);
  state.cart = cart;
  renderCart();
}

function renderCart() {
  document.getElementById('cartCountBadge').textContent = String(state.cart.itemCount || 0);
  const listEl = document.getElementById('cartItemsList');
  const totalsEl = document.getElementById('checkoutTotals');
  if (!state.cart.items.length) {
    listEl.innerHTML = `<p class="muted">Your cart is empty. Browse the Marketplace Catalog to try a RAM demo or add items.</p>`;
    totalsEl.innerHTML = `<strong>Total: $0.00</strong>`;
    return;
  }

  listEl.innerHTML = state.cart.items
    .map(
      (i) => `
      <div class="status-card" style="margin-bottom:10px;">
        <div class="row-between">
          <div>
            <strong>${i.title}</strong>
            <div class="muted">${i.storefrontName} • Recipient: <code>${shortDid(i.recipientDid)}</code> ${i.giftToDid ? '<span class="badge purple">Gift-to-DID</span>' : ''}</div>
          </div>
          <div style="display:flex;align-items:center;gap:10px;">
            <span class="price">${fmtUsd(i.priceCents)}</span>
            <button class="btn danger" data-remove-cart="${i.cartItemId}">Remove</button>
          </div>
        </div>
      </div>
    `,
    )
    .join('');

  listEl.querySelectorAll('[data-remove-cart]').forEach((b) =>
    b.addEventListener('click', async () => {
      const { cart } = await api(
        `/api/cart/items/${b.dataset.removeCart}?buyerDid=${encodeURIComponent(state.bootstrap.actors.buyer.did)}`,
        { method: 'DELETE' },
      );
      state.cart = cart;
      renderCart();
    }),
  );

  const platformFees = state.cart.items.reduce((s, i) => s + i.feeBreakdown.platformFeeCents, 0);
  const procFees = state.cart.items.reduce((s, i) => s + i.feeBreakdown.processorFeeCents, 0);
  const creatorNet = state.cart.items.reduce((s, i) => s + i.feeBreakdown.creatorNetCents, 0);

  totalsEl.innerHTML = `
    <div class="row-between"><span>Items (${state.cart.itemCount})</span><strong>${fmtUsd(state.cart.totalCents)}</strong></div>
    <div class="row-between muted"><span>Hub Commission (10%)</span><span>${fmtUsd(platformFees)}</span></div>
    <div class="row-between muted"><span>Delegated Processor Fee</span><span>${fmtUsd(procFees)}</span></div>
    <div class="row-between muted"><span>Creator Net (7d Escrow)</span><span>${fmtUsd(creatorNet)}</span></div>
  `;
}

async function handleCheckout() {
  const token = document.getElementById('paymentTokenSelect').value;
  const resultBox = document.getElementById('checkoutResult');
  try {
    const data = await api('/api/checkout', {
      method: 'POST',
      body: JSON.stringify({
        buyerDid: state.bootstrap.actors.buyer.did,
        paymentMethodToken: token,
      }),
    });
    resultBox.classList.remove('hidden');
    resultBox.innerHTML = `
      <div class="badge green">Payment Settled (${data.settlement.settlementRef})</div>
      <p class="muted" style="margin-top:8px;">Atomically minted <strong>${data.licenses.length}</strong> Ed25519-signed DID License Receipt(s):</p>
      <pre class="code-block">${JSON.stringify(data.licenses[0].receipt, null, 2)}</pre>
    `;
    showToast(`Order ${data.order.orderId} settled and DID licenses minted!`);
    await Promise.all([loadCart(), loadOrders(), loadVerifierView()]);
  } catch (err) {
    resultBox.classList.remove('hidden');
    resultBox.innerHTML = `<div class="badge red">Checkout Declined — Atomic Rollback</div><p class="muted">${err.message}. Zero DID licenses were minted.</p>`;
    showToast(err.message, true);
  }
}

async function loadOrders() {
  const data = await api(`/api/orders?buyerDid=${encodeURIComponent(state.bootstrap.actors.buyer.did)}`);
  state.orders = data.orders;
  state.inventory = data.inventory;

  // Render creator node online/offline toggles
  const bootstrapFresh = await api('/api/bootstrap');
  const toggleEl = document.getElementById('creatorNodeToggles');
  toggleEl.innerHTML = bootstrapFresh.storefronts
    .map(
      (sf) => `
      <button class="btn" data-toggle-node="${sf.creatorDid}" data-online="${sf.creatorNodeOnline}">
        <span class="dot ${sf.creatorNodeOnline ? 'online' : 'offline'}"></span>
        ${sf.name} Node: <strong>${sf.creatorNodeOnline ? 'ONLINE' : 'OFFLINE'}</strong>
      </button>
    `,
    )
    .join('');

  toggleEl.querySelectorAll('[data-toggle-node]').forEach((b) =>
    b.addEventListener('click', async () => {
      const nextOnline = b.dataset.online !== 'true';
      await api('/api/creators/node-status', {
        method: 'POST',
        body: JSON.stringify({ creatorDid: b.dataset.toggleNode, online: nextOnline }),
      });
      showToast(`Creator node switched ${nextOnline ? 'ONLINE' : 'OFFLINE'}`);
      await loadOrders();
    }),
  );

  const listEl = document.getElementById('inventoryList');
  if (!state.inventory.length) {
    listEl.innerHTML = `<div class="card muted">No purchased DID licenses yet. Complete checkout in Tab 2 to test redelivery and refunds.</div>`;
    return;
  }

  listEl.innerHTML = state.inventory
    .map(
      (lic) => `
      <div class="card">
        <div class="row-between">
          <div>
            <h3 style="margin:0;">${lic.listingTitle}
              <span class="badge ${lic.revoked ? 'red' : 'green'}">${lic.revoked ? 'REVOKED (REFUNDED)' : 'ACTIVE DID LICENSE'}</span>
              ${lic.isGift ? '<span class="badge purple">GIFT</span>' : ''}
            </h3>
            <p class="muted">
              License: <code>${lic.licenseId}</code> • Order: <code>${lic.orderId}</code> •
              Owner DID: <code>${shortDid(lic.buyerDid)}</code> •
              Creator Node: <strong>${lic.creatorNodeOnline ? 'Online' : 'Offline (Hub Mirror Active)'}</strong>
            </p>
          </div>
          <div class="card-actions">
            <button class="btn primary" data-redeliver="${lic.licenseId}">Self-Service Redelivery</button>
            ${!lic.revoked ? `<button class="btn danger" data-refund="${lic.licenseId}">Request Refund (Escrow)</button>` : ''}
          </div>
        </div>
        <details style="margin-top:10px;">
          <summary>View Signed DID License Receipt (<code>linkpoint.worlds/license/v1</code>)</summary>
          <pre class="code-block">${JSON.stringify(lic.receipt, null, 2)}</pre>
        </details>
      </div>
    `,
    )
    .join('');

  listEl.querySelectorAll('[data-redeliver]').forEach((b) =>
    b.addEventListener('click', () => handleRedelivery(b.dataset.redeliver)),
  );
  listEl.querySelectorAll('[data-refund]').forEach((b) =>
    b.addEventListener('click', () => handleRefund(b.dataset.refund)),
  );
}

async function handleRedelivery(licenseId) {
  const out = document.getElementById('redeliveryOutput');
  try {
    const res = await api(`/api/licenses/${licenseId}/redeliver`, {
      method: 'POST',
      body: JSON.stringify({ requesterDid: state.bootstrap.actors.buyer.did }),
    });
    out.classList.remove('hidden');
    out.innerHTML = `
      <div class="badge green">Encrypted Stream Delivered from Pinned Mirror</div>
      <h3 style="margin:8px 0 4px;">${res.listingTitle} (Redelivery #${res.redeliveryCount})</h3>
      <p class="muted">Source: <strong>${res.servedFrom}</strong> • Cipher: <code>${res.encryptedStream.algorithm}</code> • BLAKE3: <code>${res.encryptedStream.blake3Hash.slice(0, 24)}…</code> • Size: ${res.encryptedStream.sizeBytes} bytes</p>
    `;
    showToast(`Redelivered encrypted asset from ${res.servedFrom}`);
    await loadOrders();
  } catch (err) {
    out.classList.remove('hidden');
    out.innerHTML = `<div class="badge red">Redelivery Blocked</div><p class="muted">${err.message}</p>`;
    showToast(err.message, true);
  }
}

async function handleRefund(licenseId) {
  try {
    const res = await api(`/api/licenses/${licenseId}/refund`, {
      method: 'POST',
      body: JSON.stringify({
        requesterDid: state.bootstrap.actors.buyer.did,
        reason: 'refund',
        notes: 'Remote WASM script failure during escrow window',
      }),
    });
    showToast(`Refund ${res.refund.refundId} processed — CRL updated to v${res.revocationList.version}`);
    await Promise.all([loadOrders(), loadVerifierView(), loadCreatorPayouts()]);
  } catch (err) {
    showToast(err.message, true);
  }
}

function updateLiveFeePreview() {
  const cents = Math.round(Number(document.getElementById('pubPrice').value || 0) * 100);
  const platformFee = Math.round(cents * 0.1);
  const procFee = Math.round(cents * 0.029) + 30;
  const net = Math.max(0, cents - platformFee - procFee);
  document.getElementById('liveFeeSplit').innerHTML = `
    <strong>Published Fee Split Preview:</strong>
    Gross ${fmtUsd(cents)} → Hub Fee (10%): ${fmtUsd(platformFee)} • Processor (2.9%+$0.30): ${fmtUsd(procFee)} •
    <strong>Creator Net: ${fmtUsd(net)}</strong>
  `;
}

async function handlePublishListing(e) {
  e.preventDefault();
  try {
    const priceCents = Math.round(Number(document.getElementById('pubPrice').value) * 100);
    const { listing } = await api('/api/listings', {
      method: 'POST',
      body: JSON.stringify({
        signWithSandboxCreatorDid: document.getElementById('pubCreatorDid').value,
        title: document.getElementById('pubTitle').value,
        description: document.getElementById('pubDesc').value,
        category: document.getElementById('pubCategory').value,
        maturityRating: document.getElementById('pubMaturity').value,
        priceCents,
        permissions: {
          copy: document.getElementById('pubCopy').checked,
          modify: document.getElementById('pubModify').checked,
          transfer: document.getElementById('pubTransfer').checked,
        },
        demoEnabled: document.getElementById('pubDemo').checked,
      }),
    });
    showToast(`Published '${listing.title}' with Ed25519 provenance & pinned BLAKE3 blob!`);
    await loadCatalog();
  } catch (err) {
    showToast(err.message, true);
  }
}

async function loadCreatorPayouts() {
  const creatorDid = document.getElementById('ledgerCreatorSelect').value;
  if (!creatorDid) return;
  const summary = await api(`/api/creators/payouts?creatorDid=${encodeURIComponent(creatorDid)}`);
  document.getElementById('feeScheduleBox').innerHTML = `
    <strong>Commission Schedule (${summary.schedule.version}):</strong> ${summary.schedule.description}<br/>
    <span class="muted">Connected Processor Account: <code>${summary.connectedAccount.processorAccountId}</code> (${summary.connectedAccount.kycStatus} • ${summary.connectedAccount.taxFormDelegated})</span>
  `;
  document.getElementById('creatorBalances').innerHTML = `
    <div class="kpi"><div class="label">Escrow Held (7d Window)</div><div class="val">${fmtUsd(summary.balances.escrowHeldCents)}</div></div>
    <div class="kpi"><div class="label">Paid Out via Processor</div><div class="val" style="color:#4ade80;">${fmtUsd(summary.balances.paidOutCents)}</div></div>
    <div class="kpi"><div class="label">Cleared Ready</div><div class="val">${fmtUsd(summary.balances.clearedReadyCents)}</div></div>
    <div class="kpi"><div class="label">Refunded / Reversed</div><div class="val" style="color:#f87171;">${fmtUsd(summary.balances.refundedCents)}</div></div>
  `;
  const listEl = document.getElementById('creatorLedgerList');
  if (!summary.ledger.length) {
    listEl.innerHTML = `<p class="muted">No sales recorded for this creator yet.</p>`;
  } else {
    listEl.innerHTML = summary.ledger
      .map(
        (e) => `
        <div class="status-card">
          <div class="row-between">
            <strong>${e.listingTitle}</strong>
            <span class="badge ${e.status === 'paid_out' ? 'green' : e.status === 'refunded' ? 'red' : 'amber'}">${e.status.toUpperCase()}</span>
          </div>
          <div class="muted">Gross ${fmtUsd(e.grossAmountCents)} • Net ${fmtUsd(e.creatorNetCents)} • License <code>${e.licenseId}</code></div>
        </div>
      `,
      )
      .join('');
  }
}

async function handleRunPayout() {
  const creatorDid = document.getElementById('ledgerCreatorSelect').value;
  const { executed } = await api('/api/creators/payouts/run', {
    method: 'POST',
    body: JSON.stringify({ creatorDid, fastForwardDays: 8 }),
  });
  if (!executed.length) {
    showToast('No cleared escrow balances ready to pay out.');
  } else {
    showToast(`Automated payout ${executed[0].payoutId} paid ${fmtUsd(executed[0].amountCents)} to processor account!`);
  }
  await loadCreatorPayouts();
}

async function loadVerifierView() {
  const [{ revocationList }, { inventory }] = await Promise.all([
    api('/api/revocations'),
    api(`/api/orders?buyerDid=${encodeURIComponent(state.bootstrap.actors.buyer.did)}`),
  ]);
  state.crl = revocationList;
  state.inventory = inventory;

  document.getElementById('crlVersionBadge').textContent = `CRL v${revocationList.version}`;
  document.getElementById('crlRawJson').textContent = JSON.stringify(revocationList, null, 2);

  const crlList = document.getElementById('crlEntriesList');
  if (!revocationList.entries.length) {
    crlList.innerHTML = `<p class="muted">No revoked licenses yet. Process a refund in Tab 3 to append to the signed CRL.</p>`;
  } else {
    crlList.innerHTML = revocationList.entries
      .map(
        (e) => `
        <div class="status-card blocked">
          <strong>Revoked License: <code>${e.licenseId}</code></strong>
          <div class="muted">Reason: <strong>${e.reason}</strong> • Revoked at ${new Date(e.revokedAt).toLocaleTimeString()}</div>
        </div>
      `,
      )
      .join('');
  }

  const sel = document.getElementById('verifyLicenseSelect');
  const prev = sel.value;
  sel.innerHTML = inventory.length
    ? inventory
        .map(
          (l) =>
            `<option value="${l.licenseId}">${l.listingTitle} (${l.licenseId}) — ${l.revoked ? 'REVOKED' : 'ACTIVE'}</option>`,
        )
        .join('')
    : `<option value="">(Purchase an item first to test verification)</option>`;
  if (prev && inventory.some((l) => l.licenseId === prev)) sel.value = prev;
}

async function handleWorldVerify() {
  const licenseId = document.getElementById('verifyLicenseSelect').value;
  if (!licenseId) return showToast('Purchase an item first to verify a DID license.', true);
  const data = await api('/api/world/verify', {
    method: 'POST',
    body: JSON.stringify({ licenseId }),
  });

  const k = data.decryptionKeyCheck;
  const w = data.remoteWasmCheck;
  document.getElementById('verifierResults').innerHTML = `
    <div class="status-card ${k.allowed ? 'ok' : 'blocked'}">
      <div class="row-between">
        <strong>Decryption Key Request (${data.worldName})</strong>
        <span class="badge ${k.allowed ? 'green' : 'red'}">${k.code}</span>
      </div>
      <p class="muted">${k.reason}</p>
    </div>
    <div class="status-card ${w.executed ? 'ok' : 'blocked'}">
      <div class="row-between">
        <strong>Remote WASM Script Execution (<code>${w.scriptId}</code>)</strong>
        <span class="badge ${w.executed ? 'green' : 'red'}">${w.code}</span>
      </div>
      <p class="muted">${w.executed ? w.output.effect : w.reason}</p>
    </div>
  `;
}

init();

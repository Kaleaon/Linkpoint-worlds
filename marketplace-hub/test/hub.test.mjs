import test from 'node:test';
import assert from 'node:assert/strict';
import { createSeededHub } from '../src/hub.mjs';
import { encryptAssetBundle, decryptAssetBundle } from '../src/crypto/encryption.mjs';
import {
  createSignedProvenanceManifest,
  createSignedRevocationList,
  verifyLicenseReceipt,
  verifyRevocationDelta,
  verifyRevocationList,
  verifyDemoToken,
} from '../src/schemas/openSchemas.mjs';
import { FederatedWorldVerifier } from '../src/services/worldVerifier.mjs';

test('Acceptance 1 & Guardrails 1-2: Creator DID provenance required, raw GLB/FBX rejected, fee schedule visible', () => {
  const { hub, actors } = createSeededHub();

  // Guardrail 1: Reject raw unencrypted .glb upload even with a provenance signature
  const rawGlb = Buffer.concat([Buffer.from('glTF', 'ascii'), Buffer.from([2, 0, 0, 0, 1, 2, 3, 4])]);
  const fakeProv = createSignedProvenanceManifest({
    creatorIdentity: actors.creatorNova,
    assetHash: 'a'.repeat(64),
    assetFormat: 'glb',
    encryptedSizeBytes: rawGlb.length,
    title: 'Raw GLB Attempt',
    permissions: { copy: true, modify: false, transfer: false },
  });

  assert.throws(
    () =>
      hub.catalogService.publishListing({
        title: 'Raw GLB Attempt',
        description: 'Should fail',
        category: 'Wearables',
        priceCents: 1000,
        encryptedBlobBytes: rawGlb,
        contentKeyBase64Url: 'unused',
        assetFormat: 'glb',
        provenanceManifest: fakeProv,
      }),
    (err) => err.code === 'RAW_UNENCRYPTED_ASSET_REJECTED',
  );

  // Guardrail 2: Reject upload lacking valid creator DID provenance signature
  const enc = encryptAssetBundle(rawGlb);
  assert.throws(
    () =>
      hub.catalogService.publishListing({
        title: 'Unsigned Asset',
        description: 'Should fail',
        category: 'Wearables',
        priceCents: 1000,
        encryptedBlobBytes: enc.blobBytes,
        contentKeyBase64Url: enc.keyBase64Url,
        assetFormat: 'glb',
        provenanceManifest: {
          schema: 'linkpoint.worlds/provenance/v1',
          creatorDid: actors.creatorNova.did,
          assetHash: enc.blake3Hash,
          encrypted: true,
          signature: { alg: 'Ed25519', signerDid: actors.creatorNova.did, value: 'tampered' },
        },
      }),
    (err) => err.code === 'INVALID_PROVENANCE_SIGNATURE',
  );

  // Valid DID-signed publish succeeds and exposes published fee schedule
  const published = hub.signAndPublishAsCreator({
    creatorIdentity: actors.creatorNova,
    rawMeshBytes: rawGlb,
    title: 'Crystal Halo',
    description: 'Signed mesh',
    category: 'Wearables',
    maturityRating: 'General',
    priceCents: 2000,
    permissions: { copy: true, modify: true, transfer: false },
    demoEnabled: true,
  });

  assert.equal(published.pinnedMirror, true);
  assert.equal(published.feeBreakdown.platformFeeCents, 200);
  assert.equal(published.feeBreakdown.processorFeeCents, 88);
  assert.equal(published.feeBreakdown.creatorNetCents, 1712);

  // Requirement 1: Catalog search, maturity, permission filters, storefronts, reviews
  const wearableCopyMod = hub.catalogService.searchListings({
    category: 'Wearables',
    copy: true,
    modify: true,
    storefront: 'nova-atelier',
  });
  assert.ok(wearableCopyMod.some((l) => l.listingId === published.listingId));
});

test('Acceptance 2: Buyer previews demo in volatile RAM with visible watermark and cannot persist raw mesh', () => {
  const { hub, actors, listings } = createSeededHub();
  const visor = listings[0];
  const now = Date.now();

  const session = hub.demoService.createDemoSession({
    listingId: visor.listingId,
    viewerDid: actors.buyerMaya.did,
    ttlSeconds: 120,
    nowMs: now,
  });

  assert.equal(session.volatileRamOnly, true);
  assert.equal(session.allowDiskPersistence, false);
  assert.equal(verifyDemoToken(session.token, hub.hubIdentity.did, now + 1000).valid, true);

  const stream = hub.demoService.streamDemoAsset(session.token, now + 1000);
  assert.equal(stream.headers['Cache-Control'], 'no-store, no-cache, must-revalidate, private');
  assert.equal(stream.headers['X-Storage-Policy'], 'volatile-ram-only');
  assert.equal(stream.headers['X-Allow-Disk-Persistence'], 'false');
  assert.ok(stream.watermarkText.includes('DEMO ONLY'));

  // Decrypt in volatile RAM using ephemeral demo key and verify watermark metadata
  const ramPayload = JSON.parse(
    decryptAssetBundle(
      Buffer.from(stream.encryptedStream.ciphertextBase64, 'base64'),
      stream.encryptedStream.ephemeralRamKeyBase64Url,
      stream.encryptedStream.aad,
    ).toString('utf8'),
  );
  assert.equal(ramPayload.mode, 'VOLATILE_RAM_DEMO');
  assert.equal(ramPayload.watermark.visible3dOverlay, true);

  // Expired demo token is rejected
  assert.throws(
    () => hub.demoService.streamDemoAsset(session.token, now + 121_000),
    (err) => err.code === 'INVALID_DEMO_TOKEN',
  );
});

test('Acceptance 3 & Guardrail 4: Multi-item cart, gift-to-DID, PCI guard, and atomic license minting', () => {
  const { hub, actors, listings } = createSeededHub();

  hub.checkoutService.addToCart({
    buyerDid: actors.buyerMaya.did,
    listingId: listings[0].listingId,
  });
  hub.checkoutService.addToCart({
    buyerDid: actors.buyerMaya.did,
    listingId: listings[2].listingId,
    giftToDid: actors.friendDevon.did,
  });

  // Guardrail 4: Reject raw card number / CVV
  assert.throws(
    () =>
      hub.checkoutService.checkoutCart({
        buyerDid: actors.buyerMaya.did,
        paymentMethodToken: 'pm_tok_visa_4242',
        rawRequestPayload: { cardNumber: '4242424242424242', cvv: '123' },
      }),
    (err) => err.code === 'RAW_CARD_DATA_REJECTED',
  );

  // Atomic rollback: declined payment mints ZERO DID licenses
  assert.throws(
    () =>
      hub.checkoutService.checkoutCart({
        buyerDid: actors.buyerMaya.did,
        paymentMethodToken: 'pm_tok_decline_0002',
      }),
    (err) => err.code === 'PAYMENT_DECLINED',
  );
  assert.equal(hub.checkoutService.getInventoryForDid(actors.buyerMaya.did).length, 0);

  // Settled payment atomically mints verifiable DID License Receipts for buyer + gift recipient
  const checkout = hub.checkoutService.checkoutCart({
    buyerDid: actors.buyerMaya.did,
    paymentMethodToken: 'pm_tok_visa_4242',
  });
  assert.equal(checkout.licenses.length, 2);
  assert.equal(checkout.licenses[0].receipt.buyerDid, actors.buyerMaya.did);
  assert.equal(checkout.licenses[1].receipt.buyerDid, actors.friendDevon.did);
  assert.equal(checkout.licenses[1].isGift, true);

  for (const lic of checkout.licenses) {
    assert.equal(verifyLicenseReceipt(lic.receipt, hub.hubIdentity.did).valid, true);
  }
});

test('Acceptance 4 & 5: Offline-creator pinned redelivery, refund CRL revocation, and third-party World/WASM blocking', () => {
  const { hub, actors, listings } = createSeededHub();
  const skiff = listings[1]; // Kestrel Foundry scripted vehicle

  hub.checkoutService.addToCart({
    buyerDid: actors.buyerMaya.did,
    listingId: skiff.listingId,
  });
  const { licenses } = hub.checkoutService.checkoutCart({
    buyerDid: actors.buyerMaya.did,
    paymentMethodToken: 'pm_tok_visa_4242',
  });
  const license = licenses[0];

  // Acceptance 4: Take creator node OFFLINE and verify self-service redelivery still streams from pinned mirror
  hub.blobStore.setCreatorNodeStatus(actors.creatorKestrel.did, false);
  const pinnedStream = hub.blobStore.streamEncryptedAsset(skiff.assetHash);
  assert.equal(typeof pinnedStream.ciphertextBase64, 'string');
  assert.ok(pinnedStream.ciphertextBase64.length > 0);
  assert.equal('blobBytes' in pinnedStream, false);

  const redelivery = hub.checkoutService.requestRedelivery({
    licenseId: license.licenseId,
    requesterDid: actors.buyerMaya.did,
  });
  assert.equal(redelivery.creatorNodeOnline, false);
  assert.ok(redelivery.servedFrom.includes('creator node offline'));
  assert.equal(redelivery.encryptedStream.encrypted, true);
  assert.equal(redelivery.encryptedStream.blake3Hash, skiff.assetHash);

  // Independent third-party world verifier (no hub lock-in, offline verification)
  const thirdPartyWorld = new FederatedWorldVerifier({
    worldName: 'Independent Third-Party World',
    trustedHubDid: hub.hubIdentity.did,
    keyProvider: (hash) => hub.blobStore.getContentKeyForAuthorizedLicense(hash),
  });

  // Before refund: decryption key AND remote WASM script execution SUCCEED
  const crlBefore = hub.revocationService.getSignedRevocationList();
  const keyBefore = thirdPartyWorld.requestDecryptionKey({
    licenseReceipt: license.receipt,
    signedCrl: crlBefore,
    presenterDid: actors.buyerMaya.did,
    assetHash: skiff.assetHash,
  });
  assert.equal(keyBefore.allowed, true);
  assert.ok(keyBefore.decryptionKey.keyBase64Url);

  const wasmBefore = thirdPartyWorld.executeRemoteWasmScript({
    licenseReceipt: license.receipt,
    signedCrl: crlBefore,
    presenterDid: actors.buyerMaya.did,
    scriptId: skiff.wasmScriptId,
    action: 'engage_thrusters',
  });
  assert.equal(wasmBefore.executed, true);

  // Acceptance 5: Process refund within escrow window -> updates signed CRL -> blocks key & WASM
  const refundRes = hub.revocationService.processRefundOrChargeback({
    licenseId: license.licenseId,
    requesterDid: actors.buyerMaya.did,
    reason: 'refund',
    notes: 'Remote WASM script crashed on ring world',
  });
  assert.equal(refundRes.refund.status, 'refunded');
  assert.equal(refundRes.revocationList.version, 1);
  assert.equal(verifyRevocationList(refundRes.revocationList, hub.hubIdentity.did).valid, true);

  // After refund: third-party world rejects decryption key AND blocks remote WASM execution
  const keyAfter = thirdPartyWorld.requestDecryptionKey({
    licenseReceipt: license.receipt,
    signedCrl: refundRes.revocationList,
    presenterDid: actors.buyerMaya.did,
    assetHash: skiff.assetHash,
  });
  assert.equal(keyAfter.allowed, false);
  assert.equal(keyAfter.code, 'LICENSE_REVOKED');
  assert.equal(keyAfter.decryptionKey, null);

  const wasmAfter = thirdPartyWorld.executeRemoteWasmScript({
    licenseReceipt: license.receipt,
    signedCrl: refundRes.revocationList,
    presenterDid: actors.buyerMaya.did,
    scriptId: skiff.wasmScriptId,
    action: 'engage_thrusters',
  });
  assert.equal(wasmAfter.executed, false);
  assert.equal(wasmAfter.code, 'LICENSE_REVOKED');

  // Redelivery is also blocked once revoked
  assert.throws(
    () =>
      hub.checkoutService.requestRedelivery({
        licenseId: license.licenseId,
        requesterDid: actors.buyerMaya.did,
      }),
    (err) => err.code === 'LICENSE_REVOKED',
  );
});

test('Requirement 4: Escrow hold clears after refund window and automated payout disburses creator net balance', () => {
  const { hub, actors, listings } = createSeededHub();
  const now = Date.now();

  hub.checkoutService.addToCart({
    buyerDid: actors.buyerMaya.did,
    listingId: listings[0].listingId,
  });
  hub.checkoutService.checkoutCart({
    buyerDid: actors.buyerMaya.did,
    paymentMethodToken: 'pm_tok_visa_4242',
    nowMs: now,
  });

  // Immediately after sale, balance is in escrow — automated payout pays nothing yet
  const earlyPayouts = hub.payoutService.runAutomatedPayouts({
    creatorDid: actors.creatorNova.did,
    nowMs: now + 3600_000,
  });
  assert.equal(earlyPayouts.length, 0);

  // After 7-day escrow window, automated payout settles net proceeds to processor account
  const laterPayouts = hub.payoutService.runAutomatedPayouts({
    creatorDid: actors.creatorNova.did,
    nowMs: now + 8 * 24 * 3600_000,
  });
  assert.equal(laterPayouts.length, 1);
  assert.equal(laterPayouts[0].status, 'paid');
  assert.ok(laterPayouts[0].amountCents > 0);
});

test('Security guards: hub.identities omits privateKey, chargeback requires privileged role, worldVerifier requires presenterDid', () => {
  const { hub, actors, listings } = createSeededHub();

  // Guardrail: hub.identities must never store or expose private keys
  for (const entry of hub.identities.values()) {
    assert.equal('privateKey' in entry, false);
    assert.ok(entry.did);
    assert.ok(entry.publicKey);
  }

  hub.checkoutService.addToCart({
    buyerDid: actors.buyerMaya.did,
    listingId: listings[0].listingId,
  });
  const { licenses } = hub.checkoutService.checkoutCart({
    buyerDid: actors.buyerMaya.did,
    paymentMethodToken: 'pm_tok_visa_4242',
  });
  const license = licenses[0];

  // World verifier must reject decryption key request without presenterDid
  const noPresenter = hub.worldVerifier.requestDecryptionKey({
    licenseReceipt: license.receipt,
    signedCrl: hub.revocationService.getSignedRevocationList(),
    presenterDid: null,
    assetHash: license.assetHash,
  });
  assert.equal(noPresenter.allowed, false);
  assert.equal(noPresenter.code, 'PRESENTER_DID_REQUIRED');
  assert.equal(noPresenter.decryptionKey, null);

  // Revocation service must reject chargeback without operator or payment_processor role
  assert.throws(
    () =>
      hub.revocationService.processRefundOrChargeback({
        licenseId: license.licenseId,
        requesterDid: actors.friendDevon.did,
        reason: 'chargeback',
        actorRole: 'user',
      }),
    (err) => err.code === 'UNAUTHORIZED_CHARGEBACK',
  );

  // Authorized payment_processor role can process chargeback
  const cbRes = hub.revocationService.processRefundOrChargeback({
    licenseId: license.licenseId,
    requesterDid: 'payment-processor-webhook',
    reason: 'chargeback',
    actorRole: 'payment_processor',
  });
  assert.equal(cbRes.revocationEntry.reason, 'chargeback');
});

test('Listing lifecycle: edit metadata/price/perms without altering past orders, unlist/relist guards, versioned redelivery & rollback, and cross-version CRL revocation', () => {
  const { hub, actors, listings } = createSeededHub();
  const visor = listings[0]; // Nova Atelier, $14.99, copy=true, modify=true, transfer=false, wasm_visor_hud_v2
  const originalPriceCents = visor.priceCents;
  const originalHashV1 = visor.assetHash;

  assert.equal(visor.status, 'active');
  assert.equal(visor.currentVersion, 1);
  assert.equal(visor.versions.length, 1);

  // Buyer purchases v1 before any creator edits
  hub.checkoutService.addToCart({
    buyerDid: actors.buyerMaya.did,
    listingId: visor.listingId,
  });
  const checkout = hub.checkoutService.checkoutCart({
    buyerDid: actors.buyerMaya.did,
    paymentMethodToken: 'pm_tok_visa_4242',
  });
  const license = checkout.licenses[0];
  const v1Receipt = license.receipt;
  const originalEscrowLedger = hub.payoutService.getCreatorSummary(actors.creatorNova.did).ledger[0];
  assert.equal(originalEscrowLedger.grossAmountCents, originalPriceCents);

  // Unauthorized creator DID cannot edit listing
  assert.throws(
    () =>
      hub.catalogService.updateListing({
        listingId: visor.listingId,
        requesterDid: actors.creatorKestrel.did,
        title: 'Hijacked Title',
      }),
    (err) => err.code === 'FORBIDDEN_CREATOR_MISMATCH',
  );

  // Authorized creator edits metadata, price, permissions, and demo toggle
  const edited = hub.catalogService.updateListing({
    listingId: visor.listingId,
    requesterDid: actors.creatorNova.did,
    title: 'Solstice Holo-Visor Mk II',
    description: 'Updated description with improved shaders.',
    category: 'Wearables',
    maturityRating: 'Moderate',
    priceCents: 2499,
    permissions: { copy: false, modify: false, transfer: true },
    demoEnabled: false,
  });
  assert.equal(edited.title, 'Solstice Holo-Visor Mk II');
  assert.equal(edited.priceCents, 2499);
  assert.equal(edited.maturityRating, 'Moderate');
  assert.equal(edited.demoEnabled, false);
  assert.deepEqual(edited.permissions, { copy: false, modify: false, transfer: true });

  // Past order totals, escrow amounts, and already-minted permissions MUST NOT change
  const ordersAfterEdit = hub.checkoutService.getOrdersForBuyer(actors.buyerMaya.did);
  assert.equal(ordersAfterEdit[0].totalCents, originalPriceCents);
  const escrowAfterEdit = hub.payoutService.getCreatorSummary(actors.creatorNova.did).ledger[0];
  assert.equal(escrowAfterEdit.grossAmountCents, originalPriceCents);
  assert.deepEqual(hub.checkoutService.getLicense(license.licenseId).receipt.permissions, {
    copy: true,
    modify: true,
    transfer: false,
  });

  // Unlist listing: hidden from default search, visible with includeUnlisted, blocks cart/checkout/demo
  // First put item in Devon's cart while active, then unlist to test checkoutCart guard too
  hub.catalogService.updateListing({
    listingId: visor.listingId,
    requesterDid: actors.creatorNova.did,
    demoEnabled: true,
  });
  hub.checkoutService.addToCart({
    buyerDid: actors.friendDevon.did,
    listingId: visor.listingId,
  });

  const unlisted = hub.catalogService.updateListing({
    listingId: visor.listingId,
    requesterDid: actors.creatorNova.did,
    status: 'unlisted',
  });
  assert.equal(unlisted.status, 'unlisted');
  assert.equal(
    hub.catalogService.searchListings().some((l) => l.listingId === visor.listingId),
    false,
  );
  assert.equal(
    hub.catalogService.searchListings({ includeUnlisted: true }).some((l) => l.listingId === visor.listingId),
    true,
  );

  // Unlisted blocks addToCart, checkoutCart (without charging), and createDemoSession
  assert.throws(
    () =>
      hub.checkoutService.addToCart({
        buyerDid: actors.buyerMaya.did,
        listingId: visor.listingId,
      }),
    (err) => err.code === 'LISTING_UNLISTED',
  );
  assert.throws(
    () =>
      hub.checkoutService.checkoutCart({
        buyerDid: actors.friendDevon.did,
        paymentMethodToken: 'pm_tok_visa_4242',
      }),
    (err) => err.code === 'LISTING_UNLISTED',
  );
  assert.equal(hub.checkoutService.getInventoryForDid(actors.friendDevon.did).length, 0);
  assert.throws(
    () =>
      hub.demoService.createDemoSession({
        listingId: visor.listingId,
        viewerDid: actors.friendDevon.did,
      }),
    (err) => err.code === 'LISTING_UNLISTED',
  );

  // Prior buyer can STILL redeliver while listing is unlisted
  const unlistedRedelivery = hub.checkoutService.requestRedelivery({
    licenseId: license.licenseId,
    requesterDid: actors.buyerMaya.did,
  });
  assert.equal(unlistedRedelivery.version, 1);
  assert.equal(unlistedRedelivery.encryptedStream.blake3Hash, originalHashV1);

  // Guardrails on version 2 upload: reject raw unencrypted .glb and invalid provenance signature
  const rawGlbV2 = Buffer.concat([Buffer.from('glTF', 'ascii'), Buffer.from([2, 0, 0, 0, 9, 8, 7, 6])]);
  const rawProv = createSignedProvenanceManifest({
    creatorIdentity: actors.creatorNova,
    assetHash: 'b'.repeat(64),
    assetFormat: 'glb',
    encryptedSizeBytes: rawGlbV2.length,
    title: edited.title,
    permissions: edited.permissions,
  });
  assert.throws(
    () =>
      hub.catalogService.publishListingVersion({
        listingId: visor.listingId,
        requesterDid: actors.creatorNova.did,
        encryptedBlobBytes: rawGlbV2,
        contentKeyBase64Url: 'unused',
        assetFormat: 'glb',
        provenanceManifest: rawProv,
      }),
    (err) => err.code === 'RAW_UNENCRYPTED_ASSET_REJECTED',
  );

  const encBadSig = encryptAssetBundle(rawGlbV2);
  assert.throws(
    () =>
      hub.catalogService.publishListingVersion({
        listingId: visor.listingId,
        requesterDid: actors.creatorNova.did,
        encryptedBlobBytes: encBadSig.blobBytes,
        contentKeyBase64Url: encBadSig.keyBase64Url,
        assetFormat: 'glb',
        provenanceManifest: {
          schema: 'linkpoint.worlds/provenance/v1',
          creatorDid: actors.creatorNova.did,
          assetHash: encBadSig.blake3Hash,
          encrypted: true,
          signature: { alg: 'Ed25519', signerDid: actors.creatorNova.did, value: 'forged' },
        },
      }),
    (err) => err.code === 'INVALID_PROVENANCE_SIGNATURE',
  );

  // Publish valid v2 with new WASM script ID
  const v2Result = hub.signAndPublishListingVersionAsCreator({
    creatorIdentity: actors.creatorNova,
    listingId: visor.listingId,
    rawMeshBytes: rawGlbV2,
    assetFormat: 'glb',
    wasmScriptId: 'wasm_visor_hud_v3',
    releaseNotes: 'Fixed avatar ear rigging + upgraded HUD shader',
  });
  assert.equal(v2Result.listing.currentVersion, 2);
  assert.equal(v2Result.version.version, 2);
  assert.notEqual(v2Result.version.assetHash, originalHashV1);
  // Both v1 and v2 blobs remain pinned in PinnedBlobStore
  assert.ok(hub.blobStore.getBlobRecord(originalHashV1));
  assert.ok(hub.blobStore.getBlobRecord(v2Result.version.assetHash));

  // Buyer inventory reflects updateAvailable
  const invBeforeRedeliver = hub.checkoutService.getInventoryForDid(actors.buyerMaya.did);
  assert.equal(invBeforeRedeliver[0].ownedVersion, 1);
  assert.equal(invBeforeRedeliver[0].latestVersion, 2);
  assert.equal(invBeforeRedeliver[0].updateAvailable, true);

  // Redelivery defaults to latest (v2) and re-mints linkpoint.worlds/license/v1 preserving licenseId & original permissions
  const redeliverV2 = hub.checkoutService.requestRedelivery({
    licenseId: license.licenseId,
    requesterDid: actors.buyerMaya.did,
  });
  assert.equal(redeliverV2.version, 2);
  assert.equal(redeliverV2.receiptReissued, true);
  assert.equal(redeliverV2.encryptedStream.blake3Hash, v2Result.version.assetHash);
  const v2Receipt = redeliverV2.licenseReceipt;
  assert.equal(v2Receipt.schema, 'linkpoint.worlds/license/v1');
  assert.equal(v2Receipt.licenseId, v1Receipt.licenseId);
  assert.equal(v2Receipt.orderId, v1Receipt.orderId);
  assert.equal(v2Receipt.settlementRef, v1Receipt.settlementRef);
  assert.equal(v2Receipt.buyerDid, v1Receipt.buyerDid);
  assert.deepEqual(v2Receipt.permissions, v1Receipt.permissions); // purchase-time permissions preserved
  assert.equal(v2Receipt.assetHash, v2Result.version.assetHash);
  assert.equal(v2Receipt.wasmScriptId, 'wasm_visor_hud_v3');
  assert.equal(verifyLicenseReceipt(v2Receipt, hub.hubIdentity.did).valid, true);

  // Offline FederatedWorldVerifier verifies v2 receipt with zero verifier changes
  const crlActive = hub.revocationService.getSignedRevocationList();
  const keyV2 = hub.worldVerifier.requestDecryptionKey({
    licenseReceipt: v2Receipt,
    signedCrl: crlActive,
    presenterDid: actors.buyerMaya.did,
    assetHash: v2Result.version.assetHash,
  });
  assert.equal(keyV2.allowed, true);
  assert.ok(keyV2.decryptionKey.keyBase64Url);

  const wasmV2 = hub.worldVerifier.executeRemoteWasmScript({
    licenseReceipt: v2Receipt,
    signedCrl: crlActive,
    presenterDid: actors.buyerMaya.did,
    scriptId: 'wasm_visor_hud_v3',
    action: 'render_hud',
  });
  assert.equal(wasmV2.executed, true);

  // Rollback redelivery to v1 streams still-pinned v1 blob with matching v1 receipt
  const rollbackV1 = hub.checkoutService.requestRedelivery({
    licenseId: license.licenseId,
    requesterDid: actors.buyerMaya.did,
    version: 1,
  });
  assert.equal(rollbackV1.version, 1);
  assert.equal(rollbackV1.receiptReissued, true);
  assert.equal(rollbackV1.encryptedStream.blake3Hash, originalHashV1);
  assert.equal(rollbackV1.licenseReceipt.assetHash, originalHashV1);
  assert.equal(rollbackV1.licenseReceipt.wasmScriptId, 'wasm_visor_hud_v2');

  // Revoking the license blocks BOTH v1 and v2 receipts in FederatedWorldVerifier
  const refundRes = hub.revocationService.processRefundOrChargeback({
    licenseId: license.licenseId,
    requesterDid: actors.buyerMaya.did,
    reason: 'refund',
    notes: 'Testing cross-version revocation',
  });
  const crlRevoked = refundRes.revocationList;

  const checkV1AfterRevoke = hub.worldVerifier.requestDecryptionKey({
    licenseReceipt: v1Receipt,
    signedCrl: crlRevoked,
    presenterDid: actors.buyerMaya.did,
    assetHash: originalHashV1,
  });
  assert.equal(checkV1AfterRevoke.allowed, false);
  assert.equal(checkV1AfterRevoke.code, 'LICENSE_REVOKED');

  const checkV2AfterRevoke = hub.worldVerifier.requestDecryptionKey({
    licenseReceipt: v2Receipt,
    signedCrl: crlRevoked,
    presenterDid: actors.buyerMaya.did,
    assetHash: v2Result.version.assetHash,
  });
  assert.equal(checkV2AfterRevoke.allowed, false);
  assert.equal(checkV2AfterRevoke.code, 'LICENSE_REVOKED');
});

test('Catalog sort modes (all 6) with deterministic tie-breaking and price/freeOnly filters', () => {
  const { hub, actors } = createSeededHub();
  const rawMesh = Buffer.from('synthetic-mesh:sort-test', 'utf8');
  const sharedTimestamp = '2026-12-10T12:00:00.000Z';

  // Publish two listings with identical price and createdAt to verify deterministic listingId tie-break
  const tieA = hub.signAndPublishAsCreator({
    creatorIdentity: actors.creatorNova,
    rawMeshBytes: rawMesh,
    title: 'Tie Item Alpha',
    description: 'Alpha wearable',
    category: 'Wearables',
    priceCents: 1000,
    permissions: { copy: true, modify: false, transfer: false },
    createdAt: sharedTimestamp,
  });
  const tieB = hub.signAndPublishAsCreator({
    creatorIdentity: actors.creatorNova,
    rawMeshBytes: rawMesh,
    title: 'Tie Item Beta',
    description: 'Beta wearable',
    category: 'Wearables',
    priceCents: 1000,
    permissions: { copy: true, modify: false, transfer: false },
    createdAt: sharedTimestamp,
  });

  // Sort price_asc
  const asc = hub.catalogService.searchListings({ sort: 'price_asc' });
  for (let i = 1; i < asc.length; i++) {
    assert.ok(asc[i].priceCents >= asc[i - 1].priceCents);
  }
  assert.equal(asc[0].priceCents, 0);

  // Tie-break check for equal price + equal createdAt -> listingId ascending
  const tiePair = asc.filter((l) => l.listingId === tieA.listingId || l.listingId === tieB.listingId);
  assert.equal(tiePair.length, 2);
  assert.ok(tiePair[0].listingId.localeCompare(tiePair[1].listingId) < 0);

  // Sort price_desc
  const desc = hub.catalogService.searchListings({ sort: 'price_desc' });
  for (let i = 1; i < desc.length; i++) {
    assert.ok(desc[i].priceCents <= desc[i - 1].priceCents);
  }
  assert.equal(desc[desc.length - 1].priceCents, 0);

  // Sort newest
  const newest = hub.catalogService.searchListings({ sort: 'newest' });
  for (let i = 1; i < newest.length; i++) {
    assert.ok(Date.parse(newest[i].createdAt) <= Date.parse(newest[i - 1].createdAt));
  }

  // Sort rating (listing1 has 5.0, listing2 has 4.0, unrated below)
  const byRating = hub.catalogService.searchListings({ sort: 'rating' });
  assert.equal(byRating[0].averageRating, 5);
  assert.equal(byRating[1].averageRating, 4);
  assert.equal(byRating[2].averageRating, null);

  // Sort best_selling
  hub.checkoutService.addToCart({ buyerDid: actors.buyerMaya.did, listingId: tieB.listingId });
  hub.checkoutService.checkoutCart({ buyerDid: actors.buyerMaya.did, paymentMethodToken: 'pm_tok_visa_4242' });
  hub.checkoutService.addToCart({ buyerDid: actors.friendDevon.did, listingId: tieB.listingId });
  hub.checkoutService.checkoutCart({ buyerDid: actors.friendDevon.did, paymentMethodToken: 'pm_tok_visa_4242' });

  const bestSelling = hub.catalogService.searchListings({ sort: 'best_selling' });
  assert.equal(bestSelling[0].listingId, tieB.listingId);
  assert.equal(bestSelling[0].salesCount, 2);

  // Sort relevance with query prefers title match over description match
  const rel = hub.catalogService.searchListings({ q: 'Tie Item Alpha', sort: 'relevance' });
  assert.equal(rel[0].listingId, tieA.listingId);

  // Price range filters: minPriceCents, maxPriceCents, freeOnly
  const range = hub.catalogService.searchListings({ minPriceCents: 1000, maxPriceCents: 2000 });
  assert.ok(range.length >= 2);
  assert.ok(range.every((l) => l.priceCents >= 1000 && l.priceCents <= 2000));

  const freeItems = hub.catalogService.searchListings({ freeOnly: true });
  assert.ok(freeItems.length >= 1);
  assert.ok(freeItems.every((l) => l.priceCents === 0));
});

test('Freebies ($0.00): price validation, zero fee split, zero-cost checkout, mixed cart, duplicate guard, and non-refundable check', () => {
  const { hub, actors, listings } = createSeededHub();
  const rawMesh = Buffer.from('synthetic-mesh:freebie-test', 'utf8');

  // PayoutService.calculateFeeSplit(0) returns 0 for all fee fields
  const zeroSplit = hub.payoutService.calculateFeeSplit(0);
  assert.equal(zeroSplit.grossAmountCents, 0);
  assert.equal(zeroSplit.platformFeeCents, 0);
  assert.equal(zeroSplit.processorFeeCents, 0);
  assert.equal(zeroSplit.creatorNetCents, 0);
  assert.equal(zeroSplit.processorFixedFeeCents, 0);

  // Reject 1..49 cents and negative prices with INVALID_PRICE
  for (const invalidPrice of [-100, -1, 1, 25, 49]) {
    assert.throws(
      () =>
        hub.signAndPublishAsCreator({
          creatorIdentity: actors.creatorNova,
          rawMeshBytes: rawMesh,
          title: `Bad Price ${invalidPrice}`,
          description: 'Invalid price test',
          category: 'Wearables',
          priceCents: invalidPrice,
          permissions: { copy: true, modify: false, transfer: false },
        }),
      (err) => err.code === 'INVALID_PRICE',
    );
  }

  // Publish valid $0.00 freebie
  const freebie = hub.signAndPublishAsCreator({
    creatorIdentity: actors.creatorNova,
    rawMeshBytes: rawMesh,
    title: 'Freebie Welcome Visor',
    description: 'Zero-cost starter item',
    category: 'Wearables',
    priceCents: 0,
    permissions: { copy: true, modify: true, transfer: false },
  });
  assert.equal(freebie.priceCents, 0);
  assert.equal(freebie.feeBreakdown.platformFeeCents, 0);
  assert.equal(freebie.feeBreakdown.processorFeeCents, 0);
  assert.equal(freebie.feeBreakdown.creatorNetCents, 0);

  // Zero-cost checkout still enforces PCI guard (assertNoRawCardData)
  hub.checkoutService.addToCart({ buyerDid: actors.buyerMaya.did, listingId: freebie.listingId });
  assert.throws(
    () =>
      hub.checkoutService.checkoutCart({
        buyerDid: actors.buyerMaya.did,
        rawRequestPayload: { cardNumber: '4242424242424242' },
      }),
    (err) => err.code === 'RAW_CARD_DATA_REJECTED',
  );

  // Zero-cost checkout without paymentMethodToken bypasses paymentGateway and escrow
  const chargesBefore = hub.paymentGateway.charges.size;
  const ledgerBefore = hub.payoutService.ledger.length;
  const freeCheckout = hub.checkoutService.checkoutCart({
    buyerDid: actors.buyerMaya.did,
  });
  assert.equal(hub.paymentGateway.charges.size, chargesBefore);
  assert.equal(hub.payoutService.ledger.length, ledgerBefore);
  assert.equal(freeCheckout.order.totalCents, 0);
  assert.ok(freeCheckout.settlement.settlementRef.startsWith('free_'));
  assert.equal(freeCheckout.licenses.length, 1);
  const freeLic = freeCheckout.licenses[0];
  assert.ok(freeLic.settlementRef.startsWith('free_'));
  assert.equal(freeLic.escrowReleasesAt, null);
  assert.equal(verifyLicenseReceipt(freeLic.receipt, hub.hubIdentity.did).valid, true);

  // Duplicate unrevoked freebie claim by same recipient is blocked
  hub.checkoutService.addToCart({ buyerDid: actors.buyerMaya.did, listingId: freebie.listingId });
  assert.throws(
    () => hub.checkoutService.checkoutCart({ buyerDid: actors.buyerMaya.did }),
    (err) => err.code === 'FREEBIE_ALREADY_CLAIMED',
  );
  hub.checkoutService.clearCart(actors.buyerMaya.did);

  // Refunding a $0.00 license is rejected with FREE_LICENSE_NON_REFUNDABLE and never calls refundPayment
  let refundPaymentCalled = false;
  const origRefund = hub.paymentGateway.refundPayment.bind(hub.paymentGateway);
  hub.paymentGateway.refundPayment = (...args) => {
    refundPaymentCalled = true;
    return origRefund(...args);
  };
  assert.throws(
    () =>
      hub.revocationService.processRefundOrChargeback({
        licenseId: freeLic.licenseId,
        requesterDid: actors.buyerMaya.did,
        reason: 'refund',
      }),
    (err) => err.code === 'FREE_LICENSE_NON_REFUNDABLE',
  );
  assert.equal(refundPaymentCalled, false);
  hub.paymentGateway.refundPayment = origRefund;

  // Mixed cart (1 freebie gifted to Devon + 1 paid item): charges only paid subtotal, no $0.00 escrow row
  const paidListing = listings[0]; // $14.99
  hub.checkoutService.addToCart({
    buyerDid: actors.buyerMaya.did,
    listingId: freebie.listingId,
    giftToDid: actors.friendDevon.did,
  });
  hub.checkoutService.addToCart({
    buyerDid: actors.buyerMaya.did,
    listingId: paidListing.listingId,
  });

  const ledgerCountBeforeMixed = hub.payoutService.ledger.length;
  const mixedCheckout = hub.checkoutService.checkoutCart({
    buyerDid: actors.buyerMaya.did,
    paymentMethodToken: 'pm_tok_visa_4242',
  });
  assert.equal(mixedCheckout.order.totalCents, paidListing.priceCents);
  assert.equal(mixedCheckout.settlement.amountCents, paidListing.priceCents);
  assert.equal(mixedCheckout.licenses.length, 2);
  assert.equal(hub.payoutService.ledger.length, ledgerCountBeforeMixed + 1);
  assert.ok(hub.payoutService.ledger.every((e) => e.grossAmountCents > 0));
  for (const lic of mixedCheckout.licenses) {
    assert.equal(verifyLicenseReceipt(lic.receipt, hub.hubIdentity.did).valid, true);
  }
});

test('CRL snapshot caching, LRU bound, tamper rejection with reused version, and standalone verifier safety', () => {
  const { hub, actors, listings } = createSeededHub();
  const target = listings[0];

  // Mint 3 licenses: 2 will be revoked, 1 remains active
  const minted = [];
  for (let i = 0; i < 3; i++) {
    hub.checkoutService.addToCart({
      buyerDid: actors.buyerMaya.did,
      listingId: target.listingId,
    });
    const { licenses } = hub.checkoutService.checkoutCart({
      buyerDid: actors.buyerMaya.did,
      paymentMethodToken: 'pm_tok_visa_4242',
    });
    minted.push(licenses[0]);
  }

  const [lic1, lic2, licActive] = minted;
  const refund1 = hub.revocationService.processRefundOrChargeback({
    licenseId: lic1.licenseId,
    requesterDid: actors.buyerMaya.did,
    reason: 'refund',
  });
  const refund2 = hub.revocationService.processRefundOrChargeback({
    licenseId: lic2.licenseId,
    requesterDid: actors.buyerMaya.did,
    reason: 'refund',
  });

  // Incremental signing must produce byte-identical signatures to createSignedRevocationList
  const fullReSigned = createSignedRevocationList({
    hubIdentity: hub.hubIdentity,
    version: refund2.revocationList.version,
    entries: refund2.revocationList.entries,
    updatedAt: refund2.revocationList.updatedAt,
  });
  assert.equal(refund2.revocationList.signature.value, fullReSigned.signature.value);
  assert.equal(verifyRevocationList(refund2.revocationList, hub.hubIdentity.did).valid, true);

  // Delta sync returns only entries added after sinceVersion
  const deltaFrom1 = hub.revocationService.getSignedRevocationDelta(1);
  assert.equal(deltaFrom1.sinceVersion, 1);
  assert.equal(deltaFrom1.version, 2);
  assert.equal(deltaFrom1.entries.length, 1);
  assert.equal(deltaFrom1.entries[0].licenseId, lic2.licenseId);
  assert.equal(verifyRevocationDelta(deltaFrom1, hub.hubIdentity.did).valid, true);

  assert.throws(
    () => hub.revocationService.getSignedRevocationDelta(-1),
    (err) => err.code === 'INVALID_SINCE_VERSION',
  );
  assert.throws(
    () => hub.revocationService.getSignedRevocationDelta(999),
    (err) => err.code === 'INVALID_SINCE_VERSION',
  );

  // Bounded LRU CRL cache on FederatedWorldVerifier
  const verifier = new FederatedWorldVerifier({
    worldName: 'Bounded Cache Test World',
    trustedHubDid: hub.hubIdentity.did,
    maxCrlCacheSize: 2,
  });

  const validCrl = refund2.revocationList;
  const firstCheck = verifier.verifyLicenseAgainstCrl({
    licenseReceipt: licActive.receipt,
    signedCrl: validCrl,
    presenterDid: actors.buyerMaya.did,
  });
  assert.equal(firstCheck.authorized, true);
  assert.equal(verifier._verifiedCrlCache.size, 1);
  assert.equal(verifier._verifiedCrlCache.get(validCrl).revokedByLicenseId.has(lic2.licenseId), true);

  // Re-verifying with same object hits cache (size stays 1) and revokes lic2 in O(1)
  const revokedCheck = verifier.verifyLicenseAgainstCrl({
    licenseReceipt: lic2.receipt,
    signedCrl: validCrl,
    presenterDid: actors.buyerMaya.did,
  });
  assert.equal(revokedCheck.authorized, false);
  assert.equal(revokedCheck.code, 'LICENSE_REVOKED');
  assert.equal(verifier._verifiedCrlCache.size, 1);

  // Tampered CRL reusing the cached version number MUST fail with INVALID_REVOCATION_LIST
  const tamperedEmptyEntries = {
    ...validCrl,
    entries: [],
  };
  const tamperRes1 = verifier.verifyLicenseAgainstCrl({
    licenseReceipt: lic2.receipt,
    signedCrl: tamperedEmptyEntries,
    presenterDid: actors.buyerMaya.did,
  });
  assert.equal(tamperRes1.authorized, false);
  assert.equal(tamperRes1.code, 'INVALID_REVOCATION_LIST');

  // Unfrozen CRL mutated in-place after being cached MUST also fail with INVALID_REVOCATION_LIST
  const unfrozenCrl = createSignedRevocationList({
    hubIdentity: hub.hubIdentity,
    version: refund2.revocationList.version,
    entries: [...refund2.revocationList.entries],
    updatedAt: refund2.revocationList.updatedAt,
  });
  assert.equal(
    verifier.verifyLicenseAgainstCrl({
      licenseReceipt: licActive.receipt,
      signedCrl: unfrozenCrl,
      presenterDid: actors.buyerMaya.did,
    }).authorized,
    true,
  );
  unfrozenCrl.entries.pop();
  const mutatedRes = verifier.verifyLicenseAgainstCrl({
    licenseReceipt: lic2.receipt,
    signedCrl: unfrozenCrl,
    presenterDid: actors.buyerMaya.did,
  });
  assert.equal(mutatedRes.authorized, false);
  assert.equal(mutatedRes.code, 'INVALID_REVOCATION_LIST');

  // LRU cache stays bounded at maxCrlCacheSize (2)
  const crlV0 = createSignedRevocationList({ hubIdentity: hub.hubIdentity, version: 0, entries: [] });
  verifier.verifyLicenseAgainstCrl({ licenseReceipt: licActive.receipt, signedCrl: refund1.revocationList });
  verifier.verifyLicenseAgainstCrl({ licenseReceipt: licActive.receipt, signedCrl: crlV0 });
  assert.equal(verifier._verifiedCrlCache.size, 2);

  // Standalone requestDecryptionKey / executeRemoteWasmScript must ignore forged verifiedDecision
  const forgedDecision = { authorized: true, code: 'AUTHORIZED', crlVersion: validCrl.version };
  const forgedKeyRes = verifier.requestDecryptionKey({
    licenseReceipt: lic2.receipt,
    signedCrl: validCrl,
    presenterDid: actors.buyerMaya.did,
    assetHash: lic2.assetHash,
    verifiedDecision: forgedDecision,
  });
  assert.equal(forgedKeyRes.allowed, false);
  assert.equal(forgedKeyRes.code, 'LICENSE_REVOKED');
  assert.equal(forgedKeyRes.decryptionKey, null);

  const forgedWasmRes = verifier.executeRemoteWasmScript({
    licenseReceipt: lic2.receipt,
    signedCrl: validCrl,
    presenterDid: actors.buyerMaya.did,
    scriptId: target.wasmScriptId,
    verifiedDecision: forgedDecision,
  });
  assert.equal(forgedWasmRes.executed, false);
  assert.equal(forgedWasmRes.code, 'LICENSE_REVOKED');
});

test('CheckoutService: FREEBIE_ALREADY_CLAIMED omits raw listingId/DID and attaches structured details', () => {
  const { hub, actors } = createSeededHub();
  const freebie = hub.catalogService.searchListings({ freeOnly: true })[0];
  assert.ok(freebie, 'Expected seeded freebie listing');

  // 1. Claim once for self
  hub.checkoutService.addToCart({ buyerDid: actors.buyerMaya.did, listingId: freebie.listingId });
  hub.checkoutService.checkoutCart({ buyerDid: actors.buyerMaya.did });

  // 2. Duplicate self-claim fails with plain language and structured details
  const cartAfterAdd = hub.checkoutService.addToCart({
    buyerDid: actors.buyerMaya.did,
    listingId: freebie.listingId,
  });
  const duplicateCartItemId = cartAfterAdd.items[0].cartItemId;

  assert.throws(
    () => hub.checkoutService.checkoutCart({ buyerDid: actors.buyerMaya.did }),
    (err) => {
      assert.equal(err.code, 'FREEBIE_ALREADY_CLAIMED');
      assert.ok(err.message.includes(freebie.title), `Expected listing title in message: ${err.message}`);
      assert.equal(err.message.includes('did:key'), false, `Message must not leak did:key: ${err.message}`);
      assert.equal(
        err.message.includes(freebie.listingId),
        false,
        `Message must not leak raw listingId: ${err.message}`,
      );
      assert.deepEqual(err.details, {
        listingId: freebie.listingId,
        listingTitle: freebie.title,
        cartItemId: duplicateCartItemId,
        isGift: false,
      });
      return true;
    },
  );
  hub.checkoutService.clearCart(actors.buyerMaya.did);

  // 3. Duplicate gift-in-cart for another recipient sets isGift: true
  hub.checkoutService.addToCart({
    buyerDid: actors.buyerMaya.did,
    listingId: freebie.listingId,
    giftToDid: actors.friendDevon.did,
  });
  const secondGiftCart = hub.checkoutService.addToCart({
    buyerDid: actors.buyerMaya.did,
    listingId: freebie.listingId,
    giftToDid: actors.friendDevon.did,
  });
  const secondGiftCartItemId = secondGiftCart.items[1].cartItemId;

  assert.throws(
    () => hub.checkoutService.checkoutCart({ buyerDid: actors.buyerMaya.did }),
    (err) => {
      assert.equal(err.code, 'FREEBIE_ALREADY_CLAIMED');
      assert.ok(err.message.includes(freebie.title));
      assert.equal(err.message.includes('did:key'), false);
      assert.equal(err.message.includes(freebie.listingId), false);
      assert.deepEqual(err.details, {
        listingId: freebie.listingId,
        listingTitle: freebie.title,
        cartItemId: secondGiftCartItemId,
        isGift: true,
      });
      return true;
    },
  );
});

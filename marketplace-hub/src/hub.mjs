/**
 * ManagedMarketplaceHub — Composition root for the Linkpoint Worlds
 * Managed Reference Marketplace Hub with Federated DID Licenses.
 */

import path from 'node:path';
import { generateDidIdentity } from './crypto/did.mjs';
import { encryptAssetBundle } from './crypto/encryption.mjs';
import { createSignedProvenanceManifest } from './schemas/openSchemas.mjs';
import { PinnedBlobStore } from './services/blobStore.mjs';
import { MediaStore } from './services/mediaStore.mjs';
import { DelegatedPaymentGateway } from './services/paymentGateway.mjs';
import { PayoutService, DEFAULT_COMMISSION_SCHEDULE } from './services/payoutService.mjs';
import { CatalogService } from './services/catalogService.mjs';
import { DemoService } from './services/demoService.mjs';
import { RevocationService } from './services/revocationService.mjs';
import { CheckoutService } from './services/checkoutService.mjs';
import { FederatedWorldVerifier } from './services/worldVerifier.mjs';
import { AuthService } from './services/authService.mjs';

export class ManagedMarketplaceHub {
  constructor({ commissionSchedule = DEFAULT_COMMISSION_SCHEDULE, dataDir = null } = {}) {
    this.dataDir = dataDir ? path.resolve(dataDir) : null;
    this.hubIdentity = generateDidIdentity('linkpoint-managed-hub');
    this.blobStore = new PinnedBlobStore({
      storageDir: this.dataDir ? path.join(this.dataDir, 'blobs') : null,
    });
    this.mediaStore = new MediaStore({
      storageDir: this.dataDir ? path.join(this.dataDir, 'media') : null,
    });
    this.paymentGateway = new DelegatedPaymentGateway();
    this.payoutService = new PayoutService({
      paymentGateway: this.paymentGateway,
      schedule: commissionSchedule,
    });
    this.catalogService = new CatalogService({
      blobStore: this.blobStore,
      payoutService: this.payoutService,
    });
    this.demoService = new DemoService({
      hubIdentity: this.hubIdentity,
      catalogService: this.catalogService,
      blobStore: this.blobStore,
    });
    this.revocationService = new RevocationService({
      hubIdentity: this.hubIdentity,
      paymentGateway: this.paymentGateway,
      payoutService: this.payoutService,
    });
    this.checkoutService = new CheckoutService({
      hubIdentity: this.hubIdentity,
      catalogService: this.catalogService,
      blobStore: this.blobStore,
      paymentGateway: this.paymentGateway,
      payoutService: this.payoutService,
      revocationService: this.revocationService,
    });
    this.revocationService.attachCheckoutService(this.checkoutService);

    // Reference independent third-party world + remote WASM host verifier
    this.worldVerifier = new FederatedWorldVerifier({
      worldName: 'Aetheris Ring World (Independent Federated Host)',
      trustedHubDid: this.hubIdentity.did,
      keyProvider: (assetHash) => this.blobStore.getContentKeyForAuthorizedLicense(assetHash),
    });

    this.authService = new AuthService();

    /** @type {Map<string, { label: string, did: string, publicKey: object }>} did -> public identity metadata (never stores privateKey) */
    this.identities = new Map();
  }

  registerIdentity(label, { role = 'user' } = {}) {
    const id = generateDidIdentity(label);
    this.authService.assignRole(id.did, role);
    this.identities.set(id.did, {
      label: id.label,
      did: id.did,
      publicKey: id.publicKey,
    });
    return id;
  }

  /**
   * Helper for creators to encrypt a raw mesh in client memory, sign the
   * provenance manifest with their DID, and publish to the hub.
   */
  signAndPublishAsCreator({
    creatorIdentity,
    rawMeshBytes,
    assetFormat = 'glb',
    title,
    description,
    category,
    maturityRating = 'General',
    priceCents,
    permissions,
    demoEnabled = true,
    wasmScriptId = null,
    previewMeshSpec = null,
    tags = [],
    thumbnailUrl = null,
    galleryImages = [],
    createdAt = null,
  }) {
    const encrypted = encryptAssetBundle(rawMeshBytes);
    const provenanceManifest = createSignedProvenanceManifest({
      creatorIdentity,
      assetHash: encrypted.blake3Hash,
      assetFormat,
      encryptedSizeBytes: encrypted.sizeBytes,
      title,
      permissions,
      demoEnabled,
      wasmScriptId,
    });

    return this.catalogService.publishListing({
      title,
      description,
      category,
      maturityRating,
      priceCents,
      permissions,
      demoEnabled,
      wasmScriptId,
      previewMeshSpec,
      tags,
      thumbnailUrl,
      galleryImages,
      encryptedBlobBytes: encrypted.blobBytes,
      contentKeyBase64Url: encrypted.keyBase64Url,
      assetFormat,
      provenanceManifest,
      createdAt,
    });
  }

  /**
   * Helper for creators to encrypt a patched mesh in client memory, sign a fresh
   * provenance manifest with their DID, and publish a new version of an existing listing.
   */
  signAndPublishListingVersionAsCreator({
    creatorIdentity,
    listingId,
    rawMeshBytes,
    assetFormat,
    wasmScriptId,
    previewMeshSpec = null,
    releaseNotes = '',
  }) {
    const existing = this.catalogService.getListing(listingId);
    if (!existing) {
      const err = new Error(`Listing not found: ${listingId}`);
      err.code = 'LISTING_NOT_FOUND';
      throw err;
    }

    const resolvedFormat = assetFormat || existing.assetFormat || 'glb';
    const resolvedWasmScriptId =
      wasmScriptId !== undefined ? wasmScriptId || null : existing.wasmScriptId;

    const encrypted = encryptAssetBundle(rawMeshBytes);
    const provenanceManifest = createSignedProvenanceManifest({
      creatorIdentity,
      assetHash: encrypted.blake3Hash,
      assetFormat: resolvedFormat,
      encryptedSizeBytes: encrypted.sizeBytes,
      title: existing.title,
      permissions: existing.permissions,
      demoEnabled: existing.demoEnabled,
      wasmScriptId: resolvedWasmScriptId,
    });

    return this.catalogService.publishListingVersion({
      listingId,
      requesterDid: creatorIdentity.did,
      encryptedBlobBytes: encrypted.blobBytes,
      contentKeyBase64Url: encrypted.keyBase64Url,
      assetFormat: resolvedFormat,
      provenanceManifest,
      wasmScriptId: resolvedWasmScriptId,
      previewMeshSpec,
      releaseNotes,
    });
  }
}

/**
 * Creates a pre-seeded ManagedMarketplaceHub with realistic creators, buyer,
 * gift friend, encrypted signed 3D listings, and initial reviews.
 */
export function createSeededHub({ dataDir = null, commissionSchedule = DEFAULT_COMMISSION_SCHEDULE } = {}) {
  const hub = new ManagedMarketplaceHub({ dataDir, commissionSchedule });

  const creatorNova = hub.registerIdentity('Nova Atelier');
  const creatorKestrel = hub.registerIdentity('Kestrel Foundry');
  const buyerMaya = hub.registerIdentity('Maya Explorer');
  const friendDevon = hub.registerIdentity('Devon (Gift Recipient)');
  const operator = hub.registerIdentity('Hub Operator', { role: 'operator' });
  const worldHost = hub.registerIdentity('Aetheris Ring World Host', { role: 'world_host' });

  hub.catalogService.registerStorefront({
    creatorDid: creatorNova.did,
    name: 'Nova Atelier',
    slug: 'nova-atelier',
    bio: 'Fitted cyber-wearables and animated mesh fashion signed with Ed25519 provenance.',
  });
  hub.catalogService.registerStorefront({
    creatorDid: creatorKestrel.did,
    name: 'Kestrel Foundry',
    slug: 'kestrel-foundry',
    bio: 'Manifold-aware scripted vehicles, kinetic props, and remote WASM interactive gear.',
  });

  // Synthetic binary payloads representing raw 3D mesh assets prior to client-side encryption
  const makeSyntheticGlb = (name) =>
    Buffer.concat([
      Buffer.from('glTF', 'ascii'),
      Buffer.from([0x02, 0x00, 0x00, 0x00]),
      Buffer.from(JSON.stringify({ asset: { version: '2.0', generator: 'Linkpoint Creator Tool' }, mesh: name }), 'utf8'),
    ]);

  const baseTimeMs = Date.now();

  const listing1 = hub.signAndPublishAsCreator({
    creatorIdentity: creatorNova,
    rawMeshBytes: makeSyntheticGlb('Solstice Holo-Visor'),
    assetFormat: 'glb',
    title: 'Solstice Holo-Visor (Rigged Wearable)',
    description:
      'Featherweight rigged cyber-visor with reactive HUD shaders. Includes volatile RAM try-on demo and portable DID license.',
    category: 'Wearables',
    maturityRating: 'General',
    priceCents: 1499,
    permissions: { copy: true, modify: true, transfer: false },
    demoEnabled: true,
    wasmScriptId: 'wasm_visor_hud_v2',
    previewMeshSpec: { shape: 'visor', accentColor: '#38bdf8', vertices: 4280, lods: 3 },
    tags: ['cyberpunk', 'visor', 'hud', 'rigged'],
    createdAt: new Date(baseTimeMs - 1000).toISOString(),
  });

  const listing2 = hub.signAndPublishAsCreator({
    creatorIdentity: creatorKestrel,
    rawMeshBytes: makeSyntheticGlb('Orbital Hover-Skiff'),
    assetFormat: 'glb',
    title: 'Orbital Hover-Skiff (WASM Scripted)',
    description:
      'Parallel-transport manifold glider powered by split-execution remote WASM flight physics. Works on sphere and ring worlds.',
    category: 'Vehicles',
    maturityRating: 'General',
    priceCents: 2999,
    permissions: { copy: true, modify: false, transfer: false },
    demoEnabled: true,
    wasmScriptId: 'wasm_skiff_flight_v1',
    previewMeshSpec: { shape: 'skiff', accentColor: '#a855f7', vertices: 12450, lods: 4 },
    tags: ['hovercraft', 'flight', 'glider', 'sci-fi'],
    createdAt: new Date(baseTimeMs - 2000).toISOString(),
  });

  const listing3 = hub.signAndPublishAsCreator({
    creatorIdentity: creatorNova,
    rawMeshBytes: makeSyntheticGlb('Velvet Starlight Cloak'),
    assetFormat: 'glb',
    title: 'Velvet Starlight Cloak (Transferable Gift Edition)',
    description:
      'Draped cloth wearable with subtle emissive constellations. Transfer-enabled for gifting across federated worlds.',
    category: 'Wearables',
    maturityRating: 'Moderate',
    priceCents: 1850,
    permissions: { copy: false, modify: true, transfer: true },
    demoEnabled: true,
    wasmScriptId: null,
    previewMeshSpec: { shape: 'cloak', accentColor: '#f472b6', vertices: 8920, lods: 3 },
    tags: ['cloak', 'fashion', 'constellation', 'giftable'],
    createdAt: new Date(baseTimeMs - 3000).toISOString(),
  });

  const listing4 = hub.signAndPublishAsCreator({
    creatorIdentity: creatorKestrel,
    rawMeshBytes: makeSyntheticGlb('Neon Spire Pavilion'),
    assetFormat: 'glb',
    title: 'Neon Spire Pavilion (Manifold Dome)',
    description:
      'Curvature-adapted glass pavilion designed for 64m sphere planets with remote WASM lighting scenes.',
    category: 'Architecture',
    maturityRating: 'General',
    priceCents: 2400,
    permissions: { copy: true, modify: true, transfer: false },
    demoEnabled: false,
    wasmScriptId: 'wasm_pavilion_lights_v1',
    previewMeshSpec: { shape: 'dome', accentColor: '#34d399', vertices: 15800, lods: 4 },
    tags: ['pavilion', 'dome', 'glass', 'lighting'],
    createdAt: new Date(baseTimeMs - 4000).toISOString(),
  });

  const listing5 = hub.signAndPublishAsCreator({
    creatorIdentity: creatorNova,
    rawMeshBytes: makeSyntheticGlb('Starter Holo-Beacon'),
    assetFormat: 'glb',
    title: 'Starter Holo-Beacon (Promotional Freebie)',
    description:
      'Free welcome beacon prop for new explorers. Zero processor fees with a full offline-verifiable DID license receipt.',
    category: 'Architecture',
    maturityRating: 'General',
    priceCents: 0,
    permissions: { copy: true, modify: true, transfer: false },
    demoEnabled: true,
    wasmScriptId: null,
    previewMeshSpec: { shape: 'beacon', accentColor: '#4ade80', vertices: 1640, lods: 2 },
    tags: ['freebie', 'starter', 'beacon', 'prop'],
    createdAt: new Date(baseTimeMs - 5000).toISOString(),
  });

  hub.catalogService.addReview({
    listingId: listing1.listingId,
    buyerDid: friendDevon.did,
    buyerName: 'Devon',
    rating: 5,
    comment: 'Tried the RAM demo first — zero clipping on my avatar and instant DID receipt after checkout.',
    verifiedPurchase: true,
  });

  hub.catalogService.addReview({
    listingId: listing2.listingId,
    buyerDid: friendDevon.did,
    buyerName: 'Devon',
    rating: 4,
    comment: 'Glides smoothly over the poles! Remote WASM flight script responds crisply.',
    verifiedPurchase: true,
  });

  return {
    hub,
    actors: {
      creatorNova,
      creatorKestrel,
      buyerMaya,
      friendDevon,
      operator,
      worldHost,
    },
    listings: [listing1, listing2, listing3, listing4, listing5],
  };
}

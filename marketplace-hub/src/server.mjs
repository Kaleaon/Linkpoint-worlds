/**
 * HTTP API & Web UI Server for the Linkpoint Worlds Managed Hub.
 */

import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createSeededHub } from './hub.mjs';
import { assertNoRawCardData } from './services/paymentGateway.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PUBLIC_DIR = path.join(__dirname, 'public');

const MIME_TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
};

const STATIC_SECURITY_HEADERS = {
  'Content-Security-Policy':
    "default-src 'self'; script-src 'self'; object-src 'none'; base-uri 'self'",
  'X-Content-Type-Options': 'nosniff',
};

function sendJson(res, status, data, extraHeaders = {}) {
  const body = JSON.stringify(data, null, 2);
  res.writeHead(status, {
    'Content-Type': 'application/json; charset=utf-8',
    'Content-Length': Buffer.byteLength(body),
    ...extraHeaders,
  });
  res.end(body);
}

async function readJsonBody(req) {
  const chunks = [];
  for await (const chunk of req) {
    chunks.push(chunk);
  }
  const raw = Buffer.concat(chunks).toString('utf8').trim();
  if (!raw) return {};
  try {
    return JSON.parse(raw);
  } catch {
    const err = new Error('Invalid JSON request body');
    err.statusCode = 400;
    throw err;
  }
}

function errorStatus(err) {
  if (err.statusCode) return err.statusCode;
  const map = {
    RAW_UNENCRYPTED_ASSET_REJECTED: 400,
    INVALID_ENCRYPTED_ENVELOPE: 400,
    INVALID_PROVENANCE_SIGNATURE: 400,
    PROVENANCE_HASH_MISMATCH: 400,
    INVALID_MATURITY_RATING: 400,
    INVALID_PRICE: 400,
    INVALID_RATING: 400,
    INVALID_DID: 400,
    INVALID_GIFT_DID: 400,
    EMPTY_CART: 400,
    RAW_CARD_DATA_REJECTED: 400,
    INVALID_PAYMENT_TOKEN: 400,
    DEMO_DISABLED: 403,
    INVALID_DEMO_TOKEN: 401,
    UNAUTHORIZED_REDELIVERY: 403,
    UNAUTHORIZED_REFUND: 403,
    LICENSE_REVOKED: 403,
    ESCROW_WINDOW_EXPIRED: 409,
    ALREADY_REVOKED: 409,
    PAYMENT_DECLINED: 402,
    LISTING_NOT_FOUND: 404,
    BLOB_NOT_FOUND: 404,
    LICENSE_NOT_FOUND: 404,
    DEMO_SESSION_NOT_FOUND: 404,
  };
  return map[err.code] || 500;
}

export function createHubServer(seeded = createSeededHub()) {
  const { hub, actors } = seeded;

  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url, `http://${req.headers.host || 'localhost'}`);
      const pathname = url.pathname;
      const method = req.method || 'GET';

      // --- API Routes ---
      if (pathname === '/api/bootstrap' && method === 'GET') {
        return sendJson(res, 200, {
          hubDid: hub.hubIdentity.did,
          worldName: hub.worldVerifier.worldName,
          commissionSchedule: hub.payoutService.getCommissionSchedule(),
          actors: {
            buyer: { label: actors.buyerMaya.label, did: actors.buyerMaya.did },
            friend: { label: actors.friendDevon.label, did: actors.friendDevon.did },
            creators: [
              {
                label: actors.creatorNova.label,
                did: actors.creatorNova.did,
                slug: 'nova-atelier',
              },
              {
                label: actors.creatorKestrel.label,
                did: actors.creatorKestrel.did,
                slug: 'kestrel-foundry',
              },
            ],
          },
          storefronts: hub.catalogService.listStorefronts(),
        });
      }

      // Catalog search & listings
      if (pathname === '/api/listings' && method === 'GET') {
        const filters = {
          q: url.searchParams.get('q') || undefined,
          category: url.searchParams.get('category') || undefined,
          maturityRating: url.searchParams.get('maturityRating') || undefined,
          copy: url.searchParams.get('copy') || undefined,
          modify: url.searchParams.get('modify') || undefined,
          transfer: url.searchParams.get('transfer') || undefined,
          demoOnly: url.searchParams.get('demoOnly') || undefined,
          storefront: url.searchParams.get('storefront') || undefined,
        };
        return sendJson(res, 200, {
          listings: hub.catalogService.searchListings(filters),
          storefronts: hub.catalogService.listStorefronts(),
        });
      }

      if (pathname === '/api/listings' && method === 'POST') {
        const body = await readJsonBody(req);
        if (body.signWithSandboxCreatorDid) {
          const creatorIdentity = hub.identities.get(body.signWithSandboxCreatorDid);
          if (!creatorIdentity) {
            return sendJson(res, 404, { error: 'Unknown sandbox creator DID' });
          }
          const rawMeshBytes = Buffer.from(
            body.rawMeshText || `synthetic-mesh:${body.title || 'untitled'}`,
            'utf8',
          );
          const listing = hub.signAndPublishAsCreator({
            creatorIdentity,
            rawMeshBytes,
            assetFormat: body.assetFormat || 'glb',
            title: body.title,
            description: body.description || '',
            category: body.category || 'Wearables',
            maturityRating: body.maturityRating || 'General',
            priceCents: Number(body.priceCents),
            permissions: body.permissions || { copy: true, modify: false, transfer: false },
            demoEnabled: body.demoEnabled !== false,
            wasmScriptId: body.wasmScriptId || null,
            previewMeshSpec: body.previewMeshSpec || { shape: 'visor', accentColor: '#38bdf8' },
          });
          return sendJson(res, 201, { listing });
        }

        // Direct signed upload path (validates provenance signature & encrypted blob)
        const listing = hub.catalogService.publishListing({
          ...body,
          encryptedBlobBytes: Buffer.from(body.encryptedBlobBase64 || '', 'base64'),
        });
        return sendJson(res, 201, { listing });
      }

      // Reviews
      const reviewMatch = pathname.match(/^\/api\/listings\/([^/]+)\/reviews$/);
      if (reviewMatch && method === 'POST') {
        const listingId = reviewMatch[1];
        const body = await readJsonBody(req);
        const buyerDid = body.buyerDid || actors.buyerMaya.did;
        const verifiedPurchase = hub.checkoutService.hasActivePurchase(buyerDid, listingId);
        const review = hub.catalogService.addReview({
          listingId,
          buyerDid,
          buyerName: body.buyerName || 'Maya Explorer',
          rating: Number(body.rating),
          comment: body.comment,
          verifiedPurchase,
        });
        return sendJson(res, 201, { review });
      }

      // RAM-only Demo session & stream
      if (pathname === '/api/demos/session' && method === 'POST') {
        const body = await readJsonBody(req);
        const session = hub.demoService.createDemoSession({
          listingId: body.listingId,
          viewerDid: body.viewerDid || actors.buyerMaya.did,
          ttlSeconds: body.ttlSeconds ? Number(body.ttlSeconds) : 300,
        });
        const stream = hub.demoService.streamDemoAsset(session.token);
        return sendJson(res, 200, { session, stream }, stream.headers);
      }

      // Cart
      if (pathname === '/api/cart' && method === 'GET') {
        const buyerDid = url.searchParams.get('buyerDid') || actors.buyerMaya.did;
        return sendJson(res, 200, { cart: hub.checkoutService.getCart(buyerDid) });
      }
      if (pathname === '/api/cart/items' && method === 'POST') {
        const body = await readJsonBody(req);
        const cart = hub.checkoutService.addToCart({
          buyerDid: body.buyerDid || actors.buyerMaya.did,
          listingId: body.listingId,
          giftToDid: body.giftToDid || null,
        });
        return sendJson(res, 200, { cart });
      }
      const cartItemMatch = pathname.match(/^\/api\/cart\/items\/([^/]+)$/);
      if (cartItemMatch && method === 'DELETE') {
        const buyerDid = url.searchParams.get('buyerDid') || actors.buyerMaya.did;
        const cart = hub.checkoutService.removeFromCart({
          buyerDid,
          cartItemId: cartItemMatch[1],
        });
        return sendJson(res, 200, { cart });
      }

      // Checkout
      if (pathname === '/api/checkout' && method === 'POST') {
        const body = await readJsonBody(req);
        assertNoRawCardData(body);
        const result = hub.checkoutService.checkoutCart({
          buyerDid: body.buyerDid || actors.buyerMaya.did,
          paymentMethodToken: body.paymentMethodToken || 'pm_tok_visa_4242',
          rawRequestPayload: body,
        });
        return sendJson(res, 201, result);
      }

      // Orders & Inventory
      if (pathname === '/api/orders' && method === 'GET') {
        const buyerDid = url.searchParams.get('buyerDid') || actors.buyerMaya.did;
        return sendJson(res, 200, {
          orders: hub.checkoutService.getOrdersForBuyer(buyerDid),
          inventory: hub.checkoutService.getInventoryForDid(buyerDid),
        });
      }

      // Self-service redelivery from pinned iroh-blobs mirror
      const redeliveryMatch = pathname.match(/^\/api\/licenses\/([^/]+)\/redeliver$/);
      if (redeliveryMatch && method === 'POST') {
        const body = await readJsonBody(req);
        const delivery = hub.checkoutService.requestRedelivery({
          licenseId: redeliveryMatch[1],
          requesterDid: body.requesterDid || actors.buyerMaya.did,
        });
        return sendJson(res, 200, delivery, delivery.encryptedStream.headers);
      }

      // Refund & Revocation
      const refundMatch = pathname.match(/^\/api\/licenses\/([^/]+)\/refund$/);
      if (refundMatch && method === 'POST') {
        const body = await readJsonBody(req);
        const result = hub.revocationService.processRefundOrChargeback({
          licenseId: refundMatch[1],
          requesterDid: body.requesterDid || actors.buyerMaya.did,
          reason: body.reason === 'chargeback' ? 'chargeback' : 'refund',
          notes: body.notes || 'Buyer requested refund within escrow window',
        });
        return sendJson(res, 200, result);
      }

      // Public Signed Cryptographic Revocation List (CRL)
      if (pathname === '/api/revocations' && method === 'GET') {
        return sendJson(res, 200, {
          revocationList: hub.revocationService.getSignedRevocationList(),
        });
      }

      // Creator Node Online/Offline Toggle (demonstrates pinned mirror resilience)
      if (pathname === '/api/creators/node-status' && method === 'POST') {
        const body = await readJsonBody(req);
        hub.blobStore.setCreatorNodeStatus(body.creatorDid, Boolean(body.online));
        return sendJson(res, 200, {
          creatorDid: body.creatorDid,
          online: hub.blobStore.isCreatorNodeOnline(body.creatorDid),
        });
      }

      // Creator Payouts & Fee Schedule
      if (pathname === '/api/creators/payouts' && method === 'GET') {
        const creatorDid = url.searchParams.get('creatorDid') || actors.creatorNova.did;
        return sendJson(res, 200, hub.payoutService.getCreatorSummary(creatorDid));
      }
      if (pathname === '/api/creators/payouts/run' && method === 'POST') {
        const body = await readJsonBody(req);
        // Optional fastForwardDays lets operators/demos clear escrow window on demand
        const offsetMs = Number(body.fastForwardDays || 0) * 24 * 3600 * 1000;
        const executed = hub.payoutService.runAutomatedPayouts({
          creatorDid: body.creatorDid || null,
          nowMs: Date.now() + offsetMs,
        });
        return sendJson(res, 200, { executed });
      }

      // Federated World & Remote WASM Host Verifier
      if (pathname === '/api/world/verify' && method === 'POST') {
        const body = await readJsonBody(req);
        const licRecord = body.licenseId ? hub.checkoutService.getLicense(body.licenseId) : null;
        const receipt = body.licenseReceipt || licRecord?.receipt;
        const signedCrl = body.signedCrl || hub.revocationService.getSignedRevocationList();
        const presenterDid = body.presenterDid || receipt?.buyerDid;

        const keyResult = hub.worldVerifier.requestDecryptionKey({
          licenseReceipt: receipt,
          signedCrl,
          presenterDid,
          assetHash: receipt?.assetHash,
        });
        const wasmResult = hub.worldVerifier.executeRemoteWasmScript({
          licenseReceipt: receipt,
          signedCrl,
          presenterDid,
          scriptId: body.scriptId || receipt?.wasmScriptId || 'wasm_runtime_v1',
          action: body.action || 'activate_wearable',
        });
        return sendJson(res, 200, {
          worldName: hub.worldVerifier.worldName,
          decryptionKeyCheck: keyResult,
          remoteWasmCheck: wasmResult,
        });
      }

      // --- Static Web UI ---
      if (method === 'GET') {
        const safePath = pathname === '/' ? '/index.html' : pathname;
        const filePath = path.resolve(PUBLIC_DIR, `.${safePath}`);
        if (filePath.startsWith(PUBLIC_DIR) && fs.existsSync(filePath) && fs.statSync(filePath).isFile()) {
          const ext = path.extname(filePath);
          const content = fs.readFileSync(filePath);
          res.writeHead(200, {
            'Content-Type': MIME_TYPES[ext] || 'application/octet-stream',
            'Content-Length': content.length,
            ...STATIC_SECURITY_HEADERS,
          });
          return res.end(content);
        }
      }

      return sendJson(res, 404, { error: 'Not Found' });
    } catch (err) {
      return sendJson(res, errorStatus(err), {
        error: err.message || 'Internal Server Error',
        code: err.code || 'INTERNAL_ERROR',
      });
    }
  });

  return { server, hub, actors };
}

// Start directly when executed as `node src/server.mjs`
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const port = Number(process.env.PORT || 4173);
  const { server, hub } = createHubServer();
  server.listen(port, '127.0.0.1', () => {
    console.log(`Linkpoint Worlds Managed Hub listening on http://127.0.0.1:${port}`);
    console.log(`Hub DID: ${hub.hubIdentity.did}`);
  });
}

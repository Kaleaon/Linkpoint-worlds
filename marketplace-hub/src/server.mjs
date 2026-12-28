/**
 * HTTP API & Web UI Server for the Linkpoint Worlds Managed Hub.
 */

import crypto from 'node:crypto';
import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createSeededHub } from './hub.mjs';
import { codedError } from './errors.mjs';
import { assertNoRawCardData } from './services/paymentGateway.mjs';
import { normalizeAssetFormat } from './services/catalogService.mjs';

const DEFAULT_MAX_JSON_BYTES = 2 * 1024 * 1024; // 2 MiB
const DEFAULT_MAX_BLOB_BYTES = 50 * 1024 * 1024; // 50 MiB
const DEFAULT_MAX_IMAGE_BYTES = 5 * 1024 * 1024; // 5 MiB

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PUBLIC_DIR = path.join(__dirname, 'public');
const CRYPTO_DIR = path.join(__dirname, 'crypto');

const MIME_TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.mjs': 'application/javascript; charset=utf-8',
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

function etagMatches(ifNoneMatchHeader, currentEtag) {
  if (typeof ifNoneMatchHeader !== 'string' || !ifNoneMatchHeader.trim()) {
    return false;
  }
  const trimmed = ifNoneMatchHeader.trim();
  if (trimmed === '*') {
    return true;
  }
  const normalizedTarget = currentEtag.replace(/^W\//, '');
  return trimmed
    .split(',')
    .map((part) => part.trim().replace(/^W\//, ''))
    .some((tag) => tag === normalizedTarget);
}

async function readRawBody(req, { maxBytes = DEFAULT_MAX_JSON_BYTES } = {}) {
  const contentLengthHeader = req.headers['content-length'];
  if (contentLengthHeader !== undefined) {
    const declaredLength = Number(contentLengthHeader);
    if (Number.isFinite(declaredLength) && declaredLength > maxBytes) {
      throw codedError(
        'PAYLOAD_TOO_LARGE',
        `Request payload exceeds maximum allowed size of ${maxBytes} bytes`,
        413,
      );
    }
  }
  const chunks = [];
  let totalBytes = 0;
  for await (const chunk of req) {
    totalBytes += chunk.length;
    if (totalBytes > maxBytes) {
      throw codedError(
        'PAYLOAD_TOO_LARGE',
        `Request payload exceeds maximum allowed size of ${maxBytes} bytes`,
        413,
      );
    }
    chunks.push(chunk);
  }
  return Buffer.concat(chunks, totalBytes);
}

function parseJsonBuffer(rawBuf) {
  const raw = rawBuf.toString('utf8').trim();
  if (!raw) return {};
  try {
    return JSON.parse(raw);
  } catch {
    const err = new Error('Invalid JSON request body');
    err.statusCode = 400;
    throw err;
  }
}

async function readJsonBody(req, { maxBytes = DEFAULT_MAX_JSON_BYTES } = {}) {
  const rawBuf = await readRawBody(req, { maxBytes });
  return parseJsonBuffer(rawBuf);
}

function extractBearerToken(req) {
  const header = req.headers.authorization;
  if (typeof header !== 'string') return null;
  const match = header.match(/^Bearer\s+(.+)$/i);
  return match ? match[1].trim() : null;
}

function assertDidMatchesAuth(suppliedDid, auth, { allowOperator = false } = {}) {
  if (suppliedDid && suppliedDid !== auth.did) {
    if (allowOperator && auth.role === 'operator') {
      return suppliedDid;
    }
    throw codedError(
      'FORBIDDEN_DID_MISMATCH',
      'Authenticated DID does not match requested identity',
      403,
    );
  }
  return suppliedDid || auth.did;
}

function errorStatus(err) {
  if (err.statusCode) return err.statusCode;
  const map = {
    UNAUTHORIZED: 401,
    INVALID_CHALLENGE: 401,
    FORBIDDEN: 403,
    FORBIDDEN_DID_MISMATCH: 403,
    FORBIDDEN_CREATOR_MISMATCH: 403,
    FORBIDDEN_CHARGEBACK_ROLE: 403,
    FORBIDDEN_OPERATOR_ONLY: 403,
    FORBIDDEN_LICENSE_ACCESS: 403,
    SANDBOX_SIGNING_DISABLED: 403,
    UNAUTHORIZED_CHARGEBACK: 403,
    INVALID_REFUND_REASON: 400,
    INVALID_SINCE_VERSION: 400,
    PRESENTER_DID_REQUIRED: 400,
    RAW_UNENCRYPTED_ASSET_REJECTED: 400,
    INVALID_ENCRYPTED_ENVELOPE: 400,
    INVALID_ASSET_FORMAT: 400,
    INVALID_CONTENT_KEY: 400,
    INVALID_IMAGE_FORMAT: 400,
    INVALID_MEDIA_URL: 400,
    PAYLOAD_TOO_LARGE: 413,
    INVALID_PROVENANCE_SIGNATURE: 400,
    PROVENANCE_HASH_MISMATCH: 400,
    INVALID_MATURITY_RATING: 400,
    INVALID_PRICE: 400,
    INVALID_LISTING_STATUS: 400,
    INVALID_LISTING_UPDATE: 400,
    INVALID_VERSION: 400,
    INVALID_RATING: 400,
    INVALID_DID: 400,
    INVALID_GIFT_DID: 400,
    INVALID_GIFT_MESSAGE: 400,
    EMPTY_CART: 400,
    RAW_CARD_DATA_REJECTED: 400,
    INVALID_PAYMENT_TOKEN: 400,
    DEMO_DISABLED: 403,
    INVALID_DEMO_TOKEN: 401,
    UNAUTHORIZED_REDELIVERY: 403,
    UNAUTHORIZED_REFUND: 403,
    LICENSE_REVOKED: 403,
    LISTING_UNLISTED: 409,
    ESCROW_WINDOW_EXPIRED: 409,
    ALREADY_REVOKED: 409,
    FREEBIE_ALREADY_CLAIMED: 409,
    FREE_LICENSE_NON_REFUNDABLE: 400,
    PAYMENT_DECLINED: 402,
    LISTING_NOT_FOUND: 404,
    VERSION_NOT_FOUND: 404,
    BLOB_NOT_FOUND: 404,
    MEDIA_NOT_FOUND: 404,
    LICENSE_NOT_FOUND: 404,
    DEMO_SESSION_NOT_FOUND: 404,
  };
  return map[err.code] || 500;
}

export function createHubServer(seeded = createSeededHub(), options = {}) {
  const { hub, actors } = seeded;
  const maxJsonBytes = Number(options.maxJsonBytes) || DEFAULT_MAX_JSON_BYTES;
  const maxBlobBytes = Number(options.maxBlobBytes) || DEFAULT_MAX_BLOB_BYTES;
  const maxImageBytes = Number(options.maxImageBytes) || DEFAULT_MAX_IMAGE_BYTES;
  const readJson = (req) => readJsonBody(req, { maxBytes: maxJsonBytes });
  const allowSandboxSigning =
    options.allowSandboxSigning === true ||
    process.env.LINKPOINT_ALLOW_SANDBOX_SIGNING === 'true';

  // Opt-in local-only sandbox signing lookup (empty when allowSandboxSigning is false)
  const sandboxIdentities = new Map();
  if (allowSandboxSigning && actors) {
    for (const actor of Object.values(actors)) {
      if (actor && actor.did && actor.privateKey) {
        sandboxIdentities.set(actor.did, actor);
      }
    }
  }

  function authenticateRequest(req) {
    const token = extractBearerToken(req);
    if (!token) {
      return { valid: false, reason: 'Missing Authorization Bearer token' };
    }
    const result = hub.authService.verifyBearerToken(token);
    if (!result.valid) {
      return result;
    }
    req.auth = result.auth;
    return result;
  }

  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url, `http://${req.headers.host || 'localhost'}`);
      const pathname = url.pathname;
      const method = req.method || 'GET';

      // --- Public Auth Routes ---
      if (pathname === '/api/auth/challenge' && method === 'POST') {
        const body = await readJson(req);
        const challenge = hub.authService.issueChallenge(body.did);
        return sendJson(res, 200, challenge);
      }

      if (pathname === '/api/auth/verify' && method === 'POST') {
        const body = await readJson(req);
        const signedChallenge = body.signedChallenge || body;
        const session = hub.authService.verifyChallengeAndIssueToken(signedChallenge);
        return sendJson(res, 200, session);
      }

      // --- Payment Processor Webhook / Operator Chargeback Route ---
      if (pathname === '/api/webhooks/chargeback' && method === 'POST') {
        const rawBuf = await readRawBody(req, { maxBytes: maxJsonBytes });
        const sigHeader = req.headers['x-payment-webhook-signature'];
        let actorRole = null;
        let requesterDid = null;

        if (typeof sigHeader === 'string' && hub.authService.verifyWebhookSignature(rawBuf, sigHeader)) {
          actorRole = 'payment_processor';
          requesterDid = 'payment-processor-webhook';
        } else {
          const authCheck = authenticateRequest(req);
          if (!authCheck.valid) {
            return sendJson(
              res,
              401,
              { error: 'Valid webhook HMAC signature or operator bearer token required', code: 'UNAUTHORIZED' },
              { 'WWW-Authenticate': 'Bearer' },
            );
          }
          if (req.auth.role !== 'operator') {
            return sendJson(res, 403, {
              error: 'Chargeback webhook requires payment processor signature or operator role',
              code: 'FORBIDDEN_CHARGEBACK_ROLE',
            });
          }
          actorRole = 'operator';
          requesterDid = req.auth.did;
        }

        const body = parseJsonBuffer(rawBuf);
        const result = hub.revocationService.processRefundOrChargeback({
          licenseId: body.licenseId,
          requesterDid,
          reason: 'chargeback',
          notes: body.notes || 'Payment processor chargeback',
          actorRole,
        });
        return sendJson(res, 200, result);
      }

      // --- Public Read-Only API Routes ---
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

      // Catalog search & listings (public read-only; includeUnlisted requires creator/operator auth)
      if (pathname === '/api/listings' && method === 'GET') {
        const wantUnlisted = url.searchParams.get('includeUnlisted') === 'true';
        let storefrontFilter = url.searchParams.get('storefront') || undefined;

        if (wantUnlisted) {
          const authCheck = authenticateRequest(req);
          if (!authCheck.valid) {
            return sendJson(
              res,
              401,
              { error: 'Authentication required to include unlisted listings', code: 'UNAUTHORIZED' },
              { 'WWW-Authenticate': 'Bearer' },
            );
          }
          if (req.auth.role !== 'operator') {
            if (storefrontFilter && storefrontFilter !== req.auth.did) {
              const sf = hub.catalogService.getStorefront(storefrontFilter);
              if (!sf || sf.creatorDid !== req.auth.did) {
                return sendJson(res, 403, {
                  error: 'Cannot view another creator\'s unlisted listings',
                  code: 'FORBIDDEN_CREATOR_MISMATCH',
                });
              }
            }
            storefrontFilter = req.auth.did;
          }
        }

        const minPriceParam = url.searchParams.get('minPriceCents');
        const maxPriceParam = url.searchParams.get('maxPriceCents');
        const filters = {
          q: url.searchParams.get('q') || undefined,
          tag: url.searchParams.get('tag') || undefined,
          category: url.searchParams.get('category') || undefined,
          maturityRating: url.searchParams.get('maturityRating') || undefined,
          copy: url.searchParams.get('copy') || undefined,
          modify: url.searchParams.get('modify') || undefined,
          transfer: url.searchParams.get('transfer') || undefined,
          demoOnly: url.searchParams.get('demoOnly') || undefined,
          storefront: storefrontFilter,
          includeUnlisted: wantUnlisted,
          sort: url.searchParams.get('sort') || undefined,
          minPriceCents: minPriceParam !== null && minPriceParam !== '' ? Number(minPriceParam) : undefined,
          maxPriceCents: maxPriceParam !== null && maxPriceParam !== '' ? Number(maxPriceParam) : undefined,
          freeOnly: url.searchParams.get('freeOnly') || undefined,
        };
        return sendJson(res, 200, {
          listings: hub.catalogService.searchListings(filters),
          storefronts: hub.catalogService.listStorefronts(),
        });
      }

      // Single listing detail (public for active listings; creator/operator/prior-buyer for unlisted)
      const listingGetMatch = pathname.match(/^\/api\/listings\/([^/]+)$/);
      if (listingGetMatch && method === 'GET') {
        const listingId = listingGetMatch[1];
        const listing = hub.catalogService.getListing(listingId);
        if (!listing) {
          return sendJson(res, 404, { error: `Listing not found: ${listingId}`, code: 'LISTING_NOT_FOUND' });
        }
        if (listing.status === 'unlisted') {
          const authCheck = authenticateRequest(req);
          if (!authCheck.valid) {
            return sendJson(
              res,
              401,
              { error: 'Authentication required to view an unlisted listing', code: 'UNAUTHORIZED' },
              { 'WWW-Authenticate': 'Bearer' },
            );
          }
          const isCreatorOrOp =
            req.auth.did === listing.creatorDid || req.auth.role === 'operator';
          const isPriorBuyer = hub.checkoutService.hasActivePurchase(req.auth.did, listingId);
          if (!isCreatorOrOp && !isPriorBuyer) {
            return sendJson(res, 403, {
              error: 'Not authorized to view this unlisted listing',
              code: 'FORBIDDEN_CREATOR_MISMATCH',
            });
          }
        }
        return sendJson(res, 200, { listing });
      }

      // Listing version history (public for active listings; creator/operator/prior-buyer for unlisted)
      const versionsGetMatch = pathname.match(/^\/api\/listings\/([^/]+)\/versions$/);
      if (versionsGetMatch && method === 'GET') {
        const listingId = versionsGetMatch[1];
        const listing = hub.catalogService.getListing(listingId);
        if (!listing) {
          return sendJson(res, 404, { error: `Listing not found: ${listingId}`, code: 'LISTING_NOT_FOUND' });
        }
        if (listing.status === 'unlisted') {
          const authCheck = authenticateRequest(req);
          if (!authCheck.valid) {
            return sendJson(
              res,
              401,
              { error: 'Authentication required to view versions of an unlisted listing', code: 'UNAUTHORIZED' },
              { 'WWW-Authenticate': 'Bearer' },
            );
          }
          const isCreatorOrOp =
            req.auth.did === listing.creatorDid || req.auth.role === 'operator';
          const isPriorBuyer = hub.checkoutService.hasActivePurchase(req.auth.did, listingId);
          if (!isCreatorOrOp && !isPriorBuyer) {
            return sendJson(res, 403, {
              error: 'Not authorized to view version history for this unlisted listing',
              code: 'FORBIDDEN_CREATOR_MISMATCH',
            });
          }
        }
        return sendJson(res, 200, {
          listingId: listing.listingId,
          status: listing.status,
          currentVersion: listing.currentVersion,
          versions: hub.catalogService.getListingVersions(listingId),
        });
      }

      // Public Signed Cryptographic Revocation List (CRL) & Delta Sync
      if (pathname === '/api/revocations' && method === 'GET') {
        const sinceVersionParam = url.searchParams.get('sinceVersion');
        let bodyBuf;
        let etag;

        if (sinceVersionParam !== null) {
          if (!/^\d+$/.test(sinceVersionParam)) {
            return sendJson(res, 400, {
              error: 'sinceVersion must be a non-negative integer',
              code: 'INVALID_SINCE_VERSION',
            });
          }
          const sinceVersion = Number(sinceVersionParam);
          const delta = hub.revocationService.getSignedRevocationDelta(sinceVersion);
          bodyBuf = Buffer.from(JSON.stringify({ revocationDelta: delta }), 'utf8');
          etag = `"${crypto.createHash('sha256').update(bodyBuf).digest('base64url')}"`;
        } else {
          ({ bodyBuf, etag } = hub.revocationService.getCompactRevocationSnapshot());
        }

        if (etagMatches(req.headers['if-none-match'], etag)) {
          res.writeHead(304, { ETag: etag });
          return res.end();
        }

        res.writeHead(200, {
          'Content-Type': 'application/json; charset=utf-8',
          'Content-Length': bodyBuf.length,
          ETag: etag,
        });
        return res.end(bodyBuf);
      }

      // Public read-only listing media (thumbnails & gallery images)
      const mediaGetMatch = pathname.match(/^\/api\/media\/([0-9a-f]{64})$/);
      if (mediaGetMatch && method === 'GET') {
        const media = hub.mediaStore.getImage(mediaGetMatch[1]);
        if (!media) {
          return sendJson(res, 404, { error: 'Media not found', code: 'MEDIA_NOT_FOUND' });
        }
        res.writeHead(200, {
          'Content-Type': media.mimeType,
          'Content-Length': media.imageBytes.length,
          'X-Content-Type-Options': 'nosniff',
          'Content-Security-Policy': "default-src 'none'; sandbox",
          'Cache-Control': 'public, max-age=31536000, immutable',
        });
        return res.end(media.imageBytes);
      }

      // --- Shared Authentication Middleware for all remaining /api/* routes ---
      if (pathname.startsWith('/api/')) {
        const authCheck = authenticateRequest(req);
        if (!authCheck.valid) {
          return sendJson(
            res,
            401,
            { error: authCheck.reason || 'Authentication required', code: 'UNAUTHORIZED' },
            { 'WWW-Authenticate': 'Bearer' },
          );
        }
      }

      // --- Protected API Routes (req.auth is verified) ---

      // Size-capped binary upload for AES-256-GCM encrypted 3D asset blobs
      if (pathname === '/api/blobs' && method === 'POST') {
        const rawBuf = await readRawBody(req, { maxBytes: maxBlobBytes });
        const keyHeader = req.headers['x-content-key'];
        if (typeof keyHeader !== 'string' || !keyHeader.trim()) {
          throw codedError('INVALID_CONTENT_KEY', 'X-Content-Key header is required', 400);
        }
        const decodedKey = Buffer.from(keyHeader.trim(), 'base64url');
        if (decodedKey.length !== 32) {
          throw codedError(
            'INVALID_CONTENT_KEY',
            'X-Content-Key must be a base64url-encoded 32-byte AES-256 key',
            400,
          );
        }
        const assetFormat = normalizeAssetFormat(req.headers['x-asset-format'], 'glb');
        const aad =
          typeof req.headers['x-asset-aad'] === 'string' && req.headers['x-asset-aad'].trim()
            ? req.headers['x-asset-aad'].trim()
            : 'linkpoint-worlds-asset-v1';

        const pinResult = hub.blobStore.pinEncryptedBlob({
          blobBytes: rawBuf,
          creatorDid: req.auth.did,
          assetFormat,
          keyBase64Url: keyHeader.trim(),
          aad,
        });
        return sendJson(res, 201, { ...pinResult, assetFormat });
      }

      // Size-capped binary upload for listing thumbnails & gallery images (PNG, JPEG, WebP)
      if (pathname === '/api/media' && method === 'POST') {
        const rawBuf = await readRawBody(req, { maxBytes: maxImageBytes });
        const media = hub.mediaStore.storeImage({
          imageBytes: rawBuf,
          uploaderDid: req.auth.did,
        });
        return sendJson(res, 201, { media });
      }

      if (pathname === '/api/listings' && method === 'POST') {
        const body = await readJson(req);
        if (body.signWithSandboxCreatorDid) {
          if (!allowSandboxSigning) {
            return sendJson(res, 403, {
              error: 'Server-side sandbox signing is disabled; submit a client-signed provenanceManifest',
              code: 'SANDBOX_SIGNING_DISABLED',
            });
          }
          if (body.signWithSandboxCreatorDid !== req.auth.did) {
            return sendJson(res, 403, {
              error: 'Cannot publish a listing under another creator DID',
              code: 'FORBIDDEN_DID_MISMATCH',
            });
          }
          const creatorIdentity = sandboxIdentities.get(body.signWithSandboxCreatorDid);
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
            tags: body.tags || [],
            thumbnailUrl: body.thumbnailUrl || null,
            galleryImages: body.galleryImages || [],
          });
          return sendJson(res, 201, { listing });
        }

        // Direct signed upload path: enforce signer & creator match authenticated DID
        const manifest = body.provenanceManifest;
        if (manifest && typeof manifest === 'object') {
          const signerDid = manifest.signature?.signerDid;
          if (
            (signerDid && signerDid !== req.auth.did) ||
            (manifest.creatorDid && manifest.creatorDid !== req.auth.did)
          ) {
            return sendJson(res, 403, {
              error: 'Provenance manifest signerDid and creatorDid must match authenticated DID',
              code: 'FORBIDDEN_CREATOR_MISMATCH',
            });
          }
          if (!signerDid) {
            return sendJson(res, 400, {
              error: 'Provenance manifest signature.signerDid is required',
              code: 'INVALID_PROVENANCE_SIGNATURE',
            });
          }
        }

        const encryptedBlobBytes = body.encryptedBlobBase64
          ? Buffer.from(body.encryptedBlobBase64, 'base64')
          : null;
        const listing = hub.catalogService.publishListing({
          ...body,
          encryptedBlobBytes,
          assetHash: body.assetHash || null,
          tags: body.tags,
          thumbnailUrl: body.thumbnailUrl,
          galleryImages: body.galleryImages,
        });
        return sendJson(res, 201, { listing });
      }

      // Edit listing metadata, pricing, permissions, demo toggle, or visibility status
      const listingPatchMatch = pathname.match(/^\/api\/listings\/([^/]+)$/);
      if (listingPatchMatch && method === 'PATCH') {
        const listingId = listingPatchMatch[1];
        const body = await readJson(req);
        const listing = hub.catalogService.updateListing({
          listingId,
          requesterDid: req.auth.did,
          title: body.title,
          description: body.description,
          category: body.category,
          maturityRating: body.maturityRating,
          priceCents: body.priceCents !== undefined ? Number(body.priceCents) : undefined,
          permissions: body.permissions,
          demoEnabled: body.demoEnabled,
          status: body.status,
          wasmScriptId: body.wasmScriptId,
          previewMeshSpec: body.previewMeshSpec,
          tags: body.tags,
          thumbnailUrl: body.thumbnailUrl,
          galleryImages: body.galleryImages,
        });
        return sendJson(res, 200, { listing });
      }

      // Publish a new patched asset version for an existing listing
      const versionsPostMatch = pathname.match(/^\/api\/listings\/([^/]+)\/versions$/);
      if (versionsPostMatch && method === 'POST') {
        const listingId = versionsPostMatch[1];
        const body = await readJson(req);

        if (body.signWithSandboxCreatorDid) {
          if (!allowSandboxSigning) {
            return sendJson(res, 403, {
              error: 'Server-side sandbox signing is disabled; submit a client-signed provenanceManifest',
              code: 'SANDBOX_SIGNING_DISABLED',
            });
          }
          if (body.signWithSandboxCreatorDid !== req.auth.did) {
            return sendJson(res, 403, {
              error: 'Cannot publish a listing version under another creator DID',
              code: 'FORBIDDEN_DID_MISMATCH',
            });
          }
          const creatorIdentity = sandboxIdentities.get(body.signWithSandboxCreatorDid);
          if (!creatorIdentity) {
            return sendJson(res, 404, { error: 'Unknown sandbox creator DID' });
          }
          const rawMeshBytes = Buffer.from(
            body.rawMeshText || `synthetic-mesh:${listingId}:vNext:${Date.now()}`,
            'utf8',
          );
          const result = hub.signAndPublishListingVersionAsCreator({
            creatorIdentity,
            listingId,
            rawMeshBytes,
            assetFormat: body.assetFormat,
            wasmScriptId: body.wasmScriptId,
            previewMeshSpec: body.previewMeshSpec || null,
            releaseNotes: body.releaseNotes || '',
          });
          return sendJson(res, 201, result);
        }

        // Direct signed upload path: enforce signer & creator match authenticated DID
        const manifest = body.provenanceManifest;
        if (manifest && typeof manifest === 'object') {
          const signerDid = manifest.signature?.signerDid;
          if (
            (signerDid && signerDid !== req.auth.did) ||
            (manifest.creatorDid && manifest.creatorDid !== req.auth.did)
          ) {
            return sendJson(res, 403, {
              error: 'Provenance manifest signerDid and creatorDid must match authenticated DID',
              code: 'FORBIDDEN_CREATOR_MISMATCH',
            });
          }
          if (!signerDid) {
            return sendJson(res, 400, {
              error: 'Provenance manifest signature.signerDid is required',
              code: 'INVALID_PROVENANCE_SIGNATURE',
            });
          }
        }

        const encryptedBlobBytes = body.encryptedBlobBase64
          ? Buffer.from(body.encryptedBlobBase64, 'base64')
          : null;
        const result = hub.catalogService.publishListingVersion({
          listingId,
          requesterDid: req.auth.did,
          encryptedBlobBytes,
          assetHash: body.assetHash || null,
          contentKeyBase64Url: body.contentKeyBase64Url,
          assetFormat: body.assetFormat,
          provenanceManifest: body.provenanceManifest,
          wasmScriptId: body.wasmScriptId,
          previewMeshSpec: body.previewMeshSpec,
          releaseNotes: body.releaseNotes || '',
        });
        return sendJson(res, 201, result);
      }

      // Reviews
      const reviewMatch = pathname.match(/^\/api\/listings\/([^/]+)\/reviews$/);
      if (reviewMatch && method === 'POST') {
        const listingId = reviewMatch[1];
        const body = await readJson(req);
        const buyerDid = assertDidMatchesAuth(body.buyerDid, req.auth);
        const verifiedPurchase = hub.checkoutService.hasActivePurchase(buyerDid, listingId);
        const review = hub.catalogService.addReview({
          listingId,
          buyerDid,
          buyerName: body.buyerName || buyerDid.slice(-10),
          rating: Number(body.rating),
          comment: body.comment,
          verifiedPurchase,
        });
        return sendJson(res, 201, { review });
      }

      // RAM-only Demo session & stream
      if (pathname === '/api/demos/session' && method === 'POST') {
        const body = await readJson(req);
        const viewerDid = assertDidMatchesAuth(body.viewerDid, req.auth);
        const session = hub.demoService.createDemoSession({
          listingId: body.listingId,
          viewerDid,
          ttlSeconds: body.ttlSeconds ? Number(body.ttlSeconds) : 300,
        });
        const stream = hub.demoService.streamDemoAsset(session.token);
        return sendJson(res, 200, { session, stream }, stream.headers);
      }

      // Wishlist
      if (pathname === '/api/wishlist' && method === 'GET') {
        const buyerDid = assertDidMatchesAuth(url.searchParams.get('buyerDid'), req.auth);
        return sendJson(res, 200, { wishlist: hub.checkoutService.getWishlist(buyerDid) });
      }
      if (pathname === '/api/wishlist/items' && method === 'POST') {
        const body = await readJsonBody(req);
        const buyerDid = assertDidMatchesAuth(body.buyerDid, req.auth);
        const wishlist = hub.checkoutService.addToWishlist({
          buyerDid,
          listingId: body.listingId,
        });
        return sendJson(res, 200, { wishlist });
      }
      const wishlistItemMatch = pathname.match(/^\/api\/wishlist\/items\/([^/]+)$/);
      if (wishlistItemMatch && method === 'DELETE') {
        const buyerDid = assertDidMatchesAuth(url.searchParams.get('buyerDid'), req.auth);
        const wishlist = hub.checkoutService.removeFromWishlist({
          buyerDid,
          listingId: decodeURIComponent(wishlistItemMatch[1]),
        });
        return sendJson(res, 200, { wishlist });
      }

      // Cart
      if (pathname === '/api/cart' && method === 'GET') {
        const buyerDid = assertDidMatchesAuth(url.searchParams.get('buyerDid'), req.auth);
        return sendJson(res, 200, { cart: hub.checkoutService.getCart(buyerDid) });
      }
      if (pathname === '/api/cart/items' && method === 'POST') {
        const body = await readJson(req);
        const buyerDid = assertDidMatchesAuth(body.buyerDid, req.auth);
        const cart = hub.checkoutService.addToCart({
          buyerDid,
          listingId: body.listingId,
          giftToDid: body.giftToDid ?? null,
          giftMessage: body.giftMessage ?? null,
        });
        return sendJson(res, 200, { cart });
      }
      const cartItemMatch = pathname.match(/^\/api\/cart\/items\/([^/]+)$/);
      if (cartItemMatch && method === 'DELETE') {
        const buyerDid = assertDidMatchesAuth(url.searchParams.get('buyerDid'), req.auth);
        const cart = hub.checkoutService.removeFromCart({
          buyerDid,
          cartItemId: cartItemMatch[1],
        });
        return sendJson(res, 200, { cart });
      }

      // Checkout
      if (pathname === '/api/checkout' && method === 'POST') {
        const body = await readJson(req);
        const buyerDid = assertDidMatchesAuth(body.buyerDid, req.auth);
        assertNoRawCardData(body);
        const result = hub.checkoutService.checkoutCart({
          buyerDid,
          paymentMethodToken: body.paymentMethodToken ?? null,
          rawRequestPayload: body,
        });
        return sendJson(res, 201, result);
      }

      // Orders & Inventory
      if (pathname === '/api/orders' && method === 'GET') {
        const buyerDid = assertDidMatchesAuth(url.searchParams.get('buyerDid'), req.auth, {
          allowOperator: true,
        });
        return sendJson(res, 200, {
          orders: hub.checkoutService.getOrdersForBuyer(buyerDid),
          inventory: hub.checkoutService.getInventoryForDid(buyerDid),
        });
      }

      // Self-service redelivery from pinned iroh-blobs mirror (optional version for upgrades/rollbacks)
      const redeliveryMatch = pathname.match(/^\/api\/licenses\/([^/]+)\/redeliver$/);
      if (redeliveryMatch && method === 'POST') {
        const body = await readJson(req);
        const requesterDid = assertDidMatchesAuth(body.requesterDid, req.auth);
        const requestedVersion =
          body.version !== undefined && body.version !== null ? Number(body.version) : null;
        const delivery = hub.checkoutService.requestRedelivery({
          licenseId: redeliveryMatch[1],
          requesterDid,
          version: requestedVersion,
        });
        return sendJson(res, 200, delivery, delivery.encryptedStream.headers);
      }

      // Buyer-facing Refund endpoint (strictly reason='refund' for authenticated owner/purchaser)
      const refundMatch = pathname.match(/^\/api\/licenses\/([^/]+)\/refund$/);
      if (refundMatch && method === 'POST') {
        const body = await readJson(req);
        if (body.reason && body.reason !== 'refund') {
          return sendJson(res, 403, {
            error: 'Chargeback revocations are not permitted on buyer refund endpoints',
            code: 'FORBIDDEN_CHARGEBACK_ROLE',
          });
        }
        const requesterDid = assertDidMatchesAuth(body.requesterDid, req.auth);
        const result = hub.revocationService.processRefundOrChargeback({
          licenseId: refundMatch[1],
          requesterDid,
          reason: 'refund',
          notes: body.notes || 'Buyer requested refund within escrow window',
          actorRole: 'user',
        });
        return sendJson(res, 200, result);
      }

      // Creator Node Online/Offline Toggle (only creator themselves or operator)
      if (pathname === '/api/creators/node-status' && method === 'POST') {
        const body = await readJson(req);
        const creatorDid = assertDidMatchesAuth(body.creatorDid, req.auth, {
          allowOperator: true,
        });
        hub.blobStore.setCreatorNodeStatus(creatorDid, Boolean(body.online));
        return sendJson(res, 200, {
          creatorDid,
          online: hub.blobStore.isCreatorNodeOnline(creatorDid),
        });
      }

      // Creator Payouts & Fee Schedule
      if (pathname === '/api/creators/payouts' && method === 'GET') {
        const creatorDid = assertDidMatchesAuth(url.searchParams.get('creatorDid'), req.auth, {
          allowOperator: true,
        });
        return sendJson(res, 200, hub.payoutService.getCreatorSummary(creatorDid));
      }
      if (pathname === '/api/creators/payouts/run' && method === 'POST') {
        if (req.auth.role !== 'operator') {
          return sendJson(res, 403, {
            error: 'Operator role required to execute automated payouts',
            code: 'FORBIDDEN_OPERATOR_ONLY',
          });
        }
        const body = await readJson(req);
        // Always use real server wall-clock time; ignore any caller-supplied fastForwardDays
        const executed = hub.payoutService.runAutomatedPayouts({
          creatorDid: body.creatorDid || null,
          nowMs: Date.now(),
        });
        return sendJson(res, 200, { executed });
      }

      // Federated World & Remote WASM Host Verifier
      if (pathname === '/api/world/verify' && method === 'POST') {
        const body = await readJson(req);
        const licRecord = body.licenseId ? hub.checkoutService.getLicense(body.licenseId) : null;
        const receipt = body.licenseReceipt || licRecord?.receipt;
        const signedCrl = body.signedCrl || hub.revocationService.getSignedRevocationList();

        let presenterDid;
        if (req.auth.role === 'world_host' || req.auth.role === 'operator') {
          if (typeof body.presenterDid !== 'string' || !body.presenterDid.trim()) {
            return sendJson(res, 400, {
              error: 'presenterDid is required for world host license verification',
              code: 'PRESENTER_DID_REQUIRED',
            });
          }
          presenterDid = body.presenterDid;
        } else {
          presenterDid = assertDidMatchesAuth(body.presenterDid, req.auth);
          if (receipt && receipt.buyerDid !== presenterDid) {
            return sendJson(res, 403, {
              error: 'Authenticated DID does not match license receipt buyerDid',
              code: 'FORBIDDEN_LICENSE_ACCESS',
              decryptionKeyCheck: {
                allowed: false,
                worldName: hub.worldVerifier.worldName,
                code: 'DID_OWNERSHIP_MISMATCH',
                decryptionKey: null,
              },
            });
          }
        }

        const verifiedDecision = hub.worldVerifier.verifyLicenseAgainstCrl({
          licenseReceipt: receipt,
          signedCrl,
          presenterDid,
          expectedAssetHash: receipt?.assetHash,
        });
        const keyResult = hub.worldVerifier.requestDecryptionKey({
          licenseReceipt: receipt,
          signedCrl,
          presenterDid,
          assetHash: receipt?.assetHash,
          verifiedDecision,
        });
        const wasmResult = hub.worldVerifier.executeRemoteWasmScript({
          licenseReceipt: receipt,
          signedCrl,
          presenterDid,
          scriptId: body.scriptId || receipt?.wasmScriptId || 'wasm_runtime_v1',
          action: body.action || 'activate_wearable',
          verifiedDecision,
        });
        return sendJson(res, 200, {
          worldName: hub.worldVerifier.worldName,
          decryptionKeyCheck: keyResult,
          remoteWasmCheck: wasmResult,
        });
      }

      // --- Browser-compatible pure-JS BLAKE3 helper ---
      if (pathname === '/crypto/blake3.mjs' && method === 'GET') {
        const blake3Path = path.join(CRYPTO_DIR, 'blake3.mjs');
        const content = fs.readFileSync(blake3Path);
        res.writeHead(200, {
          'Content-Type': MIME_TYPES['.mjs'],
          'Content-Length': content.length,
          ...STATIC_SECURITY_HEADERS,
        });
        return res.end(content);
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
      const status = errorStatus(err);
      const extraHeaders = status === 413 ? { Connection: 'close' } : {};
      const payload = {
        error: err.message || 'Internal Server Error',
        code: err.code || 'INTERNAL_ERROR',
      };
      if (err.details !== undefined) {
        payload.details = err.details;
      }
      return sendJson(res, status, payload, extraHeaders);
    }
  });

  return { server, hub, actors };
}

// Start directly when executed as `node src/server.mjs`
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const port = Number(process.env.PORT || 4173);
  const dataDir = process.env.LINKPOINT_HUB_DATA_DIR || null;
  const { server, hub } = createHubServer(createSeededHub({ dataDir }));
  server.listen(port, '127.0.0.1', () => {
    console.log(`Linkpoint Worlds Managed Hub listening on http://127.0.0.1:${port}`);
    console.log(`Hub DID: ${hub.hubIdentity.did}`);
    if (dataDir) {
      console.log(`Persistent storage: ${path.resolve(dataDir)}`);
    }
  });
}

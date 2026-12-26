import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  MESSAGES,
  canonicalSigningBytes,
  fromBase64Url,
  parseInviteInput,
  verifyInviteSignature,
  verifyInviteToken,
} from "../web/shared/invite-verifier.js";
import { copyTextWithFallback } from "../web/shared/clipboard.js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const fixturePath = path.resolve(
  __dirname,
  "../web/shared/test-vectors.json"
);
const fixture = JSON.parse(fs.readFileSync(fixturePath, "utf8"));

const FORBIDDEN_JARGON = ["EndpointTicket", "ALPN", "TopicId"];

test("shared Rust test vectors match browser verifier", async () => {
  for (const vec of fixture.vectors) {
    const res = await verifyInviteToken(vec.token, {
      nowUnix: fixture.now_unix,
    });
    assert.equal(
      res.status,
      vec.expected_status,
      `vector ${vec.name}: expected status ${vec.expected_status}, got ${res.status}`
    );

    if (vec.expected_status === "verified") {
      assert.equal(res.ok, true, `vector ${vec.name} should be ok`);
      assert.equal(res.verified, true, `vector ${vec.name} should be verified`);
      assert.equal(res.payload.n, vec.expected_world_name);
      assert.equal(res.payload.m, vec.expected_manifold);
      assert.equal(res.payload.r, vec.expected_radius);
    } else {
      assert.equal(
        res.verified,
        false,
        `vector ${vec.name} must never be marked verified`
      );
      assert.ok(
        typeof res.message === "string" && res.message.length > 0,
        `vector ${vec.name} should include a plain-language message`
      );
      for (const jargon of FORBIDDEN_JARGON) {
        assert.ok(
          !res.message.includes(jargon),
          `vector ${vec.name} leaked jargon ${jargon}: ${res.message}`
        );
      }
    }

    if (vec.expected_error_code) {
      assert.equal(res.errorCode, vec.expected_error_code);
    }
  }
});

test("parseInviteInput accepts fragment URLs and rejects query-only HTTPS URLs", async () => {
  const validVec = fixture.vectors.find((v) => v.name === "valid_sphere");
  assert.ok(validVec);

  const httpsRes = await parseInviteInput(
    `https://linkpoint.world/join#${validVec.token}`,
    fixture.now_unix
  );
  assert.equal(httpsRes.ok, true);
  assert.equal(httpsRes.status, "verified");

  const deepLinkRes = await parseInviteInput(
    `linkpoint://join#${validVec.token}`,
    fixture.now_unix
  );
  assert.equal(deepLinkRes.ok, true);
  assert.equal(deepLinkRes.status, "verified");

  // Privacy invariant: query-only HTTPS URL without # fragment must be rejected
  const leakyRes = await parseInviteInput(
    `https://linkpoint.world/join?t=${validVec.token}`,
    fixture.now_unix
  );
  assert.equal(leakyRes.ok, false);
  assert.equal(leakyRes.status, "malformed");
});

test("verifyInviteSignature fails closed when WebCrypto Ed25519 throws or is missing", async () => {
  const validVec = fixture.vectors.find((v) => v.name === "valid_sphere");
  const payload = JSON.parse(
    new TextDecoder().decode(fromBase64Url(validVec.token))
  );

  // 1. Throwing NotSupportedError (simulates browser without WebCrypto Ed25519)
  const throwingSubtle = {
    async importKey() {
      const err = new Error("Algorithm: Unrecognized name");
      err.name = "NotSupportedError";
      throw err;
    },
    async verify() {
      throw new Error("should not reach verify");
    },
  };

  const sigRes = await verifyInviteSignature(payload, {
    subtle: throwingSubtle,
  });
  assert.notEqual(sigRes, true);
  assert.equal(sigRes.verified, false);
  assert.equal(sigRes.status, "unverified_browser");

  const tokenRes = await verifyInviteToken(validVec.token, {
    nowUnix: fixture.now_unix,
    subtle: throwingSubtle,
  });
  assert.equal(tokenRes.ok, false);
  assert.equal(tokenRes.verified, false);
  assert.equal(tokenRes.status, "unverified_browser");

  // 2. Missing crypto.subtle altogether
  const missingSubtleRes = await verifyInviteSignature(payload, {
    subtle: null,
  });
  assert.equal(missingSubtleRes.verified, false);
  assert.equal(missingSubtleRes.status, "unverified_browser");

  // 3. Expired invite is still rejected as expired even without WebCrypto Ed25519
  const expiredVec = fixture.vectors.find((v) => v.name === "expired");
  const expiredNoCrypto = await verifyInviteToken(expiredVec.token, {
    nowUnix: fixture.now_unix,
    subtle: throwingSubtle,
  });
  assert.equal(expiredNoCrypto.status, "expired");
  assert.equal(expiredNoCrypto.verified, false);
});

test("canonicalSigningBytes produces alphabetical JSON with integer radius", () => {
  const validVec = fixture.vectors.find((v) => v.name === "valid_sphere");
  const payload = JSON.parse(
    new TextDecoder().decode(fromBase64Url(validVec.token))
  );
  const bytes = canonicalSigningBytes(payload);
  const text = new TextDecoder().decode(bytes);
  assert.ok(text.startsWith('linkpoint-world-invite-v1:{"exp":'));
  assert.ok(text.includes('"r":72,'));
});

test("all plain-language verifier messages contain zero internal jargon", () => {
  for (const [key, msg] of Object.entries(MESSAGES)) {
    for (const jargon of FORBIDDEN_JARGON) {
      assert.ok(
        !msg.includes(jargon),
        `MESSAGES.${key} contains forbidden jargon ${jargon}`
      );
    }
  }
});

test("copyTextWithFallback reveals manual fallback on failure and hides it on success", async () => {
  const classes = new Set(["hidden"]);
  const fallbackContainer = {
    classList: {
      add: (c) => classes.add(c),
      remove: (c) => classes.delete(c),
    },
  };
  let focused = false;
  let selected = false;
  const fallbackInput = {
    value: "",
    focus: () => {
      focused = true;
    },
    select: () => {
      selected = true;
    },
  };

  let successCount = 0;
  let fallbackCount = 0;

  // Clipboard failure -> fallback revealed, onSuccess NOT called
  const failRes = await copyTextWithFallback("https://linkpoint.world/join#abc", {
    clipboard: {
      async writeText() {
        throw new Error("Permission denied");
      },
    },
    fallbackContainer,
    fallbackInput,
    onSuccess: () => {
      successCount += 1;
    },
    onFallback: () => {
      fallbackCount += 1;
    },
  });

  assert.deepEqual(failRes, { copied: false, usedFallback: true });
  assert.equal(successCount, 0);
  assert.equal(fallbackCount, 1);
  assert.equal(classes.has("hidden"), false);
  assert.equal(fallbackInput.value, "https://linkpoint.world/join#abc");
  assert.equal(focused, true);
  assert.equal(selected, true);

  // Clipboard success -> fallback hidden, onSuccess called
  const okRes = await copyTextWithFallback("https://linkpoint.world/join#abc", {
    clipboard: {
      async writeText() {},
    },
    fallbackContainer,
    fallbackInput,
    onSuccess: () => {
      successCount += 1;
    },
    onFallback: () => {
      fallbackCount += 1;
    },
  });

  assert.deepEqual(okRes, { copied: true, usedFallback: false });
  assert.equal(successCount, 1);
  assert.equal(fallbackCount, 1);
  assert.equal(classes.has("hidden"), true);
});

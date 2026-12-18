#!/usr/bin/env node
/**
 * Verifies the compiled `worlds-identity` WASM bundle in `web/invite-client/wasm/`
 * against the shared Decision D19 golden vectors in `tests/golden/d19_identity_vectors.json`.
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import init, * as wasm from "./wasm/worlds_identity_wasm.js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const wasmPath = path.join(__dirname, "wasm", "worlds_identity_wasm_bg.wasm");
const vectorsPath = path.join(__dirname, "..", "..", "tests", "golden", "d19_identity_vectors.json");

const hex = (bytes) => Buffer.from(bytes).toString("hex");
const unhex = (str) => new Uint8Array(Buffer.from(str, "hex"));

await init({ module_or_path: fs.readFileSync(wasmPath) });

const vecs = JSON.parse(fs.readFileSync(vectorsPath, "utf8"));

// 1. 24-word official BIP-39 phrase parity
const entropy = unhex(vecs.entropy_hex);
const phrase = wasm.phrase_from_entropy(entropy);
assert.equal(phrase, vecs.phrase_24_words, "24-word BIP-39 phrase mismatch");
assert.equal(hex(wasm.validate_recovery_phrase(phrase)), vecs.entropy_hex, "phrase entropy roundtrip mismatch");

// 2. Root seed, public key, and W3C did:key parity
const rootSeed = new Uint8Array(wasm.derive_root_seed_from_phrase(phrase, ""));
assert.equal(hex(rootSeed), vecs.root_seed_hex, "root seed mismatch");
assert.equal(hex(wasm.root_seed_to_public_key(rootSeed)), vecs.public_key_hex, "public key mismatch");
assert.equal(wasm.root_seed_to_did(rootSeed), vecs.did_key, "did:key mismatch");

// 3. RFC 8032 Ed25519 sign + verify parity
const challenge = new TextEncoder().encode(vecs.challenge_utf8);
const signature = new Uint8Array(wasm.ed25519_sign_message(rootSeed, challenge));
assert.equal(hex(signature), vecs.ed25519_signature_hex, "Ed25519 signature mismatch");
assert.equal(wasm.ed25519_verify_did_signature(vecs.did_key, challenge, signature), true);
assert.equal(
  wasm.ed25519_verify_did_signature(vecs.did_key, new TextEncoder().encode("tampered"), signature),
  false,
  "tampered challenge must fail Ed25519 verification"
);

// 4. Argon2id lpvault/v1 seal + unlock parity
const avatarHash = unhex(vecs.vault_profile.avatar_hash_hex);
const argonVault = new Uint8Array(
  wasm.seal_vault_passphrase(
    rootSeed,
    vecs.vault_profile.display_name,
    avatarHash,
    vecs.argon2id_vault.passphrase,
    unhex(vecs.argon2id_vault.salt_hex),
    unhex(vecs.argon2id_vault.nonce_hex),
    vecs.argon2id_vault.memory_kib,
    vecs.argon2id_vault.iterations,
    vecs.argon2id_vault.parallelism,
    BigInt(vecs.vault_profile.updated_at)
  )
);
assert.equal(hex(argonVault), vecs.argon2id_vault.vault_bytes_hex, "Argon2id lpvault/v1 bytes mismatch");

const unlockedArgon = JSON.parse(wasm.unlock_vault_passphrase(argonVault, vecs.argon2id_vault.passphrase));
assert.equal(unlockedArgon.did, vecs.did_key);
assert.equal(unlockedArgon.root_seed_hex, vecs.root_seed_hex);
assert.equal(unlockedArgon.display_name, vecs.vault_profile.display_name);
assert.throws(() => wasm.unlock_vault_passphrase(argonVault, "wrong-passphrase"));

// 5. Passkey PRF lpvault/v1 seal + unlock parity
const prfVault = new Uint8Array(
  wasm.seal_vault_passkey_prf(
    rootSeed,
    vecs.vault_profile.display_name,
    avatarHash,
    new TextEncoder().encode(vecs.passkey_prf_vault.credential_id_utf8),
    vecs.passkey_prf_vault.rp_id,
    unhex(vecs.passkey_prf_vault.prf_output_hex),
    unhex(vecs.passkey_prf_vault.salt_hex),
    unhex(vecs.passkey_prf_vault.nonce_hex),
    BigInt(vecs.vault_profile.updated_at)
  )
);
assert.equal(hex(prfVault), vecs.passkey_prf_vault.vault_bytes_hex, "Passkey PRF lpvault/v1 bytes mismatch");

const unlockedPrf = JSON.parse(
  wasm.unlock_vault_passkey_prf(prfVault, unhex(vecs.passkey_prf_vault.prf_output_hex))
);
assert.equal(unlockedPrf.did, vecs.did_key);
assert.equal(unlockedPrf.root_seed_hex, vecs.root_seed_hex);

console.log("PASS: All Decision D19 WASM golden vectors verified byte-for-byte:", vecs.did_key);

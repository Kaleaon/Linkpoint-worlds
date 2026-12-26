/**
 * Web Worker running WASM Argon2id `lpvault/v1` key derivation and
 * XChaCha20-Poly1305 encryption/decryption off the main UI thread.
 */
import init, {
  seal_vault_passphrase,
  unlock_vault_passphrase,
} from "./wasm/worlds_identity_wasm.js";

let wasmReadyPromise = null;

function ensureWasm() {
  if (!wasmReadyPromise) {
    wasmReadyPromise = init();
  }
  return wasmReadyPromise;
}

self.onmessage = async (event) => {
  const { id, op, payload } = event.data || {};
  try {
    await ensureWasm();
    if (op === "seal_vault_passphrase") {
      const bytes = seal_vault_passphrase(
        payload.rootSeed,
        payload.displayName,
        payload.avatarHash,
        payload.passphrase,
        payload.salt,
        payload.nonce,
        payload.memoryKib,
        payload.iterations,
        payload.parallelism,
        BigInt(payload.updatedAt)
      );
      self.postMessage({ id, ok: true, result: bytes }, [bytes.buffer]);
      return;
    }
    if (op === "unlock_vault_passphrase") {
      const jsonStr = unlock_vault_passphrase(payload.vaultBytes, payload.passphrase);
      self.postMessage({ id, ok: true, result: jsonStr });
      return;
    }
    throw new Error(`Unsupported crypto worker operation: ${op}`);
  } catch (err) {
    self.postMessage({
      id,
      ok: false,
      error: err instanceof Error ? err.message : String(err),
    });
  }
};

//! Thin `wasm-bindgen` wrapper around the zero-dependency `worlds-identity` crate.
//!
//! Exposes canonical Decision D19 operations to browser clients (`web/invite-client`):
//! - 24-word official BIP-39 recovery phrase encoding, validation, and deterministic
//!   Root DID derivation (`PBKDF2-HMAC-SHA512` + `HKDF-SHA256`).
//! - Pure-Rust RFC 8032 Ed25519 signing, verification, and W3C `did:key:z6Mk...`
//!   encoding (never falls back to synthetic SHA-256 DIDs).
//! - Client-side `lpvault/v1` encrypted vaults (Argon2id or Passkey PRF +
//!   XChaCha20-Poly1305 AEAD).

use wasm_bindgen::prelude::*;
use worlds_identity::crypto::argon2id::Argon2idParams;
use worlds_identity::crypto::ed25519::{did_key_to_pubkey, ed25519_verify, Ed25519Keypair};
use worlds_identity::crypto::{hex_encode, zeroize_bytes};
use worlds_identity::mnemonic::{RecoveryPhrase, Wordlist};
use worlds_identity::vault::{
    AvatarProfile, EncryptedVault, VaultKdf, VaultPayload, VaultUnlockCredential,
};

fn parse_fixed_array<const N: usize>(bytes: &[u8], label: &str) -> Result<[u8; N], String> {
    bytes
        .try_into()
        .map_err(|_| format!("{label} must be exactly {N} bytes (got {})", bytes.len()))
}

fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

fn payload_to_json(payload: &VaultPayload, did: &str) -> String {
    format!(
        "{{\"root_seed_hex\":\"{}\",\"did\":\"{}\",\"display_name\":\"{}\",\"avatar_hash_hex\":\"{}\",\"contacts_count\":{},\"receipts_count\":{},\"backup_verified\":{},\"updated_at\":{}}}",
        hex_encode(&payload.root_seed),
        json_escape(did),
        json_escape(&payload.profile.display_name),
        hex_encode(&payload.profile.avatar_asset_hash),
        payload.contacts.len(),
        payload.receipts.len(),
        payload.backup_verified,
        payload.updated_at,
    )
}

/// Core non-WASM-typed helpers so unit tests run cleanly on native targets as well as wasm32.
pub mod core_api {
    use super::*;

    pub fn phrase_from_entropy_inner(entropy: &[u8]) -> Result<String, String> {
        let arr = parse_fixed_array::<32>(entropy, "entropy")?;
        let wl = Wordlist::official_bip39_english();
        Ok(RecoveryPhrase::from_entropy(arr, &wl).to_phrase_string())
    }

    pub fn validate_recovery_phrase_inner(phrase: &str) -> Result<Vec<u8>, String> {
        let wl = Wordlist::official_bip39_english();
        let parsed = RecoveryPhrase::parse(phrase, &wl).map_err(|e| e.to_string())?;
        Ok(parsed.entropy().to_vec())
    }

    pub fn derive_root_seed_from_phrase_inner(
        phrase: &str,
        optional_passphrase: &str,
    ) -> Result<Vec<u8>, String> {
        let wl = Wordlist::official_bip39_english();
        let parsed = RecoveryPhrase::parse(phrase, &wl).map_err(|e| e.to_string())?;
        let kp = parsed.derive_root_keypair(optional_passphrase);
        Ok(kp.seed_bytes().to_vec())
    }

    pub fn root_seed_to_public_key_inner(root_seed: &[u8]) -> Result<Vec<u8>, String> {
        let mut seed = parse_fixed_array::<32>(root_seed, "root_seed")?;
        let kp = Ed25519Keypair::from_seed(seed);
        zeroize_bytes(&mut seed);
        Ok(kp.public_key().to_vec())
    }

    pub fn root_seed_to_did_inner(root_seed: &[u8]) -> Result<String, String> {
        let mut seed = parse_fixed_array::<32>(root_seed, "root_seed")?;
        let kp = Ed25519Keypair::from_seed(seed);
        zeroize_bytes(&mut seed);
        Ok(kp.to_did_key())
    }

    pub fn ed25519_sign_inner(root_seed: &[u8], message: &[u8]) -> Result<Vec<u8>, String> {
        let mut seed = parse_fixed_array::<32>(root_seed, "root_seed")?;
        let kp = Ed25519Keypair::from_seed(seed);
        zeroize_bytes(&mut seed);
        Ok(kp.sign(message).to_vec())
    }

    pub fn ed25519_verify_did_inner(
        did: &str,
        message: &[u8],
        signature: &[u8],
    ) -> Result<bool, String> {
        let pubkey = did_key_to_pubkey(did)?;
        let sig = parse_fixed_array::<64>(signature, "signature")?;
        Ok(ed25519_verify(&pubkey, message, &sig))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn seal_vault_passphrase_inner(
        root_seed: &[u8],
        display_name: &str,
        avatar_hash: &[u8],
        passphrase: &str,
        salt: &[u8],
        nonce: &[u8],
        memory_kib: u32,
        iterations: u32,
        parallelism: u32,
        updated_at: u64,
    ) -> Result<Vec<u8>, String> {
        let mut seed = parse_fixed_array::<32>(root_seed, "root_seed")?;
        let avatar_asset_hash = parse_fixed_array::<32>(avatar_hash, "avatar_hash")?;
        let salt_arr = parse_fixed_array::<16>(salt, "salt")?;
        let nonce_arr = parse_fixed_array::<24>(nonce, "nonce")?;
        let kp = Ed25519Keypair::from_seed(seed);
        zeroize_bytes(&mut seed);

        let payload = VaultPayload::from_root_keypair(
            &kp,
            AvatarProfile {
                display_name: display_name.to_string(),
                avatar_asset_hash,
            },
            Vec::new(),
            Vec::new(),
            [0u8; 32],
            true,
            updated_at,
        );
        let params = Argon2idParams {
            memory_kib,
            iterations,
            parallelism,
        };
        let vault = EncryptedVault::seal_with_passphrase_with_random(
            &payload, passphrase, params, salt_arr, nonce_arr,
        )
        .map_err(|e| e.to_string())?;
        Ok(vault.to_bytes())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn seal_vault_passkey_prf_inner(
        root_seed: &[u8],
        display_name: &str,
        avatar_hash: &[u8],
        credential_id: &[u8],
        rp_id: &str,
        prf_output: &[u8],
        salt: &[u8],
        nonce: &[u8],
        updated_at: u64,
    ) -> Result<Vec<u8>, String> {
        let mut seed = parse_fixed_array::<32>(root_seed, "root_seed")?;
        let avatar_asset_hash = parse_fixed_array::<32>(avatar_hash, "avatar_hash")?;
        let salt_arr = parse_fixed_array::<32>(salt, "salt")?;
        let nonce_arr = parse_fixed_array::<24>(nonce, "nonce")?;
        let kp = Ed25519Keypair::from_seed(seed);
        zeroize_bytes(&mut seed);

        let payload = VaultPayload::from_root_keypair(
            &kp,
            AvatarProfile {
                display_name: display_name.to_string(),
                avatar_asset_hash,
            },
            Vec::new(),
            Vec::new(),
            [0u8; 32],
            true,
            updated_at,
        );
        let vault = EncryptedVault::seal_with_passkey_prf_with_random(
            &payload,
            credential_id.to_vec(),
            rp_id.to_string(),
            prf_output,
            salt_arr,
            nonce_arr,
        )
        .map_err(|e| e.to_string())?;
        Ok(vault.to_bytes())
    }

    pub fn unlock_vault_passphrase_inner(
        vault_bytes: &[u8],
        passphrase: &str,
    ) -> Result<String, String> {
        let vault = EncryptedVault::from_bytes(vault_bytes).map_err(|e| e.to_string())?;
        let payload = vault
            .unlock(VaultUnlockCredential::Passphrase(passphrase))
            .map_err(|e| e.to_string())?;
        let did = payload.restore_root_keypair().to_did_key();
        Ok(payload_to_json(&payload, &did))
    }

    pub fn unlock_vault_passkey_prf_inner(
        vault_bytes: &[u8],
        prf_output: &[u8],
    ) -> Result<String, String> {
        let vault = EncryptedVault::from_bytes(vault_bytes).map_err(|e| e.to_string())?;
        let payload = vault
            .unlock(VaultUnlockCredential::PasskeyPrfOutput(prf_output))
            .map_err(|e| e.to_string())?;
        let did = payload.restore_root_keypair().to_did_key();
        Ok(payload_to_json(&payload, &did))
    }

    pub fn inspect_vault_header_inner(vault_bytes: &[u8]) -> Result<String, String> {
        let vault = EncryptedVault::from_bytes(vault_bytes).map_err(|e| e.to_string())?;
        let kdf_type = match vault.kdf {
            VaultKdf::Argon2id { .. } => "argon2id",
            VaultKdf::PasskeyPrf { .. } => "passkey_prf",
        };
        Ok(format!(
            "{{\"version\":{},\"root_did\":\"{}\",\"kdf_type\":\"{}\"}}",
            vault.version,
            json_escape(&vault.root_did),
            kdf_type
        ))
    }
}

#[wasm_bindgen]
pub fn phrase_from_entropy(entropy: &[u8]) -> Result<String, JsValue> {
    core_api::phrase_from_entropy_inner(entropy).map_err(|e| JsValue::from_str(&e))
}

#[wasm_bindgen]
pub fn validate_recovery_phrase(phrase: &str) -> Result<Vec<u8>, JsValue> {
    core_api::validate_recovery_phrase_inner(phrase).map_err(|e| JsValue::from_str(&e))
}

#[wasm_bindgen]
pub fn derive_root_seed_from_phrase(
    phrase: &str,
    optional_passphrase: &str,
) -> Result<Vec<u8>, JsValue> {
    core_api::derive_root_seed_from_phrase_inner(phrase, optional_passphrase)
        .map_err(|e| JsValue::from_str(&e))
}

#[wasm_bindgen]
pub fn root_seed_to_public_key(root_seed: &[u8]) -> Result<Vec<u8>, JsValue> {
    core_api::root_seed_to_public_key_inner(root_seed).map_err(|e| JsValue::from_str(&e))
}

#[wasm_bindgen]
pub fn root_seed_to_did(root_seed: &[u8]) -> Result<String, JsValue> {
    core_api::root_seed_to_did_inner(root_seed).map_err(|e| JsValue::from_str(&e))
}

#[wasm_bindgen]
pub fn ed25519_sign_message(root_seed: &[u8], message: &[u8]) -> Result<Vec<u8>, JsValue> {
    core_api::ed25519_sign_inner(root_seed, message).map_err(|e| JsValue::from_str(&e))
}

#[wasm_bindgen]
pub fn ed25519_verify_did_signature(
    did: &str,
    message: &[u8],
    signature: &[u8],
) -> Result<bool, JsValue> {
    core_api::ed25519_verify_did_inner(did, message, signature).map_err(|e| JsValue::from_str(&e))
}

#[wasm_bindgen]
#[allow(clippy::too_many_arguments)]
pub fn seal_vault_passphrase(
    root_seed: &[u8],
    display_name: &str,
    avatar_hash: &[u8],
    passphrase: &str,
    salt: &[u8],
    nonce: &[u8],
    memory_kib: u32,
    iterations: u32,
    parallelism: u32,
    updated_at: u64,
) -> Result<Vec<u8>, JsValue> {
    core_api::seal_vault_passphrase_inner(
        root_seed,
        display_name,
        avatar_hash,
        passphrase,
        salt,
        nonce,
        memory_kib,
        iterations,
        parallelism,
        updated_at,
    )
    .map_err(|e| JsValue::from_str(&e))
}

#[wasm_bindgen]
#[allow(clippy::too_many_arguments)]
pub fn seal_vault_passkey_prf(
    root_seed: &[u8],
    display_name: &str,
    avatar_hash: &[u8],
    credential_id: &[u8],
    rp_id: &str,
    prf_output: &[u8],
    salt: &[u8],
    nonce: &[u8],
    updated_at: u64,
) -> Result<Vec<u8>, JsValue> {
    core_api::seal_vault_passkey_prf_inner(
        root_seed,
        display_name,
        avatar_hash,
        credential_id,
        rp_id,
        prf_output,
        salt,
        nonce,
        updated_at,
    )
    .map_err(|e| JsValue::from_str(&e))
}

#[wasm_bindgen]
pub fn unlock_vault_passphrase(vault_bytes: &[u8], passphrase: &str) -> Result<String, JsValue> {
    core_api::unlock_vault_passphrase_inner(vault_bytes, passphrase)
        .map_err(|e| JsValue::from_str(&e))
}

#[wasm_bindgen]
pub fn unlock_vault_passkey_prf(vault_bytes: &[u8], prf_output: &[u8]) -> Result<String, JsValue> {
    core_api::unlock_vault_passkey_prf_inner(vault_bytes, prf_output)
        .map_err(|e| JsValue::from_str(&e))
}

#[wasm_bindgen]
pub fn inspect_vault_header(vault_bytes: &[u8]) -> Result<String, JsValue> {
    core_api::inspect_vault_header_inner(vault_bytes).map_err(|e| JsValue::from_str(&e))
}

#[cfg(test)]
mod tests {
    use super::core_api::*;

    #[test]
    fn wasm_wrapper_roundtrips_bip39_ed25519_and_lpvault() {
        let entropy = [0x42u8; 32];
        let phrase = phrase_from_entropy_inner(&entropy).unwrap();
        assert_eq!(phrase.split_whitespace().count(), 24);
        assert_eq!(validate_recovery_phrase_inner(&phrase).unwrap(), entropy);

        let root_seed = derive_root_seed_from_phrase_inner(&phrase, "").unwrap();
        let did = root_seed_to_did_inner(&root_seed).unwrap();
        assert!(did.starts_with("did:key:z6Mk"));

        let sig = ed25519_sign_inner(&root_seed, b"ownership-challenge").unwrap();
        assert!(ed25519_verify_did_inner(&did, b"ownership-challenge", &sig).unwrap());
        assert!(!ed25519_verify_did_inner(&did, b"wrong-challenge", &sig).unwrap());

        let vault = seal_vault_passphrase_inner(
            &root_seed,
            "Nova",
            &[0x11u8; 32],
            "vault-pass-123",
            &[0x22u8; 16],
            &[0x33u8; 24],
            256,
            2,
            1,
            1_797_000_000,
        )
        .unwrap();
        assert_eq!(&vault[0..4], b"LPV1");
        let unlocked = unlock_vault_passphrase_inner(&vault, "vault-pass-123").unwrap();
        assert!(unlocked.contains(&did));
        assert!(unlocked.contains("\"display_name\":\"Nova\""));

        let pk_vault = seal_vault_passkey_prf_inner(
            &root_seed,
            "Nova",
            &[0x11u8; 32],
            b"cred-1",
            "worlds.linkpoint.app",
            &[0x55u8; 32],
            &[0x66u8; 32],
            &[0x77u8; 24],
            1_797_000_000,
        )
        .unwrap();
        let pk_unlocked = unlock_vault_passkey_prf_inner(&pk_vault, &[0x55u8; 32]).unwrap();
        assert!(pk_unlocked.contains(&did));
    }
}

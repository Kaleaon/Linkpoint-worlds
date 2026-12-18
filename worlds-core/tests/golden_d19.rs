//! Cross-client Decision D19 golden vector verification.
//!
//! Ensures native Rust (`worlds-identity` + `worlds-core`) and the browser WASM
//! bundle (`web/invite-client/wasm/worlds_identity_wasm_bg.wasm`) produce
//! byte-for-byte identical 24-word BIP-39 phrases, `did:key:z6Mk...` DIDs,
//! RFC 8032 Ed25519 signatures, and `lpvault/v1` encrypted vaults.

use serde::Deserialize;
use worlds_core::backup::{
    export_recovery_phrase, restore_from_recovery_phrase, restore_from_vault_bytes,
};
use worlds_core::identity::{DidIdentity, MasterSeed};
use worlds_identity::crypto::argon2id::Argon2idParams;
use worlds_identity::crypto::ed25519::{did_key_to_pubkey, ed25519_verify};
use worlds_identity::mnemonic::{RecoveryPhrase, Wordlist};
use worlds_identity::vault::{AvatarProfile, EncryptedVault, VaultPayload, VaultUnlockCredential};

#[derive(Deserialize)]
struct GoldenVectors {
    entropy_hex: String,
    phrase_24_words: String,
    root_seed_hex: String,
    public_key_hex: String,
    did_key: String,
    challenge_utf8: String,
    ed25519_signature_hex: String,
    vault_profile: GoldenProfile,
    argon2id_vault: GoldenArgonVault,
    passkey_prf_vault: GoldenPrfVault,
}

#[derive(Deserialize)]
struct GoldenProfile {
    display_name: String,
    avatar_hash_hex: String,
    updated_at: u64,
}

#[derive(Deserialize)]
struct GoldenArgonVault {
    passphrase: String,
    salt_hex: String,
    nonce_hex: String,
    memory_kib: u32,
    iterations: u32,
    parallelism: u32,
    vault_bytes_hex: String,
}

#[derive(Deserialize)]
struct GoldenPrfVault {
    credential_id_utf8: String,
    rp_id: String,
    prf_output_hex: String,
    salt_hex: String,
    nonce_hex: String,
    vault_bytes_hex: String,
}

fn hex_decode(s: &str) -> Vec<u8> {
    assert_eq!(s.len() % 2, 0);
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

#[test]
fn d19_golden_vectors_match_between_rust_and_wasm() {
    let raw = include_str!("../../tests/golden/d19_identity_vectors.json");
    let vecs: GoldenVectors = serde_json::from_str(raw).expect("parse golden JSON");

    let entropy: [u8; 32] = hex_decode(&vecs.entropy_hex)
        .try_into()
        .expect("32-byte entropy");

    // 1. Official 24-word BIP-39 phrase parity (worlds-identity & worlds-core)
    let wl = Wordlist::official_bip39_english();
    let phrase = RecoveryPhrase::from_entropy(entropy, &wl);
    assert_eq!(phrase.to_phrase_string(), vecs.phrase_24_words);

    let seed = MasterSeed::from_bytes(entropy);
    let core_id = DidIdentity::from_seed(seed);
    let core_phrase = export_recovery_phrase(&core_id).expect("worlds-core export phrase");
    assert_eq!(core_phrase, vecs.phrase_24_words);

    // 2. Root seed, public key, and W3C did:key parity
    let root_kp = phrase.derive_root_keypair("");
    assert_eq!(
        root_kp.seed_bytes().as_slice(),
        hex_decode(&vecs.root_seed_hex)
    );
    assert_eq!(
        root_kp.public_key().as_slice(),
        hex_decode(&vecs.public_key_hex)
    );
    assert_eq!(root_kp.to_did_key(), vecs.did_key);
    assert_eq!(core_id.did(), vecs.did_key);

    let restored_id =
        restore_from_recovery_phrase(&vecs.phrase_24_words).expect("restore 24-word phrase");
    assert_eq!(restored_id.did(), vecs.did_key);

    // 3. RFC 8032 Ed25519 signature parity
    let sig = root_kp.sign(vecs.challenge_utf8.as_bytes());
    assert_eq!(sig.as_slice(), hex_decode(&vecs.ed25519_signature_hex));
    let pubkey = did_key_to_pubkey(&vecs.did_key).expect("decode did:key");
    assert!(ed25519_verify(
        &pubkey,
        vecs.challenge_utf8.as_bytes(),
        &sig
    ));
    assert_eq!(core_id.sign(vecs.challenge_utf8.as_bytes()), sig);
    core_id.self_verify().expect("core_id self_verify");

    // 4. Argon2id + XChaCha20-Poly1305 lpvault/v1 byte-for-byte parity & cross-unlock
    let avatar_hash: [u8; 32] = hex_decode(&vecs.vault_profile.avatar_hash_hex)
        .try_into()
        .expect("32-byte avatar hash");
    let payload = VaultPayload::from_root_keypair(
        &root_kp,
        AvatarProfile {
            display_name: vecs.vault_profile.display_name.clone(),
            avatar_asset_hash: avatar_hash,
        },
        Vec::new(),
        Vec::new(),
        [0u8; 32],
        true,
        vecs.vault_profile.updated_at,
    );

    let argon_salt: [u8; 16] = hex_decode(&vecs.argon2id_vault.salt_hex)
        .try_into()
        .expect("16-byte argon salt");
    let argon_nonce: [u8; 24] = hex_decode(&vecs.argon2id_vault.nonce_hex)
        .try_into()
        .expect("24-byte argon nonce");
    let rust_argon_vault = EncryptedVault::seal_with_passphrase_with_random(
        &payload,
        &vecs.argon2id_vault.passphrase,
        Argon2idParams {
            memory_kib: vecs.argon2id_vault.memory_kib,
            iterations: vecs.argon2id_vault.iterations,
            parallelism: vecs.argon2id_vault.parallelism,
        },
        argon_salt,
        argon_nonce,
    )
    .expect("seal argon2id vault");
    let wasm_argon_bytes = hex_decode(&vecs.argon2id_vault.vault_bytes_hex);
    assert_eq!(
        rust_argon_vault.to_bytes(),
        wasm_argon_bytes,
        "Argon2id lpvault/v1 bytes must match byte-for-byte between Rust and WASM"
    );

    // Unlock WASM-created Argon2id vault via worlds-core
    let (unlocked_id, unlocked_payload) =
        restore_from_vault_bytes(&wasm_argon_bytes, &vecs.argon2id_vault.passphrase)
            .expect("worlds-core should unlock WASM-sealed Argon2id lpvault/v1");
    assert_eq!(unlocked_id.did(), vecs.did_key);
    assert_eq!(
        unlocked_payload.profile.display_name,
        vecs.vault_profile.display_name
    );

    // 5. Passkey PRF + XChaCha20-Poly1305 lpvault/v1 byte-for-byte parity & cross-unlock
    let prf_output = hex_decode(&vecs.passkey_prf_vault.prf_output_hex);
    let prf_salt: [u8; 32] = hex_decode(&vecs.passkey_prf_vault.salt_hex)
        .try_into()
        .expect("32-byte prf salt");
    let prf_nonce: [u8; 24] = hex_decode(&vecs.passkey_prf_vault.nonce_hex)
        .try_into()
        .expect("24-byte prf nonce");
    let rust_prf_vault = EncryptedVault::seal_with_passkey_prf_with_random(
        &payload,
        vecs.passkey_prf_vault
            .credential_id_utf8
            .as_bytes()
            .to_vec(),
        vecs.passkey_prf_vault.rp_id.clone(),
        &prf_output,
        prf_salt,
        prf_nonce,
    )
    .expect("seal passkey prf vault");
    let wasm_prf_bytes = hex_decode(&vecs.passkey_prf_vault.vault_bytes_hex);
    assert_eq!(
        rust_prf_vault.to_bytes(),
        wasm_prf_bytes,
        "Passkey PRF lpvault/v1 bytes must match byte-for-byte between Rust and WASM"
    );

    let prf_envelope = EncryptedVault::from_bytes(&wasm_prf_bytes).expect("parse PRF vault");
    let unlocked_prf = prf_envelope
        .unlock(VaultUnlockCredential::PasskeyPrfOutput(&prf_output))
        .expect("worlds-identity should unlock WASM-sealed Passkey PRF lpvault/v1");
    assert_eq!(
        unlocked_prf.restore_root_keypair().to_did_key(),
        vecs.did_key
    );
}

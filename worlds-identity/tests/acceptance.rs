//! End-to-end acceptance tests for Linkpoint Worlds Encrypted Recovery Phrase
//! Vault with Delegated Device Pairing.
//!
//! Each test maps directly to the acceptance criteria, functional requirements,
//! and security guardrails in the specification (`docs/IDENTITY-RECOVERY.md`).

use worlds_identity::backup_gate::{BackupGate, BackupGateError, ProtectedAction};
use worlds_identity::crypto::argon2id::Argon2idParams;
use worlds_identity::crypto::blake3::blake3_hash;
use worlds_identity::crypto::ed25519::Ed25519Keypair;
use worlds_identity::federation::{
    anchor_purchase_receipt, mint_purchase_receipt, publish_key_log, receipt_record_hash,
    AssetProvenance, BlobStore, FederatedWorldNode, FederationError, InMemoryBlobStore,
    IssuanceAnchor,
};
use worlds_identity::key_log::{
    CreatorKeyGrant, DeviceGrant, DevicePlatform, KeyLogError, KeyStateEvent, KeyStateLog,
    RevocationReason,
};
use worlds_identity::mnemonic::{MnemonicError, RecoveryPhrase, Wordlist};
use worlds_identity::pairing::{
    PairingError, PairingHost, PairingRequest, PairingTicket, DEFAULT_PAIRING_TTL_SECS,
};
use worlds_identity::vault::{
    AvatarProfile, EncryptedVault, SocialContact, VaultError, VaultPayload, VaultUnlockCredential,
};

/// Acceptance Criterion 1:
/// A player creates a Root DID, backs up the encrypted vault, wipes local
/// storage, and restores their avatar, social graph, and purchase receipts on
/// a new client (via both encrypted vault unlock AND 24-word recovery phrase).
#[test]
fn ac1_create_root_did_backup_wipe_and_restore_on_new_client() {
    let wl = Wordlist::embedded_offline();
    let mut blob_store = InMemoryBlobStore::new();

    // 1. Onboarding: generate 24-word recovery phrase -> deterministic Root DID
    let phrase = RecoveryPhrase::generate(&wl).unwrap();
    assert_eq!(phrase.words().len(), 24);
    let phrase_backup_text = phrase.to_phrase_string();
    let root_kp = phrase.derive_root_keypair("");
    let root_did = root_kp.to_did_key();

    // Create initial device subkey and Genesis key-state log
    let desktop_kp = Ed25519Keypair::generate().unwrap();
    let mut player_log = KeyStateLog::create_genesis(
        &root_kp,
        DeviceGrant {
            endpoint_id: desktop_kp.public_key(),
            label: "Desktop-Linux".to_string(),
            platform: DevicePlatform::Desktop,
        },
        1_797_000_000,
    );

    // Backup verification gate blocks first paid purchase until verified
    let mut gate = BackupGate::new();
    assert!(gate.check_action(ProtectedAction::ExploreFreeWorld).is_ok());
    assert!(matches!(
        gate.check_action(ProtectedAction::PaidMarketplacePurchase),
        Err(BackupGateError::BackupRequired { .. })
    ));

    // Player confirms 3 words from their 24-word phrase
    let w = phrase.words().to_vec();
    gate.verify_with_phrase_challenge(
        &phrase,
        &[(1, &w[0]), (12, &w[11]), (24, &w[23])],
        1_797_000_010,
    )
    .unwrap();
    assert!(gate
        .check_action(ProtectedAction::PaidMarketplacePurchase)
        .is_ok());

    // Simulate purchasing an item from a creator
    let creator_root = Ed25519Keypair::generate().unwrap();
    let creator_sub = Ed25519Keypair::generate().unwrap();
    let mut creator_log = KeyStateLog::create_genesis(
        &creator_root,
        DeviceGrant {
            endpoint_id: Ed25519Keypair::generate().unwrap().public_key(),
            label: "Creator-Studio".to_string(),
            platform: DevicePlatform::Desktop,
        },
        1_797_000_000,
    );
    creator_log
        .append_signed(
            &creator_root,
            KeyStateEvent::AuthorizeCreatorKey {
                creator_key: CreatorKeyGrant {
                    signing_pubkey: creator_sub.public_key(),
                    label: "Studio-2026".to_string(),
                },
            },
            1_797_000_005,
        )
        .unwrap();
    let creator_ann = publish_key_log(&mut blob_store, &creator_log);

    let asset_hash = blake3_hash(b"glb-cyber-jacket-v1");
    let receipt = mint_purchase_receipt(
        "rcpt-001".to_string(),
        root_did.clone(),
        creator_root.to_did_key(),
        asset_hash,
        &creator_sub,
        creator_log.head_seq(),
        1_797_000_020,
    );

    // Seal encrypted vault locally and pin to peer/cloud blob storage
    let passphrase = "ocean-violet-granite-42!";
    let payload = VaultPayload::from_root_keypair(
        &root_kp,
        AvatarProfile {
            display_name: "NovaExplorer".to_string(),
            avatar_asset_hash: blake3_hash(b"avatar-mesh-v1"),
        },
        vec![SocialContact {
            peer_root_did: creator_root.to_did_key(),
            nickname: "StudioCreator".to_string(),
        }],
        vec![receipt.clone()],
        player_log.head_hash(),
        gate.is_verified(),
        1_797_000_030,
    );
    let encrypted_vault =
        EncryptedVault::seal_with_passphrase(&payload, passphrase, Argon2idParams::TEST_FAST)
            .unwrap();
    let vault_bytes = encrypted_vault.to_bytes();
    let vault_blob_hash = blob_store.put_blob(vault_bytes.clone());

    // Guardrail: serialized vault never contains passphrase or plaintext phrase words
    assert!(!vault_bytes
        .windows(passphrase.len())
        .any(|win| win == passphrase.as_bytes()));

    // 2. Wipe local storage (drop local keys/payloads) and restore on a brand-new client
    drop(root_kp);
    drop(payload);

    let fetched_vault_bytes = blob_store.get_blob(&vault_blob_hash).unwrap();
    let parsed_vault = EncryptedVault::from_bytes(fetched_vault_bytes).unwrap();
    let restored_payload = parsed_vault
        .unlock(VaultUnlockCredential::Passphrase(passphrase))
        .unwrap();
    let restored_root = restored_payload.restore_root_keypair();
    assert_eq!(restored_root.to_did_key(), root_did);
    assert_eq!(restored_payload.profile.display_name, "NovaExplorer");
    assert_eq!(restored_payload.contacts.len(), 1);
    assert_eq!(restored_payload.receipts, vec![receipt.clone()]);
    assert!(restored_payload.backup_verified);

    // New client verifies restored purchase receipt against federated world node
    let mut world = FederatedWorldNode::new();
    world
        .sync_from_announcement(&creator_ann, &blob_store)
        .unwrap();
    world
        .verify_purchase_receipt(&restored_payload.receipts[0], &restored_root.to_did_key())
        .unwrap();

    // 3. Also verify deterministic restore from the 24-word recovery phrase alone
    let recovered_phrase = RecoveryPhrase::parse(&phrase_backup_text, &wl).unwrap();
    let phrase_restored_root = recovered_phrase.derive_root_keypair("");
    assert_eq!(phrase_restored_root.to_did_key(), root_did);

    // Restored Root DID can issue a fresh device subkey on the new machine
    let new_laptop = Ed25519Keypair::generate().unwrap();
    player_log
        .append_signed(
            &phrase_restored_root,
            KeyStateEvent::AuthorizeDevice {
                device: DeviceGrant {
                    endpoint_id: new_laptop.public_key(),
                    label: "New-Laptop".to_string(),
                    platform: DevicePlatform::Desktop,
                },
            },
            1_797_000_100,
        )
        .unwrap();
    assert!(player_log.view().is_device_active(&new_laptop.public_key()));
}

/// Acceptance Criterion 2:
/// A player pairs Linkpoint-Android with a desktop client using a QR ticket and
/// accesses the same DID without exporting the root private key.
/// Also verifies that the paired mobile subkey CANNOT sign rotations/revocations
/// and that pairing tickets reject replay and expiration.
#[test]
fn ac2_pair_linkpoint_android_via_qr_ticket_without_exporting_root_key() {
    let root_kp = Ed25519Keypair::generate().unwrap();
    let desktop_kp = Ed25519Keypair::generate().unwrap();
    let mut key_log = KeyStateLog::create_genesis(
        &root_kp,
        DeviceGrant {
            endpoint_id: desktop_kp.public_key(),
            label: "Desktop-Main".to_string(),
            platform: DevicePlatform::Desktop,
        },
        1_797_001_000,
    );

    let mut host = PairingHost::new();

    // Action 1 (Desktop): issue short-lived QR pairing ticket
    let ticket = host
        .issue_ticket(
            &root_kp.to_did_key(),
            &desktop_kp,
            "https://relay.linkpoint.worlds".to_string(),
            1_797_001_010,
            DEFAULT_PAIRING_TTL_SECS,
        )
        .unwrap();
    let qr_uri = ticket.to_qr_uri();
    assert!(qr_uri.starts_with("lpworld-pair://v1/"));

    // Action 2 & 3 (Linkpoint-Android): scan QR, generate local device keypair, send PairingRequest
    let scanned_ticket = PairingTicket::from_qr_uri(&qr_uri).unwrap();
    assert_eq!(scanned_ticket.root_did, root_kp.to_did_key());

    let android_kp = Ed25519Keypair::generate().unwrap();
    let request = PairingRequest::create_from_ticket(
        &scanned_ticket,
        &android_kp,
        "Pixel-9-Linkpoint-Android".to_string(),
        DevicePlatform::Android,
        1_797_001_020,
    )
    .unwrap();

    // Action 4 (Desktop): approve request, append Root-signed AuthorizeDevice, return sync payload
    let response = host
        .approve_request(
            &request,
            &root_kp,
            &mut key_log,
            AvatarProfile {
                display_name: "Kaleaon".to_string(),
                avatar_asset_hash: [0x33; 32],
            },
            vec![],
            1_797_001_025,
        )
        .unwrap();

    assert_eq!(response.root_did, root_kp.to_did_key());
    assert!(response
        .key_state_log
        .view()
        .is_device_active(&android_kp.public_key()));
    assert!(response
        .key_state_log
        .view()
        .is_device_active(&desktop_kp.public_key()));

    // Replay of the same pairing ticket MUST be rejected
    let replay_err = host
        .approve_request(
            &request,
            &root_kp,
            &mut key_log,
            AvatarProfile {
                display_name: "Kaleaon".to_string(),
                avatar_asset_hash: [0x33; 32],
            },
            vec![],
            1_797_001_030,
        )
        .unwrap_err();
    assert_eq!(replay_err, PairingError::UnknownOrConsumedTicket);

    // Expired ticket MUST be rejected on scan/request creation
    let expired_err = PairingRequest::create_from_ticket(
        &scanned_ticket,
        &android_kp,
        "Late-Phone".to_string(),
        DevicePlatform::Android,
        1_797_001_010 + DEFAULT_PAIRING_TTL_SECS + 1,
    )
    .unwrap_err();
    assert_eq!(expired_err, PairingError::TicketExpired);

    // Guardrail: Android delegated subkey NEVER received root private key and
    // CANNOT sign key-state revocations or rotations.
    let mut mobile_log_copy = response.key_state_log.clone();
    let unauthorized = mobile_log_copy
        .append_signed(
            &android_kp,
            KeyStateEvent::RevokeDevice {
                endpoint_id: desktop_kp.public_key(),
                reason: RevocationReason::LostOrStolen,
            },
            1_797_001_050,
        )
        .unwrap_err();
    assert_eq!(unauthorized, KeyLogError::InvalidRootSignature);
}

/// Acceptance Criterion 3:
/// Revoking a compromised device subkey causes federated worlds and `iroh`
/// peers to reject that `EndpointId` within one sync cycle while still honoring
/// existing purchase receipts.
#[test]
fn ac3_revoking_stolen_device_rejects_endpoint_within_one_sync_cycle() {
    let mut blob_store = InMemoryBlobStore::new();
    let root_kp = Ed25519Keypair::generate().unwrap();
    let desktop_kp = Ed25519Keypair::generate().unwrap();
    let stolen_phone_kp = Ed25519Keypair::generate().unwrap();

    let mut player_log = KeyStateLog::create_genesis(
        &root_kp,
        DeviceGrant {
            endpoint_id: desktop_kp.public_key(),
            label: "Desktop".to_string(),
            platform: DevicePlatform::Desktop,
        },
        1_797_002_000,
    );
    player_log
        .append_signed(
            &root_kp,
            KeyStateEvent::AuthorizeDevice {
                device: DeviceGrant {
                    endpoint_id: stolen_phone_kp.public_key(),
                    label: "Phone".to_string(),
                    platform: DevicePlatform::Android,
                },
            },
            1_797_002_010,
        )
        .unwrap();

    // Federated world & iroh peer initially sync and admit the phone
    let ann_initial = publish_key_log(&mut blob_store, &player_log);
    let mut federated_world = FederatedWorldNode::new();
    let mut iroh_peer = FederatedWorldNode::new();
    federated_world
        .sync_from_announcement(&ann_initial, &blob_store)
        .unwrap();
    iroh_peer
        .sync_from_announcement(&ann_initial, &blob_store)
        .unwrap();
    assert!(federated_world
        .admit_endpoint(&root_kp.to_did_key(), &stolen_phone_kp.public_key())
        .is_ok());
    assert!(iroh_peer
        .admit_endpoint(&root_kp.to_did_key(), &stolen_phone_kp.public_key())
        .is_ok());

    // Phone is stolen! Player recovers Root DID on a new client, revokes stolen phone,
    // and issues a fresh device subkey.
    let replacement_phone_kp = Ed25519Keypair::generate().unwrap();
    player_log
        .append_signed(
            &root_kp,
            KeyStateEvent::RevokeDevice {
                endpoint_id: stolen_phone_kp.public_key(),
                reason: RevocationReason::LostOrStolen,
            },
            1_797_002_100,
        )
        .unwrap();
    player_log
        .append_signed(
            &root_kp,
            KeyStateEvent::AuthorizeDevice {
                device: DeviceGrant {
                    endpoint_id: replacement_phone_kp.public_key(),
                    label: "Replacement-Phone".to_string(),
                    platform: DevicePlatform::Android,
                },
            },
            1_797_002_101,
        )
        .unwrap();

    // Publish updated log to iroh-blobs -> 1 sync cycle!
    let ann_revoked = publish_key_log(&mut blob_store, &player_log);
    assert_eq!(
        federated_world
            .sync_from_announcement(&ann_revoked, &blob_store)
            .unwrap(),
        2
    );
    assert_eq!(
        iroh_peer
            .sync_from_announcement(&ann_revoked, &blob_store)
            .unwrap(),
        2
    );

    // Both federated world and iroh peer immediately reject the stolen EndpointId
    assert_eq!(
        federated_world.admit_endpoint(&root_kp.to_did_key(), &stolen_phone_kp.public_key()),
        Err(FederationError::EndpointRevokedOrUnauthorized)
    );
    assert_eq!(
        iroh_peer.admit_endpoint(&root_kp.to_did_key(), &stolen_phone_kp.public_key()),
        Err(FederationError::EndpointRevokedOrUnauthorized)
    );

    // Replacement phone and desktop remain admitted
    assert!(federated_world
        .admit_endpoint(&root_kp.to_did_key(), &replacement_phone_kp.public_key())
        .is_ok());
    assert!(federated_world
        .admit_endpoint(&root_kp.to_did_key(), &desktop_kp.public_key())
        .is_ok());
}

/// Acceptance Criterion 4:
/// A creator rotates a compromised signing subkey, and marketplaces continue to
/// validate both prior and new signed assets/receipts under the same Root DID,
/// while rejecting assets signed by the old key AFTER its revocation.
#[test]
fn ac4_creator_key_rotation_preserves_prior_and_new_provenance() {
    let mut blob_store = InMemoryBlobStore::new();
    let creator_root = Ed25519Keypair::generate().unwrap();
    let creator_did = creator_root.to_did_key();
    let buyer_did = Ed25519Keypair::generate().unwrap().to_did_key();

    // Backup verification gate blocks first creator asset upload until verified
    let mut creator_gate = BackupGate::new();
    assert!(matches!(
        creator_gate.check_action(ProtectedAction::CreatorAssetUpload),
        Err(BackupGateError::BackupRequired { .. })
    ));
    let creator_vault_payload = VaultPayload::from_root_keypair(
        &creator_root,
        AvatarProfile {
            display_name: "StudioCreator".to_string(),
            avatar_asset_hash: [0x22; 32],
        },
        vec![],
        vec![],
        [0; 32],
        false,
        1_797_003_000,
    );
    let creator_prf = [0x88u8; 32];
    let creator_vault = EncryptedVault::seal_with_passkey_prf(
        &creator_vault_payload,
        vec![9, 8, 7],
        "worlds.linkpoint.app".to_string(),
        &creator_prf,
    )
    .unwrap();
    creator_gate
        .verify_with_vault_unlock(
            &creator_vault,
            VaultUnlockCredential::PasskeyPrfOutput(&creator_prf),
            1_797_003_005,
        )
        .unwrap();
    assert!(creator_gate
        .check_action(ProtectedAction::CreatorAssetUpload)
        .is_ok());

    let creator_key_v1 = Ed25519Keypair::generate().unwrap();
    let creator_key_v2 = Ed25519Keypair::generate().unwrap();

    let mut creator_log = KeyStateLog::create_genesis(
        &creator_root,
        DeviceGrant {
            endpoint_id: Ed25519Keypair::generate().unwrap().public_key(),
            label: "Creator-Workstation".to_string(),
            platform: DevicePlatform::Desktop,
        },
        1_797_003_000,
    );
    creator_log
        .append_signed(
            &creator_root,
            KeyStateEvent::AuthorizeCreatorKey {
                creator_key: CreatorKeyGrant {
                    signing_pubkey: creator_key_v1.public_key(),
                    label: "Catalog-Key-v1".to_string(),
                },
            },
            1_797_003_010,
        )
        .unwrap();

    // Creator publishes Asset #1 and mints purchase receipts with Key v1 (at seq 1),
    // anchoring them with the Root DID before any compromise occurs.
    let mut asset_v1 = AssetProvenance::sign(
        creator_did.clone(),
        b"glb-crystal-tower-v1",
        "CC-BY-4.0-Commercial".to_string(),
        &creator_key_v1,
        creator_log.head_seq(),
        1_797_003_020,
    );
    asset_v1.anchor_with_root(&creator_root, creator_log.head_seq(), 1_797_003_021);

    let mut receipt_v1 = mint_purchase_receipt(
        "rcpt-creator-01".to_string(),
        buyer_did.clone(),
        creator_did.clone(),
        asset_v1.asset_hash,
        &creator_key_v1,
        creator_log.head_seq(),
        1_797_003_025,
    );
    anchor_purchase_receipt(
        &mut receipt_v1,
        &creator_root,
        creator_log.head_seq(),
        1_797_003_026,
    );

    // Also mint a receipt without an embedded anchor, anchored instead in the
    // creator's Root-signed key-state log so restored vaults can resolve it.
    let receipt_v1_log_anchored = mint_purchase_receipt(
        "rcpt-creator-01-log".to_string(),
        buyer_did.clone(),
        creator_did.clone(),
        asset_v1.asset_hash,
        &creator_key_v1,
        creator_log.head_seq(),
        1_797_003_030,
    );
    creator_log
        .append_signed(
            &creator_root,
            KeyStateEvent::AnchorIssuance {
                record_hash: receipt_record_hash(&receipt_v1_log_anchored),
            },
            1_797_003_035,
        )
        .unwrap();

    // Desktop compromise suspected! Creator uses Root DID to rotate v1 -> v2 (at seq 3)
    creator_log
        .append_signed(
            &creator_root,
            KeyStateEvent::RotateCreatorKey {
                old_pubkey: creator_key_v1.public_key(),
                new_key: CreatorKeyGrant {
                    signing_pubkey: creator_key_v2.public_key(),
                    label: "Catalog-Key-v2".to_string(),
                },
                reason: RevocationReason::SuspectedCompromise,
            },
            1_797_003_100,
        )
        .unwrap();

    // Creator publishes Asset #2 and mints a purchase receipt with Key v2 (at seq 3)
    let asset_v2 = AssetProvenance::sign(
        creator_did.clone(),
        b"glb-crystal-tower-v2",
        "CC-BY-4.0-Commercial".to_string(),
        &creator_key_v2,
        creator_log.head_seq(),
        1_797_003_110,
    );
    let receipt_v2 = mint_purchase_receipt(
        "rcpt-creator-02".to_string(),
        buyer_did.clone(),
        creator_did.clone(),
        asset_v2.asset_hash,
        &creator_key_v2,
        creator_log.head_seq(),
        1_797_003_115,
    );

    // Attacker tries to sign a new counterfeit asset using the revoked Key v1 AFTER rotation
    let forged_after_revocation = AssetProvenance::sign(
        creator_did.clone(),
        b"glb-counterfeit-malware",
        "Fake".to_string(),
        &creator_key_v1,
        creator_log.head_seq(),
        1_797_003_120,
    );

    // Attacker tries to BACKDATE a forged asset and receipt into Key v1's prior
    // validity window (issued_at_seq = 1, issued_at_ts < revocation_ts)
    let backdated_provenance = AssetProvenance::sign(
        creator_did.clone(),
        b"asset-forged-marker",
        "Forged-License".to_string(),
        &creator_key_v1,
        1,
        1_797_003_050,
    );
    let backdated_receipt = mint_purchase_receipt(
        "rcpt-forged-marker".to_string(),
        buyer_did.clone(),
        creator_did.clone(),
        blake3_hash(b"asset-forged-marker"),
        &creator_key_v1,
        1,
        1_797_003_050,
    );

    // Attacker tries to forge an anchor using the compromised subkey itself
    let mut forged_anchor_provenance = backdated_provenance.clone();
    forged_anchor_provenance.anchor = Some(IssuanceAnchor::sign(
        &creator_key_v1,
        forged_anchor_provenance.record_hash(),
        1,
        1_797_003_051,
    ));

    // Attacker tries to transplant a legitimate Root-signed anchor onto a forged record
    let mut transplanted_anchor_provenance = backdated_provenance.clone();
    transplanted_anchor_provenance.anchor = asset_v1.anchor.clone();
    let mut transplanted_anchor_receipt = backdated_receipt.clone();
    transplanted_anchor_receipt.anchor = receipt_v1.anchor.clone();

    // Marketplace syncs the rotated key-state log
    let ann = publish_key_log(&mut blob_store, &creator_log);
    let mut marketplace = FederatedWorldNode::new();
    marketplace
        .sync_from_announcement(&ann, &blob_store)
        .unwrap();

    // Anchored prior (v1) AND new (v2) assets & receipts validate under the same Root DID
    assert!(marketplace.verify_asset_provenance(&asset_v1).is_ok());
    assert!(marketplace.verify_asset_provenance(&asset_v2).is_ok());
    assert!(marketplace
        .verify_purchase_receipt(&receipt_v1, &buyer_did)
        .is_ok());
    assert!(marketplace
        .verify_purchase_receipt(&receipt_v1_log_anchored, &buyer_did)
        .is_ok());
    assert!(marketplace
        .verify_purchase_receipt(&receipt_v2, &buyer_did)
        .is_ok());

    // Counterfeit asset signed with revoked Key v1 after rotation is REJECTED
    assert_eq!(
        marketplace.verify_asset_provenance(&forged_after_revocation),
        Err(FederationError::CreatorKeyNotAuthorizedAtIssuance)
    );

    // Backdated unanchored provenance and receipt from compromise-revoked Key v1 are REJECTED
    assert_eq!(
        marketplace.verify_asset_provenance(&backdated_provenance),
        Err(FederationError::CreatorKeyNotAuthorizedAtIssuance)
    );
    assert_eq!(
        marketplace.verify_purchase_receipt(&backdated_receipt, &buyer_did),
        Err(FederationError::CreatorKeyNotAuthorizedAtIssuance)
    );

    // Forged-signature and transplanted anchors are REJECTED
    assert_eq!(
        marketplace.verify_asset_provenance(&forged_anchor_provenance),
        Err(FederationError::CreatorKeyNotAuthorizedAtIssuance)
    );
    assert_eq!(
        marketplace.verify_asset_provenance(&transplanted_anchor_provenance),
        Err(FederationError::CreatorKeyNotAuthorizedAtIssuance)
    );
    assert_eq!(
        marketplace.verify_purchase_receipt(&transplanted_anchor_receipt, &buyer_did),
        Err(FederationError::CreatorKeyNotAuthorizedAtIssuance)
    );

    // Buyer vault backup/restore preserves both embedded-anchored and log-anchored
    // receipts across the creator's SuspectedCompromise rotation.
    let buyer_root = Ed25519Keypair::generate().unwrap();
    let buyer_vault_did = buyer_root.to_did_key();
    let mut vault_rcpt_embedded = mint_purchase_receipt(
        "rcpt-vault-embedded".to_string(),
        buyer_vault_did.clone(),
        creator_did.clone(),
        asset_v1.asset_hash,
        &creator_key_v1,
        1,
        1_797_003_025,
    );
    anchor_purchase_receipt(&mut vault_rcpt_embedded, &creator_root, 1, 1_797_003_026);
    let vault_payload = VaultPayload::from_root_keypair(
        &buyer_root,
        AvatarProfile {
            display_name: "BuyerVault".to_string(),
            avatar_asset_hash: [0x44; 32],
        },
        vec![],
        vec![vault_rcpt_embedded.clone()],
        [0; 32],
        true,
        1_797_003_040,
    );
    let sealed_buyer_vault = EncryptedVault::seal_with_passphrase(
        &vault_payload,
        "buyer-vault-passphrase!",
        Argon2idParams::TEST_FAST,
    )
    .unwrap();
    let restored_buyer_vault = EncryptedVault::from_bytes(&sealed_buyer_vault.to_bytes())
        .unwrap()
        .unlock(VaultUnlockCredential::Passphrase("buyer-vault-passphrase!"))
        .unwrap();
    assert_eq!(restored_buyer_vault.receipts, vec![vault_rcpt_embedded]);
    assert!(marketplace
        .verify_purchase_receipt(&restored_buyer_vault.receipts[0], &buyer_vault_did)
        .is_ok());

    // Routine ScheduledRotation and DeviceRetired rotations continue accepting
    // prior unanchored assets & receipts within [authorized_at, revoked_at).
    for routine_reason in [
        RevocationReason::ScheduledRotation,
        RevocationReason::DeviceRetired,
    ] {
        let r_root = Ed25519Keypair::generate().unwrap();
        let r_did = r_root.to_did_key();
        let r_k1 = Ed25519Keypair::generate().unwrap();
        let r_k2 = Ed25519Keypair::generate().unwrap();
        let mut r_log = KeyStateLog::create_genesis(
            &r_root,
            DeviceGrant {
                endpoint_id: Ed25519Keypair::generate().unwrap().public_key(),
                label: "Routine-Host".to_string(),
                platform: DevicePlatform::Desktop,
            },
            1_797_004_000,
        );
        r_log
            .append_signed(
                &r_root,
                KeyStateEvent::AuthorizeCreatorKey {
                    creator_key: CreatorKeyGrant {
                        signing_pubkey: r_k1.public_key(),
                        label: "Routine-v1".to_string(),
                    },
                },
                1_797_004_010,
            )
            .unwrap();
        let unanchored_asset = AssetProvenance::sign(
            r_did.clone(),
            b"routine-asset-v1",
            "CC-BY-4.0".to_string(),
            &r_k1,
            1,
            1_797_004_020,
        );
        let unanchored_receipt = mint_purchase_receipt(
            "rcpt-routine-01".to_string(),
            buyer_did.clone(),
            r_did.clone(),
            unanchored_asset.asset_hash,
            &r_k1,
            1,
            1_797_004_025,
        );
        r_log
            .append_signed(
                &r_root,
                KeyStateEvent::RotateCreatorKey {
                    old_pubkey: r_k1.public_key(),
                    new_key: CreatorKeyGrant {
                        signing_pubkey: r_k2.public_key(),
                        label: "Routine-v2".to_string(),
                    },
                    reason: routine_reason,
                },
                1_797_004_100,
            )
            .unwrap();
        let r_ann = publish_key_log(&mut blob_store, &r_log);
        marketplace
            .sync_from_announcement(&r_ann, &blob_store)
            .unwrap();
        assert!(marketplace
            .verify_asset_provenance(&unanchored_asset)
            .is_ok());
        assert!(marketplace
            .verify_purchase_receipt(&unanchored_receipt, &buyer_did)
            .is_ok());
        let after_routine = AssetProvenance::sign(
            r_did,
            b"routine-asset-after-revocation",
            "CC-BY-4.0".to_string(),
            &r_k1,
            2,
            1_797_004_110,
        );
        assert_eq!(
            marketplace.verify_asset_provenance(&after_routine),
            Err(FederationError::CreatorKeyNotAuthorizedAtIssuance)
        );
    }

    // LostOrStolen rotation enforces the same compromise anchoring requirement.
    let stolen_root = Ed25519Keypair::generate().unwrap();
    let stolen_did = stolen_root.to_did_key();
    let stolen_k1 = Ed25519Keypair::generate().unwrap();
    let stolen_k2 = Ed25519Keypair::generate().unwrap();
    let mut stolen_log = KeyStateLog::create_genesis(
        &stolen_root,
        DeviceGrant {
            endpoint_id: Ed25519Keypair::generate().unwrap().public_key(),
            label: "Stolen-Host".to_string(),
            platform: DevicePlatform::Desktop,
        },
        1_797_005_000,
    );
    stolen_log
        .append_signed(
            &stolen_root,
            KeyStateEvent::AuthorizeCreatorKey {
                creator_key: CreatorKeyGrant {
                    signing_pubkey: stolen_k1.public_key(),
                    label: "Stolen-v1".to_string(),
                },
            },
            1_797_005_010,
        )
        .unwrap();
    let mut stolen_anchored_asset = AssetProvenance::sign(
        stolen_did.clone(),
        b"stolen-pre-rotation-asset",
        "CC-BY-4.0".to_string(),
        &stolen_k1,
        1,
        1_797_005_020,
    );
    stolen_anchored_asset.anchor_with_root(&stolen_root, 1, 1_797_005_021);
    let stolen_backdated_asset = AssetProvenance::sign(
        stolen_did,
        b"stolen-forged-backdated",
        "Fake".to_string(),
        &stolen_k1,
        1,
        1_797_005_030,
    );
    stolen_log
        .append_signed(
            &stolen_root,
            KeyStateEvent::RotateCreatorKey {
                old_pubkey: stolen_k1.public_key(),
                new_key: CreatorKeyGrant {
                    signing_pubkey: stolen_k2.public_key(),
                    label: "Stolen-v2".to_string(),
                },
                reason: RevocationReason::LostOrStolen,
            },
            1_797_005_100,
        )
        .unwrap();
    let stolen_ann = publish_key_log(&mut blob_store, &stolen_log);
    marketplace
        .sync_from_announcement(&stolen_ann, &blob_store)
        .unwrap();
    assert!(marketplace
        .verify_asset_provenance(&stolen_anchored_asset)
        .is_ok());
    assert_eq!(
        marketplace.verify_asset_provenance(&stolen_backdated_asset),
        Err(FederationError::CreatorKeyNotAuthorizedAtIssuance)
    );
}

/// Acceptance Criterion 5:
/// Error messages during vault unlock or recovery phrase entry explain the
/// exact failure and next step without exposing secret material.
#[test]
fn ac5_error_messages_explain_failure_and_next_step_without_secret_leakage() {
    let wl = Wordlist::embedded_offline();
    let phrase = RecoveryPhrase::generate(&wl).unwrap();
    let root_kp = phrase.derive_root_keypair("");

    // 1. Recovery phrase errors
    let bad_count = RecoveryPhrase::parse("amberarc anchorbay", &wl).unwrap_err();
    assert_eq!(bad_count, MnemonicError::InvalidWordCount { found: 2 });
    let msg = bad_count.to_string();
    assert!(msg.contains("24 recovery words"));
    assert!(msg.contains("try again"));
    assert!(!msg.contains("amberarc"));

    let mut words = phrase.words().to_vec();
    words[4] = "notarealwordsecret99".to_string();
    let unknown = RecoveryPhrase::parse(&words.join(" "), &wl).unwrap_err();
    assert_eq!(
        unknown,
        MnemonicError::UnknownWordAtPosition {
            position_1_based: 5
        }
    );
    let msg = unknown.to_string();
    assert!(msg.contains("#5"));
    assert!(msg.contains("Check spelling"));
    assert!(!msg.contains("notarealwordsecret99"));

    // 2. Vault unlock errors
    let payload = VaultPayload::from_root_keypair(
        &root_kp,
        AvatarProfile {
            display_name: "Tester".to_string(),
            avatar_asset_hash: [0; 32],
        },
        vec![],
        vec![],
        [0; 32],
        true,
        1_797_004_000,
    );
    let secret_pass = "MyUltraSecretPassphrase#2026";
    let wrong_pass = "WrongGuessSecret#9999";
    let vault =
        EncryptedVault::seal_with_passphrase(&payload, secret_pass, Argon2idParams::TEST_FAST)
            .unwrap();

    // Wrong passphrase
    let auth_err = vault
        .unlock(VaultUnlockCredential::Passphrase(wrong_pass))
        .unwrap_err();
    assert_eq!(auth_err, VaultError::AuthenticationFailed);
    let msg = auth_err.to_string();
    assert!(msg.contains("incorrect passphrase/passkey"));
    assert!(msg.contains("24-word recovery phrase"));
    assert!(!msg.contains(wrong_pass));
    assert!(!msg.contains(secret_pass));

    // Wrong unlock method (passkey provided for passphrase vault)
    let kdf_err = vault
        .unlock(VaultUnlockCredential::PasskeyPrfOutput(&[0xde, 0xad]))
        .unwrap_err();
    assert_eq!(
        kdf_err,
        VaultError::KdfMismatch {
            expected: "passphrase"
        }
    );
    assert!(kdf_err.to_string().contains("Switch unlock method"));

    // Corrupted / invalid magic vault bytes
    let magic_err = EncryptedVault::from_bytes(b"NOT_A_VAULT_FILE").unwrap_err();
    assert_eq!(magic_err, VaultError::InvalidMagic);
    assert!(magic_err.to_string().contains(".lpvault"));

    // Truncated vault bytes
    let bytes = vault.to_bytes();
    let trunc_err = EncryptedVault::from_bytes(&bytes[..bytes.len() - 20]).unwrap_err();
    assert_eq!(trunc_err, VaultError::CorruptedData);
    assert!(trunc_err.to_string().contains("corrupted or truncated"));

    // Debug formatting of secrets must always be redacted
    assert!(!format!("{phrase:?}").contains(&phrase.words()[0]));
    assert!(format!("{phrase:?}").contains("<redacted>"));
    assert!(format!("{root_kp:?}").contains("<redacted>"));
    assert!(format!("{payload:?}").contains("<redacted>"));
}

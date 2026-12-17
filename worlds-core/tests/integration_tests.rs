use std::sync::Arc;

use worlds_core::backup::{
    encrypt_with_passkey_prf, export_recovery_kit_file_with_iterations, export_recovery_phrase,
    PlayerAssetState,
};
use worlds_core::identity::{KeychainStore, MemoryKeychain, FEDERATED_KEYCHAIN_NAMESPACE};
use worlds_core::invite::{InviteError, InviteRecoveryAction, SessionMode};
use worlds_core::session::{LocalSimulatedTransport, OnboardingPhase, WorldClient};

#[test]
fn acceptance_1_and_2_host_1to1_and_swarm_then_join_via_deep_link_and_qr() {
    let host_keychain = Arc::new(MemoryKeychain::new());
    let joiner_keychain = Arc::new(MemoryKeychain::new());
    let transport = LocalSimulatedTransport { peer_online: true };

    let mut host = WorldClient::launch(host_keychain, "Luna").unwrap();
    let mut joiner = WorldClient::launch(joiner_keychain, "Orion").unwrap();

    // First launch silently generates DIDs and never blocks on backup before entering a world.
    assert!(host.created_on_launch());
    assert!(!host.should_show_backup_prompt());

    // 1. Host a 1-to-1 personal world.
    let direct_panel = host
        .host_world(
            "Luna's Planet",
            SessionMode::Direct,
            Some(2_000_000_000),
            &transport,
        )
        .unwrap();
    assert!(!direct_panel.advanced_expanded);
    assert!(direct_panel.copy_invite_link.contains("#t="));
    assert!(!direct_panel
        .copy_invite_link
        .split('#')
        .next()
        .unwrap()
        .contains('?'));
    assert!(direct_panel.deep_link.starts_with("linkpoint://join?t="));
    assert!(direct_panel.qr_svg.contains("<svg"));

    // Joiner clicks desktop deep link without CLI arguments.
    let joined_direct = joiner
        .join_from_deep_link(&direct_panel.deep_link, 1_900_000_000, &transport)
        .unwrap();
    assert_eq!(joined_direct.world_name, "Luna's Planet");
    assert_eq!(joined_direct.mode, SessionMode::Direct);
    assert!(!joined_direct.is_host);

    // 2. Host an 8+ player iroh-gossip swarm.
    let swarm_panel = host
        .host_world(
            "Starlight Plaza",
            SessionMode::GossipSwarm,
            Some(2_000_000_000),
            &transport,
        )
        .unwrap();
    assert!(swarm_panel.copy_invite_link.contains("#t="));
    assert!(swarm_panel.qr_svg.contains("<svg"));

    // Joiner scans QR / opens HTTPS fragment link.
    let joined_swarm = joiner
        .join_from_deep_link(&swarm_panel.copy_invite_link, 1_900_000_000, &transport)
        .unwrap();
    assert_eq!(joined_swarm.world_name, "Starlight Plaza");
    assert_eq!(joined_swarm.mode, SessionMode::GossipSwarm);
}

#[test]
fn acceptance_3_invite_error_states_are_plain_language_with_recovery_actions() {
    let host_keychain = Arc::new(MemoryKeychain::new());
    let joiner_keychain = Arc::new(MemoryKeychain::new());
    let online_transport = LocalSimulatedTransport { peer_online: true };
    let offline_transport = LocalSimulatedTransport { peer_online: false };

    let mut host = WorldClient::launch(host_keychain, "Luna").unwrap();
    let mut joiner = WorldClient::launch(joiner_keychain, "Orion").unwrap();

    let panel = host
        .host_world(
            "Luna's Planet",
            SessionMode::Direct,
            Some(1_000),
            &online_transport,
        )
        .unwrap();

    // Expired host
    let expired_err = joiner
        .join_from_deep_link(&panel.deep_link, 1_001, &online_transport)
        .unwrap_err();
    assert_eq!(expired_err, InviteError::ExpiredHost);
    assert_eq!(
        expired_err.suggested_action(),
        InviteRecoveryAction::PasteInviteCode
    );

    // Invalid link
    let invalid_err = joiner
        .join_from_deep_link(
            "linkpoint://join?t=not-valid-base64!!!",
            500,
            &online_transport,
        )
        .unwrap_err();
    assert_eq!(invalid_err, InviteError::InvalidLink);
    assert_eq!(
        invalid_err.suggested_action(),
        InviteRecoveryAction::PasteInviteCode
    );

    // Offline peer
    let offline_err = joiner
        .join_from_deep_link(&panel.deep_link, 500, &offline_transport)
        .unwrap_err();
    assert_eq!(offline_err, InviteError::OfflinePeer);
    assert_eq!(offline_err.suggested_action(), InviteRecoveryAction::Retry);

    // Guardrail: none of the plain-language messages expose technical jargon
    for err in [expired_err, invalid_err, offline_err] {
        let msg = err.plain_language_message();
        assert!(!msg.contains("EndpointTicket"));
        assert!(!msg.contains("ALPN"));
        assert!(!msg.contains("TopicId"));
    }
}

#[test]
fn acceptance_4_post_session_prompt_and_passkey_backup_wipe_restore() {
    let device_a_keychain = Arc::new(MemoryKeychain::new());
    let transport = LocalSimulatedTransport { peer_online: true };

    let mut client_a = WorldClient::launch(device_a_keychain.clone(), "Explorer").unwrap();
    let original_did = client_a.identity().did().to_string();
    let original_pubkey = client_a.identity().public_key_bytes();

    // Before entering a world: no backup prompt.
    assert!(!client_a.should_show_backup_prompt());

    // Enter first world, then leave -> triggers non-blocking "Protect Your Identity" prompt.
    client_a
        .host_world("Home Planet", SessionMode::Direct, None, &transport)
        .unwrap();
    assert!(!client_a.should_show_backup_prompt());

    client_a.leave_world();
    assert!(client_a.should_show_backup_prompt());
    assert_eq!(
        client_a.onboarding_phase(),
        OnboardingPhase::PromptIdentityBackup
    );

    // Player enables passkey PRF backup.
    let passkey_prf_secret = [0x77u8; 32];
    let envelope = encrypt_with_passkey_prf(
        client_a.identity(),
        &passkey_prf_secret,
        "webauthn-cred-01",
        1_800_000_000,
    )
    .unwrap();
    client_a.mark_identity_protected();
    assert!(!client_a.should_show_backup_prompt());

    // Delete all local app data (wipe keychain) and perform a clean install on Device B.
    device_a_keychain
        .delete_federated_seed(FEDERATED_KEYCHAIN_NAMESPACE)
        .unwrap();
    let clean_install_keychain = Arc::new(MemoryKeychain::new());
    let mut clean_client = WorldClient::launch(clean_install_keychain.clone(), "Explorer").unwrap();
    assert_ne!(clean_client.identity().did(), original_did);

    // Restore Identity from start screen with OS passkey.
    let expected_did = original_did.clone();
    let restored = clean_client
        .restore_with_passkey(&envelope, &passkey_prf_secret, |did| {
            Some(PlayerAssetState {
                owner_did: did.to_string(),
                display_name: "Explorer".into(),
                avatar_asset_hash: "blake3:avatar_starlight".into(),
                inventory_items: vec!["Star Compass".into(), "Campfire".into()],
                purchase_receipts: vec!["receipt_signed_99".into()],
            })
        })
        .unwrap();

    assert!(restored.proof_verified);
    assert_eq!(restored.identity.did(), expected_did);
    assert_eq!(clean_client.identity().did(), original_did);
    assert_eq!(clean_client.identity().public_key_bytes(), original_pubkey);
    assert_eq!(
        restored.restored_state.unwrap().purchase_receipts,
        vec!["receipt_signed_99"]
    );
}

#[test]
fn acceptance_5_offline_local_recovery_kit_phrase_and_encrypted_file_restore() {
    let device_a_keychain = Arc::new(MemoryKeychain::new());
    let client_a = WorldClient::launch(device_a_keychain, "Traveler").unwrap();
    let original_did = client_a.identity().did().to_string();
    let original_pubkey = client_a.identity().public_key_bytes();

    // Export both offline recovery kit options: 12-word phrase & passphrase-encrypted file.
    let phrase = export_recovery_phrase(client_a.identity()).unwrap();
    let kit_file = export_recovery_kit_file_with_iterations(
        client_a.identity(),
        "blue-nebula-2026!",
        1_000,
        1_800_000_000,
    )
    .unwrap();

    // Restore on Device B via 12-word recovery phrase.
    let device_b_keychain = Arc::new(MemoryKeychain::new());
    let mut client_b = WorldClient::launch(device_b_keychain, "Traveler").unwrap();
    let restored_b = client_b
        .restore_with_phrase(&phrase, |did| {
            Some(PlayerAssetState {
                owner_did: did.to_string(),
                display_name: "Traveler".into(),
                avatar_asset_hash: "blake3:avatar_voyager".into(),
                inventory_items: vec!["Telescope".into()],
                purchase_receipts: vec!["receipt_signed_42".into()],
            })
        })
        .unwrap();
    assert!(restored_b.proof_verified);
    assert_eq!(client_b.identity().did(), original_did);
    assert_eq!(client_b.identity().public_key_bytes(), original_pubkey);

    // Restore on Device C via passphrase-encrypted .lpkey.json recovery kit file.
    let device_c_keychain = Arc::new(MemoryKeychain::new());
    let mut client_c = WorldClient::launch(device_c_keychain, "Traveler").unwrap();
    let restored_c = client_c
        .restore_with_recovery_kit(&kit_file, "blue-nebula-2026!", |_| None)
        .unwrap();
    assert!(restored_c.proof_verified);
    assert_eq!(client_c.identity().did(), original_did);
    assert_eq!(client_c.identity().public_key_bytes(), original_pubkey);
}

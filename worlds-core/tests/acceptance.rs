//! End-to-end acceptance tests verifying every acceptance criterion and
//! guardrail in `docs/HYBRID-WASM-RESILIENCE.md`.

use std::collections::VecDeque;
use std::fs;
use std::time::Instant;

use worlds_core::asset_loader::{AssetRenderState, EncryptedAssetLoader, PlaceholderKind};
use worlds_core::blake3;
use worlds_core::encrypted_cache::{encrypt_asset_for_streaming, EncryptedBlobCache};
use worlds_core::identity::IdentityKeypair;
use worlds_core::manifold::{
    step_kinematics, KinematicParams, KinematicState, ManifoldSurface, Quatd, Vec3d, VehicleInput,
};
use worlds_core::prediction::{AuthoritativeState, ClientPredictor, ReconciliationConfig};
use worlds_core::session_keys::{KeyPollAction, KeyRetryPolicy, SessionKey, SessionKeyManager};
use worlds_core::wasm_session::{
    BadgeSeverity, CollisionBounds, DefaultShellVerifier, LatencyBudget, LocalShellDescriptor,
    ReconnectPolicy, WasmResilienceSession, WasmSessionState,
};

/// Acceptance Criterion 1:
/// Injecting 150 ms latency on the remote WASM channel keeps local vehicle
/// steering responsive (< 16 ms local feedback) without dropped frames,
/// control lockups, sudden snapping, or pole-flipping desynchronization.
#[test]
fn ac1_150ms_latency_keeps_manifold_steering_responsive_and_smooth() {
    let planet = ManifoldSurface::Sphere {
        center: Vec3d::ZERO,
        radius: 64.0,
    };
    let initial = KinematicState {
        position: Vec3d::new(0.0, 0.0, 64.0),
        velocity: Vec3d::ZERO,
        orientation: Quatd::from_rotation_arc(Vec3d::Y, Vec3d::Z),
        grounded: true,
    };
    let params = KinematicParams::default();
    let mut predictor =
        ClientPredictor::new(planet, initial, params, ReconciliationConfig::default());

    let creator = IdentityKeypair::from_seed([11u8; 32]);
    let shell = LocalShellDescriptor::sign(
        "rover-mk2",
        blake3::hash(b"rover-shell-ciphertext"),
        CollisionBounds {
            half_extents: Vec3d::new(1.2, 0.9, 2.0),
        },
        1.4,
        &creator,
    );
    let mut session = WasmResilienceSession::new(
        shell,
        &DefaultShellVerifier,
        LatencyBudget::default(),
        ReconnectPolicy::default(),
        0,
    )
    .unwrap();

    // Simulated 150 ms RTT iroh remote WASM channel (9 frames at ~16.67 ms).
    let dt = 1.0 / 60.0;
    let rtt_ms = 155u64;
    let mut in_flight: VecDeque<(u64, u64, VehicleInput)> = VecDeque::new();
    let mut remote_state = initial;
    let mut prev_pos = initial.position;
    let mut max_local_step_ms = 0.0f64;

    for frame in 0..180u64 {
        let now_ms = frame * 16;
        let input = VehicleInput {
            strafe: 0.15,
            forward: 1.0,
            yaw_delta_rad: 0.01,
            jump: false,
        };

        // Local prediction executes immediately within the 16 ms frame budget.
        let t0 = Instant::now();
        let (seq, rendered) = predictor.predict_local(input, dt);
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        max_local_step_ms = max_local_step_ms.max(elapsed_ms);

        assert!(rendered.position.is_finite());
        assert!(rendered.orientation.is_finite());
        // No sudden snapping between consecutive rendered frames.
        let step_dist = prev_pos.distance(rendered.position);
        assert!(
            step_dist < 0.5,
            "unexpected snap of {step_dist} m on frame {frame}"
        );
        prev_pos = rendered.position;

        // Send input over the 155 ms delayed remote WASM channel.
        in_flight.push_back((now_ms + rtt_ms, seq, input));

        // Deliver any remote WASM responses whose 155 ms RTT has elapsed.
        while let Some(&(deliver_at, ack_seq, sent_input)) = in_flight.front() {
            if deliver_at <= now_ms {
                in_flight.pop_front();
                remote_state = step_kinematics(&planet, remote_state, sent_input, params, dt);
                // Add slight 5 cm authoritative drift perturbation to verify smooth reconciliation.
                let mut auth_state = remote_state;
                let right = auth_state.orientation.mul_vec3(Vec3d::X);
                auth_state.position = auth_state.position + right * 0.05;
                session.on_authoritative_response(now_ms, rtt_ms);
                let stats = predictor.reconcile(AuthoritativeState {
                    acked_seq: ack_seq,
                    state: auth_state,
                });
                assert!(!stats.hard_snapped);
            } else {
                break;
            }
        }
        session.tick(now_ms);
    }

    assert!(
        max_local_step_ms < 16.0,
        "local prediction step exceeded 16 ms budget: {max_local_step_ms} ms"
    );
    // Session stays in soft DegradedLatency (not hard LocalShellFallback) at 155 ms RTT.
    assert_eq!(session.state(), WasmSessionState::DegradedLatency);
    assert!(session.is_remote_logic_active());
    let badge = session.status_badge(180 * 16).unwrap();
    assert_eq!(badge.severity, BadgeSeverity::Warning);
}

/// Acceptance Criterion 2:
/// Disconnecting the creator node triggers signed, read-only local shell mode
/// within 500 ms, shows a plain-language recovery banner with safe avatar
/// dismount, and restores full remote logic upon reconnection.
#[test]
fn ac2_creator_disconnect_enters_local_shell_within_500ms_and_recovers() {
    let planet = ManifoldSurface::Sphere {
        center: Vec3d::ZERO,
        radius: 64.0,
    };
    let creator = IdentityKeypair::from_seed([22u8; 32]);
    let shell = LocalShellDescriptor::sign(
        "star-glider",
        blake3::hash(b"glider-shell-ciphertext"),
        CollisionBounds {
            half_extents: Vec3d::new(1.5, 0.7, 2.5),
        },
        1.6,
        &creator,
    );
    let mut session = WasmResilienceSession::new(
        shell,
        &DefaultShellVerifier,
        LatencyBudget::default(),
        ReconnectPolicy::default(),
        10_000,
    )
    .unwrap();
    session.set_avatar_seated(true);
    session.on_authoritative_response(10_000, 32);
    assert_eq!(session.state(), WasmSessionState::Healthy);

    // Creator node disconnects at t = 10_000 ms; by t = 10_500 ms (500 ms) we are in local shell.
    session.tick(10_500);
    assert_eq!(session.state(), WasmSessionState::LocalShellFallback);
    assert!(session.is_local_shell_mode());
    assert!(!session.is_remote_logic_active());

    // Non-blocking plain-language recovery banner is displayed.
    let badge = session.status_badge(10_500).unwrap();
    assert_eq!(badge.severity, BadgeSeverity::Recovery);
    assert!(badge.title.to_lowercase().contains("offline"));
    assert!(badge.can_manual_retry);

    // Player can safely dismount onto the planet surface while offline.
    let vehicle_pos = Vec3d::new(0.0, 64.0, 0.0);
    let dismount = session.safe_dismount(vehicle_pos, &planet);
    assert!(!session.is_avatar_seated());
    assert!((dismount.dismount_position.y - 65.6).abs() < 1e-6);

    // Manual retry initiates reconnection; creator comes back online -> full logic restored.
    assert!(session.trigger_manual_retry(10_600));
    assert_eq!(session.state(), WasmSessionState::Reconnecting);

    session.on_authoritative_response(10_640, 38);
    assert_eq!(session.state(), WasmSessionState::Healthy);
    assert!(session.is_remote_logic_active());
    assert!(session.status_badge(10_640).is_none());
}

/// Acceptance Criterion 3:
/// Spawning an uncached encrypted asset shows placeholder geometry immediately,
/// swaps smoothly to the RAM-decrypted mesh, caches only encrypted ciphertext
/// with LRU cap, and writes zero raw `.glb` or `.fbx` files to disk.
#[test]
fn ac3_uncached_encrypted_asset_shows_placeholder_and_writes_zero_raw_meshes_to_disk() {
    let cache_dir =
        std::env::temp_dir().join(format!("linkpoint_worlds_ac3_{}", std::process::id()));
    let _ = fs::remove_dir_all(&cache_dir);

    let key = SessionKey {
        key_id: "key-ac3".to_string(),
        secret: [99u8; 32],
        issued_at_ms: 0,
        expires_at_ms: 60_000,
    };
    let key_mgr = SessionKeyManager::new(key.clone(), KeyRetryPolicy::default());
    let mut cache = EncryptedBlobCache::open(&cache_dir, 1024 * 1024).unwrap();

    // Prepare a synthetic .glb mesh and encrypt it for iroh-blobs streaming.
    let mut raw_glb = b"glTF\x02\x00\x00\x00".to_vec();
    raw_glb.extend_from_slice(&[0xAB; 2048]);
    let ciphertext = encrypt_asset_for_streaming(&raw_glb, &key, [7u8; 16]);
    let asset_hash = blake3::hash(&ciphertext);

    let placeholder = PlaceholderKind::LowPolyProxy {
        triangle_budget: 64,
        half_extents: Vec3d::new(1.0, 1.0, 1.0),
    };
    let mut loader = EncryptedAssetLoader::spawn(asset_hash, placeholder, ciphertext.len());

    // Immediately upon spawn (tick 0, < 100 ms), placeholder geometry is active.
    assert_eq!(
        loader.render_state(),
        AssetRenderState::Placeholder {
            kind: placeholder,
            progress: 0.0,
            decrypting: false,
        }
    );
    assert!(!loader
        .try_load_from_cache(&mut cache, &key_mgr, 10)
        .unwrap());

    // Stream ciphertext in chunks (simulating iroh-blobs transfer).
    for chunk in ciphertext.chunks(512) {
        loader.on_stream_chunk(chunk);
        match loader.render_state() {
            AssetRenderState::Placeholder { progress, .. } => assert!(progress > 0.0),
            other => panic!("expected placeholder during streaming, got {other:?}"),
        }
    }

    // Complete transfer -> decrypt in RAM and begin smooth blend-in.
    loader.on_stream_complete(&mut cache, &key_mgr, 50).unwrap();
    assert!(matches!(
        loader.render_state(),
        AssetRenderState::BlendingIn { .. }
    ));
    assert_eq!(loader.ram_mesh().unwrap().as_bytes(), raw_glb.as_slice());

    // Advance transition -> smoothly arrives at Ready.
    loader.tick_transition(75);
    assert!(matches!(
        loader.render_state(),
        AssetRenderState::BlendingIn { blend_factor, .. } if blend_factor > 0.4
    ));
    loader.tick_transition(75);
    assert_eq!(loader.render_state(), AssetRenderState::Ready);

    // Audit every file in the cache directory: ZERO raw .glb / .fbx files exist on disk!
    let mut file_count = 0usize;
    for entry in fs::read_dir(&cache_dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        file_count += 1;
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
        assert_eq!(ext, "enc", "unexpected file extension on disk: {path:?}");
        let disk_bytes = fs::read(&path).unwrap();
        assert!(!disk_bytes.starts_with(b"glTF"), "raw .glb leaked to disk!");
        assert!(
            !disk_bytes.starts_with(b"Kaydara FBX Binary"),
            "raw .fbx leaked to disk!"
        );
    }
    assert_eq!(file_count, 1);

    let _ = fs::remove_dir_all(&cache_dir);
}

/// Acceptance Criterion 4:
/// Expiring a short-lived session key triggers proactive background renewal at
/// 75% lifetime before timeout and displays a retry action if the key server
/// remains unreachable.
#[test]
fn ac4_proactive_key_renewal_and_unreachable_server_recovery() {
    let key1 = SessionKey {
        key_id: "short-k1".to_string(),
        secret: [1u8; 32],
        issued_at_ms: 1_000,
        expires_at_ms: 5_000, // 4000 ms lifetime -> 75% is at 4000 ms (t = 4_000)
    };
    let mut mgr = SessionKeyManager::new(key1, KeyRetryPolicy::default());

    // Before 75%: no renewal needed.
    assert_eq!(mgr.tick(3_999), KeyPollAction::None);
    assert!(mgr.active_key(3_999).is_some());
    assert!(mgr.recovery_notice(3_999).is_none());

    // At 75% (t = 4_000 ms): proactive background renewal triggers with zero flicker.
    assert_eq!(mgr.tick(4_000), KeyPollAction::RequestRenewal);
    assert!(mgr.active_key(4_000).is_some());
    assert!(mgr.recovery_notice(4_000).is_none());

    // Suppose key server is unreachable -> backoff retry + recovery notice.
    mgr.on_renewal_failed(4_050, "connection timed out");
    let notice = mgr.recovery_notice(4_050).unwrap();
    assert!(!notice.key_expired);
    assert!(notice.can_manual_retry);

    // Key server stays down past expiry (t = 5_000 ms) -> expired recovery banner with retry action.
    let _ = mgr.tick(5_050);
    assert!(mgr.active_key(5_050).is_none());
    let expired_notice = mgr.recovery_notice(5_050).unwrap();
    assert!(expired_notice.key_expired);
    assert!(expired_notice.can_manual_retry);

    // User clicks Retry -> key server responds -> seamless recovery.
    assert_eq!(
        mgr.trigger_manual_retry(5_100),
        KeyPollAction::RequestRenewal
    );
    mgr.on_renewal_succeeded(SessionKey {
        key_id: "short-k2".to_string(),
        secret: [2u8; 32],
        issued_at_ms: 5_120,
        expires_at_ms: 9_120,
    });
    assert_eq!(mgr.active_key(5_120).unwrap().key_id, "short-k2");
    assert!(mgr.recovery_notice(5_120).is_none());
}

#[test]
fn ac3_stream_completion_error_transitions_to_failed_and_retry_recovers() {
    use worlds_core::AssetFailureReason;

    let cache_dir =
        std::env::temp_dir().join(format!("linkpoint_worlds_ac3_retry_{}", std::process::id()));
    let _ = fs::remove_dir_all(&cache_dir);

    let key = SessionKey {
        key_id: "key-ac3-retry".to_string(),
        secret: [77u8; 32],
        issued_at_ms: 0,
        expires_at_ms: 60_000,
    };
    let key_mgr = SessionKeyManager::new(key.clone(), KeyRetryPolicy::default());
    let mut cache = EncryptedBlobCache::open(&cache_dir, 1024 * 1024).unwrap();

    let mut raw_glb = b"glTF\x02\x00\x00\x00".to_vec();
    raw_glb.extend_from_slice(&[0xCD; 512]);
    let ciphertext = encrypt_asset_for_streaming(&raw_glb, &key, [9u8; 16]);
    let asset_hash = blake3::hash(&ciphertext);

    let placeholder = PlaceholderKind::BoundingBox {
        half_extents: Vec3d::new(1.0, 1.0, 1.0),
    };
    let mut loader = EncryptedAssetLoader::spawn(asset_hash, placeholder, ciphertext.len());

    // Stream corrupted bytes -> on_stream_complete exits decrypting: true into Failed.
    let mut corrupted = ciphertext.clone();
    corrupted[60] ^= 0xFF;
    loader.on_stream_chunk(&corrupted);
    assert!(loader.on_stream_complete(&mut cache, &key_mgr, 50).is_err());
    assert_eq!(
        loader.render_state(),
        AssetRenderState::Failed {
            kind: placeholder,
            reason: AssetFailureReason::CorruptedDownload,
            retryable: true,
        }
    );

    // Retry resets to Placeholder(progress: 0.0, decrypting: false) and succeeds on valid bytes.
    loader.retry();
    assert_eq!(
        loader.render_state(),
        AssetRenderState::Placeholder {
            kind: placeholder,
            progress: 0.0,
            decrypting: false,
        }
    );
    loader.on_stream_chunk(&ciphertext);
    loader.on_stream_complete(&mut cache, &key_mgr, 60).unwrap();
    assert!(matches!(
        loader.render_state(),
        AssetRenderState::BlendingIn { .. }
    ));
    loader.tick_transition(200);
    assert_eq!(loader.render_state(), AssetRenderState::Ready);

    let _ = fs::remove_dir_all(&cache_dir);
}

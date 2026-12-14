use std::time::Instant;

use worlds_core::abi::{
    HudStateDescriptor, ItemDegradationMode, LocalTickInput, VehicleKinematicParams, FLAG_BOOSTING,
    FLAG_OFFLINE_LOCAL, FLAG_ROLLBACK_CORRECTION, FLAG_ROLLBACK_SMOOTHING,
};
use worlds_core::datagram::WorldHostReconciler;
use worlds_core::manifest::{
    build_signed_manifest, LocalBehaviorDescriptor, LocalBehaviorKind, ManifestError,
    PhysicsModule, RemoteWasmEndpoint, Sha256KeyedVerifier,
};
use worlds_core::manifold::{SphereManifold, Vec3d};
use worlds_core::remote_wasm::{CreatorNodePolicy, SimulatedCreatorNode};
use worlds_core::InteractiveItemRuntime;

fn make_key(seed: u8) -> [u8; 32] {
    let mut k = [0u8; 32];
    for (i, b) in k.iter_mut().enumerate() {
        *b = seed.wrapping_add(i as u8).wrapping_mul(31);
    }
    k
}

fn default_vehicle_manifest(
    item_id: u64,
    creator: [u8; 32],
    buyer: [u8; 32],
) -> worlds_core::manifest::ItemManifest {
    let local = LocalBehaviorDescriptor {
        kind: LocalBehaviorKind::Vehicle,
        tick_rate_hz: 60,
        physics_module: PhysicsModule::Jolt,
        vehicle: VehicleKinematicParams::default(),
        hud: HudStateDescriptor::default(),
    };
    let remote = RemoteWasmEndpoint::default_for("iroh:creator-node-1", [0xAB; 32]);
    build_signed_manifest(item_id, creator, buyer, local, remote)
}

/// AC1 + Guardrails: Two-layer manifest validation, Signed Provenance,
/// Federated Licensing, <= 2 Hz RPC cap, and 0 LoroDoc CRDT writes.
#[test]
fn ac1_manifest_provenance_licensing_and_guardrails() {
    let creator = make_key(7);
    let buyer = make_key(42);
    let other_buyer = make_key(99);
    let verifier = Sha256KeyedVerifier;

    let valid = default_vehicle_manifest(1001, creator, buyer);
    assert!(valid.validate(&verifier, &buyer, 1_700_000_000_000).is_ok());

    // Tampering with local physics parameters invalidates Signed Provenance.
    let mut tampered = valid.clone();
    tampered.local_behavior.vehicle.max_speed_mps = 999.0;
    assert_eq!(
        tampered.validate(&verifier, &buyer, 1_700_000_000_000),
        Err(ManifestError::InvalidProvenanceSignature)
    );

    // Wrong buyer key fails Federated Licensing check.
    assert_eq!(
        valid.validate(&verifier, &other_buyer, 1_700_000_000_000),
        Err(ManifestError::LicenseBuyerMismatch)
    );

    // Revoked license fails admission.
    let mut revoked = valid.clone();
    revoked.license_receipt.revoked = true;
    assert_eq!(
        revoked.validate(&verifier, &buyer, 1_700_000_000_000),
        Err(ManifestError::LicenseRevoked)
    );

    // Heartbeat > 2.0 Hz is rejected at admission time.
    let mut high_hb = valid.clone();
    high_hb.remote_wasm.heartbeat_hz = 10.0;
    assert_eq!(
        high_hb.validate(&verifier, &buyer, 1_700_000_000_000),
        Err(ManifestError::HeartbeatRateExceedsCap)
    );

    // Max RPC rate > 2.0 Hz is rejected at admission time.
    let mut high_rpc = valid.clone();
    high_rpc.remote_wasm.max_rpc_hz = 30.0;
    assert_eq!(
        high_rpc.validate(&verifier, &buyer, 1_700_000_000_000),
        Err(ManifestError::MaxRpcRateExceedsCap)
    );
}

/// AC2: Benchmark simulations show local input-to-motion latency strictly under
/// 16.67 ms at 60 Hz across 40 ms (regional), 120 ms (cross-continent), and
/// 220 ms (intercontinental) simulated RTTs.
#[test]
fn ac2_benchmark_local_prediction_latency_under_frame_budget() {
    let creator = make_key(1);
    let buyer = make_key(2);
    let verifier = Sha256KeyedVerifier;
    let planet = SphereManifold::new(64.0);
    let frame_budget_ms = 1000.0 / 60.0; // 16.6667 ms

    for rtt_ms in [40u64, 120u64, 220u64] {
        let manifest = default_vehicle_manifest(2000 + rtt_ms, creator, buyer);
        let mut rt = InteractiveItemRuntime::load(
            manifest,
            &verifier,
            &buyer,
            1_700_000_000_000,
            planet,
            500,
        )
        .expect("valid manifest");
        let mut host = WorldHostReconciler::new();
        let mut creator_node = SimulatedCreatorNode::new(rtt_ms, CreatorNodePolicy::ApproveAll);

        let initial_pos = Vec3d::from_array(rt.predictor.snapshot(false).pos);
        let mut max_tick_latency_ms = 0.0f64;
        let mut sum_tick_latency_ms = 0.0f64;
        let total_ticks = 600u64; // 10 seconds at 60 Hz

        for tick in 1..=total_ticks {
            let now_ms = (tick * 1000) / 60;
            let input = LocalTickInput {
                tick,
                dt_secs: 1.0 / 60.0,
                throttle: 1.0,
                steering: if tick % 120 < 60 { 0.35 } else { -0.35 },
                aim_yaw_delta: 0.02,
                aim_pitch_delta: 0.0,
                brake: 0,
                boost_requested: u8::from(tick % 180 == 10),
                hud_slot_trigger: if tick % 240 == 20 { 1 } else { 0 },
                _pad0: 0,
                predicted_spend: if tick % 240 == 20 { 10 } else { 0 },
            };

            let t0 = Instant::now();
            let (snap, _dgram) = rt.tick(input, now_ms, &mut host, &mut creator_node);
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

            max_tick_latency_ms = max_tick_latency_ms.max(elapsed_ms);
            sum_tick_latency_ms += elapsed_ms;

            // Verify immediate first-frame motion response (no RTT wait!).
            if tick == 1 {
                let pos_after_t1 = Vec3d::from_array(snap.pos);
                assert!(
                    pos_after_t1.sub(initial_pos).length() > 0.0,
                    "vehicle must respond on tick 1 without waiting for {rtt_ms} ms RTT"
                );
            }

            // Invariant: 0 LoroDoc CRDT writes on hot loop.
            assert_eq!(snap.crdt_writes, 0);
            assert_eq!(host.crdt_writes, 0);
        }

        let avg_tick_latency_ms = sum_tick_latency_ms / (total_ticks as f64);
        println!(
            "[AC2 BENCHMARK] RTT={rtt_ms:>3} ms | avg_tick={avg_tick_latency_ms:.5} ms | max_tick={max_tick_latency_ms:.5} ms | budget={frame_budget_ms:.2} ms | host_datagrams={} | creator_rpcs={}",
            host.accepted_datagrams, creator_node.total_requests_received
        );

        assert!(
            max_tick_latency_ms < frame_budget_ms,
            "local input-to-motion latency ({max_tick_latency_ms:.4} ms) exceeded 16.67 ms 60 Hz budget at {rtt_ms} ms RTT"
        );
        assert_eq!(host.accepted_datagrams, total_ticks);
    }
}

/// AC3: Load test with 1,000 simulated concurrent buyers running sustained 60 Hz
/// gameplay verifies creator-node ingress stays strictly below 2,000 RPS
/// (>90% reduction from 30,000–60,000 RPS).
#[test]
fn ac3_load_test_1000_concurrent_buyers_creator_ingress_under_2000_rps() {
    let creator = make_key(10);
    let verifier = Sha256KeyedVerifier;
    let planet = SphereManifold::new(64.0);
    let buyer_count = 1_000usize;
    let duration_secs = 5u64;
    let hz = 60u64;
    let total_ticks = duration_secs * hz; // 300 ticks per buyer = 300,000 local ticks

    let mut runtimes: Vec<InteractiveItemRuntime> = (0..buyer_count)
        .map(|i| {
            let mut buyer = make_key((i % 250) as u8);
            buyer[0] = (i & 0xFF) as u8;
            buyer[1] = ((i >> 8) & 0xFF) as u8;
            let manifest = default_vehicle_manifest(10_000 + i as u64, creator, buyer);
            InteractiveItemRuntime::load(
                manifest,
                &verifier,
                &buyer,
                1_700_000_000_000,
                planet,
                500,
            )
            .expect("valid manifest")
        })
        .collect();

    let mut host = WorldHostReconciler::new();
    let mut creator_node = SimulatedCreatorNode::new(120, CreatorNodePolicy::ApproveAll);

    for tick in 1..=total_ticks {
        let now_ms = (tick * 1000) / hz;
        for (i, rt) in runtimes.iter_mut().enumerate() {
            // Staggered boost and HUD triggers across 1,000 active buyers.
            let trigger_boost = (tick + i as u64).is_multiple_of(90);
            let trigger_hud = (tick + i as u64).is_multiple_of(150);
            let input = LocalTickInput {
                tick,
                dt_secs: 1.0 / 60.0,
                throttle: 0.9,
                steering: 0.1,
                aim_yaw_delta: 0.01,
                aim_pitch_delta: 0.0,
                brake: 0,
                boost_requested: u8::from(trigger_boost),
                hud_slot_trigger: if trigger_hud { 1 } else { 0 },
                _pad0: 0,
                predicted_spend: if trigger_hud { 5 } else { 0 },
            };
            let _ = rt.tick(input, now_ms, &mut host, &mut creator_node);
        }
    }

    let total_local_ticks = (buyer_count as u64) * total_ticks;
    let naive_rps = (total_local_ticks as f64) / (duration_secs as f64); // 60,000 RPS
    let actual_creator_rps = (creator_node.total_requests_received as f64) / (duration_secs as f64);
    let reduction_pct = (1.0 - (actual_creator_rps / naive_rps)) * 100.0;

    println!(
        "[AC3 LOAD TEST] buyers={buyer_count} | duration={duration_secs}s | local_ticks={total_local_ticks} ({naive_rps:.0} naive RPS) | creator_requests={} ({actual_creator_rps:.1} RPS) | reduction={reduction_pct:.2}%",
        creator_node.total_requests_received
    );

    assert!(
        actual_creator_rps < 2_000.0,
        "creator-node ingress ({actual_creator_rps:.1} RPS) exceeded 2,000 RPS cap"
    );
    assert!(
        reduction_pct > 90.0,
        "expected >90% fan-in reduction, got {reduction_pct:.2}%"
    );
    assert_eq!(host.crdt_writes, 0);
}

/// AC4: Automated integration test confirming that a rejected asynchronous
/// remote WASM authorization cleanly reverts predicted item state, activates
/// visual smoothing, and keeps the world host synchronized without crashing.
#[test]
fn ac4_rejected_remote_wasm_reverts_and_reconciles_cleanly() {
    let creator = make_key(21);
    let buyer = make_key(22);
    let verifier = Sha256KeyedVerifier;
    let planet = SphereManifold::new(64.0);

    // Scenario A: Vehicle boost unlock is rejected by creator WASM after 120 ms RTT.
    let manifest = default_vehicle_manifest(3001, creator, buyer);
    let mut rt =
        InteractiveItemRuntime::load(manifest, &verifier, &buyer, 1_700_000_000_000, planet, 500)
            .expect("valid manifest");
    let mut host = WorldHostReconciler::new();
    let mut creator_node = SimulatedCreatorNode::new(
        120,
        CreatorNodePolicy::RejectBoost {
            authoritative_fuel: 80.0,
        },
    );

    let mut saw_predicted_boost = false;
    let mut saw_rollback_correction = false;
    let mut saw_smoothing_active = false;
    let mut initial_smoothing_mag = 0.0f32;
    let mut final_smoothing_mag = 0.0f32;

    for tick in 1..=90u64 {
        let now_ms = (tick * 1000) / 60;
        let input = LocalTickInput {
            tick,
            dt_secs: 1.0 / 60.0,
            throttle: 1.0,
            steering: 0.0,
            aim_yaw_delta: 0.0,
            aim_pitch_delta: 0.0,
            brake: 0,
            // Request boost starting at tick 1 through tick 15.
            boost_requested: u8::from((1..=15).contains(&tick)),
            hud_slot_trigger: 0,
            _pad0: 0,
            predicted_spend: 0,
        };
        let (snap, _dgram) = rt.tick(input, now_ms, &mut host, &mut creator_node);

        if (snap.flags & FLAG_BOOSTING) != 0 {
            saw_predicted_boost = true;
        }
        if (snap.flags & FLAG_ROLLBACK_CORRECTION) != 0 {
            saw_rollback_correction = true;
            assert_eq!(
                snap.flags & FLAG_BOOSTING,
                0,
                "boost must be reverted after rejection"
            );
            let mag = (snap.visual_error[0].powi(2)
                + snap.visual_error[1].powi(2)
                + snap.visual_error[2].powi(2))
            .sqrt();
            initial_smoothing_mag = mag;
        }
        if (snap.flags & FLAG_ROLLBACK_SMOOTHING) != 0 {
            saw_smoothing_active = true;
        }
        if tick == 90 {
            final_smoothing_mag = (snap.visual_error[0].powi(2)
                + snap.visual_error[1].powi(2)
                + snap.visual_error[2].powi(2))
            .sqrt();
        }
    }

    assert!(
        saw_predicted_boost,
        "boost should be predicted locally immediately"
    );
    assert!(
        saw_rollback_correction,
        "rejected boost must trigger rollback"
    );
    assert!(
        saw_smoothing_active,
        "rollback must engage visual smoothing"
    );
    assert!(
        final_smoothing_mag < initial_smoothing_mag,
        "visual smoothing error must decay over subsequent ticks ({initial_smoothing_mag} -> {final_smoothing_mag})"
    );
    assert!(rt.predictor.rollback_count >= 1);

    // Host must be synchronized with the client's reconciled post-rollback transform.
    let host_item = host.get_item(3001).expect("host tracks item");
    let client_snap = rt.predictor.snapshot(false);
    assert_eq!(host_item.pos, client_snap.pos);
    assert_eq!(host_item.last_tick, client_snap.tick);
    assert!(host_item.rollback_corrections_applied >= 1);
    assert_eq!(host.crdt_writes, 0);

    // Scenario B: Combat HUD currency spend is rejected by creator WASM after 120 ms RTT.
    let hud_manifest = default_vehicle_manifest(3002, creator, buyer);
    let mut hud_rt = InteractiveItemRuntime::load(
        hud_manifest,
        &verifier,
        &buyer,
        1_700_000_000_000,
        planet,
        100,
    )
    .expect("valid manifest");
    let mut hud_creator = SimulatedCreatorNode::new(
        120,
        CreatorNodePolicy::RejectCurrencySpend {
            authoritative_balance: 100,
        },
    );

    let mut saw_predicted_deduction = false;
    for tick in 1..=30u64 {
        let now_ms = (tick * 1000) / 60;
        let input = LocalTickInput {
            tick,
            dt_secs: 1.0 / 60.0,
            hud_slot_trigger: if tick == 1 { 1 } else { 0 },
            predicted_spend: if tick == 1 { 40 } else { 0 },
            ..LocalTickInput::default()
        };
        let (snap, _) = hud_rt.tick(input, now_ms, &mut host, &mut hud_creator);
        if tick == 1 && snap.predicted_currency == 60 {
            saw_predicted_deduction = true;
        }
    }
    assert!(
        saw_predicted_deduction,
        "HUD spend should reflect locally on tick 1"
    );
    assert_eq!(
        hud_rt.predictor.snapshot(false).predicted_currency,
        100,
        "rejected spend must cleanly revert predicted currency balance"
    );
    assert!(hud_rt.predictor.rollback_count >= 1);
}

/// AC5: Automated test verifying that an unreachable creator node degrades item
/// features to safe `OfflineLocal` mode (keeping 60 Hz physics & HUD visuals
/// alive, locking commerce/progression, and never dropping the world host).
#[test]
fn ac5_unreachable_creator_node_degrades_safely_to_offline_local() {
    let creator = make_key(31);
    let buyer = make_key(32);
    let verifier = Sha256KeyedVerifier;
    let planet = SphereManifold::new(64.0);

    let manifest = default_vehicle_manifest(4001, creator, buyer);
    let mut rt =
        InteractiveItemRuntime::load(manifest, &verifier, &buyer, 1_700_000_000_000, planet, 200)
            .expect("valid manifest");
    let mut host = WorldHostReconciler::new();
    let mut creator_node = SimulatedCreatorNode::new(40, CreatorNodePolicy::ApproveAll);

    // Phase 1: Online for 1 second (60 ticks).
    for tick in 1..=60u64 {
        let now_ms = (tick * 1000) / 60;
        let input = LocalTickInput {
            tick,
            dt_secs: 1.0 / 60.0,
            throttle: 0.8,
            ..LocalTickInput::default()
        };
        let (snap, _) = rt.tick(input, now_ms, &mut host, &mut creator_node);
        assert_eq!(snap.flags & FLAG_OFFLINE_LOCAL, 0);
    }

    // Phase 2: Creator node goes completely unreachable for 5 seconds (300 ticks).
    creator_node.reachable = false;
    let pos_at_outage = Vec3d::from_array(rt.predictor.snapshot(false).pos);
    let currency_at_outage = rt.predictor.snapshot(false).predicted_currency;
    let mut entered_offline_local = false;

    for tick in 61..=360u64 {
        let now_ms = (tick * 1000) / 60;
        let input = LocalTickInput {
            tick,
            dt_secs: 1.0 / 60.0,
            throttle: 1.0,
            steering: 0.25,
            // Attempt boost and currency spend while offline -> must be locked!
            boost_requested: 1,
            hud_slot_trigger: if tick == 260 { 1 } else { 0 },
            predicted_spend: if tick == 260 { 50 } else { 0 },
            ..LocalTickInput::default()
        };
        let (snap, _) = rt.tick(input, now_ms, &mut host, &mut creator_node);
        if (snap.flags & FLAG_OFFLINE_LOCAL) != 0 {
            entered_offline_local = true;
            assert_eq!(
                snap.flags & FLAG_BOOSTING,
                0,
                "boost unlock must be locked in OfflineLocal mode"
            );
        }
    }

    assert!(
        entered_offline_local,
        "client must transition to OfflineLocal after creator node timeout"
    );
    assert_eq!(rt.predictor.mode, ItemDegradationMode::OfflineLocal);
    assert!(
        rt.predictor.offline_locked_actions > 0,
        "offline commerce/progression attempts must be locked and counted"
    );

    // Basic vehicle physics kept moving smoothly on the planet while offline!
    let pos_after_offline = Vec3d::from_array(rt.predictor.snapshot(false).pos);
    assert!(
        pos_after_offline.sub(pos_at_outage).length() > 10.0,
        "vehicle must keep driving smoothly in OfflineLocal mode"
    );
    // Currency was NOT mutated while offline!
    assert_eq!(
        rt.predictor.snapshot(false).predicted_currency,
        currency_at_outage
    );
    // Player's world host connection stayed alive and accepted all 360 datagrams!
    assert_eq!(host.connected_clients, 1);
    assert_eq!(host.accepted_datagrams, 360);

    // Phase 3: Creator node recovers -> client returns to Online automatically.
    creator_node.reachable = true;
    for tick in 361..=480u64 {
        let now_ms = (tick * 1000) / 60;
        let input = LocalTickInput {
            tick,
            dt_secs: 1.0 / 60.0,
            throttle: 0.5,
            ..LocalTickInput::default()
        };
        let _ = rt.tick(input, now_ms, &mut host, &mut creator_node);
    }
    assert_eq!(
        rt.predictor.mode,
        ItemDegradationMode::Online,
        "item should automatically recover to Online when creator node returns"
    );
    assert_eq!(host.accepted_datagrams, 480);
    assert_eq!(host.crdt_writes, 0);
}

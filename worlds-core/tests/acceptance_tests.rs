use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iroh::endpoint::presets;
use iroh::Endpoint;
use worlds_core::abi::{
    AsyncWasmResponse, HudStateDescriptor, ItemDegradationMode, LocalTickInput,
    VehicleKinematicParams, WasmAuthDecision, WasmRpcKind, FLAG_BOOSTING, FLAG_OFFLINE_LOCAL,
    FLAG_ROLLBACK_CORRECTION, FLAG_ROLLBACK_SMOOTHING,
};
use worlds_core::datagram::WorldHostReconciler;
use worlds_core::health::{BadgeSeverity, BlockedActionKind, HealthStatus};
use worlds_core::identity::IdentityKeypair;
use worlds_core::manifest::{
    build_signed_manifest, LocalBehaviorDescriptor, LocalBehaviorKind, ManifestError,
    PhysicsModule, RemoteWasmEndpoint, Sha256KeyedVerifier,
};
use worlds_core::manifold::{ManifoldSurface, SphereManifold, Vec3d};
use worlds_core::net::{
    serve_script_rpc_once, ticket_for, IrohCreatorRpcTransport, SCRIPT_RPC_ALPN,
};
use worlds_core::protocol::{
    CreatorRpcTransport, ProtocolError, ScriptRpcMessage, WireFrame, MSG_SCRIPT_RPC,
};
use worlds_core::remote_wasm::RpcBatch;
use worlds_core::safety::PeerSafetyStore;
use worlds_core::wasm_session::{
    CollisionBounds, DefaultShellVerifier, LocalShellDescriptor, WasmSessionState,
};
use worlds_core::world_doc::WorldDoc;
use worlds_core::{InteractiveItemRuntime, WorldSession};

#[derive(Debug, Clone, Copy)]
enum CreatorNodePolicy {
    ApproveAll,
    RejectBoost { authoritative_fuel: f32 },
    RejectCurrencySpend { authoritative_balance: u32 },
}

/// Test-only deterministic simulated creator WASM node implementing
/// [`CreatorRpcTransport`]. Production code in `worlds-core` never depends on this.
#[derive(Debug)]
struct SimulatedCreatorNode {
    rtt_ms: u64,
    reachable: bool,
    policy: CreatorNodePolicy,
    queue: VecDeque<(u64, AsyncWasmResponse)>,
    total_requests_received: u64,
    total_envelopes_processed: u64,
}

impl SimulatedCreatorNode {
    fn new(rtt_ms: u64, policy: CreatorNodePolicy) -> Self {
        Self {
            rtt_ms,
            reachable: true,
            policy,
            queue: VecDeque::new(),
            total_requests_received: 0,
            total_envelopes_processed: 0,
        }
    }
}

impl CreatorRpcTransport for SimulatedCreatorNode {
    fn submit_batch(&mut self, _endpoint_id: &str, batch: RpcBatch) -> Result<(), ProtocolError> {
        if !self.reachable {
            return Ok(());
        }
        self.total_requests_received += 1;
        let deliver_at_ms = batch.sent_at_ms + self.rtt_ms;

        for env in batch.envelopes {
            self.total_envelopes_processed += 1;
            let kind = WasmRpcKind::from_u32(env.kind);
            let (decision, override_flags, authoritative_f32, reason_code) =
                match (self.policy, kind) {
                    (
                        CreatorNodePolicy::RejectBoost { authoritative_fuel },
                        Some(WasmRpcKind::UnlockBoost),
                    ) => (
                        WasmAuthDecision::Rejected as u32,
                        0,
                        authoritative_fuel,
                        403,
                    ),
                    (
                        CreatorNodePolicy::RejectCurrencySpend {
                            authoritative_balance,
                        },
                        Some(WasmRpcKind::SpendCurrency),
                    ) => (
                        WasmAuthDecision::Rejected as u32,
                        authoritative_balance,
                        env.payload_f32,
                        402,
                    ),
                    _ => (WasmAuthDecision::Approved as u32, 0, 0.0, 0),
                };

            self.queue.push_back((
                deliver_at_ms,
                AsyncWasmResponse {
                    request_id: env.request_id,
                    item_id: env.item_id,
                    origin_tick: env.origin_tick,
                    decision,
                    override_flags,
                    authoritative_f32,
                    reason_code,
                },
            ));
        }
        Ok(())
    }

    fn drain_responses(&mut self, now_ms: u64) -> Vec<AsyncWasmResponse> {
        let mut ready = Vec::new();
        let mut remaining = VecDeque::new();
        while let Some((deliver_at, resp)) = self.queue.pop_front() {
            if deliver_at <= now_ms {
                ready.push(resp);
            } else {
                remaining.push_back((deliver_at, resp));
            }
        }
        self.queue = remaining;
        ready
    }

    async fn exchange_script_rpc(
        &self,
        _endpoint_id: &str,
        frame_bytes: Vec<u8>,
    ) -> Result<Vec<u8>, ProtocolError> {
        if !self.reachable {
            return Err(ProtocolError::Transport("simulated creator offline".into()));
        }
        let WireFrame::ScriptRpc(ScriptRpcMessage::AsyncBatchRequest {
            batch_id,
            item_id,
            envelopes,
            ..
        }) = WireFrame::decode(&frame_bytes)?
        else {
            return Err(ProtocolError::Transport(
                "expected AsyncBatchRequest frame".into(),
            ));
        };
        let responses = envelopes
            .into_iter()
            .map(|env| AsyncWasmResponse {
                request_id: env.request_id,
                item_id: env.item_id,
                origin_tick: env.origin_tick,
                decision: WasmAuthDecision::Approved as u32,
                override_flags: 0,
                authoritative_f32: 0.0,
                reason_code: 0,
            })
            .collect();
        WireFrame::ScriptRpc(ScriptRpcMessage::AsyncBatchResponse {
            batch_id,
            item_id,
            responses,
        })
        .encode()
    }
}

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
                    (pos_after_t1 - initial_pos).length() > 0.0,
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
        (pos_after_offline - pos_at_outage).length() > 10.0,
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

/// AC6: Timing out on a commerce or progression action transitions the item to
/// offline mode, emits a structured `BlockedActionNotice` confirming no charge,
/// exposes a plain-language `ItemStatusBadge` with retry support, and recovers
/// cleanly upon manual retry when the creator returns.
#[test]
fn ac6_timeout_on_commerce_or_progression_emits_blocked_action_notice_and_plain_badge() {
    let creator = make_key(41);
    let buyer = make_key(42);
    let verifier = Sha256KeyedVerifier;
    let planet = SphereManifold::new(64.0);

    let mut manifest = default_vehicle_manifest(5001, creator, buyer);
    manifest.remote_wasm.rpc_timeout_ms = 500;
    // Re-sign manifest after modifying rpc_timeout_ms.
    let manifest = build_signed_manifest(
        5001,
        creator,
        buyer,
        manifest.local_behavior,
        manifest.remote_wasm,
    );
    let mut rt =
        InteractiveItemRuntime::load(manifest, &verifier, &buyer, 1_700_000_000_000, planet, 250)
            .expect("valid manifest");
    let mut host = WorldHostReconciler::new();
    let mut creator_node = SimulatedCreatorNode::new(40, CreatorNodePolicy::ApproveAll);

    // Creator node drops right as player triggers a currency spend on tick 1.
    creator_node.reachable = false;
    let mut notices = Vec::new();
    for tick in 1..=50u64 {
        let now_ms = (tick * 1000) / 60;
        let input = LocalTickInput {
            tick,
            dt_secs: 1.0 / 60.0,
            throttle: 0.7,
            hud_slot_trigger: if tick == 1 || tick == 40 { 1 } else { 0 },
            predicted_spend: if tick == 1 || tick == 40 { 25 } else { 0 },
            boost_requested: u8::from(tick == 45),
            ..LocalTickInput::default()
        };
        let _ = rt.tick(input, now_ms, &mut host, &mut creator_node);
        notices.extend(rt.drain_blocked_actions());
    }

    assert_eq!(rt.predictor.mode, ItemDegradationMode::OfflineLocal);
    assert_eq!(rt.resilience_state(), WasmSessionState::LocalShellFallback);

    // Zero silent drops: both the timed-out/offline purchase and offline boost emitted notices.
    assert!(
        notices
            .iter()
            .any(|n| n.action_kind == BlockedActionKind::SpendCurrency),
        "expected BlockedActionNotice for timed-out/offline SpendCurrency"
    );
    assert!(
        notices
            .iter()
            .any(|n| n.action_kind == BlockedActionKind::UnlockBoost),
        "expected BlockedActionNotice for offline UnlockBoost"
    );
    for notice in &notices {
        assert!(notice.message.to_lowercase().contains("not charged"));
        assert!(notice.can_manual_retry);
    }

    // Unified plain-language ItemStatusBadge with retry countdown and manual retry.
    let badge = rt.visible_status_badge(833).expect("badge visible offline");
    assert_eq!(badge.status, HealthStatus::Degraded);
    assert_eq!(badge.severity, BadgeSeverity::Recovery);
    assert!(badge.can_manual_retry);
    assert!(badge.next_retry_in_ms.is_some());
    assert!(badge.reconnect_action.as_ref().is_some_and(|a| a.enabled));
    let combined = format!("{} {}", badge.title, badge.detail).to_lowercase();
    assert!(!combined.contains("rtt ceiling"));
    assert!(!combined.contains("interactive budget"));
    assert!(!combined.contains("archival escrow"));

    // Creator recovers -> player clicks manual Retry -> item returns to Healthy/Online.
    creator_node.reachable = true;
    assert!(rt.trigger_manual_retry(850));
    assert_eq!(rt.resilience_state(), WasmSessionState::Reconnecting);

    for tick in 51..=120u64 {
        let now_ms = (tick * 1000) / 60;
        let _ = rt.tick(
            LocalTickInput {
                tick,
                dt_secs: 1.0 / 60.0,
                ..LocalTickInput::default()
            },
            now_ms,
            &mut host,
            &mut creator_node,
        );
    }
    assert_eq!(rt.predictor.mode, ItemDegradationMode::Online);
    assert_eq!(rt.resilience_state(), WasmSessionState::Healthy);
    assert!(rt.visible_status_badge(2_000).is_none());
}

/// AC7: `WorldSession` registers `InteractiveItemRuntime` and wires interactive
/// item RPCs over framed `MSG_SCRIPT_RPC` channels without blocking the hot loop.
#[test]
fn ac7_world_session_wires_interactive_item_over_msg_script_rpc() {
    let creator_kp = IdentityKeypair::from_seed([51u8; 32]);
    let buyer = make_key(52);
    let verifier = Sha256KeyedVerifier;
    let planet = SphereManifold::new(64.0);

    let manifest = default_vehicle_manifest(6001, creator_kp.public_key_bytes(), buyer);
    let mut rt =
        InteractiveItemRuntime::load(manifest, &verifier, &buyer, 1_700_000_000_000, planet, 300)
            .expect("valid manifest");

    // Attach Ed25519-signed read-only local shell descriptor.
    let shell = LocalShellDescriptor::sign(
        "6001",
        worlds_core::blake3::hash(b"shell-asset"),
        CollisionBounds {
            half_extents: Vec3d::new(1.0, 0.8, 2.0),
        },
        1.5,
        &creator_kp,
    );
    rt.attach_local_shell(shell, &DefaultShellVerifier)
        .expect("Ed25519 shell verified");
    rt.set_avatar_seated(true);

    let world = Arc::new(WorldDoc::new(
        worlds_core::terrain::PlanetParams::default(),
        worlds_core::manifold::Manifold::Sphere,
        "test-world",
        "host-did",
    ));
    let safety = Arc::new(PeerSafetyStore::new());
    let session = WorldSession::new(world, safety);
    session.register_interactive_item(rt);
    assert_eq!(session.interactive_item_count(), 1);

    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut transport = session.script_rpc_transport(out_tx);

    // Tick 1 queues a heartbeat batch and emits a framed MSG_SCRIPT_RPC wire frame.
    let (snap, _dgram) = session
        .tick_interactive_item(
            6001,
            LocalTickInput {
                tick: 1,
                dt_secs: 1.0 / 60.0,
                throttle: 1.0,
                ..LocalTickInput::default()
            },
            16,
            &mut transport,
        )
        .expect("item registered");
    assert_eq!(snap.crdt_writes, 0);

    let frame = out_rx.try_recv().expect("MSG_SCRIPT_RPC frame emitted");
    assert_eq!(frame[0], MSG_SCRIPT_RPC);
    let WireFrame::ScriptRpc(ScriptRpcMessage::AsyncBatchRequest {
        batch_id,
        item_id,
        envelopes,
        ..
    }) = WireFrame::decode(&frame).expect("valid WireFrame")
    else {
        panic!("expected AsyncBatchRequest");
    };
    assert_eq!(item_id, 6001);
    assert!(!envelopes.is_empty());

    // Deliver framed MSG_SCRIPT_RPC response back into WorldSession.
    let responses: Vec<AsyncWasmResponse> = envelopes
        .into_iter()
        .map(|env| AsyncWasmResponse {
            request_id: env.request_id,
            item_id: env.item_id,
            origin_tick: env.origin_tick,
            decision: WasmAuthDecision::Approved as u32,
            override_flags: 0,
            authoritative_f32: 0.0,
            reason_code: 0,
        })
        .collect();
    let resp_frame = WireFrame::ScriptRpc(ScriptRpcMessage::AsyncBatchResponse {
        batch_id,
        item_id,
        responses,
    })
    .encode()
    .unwrap();
    assert_eq!(session.ingest_script_rpc_frame(&resp_frame).unwrap(), 1);

    // Next tick drains the response non-blockingly and remains Healthy.
    let _ = session.tick_interactive_item(
        6001,
        LocalTickInput {
            tick: 2,
            dt_secs: 1.0 / 60.0,
            ..LocalTickInput::default()
        },
        40,
        &mut transport,
    );
    let badge = session.item_status_badge(6001, 40).expect("badge exists");
    assert_eq!(badge.status, HealthStatus::Healthy);
    assert!(!badge.visible);

    // Safe avatar dismount works directly through WorldSession.
    let dismount = session
        .safe_dismount_item(
            6001,
            Vec3d::new(0.0, 64.0, 0.0),
            &ManifoldSurface::Sphere {
                center: Vec3d::ZERO,
                radius: 64.0,
            },
        )
        .expect("dismount");
    assert!((dismount.dismount_position.y - 65.5).abs() < 1e-6);
}

/// AC8: `IrohCreatorRpcTransport` exchanges framed `MSG_SCRIPT_RPC` batches over
/// a real localhost `iroh` QUIC bi-stream without blocking `InteractiveItemRuntime::tick`.
#[tokio::test]
async fn ac8_iroh_creator_rpc_transport_exchanges_msg_script_rpc_over_quic() {
    let server_ep = Endpoint::builder(presets::Minimal)
        .alpns(vec![SCRIPT_RPC_ALPN.to_vec()])
        .relay_mode(iroh::RelayMode::Disabled)
        .bind_addr((std::net::Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .bind()
        .await
        .unwrap();
    let client_ep = Endpoint::builder(presets::Minimal)
        .alpns(vec![SCRIPT_RPC_ALPN.to_vec()])
        .relay_mode(iroh::RelayMode::Disabled)
        .bind_addr((std::net::Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .bind()
        .await
        .unwrap();

    let server_ticket = ticket_for(&server_ep);
    let server_task = tokio::spawn({
        let ep = server_ep.clone();
        async move {
            serve_script_rpc_once(&ep, |req| match req {
                ScriptRpcMessage::AsyncBatchRequest {
                    batch_id,
                    item_id,
                    envelopes,
                    ..
                } => ScriptRpcMessage::AsyncBatchResponse {
                    batch_id,
                    item_id,
                    responses: envelopes
                        .into_iter()
                        .map(|env| AsyncWasmResponse {
                            request_id: env.request_id,
                            item_id: env.item_id,
                            origin_tick: env.origin_tick,
                            decision: WasmAuthDecision::Approved as u32,
                            override_flags: 0,
                            authoritative_f32: 0.0,
                            reason_code: 0,
                        })
                        .collect(),
                },
                other => other,
            })
            .await
            .unwrap();
        }
    });

    let creator = make_key(61);
    let buyer = make_key(62);
    let remote = RemoteWasmEndpoint::default_for(server_ticket, [0xCD; 32]);
    let manifest = build_signed_manifest(
        7001,
        creator,
        buyer,
        LocalBehaviorDescriptor {
            kind: LocalBehaviorKind::Vehicle,
            tick_rate_hz: 60,
            physics_module: PhysicsModule::AnalyticManifold,
            vehicle: VehicleKinematicParams::default(),
            hud: HudStateDescriptor::default(),
        },
        remote,
    );
    let mut rt = InteractiveItemRuntime::load(
        manifest,
        &Sha256KeyedVerifier,
        &buyer,
        1_700_000_000_000,
        SphereManifold::new(64.0),
        100,
    )
    .expect("valid manifest");

    let mut host = WorldHostReconciler::new();
    let mut transport = IrohCreatorRpcTransport::new(client_ep.clone(), Duration::from_secs(5));

    // Tick 1 dispatches an async MSG_SCRIPT_RPC batch without blocking.
    let t0 = Instant::now();
    let (snap, _) = rt.tick(
        LocalTickInput {
            tick: 1,
            dt_secs: 1.0 / 60.0,
            throttle: 1.0,
            ..LocalTickInput::default()
        },
        16,
        &mut host,
        &mut transport,
    );
    assert!(t0.elapsed() < Duration::from_millis(50));
    assert_eq!(snap.crdt_writes, 0);

    server_task.await.unwrap();

    // Poll until the background task deposits the decoded response into the inbox.
    let mut received = false;
    for step in 2..=30u64 {
        tokio::time::sleep(Duration::from_millis(10)).await;
        let _ = rt.tick(
            LocalTickInput {
                tick: step,
                dt_secs: 1.0 / 60.0,
                ..LocalTickInput::default()
            },
            step * 16,
            &mut host,
            &mut transport,
        );
        if rt.wasm_client.total_responses_received >= 1 {
            received = true;
            break;
        }
    }
    assert!(
        received,
        "expected async MSG_SCRIPT_RPC response over localhost iroh QUIC stream"
    );

    client_ep.close().await;
    server_ep.close().await;
}

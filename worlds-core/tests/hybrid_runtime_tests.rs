use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

use worlds_core::checkpoint::{
    CheckpointPolicy, CheckpointReason, ItemCheckpoint, LoroCheckpointStore,
};
use worlds_core::health::{FallbackCause, HealthStatus};
use worlds_core::identity::{
    DidKeypair, EscrowBundle, IdentityError, InteractiveItemPackage, WasmModuleKind,
};
use worlds_core::protocol::{
    ProtocolError, ScriptRpcMessage, ScriptRpcTransport, WireFrame, MAX_FRAME_BYTES,
    MSG_AVATAR_POS, MSG_CRDT_DIFF, MSG_SCRIPT_RPC,
};
use worlds_core::runtime::{
    BackoffConfig, Clock, ExecutionMode, HybridScriptRuntime, NetworkTier, RecoveryOutcome,
    RuntimeError, ScriptRuntimeConfig,
};
use worlds_core::sandbox::{LocalWasmSandbox, SandboxError, SandboxLimits};

/// Deterministic test clock for backoff and checkpoint timestamps.
struct MockClock {
    now_ms: AtomicU64,
}

impl MockClock {
    fn new(start_ms: u64) -> Self {
        Self {
            now_ms: AtomicU64::new(start_ms),
        }
    }

    fn advance_ms(&self, delta_ms: u64) {
        self.now_ms.fetch_add(delta_ms, Ordering::SeqCst);
    }
}

impl Clock for MockClock {
    fn now_ms(&self) -> u64 {
        self.now_ms.load(Ordering::SeqCst)
    }
}

/// Simulated framed `iroh` script RPC transport with controllable latency,
/// outages, creator retirement, and reconciliation tracking.
struct SimulatedIrohTransport {
    online: AtomicBool,
    stall_forever: AtomicBool,
    retired: AtomicBool,
    latency_ms: AtomicU64,
    remote_state: Mutex<Vec<u8>>,
    remote_version: AtomicU64,
    reconcile_calls: AtomicU64,
    invoke_calls: AtomicU64,
}

impl SimulatedIrohTransport {
    fn new() -> Self {
        Self {
            online: AtomicBool::new(true),
            stall_forever: AtomicBool::new(false),
            retired: AtomicBool::new(false),
            latency_ms: AtomicU64::new(5),
            remote_state: Mutex::new(vec![0u8; 4]),
            remote_version: AtomicU64::new(0),
            reconcile_calls: AtomicU64::new(0),
            invoke_calls: AtomicU64::new(0),
        }
    }

    fn set_online(&self, online: bool) {
        self.online.store(online, Ordering::SeqCst);
    }

    fn set_stall(&self, stall: bool) {
        self.stall_forever.store(stall, Ordering::SeqCst);
    }

    fn set_retired(&self, retired: bool) {
        self.retired.store(retired, Ordering::SeqCst);
    }

    fn set_latency_ms(&self, ms: u64) {
        self.latency_ms.store(ms, Ordering::SeqCst);
    }
}

impl ScriptRpcTransport for SimulatedIrohTransport {
    async fn exchange_frame(
        &self,
        _endpoint_id: &str,
        frame_bytes: Vec<u8>,
    ) -> Result<Vec<u8>, ProtocolError> {
        if self.stall_forever.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
        if !self.online.load(Ordering::SeqCst) {
            return Err(ProtocolError::Transport("iroh peer unreachable".into()));
        }
        let delay = self.latency_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }

        let frame = WireFrame::decode(&frame_bytes)?;
        let WireFrame::ScriptRpc(msg) = frame else {
            return Err(ProtocolError::Transport("expected MSG_SCRIPT_RPC".into()));
        };

        if self.retired.load(Ordering::SeqCst) {
            let item_id = match &msg {
                ScriptRpcMessage::InvokeRequest { item_id, .. }
                | ScriptRpcMessage::HeartbeatPing { item_id, .. }
                | ScriptRpcMessage::ReconcileRequest { item_id, .. } => item_id.clone(),
                _ => "unknown".to_string(),
            };
            return WireFrame::ScriptRpc(ScriptRpcMessage::CreatorRetiredNotice {
                item_id,
                reason: "Creator permanently retired hosting service".into(),
            })
            .encode();
        }

        let resp = match msg {
            ScriptRpcMessage::InvokeRequest {
                request_id,
                item_id,
                action,
                payload,
                client_tick,
                ..
            } => {
                self.invoke_calls.fetch_add(1, Ordering::SeqCst);
                let mut state = self.remote_state.lock().unwrap();
                let mut heading = i32::from_le_bytes(state.as_slice().try_into().unwrap_or([0; 4]));
                // Proprietary remote vehicle steering applies turbo curve (+10 per steer).
                if action == "steer" && !payload.is_empty() {
                    heading += (payload[0] as i8) as i32 * 10;
                }
                *state = heading.to_le_bytes().to_vec();
                let new_ver = self.remote_version.fetch_add(1, Ordering::SeqCst) + 1;
                ScriptRpcMessage::InvokeResponse {
                    request_id,
                    item_id,
                    output: format!("remote_heading:{heading}").into_bytes(),
                    state_patch: state.clone(),
                    server_tick: client_tick,
                    state_version: new_ver,
                }
            }
            ScriptRpcMessage::HeartbeatPing {
                probe_id,
                item_id,
                sent_at_ms,
            } => ScriptRpcMessage::HeartbeatPong {
                probe_id,
                item_id,
                sent_at_ms,
                server_time_ms: sent_at_ms + delay,
            },
            ScriptRpcMessage::ReconcileRequest {
                request_id,
                item_id,
                local_state,
                state_version,
                checkpoint_hash,
            } => {
                self.reconcile_calls.fetch_add(1, Ordering::SeqCst);
                let computed = *blake3::hash(&local_state).as_bytes();
                if computed != checkpoint_hash {
                    ScriptRpcMessage::ReconcileResponse {
                        request_id,
                        item_id,
                        accepted: false,
                        reconciled_state: Vec::new(),
                        new_state_version: state_version,
                        reason: Some("checkpoint hash mismatch".into()),
                    }
                } else {
                    let mut state = self.remote_state.lock().unwrap();
                    *state = local_state.clone();
                    let new_ver = state_version + 1;
                    self.remote_version.store(new_ver, Ordering::SeqCst);
                    ScriptRpcMessage::ReconcileResponse {
                        request_id,
                        item_id,
                        accepted: true,
                        reconciled_state: local_state,
                        new_state_version: new_ver,
                        reason: None,
                    }
                }
            }
            other => {
                return Err(ProtocolError::Transport(format!(
                    "unexpected request: {other:?}"
                )));
            }
        };

        WireFrame::ScriptRpc(resp).encode()
    }
}

/// Real WAT -> WASM local fallback module for basic vehicle steering:
/// Reads 4-byte i32 heading from state (offset 0), reads input bytes at offset 64
/// (format `steer:<delta_byte>`), adds delta * 5 to heading, saves new 4-byte state,
/// and writes the 4-byte heading as output.
fn vehicle_fallback_wasm() -> Vec<u8> {
    wat::parse_str(
        r#"
        (module
          (import "env" "host_read_input" (func $read_input (param i32 i32) (result i32)))
          (import "env" "host_read_state" (func $read_state (param i32 i32) (result i32)))
          (import "env" "host_write_output" (func $write_output (param i32 i32) (result i32)))
          (import "env" "host_set_state" (func $set_state (param i32 i32) (result i32)))
          (memory (export "memory") 1)
          (func (export "on_action") (param $in_len i32) (param $st_len i32) (result i32)
            (local $heading i32)
            (local $delta i32)
            ;; Default heading = 0 at memory[0..4]
            (i32.store (i32.const 0) (i32.const 0))
            (drop (call $read_state (i32.const 0) (i32.const 4)))
            (local.set $heading (i32.load (i32.const 0)))
            ;; Read input at offset 64; last byte is signed steering delta
            (if (i32.gt_s (local.get $in_len) (i32.const 0))
              (then
                (drop (call $read_input (i32.const 64) (local.get $in_len)))
                (local.set $delta
                  (i32.load8_s (i32.add (i32.const 64) (i32.sub (local.get $in_len) (i32.const 1)))))
                (local.set $heading
                  (i32.add (local.get $heading) (i32.mul (local.get $delta) (i32.const 5))))
              )
            )
            (i32.store (i32.const 0) (local.get $heading))
            (drop (call $set_state (i32.const 0) (i32.const 4)))
            (drop (call $write_output (i32.const 0) (i32.const 4)))
            (i32.const 4)
          )
        )
        "#,
    )
    .expect("valid vehicle fallback WAT")
}

/// Archival escrow WASM module that preserves full +10 steering locally upon creator retirement.
fn vehicle_escrow_archival_wasm() -> Vec<u8> {
    wat::parse_str(
        r#"
        (module
          (import "env" "host_read_input" (func $read_input (param i32 i32) (result i32)))
          (import "env" "host_read_state" (func $read_state (param i32 i32) (result i32)))
          (import "env" "host_write_output" (func $write_output (param i32 i32) (result i32)))
          (import "env" "host_set_state" (func $set_state (param i32 i32) (result i32)))
          (memory (export "memory") 1)
          (func (export "on_action") (param $in_len i32) (param $st_len i32) (result i32)
            (local $heading i32)
            (local $delta i32)
            (i32.store (i32.const 0) (i32.const 0))
            (drop (call $read_state (i32.const 0) (i32.const 4)))
            (local.set $heading (i32.load (i32.const 0)))
            (if (i32.gt_s (local.get $in_len) (i32.const 0))
              (then
                (drop (call $read_input (i32.const 64) (local.get $in_len)))
                (local.set $delta
                  (i32.load8_s (i32.add (i32.const 64) (i32.sub (local.get $in_len) (i32.const 1)))))
                (local.set $heading
                  (i32.add (local.get $heading) (i32.mul (local.get $delta) (i32.const 10))))
              )
            )
            (i32.store (i32.const 0) (local.get $heading))
            (drop (call $set_state (i32.const 0) (i32.const 4)))
            (drop (call $write_output (i32.const 0) (i32.const 4)))
            (i32.const 4)
          )
        )
        "#,
    )
    .expect("valid archival WAT")
}

fn make_vehicle_package(creator: &DidKeypair, item_id: &str) -> InteractiveItemPackage {
    let fallback = creator.sign_wasm_module(
        item_id,
        WasmModuleKind::LocalFallback,
        1,
        vehicle_fallback_wasm(),
    );
    InteractiveItemPackage {
        item_id: item_id.to_string(),
        display_name: "Starlight Rover".to_string(),
        creator_did: creator.did().to_string(),
        remote_endpoint_id: Some("iroh://creator-node-1".to_string()),
        fallback_module: Some(fallback),
        ownership_receipt: None,
        escrow_bundle: None,
    }
}

#[test]
fn wire_frame_multiplexing_and_size_caps() {
    let crdt = WireFrame::CrdtDiff(vec![1, 2, 3, 4]);
    let crdt_bytes = crdt.encode().unwrap();
    assert_eq!(crdt_bytes[0], MSG_CRDT_DIFF);
    assert_eq!(WireFrame::decode(&crdt_bytes).unwrap(), crdt);

    let pos = WireFrame::AvatarPos(vec![9u8; 48]);
    let pos_bytes = pos.encode().unwrap();
    assert_eq!(pos_bytes[0], MSG_AVATAR_POS);
    assert_eq!(WireFrame::decode(&pos_bytes).unwrap(), pos);

    let rpc = WireFrame::ScriptRpc(ScriptRpcMessage::InvokeRequest {
        request_id: 42,
        item_id: "rover-1".into(),
        action: "steer".into(),
        payload: vec![1],
        client_tick: 120,
        state_version: 3,
    });
    let rpc_bytes = rpc.encode().unwrap();
    assert_eq!(rpc_bytes[0], MSG_SCRIPT_RPC);
    assert_eq!(WireFrame::decode(&rpc_bytes).unwrap(), rpc);

    // Oversized frame rejected
    let oversized = WireFrame::CrdtDiff(vec![0u8; MAX_FRAME_BYTES + 1]);
    assert!(matches!(
        oversized.encode(),
        Err(ProtocolError::FrameTooLarge { .. })
    ));

    // Unknown message type rejected
    assert!(matches!(
        WireFrame::decode(&[0x99, 0, 0, 0, 0]),
        Err(ProtocolError::UnknownMessageType(0x99))
    ));
}

#[tokio::test]
async fn online_remote_execution_keeps_proprietary_logic_on_creator_node() {
    let creator = DidKeypair::from_secret_bytes([1u8; 32]);
    let transport = Arc::new(SimulatedIrohTransport::new());
    let clock = Arc::new(MockClock::new(10_000));
    let mut runtime =
        HybridScriptRuntime::new(ScriptRuntimeConfig::default(), transport.clone(), clock);

    runtime
        .register_item(make_vehicle_package(&creator, "rover-1"))
        .unwrap();

    let res = runtime
        .execute_action("rover-1", "steer", &[2])
        .await
        .unwrap();
    assert!(!res.executed_locally);
    assert_eq!(res.mode, ExecutionMode::RemoteOnline);
    assert_eq!(res.output, b"remote_heading:20");
    assert_eq!(transport.invoke_calls.load(Ordering::SeqCst), 1);

    let badge = runtime.health_badge("rover-1").unwrap();
    assert_eq!(badge.status, HealthStatus::Healthy);
    assert!(!badge.visible);
    assert!(badge.reconnect_action.is_none());
}

#[tokio::test]
async fn creator_node_outage_falls_back_within_timeout_and_shows_health_badge() {
    let creator = DidKeypair::from_secret_bytes([2u8; 32]);
    let transport = Arc::new(SimulatedIrohTransport::new());
    let clock = Arc::new(MockClock::new(20_000));
    let config = ScriptRuntimeConfig {
        rpc_timeout: Duration::from_millis(60),
        ..ScriptRuntimeConfig::default()
    };
    let mut runtime = HybridScriptRuntime::new(config, transport.clone(), clock);
    runtime
        .register_item(make_vehicle_package(&creator, "rover-2"))
        .unwrap();

    // First action succeeds online (heading = 10).
    let r1 = runtime
        .execute_action("rover-2", "steer", &[1])
        .await
        .unwrap();
    assert!(!r1.executed_locally);
    assert_eq!(r1.output, b"remote_heading:10");

    // Creator node stalls / goes offline.
    transport.set_stall(true);

    let start = std::time::Instant::now();
    let r2 = runtime
        .execute_action("rover-2", "steer", &[1])
        .await
        .unwrap();
    let elapsed = start.elapsed();

    // Entered local fallback promptly within timeout threshold + small scheduling margin.
    assert!(
        elapsed < Duration::from_millis(250),
        "fallback took too long: {elapsed:?}"
    );
    assert!(r2.executed_locally);
    assert!(matches!(
        r2.mode,
        ExecutionMode::LocalFallback {
            cause: FallbackCause::RemoteTimeout {
                threshold_ms: 60,
                ..
            }
        }
    ));
    // Local read-only mode preserves state (heading = 10) without executing local WASM.
    let heading = i32::from_le_bytes(r2.output.try_into().unwrap());
    assert_eq!(heading, 10);
    assert_eq!(runtime.sandbox().compile_count(), 0);

    // Status badge is visible, non-blocking, uses plain language (no internal jargon), and has Retry.
    let badge = runtime.health_badge("rover-2").unwrap();
    assert!(badge.visible);
    assert_eq!(badge.status, HealthStatus::Degraded);
    assert!(badge.can_manual_retry);
    assert!(!badge.detail.contains("60 ms"));
    assert!(badge.detail.to_lowercase().contains("paused"));
    let reconnect = badge.reconnect_action.expect("reconnect action present");
    assert!(reconnect.enabled);
    assert_eq!(reconnect.item_id, "rover-2");
}

#[tokio::test]
async fn high_rtt_switches_to_local_fallback_and_recovers_with_backoff_and_reconciliation() {
    let creator = DidKeypair::from_secret_bytes([3u8; 32]);
    let transport = Arc::new(SimulatedIrohTransport::new());
    let clock = Arc::new(MockClock::new(30_000));
    let config = ScriptRuntimeConfig {
        rpc_timeout: Duration::from_millis(200),
        rtt_ceiling: Duration::from_millis(33),
        rtt_recovery_threshold: Duration::from_millis(25),
        backoff: BackoffConfig {
            initial_delay_ms: 500,
            max_delay_ms: 4_000,
            multiplier: 2.0,
        },
        ..ScriptRuntimeConfig::default()
    };
    let mut runtime = HybridScriptRuntime::new(config, transport.clone(), clock.clone());
    runtime
        .register_item(make_vehicle_package(&creator, "rover-3"))
        .unwrap();

    // Spike RTT to 55ms (> 33ms 30 Hz interactive budget).
    transport.set_latency_ms(55);
    let r1 = runtime
        .execute_action("rover-3", "steer", &[2])
        .await
        .unwrap();
    assert!(r1.executed_locally);
    assert!(matches!(
        r1.mode,
        ExecutionMode::LocalFallback {
            cause: FallbackCause::RttCeilingExceeded { ceiling_ms: 33, .. }
        }
    ));
    assert_eq!(runtime.sandbox().compile_count(), 0);

    let badge = runtime.health_badge("rover-3").unwrap();
    assert!(badge.visible);
    assert!(!badge.title.to_lowercase().contains("rtt"));
    assert!(!badge.detail.contains("33 ms"));
    assert!(!badge.detail.to_lowercase().contains("interactive budget"));

    // Probe before backoff elapses -> skipped.
    assert!(matches!(
        runtime.probe_if_due("rover-3").await.unwrap(),
        RecoveryOutcome::BackoffNotElapsed { retry_in_ms: 500 }
    ));

    // Advance 500ms while latency is still high -> backoff doubles to 1000ms.
    clock.advance_ms(500);
    assert!(matches!(
        runtime.probe_if_due("rover-3").await.unwrap(),
        RecoveryOutcome::LatencyStillHigh {
            next_retry_in_ms: 1000,
            ..
        }
    ));

    // Latency drops to 5ms (healthy). Advance 1000ms and probe -> reconciles & resumes remote!
    transport.set_latency_ms(5);
    clock.advance_ms(1000);
    let outcome = runtime.probe_if_due("rover-3").await.unwrap();
    assert!(matches!(
        outcome,
        RecoveryOutcome::ReconciledAndResumed { .. }
    ));
    assert_eq!(transport.reconcile_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        runtime.item_mode("rover-3").unwrap(),
        ExecutionMode::RemoteOnline
    );

    // Next steering action runs remotely starting from reconciled heading 0 (+10 -> 10).
    let r2 = runtime
        .execute_action("rover-3", "steer", &[1])
        .await
        .unwrap();
    assert!(!r2.executed_locally);
    assert_eq!(r2.output, b"remote_heading:10");
}

#[tokio::test]
async fn manual_reconnect_bypasses_backoff_and_restores_remote() {
    let creator = DidKeypair::from_secret_bytes([4u8; 32]);
    let transport = Arc::new(SimulatedIrohTransport::new());
    let clock = Arc::new(MockClock::new(40_000));
    let mut runtime =
        HybridScriptRuntime::new(ScriptRuntimeConfig::default(), transport.clone(), clock);
    runtime
        .register_item(make_vehicle_package(&creator, "hud-1"))
        .unwrap();

    // Disconnect remote node -> immediate fallback.
    transport.set_online(false);
    let r1 = runtime
        .execute_action("hud-1", "steer", &[1])
        .await
        .unwrap();
    assert!(r1.executed_locally);
    assert!(matches!(
        r1.mode,
        ExecutionMode::LocalFallback {
            cause: FallbackCause::RemoteDisconnected { .. }
        }
    ));

    // Backoff has not elapsed yet.
    assert!(matches!(
        runtime.probe_if_due("hud-1").await.unwrap(),
        RecoveryOutcome::BackoffNotElapsed { .. }
    ));

    // Remote comes back online; user clicks manual reconnect on badge.
    transport.set_online(true);
    let outcome = runtime.manual_reconnect("hud-1").await.unwrap();
    assert!(matches!(
        outcome,
        RecoveryOutcome::ReconciledAndResumed { .. }
    ));
    let badge = runtime.health_badge("hud-1").unwrap();
    assert_eq!(badge.status, HealthStatus::Healthy);
    assert!(!badge.visible);
}

#[tokio::test]
async fn p2p_to_sfu_escalation_and_cell_handoff_preserve_state_without_30hz_loro_writes() {
    let creator = DidKeypair::from_secret_bytes([5u8; 32]);
    let transport = Arc::new(SimulatedIrohTransport::new());
    let clock = Arc::new(MockClock::new(50_000));
    let mut runtime = HybridScriptRuntime::new(
        ScriptRuntimeConfig::default(),
        transport.clone(),
        clock.clone(),
    );
    runtime
        .register_item(make_vehicle_package(&creator, "rover-5"))
        .unwrap();

    // Run 30 high-frequency 30 Hz ticks online -> MUST produce 0 LoroDoc writes.
    for _ in 0..30 {
        clock.advance_ms(33);
        let _ = runtime
            .execute_action("rover-5", "steer", &[1])
            .await
            .unwrap();
    }
    assert_eq!(
        runtime.checkpoint_store().total_writes(),
        0,
        "30 Hz online script ticks must NEVER write to LoroDoc"
    );

    // Switch to offline fallback (1 transition checkpoint write) and run 30 more 30 Hz ticks.
    transport.set_online(false);
    for _ in 0..30 {
        clock.advance_ms(33);
        let _ = runtime
            .execute_action("rover-5", "steer", &[1])
            .await
            .unwrap();
    }
    assert_eq!(
        runtime.checkpoint_store().total_writes(),
        1,
        "30 Hz local fallback ticks must NEVER write to LoroDoc"
    );
    let (expected_state, expected_version) = runtime.item_state("rover-5").unwrap();
    let expected_state = expected_state.to_vec();

    // Escalate P2P -> SFU (crowd > 30 avatars) and restore in a fresh runtime from LoroDoc snapshot.
    let sfu_snapshot = runtime
        .on_session_escalation(NetworkTier::SfuRelay)
        .unwrap();
    assert_eq!(runtime.checkpoint_store().total_writes(), 2);

    let mut sfu_runtime = HybridScriptRuntime::from_loro_snapshot(
        ScriptRuntimeConfig::default(),
        transport.clone(),
        clock.clone(),
        &sfu_snapshot,
        NetworkTier::SfuRelay,
        None,
    )
    .unwrap();
    sfu_runtime
        .register_item(make_vehicle_package(&creator, "rover-5"))
        .unwrap();
    let (restored_state, restored_version) = sfu_runtime.item_state("rover-5").unwrap();
    assert_eq!(restored_state, expected_state.as_slice());
    assert_eq!(restored_version, expected_version);

    // Spatial cell handoff -> export snapshot -> restore in next cell runtime.
    let cell_snapshot = sfu_runtime.on_spatial_cell_handoff("cell_04_09").unwrap();
    let cell_store =
        LoroCheckpointStore::from_snapshot(&cell_snapshot, CheckpointPolicy::default()).unwrap();
    let loaded = cell_store.load_checkpoint("rover-5").unwrap().unwrap();
    assert_eq!(loaded.state_bytes, expected_state);
    assert_eq!(loaded.state_version, expected_version);
    assert_eq!(loaded.cell_id.as_deref(), Some("cell_04_09"));

    // Explicit direct check that HighFrequencyTick is always rejected by LoroCheckpointStore.
    let mut store = LoroCheckpointStore::new(CheckpointPolicy::default());
    let cp = ItemCheckpoint::new("rover-5", 1, vec![1, 2, 3, 4], "remote_online", None, 100);
    assert!(!store
        .maybe_save_checkpoint(&cp, CheckpointReason::HighFrequencyTick)
        .unwrap());
    assert_eq!(store.total_writes(), 0);
}

#[test]
fn unsigned_tampered_and_wrong_did_modules_never_execute() {
    let creator = DidKeypair::from_secret_bytes([6u8; 32]);
    let attacker = DidKeypair::from_secret_bytes([7u8; 32]);
    let sandbox = LocalWasmSandbox::new(SandboxLimits::default());

    // 1. Missing fallback module rejected at package validation.
    let mut pkg = make_vehicle_package(&creator, "rover-6");
    pkg.fallback_module = None;
    assert!(matches!(
        pkg.validate(),
        Err(IdentityError::MissingFallbackModule(_))
    ));

    // 2. Unsigned (empty signature) module fails verification and never executes.
    let mut unsigned = creator.sign_wasm_module(
        "rover-6",
        WasmModuleKind::LocalFallback,
        1,
        vehicle_fallback_wasm(),
    );
    unsigned.signature.clear();
    assert!(matches!(
        sandbox.execute_verified(
            &unsigned,
            "rover-6",
            creator.did(),
            WasmModuleKind::LocalFallback,
            b"steer:\x01",
            &[0; 4],
        ),
        Err(SandboxError::VerificationFailed(
            IdentityError::InvalidSignatureLength(0)
        ))
    ));

    // 3. Tampered WASM byte fails content hash verification and never executes.
    let mut tampered = creator.sign_wasm_module(
        "rover-6",
        WasmModuleKind::LocalFallback,
        1,
        vehicle_fallback_wasm(),
    );
    tampered.wasm_bytes[0] ^= 0xff;
    assert!(matches!(
        sandbox.execute_verified(
            &tampered,
            "rover-6",
            creator.did(),
            WasmModuleKind::LocalFallback,
            b"steer:\x01",
            &[0; 4],
        ),
        Err(SandboxError::VerificationFailed(
            IdentityError::ContentHashMismatch
        ))
    ));

    // 4. Module signed by wrong DID fails verification and never executes.
    let wrong_did = attacker.sign_wasm_module(
        "rover-6",
        WasmModuleKind::LocalFallback,
        1,
        vehicle_fallback_wasm(),
    );
    assert!(matches!(
        sandbox.execute_verified(
            &wrong_did,
            "rover-6",
            creator.did(),
            WasmModuleKind::LocalFallback,
            b"steer:\x01",
            &[0; 4],
        ),
        Err(SandboxError::VerificationFailed(
            IdentityError::CreatorDidMismatch { .. }
        ))
    ));
}

#[test]
fn sandbox_enforces_cpu_memory_and_api_guardrails() {
    let creator = DidKeypair::from_secret_bytes([8u8; 32]);
    let sandbox = LocalWasmSandbox::new(SandboxLimits {
        max_fuel: 10_000,
        max_memory_bytes: 128 * 1024, // 2 pages (128 KiB)
        max_output_bytes: 1024,
        max_state_bytes: 1024,
    });

    // 1. Infinite loop WASM module traps cleanly on CPU fuel exhaustion.
    let infinite_loop_wasm = wat::parse_str(
        r#"
        (module
          (memory (export "memory") 1)
          (func (export "on_action") (param i32 i32) (result i32)
            (loop $spin
              (br $spin)
            )
            (i32.const 0)
          )
        )
        "#,
    )
    .unwrap();
    let signed_loop = creator.sign_wasm_module(
        "bad-loop",
        WasmModuleKind::LocalFallback,
        1,
        infinite_loop_wasm,
    );
    assert!(matches!(
        sandbox.execute_verified(
            &signed_loop,
            "bad-loop",
            creator.did(),
            WasmModuleKind::LocalFallback,
            b"",
            b"",
        ),
        Err(SandboxError::ExecutionTrapped(_))
    ));

    // 2. Memory bomb trying to allocate 64 pages (4 MiB) exceeds 128 KiB cap.
    let mem_bomb_wasm = wat::parse_str(
        r#"
        (module
          (memory (export "memory") 1)
          (func (export "on_action") (param i32 i32) (result i32)
            (if (i32.eq (memory.grow (i32.const 64)) (i32.const -1))
              (then (return (i32.const -99)))
            )
            (i32.const 0)
          )
        )
        "#,
    )
    .unwrap();
    let signed_bomb =
        creator.sign_wasm_module("bad-mem", WasmModuleKind::LocalFallback, 1, mem_bomb_wasm);
    assert!(matches!(
        sandbox.execute_verified(
            &signed_bomb,
            "bad-mem",
            creator.did(),
            WasmModuleKind::LocalFallback,
            b"",
            b"",
        ),
        Err(SandboxError::GuestErrorCode(-99))
    ));

    // 3. Unauthorized WASI / host API import is rejected at instantiation.
    let unauthorized_import_wasm = wat::parse_str(
        r#"
        (module
          (import "wasi_snapshot_preview1" "fd_write" (func $fd_write (param i32 i32 i32 i32) (result i32)))
          (memory (export "memory") 1)
          (func (export "on_action") (param i32 i32) (result i32)
            (i32.const 0)
          )
        )
        "#,
    )
    .unwrap();
    let signed_unauth = creator.sign_wasm_module(
        "bad-api",
        WasmModuleKind::LocalFallback,
        1,
        unauthorized_import_wasm,
    );
    assert!(matches!(
        sandbox.execute_verified(
            &signed_unauth,
            "bad-api",
            creator.did(),
            WasmModuleKind::LocalFallback,
            b"",
            b"",
        ),
        Err(SandboxError::WasmError(_))
    ));
}

#[tokio::test]
async fn creator_permanent_retirement_activates_did_verified_escrow_bundle() {
    let creator = DidKeypair::from_secret_bytes([9u8; 32]);
    let buyer = DidKeypair::from_secret_bytes([10u8; 32]);
    let transport = Arc::new(SimulatedIrohTransport::new());
    let clock = Arc::new(MockClock::new(100_000));

    let archival = creator.sign_wasm_module(
        "rover-9",
        WasmModuleKind::EscrowArchival,
        2,
        vehicle_escrow_archival_wasm(),
    );
    let grant = creator.sign_retirement_grant(
        "rover-9",
        archival.blake3_hash,
        Some(buyer.did().to_string()),
        90_000,
        "Creator studio sunset — permanent local rights granted",
    );
    let receipt = creator.sign_ownership_receipt("rover-9", buyer.did(), 50_000);
    let escrow = EscrowBundle {
        archival_module: archival,
        retirement_grant: grant,
    };

    // Missing ownership receipt rejects buyer-bound escrow activation.
    let mut runtime_no_receipt = HybridScriptRuntime::new(
        ScriptRuntimeConfig::default(),
        transport.clone(),
        clock.clone(),
    );
    runtime_no_receipt
        .register_item(make_vehicle_package(&creator, "rover-9"))
        .unwrap();
    assert!(matches!(
        runtime_no_receipt.activate_escrow_bundle("rover-9", Some(escrow.clone())),
        Err(RuntimeError::Identity(
            IdentityError::OwnershipReceiptRequired(_)
        ))
    ));

    // With valid DID ownership receipt, creator retirement notice activates archival WASM.
    let mut pkg = make_vehicle_package(&creator, "rover-9");
    pkg.ownership_receipt = Some(receipt);
    pkg.escrow_bundle = Some(escrow);

    let mut runtime =
        HybridScriptRuntime::new(ScriptRuntimeConfig::default(), transport.clone(), clock);
    runtime.register_item(pkg).unwrap();

    transport.set_retired(true);
    let res = runtime
        .execute_action("rover-9", "steer", &[3])
        .await
        .unwrap();
    assert!(res.executed_locally);
    assert!(matches!(res.mode, ExecutionMode::EscrowArchived { .. }));
    // Archival WASM runs full +10 steering locally -> 3 * 10 = 30.
    assert_eq!(i32::from_le_bytes(res.output.try_into().unwrap()), 30);

    let badge = runtime.health_badge("rover-9").unwrap();
    assert_eq!(badge.status, HealthStatus::EscrowLocal);
    assert_eq!(badge.title, "Offline archive mode");
    assert!(!badge.detail.to_lowercase().contains("did-verified"));
    assert!(!badge.detail.to_lowercase().contains("archival escrow"));
    assert!(badge.visible);
}

#[test]
fn compile_verified_rejects_unsigned_tampered_wrong_item_wrong_kind_and_wrong_did() {
    let creator = DidKeypair::from_secret_bytes([11u8; 32]);
    let attacker = DidKeypair::from_secret_bytes([12u8; 32]);
    let sandbox = LocalWasmSandbox::new(SandboxLimits::default());

    // 1. Unsigned (empty signature)
    let mut unsigned = creator.sign_wasm_module(
        "rover-11",
        WasmModuleKind::LocalFallback,
        1,
        vehicle_fallback_wasm(),
    );
    unsigned.signature.clear();
    assert!(matches!(
        sandbox.compile_verified(
            &unsigned,
            "rover-11",
            creator.did(),
            WasmModuleKind::LocalFallback,
        ),
        Err(SandboxError::VerificationFailed(
            IdentityError::InvalidSignatureLength(0)
        ))
    ));

    // 2. Tampered WASM byte
    let mut tampered = creator.sign_wasm_module(
        "rover-11",
        WasmModuleKind::LocalFallback,
        1,
        vehicle_fallback_wasm(),
    );
    tampered.wasm_bytes[0] ^= 0xff;
    assert!(matches!(
        sandbox.compile_verified(
            &tampered,
            "rover-11",
            creator.did(),
            WasmModuleKind::LocalFallback,
        ),
        Err(SandboxError::VerificationFailed(
            IdentityError::ContentHashMismatch
        ))
    ));

    // 3. Wrong item_id
    let valid = creator.sign_wasm_module(
        "rover-11",
        WasmModuleKind::LocalFallback,
        1,
        vehicle_fallback_wasm(),
    );
    assert!(matches!(
        sandbox.compile_verified(
            &valid,
            "rover-other",
            creator.did(),
            WasmModuleKind::LocalFallback,
        ),
        Err(SandboxError::VerificationFailed(
            IdentityError::ItemIdMismatch { .. }
        ))
    ));

    // 4. Wrong WasmModuleKind
    assert!(matches!(
        sandbox.compile_verified(
            &valid,
            "rover-11",
            creator.did(),
            WasmModuleKind::EscrowArchival,
        ),
        Err(SandboxError::VerificationFailed(
            IdentityError::ModuleKindMismatch { .. }
        ))
    ));

    // 5. Wrong creator DID
    let wrong_did = attacker.sign_wasm_module(
        "rover-11",
        WasmModuleKind::LocalFallback,
        1,
        vehicle_fallback_wasm(),
    );
    assert!(matches!(
        sandbox.compile_verified(
            &wrong_did,
            "rover-11",
            creator.did(),
            WasmModuleKind::LocalFallback,
        ),
        Err(SandboxError::VerificationFailed(
            IdentityError::CreatorDidMismatch { .. }
        ))
    ));

    assert_eq!(sandbox.compile_count(), 0);

    // 6. Valid module compiles once and exposes verified metadata
    let compiled = sandbox
        .compile_verified(
            &valid,
            "rover-11",
            creator.did(),
            WasmModuleKind::LocalFallback,
        )
        .unwrap();
    assert_eq!(sandbox.compile_count(), 1);
    assert_eq!(compiled.item_id(), "rover-11");
    assert_eq!(compiled.creator_did(), creator.did());
    assert_eq!(compiled.kind(), WasmModuleKind::LocalFallback);
    assert_eq!(compiled.blake3_hash(), &valid.blake3_hash);
}

#[test]
fn register_item_and_activate_escrow_reject_invalid_wasm_eagerly() {
    let creator = DidKeypair::from_secret_bytes([13u8; 32]);
    let transport = Arc::new(SimulatedIrohTransport::new());
    let clock = Arc::new(MockClock::new(110_000));
    let mut runtime = HybridScriptRuntime::new(ScriptRuntimeConfig::default(), transport, clock);

    // Fallback WASM modules are never compiled or executed in LocalWasmSandbox during
    // normal registration (LocalWasmSandbox is reserved strictly for verified escrow bundles).
    let bad_fallback = creator.sign_wasm_module(
        "bad-wasm-item",
        WasmModuleKind::LocalFallback,
        1,
        b"not valid wasm bytecode".to_vec(),
    );
    let bad_pkg = InteractiveItemPackage {
        item_id: "bad-wasm-item".to_string(),
        display_name: "Broken Rover".to_string(),
        creator_did: creator.did().to_string(),
        remote_endpoint_id: Some("iroh://creator-node-1".to_string()),
        fallback_module: Some(bad_fallback),
        ownership_receipt: None,
        escrow_bundle: None,
    };
    runtime
        .register_item(bad_pkg)
        .expect("fallback WASM is not compiled into LocalWasmSandbox");
    assert_eq!(runtime.sandbox().compile_count(), 0);

    // Register a valid item, then try activating an escrow bundle with invalid WASM bytecode.
    runtime
        .register_item(make_vehicle_package(&creator, "rover-13"))
        .unwrap();
    let bad_archival = creator.sign_wasm_module(
        "rover-13",
        WasmModuleKind::EscrowArchival,
        2,
        b"corrupt archival wasm".to_vec(),
    );
    let grant = creator.sign_retirement_grant(
        "rover-13",
        bad_archival.blake3_hash,
        None,
        100_000,
        "Creator sunset",
    );
    let bad_escrow = EscrowBundle {
        archival_module: bad_archival,
        retirement_grant: grant,
    };
    assert!(matches!(
        runtime.activate_escrow_bundle("rover-13", Some(bad_escrow)),
        Err(RuntimeError::Sandbox(SandboxError::WasmError(_)))
    ));
    // Mode must remain unchanged when escrow compilation fails.
    assert_eq!(
        runtime.item_mode("rover-13").unwrap(),
        ExecutionMode::RemoteOnline
    );
}

#[test]
fn execute_compiled_matches_execute_verified_and_isolates_ticks() {
    let creator = DidKeypair::from_secret_bytes([14u8; 32]);
    let sandbox = LocalWasmSandbox::new(SandboxLimits::default());

    let signed = creator.sign_wasm_module(
        "rover-14",
        WasmModuleKind::LocalFallback,
        1,
        vehicle_fallback_wasm(),
    );
    let compiled = sandbox
        .compile_verified(
            &signed,
            "rover-14",
            creator.did(),
            WasmModuleKind::LocalFallback,
        )
        .unwrap();

    let mut verified_state = 0i32.to_le_bytes().to_vec();
    let mut compiled_state = 0i32.to_le_bytes().to_vec();
    for delta in [1u8, 2, 3, 255] {
        let input = [b's', b't', b'e', b'e', b'r', b':', delta];
        let v_out = sandbox
            .execute_verified(
                &signed,
                "rover-14",
                creator.did(),
                WasmModuleKind::LocalFallback,
                &input,
                &verified_state,
            )
            .unwrap();
        let c_out = sandbox
            .execute_compiled(&compiled, &input, &compiled_state)
            .unwrap();
        assert_eq!(c_out, v_out);
        verified_state = v_out.new_state;
        compiled_state = c_out.new_state;
    }

    // Verify per-tick store isolation: mutable global and linear memory must reset each tick.
    let stateful_wasm = wat::parse_str(
        r#"
        (module
          (import "env" "host_write_output" (func $write_output (param i32 i32) (result i32)))
          (memory (export "memory") 1)
          (global $counter (mut i32) (i32.const 0))
          (func (export "on_action") (param i32 i32) (result i32)
            (global.set $counter (i32.add (global.get $counter) (i32.const 1)))
            (i32.store (i32.const 0) (i32.add (i32.load (i32.const 0)) (i32.const 1)))
            (i32.store (i32.const 4) (global.get $counter))
            (drop (call $write_output (i32.const 0) (i32.const 8)))
            (i32.const 8)
          )
        )
        "#,
    )
    .unwrap();
    let signed_stateful =
        creator.sign_wasm_module("iso-14", WasmModuleKind::LocalFallback, 1, stateful_wasm);
    let compiled_stateful = sandbox
        .compile_verified(
            &signed_stateful,
            "iso-14",
            creator.did(),
            WasmModuleKind::LocalFallback,
        )
        .unwrap();

    let first = sandbox
        .execute_compiled(&compiled_stateful, b"", b"")
        .unwrap();
    let second = sandbox
        .execute_compiled(&compiled_stateful, b"", b"")
        .unwrap();
    let expected: Vec<u8> = [1i32.to_le_bytes(), 1i32.to_le_bytes()].concat();
    assert_eq!(first.output, expected);
    assert_eq!(second.output, expected);
}

#[test]
fn checkpoint_should_checkpoint_gates_high_frequency_ticks() {
    assert!(!LoroCheckpointStore::should_checkpoint(
        CheckpointReason::HighFrequencyTick
    ));
    assert!(LoroCheckpointStore::should_checkpoint(
        CheckpointReason::ModeTransition
    ));
    assert!(LoroCheckpointStore::should_checkpoint(
        CheckpointReason::SessionEscalation
    ));
    assert!(LoroCheckpointStore::should_checkpoint(
        CheckpointReason::SpatialCellHandoff
    ));
    assert!(LoroCheckpointStore::should_checkpoint(
        CheckpointReason::ReconciliationCommit
    ));
    assert!(LoroCheckpointStore::should_checkpoint(
        CheckpointReason::SafeMilestone
    ));

    let mut store = LoroCheckpointStore::new(CheckpointPolicy::default());
    let cp = ItemCheckpoint::new("rover-cp", 1, vec![1, 2, 3, 4], "local_fallback", None, 100);
    assert!(!store
        .maybe_save_checkpoint(&cp, CheckpointReason::HighFrequencyTick)
        .unwrap());
    assert_eq!(store.total_writes(), 0);
}

#[tokio::test]
async fn hybrid_runtime_compiles_fallback_and_escrow_modules_once_across_repeated_ticks() {
    let creator = DidKeypair::from_secret_bytes([15u8; 32]);
    let buyer = DidKeypair::from_secret_bytes([16u8; 32]);
    let transport = Arc::new(SimulatedIrohTransport::new());
    let clock = Arc::new(MockClock::new(120_000));

    let archival = creator.sign_wasm_module(
        "rover-cache",
        WasmModuleKind::EscrowArchival,
        2,
        vehicle_escrow_archival_wasm(),
    );
    let grant = creator.sign_retirement_grant(
        "rover-cache",
        archival.blake3_hash,
        Some(buyer.did().to_string()),
        100_000,
        "Creator retired",
    );
    let receipt = creator.sign_ownership_receipt("rover-cache", buyer.did(), 50_000);

    let mut pkg = make_vehicle_package(&creator, "rover-cache");
    pkg.ownership_receipt = Some(receipt);
    pkg.escrow_bundle = Some(EscrowBundle {
        archival_module: archival,
        retirement_grant: grant,
    });

    let mut runtime = HybridScriptRuntime::new(
        ScriptRuntimeConfig::default(),
        transport.clone(),
        clock.clone(),
    );
    // Registering an item does not compile any local WASM until creator-retired escrow is activated.
    runtime.register_item(pkg).unwrap();
    assert_eq!(runtime.sandbox().compile_count(), 0);

    // Run 30 ticks in temporary LocalFallback mode: LocalWasmSandbox is never invoked.
    transport.set_online(false);
    for _tick in 1..=30 {
        clock.advance_ms(16);
        let res = runtime
            .execute_action("rover-cache", "steer", &[1])
            .await
            .unwrap();
        assert!(res.executed_locally);
    }
    assert_eq!(runtime.sandbox().compile_count(), 0);
    assert_eq!(runtime.checkpoint_store().total_writes(), 1);

    // Activate verified creator-retired escrow bundle: archival module compiles once, then never again.
    runtime.activate_escrow_bundle("rover-cache", None).unwrap();
    assert_eq!(runtime.sandbox().compile_count(), 1);

    for tick in 1..=30 {
        clock.advance_ms(16);
        let res = runtime
            .execute_action("rover-cache", "steer", &[1])
            .await
            .unwrap();
        assert!(res.executed_locally);
        assert!(matches!(res.mode, ExecutionMode::EscrowArchived { .. }));
        assert_eq!(
            i32::from_le_bytes(res.output.try_into().unwrap()),
            tick * 10
        );
    }
    assert_eq!(runtime.sandbox().compile_count(), 1);
}

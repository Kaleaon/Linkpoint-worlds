//! Asynchronous remote WASM RPC client with per-item rate limiting, outbound
//! batching, simulated RTT transport, and `OfflineLocal` circuit breaker.

use std::collections::{HashMap, VecDeque};

use crate::abi::{
    AsyncWasmResponse, AsyncWasmRpcEnvelope, ItemDegradationMode, WasmAuthDecision, WasmRpcKind,
    MAX_REMOTE_WASM_HZ,
};
use crate::manifest::RemoteWasmEndpoint;
use crate::prediction::PendingAuthoritativeEvent;

/// A coalesced outbound batch of low-frequency RPCs sent as a single request to
/// the creator's remote WASM node.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcBatch {
    pub batch_id: u64,
    pub item_id: u64,
    pub sent_at_ms: u64,
    pub envelopes: Vec<AsyncWasmRpcEnvelope>,
}

/// Metadata tracked for each in-flight RPC so rollback knows what action was
/// rejected/overridden.
#[derive(Debug, Clone, Copy)]
pub struct InFlightRpc {
    pub envelope: AsyncWasmRpcEnvelope,
    pub sent_at_ms: u64,
}

/// Per-item asynchronous RPC scheduler enforcing `max_rpc_hz <= 2.0` Hz,
/// outbound batching, background heartbeat <= 1–2 Hz, and offline degradation.
#[derive(Debug)]
pub struct AsyncWasmClient {
    pub item_id: u64,
    heartbeat_interval_ms: u64,
    min_rpc_interval_ms: u64,
    batch_window_ms: u64,
    rpc_timeout_ms: u64,
    next_request_id: u64,
    next_batch_id: u64,
    last_heartbeat_ms: u64,
    last_flush_ms: u64,
    pending_events: Vec<AsyncWasmRpcEnvelope>,
    in_flight: HashMap<u64, InFlightRpc>,
    pub mode: ItemDegradationMode,
    consecutive_timeouts: u32,
    pub total_batches_sent: u64,
    pub total_envelopes_sent: u64,
    pub total_responses_received: u64,
    pub total_dropped_offline: u64,
}

impl AsyncWasmClient {
    pub fn new(item_id: u64, endpoint: &RemoteWasmEndpoint) -> Self {
        let clamped_hb = endpoint.heartbeat_hz.clamp(0.1, MAX_REMOTE_WASM_HZ);
        let clamped_max_rpc = endpoint.max_rpc_hz.clamp(0.1, MAX_REMOTE_WASM_HZ);
        let heartbeat_interval_ms = (1000.0 / clamped_hb).ceil() as u64;
        let min_rpc_interval_ms = (1000.0 / clamped_max_rpc).ceil() as u64;
        let batch_window_ms = (endpoint.batch_window_ms as u64).max(min_rpc_interval_ms);

        Self {
            item_id,
            heartbeat_interval_ms,
            min_rpc_interval_ms,
            batch_window_ms,
            rpc_timeout_ms: (endpoint.rpc_timeout_ms as u64).max(250),
            next_request_id: 1,
            next_batch_id: 1,
            last_heartbeat_ms: 0,
            last_flush_ms: 0,
            pending_events: Vec::new(),
            in_flight: HashMap::new(),
            mode: ItemDegradationMode::Online,
            consecutive_timeouts: 0,
            total_batches_sent: 0,
            total_envelopes_sent: 0,
            total_responses_received: 0,
            total_dropped_offline: 0,
        }
    }

    /// Queue a low-frequency state transition for asynchronous batching.
    /// Never blocks the caller.
    pub fn enqueue_event(&mut self, ev: PendingAuthoritativeEvent) -> bool {
        if self.mode == ItemDegradationMode::OfflineLocal && ev.kind.is_commerce_or_progression() {
            self.total_dropped_offline += 1;
            return false;
        }
        let req_id = self.next_request_id;
        self.next_request_id += 1;
        self.pending_events.push(AsyncWasmRpcEnvelope {
            request_id: req_id,
            item_id: self.item_id,
            origin_tick: ev.origin_tick,
            kind: ev.kind as u32,
            payload_u32: ev.payload_u32,
            payload_f32: ev.payload_f32,
            _pad0: 0,
        });
        true
    }

    /// Non-blocking poll invoked at the end of a tick to:
    /// 1. Detect creator-node RPC timeouts and trip `OfflineLocal`.
    /// 2. Schedule background ownership heartbeat (<= 1–2 Hz).
    /// 3. Flush a coalesced `RpcBatch` respecting the per-item rate cap.
    pub fn poll_outbound(&mut self, now_ms: u64, current_tick: u64) -> Option<RpcBatch> {
        // 1. Timeout check on in-flight requests.
        let timed_out: Vec<u64> = self
            .in_flight
            .iter()
            .filter(|(_, req)| now_ms.saturating_sub(req.sent_at_ms) >= self.rpc_timeout_ms)
            .map(|(id, _)| *id)
            .collect();

        if !timed_out.is_empty() {
            for id in timed_out {
                self.in_flight.remove(&id);
            }
            self.consecutive_timeouts += 1;
            if self.consecutive_timeouts >= 1 {
                self.mode = ItemDegradationMode::OfflineLocal;
                // Drop queued commerce/progression mutations while offline.
                self.pending_events.retain(|env| {
                    let keep = WasmRpcKind::from_u32(env.kind)
                        .map(|k| !k.is_commerce_or_progression())
                        .unwrap_or(false);
                    if !keep {
                        self.total_dropped_offline += 1;
                    }
                    keep
                });
            }
        }

        // 2. Background heartbeat (also acts as low-frequency reconnect probe in OfflineLocal).
        let heartbeat_due = self.last_heartbeat_ms == 0
            || now_ms.saturating_sub(self.last_heartbeat_ms) >= self.heartbeat_interval_ms;

        if heartbeat_due && self.pending_events.is_empty() {
            let req_id = self.next_request_id;
            self.next_request_id += 1;
            self.pending_events.push(AsyncWasmRpcEnvelope {
                request_id: req_id,
                item_id: self.item_id,
                origin_tick: current_tick,
                kind: WasmRpcKind::HeartbeatOwnership as u32,
                payload_u32: 0,
                payload_f32: 0.0,
                _pad0: 0,
            });
            self.last_heartbeat_ms = now_ms;
        }

        // 3. Enforce per-item rate limit and batch coalescing window.
        if self.pending_events.is_empty() {
            return None;
        }
        let elapsed_since_flush = now_ms.saturating_sub(self.last_flush_ms);
        let can_flush = self.last_flush_ms == 0
            || (elapsed_since_flush >= self.min_rpc_interval_ms
                && elapsed_since_flush >= self.batch_window_ms);
        if !can_flush {
            return None;
        }

        let envelopes = std::mem::take(&mut self.pending_events);
        for env in &envelopes {
            self.in_flight.insert(
                env.request_id,
                InFlightRpc {
                    envelope: *env,
                    sent_at_ms: now_ms,
                },
            );
        }
        let batch = RpcBatch {
            batch_id: self.next_batch_id,
            item_id: self.item_id,
            sent_at_ms: now_ms,
            envelopes,
        };
        self.next_batch_id += 1;
        self.last_flush_ms = now_ms;
        self.last_heartbeat_ms = now_ms;
        self.total_batches_sent += 1;
        self.total_envelopes_sent += batch.envelopes.len() as u64;
        Some(batch)
    }

    /// Process an inbound asynchronous response from the creator WASM node.
    /// Returns `(response, original_kind, original_payload_u32)` if matched.
    pub fn on_response(
        &mut self,
        resp: AsyncWasmResponse,
    ) -> Option<(AsyncWasmResponse, WasmRpcKind, u32)> {
        self.consecutive_timeouts = 0;
        self.mode = ItemDegradationMode::Online;
        self.total_responses_received += 1;
        let orig = self.in_flight.remove(&resp.request_id)?;
        let kind = WasmRpcKind::from_u32(orig.envelope.kind)?;
        Some((resp, kind, orig.envelope.payload_u32))
    }
}

/// Policy callback for the simulated creator WASM node.
#[derive(Debug, Clone, Copy)]
pub enum CreatorNodePolicy {
    ApproveAll,
    RejectBoost { authoritative_fuel: f32 },
    RejectCurrencySpend { authoritative_balance: u32 },
    OverrideCooldown { slot: u32, cooldown_secs: f32 },
}

/// Deterministic simulated asynchronous creator WASM node with configurable RTT
/// (40 ms regional, 120 ms cross-continent, 220 ms intercontinental) and outage
/// injection.
#[derive(Debug)]
pub struct SimulatedCreatorNode {
    pub rtt_ms: u64,
    pub reachable: bool,
    pub policy: CreatorNodePolicy,
    queue: VecDeque<(u64, AsyncWasmResponse)>,
    pub total_requests_received: u64,
    pub total_envelopes_processed: u64,
}

impl SimulatedCreatorNode {
    pub fn new(rtt_ms: u64, policy: CreatorNodePolicy) -> Self {
        Self {
            rtt_ms,
            reachable: true,
            policy,
            queue: VecDeque::new(),
            total_requests_received: 0,
            total_envelopes_processed: 0,
        }
    }

    /// Submit a batched RPC over the simulated reliable async stream.
    /// If `reachable == false`, the creator node drops/ignores the request,
    /// triggering client timeout & `OfflineLocal` degradation.
    pub fn submit_batch(&mut self, batch: RpcBatch) {
        if !self.reachable {
            return;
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
                    (
                        CreatorNodePolicy::OverrideCooldown {
                            slot,
                            cooldown_secs,
                        },
                        Some(WasmRpcKind::AuthorizeDrop),
                    ) => (
                        WasmAuthDecision::Override as u32,
                        slot,
                        cooldown_secs,
                        200,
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
    }

    /// Drain all responses whose simulated RTT has elapsed by `now_ms`.
    pub fn drain_ready(&mut self, now_ms: u64) -> Vec<AsyncWasmResponse> {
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
}

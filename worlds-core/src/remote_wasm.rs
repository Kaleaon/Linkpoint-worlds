//! Asynchronous remote WASM RPC client with per-item rate limiting (`<= 2.0 Hz`),
//! outbound batching, timeout detection, and structured [`BlockedActionNotice`]
//! emission (zero silent drops).

use std::collections::HashMap;

use crate::abi::{
    AsyncWasmResponse, AsyncWasmRpcEnvelope, ItemDegradationMode, WasmRpcKind, MAX_REMOTE_WASM_HZ,
};
use crate::health::{BlockedActionKind, BlockedActionNotice};
use crate::manifest::RemoteWasmEndpoint;
use crate::prediction::PendingAuthoritativeEvent;

/// A coalesced outbound batch of low-frequency RPCs sent as a single request to
/// the creator's remote WASM node over framed `MSG_SCRIPT_RPC`.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcBatch {
    pub batch_id: u64,
    pub item_id: u64,
    pub sent_at_ms: u64,
    pub envelopes: Vec<AsyncWasmRpcEnvelope>,
}

/// Metadata tracked for each in-flight RPC so rollback knows what action was
/// rejected/overridden and RTT can be measured on response.
#[derive(Debug, Clone, Copy)]
pub struct InFlightRpc {
    pub envelope: AsyncWasmRpcEnvelope,
    pub sent_at_ms: u64,
}

/// Outcome of polling the outbound RPC queue on a tick.
#[derive(Debug, Default)]
pub struct OutboundPollResult {
    pub batch: Option<RpcBatch>,
    pub timed_out_count: usize,
    pub newly_blocked_notices: Vec<BlockedActionNotice>,
}

/// Per-item asynchronous RPC scheduler enforcing `max_rpc_hz <= 2.0` Hz,
/// outbound batching, background heartbeat `<= 1–2` Hz, offline degradation,
/// and explicit user-facing [`BlockedActionNotice`] reporting.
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
    blocked_notices: Vec<BlockedActionNotice>,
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
            blocked_notices: Vec::new(),
            mode: ItemDegradationMode::Online,
            consecutive_timeouts: 0,
            total_batches_sent: 0,
            total_envelopes_sent: 0,
            total_responses_received: 0,
            total_dropped_offline: 0,
        }
    }

    pub fn rpc_timeout_ms(&self) -> u64 {
        self.rpc_timeout_ms
    }

    pub fn set_rpc_timeout_ms(&mut self, timeout_ms: u64) {
        self.rpc_timeout_ms = timeout_ms.max(50);
    }

    /// Returns the age in milliseconds of the oldest currently in-flight RPC,
    /// or `None` if no RPC is currently awaiting a response.
    pub fn oldest_in_flight_age_ms(&self, now_ms: u64) -> Option<u64> {
        self.in_flight
            .values()
            .map(|req| now_ms.saturating_sub(req.sent_at_ms))
            .max()
    }

    /// Returns all accumulated [`BlockedActionNotice`] events and clears the internal buffer.
    pub fn drain_blocked_notices(&mut self) -> Vec<BlockedActionNotice> {
        std::mem::take(&mut self.blocked_notices)
    }

    /// Records a blocked commerce/progression action notice directly (e.g. when
    /// blocked in `LocalPredictor` while already in `OfflineLocal` mode).
    pub fn record_blocked_action(&mut self, origin_tick: u64, kind: BlockedActionKind) {
        self.total_dropped_offline += 1;
        self.blocked_notices.push(BlockedActionNotice::offline(
            self.item_id,
            origin_tick,
            kind,
        ));
    }

    /// Queues an immediate ownership heartbeat probe for manual retry or
    /// scheduled backoff reconnection (still respecting the `<= 2.0 Hz` rate cap
    /// unless forced by manual retry).
    pub fn queue_reconnect_probe(&mut self, current_tick: u64, force_immediate: bool) {
        let already_queued = self
            .pending_events
            .iter()
            .any(|e| e.kind == WasmRpcKind::HeartbeatOwnership as u32);
        if !already_queued {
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
        }
        if force_immediate {
            self.last_flush_ms = 0;
            self.last_heartbeat_ms = 0;
        }
    }

    /// Queue a low-frequency state transition for asynchronous batching.
    /// Never blocks the caller.
    ///
    /// When offline, commerce and progression mutations are blocked and emit a
    /// structured [`BlockedActionNotice`] instead of being silently dropped.
    pub fn enqueue_event(
        &mut self,
        ev: PendingAuthoritativeEvent,
    ) -> Result<(), BlockedActionNotice> {
        if self.mode == ItemDegradationMode::OfflineLocal {
            if let Some(action_kind) = ev.kind.to_blocked_action_kind() {
                self.total_dropped_offline += 1;
                let notice =
                    BlockedActionNotice::offline(self.item_id, ev.origin_tick, action_kind);
                self.blocked_notices.push(notice.clone());
                return Err(notice);
            }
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
        Ok(())
    }

    /// Non-blocking poll invoked at the end of a tick to:
    /// 1. Detect creator-node RPC timeouts, trip `OfflineLocal`, and emit
    ///    [`BlockedActionNotice`]s for any timed-out or queued commerce/progression events.
    /// 2. Schedule background ownership heartbeat (`<= 1–2 Hz`) when online, or
    ///    when `allow_heartbeat_probe` is true while offline.
    /// 3. Flush a coalesced `RpcBatch` respecting the per-item `<= 2.0 Hz` rate cap.
    pub fn poll_outbound_detailed(
        &mut self,
        now_ms: u64,
        current_tick: u64,
        allow_heartbeat_probe: bool,
    ) -> OutboundPollResult {
        let mut result = OutboundPollResult::default();

        // 1. Timeout check on in-flight requests.
        let timed_out_ids: Vec<u64> = self
            .in_flight
            .iter()
            .filter(|(_, req)| now_ms.saturating_sub(req.sent_at_ms) >= self.rpc_timeout_ms)
            .map(|(id, _)| *id)
            .collect();

        if !timed_out_ids.is_empty() {
            result.timed_out_count = timed_out_ids.len();
            for id in timed_out_ids {
                if let Some(req) = self.in_flight.remove(&id) {
                    if let Some(action_kind) = WasmRpcKind::from_u32(req.envelope.kind)
                        .and_then(WasmRpcKind::to_blocked_action_kind)
                    {
                        self.total_dropped_offline += 1;
                        let notice = BlockedActionNotice::offline(
                            self.item_id,
                            req.envelope.origin_tick,
                            action_kind,
                        );
                        self.blocked_notices.push(notice.clone());
                        result.newly_blocked_notices.push(notice);
                    }
                }
            }
            self.consecutive_timeouts += 1;
            if self.consecutive_timeouts >= 1 {
                self.mode = ItemDegradationMode::OfflineLocal;
                // Block queued commerce/progression mutations while offline and emit notices.
                let mut kept = Vec::with_capacity(self.pending_events.len());
                for env in self.pending_events.drain(..) {
                    if let Some(action_kind) = WasmRpcKind::from_u32(env.kind)
                        .and_then(WasmRpcKind::to_blocked_action_kind)
                    {
                        self.total_dropped_offline += 1;
                        let notice = BlockedActionNotice::offline(
                            self.item_id,
                            env.origin_tick,
                            action_kind,
                        );
                        self.blocked_notices.push(notice.clone());
                        result.newly_blocked_notices.push(notice);
                    } else if WasmRpcKind::from_u32(env.kind).is_some() {
                        kept.push(env);
                    }
                }
                self.pending_events = kept;
            }
        }

        // 2. Background heartbeat (online) or reconnect probe (offline when backoff permits).
        let heartbeat_due = self.last_heartbeat_ms == 0
            || now_ms.saturating_sub(self.last_heartbeat_ms) >= self.heartbeat_interval_ms;

        if allow_heartbeat_probe && heartbeat_due && self.pending_events.is_empty() {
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
            return result;
        }
        let elapsed_since_flush = now_ms.saturating_sub(self.last_flush_ms);
        let can_flush = self.last_flush_ms == 0
            || (elapsed_since_flush >= self.min_rpc_interval_ms
                && elapsed_since_flush >= self.batch_window_ms);
        if !can_flush {
            return result;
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
        result.batch = Some(batch);
        result
    }

    /// Convenience wrapper over [`Self::poll_outbound_detailed`] returning any flushed `RpcBatch`.
    pub fn poll_outbound(&mut self, now_ms: u64, current_tick: u64) -> Option<RpcBatch> {
        self.poll_outbound_detailed(now_ms, current_tick, true)
            .batch
    }

    /// Process an inbound asynchronous response from the creator WASM node.
    /// Returns `(response, original_kind, original_payload_u32, measured_rtt_ms)` if matched.
    pub fn on_response(
        &mut self,
        resp: AsyncWasmResponse,
        now_ms: u64,
    ) -> Option<(AsyncWasmResponse, WasmRpcKind, u32, u64)> {
        self.consecutive_timeouts = 0;
        self.mode = ItemDegradationMode::Online;
        self.total_responses_received += 1;
        let orig = self.in_flight.remove(&resp.request_id)?;
        let kind = WasmRpcKind::from_u32(orig.envelope.kind)?;
        let rtt_ms = now_ms.saturating_sub(orig.sent_at_ms);
        Some((resp, kind, orig.envelope.payload_u32, rtt_ms))
    }
}

/// Test-only simulated creator node helper (never compiled into production builds).
#[cfg(test)]
pub mod test_support {
    use std::collections::VecDeque;

    use crate::abi::{AsyncWasmResponse, WasmAuthDecision, WasmRpcKind};
    use crate::protocol::{CreatorRpcTransport, ProtocolError, ScriptRpcMessage, WireFrame};

    use super::RpcBatch;

    /// Policy callback for the simulated creator WASM node.
    #[derive(Debug, Clone, Copy)]
    pub enum CreatorNodePolicy {
        ApproveAll,
        RejectBoost { authoritative_fuel: f32 },
        RejectCurrencySpend { authoritative_balance: u32 },
        OverrideCooldown { slot: u32, cooldown_secs: f32 },
    }

    /// Deterministic simulated asynchronous creator WASM node for unit tests.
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

        fn process_batch(&mut self, batch: RpcBatch) -> Vec<AsyncWasmResponse> {
            self.total_requests_received += 1;
            let mut responses = Vec::with_capacity(batch.envelopes.len());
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
                        ) => (WasmAuthDecision::Override as u32, slot, cooldown_secs, 200),
                        _ => (WasmAuthDecision::Approved as u32, 0, 0.0, 0),
                    };

                responses.push(AsyncWasmResponse {
                    request_id: env.request_id,
                    item_id: env.item_id,
                    origin_tick: env.origin_tick,
                    decision,
                    override_flags,
                    authoritative_f32,
                    reason_code,
                });
            }
            responses
        }
    }

    impl CreatorRpcTransport for SimulatedCreatorNode {
        fn submit_batch(
            &mut self,
            _endpoint_id: &str,
            batch: RpcBatch,
        ) -> Result<(), ProtocolError> {
            if !self.reachable {
                return Ok(());
            }
            let deliver_at_ms = batch.sent_at_ms + self.rtt_ms;
            for resp in self.process_batch(batch) {
                self.queue.push_back((deliver_at_ms, resp));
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::RemoteWasmEndpoint;

    #[test]
    fn offline_enqueue_and_timeout_emit_blocked_action_notices_instead_of_silent_drops() {
        let mut endpoint = RemoteWasmEndpoint::default_for("iroh:creator-1", [1u8; 32]);
        endpoint.rpc_timeout_ms = 500;
        let mut client = AsyncWasmClient::new(42, &endpoint);

        // Enqueue a SpendCurrency event while online and flush it.
        assert!(client
            .enqueue_event(PendingAuthoritativeEvent {
                origin_tick: 10,
                kind: WasmRpcKind::SpendCurrency,
                payload_u32: 25,
                payload_f32: 1.0,
            })
            .is_ok());
        let batch = client.poll_outbound(1_000, 10).expect("batch flushed");
        assert_eq!(batch.envelopes.len(), 1);

        // Queue another Boost event while the first is in flight.
        assert!(client
            .enqueue_event(PendingAuthoritativeEvent {
                origin_tick: 20,
                kind: WasmRpcKind::UnlockBoost,
                payload_u32: 1,
                payload_f32: 0.016,
            })
            .is_ok());

        // Advance past rpc_timeout_ms without a response -> transitions to OfflineLocal
        // and emits BlockedActionNotice for BOTH the timed-out SpendCurrency and queued UnlockBoost.
        let poll = client.poll_outbound_detailed(1_500, 40, false);
        assert_eq!(client.mode, ItemDegradationMode::OfflineLocal);
        assert_eq!(poll.timed_out_count, 1);
        assert_eq!(poll.newly_blocked_notices.len(), 2);

        let notices = client.drain_blocked_notices();
        assert_eq!(notices.len(), 2);
        assert!(notices
            .iter()
            .any(|n| n.action_kind == BlockedActionKind::SpendCurrency && n.origin_tick == 10));
        assert!(notices
            .iter()
            .any(|n| n.action_kind == BlockedActionKind::UnlockBoost && n.origin_tick == 20));
        assert!(notices
            .iter()
            .all(|n| n.message.to_lowercase().contains("not charged") && n.can_manual_retry));

        // Enqueueing another purchase while offline returns Err(BlockedActionNotice) and queues it.
        let err_notice = client
            .enqueue_event(PendingAuthoritativeEvent {
                origin_tick: 50,
                kind: WasmRpcKind::SpendCurrency,
                payload_u32: 10,
                payload_f32: 1.0,
            })
            .expect_err("offline spend must be blocked with notice");
        assert_eq!(err_notice.action_kind, BlockedActionKind::SpendCurrency);
        assert_eq!(client.drain_blocked_notices(), vec![err_notice]);
    }
}

//! `worlds-core`: Linkpoint Worlds core runtime for engine-agnostic manifold
//! locomotion/camera math, Loro CRDT schema, direct QUIC stream sync with
//! iroh-gossip, local 30–60 Hz deterministic prediction, spherical manifold
//! kinematics, unreliable QUIC datagram transform reconciliation, and
//! asynchronous rate-limited remote WASM RPCs.

pub mod controller;
pub mod crdt;
pub mod math;
pub mod swarm;
pub mod sync;

pub use controller::{
    CameraMode, CameraPose, CastHit, ControllerConfig, ControllerInput, LocomotionMode, ManifoldUp,
    MoveStance, NoPhysics, PhysicsQuery, SphericalController,
};
pub use crdt::WorldCrdt;
pub use math::{Quat, Vec2, Vec3};
pub use swarm::{
    start_planet_swarm, AvatarFrame, SwarmHandle, SwarmMetrics, SwarmRole, DEPRECATED_MSG_SYNC_REQ,
    MSG_AVATAR_POS, MSG_CRDT_DIFF, PLANET_TOPIC,
};
pub use sync::{
    fetch_sync_from_peer, read_framed, sync_with_fallback, write_framed, SyncConfig, SyncMetrics,
    SyncProtocolHandler, SyncResult, SYNC_ALPN,
};

pub mod abi;
pub mod datagram;
pub mod manifest;
pub mod manifold;
pub mod prediction;
pub mod remote_wasm;

use abi::{LocalSimSnapshot, LocalTickInput};
use datagram::{sender_key_hash, ItemTransformDatagram, WorldHostReconciler};
use manifest::{ItemManifest, ManifestError, ProvenanceVerifier};
use manifold::SphereManifold;
use prediction::LocalPredictor;
use remote_wasm::{AsyncWasmClient, SimulatedCreatorNode};

/// End-to-end runtime binding a verified two-layer `ItemManifest` to its
/// local 30–60 Hz predictor and asynchronous remote WASM RPC client.
#[derive(Debug)]
pub struct InteractiveItemRuntime {
    pub manifest: ItemManifest,
    pub sender_hash: u64,
    pub predictor: LocalPredictor,
    pub wasm_client: AsyncWasmClient,
}

impl InteractiveItemRuntime {
    /// Validate Signed Provenance, Federated Licensing, and rate-cap guardrails
    /// before instantiating the local predictor and async RPC client.
    pub fn load<V: ProvenanceVerifier>(
        manifest: ItemManifest,
        verifier: &V,
        active_buyer_key: &[u8; 32],
        now_unix_ms: u64,
        manifold: SphereManifold,
        initial_currency: u32,
    ) -> Result<Self, ManifestError> {
        manifest.validate(verifier, active_buyer_key, now_unix_ms)?;

        let predictor = LocalPredictor::new(
            manifest.item_id,
            manifest.local_behavior.kind,
            manifold,
            manifest.local_behavior.vehicle,
            manifest.local_behavior.hud,
            initial_currency,
        );
        let wasm_client = AsyncWasmClient::new(manifest.item_id, &manifest.remote_wasm);
        let sender_hash = sender_key_hash(active_buyer_key);

        Ok(Self {
            manifest,
            sender_hash,
            predictor,
            wasm_client,
        })
    }

    /// Execute a single non-blocking 30–60 Hz client tick:
    /// 1. Drain any ready async remote WASM responses (never blocks).
    /// 2. If any response rejected/overrode prediction, deterministically roll
    ///    back, smooth visually, and flag host reconciliation.
    /// 3. Step local 30–60 Hz vehicle kinematics & HUD visuals.
    /// 4. Emit an unreliable QUIC transform datagram to the world host.
    /// 5. Enqueue low-frequency events onto the rate-limited/batched async
    ///    remote WASM stream.
    pub fn tick(
        &mut self,
        input: LocalTickInput,
        now_ms: u64,
        host: &mut WorldHostReconciler,
        creator_node: &mut SimulatedCreatorNode,
    ) -> (LocalSimSnapshot, ItemTransformDatagram) {
        // 1. Non-blocking drain of arrived async remote WASM responses.
        let mut rolled_back = false;
        for resp in creator_node.drain_ready(now_ms) {
            if let Some((r, kind, payload_u32)) = self.wasm_client.on_response(resp) {
                if self.predictor.apply_async_response(r, kind, payload_u32) {
                    rolled_back = true;
                }
            }
        }

        // Sync degradation mode from circuit breaker into local predictor.
        self.predictor.set_mode(self.wasm_client.mode);

        // 2. Execute deterministic local 30–60 Hz tick (zero network blocking).
        let (mut snap, events) = self.predictor.step(input);
        if rolled_back {
            snap.flags |= abi::FLAG_ROLLBACK_CORRECTION;
        }

        // 3. Reconcile transform with active world host over unreliable QUIC datagram.
        let dgram = self.predictor.build_datagram(self.sender_hash, rolled_back);
        let encoded = dgram.encode();
        let _ = host.ingest_datagram(self.sender_hash, &encoded);

        // 4. Queue low-frequency events and poll rate-limited/batched async RPC flush.
        for ev in events {
            self.wasm_client.enqueue_event(ev);
        }
        if let Some(batch) = self.wasm_client.poll_outbound(now_ms, input.tick) {
            creator_node.submit_batch(batch);
        }

        // Re-sync mode in case poll_outbound detected a timeout on this tick.
        if self.wasm_client.mode != self.predictor.mode {
            self.predictor.set_mode(self.wasm_client.mode);
            snap = self.predictor.snapshot(rolled_back);
        }

        (snap, dgram)
    }
}

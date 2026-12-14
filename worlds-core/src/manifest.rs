//! Two-layer interactive item manifest with Signed Provenance and Federated
//! Licensing verification.
//!
//! Layer 1 (`LocalBehaviorDescriptor`): Signed deterministic parameters for
//! 30–60 Hz vehicle kinematics, manifold gravity alignment, and combat HUD
//! visual state.
//!
//! Layer 2 (`RemoteWasmEndpoint`): Low-frequency asynchronous creator WASM
//! endpoint, rate-limit policy (<= 2 Hz), batching window, and offline
//! degradation policy.

use crate::abi::{
    HudStateDescriptor, VehicleKinematicParams, WasmRpcKind, MAX_LOCAL_TICK_HZ, MAX_REMOTE_WASM_HZ,
    MIN_LOCAL_TICK_HZ,
};

/// Behavior category executed locally on the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalBehaviorKind {
    Vehicle,
    CombatHud,
    InteractiveGear,
}

/// Target deterministic physics module declared by the manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhysicsModule {
    AnalyticManifold,
    Jolt,
    Rapier,
}

/// Layer 1: Deterministic local behavior descriptor.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalBehaviorDescriptor {
    pub kind: LocalBehaviorKind,
    pub tick_rate_hz: u32,
    pub physics_module: PhysicsModule,
    pub vehicle: VehicleKinematicParams,
    pub hud: HudStateDescriptor,
}

/// Offline fallback policy enforced when the remote creator node is unreachable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OfflinePolicy {
    pub allow_basic_physics: bool,
    pub allow_local_hud_visuals: bool,
    pub lock_commerce_mutations: bool,
    pub lock_progression_mutations: bool,
}

impl Default for OfflinePolicy {
    fn default() -> Self {
        Self {
            allow_basic_physics: true,
            allow_local_hud_visuals: true,
            lock_commerce_mutations: true,
            lock_progression_mutations: true,
        }
    }
}

/// Layer 2: Asynchronous remote WASM endpoint configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteWasmEndpoint {
    pub endpoint_id: String,
    pub module_hash: [u8; 32],
    /// Background ownership/state heartbeat rate (Hz). Hard cap: <= 2.0 Hz.
    pub heartbeat_hz: f32,
    /// Maximum outbound RPC rate per active item instance (Hz). Hard cap: <= 2.0 Hz.
    pub max_rpc_hz: f32,
    /// Outbound RPC batch coalescing window in milliseconds.
    pub batch_window_ms: u32,
    /// Timeout before marking the creator node unreachable and degrading offline.
    pub rpc_timeout_ms: u32,
    pub allowed_methods: Vec<WasmRpcKind>,
    pub offline_policy: OfflinePolicy,
}

impl RemoteWasmEndpoint {
    pub fn default_for(endpoint_id: impl Into<String>, module_hash: [u8; 32]) -> Self {
        Self {
            endpoint_id: endpoint_id.into(),
            module_hash,
            heartbeat_hz: 1.0,
            max_rpc_hz: 1.5,
            batch_window_ms: 500,
            rpc_timeout_ms: 2000,
            allowed_methods: vec![
                WasmRpcKind::HeartbeatOwnership,
                WasmRpcKind::ConsumeFuel,
                WasmRpcKind::UnlockBoost,
                WasmRpcKind::AuthorizeDrop,
                WasmRpcKind::SpendCurrency,
                WasmRpcKind::OverrideCooldown,
            ],
            offline_policy: OfflinePolicy::default(),
        }
    }
}

/// Federated license receipt binding an item purchase to a buyer's Ed25519 key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseReceipt {
    pub item_id: u64,
    pub creator_key: [u8; 32],
    pub buyer_key: [u8; 32],
    /// 0 means perpetual (no expiration).
    pub expires_at_unix_ms: u64,
    pub revoked: bool,
    pub receipt_signature: [u8; 32],
}

/// Complete two-layer interactive UGC item manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemManifest {
    pub manifest_version: u32,
    pub item_id: u64,
    pub content_hash: [u8; 32],
    pub creator_key: [u8; 32],
    pub provenance_signature: [u8; 32],
    pub license_receipt: LicenseReceipt,
    pub local_behavior: LocalBehaviorDescriptor,
    pub remote_wasm: RemoteWasmEndpoint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    UnsupportedVersion(u32),
    InvalidTickRate(u32),
    HeartbeatRateExceedsCap,
    MaxRpcRateExceedsCap,
    InvalidProvenanceSignature,
    LicenseCreatorMismatch,
    LicenseItemMismatch,
    LicenseBuyerMismatch,
    LicenseRevoked,
    LicenseExpired,
    InvalidLicenseSignature,
    OfflinePolicyMustLockCommerce,
}

impl ItemManifest {
    /// Deterministic canonical byte encoding of the manifest payload covered by
    /// `provenance_signature`.
    pub fn canonical_provenance_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(256);
        out.extend_from_slice(&self.manifest_version.to_le_bytes());
        out.extend_from_slice(&self.item_id.to_le_bytes());
        out.extend_from_slice(&self.content_hash);
        out.extend_from_slice(&self.creator_key);
        out.push(match self.local_behavior.kind {
            LocalBehaviorKind::Vehicle => 1,
            LocalBehaviorKind::CombatHud => 2,
            LocalBehaviorKind::InteractiveGear => 3,
        });
        out.extend_from_slice(&self.local_behavior.tick_rate_hz.to_le_bytes());
        let v = &self.local_behavior.vehicle;
        for f in [
            v.max_speed_mps,
            v.acceleration_mps2,
            v.brake_decel_mps2,
            v.turn_rate_rad_per_sec,
            v.boost_multiplier,
            v.fuel_capacity,
            v.fuel_burn_per_sec,
            v.boost_fuel_burn_per_sec,
            v.surface_hover_offset_m,
            v.max_smoothing_half_life_ms,
        ] {
            out.extend_from_slice(&f.to_bits().to_le_bytes());
        }
        let h = &self.local_behavior.hud;
        out.extend_from_slice(&h.slot_count.to_le_bytes());
        for cd in h.cooldown_ms {
            out.extend_from_slice(&cd.to_le_bytes());
        }
        out.extend_from_slice(&h.aim_sensitivity.to_bits().to_le_bytes());
        out.extend_from_slice(&h.max_currency_cost_per_action.to_le_bytes());

        out.extend_from_slice(self.remote_wasm.endpoint_id.as_bytes());
        out.extend_from_slice(&self.remote_wasm.module_hash);
        out.extend_from_slice(&self.remote_wasm.heartbeat_hz.to_bits().to_le_bytes());
        out.extend_from_slice(&self.remote_wasm.max_rpc_hz.to_bits().to_le_bytes());
        out.extend_from_slice(&self.remote_wasm.batch_window_ms.to_le_bytes());
        out.extend_from_slice(&self.remote_wasm.rpc_timeout_ms.to_le_bytes());
        out
    }

    /// Canonical byte encoding of `license_receipt` covered by
    /// `receipt_signature`.
    pub fn canonical_license_bytes(&self) -> Vec<u8> {
        let r = &self.license_receipt;
        let mut out = Vec::with_capacity(88);
        out.extend_from_slice(&r.item_id.to_le_bytes());
        out.extend_from_slice(&r.creator_key);
        out.extend_from_slice(&r.buyer_key);
        out.extend_from_slice(&r.expires_at_unix_ms.to_le_bytes());
        out.push(u8::from(r.revoked));
        out
    }

    /// Validate admission constraints, Signed Provenance, and Federated
    /// Licensing before loading the item into the local predictor.
    pub fn validate<V: ProvenanceVerifier>(
        &self,
        verifier: &V,
        active_buyer_key: &[u8; 32],
        now_unix_ms: u64,
    ) -> Result<(), ManifestError> {
        if self.manifest_version != 1 {
            return Err(ManifestError::UnsupportedVersion(self.manifest_version));
        }
        if self.local_behavior.tick_rate_hz < MIN_LOCAL_TICK_HZ
            || self.local_behavior.tick_rate_hz > MAX_LOCAL_TICK_HZ
        {
            return Err(ManifestError::InvalidTickRate(
                self.local_behavior.tick_rate_hz,
            ));
        }
        if !self.remote_wasm.heartbeat_hz.is_finite()
            || self.remote_wasm.heartbeat_hz < 0.0
            || self.remote_wasm.heartbeat_hz > MAX_REMOTE_WASM_HZ
        {
            return Err(ManifestError::HeartbeatRateExceedsCap);
        }
        if !self.remote_wasm.max_rpc_hz.is_finite()
            || self.remote_wasm.max_rpc_hz <= 0.0
            || self.remote_wasm.max_rpc_hz > MAX_REMOTE_WASM_HZ
        {
            return Err(ManifestError::MaxRpcRateExceedsCap);
        }
        if !self.remote_wasm.offline_policy.lock_commerce_mutations
            || !self.remote_wasm.offline_policy.lock_progression_mutations
        {
            return Err(ManifestError::OfflinePolicyMustLockCommerce);
        }

        // Verify Signed Provenance.
        let payload = self.canonical_provenance_bytes();
        if !verifier.verify(&self.creator_key, &payload, &self.provenance_signature) {
            return Err(ManifestError::InvalidProvenanceSignature);
        }

        // Verify Federated Licensing receipt.
        let receipt = &self.license_receipt;
        if receipt.creator_key != self.creator_key {
            return Err(ManifestError::LicenseCreatorMismatch);
        }
        if receipt.item_id != self.item_id {
            return Err(ManifestError::LicenseItemMismatch);
        }
        if &receipt.buyer_key != active_buyer_key {
            return Err(ManifestError::LicenseBuyerMismatch);
        }
        if receipt.revoked {
            return Err(ManifestError::LicenseRevoked);
        }
        if receipt.expires_at_unix_ms != 0 && now_unix_ms > receipt.expires_at_unix_ms {
            return Err(ManifestError::LicenseExpired);
        }
        let license_bytes = self.canonical_license_bytes();
        if !verifier.verify(
            &receipt.creator_key,
            &license_bytes,
            &receipt.receipt_signature,
        ) {
            return Err(ManifestError::InvalidLicenseSignature);
        }

        Ok(())
    }
}

/// Cryptographic provenance & license signature verification boundary.
///
/// Production builds wire `ed25519-dalek` + `blake3` into this trait; the
/// zero-dependency crate ships `Sha256KeyedVerifier` for deterministic offline
/// tamper detection in unit/integration tests.
pub trait ProvenanceVerifier {
    fn verify(&self, public_key: &[u8; 32], message: &[u8], signature: &[u8; 32]) -> bool;
}

/// Pure-Rust SHA-256 keyed verifier (zero external dependencies) for offline
/// testing of Signed Provenance and Federated Licensing tamper resistance.
#[derive(Debug, Default, Clone, Copy)]
pub struct Sha256KeyedVerifier;

impl Sha256KeyedVerifier {
    pub fn sign(key: &[u8; 32], message: &[u8]) -> [u8; 32] {
        let mut buf = Vec::with_capacity(32 + message.len());
        buf.extend_from_slice(key);
        buf.extend_from_slice(message);
        sha256(&buf)
    }
}

impl ProvenanceVerifier for Sha256KeyedVerifier {
    fn verify(&self, public_key: &[u8; 32], message: &[u8], signature: &[u8; 32]) -> bool {
        let expected = Self::sign(public_key, message);
        // Constant-time comparison.
        let mut diff = 0u8;
        for (a, b) in expected.iter().zip(signature.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

/// Minimal FIPS 180-4 SHA-256 implementation in pure Rust std.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64) * 8;
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Helper to construct a validly signed manifest for tests and local tooling.
pub fn build_signed_manifest(
    item_id: u64,
    creator_key: [u8; 32],
    buyer_key: [u8; 32],
    local_behavior: LocalBehaviorDescriptor,
    remote_wasm: RemoteWasmEndpoint,
) -> ItemManifest {
    let content_hash = sha256(&item_id.to_le_bytes());
    let mut manifest = ItemManifest {
        manifest_version: 1,
        item_id,
        content_hash,
        creator_key,
        provenance_signature: [0u8; 32],
        license_receipt: LicenseReceipt {
            item_id,
            creator_key,
            buyer_key,
            expires_at_unix_ms: 0,
            revoked: false,
            receipt_signature: [0u8; 32],
        },
        local_behavior,
        remote_wasm,
    };
    let prov_bytes = manifest.canonical_provenance_bytes();
    manifest.provenance_signature = Sha256KeyedVerifier::sign(&creator_key, &prov_bytes);
    let lic_bytes = manifest.canonical_license_bytes();
    manifest.license_receipt.receipt_signature =
        Sha256KeyedVerifier::sign(&creator_key, &lic_bytes);
    manifest
}

//! Exact C ABI boundary (`#[repr(C)]`) between the 30–60 Hz local deterministic
//! simulation loop and asynchronous remote WASM RPCs.
//!
//! See `docs/LOCAL-PREDICTION-ASYNC-WASM.md` §3 for the canonical specification.

use serde::{Deserialize, Serialize};

/// Snapshot status flags packed into `LocalSimSnapshot::flags` and
/// `ItemTransformDatagram::flags`.
pub const FLAG_GROUNDED: u32 = 1 << 0;
pub const FLAG_BOOSTING: u32 = 1 << 1;
pub const FLAG_OFFLINE_LOCAL: u32 = 1 << 2;
pub const FLAG_ROLLBACK_SMOOTHING: u32 = 1 << 3;
pub const FLAG_ROLLBACK_CORRECTION: u32 = 1 << 4;

/// Maximum permitted background heartbeat / RPC frequency per active item
/// instance (hard guardrail from spec §1 & §2).
pub const MAX_REMOTE_WASM_HZ: f32 = 2.0;
pub const MIN_LOCAL_TICK_HZ: u32 = 30;
pub const MAX_LOCAL_TICK_HZ: u32 = 60;

/// Per-frame local input fed into the 30–60 Hz deterministic simulator.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalTickInput {
    pub tick: u64,
    pub dt_secs: f32,
    pub throttle: f32,
    pub steering: f32,
    pub aim_yaw_delta: f32,
    pub aim_pitch_delta: f32,
    pub brake: u8,
    pub boost_requested: u8,
    /// 0 = none, 1..=4 = combat HUD action slot.
    pub hud_slot_trigger: u8,
    pub _pad0: u8,
    /// Optional predicted currency spend attached to a HUD action.
    pub predicted_spend: u32,
}

impl Default for LocalTickInput {
    fn default() -> Self {
        Self {
            tick: 0,
            dt_secs: 1.0 / 60.0,
            throttle: 0.0,
            steering: 0.0,
            aim_yaw_delta: 0.0,
            aim_pitch_delta: 0.0,
            brake: 0,
            boost_requested: 0,
            hud_slot_trigger: 0,
            _pad0: 0,
            predicted_spend: 0,
        }
    }
}

/// Signed deterministic vehicle kinematic parameters executed locally on the
/// client at 30–60 Hz.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleKinematicParams {
    pub max_speed_mps: f32,
    pub acceleration_mps2: f32,
    pub brake_decel_mps2: f32,
    pub turn_rate_rad_per_sec: f32,
    pub boost_multiplier: f32,
    pub fuel_capacity: f32,
    pub fuel_burn_per_sec: f32,
    pub boost_fuel_burn_per_sec: f32,
    pub surface_hover_offset_m: f32,
    pub max_smoothing_half_life_ms: f32,
}

impl Default for VehicleKinematicParams {
    fn default() -> Self {
        Self {
            max_speed_mps: 24.0,
            acceleration_mps2: 14.0,
            brake_decel_mps2: 22.0,
            turn_rate_rad_per_sec: 2.4,
            boost_multiplier: 1.65,
            fuel_capacity: 100.0,
            fuel_burn_per_sec: 4.0,
            boost_fuel_burn_per_sec: 15.0,
            surface_hover_offset_m: 0.65,
            max_smoothing_half_life_ms: 60.0,
        }
    }
}

/// Signed deterministic combat HUD parameters executed locally on the client.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HudStateDescriptor {
    pub slot_count: u32,
    pub cooldown_ms: [u32; 4],
    pub aim_sensitivity: f32,
    pub max_currency_cost_per_action: u32,
}

impl Default for HudStateDescriptor {
    fn default() -> Self {
        Self {
            slot_count: 4,
            cooldown_ms: [1500, 3000, 5000, 10000],
            aim_sensitivity: 1.0,
            max_currency_cost_per_action: 100,
        }
    }
}

/// Output snapshot produced every 30–60 Hz local tick.
///
/// World-space coordinates use `f64` per `docs/ARCHITECTURE.md` §9.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalSimSnapshot {
    pub tick: u64,
    pub pos: [f64; 3],
    pub rot: [f64; 4],
    pub vel: [f32; 3],
    pub fuel: f32,
    pub hud_cooldowns: [f32; 4],
    pub visual_error: [f32; 3],
    pub flags: u32,
    /// Invariant counter: MUST remain 0 during all 30–60 Hz interactive ticks.
    pub crdt_writes: u32,
    /// Predicted HUD currency balance (authoritatively reconciled async).
    pub predicted_currency: u32,
    /// Predicted HUD aim yaw/pitch (radians).
    pub aim_yaw: f32,
    pub aim_pitch: f32,
}

/// Low-frequency asynchronous remote WASM RPC categories.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WasmRpcKind {
    HeartbeatOwnership = 1,
    ConsumeFuel = 2,
    UnlockBoost = 3,
    AuthorizeDrop = 4,
    SpendCurrency = 5,
    OverrideCooldown = 6,
}

impl WasmRpcKind {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            1 => Some(Self::HeartbeatOwnership),
            2 => Some(Self::ConsumeFuel),
            3 => Some(Self::UnlockBoost),
            4 => Some(Self::AuthorizeDrop),
            5 => Some(Self::SpendCurrency),
            6 => Some(Self::OverrideCooldown),
            _ => None,
        }
    }

    /// Returns true if this RPC mutates commerce or progression state and must
    /// be locked while in `ItemDegradationMode::OfflineLocal`.
    pub fn is_commerce_or_progression(self) -> bool {
        matches!(
            self,
            Self::UnlockBoost | Self::AuthorizeDrop | Self::SpendCurrency
        )
    }

    /// Maps commerce or progression RPC kinds to a user-facing [`crate::health::BlockedActionKind`].
    pub fn to_blocked_action_kind(self) -> Option<crate::health::BlockedActionKind> {
        match self {
            Self::UnlockBoost => Some(crate::health::BlockedActionKind::UnlockBoost),
            Self::AuthorizeDrop => Some(crate::health::BlockedActionKind::AuthorizeDrop),
            Self::SpendCurrency => Some(crate::health::BlockedActionKind::SpendCurrency),
            _ => None,
        }
    }
}

/// Outbound asynchronous RPC envelope sent to the creator's remote WASM node.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AsyncWasmRpcEnvelope {
    pub request_id: u64,
    pub item_id: u64,
    pub origin_tick: u64,
    pub kind: u32,
    pub payload_u32: u32,
    pub payload_f32: f32,
    pub _pad0: u32,
}

/// Authoritative decision returned asynchronously by the creator WASM node.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WasmAuthDecision {
    Approved = 0,
    Rejected = 1,
    Override = 2,
}

impl WasmAuthDecision {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Approved),
            1 => Some(Self::Rejected),
            2 => Some(Self::Override),
            _ => None,
        }
    }
}

/// Inbound asynchronous response from the creator's remote WASM container.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AsyncWasmResponse {
    pub request_id: u64,
    pub item_id: u64,
    pub origin_tick: u64,
    pub decision: u32,
    pub override_flags: u32,
    pub authoritative_f32: f32,
    pub reason_code: u32,
}

/// Operational mode of an interactive item with respect to its creator node.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ItemDegradationMode {
    Online = 0,
    OfflineLocal = 1,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, size_of};

    #[test]
    fn abi_types_have_stable_c_layout() {
        assert_eq!(align_of::<LocalTickInput>(), 8);
        assert_eq!(size_of::<LocalTickInput>(), 40);
        assert_eq!(size_of::<AsyncWasmRpcEnvelope>(), 40);
        assert_eq!(size_of::<AsyncWasmResponse>(), 40);
        assert_eq!(align_of::<LocalSimSnapshot>(), 8);
        assert!(size_of::<LocalSimSnapshot>() > 0);
    }
}

//! Deterministic 30–60 Hz local client predictor with rollback replay,
//! exponential visual smoothing, and zero-CRDT-write guard.

use std::collections::VecDeque;

use crate::abi::{
    AsyncWasmResponse, HudStateDescriptor, ItemDegradationMode, LocalSimSnapshot, LocalTickInput,
    VehicleKinematicParams, WasmAuthDecision, WasmRpcKind, FLAG_BOOSTING, FLAG_GROUNDED,
    FLAG_OFFLINE_LOCAL, FLAG_ROLLBACK_CORRECTION, FLAG_ROLLBACK_SMOOTHING,
};
use crate::datagram::{
    ItemTransformDatagram, DATAGRAM_KIND_GEAR, DATAGRAM_KIND_VEHICLE, ITEM_DATAGRAM_VERSION,
};
use crate::manifest::LocalBehaviorKind;
use crate::manifold::{Quatd, SphereManifold, Vec3d};

/// Default history depth: 128 ticks (~2.13 s at 60 Hz, >9x a 220 ms RTT).
pub const DEFAULT_HISTORY_CAPACITY: usize = 128;

/// Low-frequency state transition emitted by the local predictor for
/// asynchronous remote WASM authorization (never blocks the hot loop).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PendingAuthoritativeEvent {
    pub origin_tick: u64,
    pub kind: WasmRpcKind,
    pub payload_u32: u32,
    pub payload_f32: f32,
}

#[derive(Debug, Clone, Copy)]
struct HistoryEntry {
    tick: u64,
    input: LocalTickInput,
    state_before: SimState,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SimState {
    pos: Vec3d,
    rot: Quatd,
    speed_mps: f64,
    vel: [f32; 3],
    fuel: f32,
    boost_active: bool,
    hud_cooldowns: [f32; 4],
    predicted_currency: u32,
    aim_yaw: f32,
    aim_pitch: f32,
}

/// Deterministic local 30–60 Hz simulation engine for vehicles and combat HUDs.
#[derive(Debug)]
pub struct LocalPredictor {
    pub item_id: u64,
    pub kind: LocalBehaviorKind,
    pub manifold: SphereManifold,
    pub vehicle_params: VehicleKinematicParams,
    pub hud_params: HudStateDescriptor,
    state: SimState,
    visual_error: [f32; 3],
    history: VecDeque<HistoryEntry>,
    history_capacity: usize,
    pub current_tick: u64,
    datagram_seq: u32,
    pub mode: ItemDegradationMode,
    /// Invariant: MUST remain 0 across all 30–60 Hz interactive ticks.
    pub crdt_writes: u32,
    pub rollback_count: u64,
    pub offline_locked_actions: u64,
    boost_denied_until_release: bool,
}

impl LocalPredictor {
    pub fn new(
        item_id: u64,
        kind: LocalBehaviorKind,
        manifold: SphereManifold,
        vehicle_params: VehicleKinematicParams,
        hud_params: HudStateDescriptor,
        initial_currency: u32,
    ) -> Self {
        let start_pos = manifold.snap_to_surface(
            Vec3d::new(0.0, manifold.radius, 0.0),
            vehicle_params.surface_hover_offset_m as f64,
        );
        let state = SimState {
            pos: start_pos,
            rot: Quatd::IDENTITY,
            speed_mps: 0.0,
            vel: [0.0; 3],
            fuel: vehicle_params.fuel_capacity,
            boost_active: false,
            hud_cooldowns: [0.0; 4],
            predicted_currency: initial_currency,
            aim_yaw: 0.0,
            aim_pitch: 0.0,
        };
        Self {
            item_id,
            kind,
            manifold,
            vehicle_params,
            hud_params,
            state,
            visual_error: [0.0; 3],
            history: VecDeque::with_capacity(DEFAULT_HISTORY_CAPACITY),
            history_capacity: DEFAULT_HISTORY_CAPACITY,
            current_tick: 0,
            datagram_seq: 0,
            mode: ItemDegradationMode::Online,
            crdt_writes: 0,
            rollback_count: 0,
            offline_locked_actions: 0,
            boost_denied_until_release: false,
        }
    }

    pub fn set_mode(&mut self, mode: ItemDegradationMode) {
        self.mode = mode;
        if mode == ItemDegradationMode::OfflineLocal {
            // Stop boost if it was active while offline (progression/boost unlock locked).
            self.state.boost_active = false;
        }
    }

    /// Execute one non-blocking 30–60 Hz local tick.
    ///
    /// Returns the updated `LocalSimSnapshot` plus any low-frequency
    /// authoritative events to enqueue onto the asynchronous remote WASM queue.
    pub fn step(
        &mut self,
        input: LocalTickInput,
    ) -> (LocalSimSnapshot, Vec<PendingAuthoritativeEvent>) {
        let state_before = self.state;
        let mut events = Vec::new();

        // Decay any active rollback visual smoothing error exponentially.
        self.decay_visual_error(input.dt_secs);

        // Apply deterministic kinematic & HUD step.
        self.apply_step_internal(input, &mut events, false);

        // Record in rollback ring buffer.
        if self.history.len() == self.history_capacity {
            self.history.pop_front();
        }
        self.history.push_back(HistoryEntry {
            tick: input.tick,
            input,
            state_before,
        });
        self.current_tick = input.tick;

        (self.snapshot(false), events)
    }

    fn apply_step_internal(
        &mut self,
        input: LocalTickInput,
        events: &mut Vec<PendingAuthoritativeEvent>,
        is_replay: bool,
    ) {
        let dt = (input.dt_secs as f64).clamp(1.0 / 240.0, 0.1);
        let dt_f32 = dt as f32;
        let vp = self.vehicle_params;

        // 1. Boost request handling (commerce/progression gated in OfflineLocal
        // and latched off until release if creator WASM rejected the unlock).
        let mut boost_now = false;
        if input.boost_requested == 0 && !is_replay {
            self.boost_denied_until_release = false;
        }
        if input.boost_requested != 0 && self.state.fuel > 0.1 && !self.boost_denied_until_release {
            if self.mode == ItemDegradationMode::OfflineLocal {
                if !is_replay {
                    self.offline_locked_actions += 1;
                }
            } else {
                boost_now = true;
                if !self.state.boost_active && !is_replay {
                    events.push(PendingAuthoritativeEvent {
                        origin_tick: input.tick,
                        kind: WasmRpcKind::UnlockBoost,
                        payload_u32: 1,
                        payload_f32: dt_f32,
                    });
                }
            }
        }
        self.state.boost_active = boost_now;

        // 2. Deterministic vehicle kinematics on spherical manifold.
        let throttle = (input.throttle as f64).clamp(-1.0, 1.0);
        let steering = (input.steering as f64).clamp(-1.0, 1.0);
        let max_speed = if boost_now {
            (vp.max_speed_mps * vp.boost_multiplier) as f64
        } else {
            vp.max_speed_mps as f64
        };

        if input.brake != 0 {
            let decel = (vp.brake_decel_mps2 as f64) * dt;
            if self.state.speed_mps.abs() <= decel {
                self.state.speed_mps = 0.0;
            } else {
                self.state.speed_mps -= self.state.speed_mps.signum() * decel;
            }
        } else if throttle.abs() > 1e-4 {
            let accel = (vp.acceleration_mps2 as f64)
                * if boost_now {
                    vp.boost_multiplier as f64
                } else {
                    1.0
                };
            self.state.speed_mps =
                (self.state.speed_mps + throttle * accel * dt).clamp(-max_speed * 0.5, max_speed);
        } else {
            // Gentle rolling drag.
            self.state.speed_mps *= (1.0 - 1.5 * dt).max(0.0);
        }

        // Fuel consumption (local prediction).
        let speed_ratio = (self.state.speed_mps.abs() / (vp.max_speed_mps.max(1.0) as f64)) as f32;
        if speed_ratio > 0.05 {
            let burn_rate = if boost_now {
                vp.boost_fuel_burn_per_sec
            } else {
                vp.fuel_burn_per_sec * speed_ratio
            };
            self.state.fuel = (self.state.fuel - burn_rate * dt_f32).max(0.0);
            if self.state.fuel <= 0.0 {
                self.state.boost_active = false;
            }
        }

        // Move along tangent plane, snap to manifold surface, and parallel-transport orientation.
        let yaw_delta = steering * (vp.turn_rate_rad_per_sec as f64) * dt;
        let forward = self.state.rot.local_forward();
        let displaced = self.state.pos.add(forward.scale(self.state.speed_mps * dt));
        let new_pos = self
            .manifold
            .snap_to_surface(displaced, vp.surface_hover_offset_m as f64);
        let new_rot = self
            .manifold
            .parallel_transport_yaw(self.state.rot, new_pos, yaw_delta);

        let vel_vec = new_pos.sub(self.state.pos).scale(1.0 / dt);
        self.state.pos = new_pos;
        self.state.rot = new_rot;
        self.state.vel = [vel_vec.x as f32, vel_vec.y as f32, vel_vec.z as f32];

        // 3. Deterministic combat HUD visual state, aiming, and cooldown timers.
        self.state.aim_yaw += input.aim_yaw_delta * self.hud_params.aim_sensitivity;
        self.state.aim_pitch = (self.state.aim_pitch
            + input.aim_pitch_delta * self.hud_params.aim_sensitivity)
            .clamp(-1.45, 1.45);

        for cd in &mut self.state.hud_cooldowns {
            *cd = (*cd - dt_f32).max(0.0);
        }

        if input.hud_slot_trigger >= 1
            && (input.hud_slot_trigger as u32) <= self.hud_params.slot_count
        {
            let idx = (input.hud_slot_trigger - 1) as usize;
            if idx < 4 && self.state.hud_cooldowns[idx] <= 0.0 {
                if input.predicted_spend > 0 {
                    if self.mode == ItemDegradationMode::OfflineLocal {
                        if !is_replay {
                            self.offline_locked_actions += 1;
                        }
                    } else if self.state.predicted_currency >= input.predicted_spend
                        && input.predicted_spend <= self.hud_params.max_currency_cost_per_action
                    {
                        self.state.predicted_currency -= input.predicted_spend;
                        self.state.hud_cooldowns[idx] =
                            (self.hud_params.cooldown_ms[idx] as f32) / 1000.0;
                        if !is_replay {
                            events.push(PendingAuthoritativeEvent {
                                origin_tick: input.tick,
                                kind: WasmRpcKind::SpendCurrency,
                                payload_u32: input.predicted_spend,
                                payload_f32: input.hud_slot_trigger as f32,
                            });
                        }
                    }
                } else {
                    // Pure visual/local HUD cooldown action (works even offline).
                    self.state.hud_cooldowns[idx] =
                        (self.hud_params.cooldown_ms[idx] as f32) / 1000.0;
                    if !is_replay && self.mode == ItemDegradationMode::Online {
                        events.push(PendingAuthoritativeEvent {
                            origin_tick: input.tick,
                            kind: WasmRpcKind::AuthorizeDrop,
                            payload_u32: input.hud_slot_trigger as u32,
                            payload_f32: self.state.hud_cooldowns[idx],
                        });
                    }
                }
            }
        }
    }

    fn decay_visual_error(&mut self, dt_secs: f32) {
        let half_life_s = (self.vehicle_params.max_smoothing_half_life_ms / 1000.0).max(0.005);
        let factor = (-std::f32::consts::LN_2 * dt_secs / half_life_s).exp();
        for e in &mut self.visual_error {
            *e *= factor;
            if e.abs() < 1e-4 {
                *e = 0.0;
            }
        }
    }

    /// Apply an asynchronous remote WASM authorization response.
    ///
    /// If `Rejected` or `Override`, deterministically rolls back to
    /// `origin_tick`, suppresses the rejected transition, replays buffered
    /// continuous inputs through `current_tick`, and initializes exponential
    /// visual smoothing so the user sees a smooth correction instead of a pop.
    ///
    /// Returns `true` if a rollback/override occurred (caller should emit an
    /// immediate `FLAG_ROLLBACK_CORRECTION` datagram to the world host).
    pub fn apply_async_response(
        &mut self,
        resp: AsyncWasmResponse,
        original_kind: WasmRpcKind,
        original_payload_u32: u32,
    ) -> bool {
        let decision = match WasmAuthDecision::from_u32(resp.decision) {
            Some(d) => d,
            None => return false,
        };
        if decision == WasmAuthDecision::Approved {
            return false;
        }

        if original_kind == WasmRpcKind::UnlockBoost && decision == WasmAuthDecision::Rejected {
            self.boost_denied_until_release = true;
        }

        let prev_visual_pos = self.rendered_position();

        // Locate origin_tick in the history ring buffer.
        let pos_in_hist = self.history.iter().position(|h| h.tick == resp.origin_tick);

        if let Some(idx) = pos_in_hist {
            // Roll back to state just before origin_tick.
            let mut rolled = self.history[idx].state_before;
            // Apply authoritative override/rejection at origin_tick.
            Self::apply_authoritative_mutation(
                &mut rolled,
                original_kind,
                original_payload_u32,
                resp,
            );
            self.state = rolled;

            // Collect buffered inputs from origin_tick..=current_tick for deterministic replay.
            let replay_inputs: Vec<LocalTickInput> = self
                .history
                .iter()
                .skip(idx)
                .map(|entry| {
                    let mut inp = entry.input;
                    // Suppress the rejected one-shot action during replay so it doesn't re-trigger.
                    match original_kind {
                        WasmRpcKind::UnlockBoost => {
                            inp.boost_requested = 0;
                        }
                        WasmRpcKind::SpendCurrency | WasmRpcKind::AuthorizeDrop
                            if entry.tick == resp.origin_tick =>
                        {
                            inp.hud_slot_trigger = 0;
                            inp.predicted_spend = 0;
                        }
                        _ => {}
                    }
                    inp
                })
                .collect();

            let mut dummy_events = Vec::new();
            for inp in replay_inputs {
                self.apply_step_internal(inp, &mut dummy_events, true);
            }
        } else {
            // Origin tick predates ring buffer (extreme RTT spike): apply safely to current state.
            Self::apply_authoritative_mutation(
                &mut self.state,
                original_kind,
                original_payload_u32,
                resp,
            );
        }

        // Compute visual smoothing error offset so rendering glides smoothly.
        let delta = prev_visual_pos.sub(self.state.pos);
        self.visual_error = [delta.x as f32, delta.y as f32, delta.z as f32];
        self.rollback_count += 1;
        true
    }

    fn apply_authoritative_mutation(
        state: &mut SimState,
        kind: WasmRpcKind,
        original_payload_u32: u32,
        resp: AsyncWasmResponse,
    ) {
        match kind {
            WasmRpcKind::UnlockBoost => {
                state.boost_active = false;
                if resp.authoritative_f32.is_finite() && resp.authoritative_f32 >= 0.0 {
                    state.fuel = resp.authoritative_f32;
                }
            }
            WasmRpcKind::ConsumeFuel => {
                if resp.authoritative_f32.is_finite() && resp.authoritative_f32 >= 0.0 {
                    state.fuel = resp.authoritative_f32;
                }
            }
            WasmRpcKind::SpendCurrency => {
                // Refund predicted currency if the spend was already deducted in current state,
                // or leave intact if rolled back to state_before (which never deducted it).
                // Use override_flags as authoritative balance when non-zero; otherwise keep rolled-back balance.
                if resp.override_flags > 0 {
                    state.predicted_currency = resp.override_flags;
                } else {
                    let _ = original_payload_u32;
                }
                let slot_idx = resp.authoritative_f32 as usize;
                if (1..=4).contains(&slot_idx) {
                    state.hud_cooldowns[slot_idx - 1] = 0.0;
                }
            }
            WasmRpcKind::OverrideCooldown => {
                let slot_idx = resp.override_flags as usize;
                if (1..=4).contains(&slot_idx)
                    && resp.authoritative_f32.is_finite()
                    && resp.authoritative_f32 >= 0.0
                {
                    state.hud_cooldowns[slot_idx - 1] = resp.authoritative_f32;
                }
            }
            WasmRpcKind::AuthorizeDrop | WasmRpcKind::HeartbeatOwnership => {}
        }
    }

    /// World-space rendered position including visual smoothing offset.
    pub fn rendered_position(&self) -> Vec3d {
        Vec3d::new(
            self.state.pos.x + self.visual_error[0] as f64,
            self.state.pos.y + self.visual_error[1] as f64,
            self.state.pos.z + self.visual_error[2] as f64,
        )
    }

    /// Current snapshot matching the exact C ABI layout.
    pub fn snapshot(&self, rollback_correction: bool) -> LocalSimSnapshot {
        let mut flags = FLAG_GROUNDED;
        if self.state.boost_active {
            flags |= FLAG_BOOSTING;
        }
        if self.mode == ItemDegradationMode::OfflineLocal {
            flags |= FLAG_OFFLINE_LOCAL;
        }
        if self.visual_error.iter().any(|v| v.abs() > 1e-4) {
            flags |= FLAG_ROLLBACK_SMOOTHING;
        }
        if rollback_correction {
            flags |= FLAG_ROLLBACK_CORRECTION;
        }

        LocalSimSnapshot {
            tick: self.current_tick,
            pos: self.state.pos.to_array(),
            rot: self.state.rot.to_array(),
            vel: self.state.vel,
            fuel: self.state.fuel,
            hud_cooldowns: self.state.hud_cooldowns,
            visual_error: self.visual_error,
            flags,
            crdt_writes: self.crdt_writes,
            predicted_currency: self.state.predicted_currency,
            aim_yaw: self.state.aim_yaw,
            aim_pitch: self.state.aim_pitch,
        }
    }

    /// Build an unreliable QUIC datagram for the active world host.
    pub fn build_datagram(
        &mut self,
        sender_hash: u64,
        rollback_correction: bool,
    ) -> ItemTransformDatagram {
        self.datagram_seq = self.datagram_seq.wrapping_add(1).max(1);
        let snap = self.snapshot(rollback_correction);
        ItemTransformDatagram {
            version: ITEM_DATAGRAM_VERSION,
            kind: match self.kind {
                LocalBehaviorKind::Vehicle => DATAGRAM_KIND_VEHICLE,
                LocalBehaviorKind::CombatHud | LocalBehaviorKind::InteractiveGear => {
                    DATAGRAM_KIND_GEAR
                }
            },
            flags: snap.flags as u16,
            item_id: self.item_id,
            sender_key_hash: sender_hash,
            tick: snap.tick,
            seq: self.datagram_seq,
            pos: snap.pos,
            rot: self.state.rot.to_f32_array(),
            vel: snap.vel,
        }
    }
}

//! Client-side kinematic prediction & smooth remote WASM reconciliation.
//!
//! Keeps local steering and motion responsive within `< 16 ms` even when the
//! remote WASM channel experiences `> 50 ms` or `150 ms` RTT spikes, while
//! smoothly reconciling authoritative remote WASM updates without sudden
//! snapping.

use std::collections::VecDeque;

use crate::manifold::{
    step_kinematics, KinematicParams, KinematicState, ManifoldSurface, Quatd, Vec3d, VehicleInput,
};

/// A recorded client prediction input frame awaiting remote WASM acknowledgment.
#[derive(Clone, Copy, Debug)]
pub struct PendingInput {
    pub seq: u64,
    pub input: VehicleInput,
    pub dt_s: f64,
    pub predicted_state: KinematicState,
}

/// Authoritative state snapshot returned by the remote sandboxed WASM container.
#[derive(Clone, Copy, Debug)]
pub struct AuthoritativeState {
    /// Highest client input sequence number applied by the remote WASM node.
    pub acked_seq: u64,
    pub state: KinematicState,
}

/// Tuning knobs for reconciliation smoothing.
#[derive(Clone, Copy, Debug)]
pub struct ReconciliationConfig {
    /// Maximum unacknowledged input frames kept in the ring buffer.
    pub max_pending_inputs: usize,
    /// Exponential smoothing rate (1/s) for visual error decay.
    pub smoothing_rate: f64,
    /// Position error threshold (meters) above which we snap immediately (e.g. teleport).
    pub hard_snap_distance_m: f64,
    /// Angular error threshold (radians) above which we snap orientation immediately.
    pub hard_snap_angle_rad: f64,
}

impl Default for ReconciliationConfig {
    fn default() -> Self {
        Self {
            max_pending_inputs: 128,
            smoothing_rate: 12.0,
            hard_snap_distance_m: 20.0,
            hard_snap_angle_rad: std::f64::consts::FRAC_PI_2,
        }
    }
}

/// Result of applying an authoritative remote WASM state update.
#[derive(Clone, Copy, Debug)]
pub struct ReconciliationStats {
    /// Position discrepancy in meters before smoothing.
    pub raw_position_error_m: f64,
    /// Orientation discrepancy in radians before smoothing.
    pub raw_orientation_error_rad: f64,
    /// Number of unacknowledged local inputs replayed on top of authoritative state.
    pub replayed_inputs: usize,
    /// True if discrepancy exceeded hard-snap threshold (e.g. remote teleport).
    pub hard_snapped: bool,
}

/// Manifold-aware client-side kinematic predictor with smooth reconciliation.
#[derive(Clone, Debug)]
pub struct ClientPredictor {
    manifold: ManifoldSurface,
    params: KinematicParams,
    config: ReconciliationConfig,
    next_seq: u64,
    last_acked_seq: u64,
    sim_state: KinematicState,
    visual_pos_offset: Vec3d,
    visual_rot_offset: Quatd,
    pending: VecDeque<PendingInput>,
}

impl ClientPredictor {
    pub fn new(
        manifold: ManifoldSurface,
        initial_state: KinematicState,
        params: KinematicParams,
        config: ReconciliationConfig,
    ) -> Self {
        Self {
            manifold,
            params,
            config,
            next_seq: 1,
            last_acked_seq: 0,
            sim_state: initial_state,
            visual_pos_offset: Vec3d::ZERO,
            visual_rot_offset: Quatd::IDENTITY,
            pending: VecDeque::with_capacity(config.max_pending_inputs),
        }
    }

    /// Executes one local prediction tick immediately on the active manifold,
    /// records the input for reconciliation, and decays any residual visual
    /// correction offset smoothly.
    pub fn predict_local(&mut self, input: VehicleInput, dt_s: f64) -> (u64, KinematicState) {
        let seq = self.next_seq;
        self.next_seq += 1;

        self.sim_state = step_kinematics(&self.manifold, self.sim_state, input, self.params, dt_s);

        if self.pending.len() >= self.config.max_pending_inputs {
            self.pending.pop_front();
        }
        self.pending.push_back(PendingInput {
            seq,
            input,
            dt_s,
            predicted_state: self.sim_state,
        });

        // Smoothly decay visual reconciliation offsets each frame.
        let decay = (-self.config.smoothing_rate * dt_s.clamp(0.0, 0.1)).exp();
        self.visual_pos_offset = self.visual_pos_offset * decay;
        if self.visual_pos_offset.length() < 1e-4 {
            self.visual_pos_offset = Vec3d::ZERO;
        }
        self.visual_rot_offset = self.visual_rot_offset.slerp(Quatd::IDENTITY, 1.0 - decay);

        (seq, self.rendered_state())
    }

    /// Reconciles an authoritative state snapshot from the remote WASM node.
    ///
    /// Drops acknowledged inputs, replays remaining unacknowledged inputs from
    /// the authoritative state on the same manifold, and absorbs small
    /// discrepancies into exponentially decaying visual offsets so the player
    /// never experiences sudden snapping.
    pub fn reconcile(&mut self, authoritative: AuthoritativeState) -> ReconciliationStats {
        if authoritative.acked_seq < self.last_acked_seq {
            return ReconciliationStats {
                raw_position_error_m: 0.0,
                raw_orientation_error_rad: 0.0,
                replayed_inputs: 0,
                hard_snapped: false,
            };
        }
        self.last_acked_seq = authoritative.acked_seq;

        let prev_rendered = self.rendered_state();

        // Discard inputs already acknowledged by remote WASM.
        while let Some(front) = self.pending.front() {
            if front.seq <= authoritative.acked_seq {
                self.pending.pop_front();
            } else {
                break;
            }
        }

        // Replay unacknowledged local inputs starting from authoritative state.
        let mut reconciled = authoritative.state;
        let mut replayed = 0usize;
        for entry in self.pending.iter_mut() {
            reconciled = step_kinematics(
                &self.manifold,
                reconciled,
                entry.input,
                self.params,
                entry.dt_s,
            );
            entry.predicted_state = reconciled;
            replayed += 1;
        }

        self.sim_state = reconciled;

        let pos_delta = prev_rendered.position - reconciled.position;
        let pos_err = pos_delta.length();
        let rot_err = prev_rendered
            .orientation
            .angle_between(reconciled.orientation);

        let hard_snapped =
            pos_err > self.config.hard_snap_distance_m || rot_err > self.config.hard_snap_angle_rad;

        if hard_snapped {
            self.visual_pos_offset = Vec3d::ZERO;
            self.visual_rot_offset = Quatd::IDENTITY;
        } else {
            // Preserve visual continuity by storing the difference as a decaying offset.
            self.visual_pos_offset = pos_delta;
            self.visual_rot_offset =
                (prev_rendered.orientation * reconciled.orientation.conjugate()).normalize();
        }

        ReconciliationStats {
            raw_position_error_m: pos_err,
            raw_orientation_error_rad: rot_err,
            replayed_inputs: replayed,
            hard_snapped,
        }
    }

    /// Returns the smoothed render-ready kinematic state for the current frame.
    pub fn rendered_state(&self) -> KinematicState {
        KinematicState {
            position: self.sim_state.position + self.visual_pos_offset,
            velocity: self.sim_state.velocity,
            orientation: (self.visual_rot_offset * self.sim_state.orientation).normalize(),
            grounded: self.sim_state.grounded,
        }
    }

    /// Returns the raw (unsmoothed) simulated state.
    pub fn simulated_state(&self) -> KinematicState {
        self.sim_state
    }

    /// Number of unacknowledged local inputs currently buffered.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Clears pending inputs (e.g. when entering read-only local shell mode).
    pub fn clear_pending(&mut self) {
        self.pending.clear();
        self.visual_pos_offset = Vec3d::ZERO;
        self.visual_rot_offset = Quatd::IDENTITY;
    }

    pub fn manifold(&self) -> &ManifoldSurface {
        &self.manifold
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooth_reconciliation_prevents_snapping_under_150ms_latency() {
        let planet = ManifoldSurface::Sphere {
            center: Vec3d::ZERO,
            radius: 64.0,
        };
        let initial = KinematicState {
            position: Vec3d::new(0.0, 64.0, 0.0),
            velocity: Vec3d::ZERO,
            orientation: Quatd::IDENTITY,
            grounded: true,
        };
        let params = KinematicParams::default();
        let mut predictor =
            ClientPredictor::new(planet, initial, params, ReconciliationConfig::default());

        // Simulate 9 frames (150 ms at 60 Hz) of steering before first authoritative ack.
        let dt = 1.0 / 60.0;
        let input = VehicleInput {
            strafe: 0.0,
            forward: 1.0,
            yaw_delta_rad: 0.02,
            jump: false,
        };

        let mut server_state = initial;
        for _ in 0..9 {
            predictor.predict_local(input, dt);
        }
        // Server processes seq 1 with a slight drift (e.g., wind/terrain drag = 0.25m).
        server_state = step_kinematics(&planet, server_state, input, params, dt);
        let mut drifted = server_state;
        drifted.position = drifted.position + Vec3d::new(0.25, 0.0, 0.0);

        let before = predictor.rendered_state().position;
        let stats = predictor.reconcile(AuthoritativeState {
            acked_seq: 1,
            state: drifted,
        });
        assert!(!stats.hard_snapped);
        assert_eq!(stats.replayed_inputs, 8);

        // Immediately after reconcile, rendered position did NOT snap!
        let immediately_after = predictor.rendered_state().position;
        assert!(before.distance(immediately_after) < 1e-6);

        // Over subsequent frames, rendered state converges smoothly toward simulated state.
        let mut max_frame_jump = 0.0f64;
        let mut prev = immediately_after;
        for _ in 0..60 {
            let (_, cur) = predictor.predict_local(VehicleInput::NEUTRAL, dt);
            let jump = prev.distance(cur.position);
            max_frame_jump = max_frame_jump.max(jump);
            prev = cur.position;
        }
        assert!(
            max_frame_jump < 0.15,
            "frame jump too large: {max_frame_jump}"
        );
        assert!(
            predictor
                .rendered_state()
                .position
                .distance(predictor.simulated_state().position)
                < 0.01
        );
    }
}

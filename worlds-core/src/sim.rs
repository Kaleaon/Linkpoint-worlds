//! Multi-peer bandwidth scaling simulation and lossy-link jitter/HOL benchmark.
//!
//! Used by both integration tests and the `swarm_bench` binary to verify:
//! - >=80% payload bandwidth reduction at 30 peers vs global 65-byte gossip broadcast
//! - <900 kbps total swarm payload bandwidth at 30 peers with K=6 tiered AoI datagrams
//! - Zero head-of-line stalls and p95 inter-frame jitter < 1 tick interval under
//!   1%–5% packet loss with >=66 ms RTT (including 2% loss at 80 ms RTT).

use std::f32::consts::PI;
use std::time::Instant;

use crate::aoi::{AoiConfig, AoiManager, AoiTier};
use crate::packet::{AvatarPacket, PresenceHeartbeat, TickFilter};

/// Legacy global `iroh-gossip` avatar frame wire size (1B tag + 64B AvatarFrame).
pub const BASELINE_GOSSIP_FRAME_BYTES: usize = 65;

/// Legacy global `iroh-gossip` avatar broadcast interval in milliseconds.
pub const BASELINE_GOSSIP_INTERVAL_MS: f64 = 66.0;

/// Results for a single swarm size comparing baseline gossip vs direct AoI datagram mesh.
#[derive(Debug, Clone)]
pub struct SwarmBandwidthReport {
    pub peer_count: usize,
    pub baseline_msg_per_sec: f64,
    pub baseline_kbps: f64,
    pub direct_datagram_msg_per_sec: f64,
    pub direct_datagram_kbps: f64,
    pub presence_gossip_msg_per_sec: f64,
    pub presence_gossip_kbps: f64,
    pub total_mesh_msg_per_sec: f64,
    pub total_mesh_kbps: f64,
    pub bandwidth_reduction_pct: f64,
    pub avg_direct_links_per_peer: f64,
}

/// Deterministic planetoid peer layout (radius 64 m, matching ARCHITECTURE.md)
/// combining a social gathering hub (~1/3 of peers within ~25 m) and explorers
/// spread across the sphere via a Fibonacci lattice.
pub fn generate_planetoid_positions(peer_count: usize, planet_radius_m: f32) -> Vec<[f32; 3]> {
    let mut positions = Vec::with_capacity(peer_count);
    let golden_angle = PI * (3.0 - 5.0_f32.sqrt());

    // Place up to 6 friends in a walkable social cluster near the north pole,
    // and distribute remaining explorers around the 64 m planetoid surface.
    let cluster_count = peer_count.min(6);
    for i in 0..peer_count {
        if i < cluster_count {
            // Social group within 4–18 m of each other on the polar cap
            let angle = (i as f32 / cluster_count as f32) * 2.0 * PI;
            let arc_dist = if i == 0 { 0.0 } else { 6.0 + (i as f32) * 2.2 };
            let theta = arc_dist / planet_radius_m;
            let x = planet_radius_m * theta.sin() * angle.cos();
            let y = planet_radius_m * theta.cos();
            let z = planet_radius_m * theta.sin() * angle.sin();
            positions.push([x, y, z]);
        } else {
            let idx = i - cluster_count;
            let rem = (peer_count - cluster_count).max(1);
            // Distribute across latitudes south of the social cap
            let t = (idx as f32 + 0.5) / rem as f32;
            let y_unit = 0.85 - 1.85 * t;
            let r = (1.0 - y_unit * y_unit).max(0.0).sqrt();
            let phi = golden_angle * (idx as f32 + 1.0);
            positions.push([
                planet_radius_m * r * phi.cos(),
                planet_radius_m * y_unit,
                planet_radius_m * r * phi.sin(),
            ]);
        }
    }
    positions
}

/// Runs the multi-peer bandwidth benchmark for `peer_count` simulated peers
/// using the real `AoiManager` tiering and `K`-peer cap logic.
pub fn run_bandwidth_benchmark(peer_count: usize, config: &AoiConfig) -> SwarmBandwidthReport {
    let positions = generate_planetoid_positions(peer_count, 64.0);
    let now = Instant::now();

    // Baseline: every peer broadcasts a 65-byte AvatarFrame every 66 ms to all N-1 peers
    let baseline_hz = 1000.0 / BASELINE_GOSSIP_INTERVAL_MS;
    let baseline_msg_per_sec = (peer_count * peer_count.saturating_sub(1)) as f64 * baseline_hz;
    let baseline_kbps =
        baseline_msg_per_sec * (BASELINE_GOSSIP_FRAME_BYTES as f64) * 8.0 / 1000.0;

    // Direct P2P QUIC datagram mesh: run AoiManager for every peer
    let mut total_direct_links = 0usize;
    let mut direct_msg_per_sec = 0.0_f64;

    for (local_idx, &local_pos) in positions.iter().enumerate() {
        let mut mgr = AoiManager::new(config.clone(), local_pos);
        for (remote_idx, &remote_pos) in positions.iter().enumerate() {
            if remote_idx == local_idx {
                continue;
            }
            mgr.update_presence(remote_idx, remote_pos, 1, now);
        }
        let _ = mgr.reconcile(now);

        for entry in mgr.peers().values() {
            if entry.direct_connected {
                total_direct_links += 1;
                match entry.active_tier {
                    Some(AoiTier::Close) => direct_msg_per_sec += config.close_rate_hz as f64,
                    Some(AoiTier::Mid) => direct_msg_per_sec += config.mid_rate_hz as f64,
                    _ => {}
                }
            }
        }
    }

    let direct_datagram_kbps =
        direct_msg_per_sec * (AvatarPacket::SIZE as f64) * 8.0 / 1000.0;

    // Coarse 1–2 Hz presence heartbeat over iroh-gossip
    let presence_hz = config.presence_rate_hz.clamp(1.0, 2.0) as f64;
    let presence_gossip_msg_per_sec =
        (peer_count * peer_count.saturating_sub(1)) as f64 * presence_hz;
    let presence_gossip_kbps =
        presence_gossip_msg_per_sec * (PresenceHeartbeat::FRAMED_SIZE as f64) * 8.0 / 1000.0;

    let total_mesh_msg_per_sec = direct_msg_per_sec + presence_gossip_msg_per_sec;
    let total_mesh_kbps = direct_datagram_kbps + presence_gossip_kbps;
    let bandwidth_reduction_pct = if baseline_kbps > 0.0 {
        (1.0 - total_mesh_kbps / baseline_kbps) * 100.0
    } else {
        0.0
    };

    SwarmBandwidthReport {
        peer_count,
        baseline_msg_per_sec,
        baseline_kbps,
        direct_datagram_msg_per_sec: direct_msg_per_sec,
        direct_datagram_kbps,
        presence_gossip_msg_per_sec,
        presence_gossip_kbps,
        total_mesh_msg_per_sec,
        total_mesh_kbps,
        bandwidth_reduction_pct,
        avg_direct_links_per_peer: total_direct_links as f64 / peer_count.max(1) as f64,
    }
}

/// Parameters for the simulated lossy-link test.
#[derive(Debug, Clone, Copy)]
pub struct LossyLinkParams {
    /// Packet loss rate in `[0.0, 1.0]` (e.g. `0.02` for 2%).
    pub loss_rate: f64,
    /// Round-trip time in milliseconds (e.g. `80.0`).
    pub rtt_ms: f64,
    /// Network one-way jitter amplitude in milliseconds (e.g. `5.0`).
    pub jitter_ms: f64,
    /// Out-of-order probability for delivered packets (e.g. `0.01`).
    pub reorder_rate: f64,
    /// Sender tick interval in milliseconds (e.g. `50.0` for 20 Hz, `33.33` for 30 Hz).
    pub tick_interval_ms: f64,
    /// Total ticks to simulate.
    pub total_ticks: u32,
    /// Deterministic PRNG seed.
    pub seed: u64,
}

/// Metrics comparing unreliable QUIC datagrams vs reliable stream delivery on a lossy link.
#[derive(Debug, Clone)]
pub struct LossyLinkReport {
    pub packets_sent: u32,
    pub datagrams_delivered: u64,
    pub datagrams_dropped_stale: u64,
    /// Number of subsequent avatar ticks stalled waiting for a prior lost packet.
    /// Must be 0 for unreliable QUIC datagrams.
    pub datagram_hol_stalls: u64,
    /// p95 inter-frame arrival jitter (deviation from nominal tick spacing) in ms.
    pub datagram_p95_jitter_ms: f64,
    /// For comparison: number of subsequent ticks stalled by head-of-line blocking
    /// on a reliable stream under the exact same packet loss pattern.
    pub reliable_stream_hol_stalls: u64,
    /// For comparison: p95 inter-frame arrival jitter on a reliable stream in ms.
    pub reliable_stream_p95_jitter_ms: f64,
}

/// Minimal deterministic xorshift64* PRNG (no external rand crate required).
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Simulates sending `AvatarPacket` frames over an unreliable QUIC datagram link
/// vs a reliable QUIC stream under identical packet loss, RTT, and network jitter.
pub fn simulate_lossy_link(params: LossyLinkParams) -> LossyLinkReport {
    let mut rng = Rng::new(params.seed);
    let one_way_ms = params.rtt_ms / 2.0;

    let mut dgram_events: Vec<(f64, AvatarPacket)> = Vec::new();
    let mut stream_arrivals_ms: Vec<f64> = Vec::with_capacity(params.total_ticks as usize);
    let mut stream_blocked_until_ms = 0.0_f64;
    let mut stream_hol_stalls = 0_u64;

    for tick in 1..=params.total_ticks {
        let send_time_ms = (tick - 1) as f64 * params.tick_interval_ms;
        let lost = rng.next_f64() < params.loss_rate;
        let net_jitter = (rng.next_f64() * 2.0 - 1.0) * params.jitter_ms;
        let base_arrival = send_time_ms + one_way_ms + net_jitter;

        let pkt = AvatarPacket {
            pos: [tick as f32 * 0.25, 64.0, 0.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick,
        };

        // Unreliable QUIC datagram path: lost packets drop cleanly; delivered packets
        // arrive independently without waiting for earlier lost packets.
        if !lost {
            let reorder_delay = if rng.next_f64() < params.reorder_rate {
                params.tick_interval_ms * 1.4
            } else {
                0.0
            };
            dgram_events.push((base_arrival + reorder_delay, pkt));
        }

        // Reliable stream path (for comparison): a lost packet triggers retransmission
        // after >= 1 RTT, stalling all subsequent packets behind it (HOL blocking).
        let stream_delivery = if lost {
            let retransmit_arrival = base_arrival + params.rtt_ms;
            if retransmit_arrival > stream_blocked_until_ms {
                stream_blocked_until_ms = retransmit_arrival;
            }
            stream_blocked_until_ms
        } else if base_arrival < stream_blocked_until_ms {
            stream_hol_stalls += 1;
            stream_blocked_until_ms
        } else {
            base_arrival
        };
        stream_arrivals_ms.push(stream_delivery);
    }

    // Deliver datagrams in arrival-time order through the real wire codec + TickFilter.
    dgram_events.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut filter = TickFilter::new();
    let mut accepted_times: Vec<(u32, f64)> = Vec::new();
    let mut dgram_hol_stalls = 0_u64;

    for (arrival_ms, pkt) in dgram_events {
        let encoded = pkt.to_bytes();
        let decoded = AvatarPacket::from_bytes(&encoded).expect("valid packet");
        if filter.accept(&decoded) {
            // Verify no packet was delayed by an RTT-scale retransmission stall
            let expected_arrival =
                (decoded.tick - 1) as f64 * params.tick_interval_ms + one_way_ms;
            if arrival_ms - expected_arrival >= params.rtt_ms {
                dgram_hol_stalls += 1;
            }
            accepted_times.push((decoded.tick, arrival_ms));
        }
    }

    // Compute inter-frame arrival jitter for consecutive accepted datagram frames:
    // |actual_delta - expected_delta_for_tick_gap|
    let mut dgram_jitters: Vec<f64> = accepted_times
        .windows(2)
        .map(|w| {
            let tick_gap = (w[1].0 - w[0].0) as f64;
            let expected_dt = tick_gap * params.tick_interval_ms;
            let actual_dt = w[1].1 - w[0].1;
            (actual_dt - expected_dt).abs()
        })
        .collect();
    dgram_jitters.sort_by(|a, b| a.total_cmp(b));

    let mut stream_jitters: Vec<f64> = stream_arrivals_ms
        .windows(2)
        .map(|w| ((w[1] - w[0]) - params.tick_interval_ms).abs())
        .collect();
    stream_jitters.sort_by(|a, b| a.total_cmp(b));

    LossyLinkReport {
        packets_sent: params.total_ticks,
        datagrams_delivered: filter.accepted_count(),
        datagrams_dropped_stale: filter.dropped_count(),
        datagram_hol_stalls: dgram_hol_stalls,
        datagram_p95_jitter_ms: percentile(&dgram_jitters, 0.95),
        reliable_stream_hol_stalls: stream_hol_stalls,
        reliable_stream_p95_jitter_ms: percentile(&stream_jitters, 0.95),
    }
}

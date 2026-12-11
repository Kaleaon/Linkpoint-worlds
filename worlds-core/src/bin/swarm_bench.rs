//! Multi-peer scaling benchmark and lossy-link jitter/HOL report for `worlds-core`.

use worlds_core::aoi::AoiConfig;
use worlds_core::sim::{run_bandwidth_benchmark, simulate_lossy_link, LossyLinkParams};

fn main() {
    let config = AoiConfig::default();

    println!("=== Linkpoint Worlds: Multi-Peer Swarm Bandwidth Benchmark ===");
    println!(
        "Config: K={}, Close(0-15m)={} Hz, Mid(15-50m)={} Hz, Presence(gossip)={} Hz, Packet=32B\n",
        config.max_direct_peers,
        config.close_rate_hz,
        config.mid_rate_hz,
        config.presence_rate_hz,
    );
    println!(
        "{:<6} | {:>14} | {:>13} | {:>14} | {:>13} | {:>10} | {:>9}",
        "Peers",
        "Gossip msg/s",
        "Gossip kbps",
        "Mesh msg/s",
        "Mesh kbps",
        "Reduction",
        "Avg Links"
    );
    println!("{}", "-".repeat(94));

    for peer_count in [8, 16, 30] {
        let r = run_bandwidth_benchmark(peer_count, &config);
        println!(
            "{:<6} | {:>14.2} | {:>13.2} | {:>14.2} | {:>13.2} | {:>9.1}% | {:>9.2}",
            r.peer_count,
            r.baseline_msg_per_sec,
            r.baseline_kbps,
            r.total_mesh_msg_per_sec,
            r.total_mesh_kbps,
            r.bandwidth_reduction_pct,
            r.avg_direct_links_per_peer,
        );
    }

    println!("\n=== Simulated Lossy-Link Jitter & Head-of-Line Comparison ===");
    for &(loss_pct, rtt_ms) in &[(1.0, 66.0), (2.0, 80.0), (5.0, 100.0)] {
        let params = LossyLinkParams {
            loss_rate: loss_pct / 100.0,
            rtt_ms,
            jitter_ms: 4.0,
            reorder_rate: 0.01,
            tick_interval_ms: 50.0, // 20 Hz
            total_ticks: 2_000,
            seed: 42,
        };
        let rep = simulate_lossy_link(params);
        println!(
            "Loss={:.0}% RTT={:.0}ms | Datagram: delivered={}, stale_dropped={}, HOL_stalls={}, p95_jitter={:.2}ms | ReliableStream: HOL_stalls={}, p95_jitter={:.2}ms",
            loss_pct,
            rtt_ms,
            rep.datagrams_delivered,
            rep.datagrams_dropped_stale,
            rep.datagram_hol_stalls,
            rep.datagram_p95_jitter_ms,
            rep.reliable_stream_hol_stalls,
            rep.reliable_stream_p95_jitter_ms,
        );
    }
}

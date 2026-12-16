//! Regression benchmark measuring 15 Hz and 30 Hz avatar tick jitter on a
//! Tokio runtime during large `LoroDoc` snapshot imports and exports.
//!
//! Compares:
//! 1. **Inline (baseline)**: calling `LoroDoc::import` / `LoroDoc::export`
//!    directly on the Tokio runtime thread (reproducing the pre-fix stall).
//! 2. **Offloaded (`CrdtWorker`)**: routing all `LoroDoc` work through the
//!    bounded [`CrdtWorker`] actor on a dedicated blocking thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use loro::{ExportMode, LoroDoc, LoroValue};
use worlds_core::CrdtWorker;

const SNAPSHOT_ENTRIES: usize = 50_000;
const CRDT_ROUNDS: usize = 4;

struct JitterStats {
    ticks: usize,
    mean_ms: f64,
    p99_ms: f64,
    max_ms: f64,
    missed_ticks: usize,
    crdt_total_ms: f64,
}

fn build_large_snapshot(entries: usize, seed: u64) -> Vec<u8> {
    let doc = LoroDoc::new();
    let props = doc.get_map("props");
    // Generate high-entropy per-entity payloads so LZ4 compression cannot
    // collapse the snapshot to a few kilobytes.
    let mut state = seed ^ 0x9e37_79b9_7f4a_7c15;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for i in 0..entries {
        let mut payload = [0u8; 64];
        for chunk in payload.as_chunks_mut::<8>().0 {
            *chunk = next_u64().to_le_bytes();
        }
        props
            .insert(
                &format!("entity_{seed}_{i:06}"),
                LoroValue::Binary(payload.to_vec().into()),
            )
            .unwrap();
    }
    doc.commit();
    doc.export(ExportMode::Snapshot).unwrap()
}

fn summarize_jitter(mut jitters_ms: Vec<f64>, period_ms: f64, crdt_total_ms: f64) -> JitterStats {
    let ticks = jitters_ms.len();
    let missed_ticks = jitters_ms.iter().filter(|&&j| j >= period_ms).count();
    let mean_ms = if ticks == 0 {
        0.0
    } else {
        jitters_ms.iter().sum::<f64>() / ticks as f64
    };
    jitters_ms.sort_by(|a, b| a.total_cmp(b));
    let p99_idx = ((ticks as f64 * 0.99).ceil() as usize)
        .saturating_sub(1)
        .min(ticks.saturating_sub(1));
    let p99_ms = jitters_ms.get(p99_idx).copied().unwrap_or(0.0);
    let max_ms = jitters_ms.last().copied().unwrap_or(0.0);

    JitterStats {
        ticks,
        mean_ms,
        p99_ms,
        max_ms,
        missed_ticks,
        crdt_total_ms,
    }
}

async fn measure_inline(hz: u32, snapshots: &[Vec<u8>]) -> JitterStats {
    let period = Duration::from_secs_f64(1.0 / hz as f64);
    let period_ms = period.as_secs_f64() * 1000.0;
    let done = Arc::new(AtomicBool::new(false));
    let done_flag = Arc::clone(&done);

    let ticker = tokio::spawn(async move {
        let mut interval = tokio::time::interval(period);
        interval.tick().await;
        let mut last = Instant::now();
        let mut jitters_ms = Vec::new();
        while !done_flag.load(Ordering::Relaxed) || jitters_ms.len() < 15 {
            interval.tick().await;
            let now = Instant::now();
            let elapsed = now.saturating_duration_since(last);
            last = now;
            jitters_ms.push(elapsed.abs_diff(period).as_secs_f64() * 1000.0);
        }
        jitters_ms
    });

    let doc = LoroDoc::new();
    let mut crdt_total = Duration::ZERO;
    for snap in snapshots {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let t0 = Instant::now();
        doc.import(snap).unwrap();
        let _ = doc.export(ExportMode::Snapshot).unwrap();
        crdt_total += t0.elapsed();
    }

    done.store(true, Ordering::Relaxed);
    let jitters_ms = ticker.await.unwrap();
    summarize_jitter(jitters_ms, period_ms, crdt_total.as_secs_f64() * 1000.0)
}

async fn measure_worker(hz: u32, snapshots: &[Vec<u8>]) -> JitterStats {
    let period = Duration::from_secs_f64(1.0 / hz as f64);
    let period_ms = period.as_secs_f64() * 1000.0;
    let done = Arc::new(AtomicBool::new(false));
    let done_flag = Arc::clone(&done);

    let ticker = tokio::spawn(async move {
        let mut interval = tokio::time::interval(period);
        interval.tick().await;
        let mut last = Instant::now();
        let mut jitters_ms = Vec::new();
        while !done_flag.load(Ordering::Relaxed) || jitters_ms.len() < 15 {
            interval.tick().await;
            let now = Instant::now();
            let elapsed = now.saturating_duration_since(last);
            last = now;
            jitters_ms.push(elapsed.abs_diff(period).as_secs_f64() * 1000.0);
        }
        jitters_ms
    });

    let (handle, _diff_rx, worker) = CrdtWorker::spawn(LoroDoc::new());
    let mut crdt_total = Duration::ZERO;
    for snap in snapshots {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let t0 = Instant::now();
        handle.import(snap.clone()).await.unwrap();
        let _ = handle.export_snapshot().await.unwrap();
        crdt_total += t0.elapsed();
    }

    done.store(true, Ordering::Relaxed);
    let jitters_ms = ticker.await.unwrap();
    drop(handle);
    worker.await.unwrap();
    summarize_jitter(jitters_ms, period_ms, crdt_total.as_secs_f64() * 1000.0)
}

fn main() {
    let snapshots: Vec<Vec<u8>> = (1..=CRDT_ROUNDS)
        .map(|i| build_large_snapshot(SNAPSHOT_ENTRIES, i as u64))
        .collect();
    let snap_kib = snapshots[0].len() / 1024;
    println!(
        "Avatar Tick Jitter Benchmark (snapshot: {} entries, ~{} KiB each, {} import+export rounds)",
        SNAPSHOT_ENTRIES, snap_kib, CRDT_ROUNDS
    );
    println!(
        "{:<12} {:>6} {:>6} {:>10} {:>10} {:>10} {:>13} {:>12}",
        "Mode", "Rate", "Ticks", "Mean(ms)", "P99(ms)", "Max(ms)", "Missed Ticks", "CRDT(ms)"
    );
    println!("{}", "-".repeat(86));

    for hz in [15_u32, 30_u32] {
        // Use a single-threaded Tokio runtime to represent a single gossip/session loop
        // or constrained mobile CPU core where inline blocking directly stalls ticks.
        let rt_inline = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let inline_stats = rt_inline.block_on(measure_inline(hz, &snapshots));
        println!(
            "{:<12} {:>4}Hz {:>6} {:>10.2} {:>10.2} {:>10.2} {:>13} {:>12.1}",
            "inline",
            hz,
            inline_stats.ticks,
            inline_stats.mean_ms,
            inline_stats.p99_ms,
            inline_stats.max_ms,
            inline_stats.missed_ticks,
            inline_stats.crdt_total_ms
        );

        let rt_worker = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let worker_stats = rt_worker.block_on(measure_worker(hz, &snapshots));
        println!(
            "{:<12} {:>4}Hz {:>6} {:>10.2} {:>10.2} {:>10.2} {:>13} {:>12.1}",
            "CrdtWorker",
            hz,
            worker_stats.ticks,
            worker_stats.mean_ms,
            worker_stats.p99_ms,
            worker_stats.max_ms,
            worker_stats.missed_ticks,
            worker_stats.crdt_total_ms
        );

        assert_eq!(
            worker_stats.missed_ticks, 0,
            "CrdtWorker missed {} ticks at {} Hz (max jitter {:.2} ms)",
            worker_stats.missed_ticks, hz, worker_stats.max_ms
        );
    }
}

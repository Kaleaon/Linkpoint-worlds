use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use loro::{ExportMode, LoroDoc, LoroValue};
use tokio::sync::mpsc;
use worlds_core::crdt_worker::{CrdtWorker, CrdtWorkerConfig, TryImportError};
use worlds_core::swarm::SyncCoalescer;

fn make_diff_with_prop(key: &str, val: i64) -> Vec<u8> {
    let doc = LoroDoc::new();
    doc.get_map("props").insert(key, val).unwrap();
    doc.commit();
    doc.export(ExportMode::Snapshot).unwrap()
}

fn make_large_snapshot(entry_count: usize) -> Vec<u8> {
    let doc = LoroDoc::new();
    let props = doc.get_map("props");
    for i in 0..entry_count {
        props
            .insert(
                &format!("entity_{i:05}"),
                LoroValue::Binary(vec![(i % 251) as u8; 64].into()),
            )
            .unwrap();
    }
    doc.commit();
    doc.export(ExportMode::Snapshot).unwrap()
}

#[tokio::test]
async fn crdt_convergence_via_snapshot_and_live_diffs() {
    let (host, mut host_diff_rx, host_worker) = CrdtWorker::spawn(LoroDoc::new());
    let (joiner, mut joiner_diff_rx, joiner_worker) = CrdtWorker::spawn(LoroDoc::new());

    // Host initializes world state and a prop.
    host.apply_edit(|doc| {
        let world = doc.get_map("world");
        world.insert("seed", 42_i64)?;
        world.insert("radius", 50.0_f64)?;
        Ok(())
    })
    .await
    .unwrap();
    host.insert_map_i64("props", "host_prop_1", 1)
        .await
        .unwrap();

    // Drain initial host local diffs emitted before joiner connected.
    let _ = host_diff_rx.recv().await.unwrap();
    let _ = host_diff_rx.recv().await.unwrap();

    // Joiner syncs initial snapshot from host.
    let snap = host.export_snapshot().await.unwrap();
    joiner.import(snap).await.unwrap();

    // Both peers make concurrent local edits.
    host.insert_map_i64("props", "host_prop_2", 2)
        .await
        .unwrap();
    joiner
        .insert_map_i64("props", "joiner_prop_1", 10)
        .await
        .unwrap();

    // Exchange live diffs emitted via subscribe_local_update.
    let host_live_diff = tokio::time::timeout(Duration::from_secs(2), host_diff_rx.recv())
        .await
        .expect("timed out waiting for host diff")
        .expect("host diff channel closed");
    let joiner_live_diff = tokio::time::timeout(Duration::from_secs(2), joiner_diff_rx.recv())
        .await
        .expect("timed out waiting for joiner diff")
        .expect("joiner diff channel closed");

    joiner.import(host_live_diff).await.unwrap();
    host.import(joiner_live_diff).await.unwrap();

    // Both documents must converge to identical world and props state.
    let host_world = host.get_map_deep_value("world").await.unwrap();
    let joiner_world = joiner.get_map_deep_value("world").await.unwrap();
    assert_eq!(host_world, joiner_world);

    let host_props = host.get_map_deep_value("props").await.unwrap();
    let joiner_props = joiner.get_map_deep_value("props").await.unwrap();
    assert_eq!(host_props, joiner_props);

    // Importing remote diffs must not spuriously re-emit local updates.
    assert!(
        host_diff_rx.try_recv().is_err(),
        "host should not re-emit imported diff as local update"
    );
    assert!(
        joiner_diff_rx.try_recv().is_err(),
        "joiner should not re-emit imported diff as local update"
    );

    drop(host);
    drop(joiner);
    host_worker.await.unwrap();
    joiner_worker.await.unwrap();
}

#[tokio::test]
async fn try_import_drops_without_blocking_when_channel_full() {
    let config = CrdtWorkerConfig {
        command_capacity: 2,
        outgoing_diff_capacity: 16,
    };
    let (handle, _diff_rx, worker) = CrdtWorker::spawn_with_config(LoroDoc::new(), config);

    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

    // Occupy the single worker thread so subsequent commands queue in the bounded channel.
    let blocker_handle = handle.clone();
    let blocker_task = tokio::spawn(async move {
        blocker_handle
            .apply_edit(move |_doc| {
                let _ = started_tx.send(());
                let _ = release_rx.recv();
                Ok(())
            })
            .await
            .unwrap();
    });

    // Wait until the worker thread is actively executing the blocking edit.
    tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
        .await
        .unwrap();

    let diff1 = make_diff_with_prop("p1", 1);
    let diff2 = make_diff_with_prop("p2", 2);
    let diff3 = make_diff_with_prop("p3", 3);

    // Fill the 2-slot bounded channel.
    assert_eq!(handle.try_import(diff1), Ok(()));
    assert_eq!(handle.try_import(diff2), Ok(()));

    // Third try_import must fail immediately with Full without blocking.
    let start = Instant::now();
    let res = handle.try_import(diff3);
    assert_eq!(res, Err(TryImportError::Full));
    assert!(
        start.elapsed() < Duration::from_millis(50),
        "try_import must never block"
    );

    // Release the worker and verify queued imports complete cleanly.
    release_tx.send(()).unwrap();
    blocker_task.await.unwrap();

    let props = handle.get_map_deep_value("props").await.unwrap();
    let map = props.into_map().unwrap();
    assert_eq!(map.get("p1"), Some(&LoroValue::I64(1)));
    assert_eq!(map.get("p2"), Some(&LoroValue::I64(2)));
    assert!(
        !map.contains_key("p3"),
        "dropped excess diff must not apply"
    );

    drop(handle);
    worker.await.unwrap();
}

#[tokio::test]
async fn async_import_applies_bounded_channel_backpressure() {
    let config = CrdtWorkerConfig {
        command_capacity: 1,
        outgoing_diff_capacity: 16,
    };
    let (handle, _diff_rx, worker) = CrdtWorker::spawn_with_config(LoroDoc::new(), config);

    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

    let blocker_handle = handle.clone();
    let blocker_task = tokio::spawn(async move {
        blocker_handle
            .apply_edit(move |_doc| {
                let _ = started_tx.send(());
                let _ = release_rx.recv();
                Ok(())
            })
            .await
            .unwrap();
    });

    tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
        .await
        .unwrap();

    // Fill the single channel slot.
    assert_eq!(handle.try_import(make_diff_with_prop("queued", 1)), Ok(()));

    // Async import should suspend due to bounded channel backpressure until the worker drains.
    let completed = Arc::new(AtomicBool::new(false));
    let completed_clone = Arc::clone(&completed);
    let import_handle = handle.clone();
    let backpressured_import = tokio::spawn(async move {
        import_handle
            .import(make_diff_with_prop("backpressured", 2))
            .await
            .unwrap();
        completed_clone.store(true, Ordering::SeqCst);
    });

    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(
        !completed.load(Ordering::SeqCst),
        "async import should remain suspended while bounded channel is full"
    );

    // Release the worker; the backpressured import should now complete.
    release_tx.send(()).unwrap();
    blocker_task.await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), backpressured_import)
        .await
        .expect("backpressured import timed out")
        .unwrap();
    assert!(completed.load(Ordering::SeqCst));

    let props = handle.get_map_deep_value("props").await.unwrap();
    let map = props.into_map().unwrap();
    assert_eq!(map.get("queued"), Some(&LoroValue::I64(1)));
    assert_eq!(map.get("backpressured"), Some(&LoroValue::I64(2)));

    drop(handle);
    worker.await.unwrap();
}

#[tokio::test]
async fn sync_coalescer_coalesces_overlapping_requests() {
    let (handle, _diff_rx, worker) = CrdtWorker::spawn(LoroDoc::new());
    handle.insert_map_i64("world", "seed", 7).await.unwrap();

    let coalescer = SyncCoalescer::new();
    let export_count = Arc::new(AtomicUsize::new(0));
    let (broadcast_tx, mut broadcast_rx) = mpsc::channel::<Vec<u8>>(16);

    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

    // Hold the worker so the first coalesced export stays in flight.
    let blocker_handle = handle.clone();
    let blocker_task = tokio::spawn(async move {
        blocker_handle
            .apply_edit(move |_doc| {
                let _ = started_tx.send(());
                let _ = release_rx.recv();
                Ok(())
            })
            .await
            .unwrap();
    });
    tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
        .await
        .unwrap();

    let task_coalescer = coalescer.clone();
    let task_handle = handle.clone();
    let task_count = Arc::clone(&export_count);
    let sync_task = tokio::spawn(async move {
        loop {
            let _guard = task_coalescer.wait_for_request().await;
            match task_handle.export_snapshot().await {
                Ok(snap) => {
                    task_count.fetch_add(1, Ordering::SeqCst);
                    if broadcast_tx.send(snap).await.is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    // Give sync_task a chance to await wait_for_request().
    tokio::task::yield_now().await;

    // Burst 20 overlapping MSG_SYNC_REQ events while the worker is busy.
    assert!(coalescer.request(), "first request should schedule export");
    for _ in 0..19 {
        assert!(
            !coalescer.request(),
            "overlapping requests must coalesce into in-flight export"
        );
    }

    // Release the worker and confirm only 1 snapshot export executed.
    release_tx.send(()).unwrap();
    blocker_task.await.unwrap();

    let snap = tokio::time::timeout(Duration::from_secs(2), broadcast_rx.recv())
        .await
        .expect("timed out waiting for coalesced snapshot")
        .expect("broadcast channel closed");
    assert!(!snap.is_empty());
    assert_eq!(export_count.load(Ordering::SeqCst), 1);

    // After the guard drops, a new request should schedule a fresh export.
    tokio::task::yield_now().await;
    assert!(
        coalescer.request(),
        "post-completion request should schedule a new export"
    );
    let _snap2 = tokio::time::timeout(Duration::from_secs(2), broadcast_rx.recv())
        .await
        .expect("timed out waiting for second snapshot")
        .expect("broadcast channel closed");
    assert_eq!(export_count.load(Ordering::SeqCst), 2);

    sync_task.abort();
    let _ = sync_task.await;
    drop(handle);
    worker.await.unwrap();
}

#[tokio::test]
async fn clean_worker_shutdown_when_all_handles_drop() {
    let (handle, mut diff_rx, worker) = CrdtWorker::spawn(LoroDoc::new());

    let h1 = handle.clone();
    let task1 = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            let _ = h1.insert_map_i64("props", "k", 1).await;
        }
    });

    let h2 = handle.clone();
    let task2 = tokio::spawn(async move {
        let _ = h2.export_snapshot().await;
        futures_pending().await;
    });

    // Abort and await tasks so all cloned handles are guaranteed dropped.
    task1.abort();
    task2.abort();
    let _ = task1.await;
    let _ = task2.await;

    drop(handle);

    // Worker blocking thread must exit cleanly without hanging runtime teardown.
    tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .expect("worker thread hung on shutdown")
        .expect("worker thread panicked");

    // Outgoing diff channel should also close once worker exits.
    while diff_rx.try_recv().is_ok() {}
    assert!(diff_rx.recv().await.is_none());
}

async fn futures_pending() {
    std::future::pending::<()>().await;
}

#[tokio::test(flavor = "current_thread")]
async fn avatar_30hz_tick_jitter_stays_low_during_large_snapshot_ops() {
    let large_snapshot = make_large_snapshot(4_000);
    let (handle, _diff_rx, worker) = CrdtWorker::spawn(LoroDoc::new());

    let period = Duration::from_nanos(33_333_333); // 30 Hz
    let done = Arc::new(AtomicBool::new(false));
    let done_clone = Arc::clone(&done);

    let ticker = tokio::spawn(async move {
        let mut interval = tokio::time::interval(period);
        interval.tick().await; // consume immediate first tick
        let mut last = Instant::now();
        let mut max_jitter = Duration::ZERO;
        let mut ticks = 0usize;

        while !done_clone.load(Ordering::Relaxed) || ticks < 10 {
            interval.tick().await;
            let now = Instant::now();
            let elapsed = now.saturating_duration_since(last);
            last = now;
            let jitter = elapsed.abs_diff(period);
            if jitter > max_jitter {
                max_jitter = jitter;
            }
            ticks += 1;
        }
        (ticks, max_jitter)
    });

    // Perform multiple large snapshot imports and exports through the worker actor
    // while the 30 Hz avatar loop runs on the single-threaded Tokio executor.
    for _ in 0..3 {
        handle.import(large_snapshot.clone()).await.unwrap();
        let exported = handle.export_snapshot().await.unwrap();
        assert!(!exported.is_empty());
    }

    done.store(true, Ordering::Relaxed);
    let (ticks, max_jitter) = ticker.await.unwrap();
    assert!(ticks >= 10);
    assert!(
        max_jitter < Duration::from_millis(25),
        "expected 30 Hz avatar tick max jitter < 25ms with CrdtWorker, got {:?}",
        max_jitter
    );

    drop(handle);
    worker.await.unwrap();
}

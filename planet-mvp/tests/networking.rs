use std::error::Error;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey};
use loro::{LoroDoc, LoroValue};
use planet_mvp::{
    init_host_doc, read_framed, run_host_with_shutdown, run_join_with_config, write_framed,
    AvatarPacket, FrameError, ReconnectConfig, SessionConfig, SessionMetrics, ALPN,
    CRDT_FRAME_UPDATE, MAX_CRDT_FRAME_BYTES,
};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

const BIND_RETRY_TIMEOUT: Duration = Duration::from_secs(2);
const BIND_RETRY_INTERVAL: Duration = Duration::from_millis(25);

fn is_addr_in_use(err: &(dyn Error + 'static)) -> bool {
    let mut current: Option<&(dyn Error + 'static)> = Some(err);
    while let Some(source) = current {
        if let Some(io_err) = source.downcast_ref::<std::io::Error>() {
            if io_err.kind() == ErrorKind::AddrInUse {
                return true;
            }
        }
        current = source.source();
    }
    false
}

async fn bind_local_endpoint(
    alpns: Vec<Vec<u8>>,
    secret_key: Option<SecretKey>,
    bind_addr: Option<SocketAddrV4>,
) -> Endpoint {
    let retry_addr_in_use = bind_addr.is_some_and(|addr| addr.port() != 0);
    let deadline = tokio::time::Instant::now() + BIND_RETRY_TIMEOUT;

    loop {
        let mut builder = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .alpns(alpns.clone());
        if let Some(sk) = secret_key.clone() {
            builder = builder.secret_key(sk);
        }
        if let Some(addr) = bind_addr {
            builder = builder.bind_addr(addr).expect("bind_addr");
        }
        match builder.bind().await {
            Ok(endpoint) => return endpoint,
            Err(err) if retry_addr_in_use && is_addr_in_use(&err) => {
                if tokio::time::Instant::now() >= deadline {
                    panic!(
                        "bind local endpoint on {} timed out after {:?}: {err}",
                        bind_addr.expect("non-zero bind_addr"),
                        BIND_RETRY_TIMEOUT
                    );
                }
                tokio::time::sleep(BIND_RETRY_INTERVAL).await;
            }
            Err(err) => panic!("bind local endpoint: {err}"),
        }
    }
}

async fn wait_for_prop(doc: &LoroDoc, key: &str, expected: i64, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if let LoroValue::Map(map) = doc.get_map("props").get_deep_value() {
            if map.get(key) == Some(&LoroValue::I64(expected)) {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

#[test]
fn avatar_packet_roundtrip() {
    let pkt = AvatarPacket {
        pos: [12.5, -34.25, 50.0],
        rot: [
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
        ],
        tick: 4242,
    };
    let bytes = pkt.to_bytes();
    assert_eq!(bytes.len(), 32);
    let decoded = AvatarPacket::from_bytes(&bytes).expect("valid 32B packet");
    assert_eq!(decoded, pkt);
    assert!(AvatarPacket::from_bytes(&bytes[..31]).is_none());
}

#[tokio::test]
async fn rejects_oversized_u32_frame_before_allocation() {
    // 1. Direct stream test: u32::MAX (4 GiB) header must fail immediately without allocating.
    let (mut writer, mut reader) = tokio::io::duplex(64);
    writer.write_u32(u32::MAX).await.unwrap();
    writer.flush().await.unwrap();

    let err = read_framed(&mut reader, MAX_CRDT_FRAME_BYTES)
        .await
        .expect_err("oversized frame must be rejected");
    let frame_err = err.downcast_ref::<FrameError>().expect("FrameError");
    assert_eq!(
        *frame_err,
        FrameError::TooLarge {
            len: u32::MAX as usize,
            max: MAX_CRDT_FRAME_BYTES,
        }
    );

    // 2. Live QUIC test against host: malicious peer sends u32::MAX; host rejects without panicking
    //    and remains healthy for a subsequent legitimate peer.
    let host_ep = bind_local_endpoint(vec![ALPN.to_vec()], None, None).await;
    let host_addr = host_ep.addr();
    let host_doc = init_host_doc().unwrap();
    let host_metrics = Arc::new(SessionMetrics::default());
    let shutdown = CancellationToken::new();

    let cfg = SessionConfig {
        enable_edit_sim: false,
        datagram_interval: Duration::from_millis(50),
        ..Default::default()
    };

    let host_task = tokio::spawn(run_host_with_shutdown(
        host_ep.clone(),
        Arc::clone(&host_doc),
        cfg.clone(),
        Arc::clone(&host_metrics),
        shutdown.clone(),
    ));

    // Malicious client sends u32::MAX length prefix on CRDT stream.
    let bad_ep = bind_local_endpoint(vec![], None, None).await;
    let bad_conn = bad_ep.connect(host_addr.clone(), ALPN).await.unwrap();
    let (mut bad_send, _bad_recv) = bad_conn.open_bi().await.unwrap();
    bad_send.write_u32(u32::MAX).await.unwrap();
    let _ = bad_send.flush().await;

    // Wait for host to record the rejection.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while host_metrics
        .oversized_frames_rejected
        .load(Ordering::Relaxed)
        == 0
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        host_metrics
            .oversized_frames_rejected
            .load(Ordering::Relaxed)
            >= 1,
        "host should reject oversized frame"
    );
    bad_conn.close(0u32.into(), b"done");

    // Legitimate peer should still be able to connect and sync.
    host_doc
        .get_map("props")
        .insert("after_bad", 99_i64)
        .unwrap();
    host_doc.commit();

    let good_ep = bind_local_endpoint(vec![], None, None).await;
    let good_doc = Arc::new(LoroDoc::new());
    let good_metrics = Arc::new(SessionMetrics::default());
    let good_shutdown = CancellationToken::new();
    let join_task = tokio::spawn(run_join_with_config(
        good_ep.clone(),
        host_addr,
        Arc::clone(&good_doc),
        cfg,
        ReconnectConfig::default(),
        good_metrics,
        good_shutdown.clone(),
    ));

    assert!(
        wait_for_prop(&good_doc, "after_bad", 99, Duration::from_secs(5)).await,
        "legitimate peer should still sync after host rejects oversized frame"
    );

    good_shutdown.cancel();
    shutdown.cancel();
    let _ = join_task.await;
    let _ = host_task.await;
    host_ep.close().await;
    bad_ep.close().await;
    good_ep.close().await;
}

#[tokio::test]
async fn malformed_loro_payload_closes_stream_without_panicking() {
    let host_ep = bind_local_endpoint(vec![ALPN.to_vec()], None, None).await;
    let host_addr = host_ep.addr();
    let host_doc = init_host_doc().unwrap();
    let host_metrics = Arc::new(SessionMetrics::default());
    let shutdown = CancellationToken::new();

    let cfg = SessionConfig {
        enable_edit_sim: false,
        ..Default::default()
    };

    let host_task = tokio::spawn(run_host_with_shutdown(
        host_ep.clone(),
        Arc::clone(&host_doc),
        cfg,
        Arc::clone(&host_metrics),
        shutdown.clone(),
    ));

    let bad_ep = bind_local_endpoint(vec![], None, None).await;
    let bad_conn = bad_ep.connect(host_addr, ALPN).await.unwrap();
    let (mut bad_send, _bad_recv) = bad_conn.open_bi().await.unwrap();
    let malformed = vec![CRDT_FRAME_UPDATE, 0xDE, 0xAD, 0xBE, 0xEF];
    write_framed(&mut bad_send, &malformed, MAX_CRDT_FRAME_BYTES)
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while host_metrics.import_errors.load(Ordering::Relaxed) == 0
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        host_metrics.import_errors.load(Ordering::Relaxed) >= 1,
        "host should record malformed LoroDoc import error without panicking"
    );

    bad_conn.close(0u32.into(), b"done");
    shutdown.cancel();
    let _ = host_task.await;
    host_ep.close().await;
    bad_ep.close().await;
}

#[tokio::test]
async fn bounded_channel_backpressure_triggers_vv_resync() {
    let host_ep = bind_local_endpoint(vec![ALPN.to_vec()], None, None).await;
    let host_addr = host_ep.addr();
    let host_doc = init_host_doc().unwrap();
    let host_metrics = Arc::new(SessionMetrics::default());
    let shutdown = CancellationToken::new();

    // Tiny bounded channel to guarantee backpressure drops during a burst.
    let cfg = SessionConfig {
        crdt_channel_capacity: 1,
        enable_edit_sim: false,
        datagram_interval: Duration::from_millis(50),
        ..Default::default()
    };

    let host_task = tokio::spawn(run_host_with_shutdown(
        host_ep.clone(),
        Arc::clone(&host_doc),
        cfg.clone(),
        Arc::clone(&host_metrics),
        shutdown.clone(),
    ));

    let join_ep = bind_local_endpoint(vec![], None, None).await;
    let join_doc = Arc::new(LoroDoc::new());
    let join_metrics = Arc::new(SessionMetrics::default());
    let join_task = tokio::spawn(run_join_with_config(
        join_ep.clone(),
        host_addr,
        Arc::clone(&join_doc),
        cfg,
        ReconnectConfig::default(),
        Arc::clone(&join_metrics),
        shutdown.clone(),
    ));

    // Wait for initial connection.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while host_metrics.sessions_accepted.load(Ordering::Relaxed) == 0
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(host_metrics.sessions_accepted.load(Ordering::Relaxed), 1);

    // Burst 150 commits synchronously to overflow the 1-slot bounded channel.
    for i in 0..150_i64 {
        host_doc
            .get_map("props")
            .insert(&format!("burst_{i}"), i)
            .unwrap();
        host_doc.commit();
    }

    // All 150 edits must converge on joiner via version-vector resync.
    assert!(
        wait_for_prop(&join_doc, "burst_149", 149, Duration::from_secs(5)).await,
        "joiner should converge on burst_149"
    );
    assert!(
        wait_for_prop(&join_doc, "burst_0", 0, Duration::from_secs(2)).await,
        "joiner should converge on burst_0"
    );
    assert!(
        wait_for_prop(&join_doc, "burst_75", 75, Duration::from_secs(2)).await,
        "joiner should converge on burst_75"
    );
    assert!(
        host_metrics.backpressure_drops.load(Ordering::Relaxed) > 0,
        "expected backpressure drops on 1-slot channel"
    );
    assert!(
        host_metrics.resyncs_triggered.load(Ordering::Relaxed) > 0,
        "expected version-vector resync to be triggered"
    );

    shutdown.cancel();
    let _ = join_task.await;
    let _ = host_task.await;
    host_ep.close().await;
    join_ep.close().await;
}

#[tokio::test]
async fn host_accepts_multiple_peers_and_joiner_reconnects_with_delta_sync() {
    // Fixed SecretKey + ephemeral bound port so we can restart the host at the same EndpointAddr.
    let host_key = SecretKey::from_bytes(&[9u8; 32]);
    let host_ep1 = bind_local_endpoint(
        vec![ALPN.to_vec()],
        Some(host_key.clone()),
        Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
    )
    .await;
    let host_addr: EndpointAddr = host_ep1.addr();
    let bound_port = host_addr
        .ip_addrs()
        .find_map(|sa| match sa {
            std::net::SocketAddr::V4(v4) => Some(v4.port()),
            _ => None,
        })
        .expect("host must have IPv4 socket addr");
    let host_sock = SocketAddrV4::new(Ipv4Addr::LOCALHOST, bound_port);

    let host_doc = init_host_doc().unwrap();
    let host_metrics = Arc::new(SessionMetrics::default());
    let host_shutdown1 = CancellationToken::new();

    let cfg = SessionConfig {
        enable_edit_sim: false,
        datagram_interval: Duration::from_millis(30),
        ..Default::default()
    };
    let reconnect_cfg = ReconnectConfig {
        initial_backoff: Duration::from_millis(50),
        max_backoff: Duration::from_millis(250),
        max_attempts: None,
    };

    let host_task1 = tokio::spawn(run_host_with_shutdown(
        host_ep1.clone(),
        Arc::clone(&host_doc),
        cfg.clone(),
        Arc::clone(&host_metrics),
        host_shutdown1.clone(),
    ));

    // Spawn 2 joiners to verify run_host loops endpoint.accept().await cleanly.
    let join1_ep = bind_local_endpoint(vec![], None, None).await;
    let join1_doc = Arc::new(LoroDoc::new());
    let join1_metrics = Arc::new(SessionMetrics::default());
    let join1_shutdown = CancellationToken::new();
    let join1_task = tokio::spawn(run_join_with_config(
        join1_ep.clone(),
        host_addr.clone(),
        Arc::clone(&join1_doc),
        cfg.clone(),
        reconnect_cfg.clone(),
        Arc::clone(&join1_metrics),
        join1_shutdown.clone(),
    ));

    let join2_ep = bind_local_endpoint(vec![], None, None).await;
    let join2_doc = Arc::new(LoroDoc::new());
    let join2_metrics = Arc::new(SessionMetrics::default());
    let join2_shutdown = CancellationToken::new();
    let join2_task = tokio::spawn(run_join_with_config(
        join2_ep.clone(),
        host_addr.clone(),
        Arc::clone(&join2_doc),
        cfg.clone(),
        reconnect_cfg,
        Arc::clone(&join2_metrics),
        join2_shutdown.clone(),
    ));

    host_doc.get_map("props").insert("initial", 1_i64).unwrap();
    host_doc.commit();

    assert!(
        wait_for_prop(&join1_doc, "initial", 1, Duration::from_secs(5)).await,
        "joiner 1 should receive initial host state"
    );
    assert!(
        wait_for_prop(&join2_doc, "initial", 1, Duration::from_secs(5)).await,
        "joiner 2 should receive initial host state"
    );
    assert!(
        host_metrics.sessions_accepted.load(Ordering::Relaxed) >= 2,
        "host should accept multiple concurrent peers"
    );

    // Stop joiner 2, then shut down host to simulate disconnect.
    join2_shutdown.cancel();
    let _ = join2_task.await;
    join2_ep.close().await;

    host_shutdown1.cancel();
    host_ep1.close().await;
    let _ = host_task1.await;
    drop(host_ep1);

    // Wait for joiner 1 to detect disconnect and enter reconnect backoff.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while join1_metrics.reconnect_count.load(Ordering::Relaxed) == 0
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        join1_metrics.reconnect_count.load(Ordering::Relaxed) >= 1,
        "joiner should exit datagram loop and attempt reconnect on host disconnect"
    );

    // Make offline edits on both host and joiner 1 while disconnected.
    host_doc
        .get_map("props")
        .insert("offline_host", 200_i64)
        .unwrap();
    host_doc.commit();
    join1_doc
        .get_map("props")
        .insert("offline_joiner", 300_i64)
        .unwrap();
    join1_doc.commit();

    // Restart host on the same SecretKey + port.
    let host_ep2 = bind_local_endpoint(vec![ALPN.to_vec()], Some(host_key), Some(host_sock)).await;
    let host_shutdown2 = CancellationToken::new();
    let host_task2 = tokio::spawn(run_host_with_shutdown(
        host_ep2.clone(),
        Arc::clone(&host_doc),
        cfg,
        Arc::clone(&host_metrics),
        host_shutdown2.clone(),
    ));

    // Both sides should converge via delta sync after reconnect.
    assert!(
        wait_for_prop(&join1_doc, "offline_host", 200, Duration::from_secs(5)).await,
        "joiner should receive offline host edits after reconnect"
    );
    assert!(
        wait_for_prop(&host_doc, "offline_joiner", 300, Duration::from_secs(5)).await,
        "host should receive offline joiner edits after reconnect"
    );

    join1_shutdown.cancel();
    host_shutdown2.cancel();
    let _ = join1_task.await;
    let _ = host_task2.await;
    join1_ep.close().await;
    host_ep2.close().await;
}

#[tokio::test]
async fn bind_local_endpoint_retries_transient_addr_in_use() {
    let occupied = std::net::UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .expect("bind temporary UDP socket");
    let occupied_addr = match occupied.local_addr().expect("temporary UDP local_addr") {
        std::net::SocketAddr::V4(v4) => v4,
        std::net::SocketAddr::V6(_) => panic!("expected IPv4 socket addr"),
    };

    let release_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(occupied);
    });

    let ep = bind_local_endpoint(vec![ALPN.to_vec()], None, Some(occupied_addr)).await;
    release_task.await.expect("release task panicked");
    ep.close().await;
}

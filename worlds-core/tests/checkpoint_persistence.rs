//! Integration tests for disk-backed `CheckpointStore`, automatic retention pruning,
//! crash-safe atomic persistence, `worlds-host` checkpoint CLI subcommands, and live
//! two-peer `DiffKind::CheckpointRestore` sync preserving editor revocations.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use iroh::SecretKey;
use iroh_relay::server::{
    testing::self_signed_tls_certs_and_config, CertConfig, RelayConfig as RelayServerConfig,
    RelayUrls, Server, ServerConfig, TlsConfig,
};
use iroh_relay::{RelayConfig, RelayMap};
use tokio::sync::Mutex;
use worlds_core::acl::Role;
use worlds_core::envelope::{DiffKind, SignedDiffEnvelope};
use worlds_core::identity::{
    load_hosted_world, save_hosted_world, Identity, CHECKPOINTS_DIR, CHECKPOINT_INDEX_FILE,
    WORLD_FILE,
};
use worlds_core::manifold::Manifold;
use worlds_core::net::{bind_relay_with_key, HostSession, PeerSession, MAX_PEERS};
use worlds_core::terrain::PlanetParams;
use worlds_core::verify::{verify_and_import_envelope, ImportOutcome, ModerationReason};
use worlds_core::world_doc::WorldDoc;
use worlds_core::{AuthorizedWorldCrdt, CheckpointStore, DEFAULT_MAX_AUTO_CHECKPOINTS};

const NOW: u64 = 1_750_000_000;

fn temp_state_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "linkpoint-worlds-cp-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn ephemeral_local_relay() -> (RelayMap, Server, iroh_relay::tls::CaTlsConfig) {
    let (certs, server_config) = self_signed_tls_certs_and_config();
    let https_listener =
        std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind ephemeral relay");
    let tls = TlsConfig::from_https_listener(https_listener, CertConfig::Manual { server_config })
        .expect("tls config");
    let relay_url = format!("https://{}", tls.https_bind_addr);
    let mut relay = RelayServerConfig::new((Ipv4Addr::LOCALHOST, 0));
    relay.tls = Some(tls);
    relay.key_cache_capacity = Some(1024);
    relay.relay_urls =
        Some(RelayUrls::new([relay_url.parse().expect("relay url")]).expect("relay urls"));
    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    config.quic = None;
    let server = Server::spawn(config).await.expect("spawn relay");
    let url: iroh::RelayUrl = relay_url.parse().expect("relay url parse");
    let map: RelayMap = RelayConfig::new(url, None).into();
    (
        map,
        server,
        iroh_relay::tls::CaTlsConfig::custom_roots(certs),
    )
}

#[test]
fn checkpoint_store_disk_round_trip_and_auto_retention_preserves_manual() {
    let state_dir = temp_state_dir("roundtrip");
    let mut store = CheckpointStore::open(&state_dir, 3).unwrap();

    // Save two manually named checkpoints and five automatic checkpoints.
    store
        .save_persisted("release-v1", 1, NOW, b"manual-v1".to_vec(), false)
        .unwrap();
    store
        .save_persisted(
            "before/grief..test",
            2,
            NOW + 1,
            b"manual-v2".to_vec(),
            false,
        )
        .unwrap();
    for i in 0..5u64 {
        store
            .save_persisted(
                format!("auto-{i}"),
                2,
                NOW + 10 + i,
                format!("auto-blob-{i}").into_bytes(),
                true,
            )
            .unwrap();
    }

    // Verify manifest and blobs live under state_dir/checkpoints/.
    let cp_dir = state_dir.join(CHECKPOINTS_DIR);
    assert!(cp_dir.join(CHECKPOINT_INDEX_FILE).exists());

    // Reload from disk: only the 3 newest auto checkpoints remain, while both manual
    // checkpoints (including the one with path-traversal characters) survive intact.
    let mut reloaded = CheckpointStore::open(&state_dir, 3).unwrap();
    let names: Vec<String> = reloaded.list().into_iter().map(|m| m.name).collect();
    assert_eq!(
        names,
        vec![
            "release-v1",
            "before/grief..test",
            "auto-2",
            "auto-3",
            "auto-4"
        ]
    );
    assert_eq!(
        reloaded.get("release-v1").as_deref(),
        Some(b"manual-v1".as_slice())
    );
    assert_eq!(
        reloaded.get("before/grief..test").as_deref(),
        Some(b"manual-v2".as_slice())
    );
    assert_eq!(reloaded.get("auto-0"), None);
    assert_eq!(reloaded.get("auto-1"), None);
    assert_eq!(
        reloaded.get("auto-4").as_deref(),
        Some(b"auto-blob-4".as_slice())
    );

    // Explicit deletion removes a manual checkpoint from disk as well.
    assert!(reloaded.delete("release-v1").unwrap());
    let reloaded_again = CheckpointStore::open(&state_dir, 3).unwrap();
    assert_eq!(reloaded_again.get("release-v1"), None);
    assert_eq!(
        reloaded_again.get("before/grief..test").as_deref(),
        Some(b"manual-v2".as_slice())
    );

    let _ = std::fs::remove_dir_all(&state_dir);
}

#[test]
fn simulated_crash_during_autosave_leaves_world_and_checkpoints_intact() {
    let state_dir = temp_state_dir("crash-safe");
    let owner = "owner-pubkey";
    let mut world = WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "Safe World",
        owner,
    );
    world.grant_editor("editor-a");
    world
        .spawn_object(
            None,
            "blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            [1.0, 64.0, 2.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            owner,
        )
        .unwrap();
    save_hosted_world(&state_dir, &world).unwrap();

    let mut store = CheckpointStore::open(&state_dir, DEFAULT_MAX_AUTO_CHECKPOINTS).unwrap();
    store
        .save_persisted("safe-point", 1, NOW, world.export_snapshot(), false)
        .unwrap();

    // Simulate a sudden crash mid-write leaving truncated `.tmp` files next to both
    // `world.loro` and `checkpoints/index.json` + an unreferenced `.tmp` blob.
    std::fs::write(state_dir.join(format!("{WORLD_FILE}.tmp")), b"half-written").unwrap();
    let cp_dir = state_dir.join(CHECKPOINTS_DIR);
    std::fs::write(
        cp_dir.join(format!("{CHECKPOINT_INDEX_FILE}.tmp")),
        b"{truncated json",
    )
    .unwrap();
    std::fs::write(cp_dir.join("orphan-00000000.loro.tmp"), b"corrupt").unwrap();

    // Reloading world.loro and CheckpointStore succeeds with all prior data intact.
    let loaded_world = load_hosted_world(&state_dir)
        .unwrap()
        .expect("world.loro intact");
    assert_eq!(loaded_world.scene_entity_count(), 1);
    assert_eq!(loaded_world.editors(), vec!["editor-a".to_string()]);

    let loaded_store = CheckpointStore::open(&state_dir, DEFAULT_MAX_AUTO_CHECKPOINTS).unwrap();
    assert_eq!(loaded_store.list().len(), 1);
    assert!(loaded_store.get("safe-point").is_some());

    let _ = std::fs::remove_dir_all(&state_dir);
}

#[test]
fn authorized_crdt_disk_checkpoint_restore_preserves_revocations_and_blocks_non_host() {
    let state_dir = temp_state_dir("acl-disk");
    let host_sk = SecretKey::generate();
    let griefer_sk = SecretKey::generate();
    let observer_sk = SecretKey::generate();

    let mut host = AuthorizedWorldCrdt::new_host(host_sk, 42, 64.0).unwrap();
    host.attach_checkpoint_store(
        CheckpointStore::open(&state_dir, DEFAULT_MAX_AUTO_CHECKPOINTS).unwrap(),
    );
    let mut griefer = AuthorizedWorldCrdt::new_joiner(griefer_sk.clone(), host.host_id()).unwrap();
    let mut observer = AuthorizedWorldCrdt::new_joiner(observer_sk, host.host_id()).unwrap();

    host.spawn_object(
        None,
        "blake3:monument",
        [0.0, 64.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0],
        NOW,
    )
    .unwrap();
    let init_snap = host.export_authoritative_snapshot().unwrap();
    verify_and_import_envelope(&mut griefer, &init_snap, NOW).unwrap();
    verify_and_import_envelope(&mut observer, &init_snap, NOW).unwrap();

    // Save checkpoint to disk.
    host.save_checkpoint("clean-state", NOW).unwrap();

    // Promote griefer, let them place junk, then revoke them (acl_epoch 1 -> 2).
    let (tok, promote_env) = host
        .promote_to_builder(griefer.local_id(), 3600, NOW)
        .unwrap();
    verify_and_import_envelope(&mut griefer, &promote_env, NOW).unwrap();
    verify_and_import_envelope(&mut observer, &promote_env, NOW).unwrap();
    griefer.install_capability_token(tok, NOW).unwrap();

    let (_, junk_env) = griefer
        .spawn_object(
            None,
            "blake3:junk",
            [5.0, 64.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            NOW,
        )
        .unwrap();
    verify_and_import_envelope(&mut host, &junk_env, NOW).unwrap();
    verify_and_import_envelope(&mut observer, &junk_env, NOW).unwrap();

    let revoke_env = host.revoke_builder(griefer.local_id()).unwrap();
    verify_and_import_envelope(&mut observer, &revoke_env, NOW).unwrap();

    // Reload checkpoint store from disk on host to simulate crash/restart before restore.
    host.attach_checkpoint_store(
        CheckpointStore::open(&state_dir, DEFAULT_MAX_AUTO_CHECKPOINTS).unwrap(),
    );

    // Non-host peer forging a CheckpointRestore envelope MUST be rejected.
    let forged = SignedDiffEnvelope::sign(
        &griefer_sk,
        DiffKind::CheckpointRestore,
        observer.acl_epoch(),
        None,
        init_snap.diff_bytes.clone(),
    );
    let err = verify_and_import_envelope(&mut observer, &forged, NOW).unwrap_err();
    assert_eq!(
        err.reason,
        ModerationReason::HostOnlyOperation {
            kind: DiffKind::CheckpointRestore
        }
    );

    // Host restores from disk-backed checkpoint; observer applies host-signed restore.
    let restore_env = host.restore_checkpoint("clean-state").unwrap();
    assert_eq!(restore_env.kind, DiffKind::CheckpointRestore);
    let outcome = verify_and_import_envelope(&mut observer, &restore_env, NOW).unwrap();
    assert!(matches!(outcome, ImportOutcome::RestoredCheckpoint { .. }));
    assert_eq!(observer.doc.get_tree("scene").nodes().len(), 1);
    assert_eq!(observer.acl_epoch(), 2);
    assert_eq!(
        observer.acl_state().role_of(&griefer.local_id()),
        Role::Visitor
    );

    let _ = std::fs::remove_dir_all(&state_dir);
}

#[test]
fn worlds_host_cli_checkpoint_save_list_restore_preserves_editors() {
    let state_dir = temp_state_dir("cli");
    let owner = "owner-id";
    let mut world = WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "CLI World",
        owner,
    );
    world.grant_editor("trusted-editor");
    world
        .spawn_object(
            None,
            "blake3:1111111111111111111111111111111111111111111111111111111111111111",
            [0.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            owner,
        )
        .unwrap();
    save_hosted_world(&state_dir, &world).unwrap();

    let bin = env!("CARGO_BIN_EXE_worlds-host");

    // 1. Save named checkpoint via CLI.
    let save_out = Command::new(bin)
        .args([
            "checkpoint",
            "save",
            "baseline",
            "--state",
            state_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run worlds-host checkpoint save");
    assert!(
        save_out.status.success(),
        "save failed: {}",
        String::from_utf8_lossy(&save_out.stderr)
    );

    // 2. List checkpoints via CLI.
    let list_out = Command::new(bin)
        .args(["checkpoint", "list", "--state", state_dir.to_str().unwrap()])
        .output()
        .expect("run worlds-host checkpoint list");
    assert!(list_out.status.success());
    let list_stdout = String::from_utf8_lossy(&list_out.stdout);
    assert!(
        list_stdout.contains("baseline"),
        "expected 'baseline' in list output: {list_stdout}"
    );

    // 3. Mutate world (add junk object + revoke an editor -> only keep trusted-editor).
    world
        .spawn_object(
            None,
            "blake3:2222222222222222222222222222222222222222222222222222222222222222",
            [5.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            owner,
        )
        .unwrap();
    world.revoke_editor("trusted-editor");
    save_hosted_world(&state_dir, &world).unwrap();
    assert_eq!(
        load_hosted_world(&state_dir)
            .unwrap()
            .unwrap()
            .scene_entity_count(),
        2
    );

    // 4. Restore baseline via CLI: entity count reverts to 1 while revoked editor stays revoked.
    let restore_out = Command::new(bin)
        .args([
            "checkpoint",
            "restore",
            "baseline",
            "--state",
            state_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run worlds-host checkpoint restore");
    assert!(
        restore_out.status.success(),
        "restore failed: {}",
        String::from_utf8_lossy(&restore_out.stderr)
    );

    let restored = load_hosted_world(&state_dir)
        .unwrap()
        .expect("restored world.loro");
    assert_eq!(restored.scene_entity_count(), 1);
    assert!(
        restored.editors().is_empty(),
        "revoked editor must remain revoked after CLI restore"
    );

    let _ = std::fs::remove_dir_all(&state_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_host_session_checkpoint_restore_syncs_connected_peer_and_keeps_revocation() {
    let host_dir = temp_state_dir("live-host");
    let peer_dir = temp_state_dir("live-peer");

    let host_id = Identity::load_or_create(&host_dir, Some("Host")).unwrap();
    let peer_id = Identity::load_or_create(&peer_dir, Some("Peer")).unwrap();

    let (relay_map, _relay_server, ca_tls) = ephemeral_local_relay().await;
    let host_ep = bind_relay_with_key(
        relay_map.clone(),
        Some(ca_tls.clone()),
        Some(host_id.secret_key()),
    )
    .await
    .unwrap();
    let peer_ep = bind_relay_with_key(relay_map, Some(ca_tls), Some(peer_id.secret_key()))
        .await
        .unwrap();

    let mut world = WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "Live Rollback World",
        &host_id.id(),
    );
    world.grant_editor(&peer_id.id());
    world
        .spawn_object(
            None,
            "blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            [0.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            &host_id.id(),
        )
        .unwrap();

    // Save disk checkpoint with 1 entity.
    let mut cp_store = CheckpointStore::open(&host_dir, DEFAULT_MAX_AUTO_CHECKPOINTS).unwrap();
    cp_store
        .save_persisted("before_grief", 1, NOW, world.export_snapshot(), false)
        .unwrap();

    let world = Arc::new(Mutex::new(world));
    let world_for_save = world.clone();
    let save_dir = host_dir.clone();
    let on_change = Arc::new(move || {
        if let Ok(w) = world_for_save.try_lock() {
            let _ = save_hosted_world(&save_dir, &w);
        }
    });
    let host_session = HostSession::start(host_ep, world.clone(), MAX_PEERS, Some(on_change));
    let ticket = host_session.ticket();

    let peer_session = PeerSession::join(
        &peer_ep,
        &ticket,
        WorldDoc::from_doc(loro::LoroDoc::new()),
        Some("Peer"),
    )
    .await
    .unwrap();
    assert_eq!(peer_session.snapshot_entities, 1);

    // Peer adds an unwanted object while still an editor.
    let junk_diff = {
        let d = peer_session.doc.lock().await;
        d.spawn_object(
            None,
            "blake3:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            [4.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            &peer_id.id(),
        )
        .unwrap();
        d.export_snapshot()
    };
    let verdict = peer_session.send_diff(&junk_diff).await.unwrap();
    assert_eq!(verdict, "accepted");
    assert_eq!(world.lock().await.scene_entity_count(), 2);

    // Host revokes peer's editor access, then restores "before_grief" and broadcasts
    // host-signed DiffKind::CheckpointRestore.
    world.lock().await.revoke_editor(&peer_id.id());
    let snap = cp_store.get("before_grief").unwrap().to_vec();
    let env = host_session
        .restore_checkpoint(&host_id.secret_key(), &snap, 2)
        .await
        .unwrap();
    assert_eq!(env.kind, DiffKind::CheckpointRestore);
    assert_eq!(world.lock().await.scene_entity_count(), 1);
    assert!(!world.lock().await.can_write(&peer_id.id()));

    // Connected peer receives and verifies the signed restore and reverts to 1 entity.
    let mut converged = false;
    for _ in 0..50 {
        if peer_session.doc.lock().await.scene_entity_count() == 1 {
            converged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        converged,
        "connected peer did not converge to restored 1-entity state"
    );

    // Revoked peer cannot write again after rollback.
    let post_diff = {
        let d = peer_session.doc.lock().await;
        d.spawn_object(
            None,
            "blake3:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
            [9.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            &peer_id.id(),
        )
        .unwrap();
        d.export_snapshot()
    };
    let post_verdict = peer_session.send_diff(&post_diff).await.unwrap();
    assert_ne!(
        post_verdict, "accepted",
        "revoked editor must stay rejected after rollback"
    );

    peer_session.close().await;
    peer_ep.close().await;
    host_session.shutdown().await;
    let _ = std::fs::remove_dir_all(&host_dir);
    let _ = std::fs::remove_dir_all(&peer_dir);
}

#[test]
fn disk_backed_checkpoint_store_loads_blobs_lazily_and_handles_external_deletion() {
    let state_dir = temp_state_dir("lazy-open");
    let blob_size = 1024 * 1024;
    let payload_a = vec![0x11u8; blob_size];
    let payload_b = vec![0x22u8; blob_size];

    let mut store = CheckpointStore::open(&state_dir, DEFAULT_MAX_AUTO_CHECKPOINTS).unwrap();
    store
        .save_persisted("large-a", 1, NOW, payload_a.clone(), false)
        .unwrap();
    store.save("large-b", 2, NOW + 1, payload_b.clone());
    assert_eq!(
        store.resident_blob_bytes(),
        0,
        "disk-backed save_persisted and save must release snapshot buffers after persistence"
    );

    // Reopen from disk: metadata is populated from filesystem stats without reading blobs into RAM.
    let reopened = CheckpointStore::open(&state_dir, DEFAULT_MAX_AUTO_CHECKPOINTS).unwrap();
    assert_eq!(
        reopened.resident_blob_bytes(),
        0,
        "disk-backed open must not retain snapshot blobs in RAM"
    );
    let entries = reopened.list();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].snapshot_bytes_len, blob_size);
    assert_eq!(entries[1].snapshot_bytes_len, blob_size);

    // On-demand load returns exact bytes without retaining them in RAM.
    assert_eq!(reopened.load("large-a").unwrap(), Some(payload_a));
    assert_eq!(
        reopened.get("large-b").as_deref(),
        Some(payload_b.as_slice())
    );
    assert_eq!(reopened.resident_blob_bytes(), 0);

    // Deleting a .loro blob externally after open must return a clear I/O error on load/restore
    // without panicking.
    let blob_b_path = state_dir.join(CHECKPOINTS_DIR).join(&entries[1].file_name);
    std::fs::remove_file(&blob_b_path).unwrap();
    let err = reopened.load("large-b").unwrap_err();
    assert!(
        matches!(err, worlds_core::WorldError::Io(_)),
        "expected WorldError::Io for externally deleted blob, got: {err:?}"
    );
    assert_eq!(reopened.get("large-b"), None);

    // AuthorizedWorldCrdt::restore_checkpoint also surfaces the error cleanly without panicking.
    let mut host = AuthorizedWorldCrdt::new_host(SecretKey::generate(), 7, 64.0).unwrap();
    host.attach_checkpoint_store(reopened);
    let restore_err = host.restore_checkpoint("large-b").unwrap_err();
    assert!(
        matches!(restore_err, worlds_core::WorldError::Io(_)),
        "expected WorldError::Io on restore of deleted blob, got: {restore_err:?}"
    );

    // If a manifest entry points to a directory rather than a regular file, open() skips it.
    std::fs::create_dir_all(&blob_b_path).unwrap();
    let skipped_dir_store =
        CheckpointStore::open(&state_dir, DEFAULT_MAX_AUTO_CHECKPOINTS).unwrap();
    let remaining: Vec<String> = skipped_dir_store
        .list()
        .into_iter()
        .map(|m| m.name)
        .collect();
    assert_eq!(remaining, vec!["large-a".to_string()]);

    let _ = std::fs::remove_dir_all(&state_dir);
}

#[test]
fn in_memory_checkpoint_store_retains_blobs_and_restores_without_disk() {
    let mut store = CheckpointStore::default();
    store.save("mem-cp", 1, NOW, b"in-memory-snapshot".to_vec());
    assert_eq!(store.resident_blob_bytes(), b"in-memory-snapshot".len());
    assert_eq!(
        store.get("mem-cp").as_deref(),
        Some(b"in-memory-snapshot".as_slice())
    );
    assert_eq!(
        store.load("mem-cp").unwrap(),
        Some(b"in-memory-snapshot".to_vec())
    );
}

#[test]
fn save_manual_default_latest_checkpoint_and_legacy_manifest_without_acl_epoch() {
    let state_dir = temp_state_dir("manual-legacy");
    let mut store = CheckpointStore::open(&state_dir, DEFAULT_MAX_AUTO_CHECKPOINTS).unwrap();
    assert!(store.latest_checkpoint().is_none());

    let first = store
        .save_manual_default(0, NOW, b"snap-1".to_vec())
        .unwrap();
    assert_eq!(first.name, format!("manual-{NOW}"));
    assert!(!first.automatic);

    let second = store
        .save_manual_default(0, NOW, b"snap-2".to_vec())
        .unwrap();
    assert_eq!(second.name, format!("manual-{NOW}-1"));
    assert!(!second.automatic);

    assert_eq!(
        store.latest_checkpoint(),
        Some((second.name.clone(), b"snap-2".to_vec()))
    );

    // Overwrite index.json with a legacy manifest omitting `acl_epoch` and using a custom file_name.
    let cp_dir = state_dir.join(CHECKPOINTS_DIR);
    let legacy_blob = b"legacy-blob-bytes";
    std::fs::write(cp_dir.join("old-fnv-12345678.loro"), legacy_blob).unwrap();
    let legacy_json = format!(
        r#"{{
  "version": 1,
  "latest_name": "old-manual",
  "max_auto_checkpoints": 20,
  "entries": [
    {{"name": "old-manual", "created_at_unix_secs": 1700000001, "snapshot_bytes_len": {}, "automatic": false, "file_name": "old-fnv-12345678.loro"}}
  ]
}}"#,
        legacy_blob.len()
    );
    std::fs::write(cp_dir.join(CHECKPOINT_INDEX_FILE), legacy_json).unwrap();

    let reloaded = CheckpointStore::open(&state_dir, DEFAULT_MAX_AUTO_CHECKPOINTS).unwrap();
    let meta = reloaded.get_meta("old-manual").expect("legacy meta");
    assert_eq!(meta.acl_epoch, 0);
    assert_eq!(meta.file_name, "old-fnv-12345678.loro");
    assert_eq!(
        reloaded.latest_checkpoint(),
        Some(("old-manual".to_string(), legacy_blob.to_vec()))
    );

    let _ = std::fs::remove_dir_all(&state_dir);
}

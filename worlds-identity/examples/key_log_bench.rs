//! Release benchmark for `KeyStateLog` and `FederatedWorldNode` scaling at
//! N=10, N=50, and N=200 entries.
//!
//! Run with:
//! `cargo run --release -p worlds-identity --example key_log_bench`

use std::hint::black_box;
use std::time::{Duration, Instant};
use worlds_identity::crypto::blake3::blake3_hash;
use worlds_identity::crypto::ed25519::Ed25519Keypair;
use worlds_identity::federation::{
    mint_purchase_receipt, publish_key_log, AssetProvenance, FederatedWorldNode, InMemoryBlobStore,
};
use worlds_identity::key_log::{
    CreatorKeyGrant, DeviceGrant, DevicePlatform, KeyStateEvent, KeyStateLog,
};

fn bench_n(n: usize) {
    let root = Ed25519Keypair::from_seed([1u8; 32]);
    let initial_dev = Ed25519Keypair::from_seed([2u8; 32]);
    let creator_sub = Ed25519Keypair::from_seed([3u8; 32]);
    let buyer_did = Ed25519Keypair::from_seed([4u8; 32]).to_did_key();

    let build_start = Instant::now();
    let mut log = KeyStateLog::create_genesis(
        &root,
        DeviceGrant {
            endpoint_id: initial_dev.public_key(),
            label: "Desktop-0".to_string(),
            platform: DevicePlatform::Desktop,
        },
        1_700_000_000,
    );
    log.append_signed(
        &root,
        KeyStateEvent::AuthorizeCreatorKey {
            creator_key: CreatorKeyGrant {
                signing_pubkey: creator_sub.public_key(),
                label: "Creator-v1".to_string(),
            },
        },
        1_700_000_001,
    )
    .unwrap();

    for i in 2..n {
        let mut seed = [0u8; 32];
        seed[0..8].copy_from_slice(&(i as u64).to_le_bytes());
        let dev = Ed25519Keypair::from_seed(seed);
        log.append_signed(
            &root,
            KeyStateEvent::AuthorizeDevice {
                device: DeviceGrant {
                    endpoint_id: dev.public_key(),
                    label: format!("Device-{i}"),
                    platform: DevicePlatform::Android,
                },
            },
            1_700_000_000 + i as u64,
        )
        .unwrap();
    }
    let cumulative_build = build_start.elapsed();

    let mut store = InMemoryBlobStore::new();
    let ann = publish_key_log(&mut store, &log);
    let mut node = FederatedWorldNode::new();
    node.sync_from_announcement(&ann, &store).unwrap();

    let provenance = AssetProvenance::sign(
        log.root_did().to_string(),
        b"glb-bench-asset",
        "CC-BY-4.0".to_string(),
        &creator_sub,
        1,
        1_700_000_005,
    );
    let receipt = mint_purchase_receipt(
        "rcpt-bench".to_string(),
        buyer_did.clone(),
        log.root_did().to_string(),
        blake3_hash(b"glb-bench-asset"),
        &creator_sub,
        1,
        1_700_000_006,
    );

    let view_iters = 500;
    let t = Instant::now();
    for _ in 0..view_iters {
        black_box(log.view());
    }
    let view_per = t.elapsed() / view_iters;

    let admit_iters = 5000;
    let t = Instant::now();
    for _ in 0..admit_iters {
        assert!(black_box(node.admit_endpoint(log.root_did(), &initial_dev.public_key())).is_ok());
    }
    let admit_per = t.elapsed() / admit_iters;

    let prov_iters = 50;
    let t = Instant::now();
    for _ in 0..prov_iters {
        assert!(black_box(node.verify_asset_provenance(&provenance)).is_ok());
    }
    let prov_per = t.elapsed() / prov_iters;

    let rcpt_iters = 50;
    let t = Instant::now();
    for _ in 0..rcpt_iters {
        assert!(black_box(node.verify_purchase_receipt(&receipt, &buyer_did)).is_ok());
    }
    let rcpt_per = t.elapsed() / rcpt_iters;

    // Single verify_and_push at length N
    let extra_dev = Ed25519Keypair::from_seed([0xEE; 32]);
    let candidate = log.build_signed_entry(
        &root,
        KeyStateEvent::AuthorizeDevice {
            device: DeviceGrant {
                endpoint_id: extra_dev.public_key(),
                label: "Extra-Device".to_string(),
                platform: DevicePlatform::Ios,
            },
        },
        1_700_001_000,
    );
    let mut push_log = log.clone();
    let t = Instant::now();
    push_log.verify_and_push(candidate).unwrap();
    let push_one = t.elapsed();

    // 1-entry sync_from_announcement at length N
    let ann_plus_one = publish_key_log(&mut store, &push_log);
    let t = Instant::now();
    let added = node.sync_from_announcement(&ann_plus_one, &store).unwrap();
    let sync_one = t.elapsed();
    assert_eq!(added, 1);

    println!(
        "N={n:>3} | build={:>8.3}ms | view={:>8.3}us | admit={:>7.3}us | provenance={:>7.3}ms | receipt={:>7.3}ms | push_1={:>7.3}ms | sync_1={:>7.3}ms",
        ms(cumulative_build),
        us(view_per),
        us(admit_per),
        ms(prov_per),
        ms(rcpt_per),
        ms(push_one),
        ms(sync_one),
    );
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1_000.0
}

fn us(d: Duration) -> f64 {
    d.as_secs_f64() * 1_000_000.0
}

fn main() {
    for n in [10, 50, 200] {
        bench_n(n);
    }
}

//! Release benchmark comparing uncached `LocalWasmSandbox::execute_verified`
//! against cached `LocalWasmSandbox::execute_compiled` and the unified
//! `InteractiveItemRuntime::execute_escrow_action` (creator-retired escrow
//! sandbox) across 330 B, 16 KiB, 64 KiB, and 256 KiB WASM modules, plus a
//! 10-item 64 KiB per-frame workload.

use std::time::Instant;

use worlds_core::abi::{HudStateDescriptor, VehicleKinematicParams};
use worlds_core::identity::{DidKeypair, EscrowBundle, WasmModuleKind};
use worlds_core::manifest::{
    build_signed_manifest, LocalBehaviorDescriptor, LocalBehaviorKind, PhysicsModule,
    RemoteWasmEndpoint, Sha256KeyedVerifier,
};
use worlds_core::manifold::SphereManifold;
use worlds_core::sandbox::{LocalWasmSandbox, SandboxLimits};
use worlds_core::InteractiveItemRuntime;

/// Builds a valid vehicle steering WASM module padded with `extra_funcs`
/// helper functions so compiled bytecode reaches the requested target size.
fn build_vehicle_wasm(extra_funcs: usize) -> Vec<u8> {
    let mut wat = String::from(
        r#"
        (module
          (import "env" "host_read_input" (func $read_input (param i32 i32) (result i32)))
          (import "env" "host_read_state" (func $read_state (param i32 i32) (result i32)))
          (import "env" "host_write_output" (func $write_output (param i32 i32) (result i32)))
          (import "env" "host_set_state" (func $set_state (param i32 i32) (result i32)))
          (memory (export "memory") 1)
          (func (export "on_action") (param $in_len i32) (param $st_len i32) (result i32)
            (local $heading i32)
            (local $delta i32)
            (i32.store (i32.const 0) (i32.const 0))
            (drop (call $read_state (i32.const 0) (i32.const 4)))
            (local.set $heading (i32.load (i32.const 0)))
            (if (i32.gt_s (local.get $in_len) (i32.const 0))
              (then
                (drop (call $read_input (i32.const 64) (local.get $in_len)))
                (local.set $delta
                  (i32.load8_s (i32.add (i32.const 64) (i32.sub (local.get $in_len) (i32.const 1)))))
                (local.set $heading
                  (i32.add (local.get $heading) (i32.mul (local.get $delta) (i32.const 5))))
              )
            )
            (i32.store (i32.const 0) (local.get $heading))
            (drop (call $set_state (i32.const 0) (i32.const 4)))
            (drop (call $write_output (i32.const 0) (i32.const 4)))
            (i32.const 4)
          )
        "#,
    );

    for i in 0..extra_funcs {
        wat.push_str(&format!(
            "(func $pad_{i} (param $x i32) (result i32) (i32.add (i32.mul (local.get $x) (i32.const 3)) (i32.const {i})))\n"
        ));
    }
    wat.push_str(")\n");

    wat::parse_str(&wat).expect("valid padded vehicle WAT")
}

fn make_escrow_runtime(
    numeric_id: u64,
    item_id: &str,
    creator: &DidKeypair,
    buyer: &DidKeypair,
    wasm_bytes: Vec<u8>,
) -> InteractiveItemRuntime {
    let manifest = build_signed_manifest(
        numeric_id,
        [42u8; 32],
        [7u8; 32],
        LocalBehaviorDescriptor {
            kind: LocalBehaviorKind::Vehicle,
            tick_rate_hz: 60,
            physics_module: PhysicsModule::AnalyticManifold,
            vehicle: VehicleKinematicParams::default(),
            hud: HudStateDescriptor::default(),
        },
        RemoteWasmEndpoint::default_for("iroh:creator-retired", [0xAA; 32]),
    );
    let mut rt = InteractiveItemRuntime::load(
        manifest,
        &Sha256KeyedVerifier,
        &[7u8; 32],
        1_000_000,
        SphereManifold::new(64.0),
        100,
    )
    .expect("valid manifest");

    let receipt = creator.sign_ownership_receipt(item_id, buyer.did(), 900_000);
    let archival = creator.sign_wasm_module(item_id, WasmModuleKind::EscrowArchival, 1, wasm_bytes);
    let grant = creator.sign_retirement_grant(
        item_id,
        archival.blake3_hash,
        Some(buyer.did().to_string()),
        950_000,
        "Creator retired",
    );
    let bundle = EscrowBundle {
        archival_module: archival,
        retirement_grant: grant,
    };
    rt.activate_escrow_bundle(
        item_id,
        creator.did(),
        &bundle,
        Some(&receipt),
        SandboxLimits::default(),
        1_000_000,
    )
    .expect("valid escrow bundle");
    rt
}

fn main() {
    let creator = DidKeypair::from_secret_bytes([42u8; 32]);
    let buyer = DidKeypair::from_secret_bytes([7u8; 32]);
    let sandbox = LocalWasmSandbox::new(SandboxLimits::default());

    // Target module sizes: ~330 B, ~16 KiB, ~64 KiB, ~256 KiB.
    let cases: &[(&str, usize, usize, usize)] = &[
        ("330 B", 0, 200, 2_000),
        ("16 KiB", 550, 100, 2_000),
        ("64 KiB", 2_200, 50, 2_000),
        ("256 KiB", 8_900, 20, 1_000),
    ];

    println!("=== LocalWasmSandbox & InteractiveItemRuntime Escrow Per-Tick Benchmark ===");
    println!(
        "{:<10} {:>10} {:>14} {:>14} {:>14} {:>10}",
        "Profile", "WASM Bytes", "Uncached(us)", "Compiled(us)", "Runtime(us)", "Speedup"
    );

    let mut wasm_64k = Vec::new();

    for (idx, &(label, extra_funcs, uncached_iters, cached_iters)) in cases.iter().enumerate() {
        let wasm_bytes = build_vehicle_wasm(extra_funcs);
        if label == "64 KiB" {
            wasm_64k = wasm_bytes.clone();
        }
        let item_id = format!("bench-item-{extra_funcs}");
        let signed = creator.sign_wasm_module(
            &item_id,
            WasmModuleKind::EscrowArchival,
            1,
            wasm_bytes.clone(),
        );

        // 1. Uncached execute_verified
        let mut state = 0i32.to_le_bytes().to_vec();
        let t0 = Instant::now();
        for _ in 0..uncached_iters {
            let out = sandbox
                .execute_verified(
                    &signed,
                    &item_id,
                    creator.did(),
                    WasmModuleKind::EscrowArchival,
                    b"steer:\x01",
                    &state,
                )
                .unwrap();
            state = out.new_state;
        }
        let uncached_us = t0.elapsed().as_secs_f64() * 1_000_000.0 / uncached_iters as f64;

        // 2. Cached execute_compiled
        let compiled = sandbox
            .compile_verified(
                &signed,
                &item_id,
                creator.did(),
                WasmModuleKind::EscrowArchival,
            )
            .unwrap();
        let mut state = 0i32.to_le_bytes().to_vec();
        let t1 = Instant::now();
        for _ in 0..cached_iters {
            let out = sandbox
                .execute_compiled(&compiled, b"steer:\x01", &state)
                .unwrap();
            state = out.new_state;
        }
        let compiled_us = t1.elapsed().as_secs_f64() * 1_000_000.0 / cached_iters as f64;

        // 3. Cached InteractiveItemRuntime::execute_escrow_action
        let mut runtime =
            make_escrow_runtime(100 + idx as u64, &item_id, &creator, &buyer, wasm_bytes);
        let initial_writes = runtime.escrow_state().unwrap().checkpoints.total_writes();

        let t2 = Instant::now();
        for _ in 0..cached_iters {
            let _ = runtime.execute_escrow_action("steer", &[1]).unwrap();
        }
        let runtime_us = t2.elapsed().as_secs_f64() * 1_000_000.0 / cached_iters as f64;
        let escrow = runtime.escrow_state().unwrap();
        assert_eq!(escrow.sandbox.compile_count(), 1);
        assert_eq!(escrow.checkpoints.total_writes(), initial_writes);

        let speedup = uncached_us / runtime_us;
        println!(
            "{:<10} {:>10} {:>14.1} {:>14.1} {:>14.1} {:>9.1}x",
            label,
            signed.wasm_bytes.len(),
            uncached_us,
            compiled_us,
            runtime_us,
            speedup
        );
    }

    // 10 active 64 KiB escrow items executing one tick per frame.
    let mut runtimes: Vec<InteractiveItemRuntime> = (0..10)
        .map(|i| {
            let id = format!("frame-item-{i}");
            make_escrow_runtime(200 + i as u64, &id, &creator, &buyer, wasm_64k.clone())
        })
        .collect();
    let initial_writes: Vec<u64> = runtimes
        .iter()
        .map(|r| r.escrow_state().unwrap().checkpoints.total_writes())
        .collect();

    let frames = 200;
    let t_frame = Instant::now();
    for _ in 0..frames {
        for rt in &mut runtimes {
            let _ = rt.execute_escrow_action("steer", &[1]).unwrap();
        }
    }
    let frame_ms = t_frame.elapsed().as_secs_f64() * 1_000.0 / frames as f64;
    let budget_pct = (frame_ms / 16.67) * 100.0;
    println!();
    println!(
        "10 active {} B escrow items (1 tick/frame): {:.3} ms/frame ({:.2}% of 16.67 ms 60 Hz budget)",
        wasm_64k.len(),
        frame_ms,
        budget_pct
    );
    for (rt, &w0) in runtimes.iter().zip(initial_writes.iter()) {
        let escrow = rt.escrow_state().unwrap();
        assert_eq!(escrow.sandbox.compile_count(), 1);
        assert_eq!(escrow.checkpoints.total_writes(), w0);
    }
}

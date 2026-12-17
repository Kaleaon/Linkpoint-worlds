//! Release benchmark comparing uncached `LocalWasmSandbox::execute_verified`
//! against cached `LocalWasmSandbox::execute_compiled` and
//! `HybridScriptRuntime::execute_action` across 330 B, 16 KiB, 64 KiB, and
//! 256 KiB WASM modules, plus a 10-item 64 KiB per-frame workload.

use std::sync::Arc;
use std::time::Instant;

use worlds_core::identity::{DidKeypair, InteractiveItemPackage, WasmModuleKind};
use worlds_core::protocol::{ProtocolError, ScriptRpcTransport};
use worlds_core::runtime::{Clock, HybridScriptRuntime, ScriptRuntimeConfig};
use worlds_core::sandbox::{LocalWasmSandbox, SandboxLimits};

struct FixedClock;

impl Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        1_000_000
    }
}

struct OfflineTransport;

impl ScriptRpcTransport for OfflineTransport {
    async fn exchange_frame(
        &self,
        _endpoint_id: &str,
        _frame_bytes: Vec<u8>,
    ) -> Result<Vec<u8>, ProtocolError> {
        Err(ProtocolError::Transport("offline".into()))
    }
}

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

fn main() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let creator = DidKeypair::from_secret_bytes([42u8; 32]);
    let sandbox = LocalWasmSandbox::new(SandboxLimits::default());

    // Target module sizes: ~330 B, ~16 KiB, ~64 KiB, ~256 KiB.
    let cases: &[(&str, usize, usize, usize)] = &[
        ("330 B", 0, 200, 2_000),
        ("16 KiB", 550, 100, 2_000),
        ("64 KiB", 2_200, 50, 2_000),
        ("256 KiB", 8_900, 20, 1_000),
    ];

    println!("=== LocalWasmSandbox & HybridScriptRuntime Per-Tick Benchmark ===");
    println!(
        "{:<10} {:>10} {:>14} {:>14} {:>14} {:>10}",
        "Profile", "WASM Bytes", "Uncached(us)", "Compiled(us)", "Runtime(us)", "Speedup"
    );

    let mut wasm_64k = Vec::new();

    for &(label, extra_funcs, uncached_iters, cached_iters) in cases {
        let wasm_bytes = build_vehicle_wasm(extra_funcs);
        if label == "64 KiB" {
            wasm_64k = wasm_bytes.clone();
        }
        let item_id = format!("bench-item-{extra_funcs}");
        let signed =
            creator.sign_wasm_module(&item_id, WasmModuleKind::LocalFallback, 1, wasm_bytes);

        // 1. Uncached execute_verified
        let mut state = 0i32.to_le_bytes().to_vec();
        let t0 = Instant::now();
        for _ in 0..uncached_iters {
            let out = sandbox
                .execute_verified(
                    &signed,
                    &item_id,
                    creator.did(),
                    WasmModuleKind::LocalFallback,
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
                WasmModuleKind::LocalFallback,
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

        // 3. Cached HybridScriptRuntime::execute_action in LocalFallback mode
        let mut runtime = HybridScriptRuntime::new(
            ScriptRuntimeConfig::default(),
            Arc::new(OfflineTransport),
            Arc::new(FixedClock),
        );
        runtime
            .register_item(InteractiveItemPackage {
                item_id: item_id.clone(),
                display_name: "Bench Rover".into(),
                creator_did: creator.did().to_string(),
                remote_endpoint_id: None,
                fallback_module: Some(signed.clone()),
                ownership_receipt: None,
                escrow_bundle: None,
            })
            .unwrap();

        let t2 = Instant::now();
        rt.block_on(async {
            for _ in 0..cached_iters {
                let _ = runtime
                    .execute_action(&item_id, "steer", &[1])
                    .await
                    .unwrap();
            }
        });
        let runtime_us = t2.elapsed().as_secs_f64() * 1_000_000.0 / cached_iters as f64;
        assert_eq!(runtime.sandbox().compile_count(), 1);
        assert_eq!(runtime.checkpoint_store().total_writes(), 0);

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

    // 10 active 64 KiB items executing one tick per frame.
    let mut runtime = HybridScriptRuntime::new(
        ScriptRuntimeConfig::default(),
        Arc::new(OfflineTransport),
        Arc::new(FixedClock),
    );
    let item_ids: Vec<String> = (0..10).map(|i| format!("frame-item-{i}")).collect();
    for id in &item_ids {
        let signed =
            creator.sign_wasm_module(id, WasmModuleKind::LocalFallback, 1, wasm_64k.clone());
        runtime
            .register_item(InteractiveItemPackage {
                item_id: id.clone(),
                display_name: format!("Rover {id}"),
                creator_did: creator.did().to_string(),
                remote_endpoint_id: None,
                fallback_module: Some(signed),
                ownership_receipt: None,
                escrow_bundle: None,
            })
            .unwrap();
    }

    let frames = 200;
    let t_frame = Instant::now();
    rt.block_on(async {
        for _ in 0..frames {
            for id in &item_ids {
                let _ = runtime.execute_action(id, "steer", &[1]).await.unwrap();
            }
        }
    });
    let frame_ms = t_frame.elapsed().as_secs_f64() * 1_000.0 / frames as f64;
    let budget_pct = (frame_ms / 16.67) * 100.0;
    println!();
    println!(
        "10 active {} B items (1 tick/frame): {:.3} ms/frame ({:.2}% of 16.67 ms 60 Hz budget)",
        wasm_64k.len(),
        frame_ms,
        budget_pct
    );
    assert_eq!(runtime.sandbox().compile_count(), 10);
    assert_eq!(runtime.checkpoint_store().total_writes(), 0);
}

//! Strictly sandboxed local WebAssembly execution engine for verified fallback
//! and escrow archival modules.
//!
//! Enforces:
//! - Creator DID signature + BLAKE3 integrity verification prior to compilation.
//! - Deterministic CPU metering via `wasmi` fuel limits.
//! - Hard linear memory cap via `wasmi::StoreLimits`.
//! - Minimal safe host API allowlist (no WASI, filesystem, or network access).

use crate::identity::{IdentityError, SignedWasmModule, WasmModuleKind};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;
use wasmi::{Caller, Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

/// Resource limits applied to every local fallback / archival WASM invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxLimits {
    /// Maximum `wasmi` fuel units per invocation (prevents infinite loops / CPU stalls).
    pub max_fuel: u64,
    /// Maximum linear memory size in bytes (prevents memory exhaustion).
    pub max_memory_bytes: usize,
    /// Maximum output buffer size in bytes written by a single invocation.
    pub max_output_bytes: usize,
    /// Maximum persisted state buffer size in bytes written by a single invocation.
    pub max_state_bytes: usize,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            max_fuel: 200_000,
            max_memory_bytes: 2 * 1024 * 1024, // 2 MiB hard cap
            max_output_bytes: 16 * 1024,
            max_state_bytes: 4 * 1024,
        }
    }
}

/// Errors produced by the local WASM fallback sandbox.
#[derive(Debug, Error)]
pub enum SandboxError {
    #[error("module verification failed before execution: {0}")]
    VerificationFailed(#[from] IdentityError),
    #[error("WASM compilation or instantiation failed: {0}")]
    WasmError(String),
    #[error("WASM execution trapped (CPU fuel exhausted or memory limit reached): {0}")]
    ExecutionTrapped(String),
    #[error("missing required guest export '{0}'")]
    MissingExport(&'static str),
    #[error("guest module returned error code {0}")]
    GuestErrorCode(i32),
}

/// Result returned from a single sandboxed fallback invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxOutput {
    pub output: Vec<u8>,
    pub new_state: Vec<u8>,
    pub fuel_consumed: u64,
}

struct HostState {
    limits: StoreLimits,
    input: Vec<u8>,
    state: Vec<u8>,
    output: Vec<u8>,
    max_output_bytes: usize,
    max_state_bytes: usize,
}

/// Opaque handle to a cryptographically verified and pre-compiled WASM module.
///
/// Can only be constructed via [`LocalWasmSandbox::compile_verified`], which
/// enforces DID signature and BLAKE3 content verification before compilation.
#[derive(Debug, Clone)]
pub struct VerifiedWasmModule {
    module: Module,
    item_id: String,
    creator_did: String,
    kind: WasmModuleKind,
    blake3_hash: [u8; 32],
}

impl VerifiedWasmModule {
    pub fn item_id(&self) -> &str {
        &self.item_id
    }

    pub fn creator_did(&self) -> &str {
        &self.creator_did
    }

    pub fn kind(&self) -> WasmModuleKind {
        self.kind
    }

    pub fn blake3_hash(&self) -> &[u8; 32] {
        &self.blake3_hash
    }
}

/// Sandboxed local WASM runner using `wasmi` with fuel and memory limits.
pub struct LocalWasmSandbox {
    engine: Engine,
    linker: Linker<HostState>,
    limits: SandboxLimits,
    compile_count: AtomicU64,
}

impl LocalWasmSandbox {
    /// Creates a new sandbox configured with fuel metering, strict resource caps,
    /// and a pre-registered safe host API linker.
    pub fn new(limits: SandboxLimits) -> Self {
        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let mut linker = <Linker<HostState>>::new(&engine);
        register_safe_host_api(&mut linker)
            .expect("safe host API registration must succeed on a fresh linker");
        Self {
            engine,
            linker,
            limits,
            compile_count: AtomicU64::new(0),
        }
    }

    pub fn limits(&self) -> SandboxLimits {
        self.limits
    }

    /// Total number of modules verified and compiled by this sandbox instance.
    pub fn compile_count(&self) -> u64 {
        self.compile_count.load(Ordering::Relaxed)
    }

    /// Verifies `signed_module` against `expected_item_id`, `expected_creator_did`,
    /// and `expected_kind`, then compiles the WASM bytecode into an opaque
    /// [`VerifiedWasmModule`] handle for reuse across ticks.
    pub fn compile_verified(
        &self,
        signed_module: &SignedWasmModule,
        expected_item_id: &str,
        expected_creator_did: &str,
        expected_kind: WasmModuleKind,
    ) -> Result<VerifiedWasmModule, SandboxError> {
        // Hard guardrail: ALWAYS verify DID signature + BLAKE3 hash before touching bytes.
        signed_module.verify(expected_item_id, expected_creator_did, expected_kind)?;

        let module = Module::new(&self.engine, &signed_module.wasm_bytes)
            .map_err(|e| SandboxError::WasmError(e.to_string()))?;

        self.compile_count.fetch_add(1, Ordering::Relaxed);

        Ok(VerifiedWasmModule {
            module,
            item_id: signed_module.item_id.clone(),
            creator_did: signed_module.creator_did.clone(),
            kind: signed_module.kind,
            blake3_hash: signed_module.blake3_hash,
        })
    }

    /// Executes a pre-verified [`VerifiedWasmModule`] inside a fresh fuel- and
    /// memory-limited `wasmi` store using the sandbox's pre-registered host linker.
    pub fn execute_compiled(
        &self,
        compiled: &VerifiedWasmModule,
        action_input: &[u8],
        current_state: &[u8],
    ) -> Result<SandboxOutput, SandboxError> {
        let store_limits = StoreLimitsBuilder::new()
            .memory_size(self.limits.max_memory_bytes)
            .instances(1)
            .tables(2)
            .memories(1)
            .build();

        let host_state = HostState {
            limits: store_limits,
            input: action_input.to_vec(),
            state: current_state.to_vec(),
            output: Vec::new(),
            max_output_bytes: self.limits.max_output_bytes,
            max_state_bytes: self.limits.max_state_bytes,
        };

        let mut store = Store::new(&self.engine, host_state);
        store.limiter(|data| &mut data.limits);
        store
            .set_fuel(self.limits.max_fuel)
            .map_err(|e| SandboxError::WasmError(e.to_string()))?;

        let instance = self
            .linker
            .instantiate(&mut store, &compiled.module)
            .map_err(|e| SandboxError::WasmError(e.to_string()))?
            .start(&mut store)
            .map_err(|e| SandboxError::ExecutionTrapped(e.to_string()))?;

        let on_action = instance
            .get_typed_func::<(i32, i32), i32>(&store, "on_action")
            .map_err(|_| SandboxError::MissingExport("on_action"))?;

        let rc = on_action
            .call(
                &mut store,
                (action_input.len() as i32, current_state.len() as i32),
            )
            .map_err(|e| SandboxError::ExecutionTrapped(e.to_string()))?;

        if rc < 0 {
            return Err(SandboxError::GuestErrorCode(rc));
        }

        let remaining_fuel = store.get_fuel().unwrap_or(0);
        let fuel_consumed = self.limits.max_fuel.saturating_sub(remaining_fuel);
        let data = store.into_data();

        Ok(SandboxOutput {
            output: data.output,
            new_state: data.state,
            fuel_consumed,
        })
    }

    /// Verifies `signed_module` against `expected_item_id`, `expected_creator_did`,
    /// and `expected_kind`, then executes `on_action(input_len, state_len) -> i32`
    /// inside a fresh fuel- and memory-limited `wasmi` store.
    ///
    /// Guest modules may ONLY import the safe `env` host functions:
    /// - `env.host_read_input(dst_ptr: i32, max_len: i32) -> i32`
    /// - `env.host_read_state(dst_ptr: i32, max_len: i32) -> i32`
    /// - `env.host_write_output(src_ptr: i32, len: i32) -> i32`
    /// - `env.host_set_state(src_ptr: i32, len: i32) -> i32`
    ///
    /// Any other import (e.g., WASI, filesystem, sockets) fails instantiation.
    pub fn execute_verified(
        &self,
        signed_module: &SignedWasmModule,
        expected_item_id: &str,
        expected_creator_did: &str,
        expected_kind: WasmModuleKind,
        action_input: &[u8],
        current_state: &[u8],
    ) -> Result<SandboxOutput, SandboxError> {
        let compiled = self.compile_verified(
            signed_module,
            expected_item_id,
            expected_creator_did,
            expected_kind,
        )?;
        self.execute_compiled(&compiled, action_input, current_state)
    }
}

fn register_safe_host_api(linker: &mut Linker<HostState>) -> Result<(), SandboxError> {
    linker
        .func_wrap(
            "env",
            "host_read_input",
            |mut caller: Caller<'_, HostState>, dst_ptr: i32, max_len: i32| -> i32 {
                if dst_ptr < 0 || max_len < 0 {
                    return -1;
                }
                let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
                    return -2;
                };
                let input = caller.data().input.clone();
                let n = input.len().min(max_len as usize);
                if mem
                    .write(&mut caller, dst_ptr as usize, &input[..n])
                    .is_err()
                {
                    return -3;
                }
                n as i32
            },
        )
        .map_err(|e| SandboxError::WasmError(e.to_string()))?;

    linker
        .func_wrap(
            "env",
            "host_read_state",
            |mut caller: Caller<'_, HostState>, dst_ptr: i32, max_len: i32| -> i32 {
                if dst_ptr < 0 || max_len < 0 {
                    return -1;
                }
                let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
                    return -2;
                };
                let state = caller.data().state.clone();
                let n = state.len().min(max_len as usize);
                if mem
                    .write(&mut caller, dst_ptr as usize, &state[..n])
                    .is_err()
                {
                    return -3;
                }
                n as i32
            },
        )
        .map_err(|e| SandboxError::WasmError(e.to_string()))?;

    linker
        .func_wrap(
            "env",
            "host_write_output",
            |mut caller: Caller<'_, HostState>, src_ptr: i32, len: i32| -> i32 {
                if src_ptr < 0 || len < 0 {
                    return -1;
                }
                let len = len as usize;
                if len > caller.data().max_output_bytes {
                    return -4;
                }
                let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
                    return -2;
                };
                let mut buf = vec![0u8; len];
                if mem.read(&caller, src_ptr as usize, &mut buf).is_err() {
                    return -3;
                }
                caller.data_mut().output = buf;
                len as i32
            },
        )
        .map_err(|e| SandboxError::WasmError(e.to_string()))?;

    linker
        .func_wrap(
            "env",
            "host_set_state",
            |mut caller: Caller<'_, HostState>, src_ptr: i32, len: i32| -> i32 {
                if src_ptr < 0 || len < 0 {
                    return -1;
                }
                let len = len as usize;
                if len > caller.data().max_state_bytes {
                    return -4;
                }
                let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
                    return -2;
                };
                let mut buf = vec![0u8; len];
                if mem.read(&caller, src_ptr as usize, &mut buf).is_err() {
                    return -3;
                }
                caller.data_mut().state = buf;
                len as i32
            },
        )
        .map_err(|e| SandboxError::WasmError(e.to_string()))?;

    Ok(())
}

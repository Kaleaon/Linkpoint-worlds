# Hybrid Remote WASM with Local Fallback Runtime

This document specifies the baseline script runtime implemented in `worlds-core`
for interactive items (vehicles, HUDs, and scripted gear). It pairs remote WASM
execution on creator or host nodes with a DID-signed local fallback sandbox so
purchased items remain responsive during outages, latency spikes, session
escalations, spatial cell handoffs, and permanent creator retirement.

## 1. Framed Wire Channels (`worlds-core/src/protocol.rs`)

All multiplexed frames use a 5-byte header (`[msg_type: u8][payload_len: u32 LE][payload]`)
with a hard payload cap of `MAX_FRAME_BYTES` (1 MiB):

| Tag | Constant | Purpose |
|---|---|---|
| `0x01` | `MSG_CRDT_DIFF` | Persistent `LoroDoc` CRDT diffs over reliable streams |
| `0x02` | `MSG_AVATAR_POS` | Ephemeral 20–30 Hz avatar position/velocity datagrams |
| `0x03` | `MSG_SCRIPT_RPC` | Framed remote WASM script RPC over reliable `iroh` streams |

`MSG_SCRIPT_RPC` carries `InvokeRequest`, `InvokeResponse`, `HeartbeatPing`,
`HeartbeatPong`, `ReconcileRequest`, `ReconcileResponse`, and
`CreatorRetiredNotice`. Proprietary remote WASM bytecode never crosses this
channel during normal online play.

## 2. Timeout & Interactive RTT Budgets (`worlds-core/src/runtime.rs`)

`ScriptRuntimeConfig` enforces:

- **`rpc_timeout`** (default `150 ms`): maximum wait before switching automatically
  to `ExecutionMode::LocalFallback`.
- **`rtt_ceiling`** (default `33 ms` for 30 Hz close-range AoI; configurable to
  `16 ms` for 60 Hz): when remote RTT exceeds the budget, the client switches to
  local fallback controls to prevent rubber-banding.
- **`rtt_recovery_threshold`** (default `25 ms`): hysteresis threshold required
  during recovery probes before reconciling back to remote execution.
- **Exponential backoff**: probes the remote endpoint with `HeartbeatPing` at
  increasing intervals (`500 ms` → `30 s`), then runs `ReconcileRequest` /
  `ReconcileResponse` to resume `RemoteOnline` without dropping the user session.

## 3. DID Verification & Required Local Fallback (`worlds-core/src/identity.rs`)

Every `InteractiveItemPackage` MUST include a `SignedWasmModule` (`LocalFallback`)
bound to `item_id`, `creator_did` (`did:key` over Ed25519), `version`, and the
module's BLAKE3 content hash. Unsigned, tampered, or mismatched-DID modules fail
verification and never execute.

Optional `EscrowBundle` packages carry a creator-signed `RetirementGrant` and
archival `SignedWasmModule` (`EscrowArchival`). When buyer-bound, activation
verifies the buyer's creator-signed `OwnershipReceipt` before entering
`ExecutionMode::EscrowArchived`.

## 4. Local Fallback Sandbox (`worlds-core/src/sandbox.rs`)

Verified local fallback and archival modules execute inside `wasmi` with:

- **CPU limits**: deterministic fuel metering (`consume_fuel(true)`, per-call `max_fuel`).
- **Memory limits**: hard `StoreLimits` cap (`max_memory_bytes`, default 2 MiB).
- **Host API allowlist**: only `env.host_read_input`, `env.host_read_state`,
  `env.host_write_output`, and `env.host_set_state`. WASI, filesystem, and
  network imports are rejected at instantiation.

## 5. Non-Blocking Health Badges (`worlds-core/src/health.rs`)

Each active item exposes a serializable `ItemHealthBadge` for viewer shells:

- `Healthy` (`visible: false`) when remote execution is within budget.
- `Degraded` (`visible: true`) with clear `cause_text`, `last_rtt_ms`,
  `next_retry_in_ms`, and an enabled manual `ReconnectAction` (`manual_reconnect`).
- `Reconciling` (`visible: true`) while syncing local state back to a recovered node.
- `EscrowLocal` (`visible: true`) when running a verified archival escrow bundle.

## 6. `LoroDoc` Checkpointing (`worlds-core/src/checkpoint.rs`)

Compact, BLAKE3-verified `ItemCheckpoint` entries are stored in `LoroDoc` under
`scene/<item_id>/script_checkpoint` (capped at `max_checkpoint_bytes`, default
4 KiB) **only** on safe lifecycle transitions (`ModeTransition`,
`SessionEscalation`, `SpatialCellHandoff`, `ReconciliationCommit`, or throttled
`SafeMilestone`). `HighFrequencyTick` updates are strictly suppressed so 30 Hz
script ticks are never written into `LoroDoc`.

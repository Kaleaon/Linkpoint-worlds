# Local 30–60 Hz Prediction & Asynchronous Remote WASM

Architecture specification for interactive scripted UGC items (vehicles,
combat HUDs, wearables, and scripted gear) in Linkpoint Worlds.

## 1. Problem & design goal

In the original Split Execution model, interactive item logic ran inside
remote WASM containers hosted on creator or community nodes. At close-range
Area-of-Interest (0–15 m) interaction cadences of 30–60 Hz (frame budgets of
33.33 ms and 16.67 ms):

- Even a regional 40 ms RTT exceeds both frame budgets (1.20×–2.40×); a
  120 ms cross-continent or 220 ms intercontinental link causes 7×–13×
  multi-frame input lag.
- 1,000 concurrent buyers interacting at 30–60 Hz drive 30,000–60,000 RPS
  onto a single creator node.

**Design goal:** Keep 30–60 Hz motion, steering, manifold gravity alignment,
and HUD visual feedback 100% local and deterministic on the client while
preserving creator IP protection for authoritative game rules, licensing,
progression, and commerce via low-frequency asynchronous remote WASM RPCs.

### Non-negotiable invariants

1. **Zero blocking on the hot loop:** The 30–60 Hz client tick loop MUST
   NEVER block on a remote creator-node network round trip.
2. **Hard creator-node RPC cap:** Remote WASM RPC frequency per active item
   instance MUST stay capped at event-driven state transitions or a maximum
   background heartbeat of **1–2 Hz**, with outbound batching so 1,000
   concurrent buyers stay strictly below **2,000 RPS** (>90% fan-in
   reduction).
3. **No CRDT pollution:** 30–60 Hz interactive item movement is ephemeral and
   MUST NEVER be written into the persistent `LoroDoc` CRDT (see
   [ARCHITECTURE.md](ARCHITECTURE.md) §3). Shared transforms travel over
   unreliable QUIC datagrams to the active world host or spatial cell server.
4. **Signed provenance & federated licensing:** Every local behavior
   descriptor MUST pass Signed Provenance and Federated Licensing checks
   before the local predictor loads it.
5. **Graceful offline degradation:** If the creator WASM node becomes
   unreachable, the client MUST keep rendering and simulating basic item
   physics/HUD visuals at 30–60 Hz while locking commerce and progression
   mutations, without dropping the player's world connection.

---

## 2. Two-layer item manifest

Every interactive UGC item declares a two-layer manifest separating what the
client executes locally at 30–60 Hz from what the creator's remote WASM
container authorizes asynchronously.

```json
{
  "manifestVersion": 1,
  "itemId": "u64",
  "contentHash": "hex-32B (BLAKE3 in production)",
  "creatorKey": "ed25519:<hex-32B>",
  "provenanceSignature": "hex-64B",
  "licenseReceipt": {
    "buyerKey": "ed25519:<hex-32B>",
    "creatorKey": "ed25519:<hex-32B>",
    "itemId": "u64",
    "expiresAtUnixMs": 0,
    "revoked": false,
    "receiptSignature": "hex-64B"
  },
  "localBehavior": {
    "kind": "vehicle | combat_hud | interactive_gear",
    "tickRateHz": 60,
    "physicsModule": "jolt | rapier | analytic_manifold",
    "vehicle": {
      "maxSpeedMps": 24.0,
      "accelerationMps2": 14.0,
      "brakeDecelMps2": 22.0,
      "turnRateRadPerSec": 2.4,
      "boostMultiplier": 1.65,
      "fuelCapacity": 100.0,
      "fuelBurnPerSec": 4.0,
      "boostFuelBurnPerSec": 15.0,
      "surfaceHoverOffsetM": 0.65,
      "maxSmoothingHalfLifeMs": 60.0
    },
    "hud": {
      "slotCount": 4,
      "cooldownMs": [1500, 3000, 5000, 10000],
      "aimSensitivity": 1.0,
      "maxCurrencyCostPerAction": 100
    }
  },
  "remoteWasm": {
    "endpointId": "iroh-endpoint-id-or-creator-key",
    "moduleHash": "hex-32B",
    "heartbeatHz": 1.0,
    "maxRpcHz": 2.0,
    "batchWindowMs": 500,
    "rpcTimeoutMs": 2000,
    "allowedMethods": [
      "validate_ownership",
      "consume_fuel",
      "unlock_boost",
      "authorize_drop",
      "spend_currency",
      "override_cooldown"
    ],
    "offlinePolicy": {
      "allowBasicPhysics": true,
      "allowLocalHudVisuals": true,
      "lockCommerceMutations": true,
      "lockProgressionMutations": true
    }
  }
}
```

### Manifest admission rules

- `localBehavior.tickRateHz` MUST be in `[30, 60]`.
- `remoteWasm.heartbeatHz` MUST be `<= 2.0` Hz and `remoteWasm.maxRpcHz`
  MUST be `<= 2.0` Hz. Manifests requesting higher polling rates are
  rejected at load time.
- `provenanceSignature` covers the canonical serialization of
  `(manifestVersion, itemId, contentHash, creatorKey, localBehavior, remoteWasm)`.
- `licenseReceipt` MUST be signed by the same `creatorKey`, bound to the
  active local `buyerKey`, not revoked, and not expired.

---

## 3. Exact ABI boundary (`worlds-core`)

`worlds-core` exposes a `#[repr(C)]` ABI boundary between viewer shells /
deterministic physics modules (Jolt Physics or Rapier when dynamic bodies
arrive; analytic manifold solver today) and the asynchronous remote WASM
transport.

### 3.1 Local 30–60 Hz tick input (`LocalTickInput`, C ABI)

```c
typedef struct {
    uint64_t tick;            // Monotonic fixed-step simulation tick
    float    dt_secs;         // 1/60 (~0.016667) or 1/30 (~0.033333)
    float    throttle;        // [-1.0, 1.0]
    float    steering;        // [-1.0, 1.0]
    float    aim_yaw_delta;   // Radians (HUD / turret aiming)
    float    aim_pitch_delta; // Radians
    uint8_t  brake;           // 0 or 1
    uint8_t  boost_requested; // 0 or 1 (predicted locally, authorized async)
    uint8_t  hud_slot_trigger;// 0 = none, 1..4 = HUD ability/action slot
    uint8_t  _pad0;
    uint32_t predicted_spend; // Optional currency spend requested by HUD slot
} LocalTickInput;
```

### 3.2 Local simulation snapshot (`LocalSimSnapshot`, C ABI)

World-space coordinates use `f64` per [ARCHITECTURE.md](ARCHITECTURE.md) §9;
render transforms are derived camera-relative in `f32`.

```c
typedef struct {
    uint64_t tick;
    double   pos[3];            // World-space f64 position on manifold
    double   rot[4];            // Unit quaternion (x, y, z, w) parallel-transported
    float    vel[3];            // Linear velocity (m/s)
    float    fuel;              // Predicted remaining fuel
    float    hud_cooldowns[4];  // Remaining cooldown seconds per HUD slot
    float    visual_error[3];   // Exponentially decaying rollback smoothing offset
    uint32_t flags;             // Bitmask: GROUNDED|BOOSTING|OFFLINE_LOCAL|ROLLBACK_SMOOTHING
    uint32_t crdt_writes;       // Invariant counter: MUST remain 0 during 30–60 Hz ticks
} LocalSimSnapshot;
```

### 3.3 Asynchronous remote WASM RPC envelope (`AsyncWasmRpcEnvelope`, C ABI)

All creator-node communication travels over reliable, asynchronous QUIC
streams outside the hot tick loop.

```c
typedef enum {
    RPC_HEARTBEAT_OWNERSHIP = 1,
    RPC_CONSUME_FUEL        = 2,
    RPC_UNLOCK_BOOST        = 3,
    RPC_AUTHORIZE_DROP      = 4,
    RPC_SPEND_CURRENCY      = 5,
    RPC_OVERRIDE_COOLDOWN   = 6,
} WasmRpcKind;

typedef struct {
    uint64_t request_id;
    uint64_t item_id;
    uint64_t origin_tick;       // Local tick when the predicted action occurred
    uint32_t kind;              // WasmRpcKind
    uint32_t payload_u32;       // e.g., HUD slot index or currency amount
    float    payload_f32;       // e.g., fuel delta or requested boost duration
    uint32_t _pad0;
} AsyncWasmRpcEnvelope;
```

### 3.4 Asynchronous remote WASM response (`AsyncWasmResponse`, C ABI)

```c
typedef enum {
    WASM_AUTH_APPROVED = 0,
    WASM_AUTH_REJECTED = 1,
    WASM_AUTH_OVERRIDE = 2,
} WasmAuthDecision;

typedef struct {
    uint64_t request_id;
    uint64_t item_id;
    uint64_t origin_tick;        // Matches AsyncWasmRpcEnvelope.origin_tick
    uint32_t decision;           // WasmAuthDecision
    uint32_t override_flags;     // Authoritative state flags or HUD slot mask
    float    authoritative_f32;  // Authoritative fuel or cooldown override (secs)
    uint32_t reason_code;        // 0 = ok, non-zero = creator policy reason
} AsyncWasmResponse;
```

---

## 4. Ephemeral host transform reconciliation (QUIC datagrams)

Shared physical transforms for interactive items reconcile through the
active world host or spatial cell server over **unreliable QUIC datagrams**
— never through `LoroDoc`.

### Wire format (`ItemTransformDatagram`, 84 bytes, little-endian)

| Offset | Size | Field | Notes |
|---:|---:|---|---|
| 0 | 1 | `version` | Protocol version (`1`) |
| 1 | 1 | `kind` | `0` = vehicle, `1` = interactive prop/gear |
| 2 | 2 | `flags` | Bitmask (`GROUNDED`, `BOOSTING`, `ROLLBACK_CORRECTION`, `OFFLINE_LOCAL`) |
| 4 | 8 | `item_id` | `u64` item instance ID |
| 12 | 8 | `sender_key_hash` | First 8 bytes of authenticated sender key (verified against QUIC connection / gossip sender) |
| 20 | 8 | `tick` | `u64` simulation tick |
| 28 | 4 | `seq` | `u32` monotonic datagram sequence |
| 32 | 24 | `pos` | `[f64; 3]` world-space position |
| 56 | 16 | `rot` | `[f32; 4]` unit quaternion (x, y, z, w) |
| 72 | 12 | `vel` | `[f32; 3]` linear velocity (m/s) |

Total size: **84 bytes** (little-endian). Frames with invalid version,
non-finite floats, mismatched `sender_key_hash`, or stale `seq`/`tick` are
dropped immediately by the world host reconciler.

---

## 5. Deterministic rollback & visual smoothing

When an asynchronous `AsyncWasmResponse` returns `WASM_AUTH_REJECTED` or
`WASM_AUTH_OVERRIDE` at `current_tick >= origin_tick`:

1. **Locate snapshot:** Look up `origin_tick` in the fixed-size
   `PredictionHistory` ring buffer (default capacity: 128 ticks = 2.13 s at
   60 Hz).
2. **Capture pre-rollback visual pose:** Save `prev_visual_pos` before
   mutating state.
3. **Revert & suppress:** Restore the snapshot at `origin_tick`, apply the
   authoritative override (e.g., disable boost, restore authoritative fuel
   level, revert predicted currency spend, or apply cooldown override), and
   mark the rejected one-shot transition suppressed so replay does not
   re-trigger it.
4. **Deterministic replay:** Re-simulate buffered continuous kinematic
   inputs from `origin_tick + 1` through `current_tick` using the exact same
   deterministic manifold step function.
   - If `origin_tick` is older than the ring buffer window (extreme RTT
     spike), apply the authoritative override directly to current state
     without panicking.
5. **Visual smoothing:** Set `visual_error = prev_visual_pos - new_pos` and
   decay `visual_error` exponentially each subsequent tick
   (`error *= exp(-ln(2) * dt / half_life)`), so the rendered mesh glides
   smoothly to the reconciled state without popping.
6. **Host sync:** Emit an immediate `ItemTransformDatagram` with the
   `ROLLBACK_CORRECTION` flag so the world host converges to the reconciled
   transform on the next datagram.

---

## 6. Rate limiting, batching, and offline degradation

### Outbound rate limiting & batching

- Each active item instance maintains a per-item token bucket / interval
  limiter capped at `maxRpcHz <= 2.0` Hz (default background heartbeat
  `1.0` Hz).
- Pending low-frequency state transitions (`consume_fuel`, `unlock_boost`,
  `spend_currency`, `authorize_drop`, `override_cooldown`) are queued into
  an outbound `RpcBatch` and flushed at most once per `batchWindowMs`
  (default `500 ms`–`1000 ms`, respecting `maxRpcHz`).
- Result for **1,000 concurrent buyers** at 60 Hz:
  - Local simulation ticks: **60,000 ticks/sec** across all clients.
  - Creator-node ingress: **~1,000–1,800 RPS** (< 2,000 RPS ceiling, >96%
    reduction vs. 60,000 RPS naive Split Execution).

### Offline degradation state machine

```text
Online ──(consecutive timeouts / unreachable)──► OfflineLocal
  ▲                                                   │
  └────────(background probe / reconnect ok)──────────┘
```

In `OfflineLocal` mode:

- Local 30–60 Hz vehicle kinematics, manifold gravity alignment, and HUD
  visual animations continue uninterrupted.
- Commerce (`spend_currency`), rare item drops (`authorize_drop`), and
  progression/boost unlocks (`unlock_boost`) are **locked** and return
  `OfflineLocked` locally without queuing unbounded RPC debt.
- The player's QUIC connection to the world host remains completely
  unaffected.

---

## 7. Reference implementation & verification

Implemented in `worlds-core/` (zero-dependency Rust crate) and verified via
`bash worlds-core/verify.sh`:

- `worlds-core/src/abi.rs`: Exact `#[repr(C)]` ABI structs and layout assertions.
- `worlds-core/src/manifest.rs`: Two-layer item manifest, provenance & license verification, and rate-cap admission checks.
- `worlds-core/src/manifold.rs`: `f64` spherical planet gravity and parallel-transport math.
- `worlds-core/src/prediction.rs`: Non-blocking 30–60 Hz vehicle & combat HUD predictor, rollback replay, visual smoothing, and `LoroDoc` write guard.
- `worlds-core/src/datagram.rs`: 84-byte little-endian `ItemTransformDatagram` codec and `WorldHostReconciler`.
- `worlds-core/src/remote_wasm.rs`: Async RPC batcher, per-item rate limiter, simulated RTT transport, and `OfflineLocal` circuit breaker.
- `worlds-core/tests/acceptance_tests.rs`: Automated tests covering ABI, provenance, 40/120/220 ms RTT latency benchmarks, 1,000-buyer fan-in load test, rollback reconciliation, and offline creator-node degradation.

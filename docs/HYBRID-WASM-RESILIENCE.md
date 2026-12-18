# Hybrid Client Prediction & Resilient WASM Fallback

Specification for keeping purchased interactive UGC (vehicles, HUDs, scripted
gear) and encrypted streaming assets responsive during network jitter, creator
node outages, and short-lived session key rotations — without weakening
anti-theft protections (**Split Execution** and **Encrypted Streaming**).

Reference implementation: [`worlds-core/`](../worlds-core/README.md) (Rust,
zero external dependencies, verified via `bash worlds-core/verify.sh`).

---

## 1. Latency Budgets & Remote WASM State Machine

Interactive UGC runs proprietary item logic inside a sandboxed WASM container
on the creator's or host's node (Split Execution). The client never downloads,
caches, or executes proprietary WASM binaries locally.

To keep controls responsive while respecting Split Execution, the client
enforces three explicit round-trip / silence thresholds:

| Threshold | Budget | Runtime State | Client Behavior |
|---|---:|---|---|
| **Target RTT** | `<= 50 ms` | `Healthy` | Local kinematic prediction runs every frame (`<= 16 ms` local input feedback) with tight authoritative reconciliation. No warning badge shown. |
| **Soft degradation** | `> 150 ms` RTT (or silence `> 150 ms`) | `DegradedLatency` | Local manifold prediction continues without blocking input; reconciliation smoothly decays error without snapping. Non-blocking info/warning badge shown. |
| **Hard timeout** | `>= 500 ms` without authoritative response | `LocalShellFallback` | Item transitions to **signed, read-only local shell mode**. Non-blocking recovery badge shown with automatic exponential-backoff reconnect and manual retry. |

### State Transitions

```text
                   RTT > 150 ms
   ┌──────────┐ ─────────────────► ┌─────────────────┐
   │ Healthy  │ ◄───────────────── │ DegradedLatency │
   └──────────┘    RTT <= 50 ms    └─────────────────┘
        │                                   │
        │ silence >= 500 ms                 │ silence >= 500 ms
        ▼                                   ▼
   ┌─────────────────────────────────────────────────┐
   │               LocalShellFallback                │
   │  (signed read-only shell: render, collision,    │
   │   safe avatar dismount; zero local WASM exec)   │
   └─────────────────────────────────────────────────┘
        │                                   ▲
        │ backoff timer / manual retry      │ reconnect attempt failed
        ▼                                   │
   ┌─────────────────────────────────────────────────┐
   │                  Reconnecting                   │
   └─────────────────────────────────────────────────┘
        │
        │ authoritative heartbeat / state received
        ▼
   ┌──────────┐
   │ Healthy  │ (or DegradedLatency if initial RTT > 150 ms)
   └──────────┘
```

### Reconnect Policy

- **Automatic exponential backoff**: starts at `500 ms`, doubles per consecutive
  failure (`500 ms → 1 s → 2 s → 4 s → 8 s → 16 s`), capped at `30_000 ms`.
- **Manual retry**: `trigger_manual_retry()` immediately clears the current
  wait timer and transitions `LocalShellFallback → Reconnecting`.
- **Non-blocking UI badge**: always plain language, never modal, never steals
  steering/dismount input. Exposes `severity`, `title`, `detail`,
  `can_manual_retry`, and `next_retry_in_ms`.

---

## 2. Manifold-Aware Client Prediction & Reconciliation

Client-side kinematic prediction runs on the exact same **double-precision
(`f64`) parallel-transport manifold math** (`ARCHITECTURE.md §2, §9`) as the
authoritative simulation, avoiding pole-flipping desynchronization on spheres
and rings:

1. **Local up vector** (`Manifold::Sphere`, `Manifold::Ring`, `Manifold::Flat`):
   - `Sphere`: `normalize(pos - center)` (fallback `+Y` at center).
   - `Ring`: `normalize(-(pos.x, 0, pos.z))` (fallback `+X` on axis).
   - `Flat`: constant `(0, 1, 0)`.
2. **Parallel transport**: rotate current orientation by the shortest-arc
   quaternion from `orientation * +Y` to `target_up` (handling antipodal vectors
   safely without NaN), then apply yaw around `target_up`.
3. **Tangent-plane motion**: project strafe (`+X`) and forward (`-Z`) inputs
   onto the transported frame while preserving radial velocity for gravity and
   jumps.
4. **Input ring buffer & reconciliation**:
   - Every local tick records `(seq, input, dt_s, predicted_state)` in a bounded
     ring buffer (default capacity `128` frames, >2 s at 60 Hz).
   - When an authoritative remote WASM state arrives with `acked_seq`, the
     client drops acknowledged inputs, replays remaining unacknowledged inputs
     from the authoritative state, and computes the residual visual offset
     (`visual_pos_error`, `visual_rot_error`).
   - Visual error decays exponentially (`exp(-smoothing_rate * dt)`) so
     corrections blend smoothly without sudden snapping. Corrections exceeding
     a hard teleport threshold (`20.0 m`) snap immediately.

---

## 3. Signed, Read-Only Local Shell Mode

When a creator or host node times out (`>= 500 ms`), the client transitions the
interactive item into **Local Shell Mode**:

- **Provenance check**: requires a creator-signed `LocalShellDescriptor`
  (shell asset hash, collision bounds, safe dismount offset, creator key, and
  signature). Unsigned or tampered descriptors are rejected.
- **Read-only behavior**: preserves basic mesh rendering and collision bounds;
  suspends custom scripted behaviors, inventory/economy actions, and vehicle
  propulsion driven by remote WASM.
- **Safe avatar dismount**: any seated/attached avatar can dismount at any time
  along the manifold's local `target_up` vector at a verified safe clearance
  offset so players are never trapped inside an offline vehicle.
- **Strict Split Execution guardrail**: proprietary WASM bytecode is never
  replicated to the client or untrusted third-party nodes.

---

## 4. Encrypted Streaming, Placeholder Loading & Bounded Disk Cache

Encrypted Streaming (`ARCHITECTURE.md §6`) forbids writing raw `.glb` or `.fbx`
geometry to disk. To keep uncached areas visually responsive:

1. **Immediate placeholder (`< 100 ms` / tick 0)**: spawning an uncached asset
   immediately enters `RenderState::Placeholder`, exposing its bounding-box /
   low-poly placeholder descriptor and a subtle progress indicator (`0.0..=1.0`).
2. **Bounded BLAKE3 ciphertext disk cache**:
   - Stores **only encrypted ciphertext blobs** on disk, content-addressed by
     their 32-byte BLAKE3 hash (`<cache_dir>/<blake3_hex>.enc`).
   - Enforces a configurable byte-size cap (`max_bytes`) with **LRU eviction**.
   - Defense-in-depth write guard rejects any payload whose magic bytes match
     raw glTF/GLB (`glTF`) or FBX (`Kaydara FBX Binary`), guaranteeing zero raw
     mesh files are ever written to disk.
3. **RAM-only decryption**:
   - Ciphertext is verified by BLAKE3 hash and authenticated MAC, then decrypted
     strictly into a volatile `RamMeshBuffer` (zeroized on `Drop`).
   - Once decrypted, the asset transitions smoothly (`BlendingIn` → `Ready`)
     without frame stalls.

---

## 5. Proactive Short-Lived Session Key Rotation

Short-lived decryption keys are managed by `SessionKeyManager`:

- **Proactive renewal at 75% lifetime**: at
  `issued_at_ms + (lifetime_ms * 3) / 4`, the manager schedules background key
  renewal while the current key remains valid (`[75%, 100%)`), allowing active
  assets to swap keys seamlessly with zero visible flicker.
- **Resilient failure handling**: if the key server is unreachable, renewal
  retries with exponential backoff (`500 ms` base, `2x` multiplier, `30_000 ms`
  cap) and exposes a plain-language recovery message plus a manual retry action
  (`trigger_manual_retry()`).
- **Expiry state**: if a key passes `expires_at_ms` before renewal succeeds,
  new decryptions pause cleanly and the recovery banner prompts the user to
  retry without crashing or corrupting cached ciphertext.

---

## 6. Honest Implementation Status

- **Implemented and verified in `worlds-core/`**: state machines, double-
  precision manifold parallel-transport prediction and reconciliation, signed
  read-only local shell fallback, BLAKE3 bounded LRU ciphertext disk cache with
  RAM-only decryption, placeholder asset loader lifecycle, proactive 75%
  session key rotation, and end-to-end acceptance tests (`bash worlds-core/verify.sh`).
- **Not yet wired**: live `iroh-blobs` network transport, Ed25519 platform
  keystore bindings, and Filament/Compose viewer UI rendering (tracked under
  Track B slices B1–B3 and post-MVP encrypted streaming in `MVP-PLAN.md`).

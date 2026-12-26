# Linkpoint Worlds — Subsystem Specifications (B2, B3, B4, A4)

> **Status note**: This document specifies the implementation contracts for the next four major slices across Track B (`B2`, `B3`, `B4`) and Track A (`A4` GUI + LAN discovery). Every contract is grounded in the canonical architecture ([ARCHITECTURE.md](ARCHITECTURE.md), [DECISIONS.md](DECISIONS.md) D1–D11 and Q1–Q5 recommended defaults) and the modules already landed on `main` (`worlds-core`, `world-format`, `world-host`, `world-directory`, `explorer`).

---

## 1. B2: `WorldSession` FFI / JNI Bridge

### 1.1 Scope & Architectural Guardrails

The B2 FFI/JNI bridge exposes `worlds-core` to every Linkpoint Viewer shell (Android, iOS/macOS, Linux/Windows desktop, Quest) through a single canonical `WorldSession` boundary matching [VIEWER-INTEGRATION.md](VIEWER-INTEGRATION.md) §5:

- **Single crate (`worlds-core`)**: All bindings live inside `worlds-core` (behind feature flags `uniffi` and `c-abi`) wrapping the canonical modules already on `main`: `manifold`, `terrain`, `packet`, `world_doc`, `identity`, `acl`, `authority`, `voice`, `safety`, `report`, `backup`, `procedural`, `compat`, and `net` (`HostSession`, `PeerSession`, `LocalPlanet`, `PlanetParams`, `WorldDoc`, `Identity`, 48-byte `AvatarPacket`). `worlds-core` is the sole client core (D11; D1–D3 superseded), with legacy `linkpoint-core`, `linkpoint-uniffi`, `linkpoint-gdext`, and the standalone root Bevy/Rapier binary retired.
- **Binding generation strategy**:
  - **Android / JVM (Kotlin)** and **iOS / macOS (Swift)**: Generated via `uniffi` (`uniffi::setup_scaffolding!` / proc-macros inside `worlds-core/src/ffi.rs`) producing idiomatic Kotlin (`app.linkpoint.worlds.core`) and Swift (`WorldsCore`) bindings.
  - **Desktop / Quest C shells**: Thin `extern "C"` ABI exported from `worlds-core/src/c_abi.rs` with a generated `worlds_core.h` header (via `cbindgen`) for C/C++ Filament shells.
- **No viewer engine coupling**: `worlds-core` produces deterministic math, scene state, peer snapshots, and chat/session events. Rendering stays in Filament 1.81.0 inside each shell.

### 1.2 Canonical `WorldSession` API Surface

The exported `WorldSession` handle (opaque `Arc<WorldSessionInner>` across UniFFI; opaque `WorldsSession*` pointer in C ABI) provides one unified seam for offline solo planets, multi-peer hosted worlds (`HostSession`, bounded by `MAX_PEERS = 16`), and joined worlds (`PeerSession`):

```kotlin
// UniFFI-generated Kotlin surface (Swift and C ABI expose identical semantics)
interface WorldSessionHandle {
    // Lifecycle
    fun hostWorld(config: HostWorldConfig): SessionInfo
    fun joinWorld(config: JoinWorldConfig): SessionInfo
    fun openOfflineWorld(config: OfflineWorldConfig): SessionInfo
    fun leave()

    // Locomotion & terrain query (f64 internally, camera-relative f32 out)
    fun sendMove(input: MoveInput, dtSeconds: Double): LocalAvatarSnapshot
    fun sampleTerrainHeight(dirX: Double, dirY: Double, dirZ: Double): Double

    // Persistent CRDT scene edits (admitted via WorldDoc::import_diff)
    fun placeObject(req: PlaceObjectRequest): EditResult
    fun removeObject(nodeId: String): EditResult
    fun reparentObject(nodeId: String, newParentId: String?): EditResult

    // Chat & admission control
    fun sendChat(body: String): ChatSendResult
    fun grantEditor(peerId: String): Unit
    fun revokeEditor(peerId: String): Unit

    // Identity backup / restore (federated Worlds keypair only — TPV isolated)
    fun exportIdentityBackup(passphrase: String): IdentityBackup
    fun importIdentityBackup(backup: IdentityBackup, passphrase: String): IdentityInfo

    // State & event consumption (pull-based for render loop + optional push callback)
    fun pollState(cameraOrigin: Vec3d): WorldState
    fun drainEvents(maxEvents: UInt): List<SessionEvent>
    fun setEventListener(listener: SessionEventListener?)
}
```

#### Key Data Transfer Types

| Type | Fields & Semantics |
|---|---|
| `HostWorldConfig` | `stateDir: String`, `displayName: String`, `worldName: String`, `manifold: ManifoldKind` (`SPHERE \| RING \| FLAT`), `seed: ULong`, `genVersion: UInt` (default `1`), `radius: Double` (default `64.0`), `relayUrls: List<String>` (empty = default N0 `RelayMap`), `maxPeers: UInt` (default `16`). |
| `JoinWorldConfig` | `stateDir: String`, `displayName: String`, `ticket: String`, `relayUrls: List<String>` (empty = default N0 `RelayMap`). |
| `MoveInput` | Mirrors `worlds_core::terrain::MoveInput`: `strafe: Double`, `forward: Double`, `yawDelta: Double`, `pitchDelta: Double`, `jump: Boolean`, `fly: Boolean`. |
| `WorldState` | `worldId: String`, `manifold: ManifoldKind`, `params: PlanetParams`, `localAvatar: LocalAvatarSnapshot`, `entities: List<EntitySnapshot>`, `peers: List<PeerSnapshot>`, `connectedPeers: UInt`, `isHost: Boolean`, `canEdit: Boolean`. |
| `PeerSnapshot` | `peerId: String` (authenticated `EndpointId`), `displayName: String`, `relPos: [Float; 3]` (camera-relative `f32`), `rot: [Float; 4]`, `vel: [Float; 3]`, `tick: UInt`, `flags: UInt` (`GROUNDED \| FLYING \| TYPING \| VOICE_ACTIVE`), `staleMs: UInt`. |
| `ChatMessage` | `senderId: String` (host-attributed `EndpointId`), `displayName: String`, `body: String`, `timestampMs: ULong`, `localEcho: Boolean`. |
| `SessionEvent` | Tagged union: `PeerJoined(peerId, displayName)`, `PeerLeft(peerId)`, `ChatReceived(ChatMessage)`, `EditVerdict(opId, accepted, reason)`, `EditorGrantChanged(peerId, granted)`, `ConnectionStateChanged(state)`, `Error(code, message)`. |

#### C ABI Shape (`worlds_core.h`)

The C ABI mirrors the exact operations using caller-owned buffers or explicit free functions (`worlds_session_free`, `worlds_bytes_free`), returning `int32_t` error codes (`0` = OK, negative = error) with thread-local last-error string retrieval (`worlds_last_error()`). Structs crossing C ABI use fixed-size plain-old-data layouts for hot paths (`WorldsMoveInput`, `WorldsAvatarRenderPose`) so the 60–120 Hz render loop performs zero heap allocations when reading avatar transforms.

### 1.3 Coordinate, Precision & Threading Contract

1. **`f64` world-space core, camera-relative `f32` render upload (D4, D10)**:
   - All manifold math (`Vec3d`, `Quatd`), `LocalPlanet` movement ticks, and scene entity coordinates inside `worlds-core` remain `f64` right-handed **Y-up**.
   - `pollState(cameraOrigin: Vec3d)` subtracts `cameraOrigin` in `f64` inside Rust before casting `(entity_pos - camera_origin)` and `(peer_pos - camera_origin)` to `[f32; 3]` for Filament 1.81.0 upload. This preserves sub-millimeter precision regardless of world radius or distance from origin.
   - `AvatarPacket` (48 B direct, `RELAYED_DATAGRAM_LEN = 80 B` host-relayed with 32 B authenticated `EndpointId` prefix) remains the sole ephemeral wire frame; `PeerSession` interpolates remote peers in `f64` and projects to camera-relative `f32` on poll.
2. **Off-render-thread Tokio runtime ownership**:
   - `worlds-core` owns a dedicated multi-threaded Tokio runtime (`tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("worlds-core-net")`) inside a process-scoped `OnceLock<Runtime>`.
   - **Hard rule**: `sendMove`, `pollState`, and `drainEvents` are strictly non-blocking (`try_lock` / lock-free double-buffered snapshot or `parking_lot::RwLock` with microsecond critical sections). Network I/O, iroh QUIC handshakes, Loro CRDT fork-validation (`WorldDoc::import_diff`), and atomic disk persistence (`save_hosted_world`, `save_guest_world`) run exclusively on Tokio worker / blocking threads — never on the Android UI thread or Filament render thread.
   - Event queues (`SessionEvent`, `ChatMessage`) are bounded (capacity `256` events, `256` avatar datagrams matching `net.rs`) with drop-oldest backpressure so a stalled UI cannot cause unbounded memory growth.
3. **Strict TPV Isolation (D6, D7, D10)**:
   - `stateDir` must point to a Worlds-segregated directory (e.g., Android `context.noBackupFilesDir/linkpoint-worlds/`, desktop `~/.linkpoint-worlds/`), **never** sharing paths with Second Life credentials or `cache/sl/`.
   - The `Identity` secret key (`identity.key`, 32 raw Ed25519 bytes, mode `0600` on Unix) is generated independently of any Second Life account and is never logged or serialized into crash reports.

### 1.4 Chat Wire Framing (`TAG_CHAT = 0x08`)

Chat extends the existing framed QUIC bidirectional stream protocol in `worlds-core/src/net.rs` (`ALPN = b"linkpoint-worlds/1"`), which currently defines frame tags `0x01`–`0x07` (`TAG_SNAPSHOT`, `TAG_DIFF`, `TAG_STATUS`, `TAG_VV`, `TAG_DELTA`, `TAG_HELLO`, `TAG_PROFILE`) using `u8 tag + u32 big-endian length + payload`:

- **New frame tag**: `const TAG_CHAT: u8 = 0x08;`
- **Joiner → Host payload**: Raw UTF-8 message body (`1..=2048` bytes after trimming control characters except `\n`). Empty or oversized (`> 2048 B`) frames are rejected with `TAG_STATUS` error `"chat message invalid or too long"` and never fanned out.
- **Host → Peers fan-out payload**: Length-prefixed binary envelope stamped by the host with the sender's **authenticated** `EndpointId` (never self-asserted, matching `TAG_PROFILE` and D5):

```text
+-----------------------+-------------------+--------------------+--------------------+
| sender_id (32 B raw)  | timestamp_ms (u64)| body_len (u16 LE)  | body (UTF-8 bytes) |
+-----------------------+-------------------+--------------------+--------------------+
```

- **Host rules**:
  - Host stamps `sender_id` from `conn.remote_id().as_bytes()` and `timestamp_ms` from host UTC epoch milliseconds.
  - Rate limit: token bucket of `5 messages / 5 s` burst `8` per peer; excess messages return `TAG_STATUS` `"chat rate limited"`.
  - Chat is ephemeral on the reliable QUIC stream (rendered in the viewer's existing chat dock; never written to `WorldDoc` CRDT).

### 1.5 Identity Backup & Recovery UX

Because `Identity` (`worlds-core/src/identity.rs`) is a device-local Ed25519 keypair controlling world ownership and editor grants, B2 ships offline-capable backup and restore without any central account server:

1. **Primary storage**:
   - On Android: `identity.key` encrypted at rest via Android Keystore AES-256-GCM wrapping key (or Keychain `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` on iOS/macOS), falling back to mode `0600` file storage on desktop Linux/Windows.
2. **Encrypted backup export (`exportIdentityBackup`)**:
   - Formats the 32-byte Ed25519 seed as either:
     - A **24-word BIP-39-style mnemonic** (256 bits entropy + 8-bit checksum) displayed once on screen with screenshot-block (`FLAG_SECURE` on Android) for paper/password-manager backup, **or**
     - An **encrypted `.lpkey` file** (`magic "LPKEY1\0\0"`, 16 B random salt, Argon2id KDF `m=65536 KiB, t=3, p=1`, 24 B nonce, XChaCha20-Poly1305 ciphertext of `secret_key[32] || display_name_utf8`).
3. **Restore (`importIdentityBackup`)**:
   - Validates checksum / AEAD tag before writing to `stateDir/identity.key` atomically (`write_owner_only`).
   - Refuses to overwrite an existing `identity.key` unless the caller explicitly sets `overwrite = true` after user confirmation.

---

## 2. B3: Swarm Sync & Asset Distribution

### 2.1 Authenticated `iroh-gossip` 1.0 Tier (8–64 Peers)

As documented in [ARCHITECTURE.md](ARCHITECTURE.md) §5.3 and [DECISIONS.md](DECISIONS.md) D10/D11, direct star topology (`HostSession`, `MAX_PEERS = 16`) scales cleanly for personal worlds, while 8–64 concurrent peers transition to an authenticated `iroh-gossip` 1.0 swarm (and hand off to an always-on hosted anchor before ~64 peers):

- **Deterministic Topic ID**:
  Derived from the world's immutable genesis identity using BLAKE3 domain separation:

  ```text
  topic_id = blake3(
      "linkpoint-worlds/gossip/v1"
      || owner_endpoint_id_bytes (32 B)
      || world_seed_le_bytes (8 B)
      || gen_version_le_bytes (4 B)
  )
  ```

- **Gossip-cliff mitigation (per-sender trees + authorized topics)**:
  - Targets `iroh-gossip` 1.0's **per-sender PlumTree broadcast trees** and **authorized topic admission** so concurrent publishers do not fracture a single shared spanning tree.
  - Only peers presenting a valid admission credential (world join ticket or owner-signed membership token) are admitted into the topic mesh; unauthorized join attempts are dropped at the gossip layer before message fan-out.
- **Slow-peer backpressure & shedding**:
  - Outbound per-neighbor queues are bounded (`64` CRDT envelopes, `32` avatar frames).
  - If a neighbor fails to drain avatar frames, drop oldest ephemeral frames immediately (never stall reliable CRDT delivery).
  - If a neighbor stalls CRDT delivery for `> 10 s` or exceeds `16` consecutive send timeouts, the local node drops that neighbor from its active PlumTree view and repairs the mesh via HyParView shuffle; the shed peer catches up via version-vector delta sync (`TAG_VV` / `TAG_DELTA`) upon reconnect.
- **Automatic anchor handoff threshold**:
  - When estimated swarm membership reaches `48` peers (soft warning) and `60` peers (hard cap before the ~64-peer ceiling), the owner/host advertises a hosted anchor (`linkpoint-worlds-host`, §3.2) if configured, or refuses new swarm admissions with `"world at swarm capacity"` rather than degrading into split-brain.

### 2.2 Decentralized CRDT Admission & Security (D5 Enforcement)

In B3 swarm mode there is no single central host gating every diff. To uphold D5 (never blindly import gossip CRDT diffs), every gossip CRDT envelope is self-verifying before `WorldDoc::import_diff` is called:

```text
GossipCrdtEnvelope (canonical binary / postcard):
  version:           u8          // 1
  topic_id:          [u8; 32]    // binds envelope to this world
  sender_id:         [u8; 32]    // Ed25519 public key (EndpointId)
  epoch:             u64         // owner moderation/revocation epoch
  capability:        Option<EditorCapability>  // required if sender_id != world.owner
  diff_bytes:        Vec<u8>     // Loro update bytes (<= MAX_DIFF_BYTES = 1 MiB)
  signature:         [u8; 64]    // Ed25519 sig by sender_id over blake3("lp-crdt-v1" || fields above)

EditorCapability:
  world_topic_id:    [u8; 32]
  grantee_id:        [u8; 32]
  grant_epoch:       u64
  expires_at_ms:     u64         // 0 = non-expiring until revoked
  owner_signature:   [u8; 64]    // Ed25519 sig by world.owner over fields above
```

#### Receiving Peer Verification Pipeline (Mandatory Order)

1. **Transport-origin binding**: Verify `envelope.sender_id == gossip_message.delivered_from_origin_key`. Drop immediately on mismatch.
2. **Ban & revocation check**: Reject if `sender_id` is in the local/replicated `world.bans` set or if `capability.grant_epoch < current_revocation_epoch(sender_id)` (see §3.3).
3. **Signature verification**: Verify `envelope.signature` against `envelope.sender_id`.
4. **Authorization check**:
   - If `sender_id == world.owner`: authorized.
   - Else: require `Some(cap)`, verify `cap.world_topic_id == topic_id`, `cap.grantee_id == sender_id`, `cap.expires_at_ms == 0 || now_ms < cap.expires_at_ms`, and verify `cap.owner_signature` against `world.owner`.
5. **Fork-validated CRDT import**: Pass `diff_bytes` through `WorldDoc::import_diff(sender_id, &diff_bytes)` enforcing:
   - `diff_bytes.len() <= MAX_DIFF_BYTES` (`1,048,576` B),
   - `fork.get_tree("scene").nodes().len() <= MAX_SCENE_ENTITIES` (`10,000`),
   - **Terrain chunk cap**: `fork.get_map("terrain").len() <= MAX_TERRAIN_CHUNKS` (`4,096` modified chunks per world, max `4,096` voxels per chunk) so a compromised editor cannot exhaust RAM via sparse terrain keys.

### 2.3 Ephemeral Avatar Frames over Gossip

Per D11, B3 **must not** invent a second avatar frame format:

- **Wire payload**: Canonical `worlds_core::packet::AvatarPacket` (exact **48 bytes**, little-endian: `pos [f32;3] · rot [f32;4] · vel [f32;3] · tick u32 · flags u32`) wrapped in a 1-byte gossip message discriminator (`0x01 = AvatarPacket`, `0x02 = GossipCrdtEnvelope`, `0x03 = ModerationAction`, `0x04 = GossipChat`).
- **Sender binding**: The avatar's identity is taken **exclusively** from the authenticated `iroh-gossip` sender `EndpointId` (any payload carrying an embedded/self-asserted origin is rejected).
- **Replay & NaN filtering**:
  - `AvatarPacket::decode` already rejects non-finite (`NaN`/`Inf`) floats.
  - Each receiver tracks `last_tick: HashMap<EndpointId, u32>` and drops frames where `pkt.tick <= last_tick` (with wrap-safe signed difference `(pkt.tick.wrapping_sub(last_tick) as i32) <= 0`), preventing out-of-order gossip duplicates or replay jitter from snapping avatars backward.
- **Rate shaping**: Publishers emit at `20 Hz` in swarm mode (down from `30 Hz` in direct star mode) and drop to `5 Hz` when stationary (`|vel| < 0.01` and orientation unchanged) to keep aggregate fan-out bandwidth bounded.

### 2.4 `iroh-blobs` Signed glTF / GLB Prop Streaming

Custom 3D props and avatars referenced in `WorldDoc` (`scene` node `asset_hash = "blake3:<64-hex>"`) are distributed peer-to-peer via `iroh-blobs`:

- **Content addressing**: Every `.glb` asset is addressed by its **BLAKE3** hash (`iroh_blobs::Hash`).
- **Signed Provenance Manifest** (fetched alongside or embedded in the asset collection):

```json
{
  "schemaVersion": 1,
  "blake3": "a1b2c3d4e5f6...64-hex-chars...",
  "format": "glb",
  "byteLength": 4128768,
  "creatorKey": "ed25519:<base64url-32-bytes>",
  "license": "CC-BY-4.0",
  "createdAt": "2026-12-14T12:00:00Z",
  "signature": "ed25519:<base64url-64-bytes>"
}
```

- **Mandatory verification before cache or GPU upload**:
  1. `format == "glb"` and `byteLength <= 52_428_800` (`50 MiB`, matching `ViewerLimits.MAX_ASSET_BYTES`).
  2. Verify `signature` over the canonical manifest JSON (excluding `signature`) using `creatorKey`.
  3. Stream blob via `iroh-blobs` (incremental BLAKE3 Bao verified streaming) and confirm the verified hash equals `manifest.blake3` and the exact byte length equals `manifest.byteLength`.
  4. Validate glTF header magic (`"glTF"`, version `2`) and reject external URI buffers/images (all prop buffers/textures must be self-contained inside the `.glb`).
  5. **TPV isolation (D7)**: Reject any asset carrying Second Life provenance markers; never read from or write to `cache/sl/`.
- **Partitioned disk cache & LRU eviction**:
  - Stored under `cache/federated/blobs/` (keyed by `<blake3-hex>.glb` + `<blake3-hex>.provenance.json`).
  - Default quota: `512 MiB` on mobile, `2 GiB` on desktop (user-configurable).
  - Eviction policy: LRU by last-rendered timestamp, pinned assets for the currently active world excluded until `leave()`.

---

## 3. B4: Ring Worlds, Always-On Hosting & Moderation

### 3.1 Ring Manifold Math, Terrain & Filament Rendering

`worlds-core/src/manifold.rs` already defines `Manifold::Ring` with:

```rust
Manifold::Ring => Vec3d::new(-pos.x, 0.0, -pos.z).normalized(Vec3d::X)
```

B4 completes the ring manifold geometry, deterministic terrain, locomotion, and rendering contract:

- **Ring parameters (`RingParams`)**:
  Stored in `WorldDoc`'s `world` map (and `.lpworld` `manifold` object when `shape == "ring"`):

  | Field | Type | Default | Constraints |
  |---|---|---|---|
  | `major_radius` (`R`) | `f64` | `256.0 m` | `64.0..=4096.0 m` (inner deck radius in XZ plane) |
  | `width` (`W`) | `f64` | `64.0 m` | `16.0..=512.0 m` (axial span along `Y ∈ [-W/2, +W/2]`) |
  | `wall_height` (`H`) | `f64` | `24.0 m` | `4.0..=128.0 m` (rim containment walls at `y = ±W/2`) |
  | `seed` | `u64` | `42` | Stored as decimal string in JSON/Loro |
  | `gen_version` | `u32` | `1` | Pinned per world |

- **Cylindrical surface parameterization & periodic seam continuity**:
  - Surface coordinates are `(theta, y)` where `theta = atan2(z, x) ∈ [-π, π]` and `y ∈ [-W/2, +W/2]`.
  - To guarantee **exact C¹ continuity across the `theta = ±π` seam** without seam cracks or normal discontinuities, deterministic terrain height `ring_height_at(theta, y)` evaluates `worlds_core::terrain::value_noise` on the **3D embedded cylinder point**:

    ```text
    sample_point = Vec3d(
        cos(theta) * freq_angular,
        (y / major_radius) * freq_angular,
        sin(theta) * freq_angular,
    )
    ```

  - Inner deck surface point at `(theta, y)` with terrain height `h = ring_height_at(theta, y)`:

    ```text
    r_surface = major_radius - h          // terrain rises INWARD toward ring axis
    pos       = Vec3d(r_surface * cos(theta), y, r_surface * sin(theta))
    ```

  - Rim walls smoothly blend `h` upward near `|y| -> W/2` by `wall_height` and clamp avatar axial coordinate `y` within `[-(W/2 - margin), +(W/2 - margin)]`.
- **Chunking & locomotion**:
  - Ring mesh is partitioned into `N_theta × N_y` curved chunks (e.g., `32 × 4` chunks for default `R = 256 m, W = 64 m`), with shared boundary vertices along `theta = ±π` (chunk `N_theta - 1` stitches directly to chunk `0`).
  - Parallel transport uses the existing `transport_and_yaw(orientation, Manifold::Ring.up_at(pos), yaw_delta)`. Gravity accelerates along `-up_at(pos)` (outward radially onto the concave inner deck).
- **Filament 1.81.0 sky & horizon notes**:
  - Because the ring curves **upward** overhead (`pos` at `theta + π` is visible directly above the avatar at distance `2R`), Filament's skybox renders as a deep-space / starfield backdrop behind the curved ring silhouette, with atmospheric haze attenuated radially from the inner deck rather than using flat-plane Y-height fog.
  - Camera-relative `f32` projection (§1.3) handles large `major_radius` (up to `4096 m`) without jitter; distant ring chunks use LOD decimation and frustum culling per chunk AABB.

### 3.2 `linkpoint-worlds-host` Always-On Headless Daemon

The B1/B2 interactive CLI (`worlds-core/src/bin/worlds-host.rs`) evolves into the production headless daemon binary `linkpoint-worlds-host` for community always-on worlds and swarm anchors:

- **CLI flags & environment variables** (CLI overrides env, env overrides config file):

  | Flag | Env Var | Default | Purpose |
  |---|---|---|---|
  | `--state <dir>` | `LPW_STATE_DIR` | `/var/lib/linkpoint-worlds` | Persistent state dir (`identity.key`, `world.loro`, `world.editors`, `world.bans`, `moderation.log`). |
  | `--relay-url <url>` | `LPW_RELAY_URL` | *(empty = N0 default)* | Comma-separated custom iroh relay URLs (`RelayMap`, Q4). Never hardcoded. |
  | `--max-peers <n>` | `LPW_MAX_PEERS` | `64` | Concurrent peer cap (`1..=256`). |
  | `--health-addr <addr>` | `LPW_HEALTH_ADDR` | `127.0.0.1:18808` | HTTP `GET /healthz` (200 OK JSON: uptime, peer_count, world_entities, relay_online) and `GET /readyz`. |
  | `--metrics-addr <addr>` | `LPW_METRICS_ADDR` | *(disabled unless set)* | Prometheus text exposition (`GET /metrics`): active peers, diffs admitted/refused, datagrams/sec, snapshot bytes, compaction duration. |
  | `--compact-interval <sec>` | `LPW_COMPACT_INTERVAL` | `3600` | Interval for Loro shallow-snapshot compaction. |
  | `--directory-announce <url>` | `LPW_DIRECTORY_ANNOUNCE` | *(optional)* | Signed heartbeat registration with a federated directory (§3.4). |

- **Persistence & Loro shallow-snapshot compaction**:
  - Dirty flag debounced at `5 s` triggers `save_hosted_world` using atomic temp-file + `fsync` + `rename` (extending `identity.rs`'s `write_atomic`).
  - Every `--compact-interval` (or when oplog growth exceeds `4×` shallow snapshot size), the daemon exports a **Loro shallow snapshot** (`ExportMode::shallow_snapshot`), verifies it on a fork, archives the previous snapshot (`world.loro.bak`), and swaps atomically (D10).
  - Graceful shutdown on `SIGTERM` / `SIGINT`: stops accepting new peers, notifies connected peers with QUIC close code `0` (`b"host shutting down"`), flushes final snapshot + moderation state, and exits `0` within `5 s`.
- **Per-peer rate limits & abuse protection**:
  - CRDT diffs: max `10 diffs / 10 s` per editor; size capped at `MAX_DIFF_BYTES` (`1 MiB`).
  - Chat (`TAG_CHAT`): `5 msg / 5 s`, burst `8`.
  - Avatar datagrams: token bucket `40 pkt / s` per peer (drops excess silently).
  - Unauthenticated / banned connections closed immediately with QUIC application error code `2` (`b"banned"`).
- **Deployment profile**:
  - Ships with a hardened `systemd` unit (`DynamicUser=yes` or dedicated `linkpoint-worlds` user, `ProtectSystem=strict`, `ReadWritePaths=/var/lib/linkpoint-worlds`, `NoNewPrivileges=yes`, `MemoryMax=512M`) and a minimal distroless/Alpine container image exposing UDP/QUIC + optional health port.

### 3.3 Key-Based Moderation & Signed Moderation Log

Moderation is strictly cryptographic (key-based, never IP-only) and works identically on hosted nodes (`HostSession` / `linkpoint-worlds-host`) and decentralized B3 swarms:

- **Action types (`ModerationAction`)**:
  - `Kick { target: EndpointId, reason: String }` — immediate disconnect; peer may rejoin unless banned.
  - `Ban { target: EndpointId, reason: String, expires_at_ms: u64 }` — `0` = permanent; connection refused and gossip envelopes dropped.
  - `Unban { target: EndpointId }` — removes active ban.
  - `GrantEditor { target: EndpointId }` — grants CRDT write permission.
  - `RevokeEditor { target: EndpointId }` — revokes CRDT write permission and invalidates prior `EditorCapability` tokens with `grant_epoch < action.epoch`.
  - `GrantModerator { target: EndpointId }` / `RevokeModerator { target: EndpointId }` — owner-only actions allowing delegated `Kick`/`Ban`/`Unban` (moderators cannot ban the owner or grant other moderators).
- **Monotonic epoch & envelope**:

```text
SignedModerationRecord:
  world_topic_id: [u8; 32]
  epoch:          u64          // strictly monotonic per actor; owner epoch dominates
  actor_id:       [u8; 32]     // owner or granted moderator EndpointId
  issued_at_ms:   u64
  action:         ModerationAction
  signature:      [u8; 64]     // Ed25519 sig by actor_id over blake3("lp-mod-v1" || fields)
```

- **Persistence & replication**:
  - Host persists active state in `state_dir/world.bans` (JSON/line-delimited records) alongside `state_dir/world.editors`, plus an append-only `state_dir/moderation.log`.
  - On `HostSession` / `linkpoint-worlds-host`, applying a `Ban` immediately closes the target's QUIC connection (`code = 2`, `b"banned"`) and broadcasts the `SignedModerationRecord` to connected peers.
  - In B3 swarms, `SignedModerationRecord` is broadcast on the world's `iroh-gossip` topic (`discriminator = 0x03`) and exchanged on peer join; every receiving peer verifies the signature + actor authority + monotonic epoch and immediately drops banned keys' CRDT diffs, chat, and avatar packets.

### 3.4 Federated Directory Feeds & Trust Model (Q5)

Federated directories extend `world-directory`'s existing `DirectoryEntry` schema (`EntryKind`: `live_grid`, `lpworld_package`, `lan_invite`, `manifold_ticket`) over standard HTTP/JSON so any community can publish a static or dynamic directory with zero central lock-in:

- **Primary endpoint**: `GET /v1/worlds/index.json`
  - Optional query parameters for dynamic servers: `?q=<search>&kind=<classic|manifold|live_grid>&maturity=<G|M|A>&tag=<tag>&page=<n>&limit=<n>` (static hosts serve the full index and clients filter locally).
- **Feed & entry schema**:

```json
{
  "schemaVersion": 1,
  "feedId": "https://directory.linkpoint.example/v1/worlds/index.json",
  "feedName": "Linkpoint Curated Directory",
  "curatorKey": "ed25519:<base64url-32-bytes>",
  "updatedAt": "2026-12-14T12:00:00Z",
  "nextPageUrl": null,
  "abuseReportUrl": "https://directory.linkpoint.example/v1/reports",
  "entries": [
    {
      "entryId": "manifold:planet-meadow-01",
      "entryKind": "manifold_ticket",
      "title": "Meadow Asteroid",
      "description": "64 m temperate meadow planet.",
      "tags": ["sphere", "meadow", "public"],
      "maturity": "G",
      "mapTileUrl": "https://directory.linkpoint.example/tiles/meadow-01.png",
      "manifold": {
        "ticket": "endpoint...",
        "shape": "sphere",
        "seed": "42",
        "radius": 64.0,
        "ownerKey": "ed25519:<base64url-32-bytes>"
      },
      "verification": {
        "signed": true,
        "authorKey": "ed25519:<base64url-32-bytes>",
        "validationStatus": "ok",
        "signature": "ed25519:<base64url-64-bytes>"
      },
      "platformSupport": {
        "classicViewer": false,
        "manifoldViewer": true,
        "textClient": true
      }
    }
  ],
  "feedSignature": "ed25519:<base64url-64-bytes>"
}
```

- **Signature verification states (never silent)**:
  - `Verified`: Both `feedSignature` (against pinned/user-trusted `curatorKey`) and entry `verification.signature` (against `authorKey`) validate cleanly.
  - `Unsigned`: Entry carries no signature (`signed: false`); shown with an explicit "Unsigned" badge and confirmation before download/join.
  - `Invalid Signature`: Signature fails cryptographic verification; **blocked from auto-download/join** and flagged prominently with a warning.
- **Maturity ratings & client-side safety shield**:
  - Entries declare `maturity`: `"G"` (General, default visible), `"M"` (Moderate), or `"A"` (Adult, hidden unless user opts in).
  - **Client-side safety shield**: Stored locally in the user's Worlds profile (`~/.linkpoint-worlds/safety.json`), allowing one-tap **Mute** (hides chat/voice from `EndpointId`) and **Block** (hides avatar, chat, and drops directory entries by `authorKey`/`curatorKey`) — works locally even in unmoderated swarms or third-party directories.
- **Signed abuse reporting**:
  - `POST <abuseReportUrl>` accepts a JSON payload (`entryId`, `targetKey`, `category`, `notes`, `timestamp`, `reporterKey`, `signature` signed by the reporter's Worlds Ed25519 keypair — never an SL credential) so directory operators can deduplicate and triage reports without requiring centralized accounts.

---

## 4. A4: Explorer GUI & LAN Discovery

### 4.1 Standalone Worlds Explorer GUI Architecture

Named **Linkpoint Worlds Explorer** (short UI label: **Worlds Explorer**, per Q2), the standalone GUI builds directly on the already-landed `world-directory/` catalog and `explorer/` CLI core (`ExplorerHome`, `DirectoryStore`, `DirectoryClient`, `InviteLink`):

- **UI stack**: Compose Multiplatform (Android + Desktop Linux/macOS/Windows) styled with `Kaleaon/linkpoint-design` (**Ktheme** tokens + adaptive layout packs: compact phone list, two-pane tablet/desktop browse + detail, full keyboard/screen-reader accessibility).
- **Navigation structure**:
  - **My Worlds**: Local `.lpworld` library (`ExplorerHome.worldsDir`), `.oar`/`.lpworld` import with inline `WorldValidator` & OAR loss-report sheet, and one-click local/LAN hosting (`world-host` for classic, `worlds-core` for manifold).
  - **Nearby (LAN)**: Live mDNS-discovered hosts (§4.3) plus manual "Join by Invite Link / QR" and "Discover by Host Address" (`GET /directory.json`).
  - **Directory**: Subscribed federated directory feeds (§3.4) and curated defaults, with search, tag/track/maturity filters, and verification badges (`Verified` / `Unsigned` / `Invalid Signature`).
  - **Grids**: Live Second Life / OpenSim grid bookmarks (`EntryKind.LIVE_GRID`), visually separated from Linkpoint Worlds (Q2) with zero credential prompts (TPV isolation).
- **Tier 2 Filament 1.81.0 preview**:
  - Selecting a local `.lpworld` opens an optional interactive preview pane backed by `world-render` (Tier 2 `WorldRenderEngine` binding `world-format` + `linkpoint-base` `SceneStore` to Filament 1.81.0).
  - Preview is strictly read-only, runs asset decode off the UI thread, and falls back cleanly to static `map.png` + metadata card on devices without GPU preview support.

### 4.2 Map Tiles, Visual Previews & Platform-Tier Honesty

- **Map tile sources**:
  1. **Local `.lpworld`**: Reads `map.png` directly from the archive (`PackageRef.hasMapTile == true`).
  2. **LAN / Hosted `world-host`**: Fetches `/map/map-1-0-0-objects.png` (or `mapTileUrl` advertised in `GET /directory.json`).
  3. **Live grids & federated feeds**: Fetches `mapTileUrl` over HTTP(S) with strict scheme (`http`/`https` only), `2 MiB` response cap, and `5 s` timeout.
- **Thumbnail cache**: Partitioned under `cache/local-worlds/tiles/` (keyed by `sha256(entryId || mapTileUrl)`), max `64 MiB` LRU, never touching `cache/sl/`.
- **Honest platform-tier badges**:
  - Every card renders `PlatformSupport` (`classicViewer`, `manifoldViewer`, `textClient`) and `Verification.validationStatus` (`ok`, `warnings`, `errors`) transparently.
  - Constrained / text-tier clients list all worlds honestly with a "Text / Chat Only" or "Requires 3D Viewer" badge rather than hiding entries or crashing on launch.

### 4.3 mDNS / DNS-SD LAN Discovery & HTTP Fallback

Zero-config LAN discovery layers cleanly on top of the existing `world-host` HTTP endpoints (`GET /directory.json`, `POST /directory/join` on port `18805`) and `worlds-core` tickets:

- **Service type**: `_linkpoint-world._tcp.local.`
- **TXT record schema** (strictly bounded, total `< 400 B`):

  | TXT Key | Example Value | Rules |
  |---|---|---|
  | `v` | `1` | Protocol version integer (required). |
  | `id` | `550e8400-e29b-41d4-a716-446655440000` | Stable `entryId` / world UUID (required). |
  | `name` | `Harbor Sanctuary` | UTF-8 display title, max `64` bytes (required). |
  | `track` | `classic` \| `manifold` | World track discriminator (required). |
  | `invite` | `0` \| `1` | Whether an invite code / ticket capability is required (`1`) or open-local (`0`) (required). |
  | `port` | `18805` | HTTP directory/login port for classic hosts, or metadata port for manifold (required). |

- **Hard security rule**: **Invite codes, join tokens, tickets with secret capabilities, and credentials MUST NEVER appear in mDNS TXT records.** mDNS only advertises *presence* and the HTTP announce address; joining an invite-protected world still prompts the user for the invite code (or QR scan) and verifies it via `POST /directory/join`.
- **Verified fallback when UDP multicast is unavailable**:
  - Corporate/guest Wi-Fi, VPNs, and sandboxed environments often block UDP port `5353` multicast (as observed on the build VM).
  - Worlds Explorer treats mDNS as best-effort enrichment: if mDNS bind fails or discovers zero peers, the UI surfaces an unobtrusive status note and keeps **Paste/Scan Invite Link (`linkpoint-world://join/...`)** and **Enter Host Address (`GET http://<host>:<port>/directory.json`)** first-class and always accessible.
  - Connections to LAN hosts bypass system HTTP proxies (matching `world-directory`'s `DirectoryClient`) so local invite codes never transit an external proxy.

### 4.4 "Open in Linkpoint" Deep-Link Handoff

Selecting **Open in Linkpoint** in Worlds Explorer hands off to the Linkpoint Viewer's destination picker without storing or forwarding Second Life credentials:

| Destination Kind | Canonical Deep-Link URI | Viewer Picker Behavior |
|---|---|---|
| **Local `.lpworld` package** | `linkpoint://world/open?path=<uri-encoded-abs-or-content-uri>&id=<worldId>` | Opens the "Worlds" picker section, validates package, starts embedded loopback `world-host` (classic) or `WorldSession` (manifold), and enters. |
| **LAN invite session** | `linkpoint-world://join/<host>:<port>?code=<code>&name=<title>` | Matches `world-directory`'s `InviteLink` format; calls `POST /directory/join`, creates an ephemeral local grid destination for the verified `world-host`, and logs in without persisting `code`. |
| **Track B manifold ticket** | `linkpoint://world/join?ticket=<iroh-endpoint-ticket>&name=<title>` | Opens the "Worlds" picker section prefilled with the ticket and display name, then invokes `WorldSession.joinWorld`. |
| **Live SL / OpenSim grid** | `secondlife://<region>/<x>/<y>/<z>` or `hop://<grid-host>:<port>/<region>/<x>/<y>/<z>` | Routes to the viewer's existing **Grids** section (standard Linden/OpenSim login flow with user's own SL/OpenSim credentials; Worlds Explorer never touches those credentials). |

#### Platform Handoff Bindings

- **Android**: Explicit `ACTION_VIEW` `Intent` targeting Linkpoint Viewer's registered `intent-filter` schemes (`linkpoint`, `linkpoint-world`, `secondlife`, `hop`). For local `.lpworld` files, Worlds Explorer grants temporary read-only `FileProvider` `content://` URI permission (`FLAG_GRANT_READ_URI_PERMISSION`) so no broad storage permission is required.
- **Desktop (Linux / macOS / Windows)**: Registers OS custom URI scheme handlers (`xdg-open` `.desktop` entry on Linux, `CFBundleURLTypes` on macOS, registry `URL Protocol` on Windows) invoking the Linkpoint Viewer binary with the URI argument.
- **iOS**: Universal Links / custom URL scheme (`linkpoint://`, `linkpoint-world://`) via `UIApplication.open(_:options:)`, falling back to a copyable ticket/link + App Store / TestFlight prompt if Linkpoint Viewer is not installed.
- **Validation on receive**: Linkpoint Viewer validates every incoming URI (scheme allowlist, RFC 3986 parsing, no shell metacharacters, no auto-login to untrusted third-party grids without user confirmation in the picker).

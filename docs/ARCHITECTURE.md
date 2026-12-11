# Linkpoint Worlds — Architecture

Adapted Dec 11, 2026 from Joe's *Federated Non-Euclidean Metaverse:
Architecture & MVP Guide*. Where the guide and the Linkpoint family disagree,
this document says so and picks the family-consistent option; the reasoning
is recorded in [DECISIONS.md](DECISIONS.md).

This document designs **Track B (manifold worlds)**. Track A (classic,
protocol-native worlds) is designed in VIEWER-COMPATIBILITY.md and
WORLD-FORMAT.md; both tracks share the `.lpworld` package, the directory
and the viewer's destination picker.

## 1. Shape of the system

```
┌──────────────────────── Linkpoint viewer (each shell) ───────────────────────┐
│  Grid picker ──► Linden session (SL/OpenSim) ──► WorldScreen (existing)      │
│              └─► Worlds session ───────────────► PlanetScreen (new)          │
│                        │                                ▲                    │
│                        ▼                                │ shared: Filament   │
│                 worlds-core (Rust, this repo)           │ surface, materials,│
│                 manifold math · generation · CRDT       │ sky/water, chat,   │
│                 iroh transport · asset blobs            │ movement input     │
└────────────────────────┬─────────────────────────────────────────────────────┘
                         │ QUIC (iroh): streams = CRDT, datagrams = avatars
              ┌──────────┴──────────┐
              ▼                     ▼
        peer viewers        linkpoint-worlds-host
        (personal worlds)   (community/dedicated node, later tier)
```

**`worlds-core` is a Rust crate in this repo**, exposed to shells through a
thin C ABI (Windows/macOS/Linux/Quest/Oculus, mirroring how `linkpoint-base`
ships a native library with a C ABI) and JNI/UniFFI bindings for Android/iOS.
It owns everything that must agree bit-for-bit between peers:

- manifold definitions and gravity/up-vector math,
- deterministic terrain generation from seed,
- the Loro CRDT schema and diff admission rules,
- iroh endpoint, gossip, blobs, ticket encode/decode,
- avatar packet codec and interpolation buffers.

Shells own presentation only: Filament rendering, Compose/SwiftUI/WinUI/Qt
chrome, input, audio. This is the same split the family already uses, and it
is why the guide's Godot/Bevy/PlayCanvas options are **not** adopted: any of
them would be a second viewer to maintain on every platform, abandoning the
Filament renderer, materials, sky/water work and accessibility/layout system
Linkpoint already has. See DECISIONS.md D1.

Why Rust rather than putting this in `linkpoint-base` (Kotlin Multiplatform):
the three load-bearing libraries — **iroh** (QUIC P2P), **loro** (CRDT) and
iroh's gossip/blobs protocols — are Rust. Iroh 1.x ships official Kotlin and
Swift bindings, but only for the core endpoint/connection surface; gossip,
blobs and docs sit outside that stabilized FFI surface. A Kotlin-first design
would therefore still need a Rust shim for exactly the parts Worlds depends
on, while reimplementing manifold/CRDT logic in a second language. One Rust
core with a thin FFI is less total code and one source of truth. D2.

Physics engines (Jolt/Rapier in the guide) are **deferred**: on an analytic
manifold, ground collision is a height function, not a rigid-body problem.
Rapier (Rust, WASM-friendly) is the named candidate if/when dynamic bodies,
vehicles or stacking arrive; it would live inside `worlds-core`. D3.

## 2. Worlds are manifolds

A world document names a manifold; the viewer and core compute local up,
gravity and tangent-plane movement from it every tick.

| Manifold | Up vector | Status |
|---|---|---|
| `sphere` | normalize(pos − center) | MVP (M0) |
| `ring` | inward radial on the ring plane: normalize(−(x, 0, z)) | M4 |
| `flat` | constant +Y (a familiar starter/home world) | M2, trivial |
| `torus`, hyperbolic, portal-linked | — | design only |

Movement uses **parallel transport** (guide §4): the character quaternion is
rotated by the shortest arc from its current up to the new surface normal,
then yawed around the new up. No gimbal lock, no pole flips. The camera is a
clamped-pitch orbit boom in the character's transported frame.

Coordinate convention: **right-handed, Y-up** inside Worlds (glam/Filament
native). Second Life is Z-up and region-local; conversion happens only at an
import boundary if SL-shaped content is ever imported, never inside Worlds
math. D4.

Default planet: radius ~64 m is the working assumption (a ~400 m walk around
the equator — big enough to explore, small enough that the whole world is
one draw and curvature is visible). Joe to confirm; radius is a world
parameter, not a constant. See DECISIONS.md Q3.

### Deterministic generation

- `world_seed: u64`, `gen_version: u32`, `manifold`, `radius` live in the
  CRDT `world` map. `gen_version` is pinned per world so improving the
  noise later never reshapes somebody's existing home.
- Sphere terrain: cubesphere subdivision, vertices displaced along radial
  normals by seeded 3D simplex noise; the *same* height function is the
  collision surface, so rendering and walking can never disagree.
- Generation is pure: same seed + version ⇒ identical terrain on every
  peer, phone or host. Only deltas travel.

## 3. Two data channels, never mixed

The guide's core rule is adopted verbatim: **persistent state and ephemeral
state are different systems.**

### 3.1 Persistent: Loro CRDT

| Root | Type | Contents |
|---|---|---|
| `world` | map | seed, gen_version, manifold, radius, name, owner key |
| `scene` | tree | placed objects; per-node map: asset hash, pos/rot/scale as atomic LWW binary blobs (12/16/12 B), owner, permissions |
| `terrain` | map | sparse voxel/height deltas, chunk key `"cx,cy,cz"`, 12-bit local index → material+density |
| `profile` | map | per-identity display name, avatar asset hash (self-writable only) |

Transforms are stored as separate binary blobs per component, never lists,
so concurrent move/rotate merge cleanly (guide §5).

**Admission control is not optional** — this is the guide's biggest gap. A
CRDT merges whatever it is given; in the guide's swarm sketch any peer can
edit or delete the whole world, and a sync request makes any peer broadcast
the full snapshot to anyone who asks. Worlds rules:

- Every diff is attributable: it arrives over an authenticated iroh
  connection (or signed, in gossip) from a known endpoint key.
- The **owner** (world key) and explicitly granted editors may write
  `scene`/`terrain`. Guests are read-only in the MVP; "place request"
  proposals are a later, explicit feature.
- A peer only serves snapshots/diffs to admitted members. Joining requires
  the ticket (which carries the host key) *and*, for private worlds, owner
  approval or an invite capability in the ticket.
- Caps enforced on import: entity count, diff size, asset-hash allowlist
  shape — a hostile or buggy peer cannot balloon memory with one diff.

### 3.2 Ephemeral: avatar datagrams

Unreliable datagrams, 20–30 Hz, dropped if late, interpolated on receipt.
Packet v1 (48 bytes, little-endian):

```
pos [f32;3] · rot quat [f32;4] · vel [f32;3] · tick u32 · flags u32
flags: grounded | flying | typing | voice-active
```

Velocity is included (the guide's 32 B packet lacks it) because dead
reckoning across a curved surface needs it; 48 B is still trivial. Over a
direct iroh connection the sender is authenticated by the connection itself.
Over gossip, relayed frames must be **signed or sender-checked**: the
guide's self-asserted `origin` field lets any peer impersonate any avatar.
Worlds binds frame origin to the gossip sender key and drops mismatches. D5.

Chat is ephemeral-but-reliable: small messages on a bidirectional stream
(or gossip topic at swarm tier), rendered in the viewer's existing chat UI.
Voice reuses the viewer's WebRTC stack at first; Media-over-QUIC is a later
option, not an MVP dependency.

## 4. Networking tiers

| Tier | Who | Transport | When |
|---|---|---|---|
| Solo | just you, offline | none; local snapshot file | M0 |
| Personal | 1–16 invited | direct iroh connections, host = owner's viewer | M1–M2 |
| Swarm | ~8–32 | iroh-gossip topic for diffs/chat/avatar frames | M3 |
| Hosted | community world, always-on | `linkpoint-worlds-host` headless node (this repo) | M4 |
| Mesh | hundreds–thousands | spatial cells + AoI tiers (guide §1.3) | future, design only |

Tickets: an iroh `EndpointTicket` plus world metadata (name, manifold,
world key, optional invite capability), encoded as a copyable string and a
QR code. A ticket is how a World appears in the grid picker as a saved
destination — see VIEWER-INTEGRATION.md.

Relays: iroh's public relays make NAT traversal work out of the box, but
they see connection metadata. Running a Linkpoint relay is a Joe decision
(cost vs. privacy vs. reliability), Q4. The design must keep relay choice a
configuration, never baked in.

Area-of-interest tiers from the guide (full IK nearby, simplified mid,
impostors far) are adopted as the *hosted/mesh* design target. Personal
worlds don't need them; pretending otherwise would bloat the MVP.

## 5. Identity

- Each person holds a recoverable **Root DID** (`did:key:z6Mk...`, Ed25519)
  derived deterministically from a 24-word BIP-39 recovery phrase, separated
  from scoped **delegated device subkeys** (stored in the platform keystore:
  Android Keystore, etc.) and **creator signing subkeys**. See
  [IDENTITY-RECOVERY.md](IDENTITY-RECOVERY.md) and the `worlds-identity/`
  crate for the full specification.
- Each device subkey's public key is its `iroh` `EndpointId` and CRDT session
  identity; a lost device subkey cannot sign key-state rotations or revoke
  other paired devices.
- Second devices (such as `Linkpoint-Android`) pair via a short-lived QR code
  + `iroh` ticket (`lpworld-pair://v1/...`) in <= 4 user actions without
  exporting the Root DID private key.
- A Root-signed, append-only BLAKE3 hash-chained `KeyStateLog` records active
  devices, revoked `EndpointId`s, and creator signing rotations, and
  replicates over `iroh-blobs` so federated worlds reject stolen devices
  within one sync cycle.
- Backup/recovery uses a client-side encrypted vault (`lpvault/v1`: Argon2id
  or platform Passkey PRF + XChaCha20-Poly1305 AEAD), gated before a player's
  first paid marketplace purchase or first creator asset upload. (The TeleFlip
  SD-backup lesson applies: restore must not depend on another device being
  alive.)
- Display name and avatar choice live in the `profile` map, self-signed.
- **Not linked to Second Life identity by default.** Optionally, later, a
  user may publish a signed claim ("this key is Kaleaon Resident") — their
  choice, revocable, never required. D6.

## 6. Assets and the UGC economy

- Assets are **glTF/GLB**, content-addressed by BLAKE3, fetched via
  iroh-blobs on demand, cached locally. A scene node references a hash,
  never a URL.
- Every asset carries a signed provenance manifest (creator Root DID, active
  creator signing subkey, hash, license terms). Worlds/marketplaces reject
  unsigned or tampered assets and verify signing keys against the creator's
  replicated `KeyStateLog`, preserving validity across key rotations.
- Purchases mint a license receipt signed by the creator's active signing
  subkey and bound to the buyer's **Root DID** (surviving device wipes and
  multi-device pairing); resale/transfer rules are enforced by marketplaces
  checking receipts, since (guide §1.4) a rendered mesh can always be ripped
  — the defense is provenance + watermarking + invalidation, not DRM theater.
- Encrypted streaming, geometric watermarking and split-execution WASM
  scripting are **later layers**, in that order of value. MVP ships hash +
  signature + receipt only, and says so honestly.
- **No Second Life assets.** SL inventory, textures and meshes stay in SL.
  Importing them would breach SL ToS and creators' rights and would poison
  the provenance chain on day one. D7.

## 7. Persistence

A world on disk is one file: `<name>.lpworld` = CRDT snapshot + asset hash
manifest (+ optional pinned asset cache). Export/import/share as a file;
hosting pins it; peers cache what they have seen. Snapshot + seed means a
world can be re-hosted by anyone the owner trusts — federation in practice,
not just in the title.

## 8. Platform notes

- **Android first** (Joe's daily viewer), then the mirror carries the seam
  to Windows/iOS/macOS/Linux/Quest/Oculus as each shell adopts the library.
- **Flip phone**: a text client later — chat, who's nearby, world list —
  over the same protocol, no 3D. The protocol must never *require* a GPU.
- **XR**: up-vector is the comfort problem; parallel transport plus a
  "comfort horizon" option (artificial level reference) is the design
  answer, to be validated on a headset before claims are made.
- Performance budget inherits Linkpoint's: sustained frame budget on a
  mid phone, no extra full-screen passes for Worlds features, generation
  and CRDT import off the render thread.

## 9. Blueprint amendments (Dec 11, 2026)

From Joe's *Federated Metaverse & Linkpoint Integration* blueprint (full
text kept with the source guide). Adopted into this design; its
"Linkpoint Next = React/Vite + Rust/Tauri" audit describes React-Linkpoint,
not the current Kotlin/Filament family, and is not followed.

- **TPV isolation is a hard constraint** (TPV Directory application pending):
  SL credentials go only to Linden Lab; federated keys live in a segregated
  vault; caches are partitioned (`cache/sl/` vs `cache/federated/`); the
  watermarker/exporter must never touch SL asset handles; SL splash/ToS
  appear only on SL logins; viewer statistics stay accurate.
- **Precision:** world-space positions are f64 in core/session interfaces;
  rendering is camera-relative f32. f32 loses ~1 mm by ~8.4 km from origin.
- **Gossip cliff:** pre-1.0 iroh-gossip shares one PlumTree across
  publishers — concurrent senders fracture it (5 senders ≈ 10% eager reach
  in iroh's 100-node sim). Design targets per-sender trees + authorized
  topics (gossip 1.0), slow-peer backpressure, and hosted handoff well
  before ~64 avatars. Tiers: 1–16 P2P, 17–64 hybrid anchor, 65+ mesh.
- **Physics candidate revised:** Jolt with double precision +
  cross-platform determinism is the leading candidate when dynamic bodies
  arrive (Rapier lacks comparable large-world evidence); still deferred
  until then — analytic heightfields first (D3).
- **Loro practice:** shallow snapshots for compaction/archival,
  `disableFractionalIndex` where sibling order is unneeded, avoid
  high-churn ordered lists (shard or use maps/tree).
- **Portals:** stencil masking + Lengyel oblique near-plane clipping,
  recursion cap 2–4 with cubemap fallback, ghost collider on exit side,
  pre-warm destination connection on approach.
- **Tangent-plane gateway (optional, later):** a protocol gateway may
  project a manifold neighborhood onto a flat 256 m chart so unmodified
  viewers/Firestorm can visit — a compatibility bridge with known fidelity
  loss, never the primary manifold path (D8).

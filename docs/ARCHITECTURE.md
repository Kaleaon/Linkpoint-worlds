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

**`linkpoint-core` is the shared Rust crate in this repo** (`crates/linkpoint-core`),
connected to **Godot 4** via **GDExtension** (`crates/linkpoint-gdext`) for desktop,
Android, and XR builds, and exported to Kotlin via **UniFFI** (`crates/linkpoint-uniffi`)
so [Linkpoint-Android](https://github.com/Kaleaon/Linkpoint-Android) reuses the exact
same identity, deep-link ticket, CRDT, and packet logic. See
[ADR-0001](adr/ADR-0001-shared-rust-core-godot4-jolt.md) and
[LINKPOINT-COMPATIBILITY-CONTRACT.md](LINKPOINT-COMPATIBILITY-CONTRACT.md).
It owns everything that must agree bit-for-bit between peers:

- manifold definitions and `glam` parallel-transport gravity/up-vector math,
- deterministic terrain generation from seed,
- the `loro` CRDT schema (`LoroDoc`) and diff admission rules,
- `iroh` endpoint, `EndpointTicket` deep-link encode/decode, and P2P sync,
- versioned `Linkpoint-Android` compatibility schemas (`schema_version: 1`),
- 32-byte ephemeral `AvatarPacket` codec and tick filtering.

**3D Engine & Physics (locked in ADR-0001):**
- **Godot 4** (MIT) is the selected 3D engine for native desktop (Linux/Windows/macOS),
  Android, and XR clients, communicating with `linkpoint-core` over GDExtension.
  Unselected engine candidates (Bevy, PlayCanvas) are removed; browser-first WebGPU
  deployment via PlayCanvas is out of scope for the initial native MVP.
- **Jolt Physics** (C++, MIT) with double-precision support is the selected Godot 4
  physics backend for planetary and ring-world manifolds (Rapier removed). Global
  gravity is zeroed so `linkpoint-core` drives per-body tangent-space gravity.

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

- One Ed25519 keypair per person (per device, with export/backup), stored
  in the platform keystore (Android Keystore, etc.). The public key is the
  iroh endpoint ID, the asset-signing key and the CRDT author identity —
  `did:key`-shaped, no registry.
- Display name and avatar choice live in the `profile` map, self-signed.
- **Not linked to Second Life identity by default.** Optionally, later, a
  user may publish a signed claim ("this key is Kaleaon Resident") — their
  choice, revocable, never required. D6.
- Losing the key loses the worlds it owns; backup/export UX is therefore
  part of M2, not an afterthought. (The TeleFlip SD-backup lesson applies:
  restore must not depend on another device being alive.)

## 6. Assets and the UGC economy

- Assets are **glTF/GLB**, content-addressed by BLAKE3, fetched via
  iroh-blobs on demand, cached locally. A scene node references a hash,
  never a URL.
- Every asset carries a signed provenance manifest (creator key, hash,
  license terms). Worlds/marketplaces reject unsigned or tampered assets.
- Purchases mint a license receipt signed by the creator and bound to the
  buyer's key; resale/transfer rules are enforced by marketplaces checking
  receipts, since (guide §1.4) a rendered mesh can always be ripped — the
  defense is provenance + watermarking + invalidation, not DRM theater.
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

## 8. Platform controls, touch input & Android performance budgets

- **Android touch & mobile camera controls** (`Linkpoint-Android` & Godot 4 Android):
  - Left-thumb floating virtual thumbstick (deadzone `0.12`, outer sprint ring at `0.85`)
    with dedicated Jump and Fly buttons on the lower-right.
  - Right-half single-finger drag orbits the parallel-transport camera (pitch clamped
    `[-80°, +80°]`); two-finger pinch adjusts boom distance (`2.0 m–12.0 m`); double-tap
    recenters behind the avatar.
  - Tap-to-select + surface-normal-aligned transform gizmo ring for collaborative editing.
- **Desktop controls** (Linux, Windows, macOS): `WASD`/arrows for tangent-plane movement,
  `Space` jump, `F` fly, right-mouse drag / pointer-lock orbit look, scroll wheel boom zoom.
- **XR controls** (OpenXR / Quest): left-stick tangent locomotion or manifold teleport arc,
  head-tracked 6DoF with right-stick snap-turn (`30°`) and optional comfort horizon lock.
- **Android performance budgets** (mid-range ARM64 target, Godot Mobile renderer + ETC2/ASTC):
  - Frame time `<= 16.6 ms` (60 FPS target, 30 FPS thermal fallback), with CRDT import,
    `iroh` I/O, and terrain meshing off the render thread.
  - Draw calls `<= 120` per frame; visible scene `<= 250k` triangles; avatar LOD0
    `<= 20k` triangles (automatic `capsule_fallback` above budget).
  - Memory `<= 512 MB` total RSS (`<= 180 MB` GPU textures); cellular avatar datagrams
    capped at 20 Hz (`640 B/s` per remote avatar at 32 B/packet).
- **Flip phone**: a text client later — chat, who's nearby, world list —
  over the same protocol, no 3D. The protocol must never *require* a GPU.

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

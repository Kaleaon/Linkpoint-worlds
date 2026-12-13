# MVP plan

Two tracks (VIEWER-COMPATIBILITY.md), sequenced so something renders in the
real viewer as early as possible. Each slice has a done-when that can be
checked, not vibes. Joe's scope calls: both form factors, all three
sources, both sharing scopes — refinable; the slices below order them, they
do not drop any.

## Track A — classic worlds (compatibility)

### A1. Design lock (this commit)

Docs in this repo: architecture, world format, viewer compatibility,
integration, decisions. Done when: landed on `main` and read back.

### A2. `world-format` scaffold — landed Dec 11, 2026 (synthetic proof)

Kotlin module (JVM today, KMP-shaped source sets, zero dependencies):
manifest model for both kinds, `.lpworld` reader/writer, compatibility
validator (incl. blueprint limits: 64 m SL / 256 m OpenSim extents,
0.01 m min part, 65,534 verts/face, 8 materials/part, <256 linked parts,
<52,428,800-byte assets), `.oar` importer + exporter with explicit loss
reports, dependency-free test harness (`bash world-format/verify.sh`).
Proven: manifest/package round-trips, seeded-defect validation, synthetic
`.oar` import → validate → export → re-import.
Not yet: a **real** OpenSim `.oar` round-trip in CI (the original
done-when), glTF→llMesh transcoder, texture-dimension/joint-weight checks
(constants recorded in `ViewerLimits`, enforced when data exists).

### A3. `world-host` from MockGrid

Promote the MockGrid wire behavior into production `world-host` serving a
classic `.lpworld`: login, caps, handshake, terrain, objects, assets.
Embedded mode in Android viewer: "Open world file…" adds a localhost grid
destination and logs in.
Implementation note (blueprint): viewers send an initial AgentUpdate with
bogus coordinates before the spawn ObjectUpdate — defer interest-list
culling until the first post-spawn AgentUpdate, or the world renders empty.
TPV isolation is a hard constraint throughout (TPV Directory application #29
pending): SL credentials only ever to Linden, federated keys in a
segregated vault, partitioned caches (`cache/sl` vs `cache/federated`),
watermarker/exporter never touch SL asset handles, SL splash/ToS only on
SL logins.
Done when: Joe opens an `.oar`-derived world on his phone in Linkpoint,
walks around it, and the same world renders in a second shell unchanged.

### A4. Explorer + directory (local/LAN)

Standalone explorer app v1: local packages, map tiles, search/filter,
"Open in Linkpoint" handoff; LAN hosting with invite code; grid bookmarks
(live SL/OpenSim destinations listed beside local worlds).
Done when: a world hosted on one device is joined from another on the LAN
by invite code, through the picker.

## Track B — manifold worlds (non-Euclidean)

### B0. Offline planet spike in the viewer

Grid-picker entry "My World"; deterministic sphere terrain; parallel-
transport movement/camera including poles; place/remove simple props;
persist locally. Pure-Kotlin local implementation behind the
`WorldSession` interface (VIEWER-INTEGRATION.md §5) or Rust core first —
Joe's call, Q1.
Done when: Joe walks all the way around his planet on his phone, over
both poles, without a camera flip, and his placed props survive restart.

### B1. `worlds-core` Rust crate

Manifold math + generation + packet codecs with test vectors; Loro schema
with admission rules; iroh host/join by ticket; CLI host/join proof.
Done when: two CLI peers sync a CRDT edit and 30 Hz avatar datagrams, and
a non-editor peer's edit is refused.

### B2. Viewer joins a hosted planet

Ticket/QR join from the picker, two avatars, chat in existing UI, synced
prop placement, identity keypair + backup/export, and **WebRTC spatial
voice** over authenticated `iroh` signaling streams (`planet-voice-signal/1`
bound to Ed25519 peer keys, reusing each shell's existing WebRTC audio
stack off the Filament render thread). `PlanetRenderer` feeds each peer's
interpolated 3D position and local tangent-plane orientation to the shell
audio engine; `worlds-core` sets the `voice-active` bit in 48-byte avatar
datagrams when local VAD triggers and clears it immediately on mute.
Microphone permission denial or WebRTC failure degrades gracefully to text
chat with a status badge and retry action without disconnecting
`WorldSession`. Voice never uses Second Life credentials, SL voice servers,
or SL identity claims (TPV isolation).
Done when: two phones on different networks share one planet by ticket,
talk with smooth 3D tangent-plane spatial attenuation, and degrade cleanly
to text chat when microphone permission is denied.

### B3. Swarm + assets

iroh-gossip tier (8+), saved worlds in the picker, glTF props via
iroh-blobs with signed provenance, profile/avatar choice, and **swarm
WebRTC voice** with active-speaker indicators driven by the `voice-active`
datagram flag, `PlanetMain` mute/deafen/push-to-talk/input-device/per-peer
mute controls, and a nearest-N full-mesh WebRTC peer cap (default 12
nearest peers) to stay within mobile CPU and uplink budgets.
Done when: 8 peers hold one world with edits merging, active-speaker voice
indicators, mute/deafen/per-peer mute controls, and no central server.

### B4. Ring world, hosted node, moderation

Ring manifold; `linkpoint-worlds-host` always-on node; kick/ban by key,
editor grants; federated directory listings for both tracks.
Done when: a ring world is listed in the directory, joined from the
picker, and its owner can remove a griefer by key.

## Later, explicitly not MVP

Server meshing / thousands of avatars, AoI impostors, portals, hyperbolic
worlds, encrypted asset streaming + watermarking, WASM scripting,
marketplace/payments, MoQ voice. Designed in ARCHITECTURE.md so the MVP
does not paint them into a corner; promised to nobody until scheduled.

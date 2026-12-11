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

### A2. `world-format` scaffold
KMP module: manifest model, `.lpworld` reader/writer, validator, tests.
`.oar` importer for terrain + objects + assets.
Done when: a real OpenSim `.oar` round-trips import → validate → export
with a written loss report, in CI.

### A3. `world-host` from MockGrid
Promote the MockGrid wire behavior into production `world-host` serving a
classic `.lpworld`: login, caps, handshake, terrain, objects, assets.
Embedded mode in Android viewer: "Open world file…" adds a localhost grid
destination and logs in.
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
prop placement, identity keypair + backup/export.
Done when: two phones on different networks share one planet by ticket.

### B3. Swarm + assets
iroh-gossip tier (8+), saved worlds in the picker, glTF props via
iroh-blobs with signed provenance, profile/avatar choice.
Done when: 8 peers hold one world with edits merging and no central server.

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

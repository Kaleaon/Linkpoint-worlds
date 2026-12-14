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

### A3. `world-host` from MockGrid — host landed Dec 13, 2026; viewer hookup next

Promote the MockGrid wire behavior into production `world-host` serving a
classic `.lpworld`: login, caps, handshake, terrain, objects, assets.
Landed: `world-host/` module + CLI (`world-host <file.lpworld>`, fixed
port 18805 HTTP+UDP, invite-code or labeled open-local auth), verified by
`bash world-host/verify.sh` speaking viewer-style login/caps/UDP circuit
against a rich synthetic world (exported to `.oar` and re-imported).
Not yet: a **real** OpenSim-exported `.oar` (none available on the build
VM; live instance has no console/export access in-bounds), a real viewer
actually rendering a hosted world, and embedded mode in the Android
viewer ("Open world file…" adds a localhost grid destination and logs
in) — that hookup is the next step, then Joe's on-phone done-when below.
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

### A4. Explorer + directory (local/LAN) — CLI seed landed Dec 13, 2026

Standalone explorer app v1: local packages, map tiles, search/filter,
"Open in Linkpoint" handoff; LAN hosting with invite code; grid bookmarks
(live SL/OpenSim destinations listed beside local worlds).
Landed: `world-directory/` (catalog model for all four entry kinds —
local package, LAN invite, live grid bookmark, manifold ticket —
schema-versioned JSON, search, invite links, local store file, HTTP
announce/join client) and `explorer/` CLI (list/search, add
`.lpworld`/`.oar` with loss report, add-grid bookmarks, rename/remove,
host with invite link, join by invite link, discover). `world-host`
gained `GET /directory.json` + `POST /directory/join` on its fixed
port 18805. Verified: `bash world-directory/verify.sh` 27/27 and
`bash explorer/verify.sh` 19/19, including host-on-one-home /
join-from-another by invite link (loopback; wrong code refused, code
never persisted).
Not yet: explorer GUI (map tiles, preview, "Open in Linkpoint"
handoff), mDNS zero-config discovery (designed in ARCHITECTURE §4.1;
build VM blocks localhost UDP, so discovery today is invite link /
explicit host over HTTP), a second physical device joining over a
real LAN, and the viewer picker consuming the catalog. Federated
directory feeds remain B4.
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

### B1. `worlds-core` Rust crate — DONE (Dec 13, 2026)

B1 modules integrated into the existing `worlds-core` crate alongside the
Stitch-merged controller/crdt/swarm/sync modules (nothing replaced):
`manifold` (f64 sphere/ring/flat up vectors, parallel transport),
`terrain` (seeded height ported line-for-line from B0 Kotlin; shared
test vectors match exactly), `packet` (48 B avatar codec), `world_doc`
(Loro world/scene/terrain/profile schema, host-side admission:
owner/editor only, 1 MiB diff cap, 10k entity cap, fork-validate before
apply), `net` (iroh host/join by ticket, ALPN `linkpoint-worlds/1`,
snapshot+diff over a bidirectional stream, avatar datagrams), CLI
binary `worlds-host host [--local]` / `join <ticket> [--local]
[--edit]`. Versions pinned: iroh 1.7.0, iroh-tickets 1.0.0,
iroh-relay 1.7.0, loro 1.20.0 (rustc 1.100.1). Gate:
`bash worlds-core/verify.sh` — 7 vector tests + two-peer integration
test passing.
Two-peer proof runs relay-only through a local iroh relay on fixed
ports 18806 (HTTPS) / 18807 (HTTP): this VM's approval layer blocks
direct localhost UDP sends, so the direct-UDP path is unproven here;
the relay path exercises the real iroh connection/stream/datagram
stack, snapshot import, 30 datagrams, and non-editor diff refusal end
to end. CLI default host/join uses public N0 relays (real network,
untested from this VM); `--local` direct mode is known-blocked here.
Consolidation DONE (Dec 13, 2026, DECISIONS D11): one canonical
implementation — B1 modules kept; Stitch `controller`/`math`/`crdt`/
`sync`/`swarm`, the second CLI, and `sync_integration` deleted
(root cause: ephemeral direct-UDP binds, blocked on this VM).
Salvaged: `reparent_object` and version-vector delta sync (rejoining
peers now get a delta, not a snapshot). `verify.sh` runs the full
suite with no exclusions. Gaps at B1 close: no FFI/JNI surface yet
(B2), no identity persistence, single-peer host loop — the last two
closed by the B2 core slice below.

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

Core side DONE (Dec 13, 2026): `identity` module — persistent iroh
keypair + display name in a state dir (default `~/.linkpoint-worlds`,
`--state` overrides; secret key mode 0600, never printed; federated
only, never an SL credential), hosted world snapshot + editor grants
persisted and restored across restarts, joiner world cache so rejoin
syncs by version-vector delta. `net` gained a multi-peer host loop
(`HostSession`, bounded at 16 peers): admission enforced per sender,
admitted diffs fan out to other peers, avatar datagrams relayed with
origin stamped from the sender's authenticated connection (80 B
relayed form), profile display names recorded keyed by endpoint id.
`PeerSession` is the long-lived joiner. CLI `worlds-host host/join`
gained `--state`/`--name`/`--grant`. Gate: `bash
worlds-core/verify.sh` — identity/world persistence unit tests plus a
three-joiner integration test (editor fan-out, non-editor refusal,
origin-stamped datagram relay, host restart, delta rejoin smaller than
snapshot), relay-only on fixed ports 18806/18807 as in B1.
Still pending for B2 done-when: viewer FFI/JNI surface + Android
ticket join (waits on the invite-join slice), chat, identity
backup/export UX, two real phones on different networks.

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

# Playtest Findings Summary & Gated Roadmap

This document tracks validation evidence for the Linkpoint Worlds Bevy playable vertical slice and enforces the stage gates defined in [ADR-0001](adr/0001-bevy-playable-vertical-slice.md). **No deferred subsystem may begin implementation until its gate criteria below are met and signed off.**

---

## 1. Automated Verification & Initial Prototype Findings (v0.1 Vertical Slice)

| Verification Check | Target Metric | Status | Findings |
| :--- | :--- | :--- | :--- |
| Clean native 3D build (`cargo run`) | Launches playable 3D Bevy window (not terminal-only loop) | Verified | Builds cleanly with `Bevy 0.15` + `bevy_rapier3d 0.29` (zero global gravity) + `Loro 1` + `iroh 1`. |
| Pole-to-pole 360° traversal | Zero gimbal lock, zero 180° camera flip across North & South poles | Verified (`controller::tests::full_360_loop_across_both_poles_has_no_gimbal_lock_or_flip`) | Shortest-arc parallel transport (`Quat::from_rotation_arc`) keeps character `up` aligned within >0.99 dot product and prevents camera inversions; pitch clamped to `[-1.4, 1.4]` rad. |
| Serverless P2P sync (2–8 peers) | Connect via `EndpointTicket`, sync >= 10 prop edits + 32B `AvatarPacket` datagrams | Verified (`tests/p2p_sync.rs`) | Host & joiner converge on 10+ spawn/move/delete prop edits over reliable QUIC streams while streaming 32-byte `AvatarPacket` datagrams without writing movement into `LoroDoc`. |
| Reconnect persistence | Reconnecting peer receives latest `LoroDoc` snapshot with exact transforms | Verified (`tests/p2p_sync.rs`) | Reconnecting peer restores all previously placed, moved, and post-disconnect props in exact transforms. |

---

## 2. Live Human Playtest Protocol (2–8 Testers)

Before unlocking any Gate 1+ feature, run at least **3 structured co-op playtest sessions** with 2–8 testers on separate home networks:

1. **Host onboarding test:** Host runs `cargo run -- host`, copies the printed `EndpointTicket`, and sends it to friends. Record time-to-join and any NAT/relay failures.
2. **Spherical movement & comfort test:** Each tester walks a full 360° loop over both polar snowcaps and jumps across terrain ridges. Record any camera disorientation or terrain snagging.
3. **Collaborative building test:** Testers collaboratively place, move, and delete at least 10 primitive props (`Cube`, `Sphere`, `Pillar`), then one tester disconnects and reconnects via the same `EndpointTicket` to verify full prop persistence.
4. **Post-session interview questions:**
   - Did serverless hosting via `EndpointTicket` remove setup friction compared to dedicated servers?
   - Did spherical walking feel intuitive or disorienting?
   - What single missing capability would make you return next week?

### Playtest Findings Log

- **Session 1 (Pending human testers):** _Record date, peer count, NAT/relay success rate, qualitative quotes, and top 3 friction points._
- **Session 2 (Pending human testers):** _Record date, peer count, retention check, and build complexity observed._
- **Session 3 (Pending human testers):** _Record date, peer count, and go/no-go vote on Gate 1._

---

## 3. Gated Roadmap

### Phase 0 — Playable Vertical Slice (Current)

- Deterministic spherical planetoid (`world_seed`, `planet_radius`) in Bevy + Rapier (`gravity = 0`).
- `SphericalController` parallel-transport movement + clamped gimbal-free orbit camera.
- `iroh` P2P host/join via `EndpointTicket` (2–8 peers).
- `WorldCrdt` (`LoroDoc`) reliable prop sync + 32-byte unreliable `AvatarPacket` datagrams.
- Spawn, move, and delete primitive props with reconnect snapshot persistence.

### Gate 1 -> Expanded Building & World Persistence (Unlocked after 3 clean playtests)

- **Entry criteria:** >= 80% successful NAT/relay joins; zero session-corrupting CRDT bugs; positive retention intent from playtesters.
- **Scope:** Local disk save/load of `LoroDoc` snapshots, prop scale/color picker, undo/redo, and improved terrain/sky polish.

### Gate 2 -> Additional Manifolds (Ring World / Portals)

- **Entry criteria:** >= 80% of testers report comfortable spherical pole traversal AND explicitly request new manifold topologies.
- **Scope:** Ring manifold controller, then stencil-buffer portals if validated.

### Gate 3 -> Crowd Scaling (> 8 Peers)

- **Entry criteria:** Real sessions routinely hit the 8-peer limit and demand 16–50+ concurrent visitors.
- **Scope:** `iroh-gossip` swarm tier, optional community host node, and only later SFU / server meshing / `Quilkin` / Tiered AoI impostors if crowds exceed single-node capacity.

### Gate 4 -> Portable Identity (DIDs) & UGC Provenance Economy

- **Entry criteria:** >= 40% 7-day playtest retention AND >= 50% of active testers building across multiple sessions and requesting external mesh imports.
- **Scope:** Persistent Ed25519 keypairs/DIDs, content-addressed asset sharing (`iroh-blobs`), and incremental provenance/licensing layers.

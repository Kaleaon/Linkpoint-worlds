# ADR-0001: Lock Vertical Slice Stack to Bevy, Rapier, Loro, and iroh

- **Status:** Accepted
- **Date:** 2026-12-11
- **Scope:** Playable native multiplayer vertical slice (`linkpoint-worlds`)

## Context

The initial Linkpoint Worlds design bundled five high-complexity subsystems simultaneously—non-Euclidean portals/rings/hyperbolic manifolds, serverless-to-SFU escalation, dynamic server meshing with `Quilkin` and Tiered AoI impostors, decentralized identities (DIDs), and a five-layer anti-theft UGC economy—before shipping any playable 3D client. Building all five subsystems upfront violates *Focused Utility -> Essential* and delays validating whether players actually enjoy spherical planetoid exploration and serverless co-op building.

## Decision

For the initial playable vertical slice, we lock the native client stack to four pure-Rust crates:

1. **3D Engine & ECS:** `Bevy` (`0.15`) — unified Rust ECS, PBR rendering, windowing, input, and HUD without requiring external editor bindings or dedicated servers.
2. **Physics:** `Rapier` (`bevy_rapier3d 0.29`) — zero global gravity (`Vec3::ZERO`) with per-tick local tangent-space gravity, capsule player collisions, and exact trimesh terrain collision for deterministic spherical planetoids.
3. **Persistent World State:** `Loro` (`loro 1`) — `WorldCrdt` (`LoroDoc`) storing deterministic `world` parameters (`seed`, `manifold = "sphere"`, `radius`) and a `scene` `LoroTree` of primitive props with atomic LWW binary transforms.
4. **Serverless P2P Transport:** `iroh` (`1`) + `iroh-tickets` (`1`) — direct QUIC connections for 2 to 8 peers via shareable `EndpointTicket`, syncing `WorldCrdt` snapshots/diffs over reliable bidirectional streams and streaming 32-byte `AvatarPacket` updates over unreliable QUIC datagrams.

### Hard Guardrails

- **Never write 20–30 Hz avatar movement into `LoroDoc`.** Ephemeral movement travels exclusively over unreliable QUIC datagrams.
- **Zero dedicated server requirement.** Standard desktop hardware hosts and joins private sessions directly.

## Explicitly Deferred Subsystems & Validation Gates

The following four subsystems are **explicitly out of scope** for this vertical slice and may not be started until their corresponding validation gate is passed and recorded in `docs/PLAYTEST-AND-ROADMAP.md`:

| Deferred Subsystem | Why Deferred | Required Validation Gate |
| :--- | :--- | :--- |
| **1. Stencil-buffer portals, ring worlds, and hyperbolic manifolds** | High rendering/physics complexity before proving spherical traversal is fun and nausea-free. | >= 80% of playtesters complete a 360-degree pole-to-pole loop without camera disorientation and request additional manifold shapes in post-session interviews. |
| **2. SFU escalation, dynamic server meshing, `Quilkin` routing, and Tiered AoI impostors** | Premature scale optimization; 2–8 friend sessions do not require cluster infrastructure. | Organic playtest sessions regularly hit the 8-peer cap and retention data shows sustained demand for > 16 concurrent visitors in a single world. |
| **3. Decentralized Identities (DIDs)** | Key-management UX friction before validating repeat return visits. | >= 40% 7-day playtest retention where testers explicitly ask for portable cross-world identity and persistent friend lists. |
| **4. Five-layer anti-theft UGC economy** (signed provenance, encrypted streaming, 3D watermarking, split WASM execution, federated licensing) | Highest engineering and operational burden; meaningless without an active builder community. | >= 50% of active playtesters build/edit props across >= 2 sessions and request custom external mesh imports with creator attribution. |

## Consequences

- **Positive:** Clean `cargo run` from the repository root launches a playable 3D spherical planetoid window with Rapier collisions, parallel-transport pole traversal, persistent Loro prop editing, and serverless iroh P2P sharing for 2–8 peers.
- **Trade-off:** The vertical slice intentionally omits multi-platform viewer shell integration (Filament/Kotlin), custom asset imports, and large-crowd networking until playtest evidence justifies their cost.

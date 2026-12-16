# ADR-0001: Shared Rust Core (`linkpoint-core`) with Godot 4 and Jolt Physics

- **Status:** Approved
- **Date:** 2026-12-11
- **Decision Makers:** Linkpoint Worlds Architecture & `Linkpoint-Android` Maintainers
- **Supersedes:** Unresolved engine and physics candidates in the initial *Federated Non-Euclidean Metaverse* design draft

---

## 1. Context

The [Linkpoint-worlds README](../../README.md) promises Linkpoint compatibility, and [Linkpoint-Android](https://github.com/Kaleaon/Linkpoint-Android) is the companion mobile client. However, the original design draft left three 3D engines (**Godot 4**, **Bevy**, **PlayCanvas**) and two physics engines (**Jolt Physics**, **Rapier**) unselected, and omitted a concrete interoperability contract for `Linkpoint-Android`.

Building an MVP without locking the engine, physics backend, and shared protocol crate risks engine rewrites, protocol drift between desktop/XR and Android clients, and broken identity/invite handoffs.

---

## 2. Decision

We standardize on the following cross-platform stack before MVP feature work begins:

1. **Shared Rust Protocol & Simulation Core (`linkpoint-core`):**
   - Package `glam` manifold math (spherical and ring parallel-transport gravity/camera), `loro` CRDT persistent world state, 32-byte ephemeral `AvatarPacket` wire codecs, versioned `Linkpoint-Android` compatibility schemas, and `iroh` P2P QUIC networking into a single Rust workspace crate (`crates/linkpoint-core`).
   - Strictly separate persistent `LoroDoc` world state (reliable QUIC streams) from ephemeral 20–30 Hz `AvatarPacket` movement updates (unreliable QUIC datagrams).
   - Target clean compilation across **Linux**, **Windows**, **macOS**, and **Android ARM64 (`aarch64-linux-android`)**.

2. **3D Engine: Godot 4 via GDExtension (`linkpoint-gdext`):**
   - Select **Godot 4** (MIT) as the 3D engine for native desktop, Android, and XR clients.
   - Connect `linkpoint-core` to Godot 4 through **GDExtension** (`crates/linkpoint-gdext`), keeping protocol, CRDT, and manifold math in Rust while leveraging Godot 4's Mobile/Forward+ renderers, OpenXR support, and editor tooling.

3. **Physics Backend: Jolt Physics with Double-Precision Support:**
   - Select **Jolt Physics** (C++, MIT) as the Godot 4 physics backend (`physics/3d/physics_engine="Jolt Physics"`), with double-precision support enabled for large-scale planetary and ring-world manifolds.
   - Global gravity is zeroed (`(0, 0, 0)`) so `linkpoint-core` drives per-body tangent-space gravity and parallel-transport orientation cleanly across poles and ring interiors.

4. **Android Companion Interoperability via UniFFI (`linkpoint-uniffi`):**
   - Export Kotlin bindings from `linkpoint-core` using **UniFFI** (`crates/linkpoint-uniffi`) so [Linkpoint-Android](https://github.com/Kaleaon/Linkpoint-Android) executes the exact same DID-to-Linkpoint identity mapping, portable avatar manifest validation, inventory receipt verification, `EndpointTicket` deep-link parsing, `LoroDoc` sync, and 32-byte `AvatarPacket` codec without protocol translation.

---

## 3. Alternatives Considered & Rejected

| Candidate | Category | Reason Rejected |
| :--- | :--- | :--- |
| **Bevy** | 3D Engine | Pure-Rust ECS lacks Godot 4's mature editor, Android mobile renderer maturity, and turnkey OpenXR workflow for native cross-platform MVP delivery. |
| **PlayCanvas** | 3D Engine | Browser-first WebGPU deployment is explicitly out of scope for the initial native desktop/Android/XR MVP. |
| **Rapier** | Physics Engine | Does not ship as Godot 4's native drop-in physics backend and lacks Jolt Physics's proven double-precision planetary-scale track record in Godot 4. |
| **Protocol-specific reimplementation in Kotlin** | Android Bridge | Reimplementing `loro` CRDTs, `iroh` tickets, and manifold math in Kotlin invites subtle divergence; UniFFI gives `Linkpoint-Android` a single Rust source of truth. |

---

## 4. Guardrails & Deferred Scope

- **Persistent vs. Ephemeral Split:** 20–30 Hz avatar movement datagrams must never be written into `LoroDoc`.
- **Schema Versioning:** Every compatibility struct and deep link carries an explicit `schema_version` / `v` field so older `Linkpoint-Android` clients never silently misparse future updates.
- **Post-MVP Server Meshing:** Full dedicated server meshing with **Quilkin** and **Media over QUIC (MoQ)** remains a post-MVP milestone after P2P compatibility between Godot 4 and `Linkpoint-Android` is proven.
- **TPV Isolation:** Second Life credentials stay strictly inside Linden Lab authentication flows; Worlds keys (`did:key`) live in a segregated keystore vault, and Second Life proprietary assets are never imported into Worlds receipts.

---

## 5. Consequences

### Positive

- Zero protocol drift between Godot 4 (desktop/Android/XR) and `Linkpoint-Android`.
- Double-precision Jolt Physics eliminates floating-point jitter on planetary and ring manifolds.
- CI verifies `linkpoint-core`, `linkpoint-gdext`, and `linkpoint-uniffi` (including Android ARM64 and Kotlin binding generation) on every pull request.

### Trade-offs

- Double-precision Godot 4 builds require compiling `linkpoint-gdext` against a double-precision Godot binary (`--features double-precision` / `api-custom`); standard CI validates the prebuilt Godot 4.4 API surface while keeping `double-precision` feature-gated.
- Maintainers must keep `uniffi` and `godot` crate versions synchronized with `Linkpoint-Android` and Godot 4 releases.

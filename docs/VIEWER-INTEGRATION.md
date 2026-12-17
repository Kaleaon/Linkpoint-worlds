# Loading a World in the Linkpoint viewer

Joe's question (Dec 11, 2026): *can the viewer load Linkpoint Worlds as a
world option, in grids?*

**Verdict: yes — by two different routes, one per track**
(VIEWER-COMPATIBILITY.md). A *classic* world genuinely is a grid entry: the
local `world-host` speaks the Linden/OpenSim contract, so the picker entry
points at it like any custom grid and every shell renders it unchanged. A
*manifold* world belongs in the same destination list — that is where a
user looks for "where am I going today?" — but must not pretend to be a
Linden grid underneath; it loads as a native destination kind. The rest of
this document is the evidence and the manifold seam design, checked
against the current Android viewer source.

## Why it can't just be another grid entry

Today's grid model (`core/.../login/Login.kt`) is entirely Linden-shaped:

```kotlin
data class Grid(
    val key: String, val label: String, val loginUrl: String,
    val splashUrl: String = "", val destinationsUrl: String = "",
    val gridInfoUrl: String = "", val statusApiUrl: String = "",
    val termsUrl: String = "",
)
```

Presets are Agni, Aditi, OSgrid, Kitely (+ a dev mock). Custom grids are
added by URL, probed via OpenSim's `/get_grid_info`, validated as http(s)
login URIs, and persisted as JSON. Login is XML-RPC `login_to_simulator`
with username/password, optional MFA, ToS acceptance, then a UDP circuit to
a simulator, capabilities, region, inventory, balance, groups…

A manifold world has none of that: no login server, no password, no
region, no UDP simulator, no caps. Faking it — simulating a planet behind
flat 256 m regions over the Linden protocol — would inherit every
assumption manifold worlds exist to escape (flat gravity, Z-up region
coordinates, server-authoritative everything). Rejected for Track B; the
same protocol-native host is exactly right for Track A classic worlds,
which *are* region-shaped. See DECISIONS.md D8.

The other two options:

1. **Separate app** ("Linkpoint Worlds" standalone). Clean, but splits the
   user base, duplicates the renderer/chat/settings/accessibility work on
   every platform, and breaks the family pattern. Rejected.
2. **Native destination kind inside the viewer** (chosen). One picker, two
   session types. The Linden path is untouched; the Worlds path is new code
   behind a discriminator.

## The seam, concretely (Android first)

### 1. Destination model

The canonical picker contract lives in `world-format` (`commonMain`,
`app.linkpoint.worlds.format.Destination`) as a zero-dependency sealed type
shared across Linkpoint Viewer shells and the standalone explorer:

```kotlin
sealed class Destination {
    abstract val key: String
    abstract val label: String
    abstract val description: String
    abstract val mapTileUri: String

    data class LindenGrid(
        override val key: String,
        override val label: String,
        val loginUrl: String,
        val splashUrl: String = "",
        val destinationsUrl: String = "",
        val gridInfoUrl: String = "",
        val statusApiUrl: String = "",
        val termsUrl: String = "",
        val regionName: String = "",
        val slurl: String = "",
        override val mapTileUri: String = "",
        override val description: String = "",
    ) : Destination()

    data class ClassicPackage(
        override val key: String,
        override val label: String,
        /** Local file path or content URI for a `.lpworld` or `.oar` file. */
        val packageUri: String,
        val sourceFormat: ClassicSourceFormat = ClassicSourceFormat.LPWORLD,
        /** Optional live SL/OpenSim login URI or SLURL pointer (`classic.remoteGrid`). */
        val remoteGrid: String = "",
        override val mapTileUri: String = "",
        override val description: String = "",
        val tierBadge: PlatformTierBadge = PlatformTierBadge.UNKNOWN,
        val validationSummary: ValidationSummary? = null,
        val importLossSummaries: List<String> = emptyList(),
    ) : Destination()

    data class ManifoldWorld(
        override val key: String,
        override val label: String,
        /** Unsigned 64-bit decimal seed (`0`..`18446744073709551615`), validated via `WorldSeeds` / `toULongOrNull()`. */
        val seed: String = WorldSeeds.MIN_SEED,
        /** Optional saved iroh invite ticket (host key + world metadata). */
        val ticket: String = "",
        val shape: ManifoldShape = ManifoldShape.SPHERE,
        val genVersion: Int = 1,
        val radius: Double = 64.0,
        val ownerKey: String = "",
        override val mapTileUri: String = "",
        override val description: String = "",
    ) : Destination()
}
```

- **Full `u64` seed safety**: `ManifoldWorld.seed` is stored as an unsigned
  64-bit decimal `String` matching `Manifest.kt` (`ManifoldSpec.seed`),
  validated through `WorldSeeds` (`toULongOrNull()`). Seeds above
  `Long.MAX_VALUE` (`9223372036854775807`) up to `18446744073709551615`
  never overflow or round in JSON.
- **No Linden protocol leakage**: `ManifoldWorld` deliberately excludes
  Linden login URLs, passwords, and `ViewerSession` state.
- **Honest Classic listing**: `ClassicPackage` carries `packageUri`,
  optional `remoteGrid`, `mapTileUri`, `tierBadge` (`Flip-phone ready`,
  `Phone ready`, `Desktop only`, `Exceeds desktop budget`, `Needs fixes`),
  `validationSummary`, and plain-language `importLossSummaries` so packages
  with warnings or validation errors still list visibly per
  `docs/WORLD-FORMAT.md`.
- **Backwards compatibility**: `Destination.fromJson` defaults an omitted
  `"kind"` to `linden_grid` and ignores unknown keys, so every stored custom
  grid decodes cleanly without migration. Preset keys stay reserved; local
  Classic and Manifold keys are namespaced (`classic:…`, `world:…`).
- **Presets**: Alongside Agni, Aditi, OSgrid, and Kitely, the picker offers
  **"Open world file…"** (`ClassicPackage` from `.lpworld` or `.oar`),
  **"My World"** (`ManifoldWorld` offline planet, seed stored as an unsigned
  decimal string), and **"Join a World…"** (paste/scan an invite ticket,
  then optionally save it as a named destination).

### 2. Login screen branches on destination variant

`LoginScreen.kt` renders the unified picker from presets + saved
destinations; each variant displays its icon/map tile and swaps the form:

- `Destination.LindenGrid`: username, password, MFA, ToS — unchanged.
- `Destination.ClassicPackage`: map tile, platform-tier badge (for example,
  *Phone ready* or *Desktop only*), plain-language validation summary and
  any `.oar` import loss notes before launch, with *Open locally* (via
  `world-host`) or *Open on grid* when `remoteGrid` is set.
- `Destination.ManifoldWorld`: display name (prefilled from profile), and
  either *Enter my world* / *Host my world* (shows ticket + QR) / ticket
  field for joining. No password field — identity is the device Ed25519
  keypair, generated on first use and stored in the Android Keystore.

### 3. Session routing

`Root.kt` currently routes purely on `host.session.state`
(`ViewerSession`, the 4,900-line Linden session: region, caps, inventory,
balance, teleport…). Worlds must not be shoehorned into it.

- `ViewerHost` gains `worldSession: StateFlow<WorldSession?>` alongside the
  existing `session`. Exactly one is active at a time.
- `Root` routing becomes: no active session → login; Linden session →
  existing `Main`; world session → `PlanetMain` (new), reusing the chat
  dock, notices, voice controls chrome, and layout packs where they are
  session-agnostic.
- `PlanetMain` reuses the viewer's existing voice bar / participant chrome
  to expose:
  - local **mute** toggle (joins muted or push-to-talk by default),
  - **deafen** toggle (silences all remote peer tracks and stops local
    transmission),
  - **push-to-talk (PTT)** mode + active hold trigger,
  - **input device** selection (wired to the shell audio manager),
  - **per-peer mute and volume** controls with active-speaker badges driven
    by `WorldState.voice.peers[peerId].speaking`,
  - a **voice status badge** (`Connected`, `PermissionDenied`, `Degraded`)
    with a one-tap **Retry voice** action that never disconnects the world
    or interrupts text chat.
- Logout/disconnect returns to the picker from either kind. Crash-dialog,
  update gate and theming wrap both, as they do today.

### 4. Rendering

`WorldRenderer` is constructed with `ViewerSession` plus SL asset fetchers
(mesh/sculpt/material/anim) — it is not reusable as-is, and pretending
otherwise would tangle both paths. What *is* shared, by extraction rather
than by inheritance:

- Filament engine/surface lifecycle (`WorldSurfaceView` pattern),
- `Materials`, `GpuTextures`, sky/environment/water renderers,
- terrain meshing approach (`TerrainRenderer` pattern → cubesphere chunks),
- movement input: joystick/pads already produce directional intent;
  formalize a small `MoveInput(strafe, forward, yawDelta, jump, fly)`
  consumed by either session, so control fixes land once. (This also keeps
  Worlds out of the forward/back dispatch history — it consumes intent,
  not button events.)

New: `PlanetRenderer` (cubesphere terrain, placed glTF props, simple
avatars), parallel-transport camera, manifold-aware avatar placement.
Avatars start as capsule + nameplate (plus active-speaker halo/icon driven
by `WorldState.voice.peers[peerId].speaking`); glTF avatars come with the
asset system (M3) behind an **Avatar Safety Shield**: untrusted peers default
to the safe capsule avatar, users can set per-peer show/hide overrides,
and a one-tap **Safe Mode** toggle reverts untrusted glTF avatars to
capsules immediately without restarting `WorldSession`. SL avatar
appearance/bento does not carry over.

- **Spatial voice pose handoff**: Every frame, `PlanetRenderer` supplies
  the listener's 3D position, orientation quaternion, and local manifold up
  vector along with each remote peer's interpolated 3D position to the
  shell audio engine / `WorldSession` spatializer. All WebRTC audio
  capture, VAD, decoding, and spatial panning run **off the Filament render
  thread** to protect the mobile frame budget.

### 5. Core library

The viewer talks to `worlds-core` (this repo, Rust) through a narrow
interface — `hostWorld(seed)`, `joinWorld(ticket)`, `leave()`, flows of
`WorldState` (terrain params, scene entities, peers, chat, voice state),
local peer safety controls (`mutePeer`, `blockPeer`, `setAvatarOverride`,
`setSafeMode`, `submitAbuseReport`) backed by `PeerSafetyStore` in the
segregated federated vault (never sharing Second Life mute lists or
credentials), and `sendMove(MoveInput)` / `placeObject(...)`. Android
binds via JNI/UniFFI; desktop/XR shells via the C ABI, mirroring
`linkpoint-base` packaging.
Until M1, M0 can implement the same interface in pure Kotlin locally
(offline planet only) so the UX seam is proven before the Rust core lands —
but the interface is designed once, here, so M0 code is throwaway only
below it. That build-order choice is Joe's: DECISIONS.md Q1.

#### `WorldSession` voice hooks & `WorldState` voice contract

`worlds-core` opens an authenticated bidirectional `iroh` control stream
(`planet-voice-signal/1` ALPN, bound to Ed25519 peer keys with admission
control) to exchange WebRTC `SdpOffer`, `SdpAnswer`, `IceCandidate`, and
`Bye` payloads with no central signaling server. Each viewer shell wires
its existing WebRTC audio stack to these `WorldSession` hooks:

- **Control hooks**: `setVoiceEnabled(enabled)`, `setMuted(muted)` /
  `toggleMute()`, `setDeafened(deafened)` / `toggleDeafen()`,
  `setPushToTalk(enabled)`, `setPttActive(active)`,
  `setInputDevice(deviceId)`, `setVoiceActivity(vadActive)`,
  `setPeerVolume(peerId, volume)`, `setPeerMuted(peerId, muted)`.
- **Signaling bridge**: `sendVoiceSignal(peerId, payload)` and
  `voiceSignals: Flow<IncomingVoiceSignal>` (where `from` is derived from
  the authenticated `iroh` `EndpointId`, never trusted from payload bytes).
- **Graceful degradation**: `reportMicPermissionDenied()`,
  `reportVoiceError(reason)`, and `retryVoice()` update voice status
  without disconnecting the `WorldSession` or interrupting text chat.
- **`WorldState` voice fields**:
  - `voice.status`: `Disabled | Connecting | Connected | PermissionDenied | Degraded(reason)`
  - `voice.localMic`: `{ voiceEnabled, muted, deafened, pushToTalk, pttActive, vadActive, transmitting, inputDeviceId }`
  - `voice.peers[peerId]`: `{ connected, speaking, mutedLocally, volume, withinMeshCap, spatial }`
    where `speaking` mirrors the `voice-active` bit (`0x08`) of the 48-byte
    avatar datagram and `spatial` provides `{ distance, gain, pan, localDir }`
    in the listener's local tangent frame.
- **Swarm mesh cap (B3)**: `worlds-core` enforces a nearest-N full-mesh
  WebRTC connection cap (default `maxVoicePeers = 12`) and evicts distant
  peers cleanly so mobile CPU and uplink bandwidth are never saturated.

### 6. What deliberately does not cross over

- SL/OpenSim inventory, currency, groups, land, scripted objects: stay on
  their grids. A World session shows no balance and no inventory button.
- SL identity & SL voice: not asserted or reused in Worlds. Track B voice
  signaling and WebRTC media must **never** use Second Life credentials,
  SL voice servers, or SL identity claims (ARCHITECTURE §4.3).
- Viewer settings that are about the *viewer* (graphics, layout, chat
  appearance, accessibility) apply to both kinds — that is the point of
  one app.

## Effort shape

The picker/login/routing seam is small (days, mostly UI branching + tests).
The real work is `PlanetRenderer` + camera/movement feel (M0) and
`worlds-core` networking/CRDT (M1–M3). Nothing in the Linden path needs to
change behavior, which keeps regression risk to the shipping viewer low:
world code is additive and behind a destination the user explicitly picks.

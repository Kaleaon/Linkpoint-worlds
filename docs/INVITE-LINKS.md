# Custom URI Deep Links & Starter Lobby

Linkpoint Worlds replaces raw CLI `EndpointTicket` copy-paste workflows with
clickable invite links (`linkpoint://join` + fragment-only HTTPS fallback) and
a built-in Starter Lobby.

## 1. Invite Link Format (Protocol v1)

Both link formats carry the same compact base64url-encoded JSON payload in the
URL fragment (`#`):

- **Custom OS URI**: `linkpoint://join#<compact_payload>`
- **Static HTTPS Fallback**: `https://linkpoint.world/join#<compact_payload>`

Because the HTTPS wrapper stores the payload strictly in the URL fragment (`#`),
sensitive `EndpointTicket` data is never sent in HTTP requests or recorded in
web server logs.

### Compact Payload Fields

| Key | Type | Description |
|---|---|---|
| `v` | `u32` | Protocol version (`1`). Rejected before dialing if unsupported. |
| `t` | `string` | Encoded host `EndpointTicket` (`lpticket1_...`). |
| `tp` | `base64url(32B)` | Unique per-world 32-byte `TopicId` (replaces hardcoded `PLANET_TOPIC`). |
| `n` | `string` | World title (1–64 chars). |
| `m` | `string` | Starter manifold (`sphere`, `ring`, or `flat`). |
| `r` | `f64` | World radius in meters (`16.0`–`1024.0`, default `64.0`). |
| `sd` | `string` | Cryptographically random `u64` `world_seed` (replaces hardcoded `42`). |
| `pk` | `base64url(32B)` | Host Ed25519 public key (must match `EndpointTicket.node_id`). |
| `iat` | `u64` | Issued-at Unix timestamp (seconds). |
| `exp` | `u64?` | Optional expiration Unix timestamp (seconds). |
| `sig` | `base64url(64B)` | RFC 8032 Ed25519 signature over canonical payload bytes. |

### Pre-Dial Security Validation

Before dialing any peer, `worlds_core::signed_invite::parse_join_input` enforces:

1. Payload size cap (`MAX_INVITE_PAYLOAD_BYTES = 4096`).
2. Protocol version compatibility (`v == 1`).
3. Metadata bounds (world title, manifold enum, radius bounds).
4. Ed25519 signature verification against `host_pubkey` and ticket `node_id`.
5. Expiration check (`now <= exp`).

Backward compatibility: raw `EndpointTicket` strings (`lpticket1_...`) are also
accepted in the lobby's **Join by Link** input.

## 2. Host Access Controls

- **Rotate Topic ID**: Generates a fresh 32-byte `TopicId` and updates the active
  invite links. Previously shared links fail admission with an actionable error.
- **Lock World**: Rejects all new guest join attempts with `WorldLocked` until
  the host unlocks the world.

## 3. Single-Instance IPC

`worlds-lobby` binds a local IPC socket (`$XDG_RUNTIME_DIR/linkpoint-worlds-lobby.sock`
or temp directory). When the OS launches `worlds-lobby linkpoint://join#...`
while an instance is already running, the new process forwards the URI over IPC
and exits cleanly. The running lobby displays a confirmation modal and switches
worlds inside the existing process.

## 4. Platform Registration & Static Fallback

- **Desktop & Mobile URI handlers**: See `packaging/uri-handlers/` for Linux
  (`.desktop` + `install-linux.sh`), macOS (`Info.plist`), Windows (`.reg`),
  Android (`AndroidManifest-intent-filter.xml`), and iOS (`Info-iOS.plist`).
- **Static HTTPS fallback page**: `web/invite/index.html` decodes the `#`
  fragment client-side, attempts `linkpoint://join#<fragment>`, detects missing
  client installs, and offers platform download links plus 1-click Copy Invite
  Link for paste-to-join after install.

## 5. Quick Start

```bash
# Run all unit & integration tests (zero external crate dependencies)
cargo test --workspace

# Start the built-in Starter Lobby
cargo run -p worlds-lobby -- --port 7878
```

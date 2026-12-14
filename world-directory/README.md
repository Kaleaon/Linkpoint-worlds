# world-directory

The unified catalog (docs/WORLD-FORMAT.md §8, docs/ARCHITECTURE.md §4):
one entry shape for local `.lpworld` packages, LAN invite sessions, live
SL/OpenSim grid bookmarks, and Track B manifold tickets, so a picker can
list them side by side. Schema-versioned JSON; unknown fields ignored on
read, unknown `entryKind` refused loudly, newer schema versions refused.

## Pieces

- `DirectoryEntry` / `DirectoryDocument` (commonMain) — entry model,
  local catalog document, search, upsert/remove. Entries carry
  `verification` + `platformSupport` honesty metadata and
  `inviteRequired`, but **never credentials**: no invite codes, and
  Second Life credentials are not representable (TPV isolation).
- `InviteLink` (commonMain) — the copyable
  `linkpoint-world://join/<host>:<port>?code=…&name=…` line a host hands
  a guest. The code lives here and in the host config only.
- `DirectoryStore` (jvmMain) — the local catalog file, atomic writes.
- `DirectoryClient` (jvmMain) — LAN announce/discover over HTTP against
  the world-host's own fixed port: `GET /directory.json`,
  `POST /directory/join` (invite-code check; same code as `/login`).
  Connections bypass proxies so a code never transits one.

## Transport honesty

Implemented and tested: HTTP announce + invite join against a real
`world-host` on port 18805. **Not** implemented: mDNS/DNS-SD
(`_linkpoint-world._tcp`) zero-config discovery — designed in
ARCHITECTURE §4.1 on top of these same endpoints, but this build VM
blocks localhost UDP sends, so it could not be verified here. Discovery
today is by invite link or explicit host address. Federated/internet
directory feeds are B4, not this slice.

## Verify

```sh
bash world-directory/verify.sh
```

Compiles world-format + world-host + world-directory with kotlinc (zero
dependencies) and runs the harness: model round-trips for all four entry
kinds, schema tolerance, invite-link round-trip, store file, and HTTP
announce/fetch + invite join accepted/refused against a booted host
(invite and open-local modes).

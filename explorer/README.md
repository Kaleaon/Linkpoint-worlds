# explorer

Standalone World Explorer v1 (Track A4) as a CLI seed: local world
library, LAN hosting with invite code, join by invite link, and live
grid bookmarks beside local worlds. The GUI shell (linkpoint-design
Ktheme + layout packs, map tiles, Filament preview, "Open in Linkpoint"
handoff) builds on this core later; `join` already prints the exact
grid destination a viewer picker would use.

## Use

```sh
explorer [--home DIR] [--no-seed] list [query]
explorer init                           # seed or restore starter world + preset grids
explorer create <title> [--template NAME] [--kind classic|manifold]
explorer add <file.lpworld|.oar>        # .oar converts, loss report shown
explorer add-grid <name> <loginUri> [region]
explorer rename <entry> <new title>
explorer remove <entry>
explorer host <entry> [--invite CODE] [--bind ADDR] [--host ADDR]
explorer join <invite-link>             # linkpoint-world://join/…
explorer discover <host[:port]>         # fetch a host's announce
```

Home (default `~/.linkpoint-worlds`): `directory.json` catalog
(world-directory schema) + `worlds/` local `.lpworld` packages. Entries are
addressed by entryId or exact title.

On first run (when `directory.json` does not exist yet), `explorer`
automatically seeds a validated Classic starter world (`Linkpoint Home`) into
`worlds/` along with four public preset grid bookmarks (`Second Life (Agni)`,
`Second Life Beta (Aditi)`, `OSgrid`, and `Kitely`). Pass `--no-seed` to keep
a fresh home directory empty (useful for scripts and tests), or run
`explorer init` at any time to idempotently restore missing starters without
overwriting user-created or renamed entries.

Built-in starter templates for `explorer create`:

- `classic-home` (default for `--kind classic`): starter Classic plaza with
  welcome arch and arrival beacon, ready for `explorer host`.
- `classic-sandbox`: open Classic builder deck with corner beacons.
- `my-world` (default for `--kind manifold`): offline Manifold sphere starter
  world with a deterministic unsigned 64-bit seed.

Hosting binds loopback by default; `--bind 0.0.0.0 --host <lan-addr>`
opts into LAN. The printed invite link is what a guest pastes into
`explorer join` on another device.

TPV isolation: invite codes are checked by the issuing world-host and
never persisted in the catalog; Second Life credentials are never
asked for, stored, or forwarded. Grid bookmarks are pointers only.

## Honest limits (A4 v1)

- CLI only — no GUI, map tiles, or preview rendering yet.
- Discovery is by invite link / explicit host address over HTTP;
  mDNS zero-config discovery is designed (ARCHITECTURE §4.1) but not
  implemented (unverifiable on the build VM, which blocks localhost
  UDP). Federated directory feeds are B4.
- Join proves the directory/invite contract and yields the viewer
  destination; a real viewer rendering the joined world is still the
  A3 done-when, not claimed here.
- Manifold worlds catalog fine but host via worlds-core (Track B),
  not `explorer host`.

## Verify

```sh
bash explorer/verify.sh
```

Compiles the four modules with kotlinc (zero dependencies) and runs
the harness: add `.lpworld`/`.oar`, bookmark, rename/remove, then host
on fixed port 18805 and join from a second explorer home by invite
link (wrong code refused, code never persisted).

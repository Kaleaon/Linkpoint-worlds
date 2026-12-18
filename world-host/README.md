# world-host

Serves one classic `.lpworld` over the Linden/OpenSim contract so any
Linkpoint shell (or Firestorm) can load it as an ordinary grid destination:
XML-RPC `/login`, `/get_grid_info`, seed capability (EventQueueGet,
GetTexture, GetMesh2, ViewerAsset, ExtEnvironment,
FetchInventoryDescendents2), and a UDP simulator (RegionHandshake,
LayerData terrain from the package heightmap, ObjectUpdate from the scene
graph, chat, name lookup, logout). Promoted from the Linkpoint viewer's
MockGrid fixture wire behavior; spec in
[../docs/VIEWER-COMPATIBILITY.md](../docs/VIEWER-COMPATIBILITY.md).

## Run

```sh
world-host <file.lpworld> [--port 18805] [--host 127.0.0.1] \
    [--bind 127.0.0.1] [--invite CODE]
```

Prints the login URI; add it as a custom grid in Linkpoint and log in with
any name. With `--invite`, the invite code is entered as the password
(viewers send it MD5-hashed; the host checks that form). Without it, the
host is in **open local mode** — any name, password ignored — and says so
in its login/welcome text. Bind defaults to loopback; `--bind 0.0.0.0`
opts into LAN.

TPV isolation: the invite code is this host's own credential. It never
asks for, stores, or forwards Second Life credentials.

LAN directory (A4): `GET /directory.json` announces this world as a
world-directory entry (invite requirement stated, code never included)
and `POST /directory/join` checks an invite code and returns the viewer
grid destination. The `explorer/` CLI consumes both.

## Verify

```sh
bash world-host/verify.sh
```

Compiles world-format + world-host with kotlinc (zero dependencies) and
runs the harness: boots the host on fixed port 18805 (HTTP + UDP) serving
a rich synthetic world (exported to `.oar` and re-imported first), then
speaks viewer-style login/caps/asset/event-queue/UDP circuit checks.

## Honest limits (A3 v1)

- Interest list is the whole region — no culling (which also makes the
  blueprint's bogus-first-AgentUpdate trap impossible). Large scenes will
  stream everything to everyone.
- No economy (balance honestly 0), no inventory contents, no LSL scripting,
  no rigid-body prim collision, and no cross-region teleports; multi-avatar
  kinematic movement (walk/run/fly/turn with terrain clamping), sitting,
  in-region teleports, terse avatar sync, and logout/timeout `KillObject`
  cleanup are handled by the 20 Hz simulation loop.
- Prim shape parameters beyond profile/path curve are not in `.lpworld`
  v1, so defaults are sent; TextureEntry/ExtraParams/ParticleSystem blobs
  are preserved verbatim. Terrain detail textures are not served yet.
- Varregions are cropped to 256×256 m for LayerData.
- Event-queue first-poll parcel event is global, not per-client.
- Viewer rendering of a hosted world is **not yet proven** — the harness
  proves wire shapes against decoders mirroring the viewer's; a real
  viewer connection (and the embedded "Open world file…" hookup) is the
  next step.
- The `.oar` in tests is synthetic (built in-test): no real
  OpenSim-exported archive was available on the build VM. That A2
  remainder stays open in docs/MVP-PLAN.md.

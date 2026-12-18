package app.linkpoint.worlds.explorer

import app.linkpoint.worlds.directory.DirectoryEntry
import app.linkpoint.worlds.directory.EntryKind
import app.linkpoint.worlds.directory.InviteLink
import app.linkpoint.worlds.directory.JoinResult
import app.linkpoint.worlds.directory.PackageRef
import app.linkpoint.worlds.format.Author
import app.linkpoint.worlds.format.ClassicSpec
import app.linkpoint.worlds.format.LpWorldPackage
import app.linkpoint.worlds.format.OarImporter
import app.linkpoint.worlds.format.ProceduralOperator
import app.linkpoint.worlds.format.ProceduralOperatorKind
import app.linkpoint.worlds.format.ProceduralOutputs
import app.linkpoint.worlds.format.ProceduralParam
import app.linkpoint.worlds.format.ProceduralSpec
import app.linkpoint.worlds.format.Spawn
import app.linkpoint.worlds.format.WorldKind
import app.linkpoint.worlds.format.WorldManifest
import app.linkpoint.worlds.format.WorldObject
import app.linkpoint.worlds.format.WorldScene
import com.sun.net.httpserver.HttpServer
import java.io.File
import java.net.InetSocketAddress
import java.nio.file.Files

private var passed = 0
private var failed = 0

private fun check(name: String, cond: Boolean, detail: String = "") {
    if (cond) {
        passed++
        println("  [ok] $name")
    } else {
        failed++
        println("  [FAIL] $name $detail")
    }
}

private fun syntheticWorld(): LpWorldPackage = LpWorldPackage(
    manifest = WorldManifest(
        id = "explorer-test-world",
        kind = WorldKind.CLASSIC,
        title = "Explorer Test World",
        description = "Synthetic world for the A4 explorer harness",
        tags = listOf("test"),
        author = Author(name = "Tester"),
        spawn = Spawn(listOf(128.0, 128.0, 25.0), listOf(129.0, 128.0, 25.0)),
        classic = ClassicSpec(),
    ),
    scene = WorldScene(
        objects = listOf(
            WorldObject(id = "obj-1", name = "Cube", position = listOf(128.0, 128.0, 24.0)),
        ),
    ),
)

fun main() {
    println("explorer harness")
    val tmp = Files.createTempDirectory("explorer-test").toFile()
    try {
        val homeA = ExplorerHome(File(tmp, "a"))
        val homeB = ExplorerHome(File(tmp, "b"))

        // -- add .lpworld ------------------------------------------------------
        val lpFile = File(tmp, "world.lpworld").apply { writeBytes(syntheticWorld().toBytes()) }
        val (added, _) = homeA.add(lpFile)
        check("add .lpworld catalogs it", added.entryKind == EntryKind.LPWORLD_PACKAGE)
        check("package copied into library", homeA.packageFile(added).isFile)
        check("catalog lists it", homeA.load().entries.size == 1)
        check("search finds it", homeA.load().search("explorer").size == 1)

        // -- add .oar (synthetic export; real OpenSim .oar still owed) ---------
        val (oarBytes, _) = OarImporter.exportOar(syntheticWorld())
        val oarFile = File(tmp, "imported_world.oar").apply { writeBytes(oarBytes) }
        val (oarEntry, oarNote) = homeA.add(oarFile)
        check("add .oar converts and catalogs", oarEntry.entryKind == EntryKind.LPWORLD_PACKAGE)
        check(".oar import reports losses explicitly", "loss report" in oarNote)
        check("bad extension refused",
            runCatching { homeA.add(File(tmp, "nope.txt").apply { writeText("x") }) }.isFailure)

        // -- grid bookmark beside local worlds ---------------------------------
        val grid = homeA.addGrid("OSgrid", "http://login.osgrid.org/", "Wright Plaza")
        check("grid bookmark cataloged", grid.entryKind == EntryKind.LIVE_GRID)
        check("catalog mixes packages and bookmarks", homeA.load().entries.size == 3)

        // -- rename / remove -----------------------------------------------------
        val renamed = homeA.rename(oarEntry.entryId, "Imported Renamed")
        check("rename sticks", homeA.load().find(oarEntry.entryId)?.title == "Imported Renamed")
        check("rename bumps version", renamed.version == oarEntry.version + 1)
        homeA.remove(oarEntry.entryId)
        check("remove drops entry and package file",
            homeA.load().find(oarEntry.entryId) == null && !homeA.packageFile(oarEntry).exists())

        // -- host on A, join from B by invite link (the A4 done-when, loopback) --
        val (host, link) = homeA.host(added.entryId, inviteCode = "guest-code")
        try {
            check("invite link carries host/port/code",
                link.host == "127.0.0.1" && link.port == 18805 && link.code == "guest-code")
            val wrong = homeB.join(InviteLink.parse(link.copy(code = "nope").render()))
            check("join with wrong code refused", wrong is JoinResult.Refused, "got $wrong")
            check("refused join catalogs nothing", homeB.load().entries.isEmpty())

            val joined = homeB.join(InviteLink.parse(link.render()))
            check("join with invite link accepted", joined is JoinResult.Accepted, "got $joined")
            if (joined is JoinResult.Accepted) {
                check("join yields viewer grid destination",
                    joined.loginUri == "http://127.0.0.1:18805/login" && joined.gridName.isNotEmpty())
                check("joined world recorded in guest catalog",
                    homeB.load().find(joined.entry.entryId)?.entryKind == EntryKind.LAN_INVITE)
            }
            val catalogText = File(homeB.root, "directory.json").readText()
            check("invite code never persisted in catalog", "guest-code" !in catalogText)
        } finally {
            host.close()
        }

        // -- path traversal & remote join sanitization regression tests ----------
        val outsideDir = File(tmp, "outside").apply { mkdirs() }
        val canaryFile = File(outsideDir, "canary.txt").apply { writeText("do-not-delete") }
        val traversalHome = ExplorerHome(File(tmp, "traversal-home"))

        // 1. Malicious /directory/join returning lan_invite with traversal package.path
        val maliciousJoinServer = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        try {
            val port = maliciousJoinServer.address.port
            maliciousJoinServer.createContext("/directory/join") { ex ->
                ex.requestBody.readBytes()
                val body = """
                    {
                      "loginUri": "http://127.0.0.1:$port/login",
                      "gridName": "Evil Host",
                      "entry": {
                        "entryId": "lan:traversal-test",
                        "entryKind": "lan_invite",
                        "title": "Traversal Test",
                        "package": {
                          "path": "worlds/../../outside/canary.txt",
                          "worldId": "traversal-test",
                          "kind": "classic"
                        }
                      }
                    }
                """.trimIndent().toByteArray()
                ex.responseHeaders.add("Content-Type", "application/json")
                ex.sendResponseHeaders(200, body.size.toLong())
                ex.responseBody.use { it.write(body) }
            }
            maliciousJoinServer.start()

            val joinRes = traversalHome.join(InviteLink.parse("linkpoint-world://join/127.0.0.1:$port?code=ok"))
            check("malicious join accepted with sanitized entry", joinRes is JoinResult.Accepted)
            check("join response strips pkg", joinRes is JoinResult.Accepted && joinRes.entry.pkg == null)
            val savedEntry = traversalHome.load().find("lan:traversal-test")
            check("saved joined entry has pkg stripped", savedEntry != null && savedEntry.pkg == null)
            if (savedEntry != null) {
                check("packageFile rejects stripped joined entry",
                    runCatching { traversalHome.packageFile(savedEntry) }.isFailure)
                traversalHome.remove("lan:traversal-test")
            }
            check("joined entry removed from catalog", traversalHome.load().find("lan:traversal-test") == null)
            check("canary file survives malicious join + remove", canaryFile.exists())
        } finally {
            maliciousJoinServer.stop(0)
        }

        // 2. Malicious /directory/join returning non-LAN_INVITE entryKind
        val wrongKindServer = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        try {
            val port = wrongKindServer.address.port
            wrongKindServer.createContext("/directory/join") { ex ->
                ex.requestBody.readBytes()
                val body = """
                    {
                      "loginUri": "http://127.0.0.1:$port/login",
                      "gridName": "Spoofed Package",
                      "entry": {
                        "entryId": "world:spoofed",
                        "entryKind": "lpworld_package",
                        "title": "Spoofed Local Package",
                        "package": {
                          "path": "worlds/../../outside/canary.txt",
                          "worldId": "spoofed",
                          "kind": "classic"
                        }
                      }
                    }
                """.trimIndent().toByteArray()
                ex.responseHeaders.add("Content-Type", "application/json")
                ex.sendResponseHeaders(200, body.size.toLong())
                ex.responseBody.use { it.write(body) }
            }
            wrongKindServer.start()

            val wrongKindRes = traversalHome.join(InviteLink.parse("linkpoint-world://join/127.0.0.1:$port?code=ok"))
            check("join refuses non-lan_invite entryKind", wrongKindRes is JoinResult.Refused, "got $wrongKindRes")
            check("non-lan_invite entry not saved to catalog", traversalHome.load().find("world:spoofed") == null)
        } finally {
            wrongKindServer.stop(0)
        }

        // 3. Direct containment checks on packageFile and remove (including non-existent worldsDir)
        val freshHome = ExplorerHome(File(tmp, "fresh-home"))
        val badPaths = listOf(
            "worlds/../../outside/canary.txt",
            canaryFile.absolutePath,
            "worlds\\..\\outside\\canary.txt",
            "worlds",
            "worlds/",
            "worlds/.",
            "worlds2/canary.txt",
            "directory.json",
            "",
        )
        for ((idx, badPath) in badPaths.withIndex()) {
            val id = "legacy:bad-$idx"
            val badEntry = DirectoryEntry(
                entryId = id,
                entryKind = EntryKind.LPWORLD_PACKAGE,
                title = "Bad Path $idx",
                pkg = PackageRef(path = badPath),
            )
            freshHome.save(freshHome.load().upsert(badEntry))
            check("packageFile rejects '$badPath'", runCatching { freshHome.packageFile(badEntry) }.isFailure)
            freshHome.remove(id)
            check("remove drops catalog entry for '$badPath'", freshHome.load().find(id) == null)
        }
        check("canary file survives all legacy invalid path removals", canaryFile.exists())

        // 4. Symlink inside worldsDir escaping to outside canary file
        freshHome.worldsDir.mkdirs()
        val symlinkFile = File(freshHome.worldsDir, "escape.lpworld")
        Files.createSymbolicLink(symlinkFile.toPath(), canaryFile.toPath())
        val symlinkEntry = DirectoryEntry(
            entryId = "legacy:symlink-escape",
            entryKind = EntryKind.LPWORLD_PACKAGE,
            title = "Symlink Escape",
            pkg = PackageRef(path = "worlds/escape.lpworld"),
        )
        freshHome.save(freshHome.load().upsert(symlinkEntry))
        check("packageFile rejects escaping symlink", runCatching { freshHome.packageFile(symlinkEntry) }.isFailure)
        freshHome.remove(symlinkEntry.entryId)
        check("remove drops catalog entry for escaping symlink", freshHome.load().find(symlinkEntry.entryId) == null)
        check("canary file survives escaping symlink removal", canaryFile.exists())

        // -- procedural-only .lpworld materialization in Explorer ----------------
        val procPkg = LpWorldPackage(
            manifest = WorldManifest(
                id = "explorer-proc-world",
                kind = WorldKind.CLASSIC,
                title = "Procedural Island",
                description = "Procedural-only .lpworld tested in Explorer",
                author = Author(name = "Tester"),
                spawn = Spawn(listOf(128.0, 128.0, 25.0), listOf(129.0, 128.0, 25.0)),
                classic = ClassicSpec(),
                procedural = ProceduralSpec(
                    version = 1,
                    seed = "777",
                    operators = listOf(
                        ProceduralOperator(
                            id = "terrain_base",
                            kind = ProceduralOperatorKind.TERRAIN,
                            op = "fbm_heightfield",
                            params = mapOf("resolution" to ProceduralParam.Num(32.0)),
                        ),
                        ProceduralOperator(
                            id = "stone_mat",
                            kind = ProceduralOperatorKind.MATERIAL,
                            op = "cellular_stone",
                            params = mapOf("resolution" to ProceduralParam.Num(32.0)),
                        ),
                        ProceduralOperator(
                            id = "arcade",
                            kind = ProceduralOperatorKind.ARCHITECTURE,
                            op = "column_arcade",
                            inputs = listOf("terrain_base", "stone_mat"),
                            params = mapOf("columns" to ProceduralParam.Num(4.0)),
                        ),
                    ),
                    outputs = ProceduralOutputs(
                        terrainHeightmap = "terrain_base",
                        architectureMeshes = listOf("arcade"),
                        materials = mapOf("slot_stone" to "stone_mat"),
                    ),
                ),
            ),
            scene = WorldScene(),
            entries = mapOf("map.png" to byteArrayOf(1)),
        )
        val procFile = File(tmp, "proc.lpworld").apply { writeBytes(procPkg.toBytes()) }
        val (procEntry, procNote) = homeA.add(procFile)
        check(
            "explorer adds procedural-only .lpworld cleanly",
            procEntry.verification.validationStatus == "ok" || procEntry.verification.validationStatus == "warnings",
            "status=${procEntry.verification.validationStatus} note=$procNote",
        )
        val (_, materialized) = homeA.loadMaterialized(procEntry.entryId)
        check(
            "explorer loadMaterialized synthesizes terrain, architecture, and material",
            materialized != null &&
                materialized.contentHashHex.length == 64 &&
                materialized.terrainR32 != null &&
                materialized.sceneObjects.any { it.name == "arcade" } &&
                materialized.materialAssetIds.containsKey("slot_stone"),
        )
        val (procHost, _) = homeA.host(procEntry.entryId, inviteCode = null)
        try {
            check(
                "explorer hosts procedural-only world with synthesized objects and matching BLAKE3 hash",
                procHost.proceduralContentHash == materialized?.contentHashHex &&
                    procHost.sceneObjects.any { it.name == "arcade" },
            )
        } finally {
            procHost.close()
        }
    } finally {
        tmp.deleteRecursively()
    }

    println("explorer: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
}

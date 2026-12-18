package app.linkpoint.worlds.explorer

import app.linkpoint.worlds.directory.DirectoryEntry
import app.linkpoint.worlds.directory.EntryKind
import app.linkpoint.worlds.directory.InviteLink
import app.linkpoint.worlds.directory.JoinResult
import app.linkpoint.worlds.directory.PackageRef
import app.linkpoint.worlds.format.Author
import app.linkpoint.worlds.format.ClassicSpec
import app.linkpoint.worlds.format.LpWorldPackage
import app.linkpoint.worlds.format.ManifoldShape
import app.linkpoint.worlds.format.ManifoldSpec
import app.linkpoint.worlds.format.MaturityRating
import app.linkpoint.worlds.format.OarImporter
import app.linkpoint.worlds.format.PlatformTierBadge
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
        val (added, lpNote) = homeA.add(lpFile)
        check("add .lpworld catalogs it", added.entryKind == EntryKind.LPWORLD_PACKAGE)
        check("add .lpworld prints user-facing readiness and budget",
            "Platform readiness:" in lpNote && PlatformTierBadge.FLIP_PHONE_READY.label in lpNote,
            "note=$lpNote")
        check("add .lpworld populates tierBadge and validationSummary",
            added.platformSupport.tierBadge == PlatformTierBadge.FLIP_PHONE_READY &&
                added.verification.validationSummary?.ok == true)
        check("package copied into library", homeA.packageFile(added).isFile)
        check("catalog lists it", homeA.load().entries.size == 1)
        check("search finds it", homeA.load().search("explorer").size == 1)
        check("world with real warnings saves validationStatus=warnings",
            added.verification.validationStatus == "warnings",
            "got ${added.verification.validationStatus}")

        // -- validationStatus for clean ("ok") and invalid ("errors") worlds ---
        val statusHome = ExplorerHome(File(tmp, "status-home"))
        val cleanWorld = LpWorldPackage(
            manifest = WorldManifest(
                id = "clean-explorer-world",
                kind = WorldKind.CLASSIC,
                title = "Clean Explorer World",
                description = "Clean world with license, maturity, and map tile",
                license = "CC-BY-4.0",
                maturity = MaturityRating.G,
                author = Author(name = "Tester"),
                spawn = Spawn(listOf(128.0, 128.0, 25.0), listOf(129.0, 128.0, 25.0)),
                classic = ClassicSpec(),
            ),
            scene = WorldScene(
                objects = listOf(
                    WorldObject(id = "obj-1", name = "Cube", position = listOf(128.0, 128.0, 24.0)),
                ),
            ),
            entries = mapOf("map.png" to byteArrayOf(1)),
        )
        val cleanFile = File(tmp, "clean.lpworld").apply { writeBytes(cleanWorld.toBytes()) }
        val (cleanEntry, cleanNote) = statusHome.add(cleanFile)
        check("clean .lpworld saves validationStatus=ok",
            cleanEntry.verification.validationStatus == "ok" &&
                statusHome.load().find(cleanEntry.entryId)?.verification?.validationStatus == "ok",
            "got ${cleanEntry.verification.validationStatus}, note=$cleanNote")

        val brokenWorld = cleanWorld.let {
            LpWorldPackage(
                manifest = it.manifest.copy(id = "broken-explorer-world", title = ""),
                scene = it.scene,
                entries = it.entries,
            )
        }
        val brokenFile = File(tmp, "broken.lpworld").apply { writeBytes(brokenWorld.toBytes()) }
        val (brokenEntry, _) = statusHome.add(brokenFile, allowErrors = true)
        check("invalid .lpworld saves validationStatus=errors",
            brokenEntry.verification.validationStatus == "errors" &&
                statusHome.load().find(brokenEntry.entryId)?.verification?.validationStatus == "errors",
            "got ${brokenEntry.verification.validationStatus}")

        // -- add .oar (synthetic export; real OpenSim .oar still owed) ---------
        val (oarBytes, _) = OarImporter.exportOar(syntheticWorld())
        val oarFile = File(tmp, "imported_world.oar").apply { writeBytes(oarBytes) }
        val (oarEntry, oarNote) = homeA.add(oarFile)
        check("add .oar converts and catalogs", oarEntry.entryKind == EntryKind.LPWORLD_PACKAGE)
        check(
            ".oar import uses user-facing loss and validation output",
            ("Import/export notes" in oarNote || "carried over cleanly" in oarNote) &&
                "Platform readiness:" in oarNote &&
                "loss report" !in oarNote,
            "note=$oarNote",
        )
        check("bad extension refused",
            runCatching { homeA.add(File(tmp, "nope.txt").apply { writeText("x") }) }.isFailure)

        // -- invalid package import guard and --allow-errors -------------------
        val invalidPkg = LpWorldPackage(
            manifest = WorldManifest(
                id = "broken-world",
                kind = WorldKind.CLASSIC,
                title = "",
                spawn = Spawn(listOf(999.0, 999.0, 25.0), listOf(129.0, 128.0, 25.0)),
                classic = ClassicSpec(),
            ),
        )
        val invalidFile = File(tmp, "broken.lpworld").apply { writeBytes(invalidPkg.toBytes()) }
        val rejected = runCatching { homeA.add(invalidFile) }
        check("invalid package refused by default", rejected.isFailure)
        val rejectedMsg = rejected.exceptionOrNull()?.message.orEmpty()
        check(
            "rejected import shows plain-language errors and next steps",
            "Next step:" in rejectedMsg && "--allow-errors" in rejectedMsg,
            "msg=$rejectedMsg",
        )
        check("rejected package not saved to catalog", homeA.load().find("world:broken-world") == null)
        check("rejected package file not written to worlds/", !File(homeA.worldsDir, "broken-world.lpworld").exists())

        val (forcedEntry, forcedNote) = homeA.add(invalidFile, allowErrors = true)
        check("invalid package saved when allowErrors=true", homeA.load().find("world:broken-world") != null)
        check(
            "allowErrors entry flagged with NEEDS_FIXES and error summary",
            forcedEntry.platformSupport.tierBadge == PlatformTierBadge.NEEDS_FIXES &&
                forcedEntry.verification.validationSummary?.ok == false &&
                forcedEntry.verification.hasErrors,
        )
        check(
            "allowErrors prints warning banner and user-facing report",
            "WARNING:" in forcedNote && "Platform readiness: Needs fixes" in forcedNote,
            "note=$forcedNote",
        )
        val hostBroken = runCatching { homeA.host(forcedEntry.entryId, inviteCode = "code") }
        check(
            "host refuses package saved with validation errors",
            hostBroken.isFailure && "validation errors" in hostBroken.exceptionOrNull()?.message.orEmpty(),
            "err=${hostBroken.exceptionOrNull()?.message}",
        )
        homeA.remove(forcedEntry.entryId)

        // -- jargon-free usage, manifold host error, and catalog formatting ----
        val usageText = usage()
        check("usage omits internal A4 CLI seed jargon", "A4 CLI seed" !in usageText)
        check("usage documents --allow-errors", "--allow-errors" in usageText)

        val manifoldPkg = LpWorldPackage(
            manifest = WorldManifest(
                id = "manifold-test",
                kind = WorldKind.MANIFOLD,
                title = "Tiny Manifold",
                spawn = Spawn(listOf(0.0, 0.0, 65.0), listOf(1.0, 0.0, 65.0)),
                manifold = ManifoldSpec(shape = ManifoldShape.SPHERE, seed = "42", radius = 64.0),
            ),
        )
        val manifoldFile = File(tmp, "manifold.lpworld").apply { writeBytes(manifoldPkg.toBytes()) }
        val (manifoldEntry, _) = homeA.add(manifoldFile)
        val hostManifold = runCatching { homeA.host(manifoldEntry.entryId, inviteCode = null) }
        val manifoldErr = hostManifold.exceptionOrNull()?.message.orEmpty()
        check(
            "host refuses manifold world without internal jargon",
            hostManifold.isFailure &&
                "Manifold host" in manifoldErr &&
                "Track B" !in manifoldErr &&
                "worlds-core" !in manifoldErr &&
                "world-host" !in manifoldErr,
            "err=$manifoldErr",
        )
        homeA.remove(manifoldEntry.entryId)

        val formattedAdded = formatCatalogEntry(added)
        check(
            "catalog formatting uses plain-language labels instead of raw wire strings",
            "[Local World]" in formattedAdded &&
                "lpworld_package" !in formattedAdded &&
                "validation:" !in formattedAdded &&
                PlatformTierBadge.FLIP_PHONE_READY.label in formattedAdded &&
                added.verification.summaryHeadline() in formattedAdded,
            "formatted=$formattedAdded",
        )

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
    } finally {
        tmp.deleteRecursively()
    }

    println("explorer: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
}

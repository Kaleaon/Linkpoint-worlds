package app.linkpoint.worlds.explorer

import app.linkpoint.worlds.directory.DirectoryEntry
import app.linkpoint.worlds.directory.EntryKind
import app.linkpoint.worlds.directory.InviteLink
import app.linkpoint.worlds.directory.JoinResult
import app.linkpoint.worlds.directory.PackageRef
import app.linkpoint.worlds.format.Author
import app.linkpoint.worlds.format.ClassicSpec
import app.linkpoint.worlds.format.Ed25519ReportSigner
import app.linkpoint.worlds.format.Json
import app.linkpoint.worlds.format.LpWorldPackage
import app.linkpoint.worlds.format.MaturityPreferences
import app.linkpoint.worlds.format.MaturityRating
import app.linkpoint.worlds.format.OarImporter
import app.linkpoint.worlds.format.ReportCategory
import app.linkpoint.worlds.format.ReportTargetType
import app.linkpoint.worlds.format.SignedAbuseReport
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

        // -- maturity filtering, pre-join disclosure, and abuse reporting --------
        val filterHome = ExplorerHome(File(tmp, "filter-home"))
        val gEntry = DirectoryEntry(
            entryId = "world:park-g",
            entryKind = EntryKind.LPWORLD_PACKAGE,
            title = "General Park",
            owner = "Alice",
            license = "CC-BY-4.0",
            maturity = MaturityRating.G,
        )
        val mEntry = DirectoryEntry(
            entryId = "world:arena-m",
            entryKind = EntryKind.LPWORLD_PACKAGE,
            title = "Moderate Arena",
            owner = "Bob",
            license = "MIT",
            maturity = MaturityRating.M,
            contentWarnings = listOf("fantasy-violence"),
        )
        val aEntry = DirectoryEntry(
            entryId = "world:club-a",
            entryKind = EntryKind.LPWORLD_PACKAGE,
            title = "Adult Club",
            owner = "Carol",
            maturity = MaturityRating.A,
            contentWarnings = listOf("adult-themes"),
        )
        val unratedEntry = DirectoryEntry(
            entryId = "world:mystery-u",
            entryKind = EntryKind.LPWORLD_PACKAGE,
            title = "Unrated Mystery",
        )
        val allEntries = listOf(gEntry, mEntry, aEntry, unratedEntry)

        val defaultFiltered = filterHome.filterEntries(allEntries, MaturityPreferences())
        check(
            "default MaturityPreferences keeps only G and hides M, A, and unrated",
            defaultFiltered.map { it.entryId } == listOf("world:park-g"),
            "got ${defaultFiltered.map { it.entryId }}",
        )
        val mAndUnrated = filterHome.filterEntries(
            allEntries,
            MaturityPreferences(maxMaturity = MaturityRating.M, allowUnrated = true),
        )
        check(
            "M + allowUnrated keeps G, M, and unrated while hiding A",
            mAndUnrated.map { it.entryId } == listOf("world:park-g", "world:arena-m", "world:mystery-u"),
            "got ${mAndUnrated.map { it.entryId }}",
        )

        val preJoinSummary = filterHome.formatSummary(mEntry)
        check(
            "pre-join summary prints maturity, author, license, and contentWarnings",
            "M (Moderate)" in preJoinSummary &&
                "Bob" in preJoinSummary &&
                "MIT" in preJoinSummary &&
                "fantasy-violence" in preJoinSummary,
            preJoinSummary,
        )

        // Plaintext HTTP abuse report to non-loopback host must be rejected.
        val plaintextRejected = runCatching {
            filterHome.submitAbuseReport(
                endpointUrl = "http://directory.example.com/v1/reports",
                targetType = ReportTargetType.WORLD,
                targetId = "world:club-a",
                category = ReportCategory.MISRATED_CONTENT,
                notes = "Misrated",
            )
        }.isFailure
        check("explorer rejects non-loopback plaintext HTTP abuse report", plaintextRejected)

        // Loopback abuse report submission signs and verifies Ed25519 signature.
        var receivedReport: SignedAbuseReport? = null
        val reportServer = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        try {
            val reportPort = reportServer.address.port
            reportServer.createContext("/v1/reports") { ex ->
                val raw = ex.requestBody.readBytes().decodeToString()
                receivedReport = SignedAbuseReport.fromJson(Json.parse(raw))
                val ok = """{"status":"accepted"}""".toByteArray()
                ex.responseHeaders.add("Content-Type", "application/json")
                ex.sendResponseHeaders(202, ok.size.toLong())
                ex.responseBody.use { it.write(ok) }
            }
            reportServer.start()
            val (submitted, status) = filterHome.submitAbuseReport(
                endpointUrl = "http://127.0.0.1:$reportPort/v1/reports",
                targetType = ReportTargetType.WORLD,
                targetId = "world:club-a",
                category = ReportCategory.MISRATED_CONTENT,
                notes = "Missing adult tag",
                timestampMs = 1_734_123_456_789L,
            )
            check("explorer abuse report delivered with HTTP 202", status == 202)
            check("received abuse report matches and verifies Ed25519 signature",
                receivedReport == submitted && Ed25519ReportSigner.verify(receivedReport!!))
        } finally {
            reportServer.stop(0)
        }
    } finally {
        tmp.deleteRecursively()
    }

    println("explorer: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
}

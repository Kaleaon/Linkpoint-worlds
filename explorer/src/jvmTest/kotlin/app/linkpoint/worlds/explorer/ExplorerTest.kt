package app.linkpoint.worlds.explorer

import app.linkpoint.worlds.directory.DirectoryClient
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
import app.linkpoint.worlds.format.ManifoldShape
import app.linkpoint.worlds.format.ManifoldSpec
import app.linkpoint.worlds.format.MaturityPreferences
import app.linkpoint.worlds.format.MaturityRating
import app.linkpoint.worlds.format.OarImporter
import app.linkpoint.worlds.format.PlatformTierBadge
import app.linkpoint.worlds.format.ProceduralOperator
import app.linkpoint.worlds.format.ProceduralOperatorKind
import app.linkpoint.worlds.format.ProceduralOutputs
import app.linkpoint.worlds.format.ProceduralParam
import app.linkpoint.worlds.format.ProceduralSpec
import app.linkpoint.worlds.format.ReportCategory
import app.linkpoint.worlds.format.ReportTargetType
import app.linkpoint.worlds.format.SignedAbuseReport
import app.linkpoint.worlds.format.Spawn
import app.linkpoint.worlds.format.TextureHeaderReader
import app.linkpoint.worlds.format.WorldKind
import app.linkpoint.worlds.format.WorldManifest
import app.linkpoint.worlds.format.WorldObject
import app.linkpoint.worlds.format.WorldScene
import app.linkpoint.worlds.format.WorldSeeds
import com.sun.net.httpserver.HttpServer
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.PrintStream
import java.net.InetSocketAddress
import java.nio.file.Files

private var passed = 0
private var failed = 0

private fun check(
    name: String,
    cond: Boolean,
    detail: String = "",
) {
    if (cond) {
        passed++
        println("  [ok] $name")
    } else {
        failed++
        println("  [FAIL] $name $detail")
    }
}

private fun syntheticWorld(): LpWorldPackage =
    LpWorldPackage(
        manifest =
            WorldManifest(
                id = "explorer-test-world",
                kind = WorldKind.CLASSIC,
                title = "Explorer Test World",
                description = "Synthetic world for the A4 explorer harness",
                tags = listOf("test"),
                author = Author(name = "Tester"),
                spawn = Spawn(listOf(128.0, 128.0, 25.0), listOf(129.0, 128.0, 25.0)),
                classic = ClassicSpec(),
            ),
        scene =
            WorldScene(
                objects =
                    listOf(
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
        check(
            "add .lpworld prints user-facing readiness and budget",
            "Platform readiness:" in lpNote && PlatformTierBadge.FLIP_PHONE_READY.label in lpNote,
            "note=$lpNote",
        )
        check(
            "add .lpworld populates tierBadge and validationSummary",
            added.platformSupport.tierBadge == PlatformTierBadge.FLIP_PHONE_READY &&
                added.verification.validationSummary?.ok == true,
        )
        check("package copied into library", homeA.packageFile(added).isFile)
        check("catalog lists it", homeA.load().entries.size == 1)
        check("search finds it", homeA.load().search("explorer").size == 1)
        check(
            "world with real warnings saves validationStatus=warnings",
            added.verification.validationStatus == "warnings",
            "got ${added.verification.validationStatus}",
        )

        // -- validationStatus for clean ("ok") and invalid ("errors") worlds ---
        val statusHome = ExplorerHome(File(tmp, "status-home"))
        val cleanWorld =
            LpWorldPackage(
                manifest =
                    WorldManifest(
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
                scene =
                    WorldScene(
                        objects =
                            listOf(
                                WorldObject(id = "obj-1", name = "Cube", position = listOf(128.0, 128.0, 24.0)),
                            ),
                    ),
                entries = mapOf("map.png" to byteArrayOf(1)),
            )
        val cleanFile = File(tmp, "clean.lpworld").apply { writeBytes(cleanWorld.toBytes()) }
        val (cleanEntry, cleanNote) = statusHome.add(cleanFile)
        check(
            "clean .lpworld saves validationStatus=ok",
            cleanEntry.verification.validationStatus == "ok" &&
                statusHome
                    .load()
                    .find(cleanEntry.entryId)
                    ?.verification
                    ?.validationStatus == "ok",
            "got ${cleanEntry.verification.validationStatus}, note=$cleanNote",
        )

        val brokenWorld =
            cleanWorld.let {
                LpWorldPackage(
                    manifest = it.manifest.copy(id = "broken-explorer-world", title = ""),
                    scene = it.scene,
                    entries = it.entries,
                )
            }
        val brokenFile = File(tmp, "broken.lpworld").apply { writeBytes(brokenWorld.toBytes()) }
        val (brokenEntry, _) = statusHome.add(brokenFile, allowErrors = true)
        check(
            "invalid .lpworld saves validationStatus=errors",
            brokenEntry.verification.validationStatus == "errors" &&
                statusHome
                    .load()
                    .find(brokenEntry.entryId)
                    ?.verification
                    ?.validationStatus == "errors",
            "got ${brokenEntry.verification.validationStatus}",
        )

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
        check(
            "bad extension refused",
            runCatching { homeA.add(File(tmp, "nope.txt").apply { writeText("x") }) }.isFailure,
        )

        // -- invalid package import guard and --allow-errors -------------------
        val invalidPkg =
            LpWorldPackage(
                manifest =
                    WorldManifest(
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
        check("usage documents --replace", "--replace" in usageText)
        check("usage documents --port", "--port" in usageText)

        val manifoldPkg =
            LpWorldPackage(
                manifest =
                    WorldManifest(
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
            "host refuses manifold world without internal jargon and gives next steps",
            hostManifold.isFailure &&
                "Manifold host" in manifoldErr &&
                "explorer create" in manifoldErr &&
                "--kind classic" in manifoldErr &&
                "explorer list" in manifoldErr &&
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
        check(
            "remove drops entry and package file",
            homeA.load().find(oarEntry.entryId) == null && !homeA.packageFile(oarEntry).exists(),
        )

        // -- host on A, join from B by invite link (the A4 done-when, loopback) --
        val (host, link) = homeA.host(added.entryId, inviteCode = "guest-code")
        try {
            check(
                "invite link carries host/port/code",
                link.host == "127.0.0.1" && link.port == 18805 && link.code == "guest-code",
            )
            val wrong = homeB.join(InviteLink.parse(link.copy(code = "nope").render()))
            check("join with wrong code refused", wrong is JoinResult.Refused, "got $wrong")
            check("refused join catalogs nothing", homeB.load().entries.isEmpty())

            val joined = homeB.join(InviteLink.parse(link.render()))
            check("join with invite link accepted", joined is JoinResult.Accepted, "got $joined")
            if (joined is JoinResult.Accepted) {
                check(
                    "join yields viewer grid destination",
                    joined.loginUri == "http://127.0.0.1:18805/login" && joined.gridName.isNotEmpty(),
                )
                check(
                    "joined world recorded in guest catalog",
                    homeB.load().find(joined.entry.entryId)?.entryKind == EntryKind.LAN_INVITE,
                )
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
                val body =
                    """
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
                check(
                    "packageFile rejects stripped joined entry",
                    runCatching { traversalHome.packageFile(savedEntry) }.isFailure,
                )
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
                val body =
                    """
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
        val badPaths =
            listOf(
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
            val badEntry =
                DirectoryEntry(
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
        val symlinkEntry =
            DirectoryEntry(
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

        // -- maturity filtering, pre-join disclosure, and abuse reporting --------
        val filterHome = ExplorerHome(File(tmp, "filter-home"))
        val gEntry =
            DirectoryEntry(
                entryId = "world:park-g",
                entryKind = EntryKind.LPWORLD_PACKAGE,
                title = "General Park",
                owner = "Alice",
                license = "CC-BY-4.0",
                maturity = MaturityRating.G,
            )
        val mEntry =
            DirectoryEntry(
                entryId = "world:arena-m",
                entryKind = EntryKind.LPWORLD_PACKAGE,
                title = "Moderate Arena",
                owner = "Bob",
                license = "MIT",
                maturity = MaturityRating.M,
                contentWarnings = listOf("fantasy-violence"),
            )
        val aEntry =
            DirectoryEntry(
                entryId = "world:club-a",
                entryKind = EntryKind.LPWORLD_PACKAGE,
                title = "Adult Club",
                owner = "Carol",
                maturity = MaturityRating.A,
                contentWarnings = listOf("adult-themes"),
            )
        val unratedEntry =
            DirectoryEntry(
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
        val mAndUnrated =
            filterHome.filterEntries(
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
        val plaintextRejected =
            runCatching {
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
            val (submitted, status) =
                filterHome.submitAbuseReport(
                    endpointUrl = "http://127.0.0.1:$reportPort/v1/reports",
                    targetType = ReportTargetType.WORLD,
                    targetId = "world:club-a",
                    category = ReportCategory.MISRATED_CONTENT,
                    notes = "Missing adult tag",
                    timestampMs = 1_734_123_456_789L,
                )
            check("explorer abuse report delivered with HTTP 202", status == 202)
            check(
                "received abuse report matches and verifies Ed25519 signature",
                receivedReport == submitted && Ed25519ReportSigner.verify(receivedReport!!),
            )
        } finally {
            reportServer.stop(0)
        }

        // -- starter world generator (deterministic Classic + Manifold) --------
        val genA = StarterWorldGenerator.generate(StarterTemplate.CLASSIC_HOME, "Linkpoint Home", "starter-classic-home")
        val genB = StarterWorldGenerator.generate(StarterTemplate.CLASSIC_HOME, "Linkpoint Home", "starter-classic-home")
        check(
            "classic starter generation is deterministic",
            genA.manifest == genB.manifest &&
                genA.scene == genB.scene &&
                genA.entries["map.png"]!!.contentEquals(genB.entries["map.png"]!!),
        )
        check("classic starter validates cleanly", genA.validate().ok)
        check(
            "classic starter has procedural spec",
            genA.manifest.procedural
                ?.outputs
                ?.hasAny() == true,
        )
        check("classic starter has starter scene objects", genA.scene.objects.size >= 3)
        check(
            "classic starter map.png has valid PNG header",
            TextureHeaderReader.readDimensions(genA.entries["map.png"]!!) == (16 to 16),
        )

        val sandboxPkg = StarterWorldGenerator.generate(StarterTemplate.CLASSIC_SANDBOX, "My Deck")
        check("classic-sandbox template validates cleanly", sandboxPkg.validate().ok)

        val starterManifoldPkg = StarterWorldGenerator.generate(StarterTemplate.MY_WORLD, "My World")
        check("manifold starter validates cleanly", starterManifoldPkg.validate().ok)
        check(
            "manifold starter has valid u64 seed",
            starterManifoldPkg.manifest.manifold
                ?.seed
                ?.let(WorldSeeds::isValid) == true,
        )
        check("manifold starter has procedural spec", starterManifoldPkg.manifest.procedural != null)

        // Helper to invoke runCli and capture stdout/stderr
        fun execCli(vararg args: String): Triple<Int, String, String> {
            val outBuf = ByteArrayOutputStream()
            val errBuf = ByteArrayOutputStream()
            val code =
                runCli(
                    args.toList().toTypedArray(),
                    out = PrintStream(outBuf, true, Charsets.UTF_8),
                    err = PrintStream(errBuf, true, Charsets.UTF_8),
                )
            return Triple(code, outBuf.toString(Charsets.UTF_8), errBuf.toString(Charsets.UTF_8))
        }

        // -- usage documents create, init, and --no-seed -----------------------
        val (helpCode, helpOut, _) = execCli("--help")
        check("help exits 0", helpCode == 0)
        check(
            "usage documents create, init, and --no-seed",
            "create" in helpOut && "init" in helpOut && "--no-seed" in helpOut,
        )

        // -- auto-seed on fresh home via list ----------------------------------
        val seededDir = File(tmp, "seeded-home")
        val (listCode, listOut, listErr) = execCli("--home", seededDir.absolutePath, "list")
        check("fresh list exits 0", listCode == 0, "err=$listErr")
        check(
            "fresh list creates directory.json and starter .lpworld",
            File(seededDir, "directory.json").isFile &&
                File(seededDir, "worlds/${StarterWorldGenerator.DEFAULT_STARTER_WORLD_ID}.lpworld").isFile,
        )
        val seededDoc = ExplorerHome(seededDir).load()
        check(
            "fresh list seeds starter world with validationStatus ok",
            seededDoc.find(StarterWorldGenerator.DEFAULT_STARTER_ENTRY_ID)?.let {
                it.entryKind == EntryKind.LPWORLD_PACKAGE && it.verification.validationStatus == "ok"
            } == true,
        )
        val seededIds = seededDoc.entries.map { it.entryId }.toSet()
        check(
            "fresh list seeds Agni, Aditi, OSgrid, and Kitely presets",
            setOf("grid:agni", "grid:aditi", "grid:osgrid", "grid:kitely").all { it in seededIds },
        )
        check(
            "fresh list output includes starter and presets",
            "Linkpoint Home" in listOut && "Agni" in listOut && "Aditi" in listOut &&
                "OSgrid" in listOut && "Kitely" in listOut,
        )
        val seededJson = File(seededDir, "directory.json").readText()
        check(
            "seeded presets store no credentials",
            "password" !in seededJson.lowercase() && "token" !in seededJson.lowercase(),
        )

        // -- host seeded starter world cleanly ---------------------------------
        val (hostCliCode, hostCliOut, hostCliErr) =
            execCli(
                "--home",
                seededDir.absolutePath,
                "host",
                "Linkpoint Home",
                "--seconds",
                "0",
            )
        check("hosting seeded starter via CLI exits 0", hostCliCode == 0, "err=$hostCliErr")
        check(
            "hosting seeded starter prints invite link",
            "hosting 'Linkpoint Home'" in hostCliOut && "linkpoint-world://join/127.0.0.1:18805" in hostCliOut,
        )
        check(
            "hosting on default loopback prints local-only warning and LAN example",
            "this machine only" in hostCliOut &&
                "--bind 0.0.0.0 --host <LAN-IP>" in hostCliOut,
            "out=$hostCliOut",
        )

        // -- host --port and loopback detection --------------------------------
        val (customPortCode, customPortOut, customPortErr) =
            execCli(
                "--home",
                seededDir.absolutePath,
                "host",
                "Linkpoint Home",
                "--port",
                "18806",
                "--seconds",
                "0",
            )
        check("host --port 18806 exits 0", customPortCode == 0, "err=$customPortErr")
        check(
            "host --port 18806 prints port 18806 in login URI, invite link, and LAN example",
            "http://127.0.0.1:18806/login" in customPortOut &&
                "linkpoint-world://join/127.0.0.1:18806" in customPortOut &&
                "--bind 0.0.0.0 --host <LAN-IP> --port 18806" in customPortOut,
            "out=$customPortOut",
        )
        for (badPort in listOf("0", "65536", "-1", "abc")) {
            val (badPortCode, _, badPortErr) =
                execCli(
                    "--home",
                    seededDir.absolutePath,
                    "host",
                    "Linkpoint Home",
                    "--port",
                    badPort,
                    "--seconds",
                    "0",
                )
            check(
                "host rejects invalid --port $badPort with exit code 2",
                badPortCode == 2 && "--port" in badPortErr,
                "code=$badPortCode err=$badPortErr",
            )
        }
        check(
            "isLoopbackAddress identifies 127.0.0.1, localhost, ::1, and [::1]",
            isLoopbackAddress("127.0.0.1") &&
                isLoopbackAddress("localhost") &&
                isLoopbackAddress("::1") &&
                isLoopbackAddress("[::1]") &&
                !isLoopbackAddress("0.0.0.0") &&
                !isLoopbackAddress("192.168.1.25"),
        )
        val (lanHostCode, lanHostOut, lanHostErr) =
            execCli(
                "--home",
                seededDir.absolutePath,
                "host",
                "Linkpoint Home",
                "--bind",
                "0.0.0.0",
                "--host",
                "192.0.2.10",
                "--port",
                "18807",
                "--seconds",
                "0",
            )
        check("host with non-loopback --bind and --host exits 0", lanHostCode == 0, "err=$lanHostErr")
        check(
            "host with non-loopback --bind and --host omits loopback warning",
            "http://192.0.2.10:18807/login" in lanHostOut &&
                "linkpoint-world://join/192.0.2.10:18807" in lanHostOut &&
                "this machine only" !in lanHostOut,
            "out=$lanHostOut",
        )

        // -- hosting a renamed world syncs WorldHost and InviteLink ------------
        val renamedHome = ExplorerHome(File(tmp, "renamed-host-home"))
        val (origCreated, _) = renamedHome.create("Original Harbor")
        val origArchiveBefore = LpWorldPackage.fromBytes(renamedHome.packageFile(origCreated).readBytes())
        renamedHome.rename(origCreated.entryId, "Renamed Harbor")
        val origArchiveAfter = LpWorldPackage.fromBytes(renamedHome.packageFile(origCreated).readBytes())
        check(
            "rename preserves .lpworld archive immutability on disk",
            origArchiveBefore.manifest.title == "Original Harbor" &&
                origArchiveAfter.manifest.title == "Original Harbor",
        )
        val (renamedHost, renamedLink) = renamedHome.host(origCreated.entryId, inviteCode = null, port = 18808)
        try {
            check(
                "hosting renamed world updates WorldHost.regionName and InviteLink",
                renamedHost.regionName == "Renamed Harbor" &&
                    renamedLink.worldName == "Renamed Harbor",
                "regionName=${renamedHost.regionName} link=${renamedLink.render()}",
            )
            val renamedGuest = ExplorerHome(File(tmp, "renamed-guest-home"))
            val joinedRenamed = renamedGuest.join(InviteLink.parse(renamedLink.render()))
            check(
                "guest joining renamed world sees updated title in catalog and gridName",
                joinedRenamed is JoinResult.Accepted &&
                    joinedRenamed.entry.title == "Renamed Harbor" &&
                    "Renamed Harbor" in joinedRenamed.gridName,
                "joined=$joinedRenamed",
            )
        } finally {
            renamedHost.close()
        }
        val (renamedCliCode, renamedCliOut, renamedCliErr) =
            execCli(
                "--home",
                renamedHome.root.absolutePath,
                "host",
                origCreated.entryId,
                "--port",
                "18808",
                "--seconds",
                "0",
            )
        check(
            "CLI hosting renamed world prints renamed title and invite link",
            renamedCliCode == 0 &&
                "hosting 'Renamed Harbor'" in renamedCliOut &&
                "name=Renamed%20Harbor" in renamedCliOut,
            "code=$renamedCliCode out=$renamedCliOut err=$renamedCliErr",
        )

        // -- add collision refusal and --replace flag --------------------------
        val collisionDir = File(tmp, "collision-home")
        val firstPkgFile =
            File(tmp, "collide-v1.lpworld").apply {
                writeBytes(
                    syntheticWorld()
                        .let {
                            LpWorldPackage(
                                manifest = it.manifest.copy(id = "collide-world", title = "Collide V1"),
                                scene = it.scene,
                            )
                        }.toBytes(),
                )
            }
        val secondPkgFile =
            File(tmp, "collide-v2.lpworld").apply {
                writeBytes(
                    syntheticWorld()
                        .let {
                            LpWorldPackage(
                                manifest = it.manifest.copy(id = "collide-world", title = "Collide V2"),
                                scene = it.scene,
                            )
                        }.toBytes(),
                )
            }
        val (addFirstCode, _, addFirstErr) =
            execCli(
                "--home",
                collisionDir.absolutePath,
                "--no-seed",
                "add",
                firstPkgFile.absolutePath,
            )
        check("add initial package exits 0", addFirstCode == 0, "err=$addFirstErr")
        val (addCollideCode, _, addCollideErr) =
            execCli(
                "--home",
                collisionDir.absolutePath,
                "--no-seed",
                "add",
                secondPkgFile.absolutePath,
            )
        val collisionHome = ExplorerHome(collisionDir)
        check(
            "add colliding world ID refused by default with --replace hint",
            addCollideCode == 2 &&
                "Collide V1" in addCollideErr &&
                "--replace" in addCollideErr &&
                collisionHome.load().find("world:collide-world")?.title == "Collide V1",
            "code=$addCollideCode err=$addCollideErr",
        )
        val (addReplaceCode, _, addReplaceErr) =
            execCli(
                "--home",
                collisionDir.absolutePath,
                "--no-seed",
                "add",
                "--replace",
                secondPkgFile.absolutePath,
            )
        check(
            "add colliding world ID succeeds with --replace",
            addReplaceCode == 0 &&
                collisionHome.load().find("world:collide-world")?.title == "Collide V2",
            "code=$addReplaceCode err=$addReplaceErr",
        )

        val seededHome = ExplorerHome(seededDir)
        val (starterHost, starterLink) = seededHome.host("Linkpoint Home", inviteCode = null)
        try {
            val discovered = DirectoryClient.fetchDirectory("http://127.0.0.1:18805").entries.single()
            val discoveredText = formatCatalogEntry(discovered)
            check(
                "explorer discover renders real validation headline and readiness badge instead of Unchecked",
                discovered.verification.validationStatus == "ok" &&
                    discovered.platformSupport.tierBadge == PlatformTierBadge.FLIP_PHONE_READY &&
                    "readiness : Flip-phone ready" in discoveredText &&
                    "status    : Valid - Flip-phone ready" in discoveredText &&
                    "Unchecked" !in discoveredText,
                "rendered=$discoveredText",
            )
            val guestHome = ExplorerHome(File(tmp, "starter-guest"))
            val joinStarter = guestHome.join(InviteLink.parse(starterLink.render()))
            check("guest can join hosted seeded starter world", joinStarter is JoinResult.Accepted)
            if (joinStarter is JoinResult.Accepted) {
                val joinedText = formatCatalogEntry(joinStarter.entry)
                check(
                    "explorer join entry renders real validation headline and readiness badge",
                    joinStarter.entry.verification.validationStatus == "ok" &&
                        joinStarter.entry.platformSupport.tierBadge == PlatformTierBadge.FLIP_PHONE_READY &&
                        "readiness : Flip-phone ready" in joinedText &&
                        "status    : Valid - Flip-phone ready" in joinedText,
                    "rendered=$joinedText",
                )
            }
        } finally {
            starterHost.close()
        }

        // -- explorer create (Classic + Manifold + collision + errors) ---------
        val createDir = File(tmp, "create-home")
        val (createCode, createOut, createErr) =
            execCli(
                "--home",
                createDir.absolutePath,
                "create",
                "My Sandbox",
            )
        check("create classic world exits 0", createCode == 0, "err=$createErr")
        val createHome = ExplorerHome(createDir)
        val sandboxEntry = createHome.load().find("My Sandbox")
        check(
            "create writes lpworld_package with validationStatus ok",
            sandboxEntry != null &&
                sandboxEntry.entryKind == EntryKind.LPWORLD_PACKAGE &&
                sandboxEntry.verification.validationStatus == "ok" &&
                createHome.packageFile(sandboxEntry).isFile,
        )
        check(
            "create output uses plain-language label and verification headline without wire tokens",
            "[Local World]" in createOut &&
                "lpworld_package" !in createOut &&
                "validation: ok" !in createOut &&
                sandboxEntry != null &&
                sandboxEntry.verification.summaryHeadline() in createOut,
            "out=$createOut",
        )

        val (dupCode, _, _) = execCli("--home", createDir.absolutePath, "create", "My Sandbox")
        check(
            "create duplicate title succeeds without clobbering",
            dupCode == 0 && createHome.load().entries.count { it.title == "My Sandbox" } == 2,
        )

        val (manifoldCode, manifoldOut, createdManifoldErr) =
            execCli(
                "--home",
                createDir.absolutePath,
                "create",
                "Orbit Outpost",
                "--kind",
                "manifold",
            )
        check("create manifold world exits 0", manifoldCode == 0, "err=$createdManifoldErr")
        val createdManifoldEntry = createHome.load().find("Orbit Outpost")
        check(
            "create manifold world catalogs valid u64 seed and package",
            createdManifoldEntry != null &&
                createdManifoldEntry.entryKind == EntryKind.MANIFOLD_TICKET &&
                createdManifoldEntry.manifold?.seed?.let(WorldSeeds::isValid) == true &&
                createHome.packageFile(createdManifoldEntry).isFile,
        )
        check(
            "create manifold output uses plain-language label, headline, and Classic-only hosting note",
            "[Manifold World]" in manifoldOut &&
                "manifold_ticket" !in manifoldOut &&
                "validation:" !in manifoldOut &&
                "Classic worlds only" in manifoldOut &&
                "Track B" !in manifoldOut &&
                createdManifoldEntry != null &&
                createdManifoldEntry.verification.summaryHeadline() in manifoldOut,
            "out=$manifoldOut",
        )

        val (badTplCode, _, _) =
            execCli(
                "--home",
                createDir.absolutePath,
                "create",
                "Bad",
                "--template",
                "does-not-exist",
            )
        check("create rejects unknown template", badTplCode != 0)

        val (conflictCode, _, _) =
            execCli(
                "--home",
                createDir.absolutePath,
                "create",
                "Mismatch",
                "--template",
                "my-world",
                "--kind",
                "classic",
            )
        check("create rejects conflicting template and kind", conflictCode != 0)

        // -- explorer init idempotency & non-destructive restore ---------------
        val initDir = File(tmp, "init-home")
        val (init1Code, init1Out, _) = execCli("--home", initDir.absolutePath, "init")
        check(
            "init output uses plain-language labels and verification headlines without wire tokens",
            "[Local World]" in init1Out &&
                "[Live Grid]" in init1Out &&
                "lpworld_package" !in init1Out &&
                "live_grid" !in init1Out &&
                "Not applicable" in init1Out,
            "out=$init1Out",
        )
        val initHome = ExplorerHome(initDir)
        val countAfterFirstInit = initHome.load().entries.size
        val (init2Code, init2Out, _) = execCli("--home", initDir.absolutePath, "init")
        check(
            "init twice exits 0 and does not duplicate entries",
            init1Code == 0 && init2Code == 0 &&
                initHome.load().entries.size == countAfterFirstInit &&
                "already initialized" in init2Out,
        )

        initHome.rename(StarterWorldGenerator.DEFAULT_STARTER_ENTRY_ID, "Renamed Starter")
        initHome.create("User Custom World")
        initHome.remove("grid:kitely")
        val (init3Code, _, _) = execCli("--home", initDir.absolutePath, "init")
        val afterRestore = initHome.load()
        check(
            "init preserves renamed starter world",
            init3Code == 0 &&
                afterRestore.find(StarterWorldGenerator.DEFAULT_STARTER_ENTRY_ID)?.title == "Renamed Starter",
        )
        check("init preserves user-created world", afterRestore.find("User Custom World") != null)
        check("init restores removed preset grid", afterRestore.find("grid:kitely") != null)

        // -- --no-seed keeps fresh home empty and prints guidance --------------
        val noSeedDir = File(tmp, "no-seed-home")
        val (noSeedCode, noSeedOut, noSeedErr) = execCli("--home", noSeedDir.absolutePath, "--no-seed", "list")
        check("--no-seed list exits 0", noSeedCode == 0, "err=$noSeedErr")
        check(
            "--no-seed list leaves directory.json absent and catalog empty",
            !File(noSeedDir, "directory.json").exists() && ExplorerHome(noSeedDir).load().entries.isEmpty(),
        )
        check(
            "--no-seed list prints guidance for init, create, add, and add-grid",
            "explorer init" in noSeedOut &&
                "explorer create" in noSeedOut &&
                "explorer add" in noSeedOut &&
                "explorer add-grid" in noSeedOut,
        )
    } finally {
        tmp.deleteRecursively()
    }

    println("explorer: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
}

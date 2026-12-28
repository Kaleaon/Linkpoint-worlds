package app.linkpoint.worlds.directory

import app.linkpoint.worlds.format.Author
import app.linkpoint.worlds.format.ClassicSpec
import app.linkpoint.worlds.format.Destination
import app.linkpoint.worlds.format.LpWorldPackage
import app.linkpoint.worlds.format.ManifoldShape
import app.linkpoint.worlds.format.ManifoldSpec
import app.linkpoint.worlds.format.MaturityRating
import app.linkpoint.worlds.format.PlatformTier
import app.linkpoint.worlds.format.PlatformTierBadge
import app.linkpoint.worlds.format.Spawn
import app.linkpoint.worlds.format.WorldKind
import app.linkpoint.worlds.format.WorldManifest
import app.linkpoint.worlds.format.WorldObject
import app.linkpoint.worlds.format.WorldScene
import app.linkpoint.worlds.host.HostConfig
import app.linkpoint.worlds.host.WorldHost
import java.io.File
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
                id = "a4-test-world",
                kind = WorldKind.CLASSIC,
                title = "Directory Test World",
                description = "Synthetic world for the A4 directory harness",
                tags = listOf("test", "lan"),
                author = Author(name = "Tester"),
                license = "CC-BY-4.0",
                maturity = MaturityRating.M,
                contentWarnings = listOf("flashing-lights", "fantasy-violence"),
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
    println("world-directory harness")

    // -- model round-trip, all four entry kinds ------------------------------
    val classic = DirectoryEntry.forPackage(syntheticWorld().manifest, "worlds/a4.lpworld", false, "ok")
    val manifold =
        DirectoryEntry.forPackage(
            WorldManifest(
                id = "planet-1",
                kind = WorldKind.MANIFOLD,
                title = "Tiny Planet",
                manifold = ManifoldSpec(shape = ManifoldShape.SPHERE, seed = "18446744073709551615"),
            ),
            "worlds/planet.lpworld",
            true,
            "ok",
        )
    val grid =
        DirectoryEntry(
            entryId = "grid:osgrid:wright-plaza",
            entryKind = EntryKind.LIVE_GRID,
            title = "Wright Plaza (OSgrid)",
            tags = listOf("opensim", "hub"),
            grid =
                GridRef(
                    gridKey = "osgrid",
                    gridName = "OSgrid",
                    loginUri = "http://login.osgrid.org/",
                    regionName = "Wright Plaza",
                    spawn = listOf(128.0, 128.0, 25.0),
                    slurl = "hop://login.osgrid.org:80/Wright%20Plaza/128/128/25",
                ),
            verification = Verification(validationStatus = "not_applicable"),
        )
    val lan =
        DirectoryEntry(
            entryId = "lan:a4-test-world",
            entryKind = EntryKind.LAN_INVITE,
            title = "Directory Test World",
            inviteRequired = true,
            grid = GridRef(gridName = "Directory Test World (Linkpoint World)", loginUri = "http://127.0.0.1:18805/login"),
        )
    val doc = DirectoryDocument(entries = listOf(classic, manifold, grid, lan))
    val reparsed = DirectoryDocument.parse(doc.render())
    check("document round-trips all entry kinds", reparsed.entries.size == 4)
    check("classic package entry kind", reparsed.find("world:a4-test-world")?.entryKind == EntryKind.LPWORLD_PACKAGE)
    check(
        "forPackage and JSON preserve maturity, contentWarnings, and license",
        reparsed.find("world:a4-test-world")?.let {
            it.maturity == MaturityRating.M &&
                it.contentWarnings == listOf("flashing-lights", "fantasy-violence") &&
                it.license == "CC-BY-4.0"
        } == true,
    )
    check(
        "legacy JSON without maturity/contentWarnings deserializes as unrated",
        reparsed.find("grid:osgrid:wright-plaza")?.let {
            it.maturity == null && it.rawMaturity == null && it.contentWarnings.isEmpty()
        } == true,
    )
    check(
        "manifold u64 seed survives as string",
        reparsed.find("world:planet-1")?.manifold?.seed == "18446744073709551615",
    )
    check(
        "live grid slurl survives",
        reparsed
            .find("grid:osgrid:wright-plaza")
            ?.grid
            ?.slurl
            ?.startsWith("hop://") == true,
    )
    check(
        "inviteRequired survives, code nowhere in document",
        reparsed.find("lan:a4-test-world")?.inviteRequired == true && "secret-code" !in doc.render(),
    )
    check("search by tag", doc.search("opensim").map { it.entryId } == listOf("grid:osgrid:wright-plaza"))
    check("search by title substring", doc.search("planet").size == 1)
    check("upsert replaces by id", doc.upsert(classic.copy(title = "Renamed")).entries.size == 4)
    check("remove by id", doc.remove("world:planet-1").entries.size == 3)

    // -- ValidationSummary, PlatformTierBadge, platformTiers, and toDestination -
    val pkg = syntheticWorld()
    val report = pkg.validate()
    val richClassic =
        DirectoryEntry.forPackage(
            manifest = pkg.manifest,
            path = "worlds/rich.lpworld",
            hasMapTile = false,
            report = report,
            importLossSummaries = listOf("Parcel music URL was not imported."),
        )
    check("forPackage(report) populates tierBadge", richClassic.platformSupport.tierBadge == PlatformTierBadge.FLIP_PHONE_READY)
    check("forPackage(report) populates platformTiers", richClassic.platformSupport.platformTiers.size == PlatformTier.entries.size)
    check("forPackage(report) populates validationSummary", richClassic.verification.validationSummary?.ok == true)
    check(
        "forPackage(report) preserves importLossSummaries",
        richClassic.pkg?.importLossSummaries == listOf("Parcel music URL was not imported."),
    )
    check(
        "destinationLine surfaces tier badge and validation headline",
        PlatformTierBadge.FLIP_PHONE_READY.label in richClassic.destinationLine() &&
            richClassic.verification.validationSummary!!.headline in richClassic.destinationLine(),
        "line=${richClassic.destinationLine()}",
    )

    val richReparsed = DirectoryDocument.parse(DirectoryDocument(entries = listOf(richClassic)).render()).entries.single()
    check("tierBadge round-trips through JSON", richReparsed.platformSupport.tierBadge == PlatformTierBadge.FLIP_PHONE_READY)
    check(
        "platformTiers round-trip through JSON",
        richReparsed.platformSupport.platformTiers == richClassic.platformSupport.platformTiers,
    )
    check(
        "validationSummary round-trips through JSON",
        richReparsed.verification.validationSummary == richClassic.verification.validationSummary,
    )
    check(
        "importLossSummaries round-trip through JSON",
        richReparsed.pkg?.importLossSummaries == listOf("Parcel music URL was not imported."),
    )

    // Backwards compatibility: legacy directory.json without new fields
    val legacyDoc =
        DirectoryDocument.parse(
            """{"schemaVersion":1,"entries":[
          {"entryId":"world:legacy","entryKind":"lpworld_package","title":"Legacy World",
           "package":{"path":"worlds/legacy.lpworld","worldId":"legacy","kind":"classic"},
           "verification":{"signed":false,"authorKey":"","validationStatus":"errors"},
           "platformSupport":{"classicViewer":true,"manifoldViewer":false,"textClient":true}}]}""",
        )
    val legacyEntry = legacyDoc.entries.single()
    check("legacy entry defaults tierBadge to UNKNOWN", legacyEntry.platformSupport.tierBadge == PlatformTierBadge.UNKNOWN)
    check("legacy entry defaults platformTiers to empty", legacyEntry.platformSupport.platformTiers.isEmpty())
    check("legacy entry defaults validationSummary to null", legacyEntry.verification.validationSummary == null)
    check("legacy entry detects errors status", legacyEntry.verification.hasErrors)
    check(
        "human-readable validationStatus fallbacks",
        Verification(validationStatus = "ok").summaryHeadline() == "Valid" &&
            Verification(validationStatus = "warnings").summaryHeadline() == "Ready with warnings" &&
            Verification(validationStatus = "errors").summaryHeadline() == "Needs fixes (validation errors)" &&
            Verification(validationStatus = "not_applicable").summaryHeadline() == "Not applicable" &&
            Verification(validationStatus = "unchecked").summaryHeadline() == "Unchecked",
    )
    check(
        "EntryKind exposes plain-language labels",
        EntryKind.LIVE_GRID.label == "Live Grid" &&
            EntryKind.LPWORLD_PACKAGE.label == "Local World" &&
            EntryKind.LAN_INVITE.label == "Hosted World (LAN)" &&
            EntryKind.MANIFOLD_TICKET.label == "Manifold World",
    )

    // toDestination() mapping across all entry kinds
    val classicDest = richReparsed.toDestination()
    check(
        "LPWORLD_PACKAGE maps to Destination.ClassicPackage",
        classicDest is Destination.ClassicPackage &&
            classicDest.tierBadge == PlatformTierBadge.FLIP_PHONE_READY &&
            classicDest.validationSummary == richReparsed.verification.validationSummary &&
            classicDest.importLossSummaries == listOf("Parcel music URL was not imported."),
    )
    val gridDest = grid.toDestination()
    check(
        "LIVE_GRID maps to Destination.LindenGrid",
        gridDest is Destination.LindenGrid &&
            gridDest.loginUrl == "http://login.osgrid.org/" &&
            gridDest.regionName == "Wright Plaza",
    )
    val lanDest = lan.toDestination()
    check(
        "LAN_INVITE maps to Destination.LindenGrid",
        lanDest is Destination.LindenGrid &&
            lanDest.loginUrl == "http://127.0.0.1:18805/login",
    )
    val manifoldDest = manifold.toDestination()
    check(
        "MANIFOLD_TICKET maps to Destination.ManifoldWorld with u64 seed",
        manifoldDest is Destination.ManifoldWorld &&
            manifoldDest.seed == "18446744073709551615" &&
            manifoldDest.shape == ManifoldShape.SPHERE,
    )

    // -- schema tolerance ------------------------------------------------------
    val future =
        DirectoryDocument.parse(
            """{"schemaVersion":1,"futureField":{"x":1},"entries":[
          {"entryId":"grid:x","entryKind":"live_grid","title":"X","brandNew":[1,2],
           "grid":{"loginUri":"http://example.invalid/","unknown":"y"}}]}""",
        )
    check(
        "unknown fields ignored",
        future.entries
            .single()
            .grid
            ?.loginUri == "http://example.invalid/",
    )
    check(
        "newer schema refused loudly",
        runCatching { DirectoryDocument.parse("""{"schemaVersion":99,"entries":[]}""") }.isFailure,
    )
    check(
        "unknown entryKind refused, never guessed",
        runCatching {
            DirectoryDocument.parse("""{"entries":[{"entryId":"e","entryKind":"wormhole","title":"W"}]}""")
        }.isFailure,
    )

    // -- invite link -----------------------------------------------------------
    val link = InviteLink("192.168.1.20", 18805, "correct horse", "Directory Test World")
    val linkBack = InviteLink.parse(link.render())
    check("invite link round-trips", linkBack == link, "rendered=${link.render()}")
    check("invite login uri", link.loginUri() == "http://192.168.1.20:18805/login")
    check("bad invite link refused", runCatching { InviteLink.parse("https://example.invalid/") }.isFailure)

    // -- local store file --------------------------------------------------------
    val dir = Files.createTempDirectory("world-directory-test").toFile()
    try {
        val store = DirectoryStore(File(dir, "directory.json"))
        check("missing store loads empty", store.load().entries.isEmpty())
        store.save(doc)
        check("store file round-trips", store.load().entries.size == 4)
        check("no temp file left behind", dir.listFiles()?.none { it.name.endsWith(".tmp") } == true)
    } finally {
        dir.deleteRecursively()
    }

    // -- HTTP announce/fetch + invite join against a real world-host -----------
    val host =
        WorldHost(
            syntheticWorld(),
            HostConfig(port = 18805, inviteCode = "secret-code", eventQueueTimeoutMs = 100),
        ).start()
    try {
        val announced = DirectoryClient.fetchDirectory("http://127.0.0.1:18805")
        val entry = announced.entries.singleOrNull()
        check("host announces one directory entry", entry != null, "entries=${announced.entries.size}")
        check(
            "announced entry is lan_invite for this world",
            entry?.entryKind == EntryKind.LAN_INVITE && entry.title == "Directory Test World",
        )
        check(
            "announced entry requires invite, carries login uri",
            entry?.inviteRequired == true && entry.grid?.loginUri == "http://127.0.0.1:18805/login",
        )
        check(
            "announced /directory.json preserves maturity, contentWarnings, and license",
            entry?.maturity == MaturityRating.M &&
                entry.contentWarnings == listOf("flashing-lights", "fantasy-violence") &&
                entry.license == "CC-BY-4.0",
            "got maturity=${entry?.maturity}, warnings=${entry?.contentWarnings}, license=${entry?.license}",
        )
        check("announce document contains no invite code", "secret-code" !in announced.render())
        check(
            "announced /directory.json populates real validationStatus, validationSummary, tierBadge, and platformTiers",
            entry != null &&
                entry.verification.validationStatus in setOf("ok", "warnings") &&
                entry.verification.validationSummary != null &&
                entry.verification.summaryHeadline() != "Unchecked" &&
                entry.platformSupport.tierBadge != PlatformTierBadge.UNKNOWN &&
                entry.platformSupport.platformTiers.size == 3,
            "got verification=${entry?.verification}, platform=${entry?.platformSupport}",
        )

        val refused = DirectoryClient.join("http://127.0.0.1:18805", "wrong-code")
        check("wrong invite code refused", refused is JoinResult.Refused, "got $refused")
        val accepted = DirectoryClient.join(InviteLink("127.0.0.1", 18805, "secret-code"))
        check("correct invite code accepted", accepted is JoinResult.Accepted, "got $accepted")
        if (accepted is JoinResult.Accepted) {
            check(
                "join returns viewer destination",
                accepted.loginUri == "http://127.0.0.1:18805/login" && accepted.gridName.isNotEmpty(),
            )
            check(
                "join entry preserves real validationStatus, validationSummary, and tierBadge",
                accepted.entry.verification.validationStatus in setOf("ok", "warnings") &&
                    accepted.entry.verification.validationSummary != null &&
                    accepted.entry.platformSupport.tierBadge != PlatformTierBadge.UNKNOWN &&
                    accepted.entry.platformSupport.platformTiers.size == 3,
                "got verification=${accepted.entry.verification}, platform=${accepted.entry.platformSupport}",
            )
        }
    } finally {
        host.close()
    }

    // Open-local host: join without a code, honestly labeled.
    val openHost =
        WorldHost(
            syntheticWorld(),
            HostConfig(port = 18805, inviteCode = null, eventQueueTimeoutMs = 100),
        ).start()
    try {
        val entry = DirectoryClient.fetchDirectory("http://127.0.0.1:18805").entries.single()
        check("open host announces inviteRequired=false", !entry.inviteRequired)
        check(
            "open host join needs no code",
            DirectoryClient.join("http://127.0.0.1:18805", "") is JoinResult.Accepted,
        )
    } finally {
        openHost.close()
    }

    println("world-directory: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
}

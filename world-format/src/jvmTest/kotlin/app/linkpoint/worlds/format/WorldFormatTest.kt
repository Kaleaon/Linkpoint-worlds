package app.linkpoint.worlds.format

import java.io.ByteArrayOutputStream
import java.util.UUID
import java.util.zip.GZIPOutputStream

/**
 * Dependency-free test harness (no JUnit download): run via world-format/verify.sh.
 * Each check prints [ok]/[FAIL]; exit code is the verdict.
 */
private var passed = 0
private var failed = 0

private fun check(name: String, cond: Boolean, detail: String = "") {
    if (cond) { passed++; println("[ok] $name") }
    else { failed++; println("[FAIL] $name $detail") }
}

private fun classicManifest() = WorldManifest(
    id = "11111111-2222-4333-8444-555555555555",
    kind = WorldKind.CLASSIC,
    title = "Test Isle",
    description = "synthetic",
    tags = listOf("test"),
    author = Author("Kaleaon", "ed25519:abc"),
    license = "CC-BY-4.0",
    maturity = MaturityRating.G,
    classic = ClassicSpec(regionSize = listOf(256, 256), waterHeight = 20.0),
)

fun main() {
    // 1. Manifest round-trip, both kinds (incl. u64 seed as string).
    val classic = classicManifest()
    val classicBack = WorldManifest.fromJson(Json.parse(classic.toJson().render()))
    check("classic manifest round-trip", classicBack == classic, "$classicBack")

    val manifold = WorldManifest(
        id = "m1", kind = WorldKind.MANIFOLD, title = "Planet",
        spawn = Spawn(listOf(0.0, 65.6, 0.0), listOf(1.0, 65.6, 0.0)),
        manifold = ManifoldSpec(ManifoldShape.SPHERE, seed = "18446744073709551615", radius = 64.0, ownerKey = "ed25519:xyz"),
    )
    val manifoldBack = WorldManifest.fromJson(Json.parse(manifold.toJson().render()))
    check("manifold manifest round-trip (max u64 seed)", manifoldBack == manifold, "$manifoldBack")

    // Unknown fields ignored (forward compatibility).
    val future = Json.parse("""{"format":1,"id":"x","kind":"classic","title":"T","futureField":{"a":1},"classic":{"regionSize":[256,256]}}""")
    check("unknown manifest fields ignored", WorldManifest.fromJson(future).title == "T")

    // 2. .lpworld write -> read -> validate.
    val texId = UUID.randomUUID().toString()
    val scene = WorldScene(
        objects = listOf(
            WorldObject("o1", "Box", listOf(128.0, 128.0, 25.0), scale = listOf(2.0, 2.0, 2.0), faces = 6, assetRefs = listOf(texId)),
            WorldObject("o2", "Child", listOf(0.0, 0.0, 1.5), linkNum = 2, parentId = "o1"),
        ),
        parcels = listOf(Parcel("p1", "Whole region")),
    )
    val pkg = LpWorldPackage(
        classic, scene,
        mapOf(
            "assets/$texId" to byteArrayOf(1, 2, 3),
            "terrain/heightmap.r32" to OarImporter.heightmapBytes(FloatArray(256 * 256) { 21f }),
            "map.png" to byteArrayOf(9),
        ),
    )
    val reread = LpWorldPackage.fromBytes(pkg.toBytes())
    check("lpworld round-trip manifest", reread.manifest == classic)
    check("lpworld round-trip scene", reread.scene == scene, "${reread.scene}")
    check("lpworld round-trip assets", reread.entries["assets/$texId"]?.contentEquals(byteArrayOf(1, 2, 3)) == true)
    val goodReport = reread.validate()
    check("valid package validates clean", goodReport.ok && goodReport.warnings.isEmpty(), goodReport.render())

    // 3. Validator catches seeded defects.
    val bad = LpWorldPackage(
        classic.copy(title = "", spawn = Spawn(listOf(999.0, 128.0, 5.0), listOf(0.0, 0.0, 0.0))),
        WorldScene(
            listOf(
                WorldObject("dup", "TooManyFaces", listOf(10.0, 10.0, 25.0), faces = 99, materials = 12, maxVerticesPerFace = 70000, scale = listOf(300.0, 1.0, 1.0), assetRefs = listOf("missing-asset")),
                WorldObject("dup", "BadQuat", listOf(10.0, 10.0, 25.0), rotation = listOf(0.0, 0.0, 0.0, 2.0)),
                WorldObject("orphan", "Orphan", listOf(0.0, 0.0, 1.0), parentId = "nope"),
            ),
        ),
        mapOf("terrain/heightmap.r32" to ByteArray(100)),
    )
    val badReport = bad.validate()
    val codes = badReport.errors.map { it.code }.toSet()
    check("validator: blank title", "title" in codes, badReport.render())
    check("validator: spawn out of bounds", "spawn" in codes)
    check("validator: face cap", "faces" in codes)
    check("validator: materials cap (8/part)", "materials" in codes)
    check("validator: vertices cap (65534/face)", "vertices" in codes)
    check("validator: extent cap (256m OpenSim)", "scale" in codes)
    check("validator: duplicate id", "object-id" in codes)
    check("validator: unnormalized rotation", "rotation" in codes)
    check("validator: dangling parent", "parent" in codes)
    check("validator: missing asset ref", "asset-ref" in codes)
    check("validator: terrain sample count", "terrain" in codes)
    check("validator: bad package not ok", !badReport.ok)

    // External assets satisfy references.
    val ext = LpWorldPackage(
        classic.copy(externalAssets = listOf("ext-1")),
        WorldScene(listOf(WorldObject("a", "A", listOf(1.0, 1.0, 25.0), assetRefs = listOf("ext-1")))),
        mapOf("map.png" to byteArrayOf(1)),
    )
    check("declared external asset resolves", ext.validate().errors.none { it.code == "asset-ref" })

    // 4. Synthetic .oar import -> validate -> export -> re-import.
    val oarBytes = syntheticOar(texId)
    val imported = OarImporter.importOar(oarBytes, title = "Synthetic OAR", id = "oar-1")
    check("oar import: 3 objects (root+child+sign)", imported.pkg.scene.objects.size == 3, "${imported.pkg.scene.objects.map { it.name }}")
    check("oar import: child parented to root", imported.pkg.scene.objects.any { it.name == "Child" && it.parentId.isNotEmpty() })
    check("oar import: parcel carried", imported.pkg.scene.parcels.singleOrNull()?.name == "Media parcel")
    check("oar import: terrain carried", imported.pkg.entries.containsKey("terrain/heightmap.r32"))
    check("oar import: asset carried", imported.pkg.assetIds().contains(texId))
    check(
        "oar import: loss report names parcel media + settings",
        imported.loss.entries.any { it.contains("MediaURL") } && imported.loss.entries.any { it.contains("settings/") },
        imported.loss.render(),
    )
    val importReport = imported.pkg.validate()
    check("oar import validates (errors)", importReport.ok, importReport.render())

    val (exported, exportLoss) = OarImporter.exportOar(imported.pkg)
    check("oar export: loss report non-empty and explicit", exportLoss.entries.isNotEmpty(), exportLoss.render())
    val reimported = OarImporter.importOar(exported, title = "Synthetic OAR", id = "oar-1")
    check("oar round-trip: object count preserved", reimported.pkg.scene.objects.size == 3)
    check(
        "oar round-trip: names/positions preserved",
        reimported.pkg.scene.objects.map { it.name }.toSet() == setOf("Root Box", "Child", "Sign") &&
            reimported.pkg.scene.objects.first { it.name == "Sign" }.text == "hello",
    )
    check("oar round-trip validates", reimported.pkg.validate().ok, reimported.pkg.validate().render())

    // 5. Maturity ratings & contentWarnings round-trip + backward compatibility (format=1).
    for (rating in MaturityRating.values()) {
        val rated = classic.copy(maturity = rating, contentWarnings = listOf("flashing-lights", "loud-audio"))
        val roundTripped = WorldManifest.fromJson(Json.parse(rated.toJson().render()))
        check("manifest round-trip maturity=${rating.name}", roundTripped == rated && roundTripped.format == 1, "$roundTripped")
    }
    val legacyJson = Json.parse("""{"format":1,"id":"legacy-1","kind":"classic","title":"Legacy World","license":"MIT","classic":{"regionSize":[256,256]}}""")
    val legacyManifest = WorldManifest.fromJson(legacyJson)
    check(
        "legacy format=1 manifest without maturity defaults safely",
        legacyManifest.maturity == null && legacyManifest.rawMaturity == null && legacyManifest.contentWarnings.isEmpty(),
        "$legacyManifest",
    )
    val legacyReport = LpWorldPackage(legacyManifest, entries = mapOf("map.png" to byteArrayOf(1))).validate()
    check(
        "validator warns on missing maturity",
        legacyReport.ok && legacyReport.warnings.any { it.code == "maturity" },
        legacyReport.render(),
    )

    val invalidMaturityJson = Json.parse("""{"format":1,"id":"bad-mat","kind":"classic","title":"Bad Mat","license":"MIT","maturity":"PG-13","classic":{"regionSize":[256,256]}}""")
    val invalidMaturityManifest = WorldManifest.fromJson(invalidMaturityJson)
    val invalidMaturityReport = LpWorldPackage(invalidMaturityManifest, entries = mapOf("map.png" to byteArrayOf(1))).validate()
    check(
        "validator errors on unrecognized maturity value",
        !invalidMaturityReport.ok && invalidMaturityReport.errors.any { it.code == "maturity" },
        invalidMaturityReport.render(),
    )

    // 6. Directory listing maturity filtering and pre-download text summary.
    val listings = listOf(
        DirectoryListing.fromManifest(classic.copy(id = "w-g", title = "Park", maturity = MaturityRating.G)),
        DirectoryListing.fromManifest(classic.copy(id = "w-m", title = "Arena", maturity = MaturityRating.M, contentWarnings = listOf("fantasy-violence"))),
        DirectoryListing.fromManifest(classic.copy(id = "w-a", title = "Club", maturity = MaturityRating.A, contentWarnings = listOf("adult-themes"))),
        DirectoryListing.fromManifest(classic.copy(id = "w-u", title = "Mystery", maturity = null)),
    )
    val gOnly = DirectoryCatalog.filter(listings, MaturityPreferences(maxMaturity = MaturityRating.G, allowUnrated = false))
    check("directory filter G-only hides M, A, and unrated", gOnly.map { it.id } == listOf("w-g"), "${gOnly.map { it.id }}")
    val mAllowUnrated = DirectoryCatalog.filter(listings, MaturityPreferences(maxMaturity = MaturityRating.M, allowUnrated = true))
    check("directory filter M + allowUnrated includes G, M, unrated and hides A", mAllowUnrated.map { it.id } == listOf("w-g", "w-m", "w-u"), "${mAllowUnrated.map { it.id }}")
    val summaryM = DirectoryCatalog.formatSummary(listings[1])
    check(
        "directory summary displays maturity and content warnings beside author and license",
        summaryM.contains("M (Moderate)") && summaryM.contains("fantasy-violence") && summaryM.contains("Kaleaon") && summaryM.contains("CC-BY-4.0"),
        summaryM,
    )
    val summaryUnrated = DirectoryCatalog.formatSummary(listings[3])
    check("directory summary labels unrated worlds clearly", summaryUnrated.contains("Unrated"), summaryUnrated)

    // 7. Ed25519-signed abuse report round-trip, verification, tamper rejection, and curated queue.
    val kp = Ed25519ReportSigner.generateKeyPair()
    val signedReport = Ed25519ReportSigner.sign(
        privateKey = kp.private,
        publicKey = kp.public,
        targetType = ReportTargetType.WORLD,
        targetId = "w-a",
        category = ReportCategory.MISRATED_CONTENT,
        notes = "World tagged G contains adult content",
        timestampMs = 1734123456789L,
    )
    val reportBack = SignedAbuseReport.fromJson(Json.parse(signedReport.toJson().render()))
    check("signed abuse report JSON round-trip", reportBack == signedReport, "$reportBack")
    check("signed abuse report Ed25519 signature verifies", Ed25519ReportSigner.verify(reportBack))
    val tampered = reportBack.copy(payload = reportBack.payload.copy(notes = "Tampered notes"))
    check("tampered abuse report fails Ed25519 verification", !Ed25519ReportSigner.verify(tampered))

    val queue = CuratedDirectoryModerationQueue(Ed25519ReportSigner::verify)
    val createdCase = queue.submit(reportBack)
    check(
        "curated directory queue accepts verified report for operator review",
        createdCase.status == ModerationStatus.PENDING_OPERATOR_REVIEW && queue.pendingCases().size == 1,
    )
    val tamperedRejected = try {
        queue.submit(tampered)
        false
    } catch (_: IllegalArgumentException) {
        true
    }
    check("curated directory queue rejects tampered report", tamperedRejected)

    println("world-format tests: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
}

/** A small but structurally real .oar, built in-test (no downloads). */
private fun syntheticOar(texId: String): ByteArray {
    val tar = OarImporter.TarWriter()
    tar.add(
        "archive.xml",
        "<archive major_version=\"0\" minor_version=\"8\"><creation_info><datetime>1700000000</datetime><id>x</id></creation_info><region_info><is_megaregion>false</is_megaregion></region_info></archive>".toByteArray(),
    )
    fun part(name: String, uuid: String, x: Double, y: Double, z: Double, link: Int, extra: String = "") =
        "<SceneObjectPart><UUID><Guid>$uuid</Guid></UUID><Name>$name</Name>" +
            "<GroupPosition><X>128.0</X><Y>128.0</Y><Z>25.0</Z></GroupPosition>" +
            "<OffsetPosition><X>$x</X><Y>$y</Y><Z>$z</Z></OffsetPosition>" +
            "<RotationOffset><X>0</X><Y>0</Y><Z>0</Z><W>1</W></RotationOffset>" +
            "<LinkNum>$link</LinkNum><Shape><ProfileCurve>1</ProfileCurve><PathCurve>16</PathCurve>" +
            "<TextureEntry>dGV4dHVyZQ==</TextureEntry>" +
            "<SculptTexture><Guid>${WorldValidator.ZERO_UUID}</Guid></SculptTexture><SculptType>0</SculptType></Shape>" +
            "<Scale><X>2</X><Y>2</Y><Z>2</Z></Scale>$extra</SceneObjectPart>"
    val rootId = UUID.randomUUID().toString()
    val childId = UUID.randomUUID().toString()
    val signId = UUID.randomUUID().toString()
    tar.add(
        "objects/Root_Box_128-128-25__$rootId.xml",
        ("<?xml version=\"1.0\"?><SceneObjectGroup><RootPart>" + part("Root Box", rootId, 128.0, 128.0, 25.0, 1) +
            "</RootPart><OtherParts><Part>" + part("Child", childId, 0.0, 0.0, 1.5, 2) + "</Part></OtherParts></SceneObjectGroup>").toByteArray(),
    )
    tar.add(
        "objects/Sign_130-128-25__$signId.xml",
        ("<?xml version=\"1.0\"?><SceneObjectGroup><RootPart>" +
            part("Sign", signId, 130.0, 128.0, 25.0, 0, "<Text>hello</Text>") +
            "</RootPart><OtherParts /></SceneObjectGroup>").toByteArray(),
    )
    tar.add("assets/${texId}_texture.jp2", byteArrayOf(7, 7, 7))
    tar.add("terrains/terrain.r32", OarImporter.heightmapBytes(FloatArray(256 * 256) { 21f }))
    tar.add(
        "landdata/${UUID.randomUUID()}.xml",
        ("<?xml version=\"1.0\"?><LandData><GlobalID>${UUID.randomUUID()}</GlobalID><Name>Media parcel</Name>" +
            "<Description>d</Description><MediaURL>http://example.invalid/clip.mp4</MediaURL></LandData>").toByteArray(),
    )
    tar.add("settings/region.xml", "<RegionSettings/>".toByteArray())
    val out = ByteArrayOutputStream()
    GZIPOutputStream(out).use { it.write(tar.finish()) }
    return out.toByteArray()
}

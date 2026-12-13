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

    // 5. Unsigned 64-bit seed helper + sealed Destination round-trips.
    check("seed helper accepts 0", WorldSeeds.isValid("0") && WorldSeeds.parseOrNull("0") == 0UL)
    check(
        "seed helper accepts values above signed Long max",
        WorldSeeds.isValid("9223372036854775808") && WorldSeeds.isValid("18446744073709551615"),
    )
    check("seed helper rejects negative seed", !WorldSeeds.isValid("-1"))
    check("seed helper rejects u64 overflow", !WorldSeeds.isValid("18446744073709551616"))
    check("seed helper rejects non-numeric seed", !WorldSeeds.isValid("abc") && !WorldSeeds.isValid("") && !WorldSeeds.isValid("+42"))

    val lindenDest = Destination.LindenGrid(
        key = "osgrid",
        label = "OSgrid",
        loginUrl = "http://login.osgrid.org/",
        gridInfoUrl = "http://login.osgrid.org/get_grid_info",
        regionName = "Wright Plaza",
        slurl = "hop://login.osgrid.org:80/Wright%20Plaza/128/128/25",
        mapTileUri = "https://map.osgrid.org/tile.jpg",
        description = "Public OpenSim grid",
    )
    check(
        "destination round-trip: LindenGrid",
        Destination.fromJson(Json.parse(lindenDest.toJson().render())) == lindenDest,
    )

    // Legacy stored grid JSON without a kind field defaults to LindenGrid.
    val legacyGrid = Destination.fromJson(Json.parse("""{"key":"agni","label":"Second Life","loginUrl":"https://login.agni.lindenlab.com/cgi-bin/login.cgi","extraLegacyField":true}"""))
    check(
        "legacy grid JSON defaults to LindenGrid and ignores unknown keys",
        legacyGrid is Destination.LindenGrid && legacyGrid.key == "agni",
    )

    val classicDest = Destination.ClassicPackage.fromManifest(
        key = "classic:harbor",
        packageUri = "/worlds/harbor.oar",
        manifest = imported.pkg.manifest.copy(
            classic = imported.pkg.manifest.classic?.copy(remoteGrid = "hop://login.osgrid.org:80/Harbor/128/128/25"),
        ),
        report = importReport,
        sourceFormat = ClassicSourceFormat.OAR,
        mapTileUri = "file:///worlds/harbor-map.png",
        importLossSummaries = imported.loss.userSummaries(),
    )
    check(
        "destination round-trip: ClassicPackage with metadata and loss summaries",
        Destination.fromJson(Json.parse(classicDest.toJson().render())) == classicDest &&
            classicDest.remoteGrid.startsWith("hop://") &&
            classicDest.importLossSummaries.isNotEmpty(),
    )

    val failingClassicDest = Destination.ClassicPackage.fromManifest(
        key = "classic:broken",
        packageUri = "/worlds/broken.lpworld",
        manifest = bad.manifest,
        report = badReport,
    )
    check(
        "failing ClassicPackage still lists visibly with NEEDS_FIXES badge and summary",
        failingClassicDest.tierBadge == PlatformTierBadge.NEEDS_FIXES &&
            failingClassicDest.validationSummary?.ok == false &&
            (failingClassicDest.validationSummary?.errorCount ?: 0) > 0 &&
            Destination.fromJson(Json.parse(failingClassicDest.toJson().render())) == failingClassicDest,
    )

    val manifoldZero = Destination.ManifoldWorld(
        key = "world:origin",
        label = "Origin Planet",
        seed = "0",
        ticket = "iroh:ticket-example",
        shape = ManifoldShape.SPHERE,
        radius = 64.0,
        ownerKey = "ed25519:owner",
    )
    val manifoldMax = Destination.ManifoldWorld(
        key = "world:max-u64",
        label = "Max Seed Planet",
        seed = "18446744073709551615",
        shape = ManifoldShape.RING,
        radius = 128.0,
    )
    check(
        "destination round-trip: ManifoldWorld (seed 0 + ticket)",
        Destination.fromJson(Json.parse(manifoldZero.toJson().render())) == manifoldZero,
    )
    check(
        "destination round-trip: ManifoldWorld (max u64 seed)",
        Destination.fromJson(Json.parse(manifoldMax.toJson().render())) == manifoldMax,
    )

    fun rejectsManifoldSeed(badSeed: String): Boolean = try {
        Destination.ManifoldWorld(key = "world:bad", label = "Bad", seed = badSeed)
        false
    } catch (_: IllegalArgumentException) {
        true
    }
    check("ManifoldWorld rejects negative seed", rejectsManifoldSeed("-5"))
    check("ManifoldWorld rejects non-numeric seed", rejectsManifoldSeed("seed-xyz"))
    check("ManifoldWorld rejects overflowing u64 seed", rejectsManifoldSeed("18446744073709551616"))
    val rejectsNumericJsonSeed = try {
        Destination.fromJson(Json.parse("""{"kind":"manifold_world","key":"world:num","label":"Num","seed":42}"""))
        false
    } catch (_: IllegalArgumentException) {
        true
    }
    check("ManifoldWorld JSON rejects numeric seed (requires string)", rejectsNumericJsonSeed)

    // 6. Platform-tier classification (FLIP_PHONE, PHONE, DESKTOP) + plain-language validator feedback.
    fun reportForSize(bytes: Long): ValidationReport {
        val chunkSize = 32L * 1024 * 1024
        val sizes = LinkedHashMap<String, Long>()
        var remaining = bytes
        var idx = 0
        while (remaining > 0L) {
            val part = minOf(remaining, chunkSize)
            sizes["assets/blob-${idx++}"] = part
            remaining -= part
        }
        return WorldValidator.validate(
            PackageContents(
                manifest = classic,
                scene = WorldScene(listOf(WorldObject("o1", "Box", listOf(128.0, 128.0, 25.0)))),
                entrySizes = sizes,
                hasMapTile = true,
            ),
        )
    }
    val flipReport = reportForSize(4L * 1024 * 1024)
    check(
        "tier classification: <=16 MiB is FLIP_PHONE_READY",
        flipReport.tierSummary.badge == PlatformTierBadge.FLIP_PHONE_READY &&
            flipReport.tierSummary.statusFor(PlatformTier.FLIP_PHONE).status == TierStatus.COMPATIBLE &&
            flipReport.tierSummary.statusFor(PlatformTier.PHONE).status == TierStatus.COMPATIBLE &&
            flipReport.tierSummary.statusFor(PlatformTier.DESKTOP).status == TierStatus.COMPATIBLE,
    )
    val phoneReport = reportForSize(32L * 1024 * 1024)
    check(
        "tier classification: 32 MiB is PHONE_READY (flip-phone over budget)",
        phoneReport.tierSummary.badge == PlatformTierBadge.PHONE_READY &&
            phoneReport.tierSummary.statusFor(PlatformTier.FLIP_PHONE).status == TierStatus.OVER_BUDGET &&
            phoneReport.tierSummary.statusFor(PlatformTier.PHONE).status == TierStatus.COMPATIBLE &&
            phoneReport.tierSummary.statusFor(PlatformTier.DESKTOP).status == TierStatus.COMPATIBLE,
    )
    val desktopReport = reportForSize(256L * 1024 * 1024)
    check(
        "tier classification: 256 MiB is DESKTOP_ONLY",
        desktopReport.tierSummary.badge == PlatformTierBadge.DESKTOP_ONLY &&
            desktopReport.tierSummary.statusFor(PlatformTier.FLIP_PHONE).status == TierStatus.OVER_BUDGET &&
            desktopReport.tierSummary.statusFor(PlatformTier.PHONE).status == TierStatus.OVER_BUDGET &&
            desktopReport.tierSummary.statusFor(PlatformTier.DESKTOP).status == TierStatus.COMPATIBLE,
    )
    val oversizedReport = reportForSize(600L * 1024 * 1024)
    check(
        "tier classification: >512 MiB is EXCEEDS_DESKTOP with size warning",
        oversizedReport.tierSummary.badge == PlatformTierBadge.EXCEEDS_DESKTOP &&
            oversizedReport.warnings.any { it.code == "size" } &&
            oversizedReport.tierSummary.tiers.all { it.status == TierStatus.OVER_BUDGET },
    )
    check(
        "tier classification: validation errors block all tiers",
        badReport.tierSummary.badge == PlatformTierBadge.NEEDS_FIXES &&
            badReport.tierSummary.tiers.all { it.status == TierStatus.BLOCKED },
    )

    check(
        "validator plain-language: every issue has userMessage and actionHint",
        badReport.issues.all { it.userMessage.isNotBlank() && it.actionHint.isNotBlank() },
    )
    val rotationIssue = badReport.errors.first { it.code == "rotation" }
    check(
        "validator plain-language: rotation userMessage avoids raw quaternion math",
        !rotationIssue.userMessage.contains("|q|=") && rotationIssue.actionHint.isNotBlank(),
        rotationIssue.userMessage,
    )
    val userRendered = badReport.renderUserFacing()
    check(
        "validator renderUserFacing includes readiness and next steps",
        userRendered.contains("Platform readiness: Needs fixes") && userRendered.contains("Next step:"),
        userRendered,
    )

    // 7. Structured OAR LossReport covering parcel fields, settings, missing terrain, and task inventory.
    val lossyOar = syntheticLossyOar()
    val lossyImported = OarImporter.importOar(lossyOar, title = "Lossy OAR", id = "oar-lossy")
    val lossCategories = lossyImported.loss.items.map { it.category }.toSet()
    check(
        "oar structured loss: covers parcel, settings, missing terrain, and task inventory",
        LossCategory.PARCEL_FIELD in lossCategories &&
            LossCategory.REGION_SETTINGS in lossCategories &&
            LossCategory.MISSING_TERRAIN in lossCategories &&
            LossCategory.TASK_INVENTORY in lossCategories,
        lossyImported.loss.render(),
    )
    check(
        "oar structured loss: every LossEntry has subject, userMessage, guidance, technicalDetail",
        lossyImported.loss.items.all {
            it.subject.isNotBlank() &&
                it.userMessage.isNotBlank() &&
                it.guidance.isNotBlank() &&
                it.technicalDetail.isNotBlank()
        },
    )
    val lossUserRendered = lossyImported.loss.renderUserFacing()
    check(
        "oar structured loss: renderUserFacing shows plain-language copy and guidance",
        lossUserRendered.contains("Next step:") &&
            lossUserRendered.contains("terrain heightmap") &&
            lossUserRendered.contains("Scripts and stored contents"),
        lossUserRendered,
    )
    check(
        "oar structured loss: compatibility entries list matches diagnostic items",
        lossyImported.loss.entries.size == lossyImported.loss.items.size &&
            lossyImported.loss.entries.any { it.contains("MediaURL") } &&
            lossyImported.loss.entries.any { it.contains("TaskInventory") || it.contains("task inventory") },
    )

    println("world-format tests: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
}

/** A synthetic .oar omitting terrain and containing scripts/parcel media/estate settings. */
private fun syntheticLossyOar(): ByteArray {
    val tar = OarImporter.TarWriter()
    tar.add(
        "archive.xml",
        "<archive major_version=\"0\" minor_version=\"8\"><region_info><size_x>256</size_x><size_y>256</size_y></region_info></archive>".toByteArray(),
    )
    val objId = UUID.randomUUID().toString()
    tar.add(
        "objects/Scripted_Box_128-128-25__$objId.xml",
        ("<?xml version=\"1.0\"?><SceneObjectGroup><RootPart><SceneObjectPart>" +
            "<UUID><Guid>$objId</Guid></UUID><Name>Scripted Box</Name>" +
            "<GroupPosition><X>128</X><Y>128</Y><Z>25</Z></GroupPosition>" +
            "<OffsetPosition><X>128</X><Y>128</Y><Z>25</Z></OffsetPosition>" +
            "<RotationOffset><X>0</X><Y>0</Y><Z>0</Z><W>1</W></RotationOffset>" +
            "<Scale><X>1</X><Y>1</Y><Z>1</Z></Scale>" +
            "<TaskInventory><TaskInventoryItem><Name>greeter.lsl</Name></TaskInventoryItem></TaskInventory>" +
            "</SceneObjectPart></RootPart><OtherParts /></SceneObjectGroup>").toByteArray(),
    )
    tar.add(
        "landdata/${UUID.randomUUID()}.xml",
        ("<?xml version=\"1.0\"?><LandData><GlobalID>${UUID.randomUUID()}</GlobalID><Name>Plaza</Name>" +
            "<MediaURL>https://example.invalid/stream.mp4</MediaURL></LandData>").toByteArray(),
    )
    tar.add("estates/estate.xml", "<EstateSettings/>".toByteArray())
    val out = ByteArrayOutputStream()
    GZIPOutputStream(out).use { it.write(tar.finish()) }
    return out.toByteArray()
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

package app.linkpoint.worlds.format

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.file.Files
import java.util.UUID
import java.util.zip.GZIPOutputStream
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream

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

    // 5. LpWorldArchive (ZipFile-backed) open, lazy validation, openEntry, and writeTo.
    val tmpDir = Files.createTempDirectory("lpworld-test-").toFile()
    try {
        val pkgFile = File(tmpDir, "world.lpworld")
        pkgFile.outputStream().use { pkg.writeTo(it) }
        LpWorldArchive.open(pkgFile).use { archive ->
            check("archive open: manifest matches", archive.manifest == classic)
            check("archive open: scene matches", archive.scene == scene)
            check("archive open: contents match in-memory package", archive.contents() == pkg.contents())
            check("archive open: validates clean", archive.validate().ok && archive.validate().warnings.isEmpty(), archive.validate().render())
            val assetBytes = archive.openEntry("assets/$texId")?.use { it.readBytes() }
            check("archive openEntry: reads asset bytes", assetBytes?.contentEquals(byteArrayOf(1, 2, 3)) == true)
            check("archive openEntry: missing entry returns null", archive.openEntry("assets/does-not-exist") == null)
        }

        // Lazy validation proof: corrupt compressed deflate stream of assets/<uuid> while keeping
        // valid zip central directory; open() + validate() must succeed without decompressing assets/*.
        val lazyAssetId = UUID.randomUUID().toString()
        val lazyPayload = ByteArray(128 * 1024) { i -> ((i * 31 + 7) and 0xFF).toByte() }
        val lazyPkg = LpWorldPackage(
            classic,
            WorldScene(listOf(WorldObject("o1", "Box", listOf(128.0, 128.0, 25.0), assetRefs = listOf(lazyAssetId)))),
            mapOf("assets/$lazyAssetId" to lazyPayload, "map.png" to byteArrayOf(1)),
        )
        val zipBytes = lazyPkg.toBytes()
        val marker = "assets/$lazyAssetId".toByteArray(Charsets.UTF_8)
        val localHeaderNamePos = indexOfBytes(zipBytes, marker)
        check("lazy test setup: located asset local header", localHeaderNamePos > 0)
        // Corrupt a byte well inside the compressed asset payload (after local header + name).
        val corruptPos = localHeaderNamePos + marker.size + 32
        zipBytes[corruptPos] = (zipBytes[corruptPos].toInt() xor 0xFF).toByte()
        val corruptAssetFile = File(tmpDir, "lazy-proof.lpworld")
        corruptAssetFile.writeBytes(zipBytes)
        LpWorldArchive.open(corruptAssetFile).use { archive ->
            val lazyReport = archive.validate()
            check("archive lazy validate: succeeds without decompressing assets/*", lazyReport.ok, lazyReport.render())
            check("archive lazy validate: central-directory size matches", archive.entrySizes["assets/$lazyAssetId"] == lazyPayload.size.toLong())
            val readFailed = try {
                archive.openEntry("assets/$lazyAssetId")?.use { it.readBytes() }
                false
            } catch (_: Exception) {
                true
            }
            check("archive lazy validate: openEntry detects corrupted compressed asset", readFailed)
        }

        // 6. Path-traversal rejection in LpWorldArchive.open.
        for (badPath in listOf("../escape.txt", "/etc/passwd", "assets/../../escape.bin")) {
            val evilZip = File(tmpDir, "evil-${UUID.randomUUID()}.lpworld")
            ZipOutputStream(evilZip.outputStream()).use { z ->
                z.putNextEntry(ZipEntry("world.json"))
                z.write(classic.toJson().render().toByteArray(Charsets.UTF_8))
                z.closeEntry()
                z.putNextEntry(ZipEntry(badPath))
                z.write(byteArrayOf(42))
                z.closeEntry()
            }
            val rejected = try {
                LpWorldArchive.open(evilZip).use { }
                false
            } catch (_: IllegalArgumentException) {
                true
            }
            check("archive rejects path traversal '$badPath'", rejected)
        }

        // 7. Streaming importOar -> LpWorldArchive -> streaming exportOar -> re-import parity.
        val streamedLpWorld = File(tmpDir, "streamed.lpworld")
        val streamedImportLoss = ByteArrayInputStream(oarBytes).use { input ->
            streamedLpWorld.outputStream().use { output ->
                OarImporter.importOar(input, output, title = "Synthetic OAR", id = "oar-1")
            }
        }
        check("streaming importOar: LossReport matches ByteArray API", streamedImportLoss == imported.loss, "${streamedImportLoss.entries} vs ${imported.loss.entries}")

        LpWorldArchive.open(streamedLpWorld).use { archive ->
            check("streaming importOar: manifest matches ByteArray API", archive.manifest == imported.pkg.manifest)
            check("streaming importOar: scene matches ByteArray API", archive.scene == imported.pkg.scene)
            check("streaming importOar: entrySizes match ByteArray API", archive.entrySizes == imported.pkg.contents().entrySizes)
            val streamedAsset = archive.openEntry("assets/$texId")?.use { it.readBytes() }
            check("streaming importOar: asset bytes match ByteArray API", streamedAsset?.contentEquals(imported.pkg.entries.getValue("assets/$texId")) == true)
            val streamedTerrain = archive.openEntry("terrain/heightmap.r32")?.use { it.readBytes() }
            check("streaming importOar: terrain bytes match ByteArray API", streamedTerrain?.contentEquals(imported.pkg.entries.getValue("terrain/heightmap.r32")) == true)
            check("streaming importOar: archive validates ok", archive.validate().ok, archive.validate().render())

            val streamedOarFile = File(tmpDir, "exported-from-archive.oar")
            val archiveExportLoss = streamedOarFile.outputStream().use { out ->
                OarImporter.exportOar(archive, out)
            }
            check("streaming exportOar(archive): LossReport matches ByteArray API", archiveExportLoss == exportLoss, "${archiveExportLoss.entries} vs ${exportLoss.entries}")

            val pkgStreamOar = ByteArrayOutputStream()
            val pkgStreamLoss = OarImporter.exportOar(imported.pkg, pkgStreamOar)
            check("streaming exportOar(pkg): LossReport matches ByteArray API", pkgStreamLoss == exportLoss)

            val roundTripFromArchive = OarImporter.importOar(streamedOarFile.readBytes(), title = "Synthetic OAR", id = "oar-1")
            check("streaming exportOar(archive) round-trip: manifest matches", roundTripFromArchive.pkg.manifest == reimported.pkg.manifest)
            check("streaming exportOar(archive) round-trip: scene matches", roundTripFromArchive.pkg.scene == reimported.pkg.scene)
            check(
                "streaming exportOar(archive) round-trip: asset bytes preserved",
                roundTripFromArchive.pkg.entries["assets/$texId"]?.contentEquals(byteArrayOf(7, 7, 7)) == true,
            )
            check("streaming exportOar(archive) round-trip: validates", roundTripFromArchive.pkg.validate().ok, roundTripFromArchive.pkg.validate().render())
        }
    } finally {
        tmpDir.deleteRecursively()
    }

    println("world-format tests: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
}

private fun indexOfBytes(haystack: ByteArray, needle: ByteArray): Int {
    outer@ for (i in 0..(haystack.size - needle.size)) {
        for (j in needle.indices) {
            if (haystack[i + j] != needle[j]) continue@outer
        }
        return i
    }
    return -1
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

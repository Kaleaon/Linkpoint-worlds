package app.linkpoint.worlds.format

import java.awt.image.BufferedImage
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Locale
import java.util.UUID
import java.util.zip.GZIPOutputStream
import javax.imageio.ImageIO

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

    // 5. Backward compatibility: legacy format 1 scene.json without parametric fields parses with box defaults.
    val legacySceneJson = """{"objects":[{"id":"old-1","name":"LegacyBox","position":[10,20,30]}]}"""
    val legacyObj = WorldScene.fromJson(Json.parse(legacySceneJson)).objects.single()
    check(
        "legacy scene.json defaults parametric prim fields",
        legacyObj.profileCurve == 1 && legacyObj.pathCurve == 16 &&
            legacyObj.pathBegin == 0 && legacyObj.pathEnd == 0 &&
            legacyObj.pathScale == listOf(100, 100) && legacyObj.pathShear == listOf(0, 0) &&
            legacyObj.pathTwist == 0 && legacyObj.pathTwistBegin == 0 &&
            legacyObj.pathTaper == listOf(0, 0) && legacyObj.pathRevolutions == 0 &&
            legacyObj.pathRadiusOffset == 0 && legacyObj.pathSkew == 0 &&
            legacyObj.profileBegin == 0 && legacyObj.profileEnd == 0 &&
            legacyObj.profileHollow == 0 && legacyObj.hollowShape == "Same" &&
            legacyObj.pCode == 9 && legacyObj.flags == "",
        "$legacyObj",
    )

    // 6. Parametric prims: cut, hollowed, twisted, sheared, tapered, skewed, revolved -> .lpworld -> .oar -> re-import.
    val paramOar = parametricPrimOar()
    val paramImport = OarImporter.importOar(paramOar, title = "Parametric Prim OAR", id = "param-1")
    val prim = paramImport.pkg.scene.objects.single()
    check(
        "parametric prim: all 16 shape/flag fields imported",
        prim.profileCurve == 17 && prim.pathCurve == 32 &&
            prim.pathBegin == 5000 && prim.pathEnd == 45000 &&
            prim.pathScale == listOf(120, 75) && prim.pathShear == listOf(15, -10) &&
            prim.pathTwist == 45 && prim.pathTwistBegin == -30 &&
            prim.pathTaper == listOf(20, -25) && prim.pathRevolutions == 2 &&
            prim.pathRadiusOffset == 12 && prim.pathSkew == -8 &&
            prim.profileBegin == 2500 && prim.profileEnd == 47500 &&
            prim.profileHollow == 25000 && prim.hollowShape == "Circle" &&
            prim.pCode == 9 && prim.flags == "Phantom CastShadows",
        "$prim",
    )
    val paramLpRoundTrip = LpWorldPackage.fromBytes(paramImport.pkg.toBytes())
    check("parametric prim: survives .lpworld JSON round-trip", paramLpRoundTrip.scene == paramImport.pkg.scene, "${paramLpRoundTrip.scene}")
    val (paramExportedOar, _) = OarImporter.exportOar(paramLpRoundTrip)
    val paramReimported = OarImporter.importOar(paramExportedOar, title = "Parametric Prim OAR", id = "param-1")
    check("parametric prim: survives .oar export -> re-import identically", paramReimported.pkg.scene.objects.single() == prim, "${paramReimported.pkg.scene.objects.single()}")

    // 7. Multi-part linkset exported XML coordinate verification (GroupPosition vs OffsetPosition).
    val linkRootId = UUID.randomUUID().toString()
    val linkChild1Id = UUID.randomUUID().toString()
    val linkChild2Id = UUID.randomUUID().toString()
    val linkPkg = LpWorldPackage(
        classicManifest(),
        WorldScene(
            objects = listOf(
                WorldObject(linkRootId, "LinkRoot", position = listOf(128.5, 130.25, 25.5), linkNum = 1),
                WorldObject(linkChild1Id, "LinkChild1", position = listOf(1.5, -2.0, 3.0), linkNum = 2, parentId = linkRootId),
                WorldObject(linkChild2Id, "LinkChild2", position = listOf(-0.5, 0.75, 1.25), linkNum = 3, parentId = linkRootId),
            ),
        ),
        mapOf("terrain/heightmap.r32" to OarImporter.heightmapBytes(FloatArray(256 * 256) { 21f })),
    )
    val (linkExportedOar, _) = OarImporter.exportOar(linkPkg)
    val linkObjXml = OarImporter.readTarGz(linkExportedOar).first { it.first.startsWith("objects/") }.second.decodeToString()
    val linkDoc = OarImporter.parseXml(linkObjXml)
    val partNodes = linkDoc.getElementsByTagName("SceneObjectPart")
    check("linkset export XML: 3 SceneObjectPart nodes", partNodes.length == 3, "got ${partNodes.length}")
    fun readVecFromEl(el: org.w3c.dom.Element, tag: String): List<Double> {
        val node = el.getElementsByTagName(tag).item(0) as org.w3c.dom.Element
        return listOf(
            node.getElementsByTagName("X").item(0).textContent.toDouble(),
            node.getElementsByTagName("Y").item(0).textContent.toDouble(),
            node.getElementsByTagName("Z").item(0).textContent.toDouble(),
        )
    }
    val xmlRoot = partNodes.item(0) as org.w3c.dom.Element
    val xmlChild1 = partNodes.item(1) as org.w3c.dom.Element
    val xmlChild2 = partNodes.item(2) as org.w3c.dom.Element
    check(
        "linkset export XML: root GroupPosition == world pos & OffsetPosition == 0",
        readVecFromEl(xmlRoot, "GroupPosition") == listOf(128.5, 130.25, 25.5) &&
            readVecFromEl(xmlRoot, "OffsetPosition") == listOf(0.0, 0.0, 0.0),
    )
    check(
        "linkset export XML: child1 GroupPosition == root pos & OffsetPosition == relative offset",
        readVecFromEl(xmlChild1, "GroupPosition") == listOf(128.5, 130.25, 25.5) &&
            readVecFromEl(xmlChild1, "OffsetPosition") == listOf(1.5, -2.0, 3.0),
    )
    check(
        "linkset export XML: child2 GroupPosition == root pos & OffsetPosition == relative offset",
        readVecFromEl(xmlChild2, "GroupPosition") == listOf(128.5, 130.25, 25.5) &&
            readVecFromEl(xmlChild2, "OffsetPosition") == listOf(-0.5, 0.75, 1.25),
    )
    val linkReimported = OarImporter.importOar(linkExportedOar, title = "Linkset", id = "link-1")
    check(
        "linkset round-trip: root & child positions preserved",
        linkReimported.pkg.scene.objects.first { it.name == "LinkRoot" }.position == listOf(128.5, 130.25, 25.5) &&
            linkReimported.pkg.scene.objects.first { it.name == "LinkChild1" }.position == listOf(1.5, -2.0, 3.0) &&
            linkReimported.pkg.scene.objects.first { it.name == "LinkChild2" }.position == listOf(-0.5, 0.75, 1.25),
    )

    // 8. XML DOM edge cases: attributes, self-closing tags, nested duplicate <Scale>, direct <SceneObjectPart>,
    //    standard & numeric entities, unmapped field audit, and XXE rejection.
    val edgeOar = xmlEdgeCasesOar()
    val edgeImport = OarImporter.importOar(edgeOar, title = "XML Edge Cases", id = "xml-1")
    val edgeRoot = edgeImport.pkg.scene.objects.firstOrNull { it.parentId.isEmpty() }
    val edgeChild = edgeImport.pkg.scene.objects.firstOrNull { it.parentId.isNotEmpty() }
    check("xml edge cases: root and direct SceneObjectPart child imported", edgeRoot != null && edgeChild != null, "${edgeImport.pkg.scene.objects}")
    check(
        "xml edge cases: quote and numeric entities decoded",
        edgeRoot?.name == """Joe's "Café" & <Sign> — #1""" && edgeRoot.text == """Line's "quoted" &amp; test""",
        "name=${edgeRoot?.name} text=${edgeRoot?.text}",
    )
    check(
        "xml edge cases: outer SceneObjectPart Scale wins over nested Shape Scale",
        edgeRoot?.scale == listOf(3.0, 4.0, 5.0),
        "scale=${edgeRoot?.scale}",
    )
    check(
        "xml edge cases: unmapped non-default Part & Shape fields + TaskInventory logged to LossReport",
        edgeImport.loss.entries.any { it.contains("SceneObjectPart.CreatorID") } &&
            edgeImport.loss.entries.any { it.contains("SceneObjectPart.CustomPartMeta") } &&
            edgeImport.loss.entries.any { it.contains("Shape.FlexiEntry") } &&
            edgeImport.loss.entries.any { it.contains("Shape.FlexiGravity") } &&
            edgeImport.loss.entries.any { it.contains("Shape.UnknownShapeField") } &&
            edgeImport.loss.entries.any { it.contains("task inventory") },
        edgeImport.loss.render(),
    )
    check(
        "xml edge cases: default/empty fields NOT falsely logged to LossReport",
        edgeImport.loss.entries.none { it.contains("Shape.State") } &&
            edgeImport.loss.entries.none { it.contains("Shape.LightEntry") } &&
            edgeImport.loss.entries.none { it.contains("Shape.LightColorA") } &&
            edgeImport.loss.entries.none { it.contains("Shape.LightIntensity") } &&
            edgeImport.loss.entries.none { it.contains("Shape.SculptData") },
        edgeImport.loss.render(),
    )
    val xxeXml = """<?xml version="1.0"?><!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><SceneObjectGroup><RootPart><SceneObjectPart><Name>&xxe;</Name></SceneObjectPart></RootPart></SceneObjectGroup>"""
    val xxeRejected = runCatching { OarImporter.parseXml(xxeXml) }.isFailure
    check("xml security: XXE DOCTYPE rejected by parseXml", xxeRejected)
    val xxeTar = OarImporter.TarWriter().apply { add("objects/xxe.xml", xxeXml.toByteArray()) }
    val xxeGzip = ByteArrayOutputStream().also { GZIPOutputStream(it).use { gz -> gz.write(xxeTar.finish()) } }.toByteArray()
    val xxeImport = OarImporter.importOar(xxeGzip, title = "XXE Test", id = "xxe-1")
    check(
        "xml security: XXE object rejected safely and logged in LossReport",
        xxeImport.pkg.scene.objects.isEmpty() && xxeImport.loss.entries.any { it.contains("failed to parse XML") },
        xxeImport.loss.render(),
    )

    // 9. Tar long paths (> 100 bytes USTAR prefix, > 100 bytes single segment PAX, > 512 bytes multi-block PAX,
    //    UTF-8 long path, plus reading GNU LongLink 'L' and POSIX PAX 'x'/'g').
    val ustarPath = "objects/" + "nested_dir/".repeat(8) + "scene_object_128-128-25.xml" // > 100, <= 255 with '/' split
    val longSegmentPath = "objects/" + "VeryLongSingleSegmentObjectName_".repeat(5) + ".xml" // > 160, single segment > 100
    val over512Path = "objects/" + "deep_folder_segment/".repeat(26) + "huge_path_object.xml" // > 540 bytes
    val utf8LongPath = "objects/" + "café_日本語_".repeat(12) + "obj.xml"
    val tarWriter = OarImporter.TarWriter()
    tarWriter.add(ustarPath, "ustar-payload".toByteArray())
    tarWriter.add(longSegmentPath, "pax-seg-payload".toByteArray())
    tarWriter.add(over512Path, "pax-512-payload".toByteArray())
    tarWriter.add(utf8LongPath, "utf8-payload".toByteArray())
    val longTarGz = ByteArrayOutputStream().also { GZIPOutputStream(it).use { gz -> gz.write(tarWriter.finish()) } }.toByteArray()
    val longEntries = OarImporter.readTarGz(longTarGz).toMap()
    check(
        "tar long paths: USTAR prefix (>100 bytes) round-trips intact",
        ustarPath.toByteArray().size > 100 && longEntries[ustarPath]?.decodeToString() == "ustar-payload",
        "keys=${longEntries.keys}",
    )
    check(
        "tar long paths: single-segment PAX (>100 bytes) round-trips intact",
        longSegmentPath.toByteArray().size > 100 && longEntries[longSegmentPath]?.decodeToString() == "pax-seg-payload",
    )
    check(
        "tar long paths: multi-block PAX (>512 bytes) round-trips intact",
        over512Path.toByteArray().size > 512 && longEntries[over512Path]?.decodeToString() == "pax-512-payload",
    )
    check(
        "tar long paths: multi-byte UTF-8 path (>100 bytes) round-trips intact",
        utf8LongPath.toByteArray().size > 100 && longEntries[utf8LongPath]?.decodeToString() == "utf8-payload",
    )
    val gnuAndPaxTarGz = syntheticGnuAndPaxTarGz()
    val gnuAndPaxEntries = OarImporter.readTarGz(gnuAndPaxTarGz).toMap()
    val expectedGnuPath = "objects/" + "gnu_longlink_".repeat(12) + "entry.xml"
    val expectedPaxGPath = "objects/" + "pax_global_".repeat(12) + "entry.xml"
    val expectedPaxXPath = "objects/" + "pax_local_".repeat(12) + "entry.xml"
    check(
        "tar read: GNU LongLink ('L'), POSIX PAX global ('g'), and PAX local ('x') decoded",
        gnuAndPaxEntries[expectedGnuPath]?.decodeToString() == "gnu-data" &&
            gnuAndPaxEntries[expectedPaxGPath]?.decodeToString() == "pax-g-data" &&
            gnuAndPaxEntries[expectedPaxXPath]?.decodeToString() == "pax-x-data",
        "keys=${gnuAndPaxEntries.keys}",
    )

    // 10. Terrain codecs: .f32, .raw (13-channel LLRAW), .png, .bmp -> valid terrain/heightmap.r32.
    val f32Heights = FloatArray(64 * 64) { i -> 20.0f + (i % 64) * 0.25f }
    val f32Oar = singleTerrainOar("terrains/region.f32", OarImporter.heightmapBytes(f32Heights), size = 64)
    val f32Res = OarImporter.importOar(f32Oar, title = "F32 Terrain", id = "t-f32")
    check("terrain .f32: produces valid heightmap.r32", f32Res.pkg.validate().ok && f32Res.pkg.entries["terrain/heightmap.r32"]?.size == 64 * 64 * 4, f32Res.pkg.validate().render())

    // 13-channel LLRAW (64x64): row 0 (North) has red=40, green=128 -> 40.0m; row 63 (South) has red=20, green=128 -> 20.0m.
    val rawBytes = ByteArray(64 * 64 * 13)
    for (rawY in 0 until 64) {
        val red = if (rawY == 0) 40 else 20
        for (x in 0 until 64) {
            val off = (rawY * 64 + x) * 13
            rawBytes[off] = red.toByte()
            rawBytes[off + 1] = 128.toByte()
            rawBytes[off + 2] = 20.toByte() // water channel (dropped)
        }
    }
    val rawOar = singleTerrainOar("terrains/region.raw", rawBytes, size = 64)
    val rawRes = OarImporter.importOar(rawOar, title = "RAW Terrain", id = "t-raw")
    val rawFloats = readFloat32s(rawRes.pkg.entries["terrain/heightmap.r32"]!!)
    check(
        "terrain .raw: valid heightmap.r32 with correct LLRAW height & Y-flip",
        rawRes.pkg.validate().ok && rawFloats.size == 64 * 64 &&
            rawFloats[0] == 20.0f && rawFloats[63 * 64] == 40.0f,
        "south=${rawFloats[0]} north=${rawFloats[63 * 64]} val=${rawRes.pkg.validate().render()}",
    )
    check(
        "terrain .raw: dropped non-height channels reported in LossReport",
        rawRes.loss.entries.any { it.contains("LLRAW") && it.contains("channels") },
        rawRes.loss.render(),
    )

    // .png and .bmp terrains (64x64) via ImageIO.
    val img = BufferedImage(64, 64, BufferedImage.TYPE_INT_RGB)
    for (y in 0 until 64) {
        val gray = if (y == 0) 255 else 128 // top (North) = 128m, bottom (South) ~= 64.25m
        val rgb = (gray shl 16) or (gray shl 8) or gray
        for (x in 0 until 64) img.setRGB(x, y, rgb)
    }
    val pngBytes = ByteArrayOutputStream().also { ImageIO.write(img, "png", it) }.toByteArray()
    val bmpBytes = ByteArrayOutputStream().also { ImageIO.write(img, "bmp", it) }.toByteArray()
    val pngRes = OarImporter.importOar(singleTerrainOar("terrains/region.png", pngBytes, size = 64), title = "PNG Terrain", id = "t-png")
    val bmpRes = OarImporter.importOar(singleTerrainOar("terrains/region.bmp", bmpBytes, size = 64), title = "BMP Terrain", id = "t-bmp")
    val pngFloats = readFloat32s(pngRes.pkg.entries["terrain/heightmap.r32"]!!)
    val bmpFloats = readFloat32s(bmpRes.pkg.entries["terrain/heightmap.r32"]!!)
    check(
        "terrain .png: valid heightmap.r32 with expected height scaling & Y-flip",
        pngRes.pkg.validate().ok && pngFloats.size == 64 * 64 && pngFloats[63 * 64] > 127.5f && pngFloats[0] in 63.0f..65.0f,
        "south=${pngFloats[0]} north=${pngFloats[63 * 64]}",
    )
    check(
        "terrain .bmp: valid heightmap.r32 with expected height scaling & Y-flip",
        bmpRes.pkg.validate().ok && bmpFloats.size == 64 * 64 && bmpFloats[63 * 64] > 127.5f && bmpFloats[0] in 63.0f..65.0f,
        "south=${bmpFloats[0]} north=${bmpFloats[63 * 64]}",
    )

    // 11. Asset type suffix preservation (_texture.jp2, _mesh.llmesh, _sound.ogg) without _asset.bin.
    val assetTexId = UUID.randomUUID().toString()
    val assetMeshId = UUID.randomUUID().toString()
    val assetSoundId = UUID.randomUUID().toString()
    val typedTar = OarImporter.TarWriter().apply {
        add("archive.xml", "<archive major_version=\"0\" minor_version=\"8\"><region_info><size_x>256</size_x><size_y>256</size_y></region_info></archive>".toByteArray())
        add("assets/${assetTexId}_texture.jp2", byteArrayOf(1, 2, 3))
        add("assets/${assetMeshId}_mesh.llmesh", byteArrayOf(4, 5, 6))
        add("assets/${assetSoundId}_sound.ogg", byteArrayOf(7, 8, 9))
        add("terrains/terrain.r32", OarImporter.heightmapBytes(FloatArray(256 * 256) { 21f }))
    }
    val typedOarGz = ByteArrayOutputStream().also { GZIPOutputStream(it).use { gz -> gz.write(typedTar.finish()) } }.toByteArray()
    val typedImported = OarImporter.importOar(typedOarGz, title = "Typed Assets", id = "assets-1")
    val typedLpRoundTrip = LpWorldPackage.fromBytes(typedImported.pkg.toBytes())
    check(
        "asset suffixes: preserved in manifest.assetTypes through .lpworld round-trip",
        typedLpRoundTrip.manifest.assetTypes[assetTexId] == "texture.jp2" &&
            typedLpRoundTrip.manifest.assetTypes[assetMeshId] == "mesh.llmesh" &&
            typedLpRoundTrip.manifest.assetTypes[assetSoundId] == "sound.ogg",
        "${typedLpRoundTrip.manifest.assetTypes}",
    )
    val (typedExportedOar, typedExportLoss) = OarImporter.exportOar(typedLpRoundTrip)
    val exportedPaths = OarImporter.readTarGz(typedExportedOar).map { it.first }.toSet()
    check(
        "asset suffixes: restored on exportOar without emitting _asset.bin",
        "assets/${assetTexId}_texture.jp2" in exportedPaths &&
            "assets/${assetMeshId}_mesh.llmesh" in exportedPaths &&
            "assets/${assetSoundId}_sound.ogg" in exportedPaths &&
            exportedPaths.none { it.endsWith("_asset.bin") } &&
            typedExportLoss.entries.isEmpty(),
        "paths=$exportedPaths loss=${typedExportLoss.render()}",
    )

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

private fun parametricPrimOar(): ByteArray {
    val tar = OarImporter.TarWriter()
    val id = UUID.randomUUID().toString()
    tar.add("archive.xml", "<archive major_version=\"0\" minor_version=\"8\"><region_info><size_x>256</size_x><size_y>256</size_y></region_info></archive>".toByteArray())
    val xml = """<?xml version="1.0" encoding="utf-8"?>
<SceneObjectGroup>
  <RootPart>
    <SceneObjectPart xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
      <UUID><Guid>$id</Guid></UUID>
      <Name>Twisted Hollow Torus</Name>
      <GroupPosition><X>100.0</X><Y>120.0</Y><Z>24.5</Z></GroupPosition>
      <OffsetPosition><X>0</X><Y>0</Y><Z>0</Z></OffsetPosition>
      <RotationOffset><X>0</X><Y>0</Y><Z>0</Z><W>1</W></RotationOffset>
      <LinkNum>0</LinkNum>
      <Flags>Phantom CastShadows</Flags>
      <Shape>
        <ProfileCurve>17</ProfileCurve>
        <PathCurve>32</PathCurve>
        <PathBegin>5000</PathBegin>
        <PathEnd>45000</PathEnd>
        <PathScaleX>120</PathScaleX>
        <PathScaleY>75</PathScaleY>
        <PathShearX>15</PathShearX>
        <PathShearY>-10</PathShearY>
        <PathTwist>45</PathTwist>
        <PathTwistBegin>-30</PathTwistBegin>
        <PathTaperX>20</PathTaperX>
        <PathTaperY>-25</PathTaperY>
        <PathRevolutions>2</PathRevolutions>
        <PathRadiusOffset>12</PathRadiusOffset>
        <PathSkew>-8</PathSkew>
        <ProfileBegin>2500</ProfileBegin>
        <ProfileEnd>47500</ProfileEnd>
        <ProfileHollow>25000</ProfileHollow>
        <HollowShape>Circle</HollowShape>
        <PCode>9</PCode>
        <SculptTexture><Guid>${WorldValidator.ZERO_UUID}</Guid></SculptTexture>
        <SculptType>0</SculptType>
      </Shape>
      <Scale><X>1.5</X><Y>2.5</Y><Z>3.5</Z></Scale>
    </SceneObjectPart>
  </RootPart>
  <OtherParts />
</SceneObjectGroup>"""
    tar.add("objects/Twisted_Hollow_Torus_100-120-24__$id.xml", xml.toByteArray(Charsets.UTF_8))
    tar.add("terrains/terrain.r32", OarImporter.heightmapBytes(FloatArray(256 * 256) { 21f }))
    val out = ByteArrayOutputStream()
    GZIPOutputStream(out).use { it.write(tar.finish()) }
    return out.toByteArray()
}

private fun xmlEdgeCasesOar(): ByteArray {
    val tar = OarImporter.TarWriter()
    val rootId = UUID.randomUUID().toString()
    val childId = UUID.randomUUID().toString()
    tar.add("archive.xml", "<archive major_version=\"0\" minor_version=\"8\"><region_info><size_x>256</size_x><size_y>256</size_y></region_info></archive>".toByteArray())
    // Includes UTF-8 BOM, attributes, self-closing tags, nested duplicate <Scale>, direct <OtherParts><SceneObjectPart>,
    // standard + numeric entities, unmapped non-default fields, and default/empty fields that must not be falsely flagged.
    val xml = "\uFEFF" + """<?xml version="1.0" encoding="utf-8"?>
<SceneObjectGroup>
  <RootPart>
    <SceneObjectPart xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" custom="true">
      <UUID><Guid>$rootId</Guid></UUID>
      <CreatorID><Guid>11111111-2222-3333-4444-555555555555</Guid></CreatorID>
      <CustomPartMeta>unsupported-meta</CustomPartMeta>
      <Name xml:space="preserve">Joe&#39;s &quot;Café&quot; &amp; &lt;Sign&gt; &#8212; #1</Name>
      <GroupPosition><X>128</X><Y>128</Y><Z>25</Z></GroupPosition>
      <OffsetPosition><X>0</X><Y>0</Y><Z>0</Z></OffsetPosition>
      <RotationOffset><X>0</X><Y>0</Y><Z>0</Z><W>1</W></RotationOffset>
      <LinkNum>1</LinkNum>
      <TaskInventory><TaskInventoryItem><Name>script.lsl</Name></TaskInventoryItem></TaskInventory>
      <Shape>
        <ProfileCurve>1</ProfileCurve>
        <PathCurve>16</PathCurve>
        <Scale><X>99</X><Y>99</Y><Z>99</Z></Scale>
        <State>0</State>
        <LightEntry>false</LightEntry>
        <LightColorA>1</LightColorA>
        <LightIntensity>1</LightIntensity>
        <SculptData />
        <ExtraParams />
        <FlexiEntry>true</FlexiEntry>
        <FlexiGravity>0.3</FlexiGravity>
        <UnknownShapeField>42</UnknownShapeField>
        <SculptTexture><Guid>${WorldValidator.ZERO_UUID}</Guid></SculptTexture>
        <SculptType>0</SculptType>
      </Shape>
      <Scale><X>3</X><Y>4</Y><Z>5</Z></Scale>
      <Text>Line&#x27;s &quot;quoted&quot; &amp;amp; test</Text>
    </SceneObjectPart>
  </RootPart>
  <OtherParts>
    <SceneObjectPart>
      <UUID><Guid>$childId</Guid></UUID>
      <Name>DirectChild</Name>
      <GroupPosition><X>128</X><Y>128</Y><Z>25</Z></GroupPosition>
      <OffsetPosition><X>1</X><Y>0</Y><Z>2</Z></OffsetPosition>
      <RotationOffset><X>0</X><Y>0</Y><Z>0</Z><W>1</W></RotationOffset>
      <LinkNum>2</LinkNum>
      <TaskInventory />
      <Shape><ProfileCurve>1</ProfileCurve><PathCurve>16</PathCurve></Shape>
      <Scale><X>1</X><Y>1</Y><Z>1</Z></Scale>
    </SceneObjectPart>
  </OtherParts>
</SceneObjectGroup>"""
    tar.add("objects/edge_cases__$rootId.xml", xml.toByteArray(Charsets.UTF_8))
    tar.add("terrains/terrain.r32", OarImporter.heightmapBytes(FloatArray(256 * 256) { 21f }))
    val out = ByteArrayOutputStream()
    GZIPOutputStream(out).use { it.write(tar.finish()) }
    return out.toByteArray()
}

private fun syntheticGnuAndPaxTarGz(): ByteArray {
    val raw = ByteArrayOutputStream()
    fun writeRawHeader(name: String, typeFlag: Char, data: ByteArray) {
        val h = ByteArray(512)
        fun put(off: Int, maxLen: Int, s: String) {
            val b = s.toByteArray(Charsets.UTF_8)
            b.copyInto(h, off, 0, minOf(b.size, maxLen))
        }
        put(0, 100, name)
        put(100, 8, "0000644\u0000")
        put(108, 8, "0000000\u0000")
        put(116, 8, "0000000\u0000")
        put(124, 12, String.format(Locale.ROOT, "%011o\u0000", data.size))
        put(136, 12, String.format(Locale.ROOT, "%011o\u0000", 1700000000L))
        h[156] = typeFlag.code.toByte()
        put(257, 8, "ustar\u000000")
        for (i in 148 until 156) h[i] = ' '.code.toByte()
        put(148, 8, String.format(Locale.ROOT, "%06o\u0000 ", h.sumOf { it.toInt() and 0xFF }))
        raw.write(h)
        raw.write(data)
        val pad = (512 - data.size % 512) % 512
        if (pad > 0) raw.write(ByteArray(pad))
    }
    fun paxRec(key: String, value: String): ByteArray {
        val body = " $key=$value\n".toByteArray(Charsets.UTF_8)
        var len = body.size + 1
        while (true) {
            val d = len.toString().toByteArray(Charsets.US_ASCII)
            if (d.size + body.size == len) return d + body
            len = d.size + body.size
        }
    }
    val gnuPath = "objects/" + "gnu_longlink_".repeat(12) + "entry.xml"
    writeRawHeader("././@LongLink", 'L', (gnuPath + "\u0000").toByteArray(Charsets.UTF_8))
    writeRawHeader("truncated_gnu", '0', "gnu-data".toByteArray(Charsets.UTF_8))

    val paxGPath = "objects/" + "pax_global_".repeat(12) + "entry.xml"
    writeRawHeader("pax_global_header", 'g', paxRec("path", paxGPath))
    writeRawHeader("truncated_pax_g", '0', "pax-g-data".toByteArray(Charsets.UTF_8))

    val paxXPath = "objects/" + "pax_local_".repeat(12) + "entry.xml"
    writeRawHeader("PaxHeaders/local", 'x', paxRec("path", paxXPath))
    writeRawHeader("truncated_pax_x", '0', "pax-x-data".toByteArray(Charsets.UTF_8))

    raw.write(ByteArray(1024))
    val gzOut = ByteArrayOutputStream()
    GZIPOutputStream(gzOut).use { it.write(raw.toByteArray()) }
    return gzOut.toByteArray()
}

private fun singleTerrainOar(terrainPath: String, terrainBytes: ByteArray, size: Int): ByteArray {
    val tar = OarImporter.TarWriter()
    tar.add("archive.xml", "<archive major_version=\"0\" minor_version=\"8\"><region_info><size_x>$size</size_x><size_y>$size</size_y></region_info></archive>".toByteArray())
    tar.add(terrainPath, terrainBytes)
    val out = ByteArrayOutputStream()
    GZIPOutputStream(out).use { it.write(tar.finish()) }
    return out.toByteArray()
}

private fun readFloat32s(bytes: ByteArray): FloatArray {
    val buf = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
    return FloatArray(bytes.size / 4) { buf.getFloat() }
}

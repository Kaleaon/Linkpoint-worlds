package app.linkpoint.worlds.format

import java.io.ByteArrayOutputStream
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

private inline fun checkThrowsIae(name: String, block: () -> Unit) {
    try {
        block()
        check(name, false, "expected IllegalArgumentException, but succeeded")
    } catch (_: IllegalArgumentException) {
        check(name, true)
    } catch (t: Throwable) {
        check(name, false, "expected IllegalArgumentException, got ${t::class.simpleName}: ${t.message}")
    }
}

private fun nestedArrayJson(depth: Int): String = "[".repeat(depth) + "]".repeat(depth)

private fun nestedObjectJson(depth: Int): String =
    "{\"a\":".repeat(depth - 1) + "{}" + "}".repeat(depth - 1)

private fun nestedArrTree(depth: Int): Json {
    var cur: Json = Json.Arr(emptyList())
    repeat(depth - 1) { cur = Json.Arr(listOf(cur)) }
    return cur
}

private fun nestedObjTree(depth: Int): Json {
    var cur: Json = Json.Obj(linkedMapOf())
    repeat(depth - 1) { cur = Json.Obj(linkedMapOf("a" to cur)) }
    return cur
}

private fun zipEntries(vararg entries: Pair<String, ByteArray>): ByteArray {
    val out = ByteArrayOutputStream()
    ZipOutputStream(out).use { zip ->
        for ((name, data) in entries) {
            zip.putNextEntry(ZipEntry(name))
            zip.write(data)
            zip.closeEntry()
        }
    }
    return out.toByteArray()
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

    // 5. JSON nesting depth limits (parse, LpWorldPackage.fromBytes, render).
    val deepArrJson = nestedArrayJson(20_000)
    val deepObjJson = nestedObjectJson(20_000)
    checkThrowsIae("Json.parse rejects 20000-level array") { Json.parse(deepArrJson) }
    checkThrowsIae("Json.parse rejects 20000-level object") { Json.parse(deepObjJson) }

    val badWorldZip = zipEntries("world.json" to deepArrJson.toByteArray(Charsets.UTF_8))
    checkThrowsIae("LpWorldPackage.fromBytes rejects deeply nested world.json") {
        LpWorldPackage.fromBytes(badWorldZip)
    }
    val badSceneZip = zipEntries(
        "world.json" to classic.toJson().render().toByteArray(Charsets.UTF_8),
        "scene.json" to deepObjJson.toByteArray(Charsets.UTF_8),
    )
    checkThrowsIae("LpWorldPackage.fromBytes rejects deeply nested scene.json") {
        LpWorldPackage.fromBytes(badSceneZip)
    }

    checkThrowsIae("Json.render rejects 20000-level array") { nestedArrTree(20_000).render() }
    checkThrowsIae("Json.render rejects 20000-level object") { nestedObjTree(20_000).render() }

    // Exact boundary tests for arrays and objects (default and custom maxDepth).
    val limit = 5
    check("Json.parse allows array at exact maxDepth", Json.parse(nestedArrayJson(limit), maxDepth = limit) is Json.Arr)
    checkThrowsIae("Json.parse rejects array at maxDepth + 1") {
        Json.parse(nestedArrayJson(limit + 1), maxDepth = limit)
    }
    check("Json.parse allows object at exact maxDepth", Json.parse(nestedObjectJson(limit), maxDepth = limit) is Json.Obj)
    checkThrowsIae("Json.parse rejects object at maxDepth + 1") {
        Json.parse(nestedObjectJson(limit + 1), maxDepth = limit)
    }
    check(
        "Json.parse allows default maxDepth",
        Json.parse(nestedArrayJson(Json.DEFAULT_MAX_DEPTH)) is Json.Arr &&
            Json.parse(nestedObjectJson(Json.DEFAULT_MAX_DEPTH)) is Json.Obj,
    )
    checkThrowsIae("Json.parse rejects default maxDepth + 1 array") {
        Json.parse(nestedArrayJson(Json.DEFAULT_MAX_DEPTH + 1))
    }
    checkThrowsIae("Json.parse rejects default maxDepth + 1 object") {
        Json.parse(nestedObjectJson(Json.DEFAULT_MAX_DEPTH + 1))
    }
    check(
        "Json.parse restores depth across sibling containers",
        Json.parse("[[], [], {}, []]", maxDepth = 2) is Json.Arr &&
            Json.parse("""{"a":{},"b":[],"c":{"d":1}}""", maxDepth = 2) is Json.Obj,
    )

    check("Json.render allows array at exact maxDepth", nestedArrTree(limit).render(maxDepth = limit).isNotEmpty())
    checkThrowsIae("Json.render rejects array at maxDepth + 1") {
        nestedArrTree(limit + 1).render(maxDepth = limit)
    }
    check("Json.render allows object at exact maxDepth", nestedObjTree(limit).render(maxDepth = limit).isNotEmpty())
    checkThrowsIae("Json.render rejects object at maxDepth + 1") {
        nestedObjTree(limit + 1).render(maxDepth = limit)
    }
    check(
        "Json.render allows default maxDepth",
        nestedArrTree(Json.DEFAULT_MAX_DEPTH).render().isNotEmpty() &&
            nestedObjTree(Json.DEFAULT_MAX_DEPTH).render().isNotEmpty(),
    )
    checkThrowsIae("Json.render rejects default maxDepth + 1 array") {
        nestedArrTree(Json.DEFAULT_MAX_DEPTH + 1).render()
    }
    checkThrowsIae("Json.render rejects default maxDepth + 1 object") {
        nestedObjTree(Json.DEFAULT_MAX_DEPTH + 1).render()
    }
    check(
        "Json.render tracks depth independently of indent",
        Json.Obj(linkedMapOf("a" to Json.Num(1.0))).render(indent = 4, maxDepth = 1).isNotEmpty(),
    )
    checkThrowsIae("Json.render rejects nested vector exceeding maxDepth") {
        Json.Obj(linkedMapOf("v" to Json.Arr(listOf(Json.Num(1.0), Json.Num(2.0))))).render(maxDepth = 1)
    }

    // Invalid maxDepth <= 0 rejected.
    checkThrowsIae("Json.parse rejects maxDepth == 0") { Json.parse("{}", maxDepth = 0) }
    checkThrowsIae("Json.parse rejects maxDepth < 0") { Json.parse("{}", maxDepth = -1) }
    checkThrowsIae("Json.render rejects maxDepth == 0") { Json.Obj(linkedMapOf()).render(maxDepth = 0) }
    checkThrowsIae("Json.render rejects maxDepth < 0") { Json.Obj(linkedMapOf()).render(maxDepth = -1) }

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

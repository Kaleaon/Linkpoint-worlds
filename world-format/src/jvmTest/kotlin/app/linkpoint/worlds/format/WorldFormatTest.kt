package app.linkpoint.worlds.format

import java.io.ByteArrayOutputStream
import java.util.Base64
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

private fun checkThrows(name: String, expectedMsgPart: String? = null, block: () -> Unit) {
    try {
        block()
        check(name, false, "expected IllegalArgumentException, but succeeded")
    } catch (e: IllegalArgumentException) {
        val msgOk = expectedMsgPart == null || (e.message?.contains(expectedMsgPart) == true)
        check(name, msgOk, "unexpected message: ${e.message}")
    } catch (t: Throwable) {
        check(name, false, "expected IllegalArgumentException, got ${t::class.simpleName}: ${t.message}")
    }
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

    // 1b. JSON parser hardening: nesting depth, finite numbers, RFC 8259 strings & numbers.
    val deepArr = "[".repeat(129) + "]".repeat(129)
    checkThrows("json: deep array nesting rejected", "depth") { Json.parse(deepArr) }
    val deepObj = """{"a":""".repeat(129) + "1" + "}".repeat(129)
    checkThrows("json: deep object nesting rejected", "depth") { Json.parse(deepObj) }
    val exactDepthArr = "[".repeat(128) + "]".repeat(128)
    check("json: array at exact default maxDepth (128) parses", Json.parse(exactDepthArr) is Json.Arr)
    checkThrows("json: custom maxDepth enforced", "depth") { Json.parse("[[1]]", maxDepth = 1) }
    check("json: custom maxDepth allows within limit", Json.parse("[[1]]", maxDepth = 2) is Json.Arr)

    checkThrows("json: NaN render rejected", "finite") { Json.Num(Double.NaN).render() }
    checkThrows("json: +Infinity render rejected", "finite") { Json.Num(Double.POSITIVE_INFINITY).render() }
    checkThrows("json: -Infinity render rejected", "finite") { Json.Num(Double.NEGATIVE_INFINITY).render() }
    checkThrows("json: NaN in numeric vector render rejected", "finite") {
        Json.Arr(listOf(Json.Num(1.0), Json.Num(Double.NaN), Json.Num(3.0))).render()
    }

    for (badNum in listOf("+1", ".5", "1.", "01", "-01", "1e400", "-1e400", "1e", "1e+", "-")) {
        checkThrows("json: non-RFC number '$badNum' rejected") { Json.parse(badNum) }
    }
    check("json: valid -0 parses", (Json.parse("-0") as Json.Num).value == 0.0)
    check("json: valid 0.0 parses", (Json.parse("0.0") as Json.Num).value == 0.0)
    check("json: valid 1e-5 parses", (Json.parse("1e-5") as Json.Num).value == 1e-5)
    check("json: valid 1E+5 parses", (Json.parse("1E+5") as Json.Num).value == 1e5)

    checkThrows("json: raw newline in string rejected", "control") { Json.parse("\"a\nb\"") }
    checkThrows("json: raw tab in string rejected", "control") { Json.parse("\"a\tb\"") }
    checkThrows("json: raw NUL in string rejected", "control") { Json.parse("\"a\u0000b\"") }
    checkThrows("json: raw 0x1F in string rejected", "control") { Json.parse("\"a\u001Fb\"") }
    check("json: escaped control chars parse", (Json.parse("\"a\\nb\\tb\\u0000\"") as Json.Str).value == "a\nb\tb\u0000")

    checkThrows("json: signed \\u-001 escape rejected", "\\u") { Json.parse("\"\\u-001\"") }
    checkThrows("json: signed \\u+001 escape rejected", "\\u") { Json.parse("\"\\u+001\"") }
    checkThrows("json: short \\u12 escape rejected", "\\u") { Json.parse("\"\\u12\"") }
    checkThrows("json: non-hex \\u123g escape rejected", "\\u") { Json.parse("\"\\u123g\"") }
    check("json: valid \\uXXXX escape parses", (Json.parse("\"\\u0041\\u006a\"") as Json.Str).value == "Aj")

    // 1c. Manifest decoder hardening: malformed spawn and manifold.shape rejected; omitted fields keep defaults.
    checkThrows("manifest: short spawn.position rejected", "spawn.position") {
        WorldManifest.fromJson(Json.parse("""{"kind":"classic","spawn":{"position":[1,2]}}"""))
    }
    checkThrows("manifest: non-numeric spawn.position rejected", "spawn.position") {
        WorldManifest.fromJson(Json.parse("""{"kind":"classic","spawn":{"position":[1,2,"x"]}}"""))
    }
    checkThrows("manifest: non-array spawn.lookAt rejected", "spawn.lookAt") {
        WorldManifest.fromJson(Json.parse("""{"kind":"classic","spawn":{"lookAt":"north"}}"""))
    }
    checkThrows("manifest: non-object spawn rejected", "spawn") {
        WorldManifest.fromJson(Json.parse("""{"kind":"classic","spawn":[1,2,3]}"""))
    }
    val partialSpawn = WorldManifest.fromJson(Json.parse("""{"kind":"classic","spawn":{"position":[1,2,3]}}"""))
    check(
        "manifest: omitted spawn.lookAt keeps default",
        partialSpawn.spawn.position == listOf(1.0, 2.0, 3.0) && partialSpawn.spawn.lookAt == listOf(129.0, 128.0, 25.0),
    )

    checkThrows("manifest: unknown manifold.shape rejected", "torus") {
        WorldManifest.fromJson(Json.parse("""{"kind":"manifold","manifold":{"shape":"torus"}}"""))
    }
    checkThrows("manifest: numeric manifold.shape rejected", "manifold.shape") {
        WorldManifest.fromJson(Json.parse("""{"kind":"manifold","manifold":{"shape":42}}"""))
    }
    checkThrows("manifest: null manifold.shape rejected", "null") {
        WorldManifest.fromJson(Json.parse("""{"kind":"manifold","manifold":{"shape":null}}"""))
    }
    val defaultShape = WorldManifest.fromJson(Json.parse("""{"kind":"manifold","manifold":{"seed":"1"}}"""))
    check("manifest: omitted manifold.shape defaults to SPHERE", defaultShape.manifold?.shape == ManifoldShape.SPHERE)
    val ringShape = WorldManifest.fromJson(Json.parse("""{"kind":"manifold","manifold":{"shape":"ring"}}"""))
    check("manifest: valid manifold.shape 'ring' parses", ringShape.manifold?.shape == ManifoldShape.RING)
    val flatShape = WorldManifest.fromJson(Json.parse("""{"kind":"manifold","manifold":{"shape":"flat"}}"""))
    check("manifest: valid manifold.shape 'flat' parses", flatShape.manifold?.shape == ManifoldShape.FLAT)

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
    check(
        "valid package validates clean (no errors, only unverified coverage warnings)",
        goodReport.ok && goodReport.warnings.all { it.code == "unverified" } && goodReport.unverifiedChecks.isNotEmpty(),
        goodReport.render(),
    )

    // 2b. Reject unsafe ZIP entry paths in fromBytes and toBytes.
    val unsafePaths = listOf(
        "C:\\canary.txt",
        "C:/canary.txt",
        "C:canary.txt",
        "c:/a",
        "c:a",
        "/abs.txt",
        "\\\\server\\share",
        "../escape.txt",
        "assets\\..\\evil",
        "./dot.txt",
        "a/./b",
        "a//b",
        "assets/foo:stream",
        "a\u0000b",
        "a\nb",
        "assets/",
        "",
    )
    for (badPath in unsafePaths) {
        val label = badPath.replace("\u0000", "\\u0000").replace("\n", "\\n")
        val toBytesRejected = try {
            LpWorldPackage(classic, entries = mapOf(badPath to byteArrayOf(1))).toBytes()
            false
        } catch (_: IllegalArgumentException) {
            true
        }
        check("toBytes rejects unsafe path '$label'", toBytesRejected)

        // ZipEntry treats entries ending in '/' as directories (skipped by fromBytes),
        // so test all non-directory unsafe entries through fromBytes as well.
        if (!badPath.endsWith("/")) {
            val zipBytes = ByteArrayOutputStream().apply {
                ZipOutputStream(this).use { zos ->
                    zos.putNextEntry(ZipEntry("world.json"))
                    zos.write(classic.toJson().render().toByteArray(Charsets.UTF_8))
                    zos.closeEntry()
                    zos.putNextEntry(ZipEntry(badPath))
                    zos.write("canary".toByteArray(Charsets.UTF_8))
                    zos.closeEntry()
                }
            }.toByteArray()
            val fromBytesRejected = try {
                LpWorldPackage.fromBytes(zipBytes)
                false
            } catch (_: IllegalArgumentException) {
                true
            }
            check("fromBytes rejects unsafe path '$label'", fromBytesRejected)
        }
    }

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
    val signRot = listOf(0.5, -0.5, 0.5, 0.5)
    check(
        "oar round-trip: names/positions/rotations/scales preserved",
        reimported.pkg.scene.objects.map { it.name }.toSet() == setOf("Root Box", "Child", "Sign") &&
            reimported.pkg.scene.objects.first { it.name == "Sign" }.text == "hello" &&
            reimported.pkg.scene.objects.first { it.name == "Sign" }.rotation == signRot &&
            reimported.pkg.scene.objects.first { it.name == "Child" }.position == listOf(0.0, 0.0, 1.5) &&
            reimported.pkg.scene.objects.first { it.name == "Root Box" }.scale == listOf(2.0, 2.0, 2.0),
        "${reimported.pkg.scene.objects}",
    )
    check("oar round-trip validates", reimported.pkg.validate().ok, reimported.pkg.validate().render())

    // 5. Finite numeric and vector length guards (NaN / Infinity / wrong lengths).
    fun classicErrors(manifest: WorldManifest, objects: List<WorldObject> = emptyList()): Set<String> =
        WorldValidator.validate(PackageContents(manifest = manifest, scene = WorldScene(objects), hasMapTile = true))
            .errors.map { it.code }.toSet()

    check("validator: NaN waterHeight rejected", "water" in classicErrors(classic.copy(classic = classic.classic!!.copy(waterHeight = Double.NaN))))
    check("validator: +Inf waterHeight rejected", "water" in classicErrors(classic.copy(classic = classic.classic!!.copy(waterHeight = Double.POSITIVE_INFINITY))))
    check("validator: -Inf waterHeight rejected", "water" in classicErrors(classic.copy(classic = classic.classic!!.copy(waterHeight = Double.NEGATIVE_INFINITY))))

    check("validator: NaN spawn.position rejected", "spawn" in classicErrors(classic.copy(spawn = Spawn(listOf(128.0, 128.0, Double.NaN), listOf(129.0, 128.0, 25.0)))))
    check("validator: +Inf spawn.position rejected", "spawn" in classicErrors(classic.copy(spawn = Spawn(listOf(128.0, 128.0, Double.POSITIVE_INFINITY), listOf(129.0, 128.0, 25.0)))))
    check("validator: NaN spawn.lookAt rejected", "spawn" in classicErrors(classic.copy(spawn = Spawn(listOf(128.0, 128.0, 25.0), listOf(Double.NaN, 128.0, 25.0)))))
    check("validator: +Inf spawn.lookAt rejected", "spawn" in classicErrors(classic.copy(spawn = Spawn(listOf(128.0, 128.0, 25.0), listOf(129.0, Double.POSITIVE_INFINITY, 25.0)))))
    check("validator: wrong length spawn.lookAt rejected", "spawn" in classicErrors(classic.copy(spawn = Spawn(listOf(128.0, 128.0, 25.0), listOf(129.0, 128.0)))))

    fun manifoldErrors(manifest: WorldManifest, entrySizes: Map<String, Long> = emptyMap()): Set<String> =
        WorldValidator.validate(PackageContents(manifest = manifest, entrySizes = entrySizes, hasMapTile = true))
            .errors.map { it.code }.toSet()

    check("validator: NaN manifold radius rejected", "radius" in manifoldErrors(manifold.copy(manifold = manifold.manifold!!.copy(radius = Double.NaN))))
    check("validator: +Inf manifold radius rejected", "radius" in manifoldErrors(manifold.copy(manifold = manifold.manifold!!.copy(radius = Double.POSITIVE_INFINITY))))
    check("validator: NaN manifold spawn.position rejected", "spawn" in manifoldErrors(manifold.copy(spawn = Spawn(listOf(Double.NaN, 65.6, 0.0), listOf(1.0, 65.6, 0.0)))))
    check("validator: +Inf manifold spawn.lookAt rejected", "spawn" in manifoldErrors(manifold.copy(spawn = Spawn(listOf(0.0, 65.6, 0.0), listOf(1.0, Double.POSITIVE_INFINITY, 0.0)))))

    check("validator: NaN object.position rejected", "position" in classicErrors(classic, listOf(WorldObject("p1", "NaNPos", listOf(10.0, Double.NaN, 25.0)))))
    check("validator: +Inf object.position rejected", "position" in classicErrors(classic, listOf(WorldObject("p2", "InfPos", listOf(Double.POSITIVE_INFINITY, 10.0, 25.0)))))
    check("validator: short object.position rejected", "position" in classicErrors(classic, listOf(WorldObject("p3", "ShortPos", listOf(10.0, 10.0)))))
    check("validator: NaN object.scale rejected", "scale" in classicErrors(classic, listOf(WorldObject("s1", "NaNScale", listOf(10.0, 10.0, 25.0), scale = listOf(1.0, Double.NaN, 1.0)))))
    check("validator: +Inf object.scale rejected", "scale" in classicErrors(classic, listOf(WorldObject("s2", "InfScale", listOf(10.0, 10.0, 25.0), scale = listOf(1.0, 1.0, Double.POSITIVE_INFINITY)))))
    check("validator: short object.scale rejected", "scale" in classicErrors(classic, listOf(WorldObject("s3", "ShortScale", listOf(10.0, 10.0, 25.0), scale = listOf(1.0, 1.0)))))
    check("validator: NaN object.rotation rejected", "rotation" in classicErrors(classic, listOf(WorldObject("r1", "NaNRot", listOf(10.0, 10.0, 25.0), rotation = listOf(0.0, 0.0, Double.NaN, 1.0)))))
    check("validator: +Inf object.rotation rejected", "rotation" in classicErrors(classic, listOf(WorldObject("r2", "InfRot", listOf(10.0, 10.0, 25.0), rotation = listOf(0.0, 0.0, Double.POSITIVE_INFINITY, 1.0)))))
    check("validator: short object.rotation rejected", "rotation" in classicErrors(classic, listOf(WorldObject("r3", "ShortRot", listOf(10.0, 10.0, 25.0), rotation = listOf(0.0, 0.0, 1.0)))))

    // 6. Linkset hierarchy: self-parenting, 2-node cycle, 3-node cycle, grandchild (depth > 1), > 255 parts.
    check(
        "validator: self-parenting rejected",
        "parent" in classicErrors(classic, listOf(WorldObject("self", "Self", listOf(10.0, 10.0, 25.0), parentId = "self"))),
    )
    check(
        "validator: 2-node parent cycle rejected",
        "parent" in classicErrors(
            classic,
            listOf(
                WorldObject("a", "A", listOf(10.0, 10.0, 25.0), parentId = "b"),
                WorldObject("b", "B", listOf(0.0, 0.0, 1.0), parentId = "a"),
            ),
        ),
    )
    check(
        "validator: 3-node parent cycle rejected",
        "parent" in classicErrors(
            classic,
            listOf(
                WorldObject("a", "A", listOf(10.0, 10.0, 25.0), parentId = "b"),
                WorldObject("b", "B", listOf(0.0, 0.0, 1.0), parentId = "c"),
                WorldObject("c", "C", listOf(0.0, 0.0, 2.0), parentId = "a"),
            ),
        ),
    )
    check(
        "validator: grandchild nesting (depth > 1) rejected",
        "parent" in classicErrors(
            classic,
            listOf(
                WorldObject("root", "Root", listOf(10.0, 10.0, 25.0)),
                WorldObject("child", "Child", listOf(0.0, 0.0, 1.0), parentId = "root"),
                WorldObject("grand", "Grandchild", listOf(0.0, 0.0, 2.0), parentId = "child"),
            ),
        ),
    )
    val hugeLinkset = buildList {
        add(WorldObject("root", "Root", listOf(10.0, 10.0, 25.0)))
        for (i in 1..ViewerLimits.MAX_LINKED_PARTS) {
            add(WorldObject("k$i", "Kid$i", listOf(0.0, 0.0, i.toDouble()), parentId = "root"))
        }
    }
    check("validator: linkset > 255 parts rejected", "linkset" in classicErrors(classic, hugeLinkset))

    // 7. Manifold per-asset byte limit (50 MiB).
    check(
        "validator: manifold asset >= 50 MiB rejected",
        "asset-size" in manifoldErrors(manifold, mapOf("assets/huge.glb" to ViewerLimits.MAX_ASSET_BYTES)),
    )
    check(
        "validator: manifold asset < 50 MiB accepted",
        "asset-size" !in manifoldErrors(manifold, mapOf("assets/ok.glb" to ViewerLimits.MAX_ASSET_BYTES - 1)),
    )

    // 8. TextureEntry binary decoder, OAR extraction, direct validator check, and prim face counts.
    val defaultTexId = "aaaaaaaa-1111-4222-8333-444444444444"
    val faceTexId = "bbbbbbbb-1111-4222-8333-444444444444"
    val matId = "cccccccc-1111-4222-8333-444444444444"
    val validTeBase64 = buildTextureEntryBase64(
        defaultTex = defaultTexId,
        faceTextures = listOf(0x01 to faceTexId, 0x02 to WorldValidator.ZERO_UUID),
        defaultMat = matId,
    )
    val decodedTe = TextureEntryDecoder.decode(validTeBase64)
    check(
        "TextureEntry decoder extracts default, per-face, and material UUIDs (skipping zero UUID)",
        decodedTe is TextureEntryDecodeResult.Decoded &&
            decodedTe.textureIds == setOf(defaultTexId, faceTexId) &&
            decodedTe.materialIds == setOf(matId),
        "$decodedTe",
    )

    // OAR import with valid TextureEntry + various prim curves (box, cylinder, sphere, mesh).
    val oarWithTe = syntheticOarWithMetadata(
        defaultTexId = defaultTexId,
        faceTexId = faceTexId,
        matId = matId,
        teBase64 = validTeBase64,
        includeFaceTextureAsset = false,
    )
    val importedTe = OarImporter.importOar(oarWithTe, title = "TE OAR", id = "oar-te")
    val importedBox = importedTe.pkg.scene.objects.first { it.name == "Textured Box" }
    val importedCyl = importedTe.pkg.scene.objects.first { it.name == "Cylinder" }
    val importedSphere = importedTe.pkg.scene.objects.first { it.name == "Sphere" }
    val importedMesh = importedTe.pkg.scene.objects.first { it.name == "Custom Mesh" }
    check(
        "oar import: extracts TextureEntry UUIDs into assetRefs",
        defaultTexId in importedBox.assetRefs && faceTexId in importedBox.assetRefs && matId in importedBox.assetRefs &&
            WorldValidator.ZERO_UUID !in importedBox.assetRefs,
        "${importedBox.assetRefs}",
    )
    check("oar import: populates faces for box (6)", importedBox.faces == 6, "was ${importedBox.faces}")
    check("oar import: populates faces for cylinder (3)", importedCyl.faces == 3, "was ${importedCyl.faces}")
    check("oar import: populates faces for sphere (1)", importedSphere.faces == 1, "was ${importedSphere.faces}")
    check("oar import: mesh faces remains null", importedMesh.faces == null, "was ${importedMesh.faces}")

    val missingTeReport = importedTe.pkg.validate()
    check(
        "validator: missing extracted OAR TextureEntry UUID triggers asset-ref error",
        missingTeReport.errors.any { it.code == "asset-ref" && faceTexId in it.message },
        missingTeReport.render(),
    )

    // Hand-built .lpworld hiding a dangling texture UUID inside textureEntry (empty assetRefs).
    val hiddenTePkg = PackageContents(
        manifest = classic,
        scene = WorldScene(
            listOf(
                WorldObject("h1", "HiddenTex", listOf(10.0, 10.0, 25.0), textureEntry = validTeBase64),
            ),
        ),
        assetIds = setOf(defaultTexId, matId),
        hasMapTile = true,
    )
    val hiddenTeReport = WorldValidator.validate(hiddenTePkg)
    check(
        "validator: hand-built package with dangling textureEntry UUID triggers asset-ref error",
        hiddenTeReport.errors.any { it.code == "asset-ref" && faceTexId in it.message },
        hiddenTeReport.render(),
    )

    // 9. Coverage status: null geometry counts on non-primitive + binary-only unverified checks.
    val meshObj = WorldObject(
        id = "m-obj",
        name = "MeshAsset",
        position = listOf(10.0, 10.0, 25.0),
        sculptTexture = defaultTexId,
        sculptType = 5, // LLMesh
        faces = null,
        materials = null,
        maxVerticesPerFace = null,
    )
    val coverageReport = WorldValidator.validate(
        PackageContents(
            manifest = classic,
            scene = WorldScene(listOf(meshObj)),
            assetIds = setOf(defaultTexId),
            hasMapTile = true,
        ),
    )
    val unverifiedCodes = coverageReport.unverifiedChecks.map { it.code }.toSet()
    check(
        "validator: warns when non-primitive geometry counts are null",
        setOf("faces", "materials", "vertices").all { it in unverifiedCodes } &&
            coverageReport.warnings.any { it.code == "unverified" && "face count" in it.message },
        coverageReport.render(),
    )
    check(
        "validator: reports binary-only unverified checks in ValidationReport.unverifiedChecks",
        setOf("texture-bounds", "llmesh-skin", "llmesh-lods", "filament-mat", "environment").all { it in unverifiedCodes },
        "$unverifiedCodes",
    )

    // 10. OAR XML coordinate fallback behavior for missing tags and malformed axis values.
    val edgeImported = OarImporter.importOar(malformedCoordsOar(), title = "Edge Coords", id = "oar-edge")
    val edgeByName = edgeImported.pkg.scene.objects.associateBy { it.name }
    check(
        "oar coords: missing tags fall back to defaults (root)",
        edgeByName["MissingRoot"]?.let {
            it.position == listOf(0.0, 0.0, 0.0) &&
                it.rotation == listOf(0.0, 0.0, 0.0, 1.0) &&
                it.scale == listOf(1.0, 1.0, 1.0)
        } == true,
        "${edgeByName["MissingRoot"]}",
    )
    check(
        "oar coords: missing tags fall back to defaults (child)",
        edgeByName["MissingChild"]?.let {
            it.position == listOf(0.0, 0.0, 0.0) &&
                it.rotation == listOf(0.0, 0.0, 0.0, 1.0) &&
                it.scale == listOf(1.0, 1.0, 1.0)
        } == true,
        "${edgeByName["MissingChild"]}",
    )
    check(
        "oar coords: malformed axis values fall back to defaults (root)",
        edgeByName["BadRoot"]?.let {
            it.position == listOf(0.0, 0.0, 0.0) &&
                it.rotation == listOf(0.0, 0.0, 0.0, 1.0) &&
                it.scale == listOf(1.0, 1.0, 1.0)
        } == true,
        "${edgeByName["BadRoot"]}",
    )
    check(
        "oar coords: malformed axis values fall back to defaults (child)",
        edgeByName["BadChild"]?.let {
            it.position == listOf(0.0, 0.0, 0.0) &&
                it.rotation == listOf(0.0, 0.0, 0.0, 1.0) &&
                it.scale == listOf(1.0, 1.0, 1.0)
        } == true,
        "${edgeByName["BadChild"]}",
    )
    val shortRotPkg = LpWorldPackage(
        classic,
        WorldScene(listOf(WorldObject("short", "ShortRot", listOf(1.0, 2.0, 3.0), rotation = listOf(0.0, 0.0, 1.0)))),
        emptyMap(),
    )
    val threwForShortRot = try {
        OarImporter.exportOar(shortRotPkg)
        false
    } catch (_: IndexOutOfBoundsException) {
        true
    }
    check("oar export: short rotation list throws IndexOutOfBoundsException", threwForShortRot)

    println("world-format tests: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
}

/** Builds a valid SL/OpenSim binary TextureEntry encoded as base64 for testing. */
private fun buildTextureEntryBase64(
    defaultTex: String,
    faceTextures: List<Pair<Int, String>> = emptyList(),
    defaultMat: String? = null,
): String {
    val out = ByteArrayOutputStream()
    fun writeUuid(u: String) {
        val hex = u.replace("-", "")
        for (i in 0 until 16) out.write(hex.substring(i * 2, i * 2 + 2).toInt(16))
    }
    // 1. Texture UUIDs
    writeUuid(defaultTex)
    for ((faceMask, uuid) in faceTextures) {
        out.write(faceMask)
        writeUuid(uuid)
    }
    out.write(0x00)
    // 2..10. Default RGBA(4), RepeatU(4), RepeatV(4), OffsetU(2), OffsetV(2), Rotation(2), Material(1), Media(1), Glow(1), each terminated by 0x00.
    for (size in intArrayOf(4, 4, 4, 2, 2, 2, 1, 1, 1)) {
        out.write(ByteArray(size))
        out.write(0x00)
    }
    // 11. Optional MaterialID UUID
    if (defaultMat != null) {
        writeUuid(defaultMat)
        out.write(0x00)
    }
    return Base64.getEncoder().encodeToString(out.toByteArray())
}

private fun syntheticOarWithMetadata(
    defaultTexId: String,
    faceTexId: String,
    matId: String,
    teBase64: String,
    includeFaceTextureAsset: Boolean,
): ByteArray {
    val tar = OarImporter.TarWriter()
    tar.add(
        "archive.xml",
        "<archive major_version=\"0\" minor_version=\"8\"><creation_info><datetime>1700000000</datetime><id>x</id></creation_info><region_info><is_megaregion>false</is_megaregion></region_info></archive>".toByteArray(),
    )
    fun part(name: String, profileCurve: Int, pathCurve: Int, sculptType: Int = 0, sculptTex: String = WorldValidator.ZERO_UUID, te: String = "") =
        "<SceneObjectPart><UUID><Guid>${UUID.randomUUID()}</Guid></UUID><Name>$name</Name>" +
            "<GroupPosition><X>128.0</X><Y>128.0</Y><Z>25.0</Z></GroupPosition>" +
            "<OffsetPosition><X>0</X><Y>0</Y><Z>0</Z></OffsetPosition>" +
            "<RotationOffset><X>0</X><Y>0</Y><Z>0</Z><W>1</W></RotationOffset>" +
            "<LinkNum>0</LinkNum><Shape><ProfileCurve>$profileCurve</ProfileCurve><PathCurve>$pathCurve</PathCurve>" +
            (if (te.isNotEmpty()) "<TextureEntry>$te</TextureEntry>" else "") +
            "<SculptTexture><Guid>$sculptTex</Guid></SculptTexture><SculptType>$sculptType</SculptType></Shape>" +
            "<Scale><X>2</X><Y>2</Y><Z>2</Z></Scale></SceneObjectPart>"

    fun addSingle(file: String, partXml: String) {
        tar.add("objects/$file.xml", "<?xml version=\"1.0\"?><SceneObjectGroup><RootPart>$partXml</RootPart><OtherParts /></SceneObjectGroup>".toByteArray())
    }
    addSingle("box", part("Textured Box", profileCurve = 1, pathCurve = 16, te = teBase64))
    addSingle("cyl", part("Cylinder", profileCurve = 0, pathCurve = 16))
    addSingle("sphere", part("Sphere", profileCurve = 5, pathCurve = 32))
    addSingle("mesh", part("Custom Mesh", profileCurve = 1, pathCurve = 16, sculptType = 5, sculptTex = defaultTexId))

    tar.add("assets/${defaultTexId}_texture.jp2", byteArrayOf(1, 2, 3))
    tar.add("assets/${matId}_material.llsd", byteArrayOf(4, 5, 6))
    if (includeFaceTextureAsset) tar.add("assets/${faceTexId}_texture.jp2", byteArrayOf(7, 8, 9))
    tar.add("terrains/terrain.r32", OarImporter.heightmapBytes(FloatArray(256 * 256) { 21f }))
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
    fun part(
        name: String,
        uuid: String,
        x: Double,
        y: Double,
        z: Double,
        link: Int,
        extra: String = "",
        rot: List<Double> = listOf(0.0, 0.0, 0.0, 1.0),
    ) =
        "<SceneObjectPart><UUID><Guid>$uuid</Guid></UUID><Name>$name</Name>" +
            "<GroupPosition><X>128.0</X><Y>128.0</Y><Z>25.0</Z></GroupPosition>" +
            "<OffsetPosition><X>$x</X><Y>$y</Y><Z>$z</Z></OffsetPosition>" +
            "<RotationOffset><X>${rot[0]}</X><Y>${rot[1]}</Y><Z>${rot[2]}</Z><W>${rot[3]}</W></RotationOffset>" +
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
            part("Sign", signId, 130.0, 128.0, 25.0, 0, "<Text>hello</Text>", listOf(0.5, -0.5, 0.5, 0.5)) +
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

/** Synthetic .oar with missing coordinate tags and malformed axis values. */
private fun malformedCoordsOar(): ByteArray {
    val tar = OarImporter.TarWriter()
    val missingRootId = UUID.randomUUID().toString()
    val missingChildId = UUID.randomUUID().toString()
    val badRootId = UUID.randomUUID().toString()
    val badChildId = UUID.randomUUID().toString()
    tar.add(
        "objects/Missing__$missingRootId.xml",
        ("<?xml version=\"1.0\"?><SceneObjectGroup>" +
            "<RootPart><SceneObjectPart><UUID><Guid>$missingRootId</Guid></UUID><Name>MissingRoot</Name></SceneObjectPart></RootPart>" +
            "<OtherParts><Part><SceneObjectPart><UUID><Guid>$missingChildId</Guid></UUID><Name>MissingChild</Name></SceneObjectPart></Part></OtherParts>" +
            "</SceneObjectGroup>").toByteArray(),
    )
    tar.add(
        "objects/Bad__$badRootId.xml",
        ("<?xml version=\"1.0\"?><SceneObjectGroup>" +
            "<RootPart><SceneObjectPart><UUID><Guid>$badRootId</Guid></UUID><Name>BadRoot</Name>" +
            "<GroupPosition><X>not-a-num</X><Y>2.0</Y><Z>3.0</Z></GroupPosition>" +
            "<RotationOffset><X>0.5</X><Y>0.5</Y><Z>0.5</Z></RotationOffset>" +
            "<Scale><X>2.0</X><Y>oops</Y><Z>2.0</Z></Scale>" +
            "</SceneObjectPart></RootPart>" +
            "<OtherParts><Part><SceneObjectPart><UUID><Guid>$badChildId</Guid></UUID><Name>BadChild</Name>" +
            "<OffsetPosition><X>1.0</X><Y></Y><Z>3.0</Z></OffsetPosition>" +
            "<RotationOffset><X>0.0</X><Y>0.0</Y><Z>0.0</Z><W>bad</W></RotationOffset>" +
            "<Scale><X>2.0</X><Y>2.0</Y></Scale>" +
            "</SceneObjectPart></Part></OtherParts>" +
            "</SceneObjectGroup>").toByteArray(),
    )
    val out = ByteArrayOutputStream()
    GZIPOutputStream(out).use { it.write(tar.finish()) }
    return out.toByteArray()
}

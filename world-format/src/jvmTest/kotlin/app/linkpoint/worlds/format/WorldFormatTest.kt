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
    val missingSpawn = WorldManifest.fromJson(Json.parse("""{"format":1,"id":"s1","kind":"classic","title":"NoSpawn"}"""))
    check(
        "manifest: missing spawn uses default vectors",
        missingSpawn.spawn == Spawn(listOf(128.0, 128.0, 25.0), listOf(129.0, 128.0, 25.0)),
        "${missingSpawn.spawn}",
    )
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

    // 1d. Mixed-type string arrays skip non-strings; WorldObject wrong-length/non-numeric vectors fall back to defaults.
    val mixedStringsManifest = WorldManifest.fromJson(
        Json.parse(
            """{
                "format": 1,
                "id": "m2",
                "kind": "classic",
                "title": "MixedStrings",
                "tags": ["alpha", 42, true, null, "beta"],
                "externalAssets": [123, "ext-a", {"k": "v"}, "ext-b"]
            }""",
        ),
    )
    check("manifest mixed-type tags filtered", mixedStringsManifest.tags == listOf("alpha", "beta"), "${mixedStringsManifest.tags}")
    check(
        "manifest mixed-type externalAssets filtered",
        mixedStringsManifest.externalAssets == listOf("ext-a", "ext-b"),
        "${mixedStringsManifest.externalAssets}",
    )

    val malformedObj = WorldObject.fromJson(
        Json.parse(
            """{
                "id": "bad-obj",
                "name": "BadObj",
                "position": [1.0, 2.0, 3.0, 4.0],
                "rotation": [0.0, 0.0, 1.0],
                "scale": [2.0, "x", 2.0],
                "assetRefs": ["ref-1", 99, false, null, "ref-2"]
            }""",
        ) as Json.Obj,
    )
    check(
        "object wrong-length/non-numeric vectors fall back to defaults",
        malformedObj.position == listOf(0.0, 0.0, 0.0) &&
            malformedObj.rotation == listOf(0.0, 0.0, 0.0, 1.0) &&
            malformedObj.scale == listOf(1.0, 1.0, 1.0),
        "$malformedObj",
    )
    check("object mixed-type assetRefs filtered", malformedObj.assetRefs == listOf("ref-1", "ref-2"), "${malformedObj.assetRefs}")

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

    // 5. OAR XML coordinate fallback behavior for missing tags and malformed axis values.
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

    // 6. Shared field asset ref extraction (sculptTexture / soundId) in helper, validation, and OAR import.
    val sculptId = UUID.randomUUID().toString()
    val soundId = UUID.randomUUID().toString()
    check(
        "extractFieldAssetRefs: excludes empty and ZERO_UUID",
        WorldObject.extractFieldAssetRefs("", "").isEmpty() &&
            WorldObject.extractFieldAssetRefs(WorldValidator.ZERO_UUID, WorldValidator.ZERO_UUID).isEmpty() &&
            WorldObject.extractFieldAssetRefs("", WorldValidator.ZERO_UUID).isEmpty() &&
            WorldObject.extractFieldAssetRefs(WorldValidator.ZERO_UUID, "").isEmpty(),
    )
    check(
        "extractFieldAssetRefs: keeps non-zero sculptTexture and soundId in order",
        WorldObject.extractFieldAssetRefs(sculptId, "") == listOf(sculptId) &&
            WorldObject.extractFieldAssetRefs(WorldValidator.ZERO_UUID, soundId) == listOf(soundId) &&
            WorldObject.extractFieldAssetRefs(sculptId, soundId) == listOf(sculptId, soundId) &&
            WorldObject.extractFieldAssetRefs(sculptId, sculptId) == listOf(sculptId, sculptId),
    )

    val fieldRefsMissingPkg = LpWorldPackage(
        classic,
        WorldScene(
            listOf(
                WorldObject("f1", "EmptyAndZero", listOf(10.0, 10.0, 25.0), sculptTexture = "", soundId = WorldValidator.ZERO_UUID),
                WorldObject("f2", "ZeroAndEmpty", listOf(11.0, 10.0, 25.0), sculptTexture = WorldValidator.ZERO_UUID, soundId = ""),
                WorldObject("f3", "NonZeroBoth", listOf(12.0, 10.0, 25.0), sculptTexture = sculptId, soundId = soundId),
                WorldObject("f4", "DupNonZero", listOf(13.0, 10.0, 25.0), sculptTexture = sculptId, soundId = sculptId),
            ),
        ),
        mapOf("map.png" to byteArrayOf(1)),
    )
    val missingFieldRefErrors = fieldRefsMissingPkg.validate().errors.filter { it.code == "asset-ref" }
    check(
        "validator: reports missing non-zero sculptTexture/soundId once each and ignores empty/ZERO_UUID",
        missingFieldRefErrors.size == 2 &&
            missingFieldRefErrors.any { it.message.contains(sculptId) } &&
            missingFieldRefErrors.any { it.message.contains(soundId) },
        missingFieldRefErrors.toString(),
    )

    val fieldRefsPresentPkg = LpWorldPackage(
        classic,
        fieldRefsMissingPkg.scene,
        fieldRefsMissingPkg.entries + mapOf(
            "assets/$sculptId" to byteArrayOf(1),
            "assets/$soundId" to byteArrayOf(2),
        ),
    )
    val presentFieldRefReport = fieldRefsPresentPkg.validate()
    check("validator: resolved sculptTexture/soundId validates clean", presentFieldRefReport.ok, presentFieldRefReport.render())

    val assetRefOarPresent = syntheticAssetRefOar(sculptId, soundId, includeAssets = true)
    val importedWithAssets = OarImporter.importOar(assetRefOarPresent, title = "Asset Ref OAR", id = "oar-refs-1")
    val byName = importedWithAssets.pkg.scene.objects.associateBy { it.name }
    check(
        "oar import: non-zero sculptTexture and soundId populate assetRefs in order",
        byName["BothNonZero"]?.assetRefs == listOf(sculptId, soundId),
        "${byName["BothNonZero"]?.assetRefs}",
    )
    check(
        "oar import: duplicate non-zero sculptTexture and soundId preserve list order",
        byName["DupNonZero"]?.assetRefs == listOf(sculptId, sculptId),
        "${byName["DupNonZero"]?.assetRefs}",
    )
    check(
        "oar import: ZERO_UUID sculptTexture and soundId excluded from assetRefs",
        byName["ZeroBoth"]?.assetRefs == emptyList<String>(),
        "${byName["ZeroBoth"]?.assetRefs}",
    )
    check(
        "oar import: empty/omitted sculptTexture and soundId excluded from assetRefs",
        byName["EmptyBoth"]?.assetRefs == emptyList<String>(),
        "${byName["EmptyBoth"]?.assetRefs}",
    )
    check(
        "oar import: non-zero sculptTexture/soundId with assets present validates clean",
        importedWithAssets.pkg.validate().ok,
        importedWithAssets.pkg.validate().render(),
    )

    val assetRefOarMissing = syntheticAssetRefOar(sculptId, soundId, includeAssets = false)
    val importedMissingAssets = OarImporter.importOar(assetRefOarMissing, title = "Asset Ref OAR Missing", id = "oar-refs-2")
    val oarMissingErrors = importedMissingAssets.pkg.validate().errors.filter { it.code == "asset-ref" }
    check(
        "oar import: missing non-zero sculptTexture/soundId fail validation",
        oarMissingErrors.size == 2 &&
            oarMissingErrors.any { it.message.contains(sculptId) } &&
            oarMissingErrors.any { it.message.contains(soundId) },
        oarMissingErrors.toString(),
    )

    // 7. Archive security hardening: path checks, zip/gzip bombs, entry caps, duplicates, tar size edge cases.
    check("path sanitize: normal relative path", sanitizeArchivePath("assets/1234.bin") == "assets/1234.bin")
    check("path sanitize: strips leading ./", sanitizeArchivePath("././assets/1234.bin") == "assets/1234.bin")
    check("path sanitize: normalizes backslashes", sanitizeArchivePath("assets\\1234.bin") == "assets/1234.bin")
    for ((label, badPath) in listOf(
        "blank" to "   ",
        "null byte" to "assets/a\u0000b",
        "control char" to "assets/a\nb",
        "leading slash" to "/etc/passwd",
        "leading backslash" to "\\Windows\\win.ini",
        "drive letter slash" to "C:/evil.txt",
        "drive letter relative" to "c:evil.txt",
        "drive letter after ./" to "./D:/evil.txt",
        "colon stream" to "assets/foo:stream",
        "parent traversal" to "../evil.txt",
        "nested traversal" to "assets/../../evil.txt",
        "backslash traversal" to "assets\\..\\evil.txt",
        "dot only" to ".",
        "dot slash only" to "./",
        "mid dot segment" to "assets/./foo",
        "empty segment" to "assets//foo",
        "trailing slash" to "assets/foo/",
    )) {
        checkThrows("path sanitize rejects $label") { sanitizeArchivePath(badPath) }
    }

    // 6a. Zip (.lpworld) hardening.
    val validManifestBytes = classic.toJson().render().toByteArray(Charsets.UTF_8)
    val zipBomb = buildRawZip(
        "world.json" to validManifestBytes,
        "assets/bomb" to ByteArray(2 * 1024 * 1024), // 2 MiB zeros -> ~2 KiB compressed (>100x ratio)
    )
    checkThrows("zip: rejects decompression bomb (ratio)") { LpWorldPackage.fromBytes(zipBomb) }

    val zipEntryCap = buildRawZip(
        "world.json" to validManifestBytes,
        "assets/big" to ByteArray(2048) { (it * 31).toByte() },
    )
    checkThrows("zip: rejects entry exceeding maxEntryBytes") {
        LpWorldPackage.fromBytes(zipEntryCap, ArchiveLimits(maxEntryBytes = 1024))
    }
    checkThrows("zip: rejects archive exceeding maxTotalBytes") {
        LpWorldPackage.fromBytes(zipEntryCap, ArchiveLimits(maxTotalBytes = 1500))
    }
    checkThrows("zip: rejects archive exceeding maxEntries") {
        LpWorldPackage.fromBytes(zipEntryCap, ArchiveLimits(maxEntries = 1))
    }

    val zipDuplicate = buildRawZip(
        "world.json" to validManifestBytes,
        "assets/dup" to byteArrayOf(1),
        "assets\\dup" to byteArrayOf(2),
    )
    checkThrows("zip: rejects duplicate normalized paths", "duplicate") { LpWorldPackage.fromBytes(zipDuplicate) }

    for ((label, entryName) in listOf(
        "traversal" to "../escape.txt",
        "drive letter" to "C:/escape.txt",
        "null byte" to "assets/bad\u0000name",
        "leading slash" to "/escape.txt",
    )) {
        val badZip = buildRawZip("world.json" to validManifestBytes, entryName to byteArrayOf(1))
        checkThrows("zip: rejects unsafe path ($label)") { LpWorldPackage.fromBytes(badZip) }
    }

    // 6b. Tar.gz (.oar) hardening.
    val dotSlashOar = buildTarGzWithHeaders(
        rawTarEntry("./archive.xml", "<archive major_version=\"0\" minor_version=\"8\"/>".toByteArray()),
        rawTarEntry("./assets/${texId}_texture.jp2", byteArrayOf(1, 2, 3)),
    )
    val dotSlashRes = OarImporter.importOar(dotSlashOar, title = "DotSlash OAR", id = "oar-dot")
    check("oar: accepts ./ prefixed entries", dotSlashRes.pkg.assetIds().contains(texId))

    val gzipBomb = buildTarGzWithHeaders(
        rawTarEntry("archive.xml", "<archive/>".toByteArray()),
        rawTarEntry("assets/bomb_bin", ByteArray(2 * 1024 * 1024)), // 2 MiB zeros -> ~2 KiB compressed
    )
    checkThrows("oar: rejects gzip decompression bomb (ratio)") { OarImporter.readTarGz(gzipBomb) }

    val tarSized = buildTarGzWithHeaders(
        rawTarEntry("archive.xml", "<archive/>".toByteArray()),
        rawTarEntry("assets/big_bin", ByteArray(2048) { (it * 31).toByte() }),
    )
    checkThrows("oar: rejects entry exceeding maxEntryBytes") {
        OarImporter.readTarGz(tarSized, ArchiveLimits(maxEntryBytes = 1024))
    }
    checkThrows("oar: rejects archive exceeding maxTotalBytes") {
        OarImporter.readTarGz(tarSized, ArchiveLimits(maxTotalBytes = 1500))
    }
    checkThrows("oar: rejects archive exceeding maxEntries") {
        OarImporter.readTarGz(tarSized, ArchiveLimits(maxEntries = 1))
    }

    val tarDuplicate = buildTarGzWithHeaders(
        rawTarEntry("./archive.xml", "<archive/>".toByteArray()),
        rawTarEntry("archive.xml", "<archive/>".toByteArray()),
    )
    checkThrows("oar: rejects duplicate normalized paths", "duplicate") { OarImporter.readTarGz(tarDuplicate) }

    for ((label, name, prefix) in listOf(
        Triple("traversal", "../escape.xml", ""),
        Triple("prefix traversal", "escape.xml", ".."),
        Triple("drive letter", "C:/escape.xml", ""),
        Triple("null byte", "assets/bad\u0000name", ""),
        Triple("leading slash", "/etc/passwd", ""),
    )) {
        val badTar = buildTarGzWithHeaders(rawTarEntry(name, byteArrayOf(1), prefix = prefix))
        checkThrows("oar: rejects unsafe tar path ($label)") { OarImporter.readTarGz(badTar) }
    }

    for ((label, sizeOverride) in listOf(
        "non-octal" to "not-octal",
        "negative" to "-0000000001",
        "empty" to "",
        "int-overflowing 2GiB" to "20000000000",
        "max-12-octal 64GiB" to "777777777777",
    )) {
        val badSizeTar = buildTarGzWithHeaders(rawTarEntry("archive.xml", ByteArray(0), sizeOverride = sizeOverride))
        checkThrows("oar: rejects malformed/oversized tar size ($label)") { OarImporter.readTarGz(badSizeTar) }
    }

    for ((label, assetPath) in listOf(
        "parent dir assetId" to "assets/.._texture.jp2",
        "dot assetId" to "assets/._texture.jp2",
        "empty assetId" to "assets/_texture.jp2",
        "nested slash assetId" to "assets/sub/id_texture.jp2",
        "colon assetId" to "assets/C:_texture.jp2",
    )) {
        val badAssetOar = buildTarGzWithHeaders(
            rawTarEntry("archive.xml", "<archive/>".toByteArray()),
            rawTarEntry(assetPath, byteArrayOf(1, 2, 3)),
        )
        checkThrows("oar import: rejects unsafe assetId ($label)") {
            OarImporter.importOar(badAssetOar, title = "Bad Asset")
        }
    }

    val dupAssetOar = buildTarGzWithHeaders(
        rawTarEntry("archive.xml", "<archive/>".toByteArray()),
        rawTarEntry("assets/${texId}_texture.jp2", byteArrayOf(1)),
        rawTarEntry("assets/${texId}_mesh.bin", byteArrayOf(2)),
    )
    checkThrows("oar import: rejects duplicate normalized assetId", "duplicate") {
        OarImporter.importOar(dupAssetOar, title = "Dup Asset")
    }

    println("world-format tests: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
}

private fun buildRawZip(vararg entries: Pair<String, ByteArray>): ByteArray {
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

private fun rawTarEntry(
    name: String,
    data: ByteArray,
    prefix: String = "",
    sizeOverride: String? = null,
): ByteArray {
    val out = ByteArrayOutputStream()
    val h = ByteArray(512)
    fun put(off: Int, s: String) { s.toByteArray(Charsets.UTF_8).copyInto(h, off) }
    put(0, name)
    put(100, "0000644\u0000")
    put(108, "0000000\u0000")
    put(116, "0000000\u0000")
    put(124, sizeOverride ?: "%011o\u0000".format(data.size))
    put(136, "%011o\u0000".format(1700000000L))
    h[156] = '0'.code.toByte()
    put(257, "ustar\u000000")
    if (prefix.isNotEmpty()) put(345, prefix)
    for (i in 148 until 156) h[i] = ' '.code.toByte()
    put(148, "%06o\u0000 ".format(h.sumOf { it.toInt() and 0xFF }))
    out.write(h)
    out.write(data)
    val pad = (512 - data.size % 512) % 512
    if (pad > 0) out.write(ByteArray(pad))
    return out.toByteArray()
}

private fun buildTarGzWithHeaders(vararg blocks: ByteArray): ByteArray {
    val out = ByteArrayOutputStream()
    GZIPOutputStream(out).use { gz ->
        for (b in blocks) gz.write(b)
        gz.write(ByteArray(1024))
    }
    return out.toByteArray()
}

private fun syntheticAssetRefOar(sculptId: String, soundId: String, includeAssets: Boolean): ByteArray {
    val tar = OarImporter.TarWriter()
    tar.add(
        "archive.xml",
        "<archive major_version=\"0\" minor_version=\"8\"><creation_info><datetime>1700000000</datetime><id>x</id></creation_info><region_info><is_megaregion>false</is_megaregion></region_info></archive>".toByteArray(),
    )
    fun groupXml(name: String, uuid: String, sculptTag: String, soundTag: String) =
        "<?xml version=\"1.0\"?><SceneObjectGroup><RootPart><SceneObjectPart>" +
            "<UUID><Guid>$uuid</Guid></UUID><Name>$name</Name>" +
            "<GroupPosition><X>128.0</X><Y>128.0</Y><Z>25.0</Z></GroupPosition>" +
            "<OffsetPosition><X>128.0</X><Y>128.0</Y><Z>25.0</Z></OffsetPosition>" +
            "<RotationOffset><X>0</X><Y>0</Y><Z>0</Z><W>1</W></RotationOffset>" +
            "<LinkNum>0</LinkNum><Shape><ProfileCurve>1</ProfileCurve><PathCurve>16</PathCurve>" +
            "$sculptTag<SculptType>0</SculptType></Shape>" +
            "<Scale><X>2</X><Y>2</Y><Z>2</Z></Scale>$soundTag</SceneObjectPart>" +
            "</RootPart><OtherParts /></SceneObjectGroup>"

    val id1 = UUID.randomUUID().toString()
    val id2 = UUID.randomUUID().toString()
    val id3 = UUID.randomUUID().toString()
    val id4 = UUID.randomUUID().toString()
    tar.add(
        "objects/BothNonZero__$id1.xml",
        groupXml("BothNonZero", id1, "<SculptTexture><Guid>$sculptId</Guid></SculptTexture>", "<SoundID><Guid>$soundId</Guid></SoundID>").toByteArray(),
    )
    tar.add(
        "objects/DupNonZero__$id2.xml",
        groupXml("DupNonZero", id2, "<SculptTexture><Guid>$sculptId</Guid></SculptTexture>", "<SoundID><Guid>$sculptId</Guid></SoundID>").toByteArray(),
    )
    tar.add(
        "objects/ZeroBoth__$id3.xml",
        groupXml("ZeroBoth", id3, "<SculptTexture><Guid>${WorldValidator.ZERO_UUID}</Guid></SculptTexture>", "<SoundID><Guid>${WorldValidator.ZERO_UUID}</Guid></SoundID>").toByteArray(),
    )
    tar.add(
        "objects/EmptyBoth__$id4.xml",
        groupXml("EmptyBoth", id4, "<SculptTexture></SculptTexture>", "").toByteArray(),
    )
    if (includeAssets) {
        tar.add("assets/${sculptId}_texture.jp2", byteArrayOf(1, 2, 3))
        tar.add("assets/${soundId}_sound.ogg", byteArrayOf(4, 5, 6))
    }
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

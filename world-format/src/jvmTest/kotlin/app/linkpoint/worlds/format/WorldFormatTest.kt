package app.linkpoint.worlds.format

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.util.Base64
import java.util.UUID
import java.util.zip.GZIPInputStream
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

    // Older v1 world.json and scene.json without new optional fields deserialize cleanly with defaults.
    val legacyManifest = WorldManifest.fromJson(
        Json.parse("""{"format":1,"id":"legacy-1","kind":"classic","title":"Legacy","classic":{"regionSize":[256,256],"waterHeight":20}}"""),
    )
    check(
        "legacy v1 manifest defaults",
        legacyManifest.format == 1 &&
            legacyManifest.assetSuffixes.isEmpty() &&
            legacyManifest.classic?.terrainTextures == null &&
            legacyManifest.classic?.regionSettings == null &&
            legacyManifest.classic?.estateSettings == null,
    )
    val legacyScene = WorldScene.fromJson(
        Json.parse("""{"objects":[{"id":"o1","name":"Box","position":[1,2,3]}],"parcels":[{"id":"p1","name":"Main"}]}"""),
    )
    check(
        "legacy v1 scene defaults",
        legacyScene.objects.single().taskInventory.isEmpty() &&
            legacyScene.parcels.single().let { it.ownerId.isEmpty() && it.mediaUrl.isEmpty() && it.musicUrl.isEmpty() && it.bitmap.isEmpty() },
    )
    val minimalJson = classic.toJson().render()
    check(
        "minimal manifest omits empty optional fields",
        !minimalJson.contains("terrainTextures") &&
            !minimalJson.contains("regionSettings") &&
            !minimalJson.contains("estateSettings") &&
            !minimalJson.contains("assetSuffixes"),
    )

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

    // Validator checks terrainTextures and taskInventory asset references.
    val missingTerrainTex = UUID.randomUUID().toString()
    val missingScriptAsset = UUID.randomUUID().toString()
    val missingRefsPkg = LpWorldPackage(
        classic.copy(
            classic = classic.classic!!.copy(
                terrainTextures = TerrainTextures(textures = listOf(missingTerrainTex, WorldValidator.ZERO_UUID)),
            ),
        ),
        WorldScene(
            listOf(
                WorldObject(
                    "scripted",
                    "Scripted Box",
                    listOf(128.0, 128.0, 25.0),
                    taskInventory = listOf(
                        TaskInventoryItem(
                            itemId = UUID.randomUUID().toString(),
                            assetId = missingScriptAsset,
                            name = "door.lsl",
                        ),
                    ),
                ),
            ),
        ),
        mapOf("map.png" to byteArrayOf(1)),
    )
    val missingRefsReport = missingRefsPkg.validate()
    check(
        "validator: missing terrain texture flagged",
        missingRefsReport.errors.any { it.code == "asset-ref" && it.message.contains(missingTerrainTex) },
        missingRefsReport.render(),
    )
    check(
        "validator: missing task inventory asset flagged",
        missingRefsReport.errors.any { it.code == "asset-ref" && it.message.contains(missingScriptAsset) },
        missingRefsReport.render(),
    )
    val externalizedRefsPkg = LpWorldPackage(
        missingRefsPkg.manifest.copy(externalAssets = listOf(missingTerrainTex, missingScriptAsset)),
        missingRefsPkg.scene,
        missingRefsPkg.entries,
    )
    check(
        "validator: externalAssets resolves terrain texture and task inventory refs",
        externalizedRefsPkg.validate().errors.none { it.code == "asset-ref" },
        externalizedRefsPkg.validate().render(),
    )

    // 4. Expanded synthetic .oar import -> .lpworld round-trip -> validate -> export -> re-import.
    val terrainTexIds = List(4) { UUID.randomUUID().toString() }
    val scriptAssetId = UUID.randomUUID().toString()
    val meshAssetId = UUID.randomUUID().toString()
    val ownerUuid = UUID.randomUUID().toString()
    val managerUuid = UUID.randomUUID().toString()
    val oarBytes = syntheticOar(texId, terrainTexIds, scriptAssetId, meshAssetId, ownerUuid, managerUuid)
    val imported = OarImporter.importOar(oarBytes, title = "Synthetic OAR", id = "oar-1")
    check("oar import: 3 objects (root+child+sign)", imported.pkg.scene.objects.size == 3, "${imported.pkg.scene.objects.map { it.name }}")
    check("oar import: child parented to root", imported.pkg.scene.objects.any { it.name == "Child" && it.parentId.isNotEmpty() })
    check("oar import: terrain carried", imported.pkg.entries.containsKey("terrain/heightmap.r32"))
    check("oar import: asset carried under assets/<uuid>", imported.pkg.assetIds().containsAll(listOf(texId, scriptAssetId, meshAssetId) + terrainTexIds))
    check(
        "oar import: asset suffixes preserved",
        imported.pkg.manifest.assetSuffixes[texId] == "_texture.jp2" &&
            imported.pkg.manifest.assetSuffixes[scriptAssetId] == "_lsltext.lsl" &&
            imported.pkg.manifest.assetSuffixes[meshAssetId] == "_mesh.llmesh",
        "${imported.pkg.manifest.assetSuffixes}",
    )
    val impClassic = imported.pkg.manifest.classic!!
    check("oar import: waterHeight populated", impClassic.waterHeight == 23.5, "${impClassic.waterHeight}")
    check("oar import: environment populated", impClassic.environment == "eep:coastal-sunset", impClassic.environment)
    check(
        "oar import: terrainTextures populated",
        impClassic.terrainTextures?.textures == terrainTexIds &&
            impClassic.terrainTextures?.elevationLow == listOf(11.0, 12.0, 13.0, 14.0) &&
            impClassic.terrainTextures?.elevationHigh == listOf(61.0, 62.0, 63.0, 64.0),
        "${impClassic.terrainTextures}",
    )
    check(
        "oar import: regionSettings populated",
        impClassic.regionSettings?.allowDamage == true &&
            impClassic.regionSettings?.blockFly == true &&
            impClassic.regionSettings?.agentLimit == 50 &&
            impClassic.regionSettings?.terrainRaiseLimit == 80.0 &&
            impClassic.regionSettings?.sunPosition == 14.5,
        "${impClassic.regionSettings}",
    )
    check(
        "oar import: estateSettings populated",
        impClassic.estateSettings?.estateName == "Harbor Estate" &&
            impClassic.estateSettings?.estateOwner == ownerUuid &&
            impClassic.estateSettings?.allowVoice == false &&
            impClassic.estateSettings?.estateManagers == listOf(managerUuid),
        "${impClassic.estateSettings}",
    )
    val impParcel = imported.pkg.scene.parcels.singleOrNull()
    check(
        "oar import: parcel metadata carried",
        impParcel != null &&
            impParcel.name == "Media parcel" &&
            impParcel.ownerId == ownerUuid &&
            impParcel.mediaUrl == "http://example.invalid/clip.mp4" &&
            impParcel.musicUrl == "http://example.invalid/stream.ogg" &&
            impParcel.bitmap == "AAAA////",
        "$impParcel",
    )
    val impSign = imported.pkg.scene.objects.first { it.name == "Sign" }
    val impScript = impSign.taskInventory.singleOrNull()
    check(
        "oar import: taskInventory carried",
        impScript != null &&
            impScript.assetId == scriptAssetId &&
            impScript.name == "greet.lsl" &&
            impScript.type == 10 &&
            impScript.invType == 10 &&
            impScript.basePermissions == 2147483647L,
        "$impScript",
    )
    check(
        "oar import: loss report names only genuinely unmapped tags",
        imported.loss.entries.size == 3 &&
            imported.loss.entries.any { it.contains("CustomModule") } &&
            imported.loss.entries.any { it.contains("EstateBans") } &&
            imported.loss.entries.any { it.contains("SalePrice") } &&
            imported.loss.entries.none { it.contains("MediaURL") || it.contains("TaskInventory") },
        imported.loss.render(),
    )
    val importReport = imported.pkg.validate()
    check("oar import validates (errors)", importReport.ok, importReport.render())

    // .lpworld binary round-trip preserves all new metadata fields.
    val lpRoundTrip = LpWorldPackage.fromBytes(imported.pkg.toBytes())
    check("lpworld round-trip preserves extended manifest", lpRoundTrip.manifest == imported.pkg.manifest)
    check("lpworld round-trip preserves extended scene", lpRoundTrip.scene == imported.pkg.scene)

    // Export back to .oar and inspect tar entries + zero loss.
    val (exported, exportLoss) = OarImporter.exportOar(lpRoundTrip)
    check("oar export: zero loss when all suffixes present", exportLoss.entries.isEmpty(), exportLoss.render())
    val exportedPaths = OarImporter.readTarGz(exported).map { it.first }.toSet()
    check("oar export: includes settings/region.xml", "settings/region.xml" in exportedPaths, "$exportedPaths")
    check("oar export: includes estates/estate_settings.xml", "estates/estate_settings.xml" in exportedPaths, "$exportedPaths")
    check(
        "oar export: restores original asset suffixes",
        "assets/${texId}_texture.jp2" in exportedPaths &&
            "assets/${scriptAssetId}_lsltext.lsl" in exportedPaths &&
            "assets/${meshAssetId}_mesh.llmesh" in exportedPaths,
        "$exportedPaths",
    )

    val reimported = OarImporter.importOar(exported, title = "Synthetic OAR", id = "oar-1")
    check("oar round-trip: zero loss on re-import", reimported.loss.entries.isEmpty(), reimported.loss.render())
    check("oar round-trip: object count preserved", reimported.pkg.scene.objects.size == 3)
    val signRot = listOf(0.5, -0.5, 0.5, 0.5)
    check(
        "oar round-trip: names/positions/rotations/scales/taskInventory preserved",
        reimported.pkg.scene.objects.map { it.name }.toSet() == setOf("Root Box", "Child", "Sign") &&
            reimported.pkg.scene.objects.first { it.name == "Sign" }.text == "hello" &&
            reimported.pkg.scene.objects.first { it.name == "Sign" }.rotation == signRot &&
            reimported.pkg.scene.objects.first { it.name == "Sign" }.taskInventory == impSign.taskInventory &&
            reimported.pkg.scene.objects.first { it.name == "Child" }.position == listOf(0.0, 0.0, 1.5) &&
            reimported.pkg.scene.objects.first { it.name == "Root Box" }.scale == listOf(2.0, 2.0, 2.0),
        "${reimported.pkg.scene.objects}",
    )
    check("oar round-trip: classic spec preserved", reimported.pkg.manifest.classic == imported.pkg.manifest.classic, "${reimported.pkg.manifest.classic}")
    check("oar round-trip: parcels preserved", reimported.pkg.scene.parcels == imported.pkg.scene.parcels, "${reimported.pkg.scene.parcels}")
    check("oar round-trip: assetSuffixes preserved", reimported.pkg.manifest.assetSuffixes == imported.pkg.manifest.assetSuffixes)
    check("oar round-trip validates", reimported.pkg.validate().ok, reimported.pkg.validate().render())

    // Export falls back to _asset.bin with explicit loss only when suffix is missing.
    val unsuffixedId = UUID.randomUUID().toString()
    val unsuffixedPkg = LpWorldPackage(
        classic,
        WorldScene(),
        mapOf("assets/$unsuffixedId" to byteArrayOf(4, 5, 6)),
    )
    val (unsuffixedOar, unsuffixedLoss) = OarImporter.exportOar(unsuffixedPkg)
    val unsuffixedPaths = OarImporter.readTarGz(unsuffixedOar).map { it.first }.toSet()
    check(
        "oar export: missing suffix falls back to _asset.bin with loss entry",
        "assets/${unsuffixedId}_asset.bin" in unsuffixedPaths &&
            unsuffixedLoss.entries.any { it.contains("${unsuffixedId}_asset.bin") },
        unsuffixedLoss.render(),
    )

    // 5. Realistic OpenSim 0.8 multi-parcel .oar fixture round-trip with zero unexpected loss.
    val realOar = openSim08Fixture()
    val realImported = OarImporter.importOar(realOar, title = "Harbor Sanctuary", id = "harbor-1")
    check("opensim 0.8 fixture: zero unexpected loss on import", realImported.loss.entries.isEmpty(), realImported.loss.render())
    check("opensim 0.8 fixture: 2 parcels imported", realImported.pkg.scene.parcels.size == 2)
    check("opensim 0.8 fixture: validates cleanly", realImported.pkg.validate().ok, realImported.pkg.validate().render())
    val (realExported, realExportLoss) = OarImporter.exportOar(realImported.pkg)
    check("opensim 0.8 fixture: zero loss on export", realExportLoss.entries.isEmpty(), realExportLoss.render())
    val realReimported = OarImporter.importOar(realExported, title = "Harbor Sanctuary", id = "harbor-1")
    check("opensim 0.8 fixture: zero loss on re-import", realReimported.loss.entries.isEmpty(), realReimported.loss.render())
    check("opensim 0.8 fixture: full metadata round-trip", realReimported.pkg.manifest.classic == realImported.pkg.manifest.classic)
    check("opensim 0.8 fixture: full parcel round-trip", realReimported.pkg.scene.parcels == realImported.pkg.scene.parcels)
    check("opensim 0.8 fixture: full scene round-trip", realReimported.pkg.scene.objects == realImported.pkg.scene.objects)

    // 6. Finite numeric and vector length guards (NaN / Infinity / wrong lengths).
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

    // 7. Linkset hierarchy: self-parenting, 2-node cycle, 3-node cycle, grandchild (depth > 1), > 255 parts.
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

    // 8. Manifold per-asset byte limit (50 MiB).
    check(
        "validator: manifold asset >= 50 MiB rejected",
        "asset-size" in manifoldErrors(manifold, mapOf("assets/huge.glb" to ViewerLimits.MAX_ASSET_BYTES)),
    )
    check(
        "validator: manifold asset < 50 MiB accepted",
        "asset-size" !in manifoldErrors(manifold, mapOf("assets/ok.glb" to ViewerLimits.MAX_ASSET_BYTES - 1)),
    )

    // 9. TextureEntry binary decoder, OAR extraction, direct validator check, and prim face counts.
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

    // 10. Coverage status: null geometry counts on non-primitive + binary-only unverified checks.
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

    // 11. OAR XML coordinate fallback behavior for missing tags and malformed axis values.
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

    // 6. Unsigned 64-bit seed helper + sealed Destination round-trips.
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

    // 7. Platform-tier classification (FLIP_PHONE, PHONE, DESKTOP) + plain-language validator feedback.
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

    // 8. Structured OAR LossReport covering parcel fields, settings, missing terrain, and task inventory.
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
            lossUserRendered.contains("scripts and stored contents"),
        lossUserRendered,
    )
    check(
        "oar structured loss: compatibility entries list matches diagnostic items",
        lossyImported.loss.entries.size == lossyImported.loss.items.size &&
            lossyImported.loss.entries.any { it.contains("SalePrice") } &&
            lossyImported.loss.entries.any { it.contains("TaskInventory") },
    )

    // 9. Shared field asset ref extraction (sculptTexture / soundId) in helper, validation, and OAR import.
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

    // 10. Malformed tar entry sizes in .oar fail fast with IllegalArgumentException (no infinite loop).
    fun checkInvalidOar(label: String, bytes: ByteArray) {
        val startMs = System.currentTimeMillis()
        val thrown = try {
            OarImporter.importOar(bytes, title = "test-world", id = "00000000-0000-0000-0000-000000000001")
            null
        } catch (e: Throwable) {
            e
        }
        val elapsedMs = System.currentTimeMillis() - startMs
        check(
            "oar rejects $label (${elapsedMs}ms)",
            thrown is IllegalArgumentException && elapsedMs < 2000L,
            "thrown=${thrown?.javaClass?.simpleName}: ${thrown?.message}, elapsed=${elapsedMs}ms",
        )
    }

    checkInvalidOar("negative octal size (-2000)", customTarGz(name = "dir/", type = '5', sizeField = "-2000"))
    checkInvalidOar("overflowing unsigned octal size (37777776000)", customTarGz(name = "dir/", type = '5', sizeField = "37777776000"))
    checkInvalidOar("Int.MAX_VALUE octal size (17777777777)", customTarGz(name = "big.bin", type = '0', sizeField = "17777777777"))
    checkInvalidOar("non-octal size field (00000000089)", customTarGz(name = "bad.bin", type = '0', sizeField = "00000000089"))
    checkInvalidOar(
        "truncated entry data past tar.size",
        customTarGz(name = "trunc.bin", type = '0', sizeField = "%011o".format(1024), data = ByteArray(10), eofBlocks = false),
    )

    // Empty size field on directory header advances by 512 bytes and allows following entries to import.
    val dirThenFile = run {
        val out = ByteArrayOutputStream()
        out.write(rawTarHeader(name = "objects/", type = '5', sizeField = ""))
        val content = "<archive major_version=\"0\" minor_version=\"8\"/>".toByteArray()
        out.write(rawTarHeader(name = "archive.xml", type = '0', sizeField = "%011o".format(content.size)))
        out.write(content)
        out.write(ByteArray((512 - content.size % 512) % 512))
        out.write(ByteArray(1024))
        val gz = ByteArrayOutputStream()
        GZIPOutputStream(gz).use { it.write(out.toByteArray()) }
        gz.toByteArray()
    }
    val dirEntries = OarImporter.readTarGz(dirThenFile)
    check(
        "oar empty size on directory advances to next entry",
        dirEntries.size == 1 && dirEntries[0].first == "archive.xml",
        "${dirEntries.map { it.first }}",
    )

    // 11. Ustar header bounds regression tests.
    fun expectIllegalArg(label: String, block: () -> Unit) {
        val ok = try {
            block()
            false
        } catch (_: IllegalArgumentException) {
            true
        } catch (t: Throwable) {
            check(label, false, "expected IllegalArgumentException, got ${t::class.simpleName}: ${t.message}")
            return
        }
        check(label, ok, "expected IllegalArgumentException")
    }

    fun inspectTarHeaders(oarGz: ByteArray): List<ByteArray> {
        val raw = GZIPInputStream(ByteArrayInputStream(oarGz)).readBytes()
        val headers = mutableListOf<ByteArray>()
        var off = 0
        while (off + 512 <= raw.size) {
            val h = raw.copyOfRange(off, off + 512)
            if (h.all { it == 0.toByte() }) break
            headers += h
            val sizeText = h.copyOfRange(124, 136).decodeToString().trimEnd('\u0000').trim()
            val size = sizeText.toLongOrNull(8)?.toInt() ?: 0
            off += 512 + ((size + 511) / 512) * 512
        }
        return headers
    }

    // 11a. 520-char object name: must not throw ArrayIndexOutOfBoundsException and must round-trip full name.
    val longName520 = "A".repeat(520)
    val pkg520 = LpWorldPackage.fromBytes(
        LpWorldPackage(
            classic,
            WorldScene(listOf(WorldObject(UUID.randomUUID().toString(), longName520, listOf(128.0, 128.0, 25.0)))),
        ).toBytes(),
    )
    val (oar520, _) = OarImporter.exportOar(pkg520)
    val reimport520 = OarImporter.importOar(oar520, title = "Long520", id = "long-520")
    check(
        "oar export/import: 520-char object name round-trips without overflow",
        reimport520.pkg.scene.objects.singleOrNull()?.name == longName520,
        "got len=${reimport520.pkg.scene.objects.singleOrNull()?.name?.length}",
    )

    // 11b. 359-char object name containing SMUGGLED_PREFIX_MARKER: no overwritten linkname/prefix, intact round-trip.
    val marker = "SMUGGLED_PREFIX_MARKER"
    val smuggledName = "B".repeat(337) + marker
    val pkg359 = LpWorldPackage.fromBytes(
        LpWorldPackage(
            classic,
            WorldScene(listOf(WorldObject(UUID.randomUUID().toString(), smuggledName, listOf(128.0, 128.0, 25.0)))),
        ).toBytes(),
    )
    val (oar359, _) = OarImporter.exportOar(pkg359)
    val headers359 = inspectTarHeaders(oar359)
    check("oar export: 359-char tar headers present", headers359.size >= 2, "headers=${headers359.size}")
    check(
        "oar export: 359-char name does not overwrite ustar linkname[157..256]",
        headers359.all { h -> h.copyOfRange(157, 257).all { it == 0.toByte() } },
    )
    check(
        "oar export: 359-char name does not smuggle marker into ustar prefix[345..499]",
        headers359.all { h ->
            val prefixBytes = h.copyOfRange(345, 500)
            prefixBytes.all { it == 0.toByte() } && !prefixBytes.decodeToString().contains(marker)
        },
    )
    check(
        "oar export: ustar magic intact on all headers",
        headers359.all { h -> h.copyOfRange(257, 265).decodeToString() == "ustar\u000000" },
    )
    val reimport359 = OarImporter.importOar(oar359, title = "Smuggle359", id = "smuggle-359")
    check(
        "oar export/import: 359-char object name with marker round-trips intact",
        reimport359.pkg.scene.objects.singleOrNull()?.name == smuggledName,
    )

    // 11c. TarWriter direct ustar bounds, UTF-8 byte counting, prefix/name split, and control-char rejection.
    expectIllegalArg("tar writer: rejects multi-byte UTF-8 name > 100 bytes even if length <= 100") {
        OarImporter.TarWriter().add("\u00e9".repeat(60), byteArrayOf(1))
    }
    expectIllegalArg("tar writer: rejects unsplittable path > 256 UTF-8 bytes") {
        OarImporter.TarWriter().add("a/".repeat(130) + "x.xml", byteArrayOf(1))
    }
    expectIllegalArg("tar writer: rejects null byte in entry name") {
        OarImporter.TarWriter().add("objects/bad\u0000name.xml", byteArrayOf(1))
    }
    expectIllegalArg("tar writer: rejects control char in entry name") {
        OarImporter.TarWriter().add("objects/bad\nname.xml", byteArrayOf(1))
    }
    val splitPath = "dir/" + "p".repeat(80) + "/file_" + "x".repeat(40) + ".xml"
    val splitTar = OarImporter.TarWriter()
    splitTar.add(splitPath, "payload".toByteArray())
    val splitGz = ByteArrayOutputStream().also { out -> GZIPOutputStream(out).use { it.write(splitTar.finish()) } }.toByteArray()
    val splitEntries = OarImporter.readTarGz(splitGz)
    val splitHeaders = inspectTarHeaders(splitGz)
    check(
        "tar writer: splits >100-byte path across ustar prefix and name",
        splitEntries.singleOrNull()?.first == splitPath &&
            splitHeaders.single().copyOfRange(157, 257).all { it == 0.toByte() } &&
            splitHeaders.single().copyOfRange(345, 500).decodeToString().trimEnd('\u0000') == "dir/" + "p".repeat(80),
        "got=${splitEntries.singleOrNull()?.first}",
    )

    // 11d. exportOar caller ID validation (path separators and oversized IDs).
    expectIllegalArg("exportOar: rejects object id with path separator") {
        OarImporter.exportOar(LpWorldPackage(classic, WorldScene(listOf(WorldObject("bad/id", "Obj", listOf(1.0, 1.0, 1.0))))))
    }
    expectIllegalArg("exportOar: rejects oversized object id") {
        OarImporter.exportOar(LpWorldPackage(classic, WorldScene(listOf(WorldObject("o".repeat(95), "Obj", listOf(1.0, 1.0, 1.0))))))
    }
    expectIllegalArg("exportOar: rejects asset id with path separator") {
        OarImporter.exportOar(LpWorldPackage(classic, WorldScene(), mapOf("assets/nested/id" to byteArrayOf(1))))
    }
    expectIllegalArg("exportOar: rejects oversized asset id") {
        OarImporter.exportOar(LpWorldPackage(classic, WorldScene(), mapOf("assets/${"a".repeat(90)}" to byteArrayOf(1))))
    }
    expectIllegalArg("exportOar: rejects parcel id with path separator") {
        OarImporter.exportOar(LpWorldPackage(classic, WorldScene(parcels = listOf(Parcel("../escape", "P")))))
    }
    expectIllegalArg("exportOar: rejects oversized parcel id") {
        OarImporter.exportOar(LpWorldPackage(classic, WorldScene(parcels = listOf(Parcel("p".repeat(95), "P")))))
    }

    // 12. OarImporter linear XML scanning and limits regressions.
    fun singleFileOar(entryPath: String, content: ByteArray): ByteArray {
        val tar = OarImporter.TarWriter()
        tar.add(entryPath, content)
        val out = ByteArrayOutputStream()
        GZIPOutputStream(out).use { it.write(tar.finish()) }
        return out.toByteArray()
    }

    // 12a. Leading orphan </Part> tags must not cause duplicate object amplification or quadratic copying.
    val orphanCloseXml = "<SceneObjectGroup><OtherParts>" +
        "</Part>".repeat(5000) +
        "<Part><Name>x</Name></Part></OtherParts></SceneObjectGroup>"
    val orphanStartNs = System.nanoTime()
    val orphanRes = OarImporter.importOar(singleFileOar("objects/a.xml", orphanCloseXml.toByteArray()), "test", "orphan-1")
    val orphanMs = (System.nanoTime() - orphanStartNs) / 1_000_000L
    check(
        "oar import: orphan </Part> tags do not amplify objects",
        orphanRes.pkg.scene.objects.size == 1 && orphanRes.pkg.scene.objects.single().name == "x",
        "size=${orphanRes.pkg.scene.objects.size}, names=${orphanRes.pkg.scene.objects.map { it.name }}",
    )
    check("oar import: orphan </Part> scan completes fast (< 200ms)", orphanMs < 200, "took ${orphanMs}ms")

    // 12b. Thousands of unclosed <Name> tags must not trigger regex backtracking.
    val unclosedLandOar = singleFileOar("landdata/a.xml", "<Name>".repeat(9000).toByteArray())
    // Warm up once, then measure.
    OarImporter.importOar(unclosedLandOar, "warmup", "n2-warm")
    val unclosedStartNs = System.nanoTime()
    val unclosedRes = OarImporter.importOar(unclosedLandOar, "n2", "n2-1")
    val unclosedMs = (System.nanoTime() - unclosedStartNs) / 1_000_000L
    check("oar import: 9000 unclosed <Name> tags parsed cleanly", unclosedRes.pkg.scene.parcels.size == 1)
    check("oar import: 9000 unclosed <Name> tags linear time (< 50ms)", unclosedMs < 50, "took ${unclosedMs}ms")

    // 12c. Malformed unclosed <Part> tag terminates cleanly without error.
    val unclosedPartXml = "<SceneObjectGroup><RootPart><Name>Root</Name></RootPart><OtherParts><Part><Name>Unclosed</Name></OtherParts></SceneObjectGroup>"
    val unclosedPartRes = OarImporter.importOar(singleFileOar("objects/unclosed.xml", unclosedPartXml.toByteArray()), "unclosed", "u-1")
    check("oar import: unclosed <Part> ignored safely", unclosedPartRes.pkg.scene.objects.size == 1)

    // 12d. Valid linkset at ViewerLimits.MAX_LINKED_PARTS (255 = 1 root + 254 children) succeeds.
    val maxPartsXml = buildString {
        append("<SceneObjectGroup><RootPart><Name>Root</Name></RootPart><OtherParts>")
        repeat(ViewerLimits.MAX_LINKED_PARTS - 1) { i -> append("<Part><Name>Child$i</Name></Part>") }
        append("</OtherParts></SceneObjectGroup>")
    }
    val maxPartsRes = OarImporter.importOar(singleFileOar("objects/max.xml", maxPartsXml.toByteArray()), "max", "m-1")
    check(
        "oar import: linkset at MAX_LINKED_PARTS (255) succeeds",
        maxPartsRes.pkg.scene.objects.size == ViewerLimits.MAX_LINKED_PARTS,
        "size=${maxPartsRes.pkg.scene.objects.size}",
    )

    // 12e. Linkset exceeding MAX_PARTS_PER_GROUP (256 parts) is rejected with IllegalArgumentException.
    val tooManyPartsXml = buildString {
        append("<SceneObjectGroup><RootPart><Name>Root</Name></RootPart><OtherParts>")
        repeat(ViewerLimits.MAX_LINKED_PARTS) { i -> append("<Part><Name>Child$i</Name></Part>") }
        append("</OtherParts></SceneObjectGroup>")
    }
    val tooManyPartsRejected = try {
        OarImporter.importOar(singleFileOar("objects/too_many.xml", tooManyPartsXml.toByteArray()), "too-many", "tm-1")
        false
    } catch (_: IllegalArgumentException) {
        true
    }
    check("oar import: linkset exceeding MAX_PARTS_PER_GROUP throws IllegalArgumentException", tooManyPartsRejected)

    // 12f. Oversized XML entry (> MAX_XML_ENTRY_BYTES) is rejected with IllegalArgumentException.
    val oversizedXmlBytes = ByteArray(OarImporter.MAX_XML_ENTRY_BYTES + 1) { ' '.code.toByte() }
    val oversizedRejected = try {
        OarImporter.importOar(singleFileOar("objects/huge.xml", oversizedXmlBytes), "huge", "h-1")
        false
    } catch (_: IllegalArgumentException) {
        true
    }
    check("oar import: oversized XML entry throws IllegalArgumentException", oversizedRejected)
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
            "<TaskInventory><TaskInventoryItem><Name>greeter.lsl</Name></TaskInventoryItem><CustomScriptState>raw</CustomScriptState></TaskInventory>" +
            "</SceneObjectPart></RootPart><OtherParts /></SceneObjectGroup>").toByteArray(),
    )
    tar.add(
        "landdata/${UUID.randomUUID()}.xml",
        ("<?xml version=\"1.0\"?><LandData><GlobalID>${UUID.randomUUID()}</GlobalID><Name>Plaza</Name>" +
            "<MediaURL>https://example.invalid/stream.mp4</MediaURL><SalePrice>500</SalePrice></LandData>").toByteArray(),
    )
    tar.add("estates/estate.xml", "<EstateSettings><EstateBans><Guid>11111111-1111-1111-1111-111111111111</Guid></EstateBans></EstateSettings>".toByteArray())
    val out = ByteArrayOutputStream()
    GZIPOutputStream(out).use { it.write(tar.finish()) }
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

private fun rawTarHeader(name: String, type: Char, sizeField: String): ByteArray {
    val h = ByteArray(512)
    fun put(off: Int, s: String) { s.toByteArray().copyInto(h, off) }
    put(0, name)
    put(100, "0000755\u0000")
    put(108, "0000000\u0000")
    put(116, "0000000\u0000")
    put(124, sizeField)
    put(136, "00000000000\u0000")
    h[156] = type.code.toByte()
    put(257, "ustar\u000000")
    for (i in 148 until 156) h[i] = ' '.code.toByte()
    put(148, "%06o\u0000 ".format(h.sumOf { it.toInt() and 0xFF }))
    return h
}

private fun customTarGz(
    name: String,
    type: Char,
    sizeField: String,
    data: ByteArray = ByteArray(0),
    eofBlocks: Boolean = true,
): ByteArray {
    val raw = ByteArrayOutputStream()
    raw.write(rawTarHeader(name, type, sizeField))
    if (data.isNotEmpty()) raw.write(data)
    if (eofBlocks) raw.write(ByteArray(1024))
    val gz = ByteArrayOutputStream()
    GZIPOutputStream(gz).use { it.write(raw.toByteArray()) }
    return gz.toByteArray()
}
/** A small but structurally real .oar, built in-test (no downloads). */
private fun syntheticOar(
    texId: String,
    terrainTexIds: List<String>,
    scriptAssetId: String,
    meshAssetId: String,
    ownerUuid: String,
    managerUuid: String,
): ByteArray {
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
    val scriptItemId = UUID.randomUUID().toString()
    val taskInvXml = "<TaskInventory><TaskInventoryItem>" +
        "<AssetID><Guid>$scriptAssetId</Guid></AssetID>" +
        "<BasePermissions>2147483647</BasePermissions>" +
        "<CreationDate>1700000000</CreationDate>" +
        "<CreatorID><Guid>$ownerUuid</Guid></CreatorID>" +
        "<Description>Greets visitors</Description>" +
        "<EveryonePermissions>0</EveryonePermissions>" +
        "<Flags>0</Flags>" +
        "<GroupPermissions>0</GroupPermissions>" +
        "<InvType>10</InvType>" +
        "<ItemID><Guid>$scriptItemId</Guid></ItemID>" +
        "<Name>greet.lsl</Name>" +
        "<NextPermissions>532480</NextPermissions>" +
        "<OwnerID><Guid>$ownerUuid</Guid></OwnerID>" +
        "<CurrentPermissions>2147483647</CurrentPermissions>" +
        "<Type>10</Type>" +
        "</TaskInventoryItem></TaskInventory>"
    tar.add(
        "objects/Root_Box_128-128-25__$rootId.xml",
        ("<?xml version=\"1.0\"?><SceneObjectGroup><RootPart>" + part("Root Box", rootId, 128.0, 128.0, 25.0, 1) +
            "</RootPart><OtherParts><Part>" + part("Child", childId, 0.0, 0.0, 1.5, 2) + "</Part></OtherParts></SceneObjectGroup>").toByteArray(),
    )
    tar.add(
        "objects/Sign_130-128-25__$signId.xml",
        ("<?xml version=\"1.0\"?><SceneObjectGroup><RootPart>" +
            part("Sign", signId, 130.0, 128.0, 25.0, 0, "<Text>hello</Text>$taskInvXml", listOf(0.5, -0.5, 0.5, 0.5)) +
            "</RootPart><OtherParts /></SceneObjectGroup>").toByteArray(),
    )
    tar.add("assets/${texId}_texture.jp2", byteArrayOf(7, 7, 7))
    tar.add("assets/${scriptAssetId}_lsltext.lsl", "default { state_entry() { llSay(0, \"Hi\"); } }".toByteArray())
    tar.add("assets/${meshAssetId}_mesh.llmesh", byteArrayOf(1, 2, 3, 4))
    for (tId in terrainTexIds) {
        tar.add("assets/${tId}_texture.jp2", byteArrayOf(8, 8, 8))
    }
    tar.add("terrains/terrain.r32", OarImporter.heightmapBytes(FloatArray(256 * 256) { 21f }))
    tar.add(
        "landdata/${UUID.randomUUID()}.xml",
        ("<?xml version=\"1.0\"?><LandData><GlobalID>${UUID.randomUUID()}</GlobalID><Name>Media parcel</Name>" +
            "<Description>d</Description><OwnerID><Guid>$ownerUuid</Guid></OwnerID>" +
            "<MediaURL>http://example.invalid/clip.mp4</MediaURL>" +
            "<MusicURL>http://example.invalid/stream.ogg</MusicURL>" +
            "<Bitmap>AAAA////</Bitmap><SalePrice>500</SalePrice></LandData>").toByteArray(),
    )
    tar.add(
        "settings/region.xml",
        ("<?xml version=\"1.0\" encoding=\"utf-8\"?><RegionSettings>" +
            "<General><AllowDamage>True</AllowDamage><BlockFly>True</BlockFly><AgentLimit>50</AgentLimit></General>" +
            "<GroundTextures>" +
            "<Texture1>${terrainTexIds[0]}</Texture1><Texture2>${terrainTexIds[1]}</Texture2>" +
            "<Texture3>${terrainTexIds[2]}</Texture3><Texture4>${terrainTexIds[3]}</Texture4>" +
            "<ElevationLowSW>11</ElevationLowSW><ElevationLowNW>12</ElevationLowNW><ElevationLowSE>13</ElevationLowSE><ElevationLowNE>14</ElevationLowNE>" +
            "<ElevationHighSW>61</ElevationHighSW><ElevationHighNW>62</ElevationHighNW><ElevationHighSE>63</ElevationHighSE><ElevationHighNE>64</ElevationHighNE>" +
            "</GroundTextures>" +
            "<Terrain><WaterHeight>23.5</WaterHeight><TerrainRaiseLimit>80</TerrainRaiseLimit><SunPosition>14.5</SunPosition></Terrain>" +
            "<Environment>eep:coastal-sunset</Environment>" +
            "<CustomModule>experimental</CustomModule>" +
            "</RegionSettings>").toByteArray(),
    )
    tar.add(
        "estates/estate_settings.xml",
        ("<?xml version=\"1.0\" encoding=\"utf-8\"?><EstateSettings>" +
            "<EstateName>Harbor Estate</EstateName><EstateOwner>$ownerUuid</EstateOwner>" +
            "<AllowVoice>False</AllowVoice>" +
            "<EstateManagers><Guid>$managerUuid</Guid></EstateManagers>" +
            "<EstateBans><Guid>${UUID.randomUUID()}</Guid></EstateBans>" +
            "</EstateSettings>").toByteArray(),
    )
    val out = ByteArrayOutputStream()
    GZIPOutputStream(out).use { it.write(tar.finish()) }
    return out.toByteArray()
}

/** Realistic OpenSim 0.8 multi-parcel archive fixture with no unmapped extensions. */
private fun openSim08Fixture(): ByteArray {
    val tar = OarImporter.TarWriter()
    val ownerId = "aaaaaaaa-1111-4111-8111-111111111111"
    val terrainTex = listOf(
        "b8d3965a-ad78-bf43-699b-bff8eca6c975",
        "abb783e6-3e93-26c0-248a-247666855da3",
        "179cdbda-3f6e-5d47-5e1e-9d16e54b58f2",
        "beb169c7-11ea-fff2-efe5-0f24dc881df2",
    )
    val meshId = "cccccccc-2222-4222-8222-222222222222"
    val scriptId = "dddddddd-3333-4333-8333-333333333333"
    val envAssetId = "eeeeeeee-4444-4444-8444-444444444444"
    val pierRootId = "10000000-0000-4000-8000-000000000001"
    val lampItemId = "20000000-0000-4000-8000-000000000002"

    tar.add(
        "archive.xml",
        "<archive major_version=\"0\" minor_version=\"8\"><creation_info><datetime>1730000000</datetime><id>harbor-1</id></creation_info><region_info><is_megaregion>false</is_megaregion><size_x>256</size_x><size_y>256</size_y></region_info></archive>".toByteArray(),
    )
    tar.add(
        "settings/Harbor_Sanctuary.xml",
        ("<?xml version=\"1.0\" encoding=\"utf-8\"?><RegionSettings>" +
            "<General><AllowDamage>False</AllowDamage><AllowLandResell>True</AllowLandResell><AllowLandJoinDivide>True</AllowLandJoinDivide>" +
            "<BlockFly>False</BlockFly><BlockLandShowInSearch>False</BlockLandShowInSearch><BlockTerraform>True</BlockTerraform>" +
            "<DisableCollisions>False</DisableCollisions><DisablePhysics>False</DisablePhysics><DisableScripts>False</DisableScripts>" +
            "<MaturityRating>0</MaturityRating><RestrictPushing>True</RestrictPushing><AgentLimit>64</AgentLimit><ObjectBonus>1.5</ObjectBonus></General>" +
            "<GroundTextures><Texture1>${terrainTex[0]}</Texture1><Texture2>${terrainTex[1]}</Texture2><Texture3>${terrainTex[2]}</Texture3><Texture4>${terrainTex[3]}</Texture4>" +
            "<ElevationLowSW>10</ElevationLowSW><ElevationLowNW>10</ElevationLowNW><ElevationLowSE>10</ElevationLowSE><ElevationLowNE>10</ElevationLowNE>" +
            "<ElevationHighSW>60</ElevationHighSW><ElevationHighNW>60</ElevationHighNW><ElevationHighSE>60</ElevationHighSE><ElevationHighNE>60</ElevationHighNE></GroundTextures>" +
            "<Terrain><WaterHeight>20.5</WaterHeight><TerrainRaiseLimit>100</TerrainRaiseLimit><TerrainLowerLimit>-100</TerrainLowerLimit>" +
            "<UseEstateSun>True</UseEstateSun><FixedSun>False</FixedSun><SunPosition>0</SunPosition></Terrain>" +
            "<Environment>$envAssetId</Environment></RegionSettings>").toByteArray(),
    )
    tar.add(
        "estates/estate_settings.xml",
        ("<?xml version=\"1.0\" encoding=\"utf-8\"?><EstateSettings>" +
            "<EstateName>Sanctuary Estate</EstateName><EstateOwner>$ownerId</EstateOwner><ParentEstateID>1</ParentEstateID>" +
            "<PublicAccess>True</PublicAccess><AllowVoice>True</AllowVoice><AllowDirectTeleport>True</AllowDirectTeleport>" +
            "<AllowLandmark>True</AllowLandmark><AllowParcelChanges>False</AllowParcelChanges><AllowSetHome>True</AllowSetHome>" +
            "<AllowEnvironmentOverride>True</AllowEnvironmentOverride><EstateManagers /><EstateBans /></EstateSettings>").toByteArray(),
    )
    tar.add(
        "objects/Harbor_Lamp_128-128-24__$pierRootId.xml",
        ("<?xml version=\"1.0\" encoding=\"utf-8\"?><SceneObjectGroup><RootPart>" +
            "<SceneObjectPart xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\">" +
            "<UUID><Guid>$pierRootId</Guid></UUID><Name>Harbor Lamp</Name>" +
            "<GroupPosition><X>128</X><Y>128</Y><Z>24</Z></GroupPosition>" +
            "<OffsetPosition><X>128</X><Y>128</Y><Z>24</Z></OffsetPosition>" +
            "<RotationOffset><X>0</X><Y>0</Y><Z>0</Z><W>1</W></RotationOffset>" +
            "<LinkNum>1</LinkNum><Shape><ProfileCurve>1</ProfileCurve><PathCurve>16</PathCurve>" +
            "<SculptTexture><Guid>$meshId</Guid></SculptTexture><SculptType>5</SculptType></Shape>" +
            "<Scale><X>0.8</X><Y>0.8</Y><Z>3.2</Z></Scale>" +
            "<TaskInventory><TaskInventoryItem>" +
            "<AssetID><Guid>$scriptId</Guid></AssetID><ItemID><Guid>$lampItemId</Guid></ItemID>" +
            "<Name>lamp_flicker.lsl</Name><Description>Harbor lantern</Description>" +
            "<Type>10</Type><InvType>10</InvType><CreatorID><Guid>$ownerId</Guid></CreatorID>" +
            "<OwnerID><Guid>$ownerId</Guid></OwnerID><BasePermissions>2147483647</BasePermissions>" +
            "<CurrentPermissions>2147483647</CurrentPermissions><NextPermissions>532480</NextPermissions>" +
            "<CreationDate>1730000000</CreationDate></TaskInventoryItem></TaskInventory>" +
            "</SceneObjectPart></RootPart><OtherParts /></SceneObjectGroup>").toByteArray(),
    )
    tar.add("landdata/p-north.xml", ("<?xml version=\"1.0\" encoding=\"utf-8\"?><LandData><GlobalID>p-north</GlobalID><Name>North Pier</Name><Description>Public docks</Description><OwnerID><Guid>$ownerId</Guid></OwnerID><MediaURL>https://harbor.invalid/info</MediaURL><MusicURL>https://harbor.invalid/waves.ogg</MusicURL><Bitmap>////AAAA</Bitmap></LandData>").toByteArray())
    tar.add("landdata/p-south.xml", ("<?xml version=\"1.0\" encoding=\"utf-8\"?><LandData><GlobalID>p-south</GlobalID><Name>South Cove</Name><Description>Quiet bay</Description><OwnerID><Guid>$ownerId</Guid></OwnerID><Bitmap>AAAA////</Bitmap></LandData>").toByteArray())
    for (t in terrainTex) tar.add("assets/${t}_texture.jp2", byteArrayOf(1, 2))
    tar.add("assets/${meshId}_mesh.llmesh", byteArrayOf(3, 4))
    tar.add("assets/${scriptId}_lsltext.lsl", "default { state_entry() {} }".toByteArray())
    tar.add("assets/${envAssetId}_settings.llsd", "<llsd><map /></llsd>".toByteArray())
    tar.add("terrains/terrain.r32", OarImporter.heightmapBytes(FloatArray(256 * 256) { 22f }))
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

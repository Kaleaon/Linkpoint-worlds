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

    // 6. OAR XML coordinate fallback behavior for missing tags and malformed axis values.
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

    println("world-format tests: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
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

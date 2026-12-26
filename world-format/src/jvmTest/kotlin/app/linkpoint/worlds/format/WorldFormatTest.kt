package app.linkpoint.worlds.format

import org.w3c.dom.Document
import java.awt.image.BufferedImage
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.file.Files
import java.util.Base64
import java.util.Locale
import java.util.UUID
import java.util.concurrent.Callable
import java.util.concurrent.CyclicBarrier
import java.util.concurrent.Executors
import java.util.zip.GZIPInputStream
import java.util.zip.GZIPOutputStream
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream
import javax.imageio.ImageIO
import javax.xml.parsers.DocumentBuilderFactory

/**
 * Dependency-free test harness (no JUnit download): run via world-format/verify.sh.
 * Each check prints [ok]/[FAIL]; exit code is the verdict.
 */
private var passed = 0
private var failed = 0

private fun check(
    name: String,
    cond: Boolean,
    detail: String = "",
) {
    if (cond) {
        passed++
        println("[ok] $name")
    } else {
        failed++
        println("[FAIL] $name $detail")
    }
}

private fun checkThrows(
    name: String,
    expectedMsgPart: String? = null,
    block: () -> Unit,
) {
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

private fun checkThrowsIllegalArgument(
    name: String,
    block: () -> Unit,
) {
    checkThrows(name, block = block)
}

private fun checkThrowsIae(
    name: String,
    block: () -> Unit,
) = checkThrows(name, block = block)

private fun nestedArrayJson(depth: Int): String = "[".repeat(depth) + "]".repeat(depth)

private fun nestedObjectJson(depth: Int): String = "{\"a\":".repeat(depth - 1) + "{}" + "}".repeat(depth - 1)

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

private fun classicManifest() =
    WorldManifest(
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

    val manifold =
        WorldManifest(
            id = "m1",
            kind = WorldKind.MANIFOLD,
            title = "Planet",
            spawn = Spawn(listOf(0.0, 65.6, 0.0), listOf(1.0, 65.6, 0.0)),
            manifold = ManifoldSpec(ManifoldShape.SPHERE, seed = "18446744073709551615", radius = 64.0, ownerKey = "ed25519:xyz"),
        )
    val manifoldBack = WorldManifest.fromJson(Json.parse(manifold.toJson().render()))
    check("manifold manifest round-trip (max u64 seed)", manifoldBack == manifold, "$manifoldBack")

    // Unknown fields ignored (forward compatibility).
    val future =
        Json.parse(
            """{"format":1,"id":"x","kind":"classic","title":"T","futureField":{"a":1},"classic":{"regionSize":[256,256]}}""",
        )
    check("unknown manifest fields ignored", WorldManifest.fromJson(future).title == "T")

    // Older v1 world.json and scene.json without new optional fields deserialize cleanly with defaults.
    val legacyOarManifest =
        WorldManifest.fromJson(
            Json.parse(
                """{"format":1,"id":"legacy-1","kind":"classic","title":"Legacy","classic":{"regionSize":[256,256],"waterHeight":20}}""",
            ),
        )
    check(
        "legacy v1 manifest defaults",
        legacyOarManifest.format == 1 &&
            legacyOarManifest.assetSuffixes.isEmpty() &&
            legacyOarManifest.classic?.terrainTextures == null &&
            legacyOarManifest.classic?.regionSettings == null &&
            legacyOarManifest.classic?.estateSettings == null,
    )
    val legacyScene =
        WorldScene.fromJson(
            Json.parse("""{"objects":[{"id":"o1","name":"Box","position":[1,2,3]}],"parcels":[{"id":"p1","name":"Main"}]}"""),
        )
    check(
        "legacy v1 scene defaults",
        legacyScene.objects
            .single()
            .taskInventory
            .isEmpty() &&
            legacyScene.parcels.single().let {
                it.ownerId.isEmpty() && it.mediaUrl.isEmpty() && it.musicUrl.isEmpty() && it.bitmap.isEmpty()
            },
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
    val mixedStringsManifest =
        WorldManifest.fromJson(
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

    val malformedObj =
        WorldObject.fromJson(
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
    val scene =
        WorldScene(
            objects =
                listOf(
                    WorldObject(
                        "o1",
                        "Box",
                        listOf(128.0, 128.0, 25.0),
                        scale = listOf(2.0, 2.0, 2.0),
                        faces = 6,
                        maxJointWeightsPerVertex = 4,
                        assetRefs = listOf(texId),
                    ),
                    WorldObject("o2", "Child", listOf(0.0, 0.0, 1.5), linkNum = 2, parentId = "o1"),
                ),
            parcels = listOf(Parcel("p1", "Whole region")),
        )
    val pkg =
        LpWorldPackage(
            classic,
            scene,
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
    val goodSummary = goodReport.toSummary()
    val goodRendered = goodReport.renderUserFacing()
    check(
        "valid package validates clean (no errors, no warnings, unverified checks separate)",
        goodReport.ok &&
            goodReport.warnings.isEmpty() &&
            goodReport.unverifiedChecks.isNotEmpty() &&
            "texture-bounds" !in goodReport.unverifiedChecks.map { it.code } &&
            goodReport.unverifiedChecks.all { it.userMessage.isNotBlank() && it.actionHint.isNotBlank() },
        goodReport.render(),
    )
    check(
        "valid package summary headline is Valid - Flip-phone ready with zero warnings",
        goodSummary.ok &&
            goodSummary.errorCount == 0 &&
            goodSummary.warningCount == 0 &&
            goodSummary.headline == "Valid - Flip-phone ready" &&
            goodSummary.issues.isEmpty(),
        "$goodSummary",
    )
    check(
        "valid package renderUserFacing shows no issues and separate coverage note",
        "No validation issues found." in goodRendered && "Not verified (" in goodRendered,
        goodRendered,
    )
    val cleanClassicDest =
        Destination.ClassicPackage.fromManifest(
            key = "classic:clean",
            packageUri = "/worlds/clean.lpworld",
            manifest = classic,
            report = goodReport,
        )
    check(
        "clean ClassicPackage pairs FLIP_PHONE_READY badge with Valid summary",
        cleanClassicDest.tierBadge == PlatformTierBadge.FLIP_PHONE_READY &&
            cleanClassicDest.validationSummary == goodSummary,
        "$cleanClassicDest",
    )

    // 2b. Reject unsafe ZIP entry paths in fromBytes and toBytes.
    val unsafePaths =
        listOf(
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
        val toBytesRejected =
            try {
                LpWorldPackage(classic, entries = mapOf(badPath to byteArrayOf(1))).toBytes()
                false
            } catch (_: IllegalArgumentException) {
                true
            }
        check("toBytes rejects unsafe path '$label'", toBytesRejected)

        // ZipEntry treats entries ending in '/' as directories (skipped by fromBytes),
        // so test all non-directory unsafe entries through fromBytes as well.
        if (!badPath.endsWith("/")) {
            val zipBytes =
                ByteArrayOutputStream()
                    .apply {
                        ZipOutputStream(this).use { zos ->
                            zos.putNextEntry(ZipEntry("world.json"))
                            zos.write(classic.toJson().render().toByteArray(Charsets.UTF_8))
                            zos.closeEntry()
                            zos.putNextEntry(ZipEntry(badPath))
                            zos.write("canary".toByteArray(Charsets.UTF_8))
                            zos.closeEntry()
                        }
                    }.toByteArray()
            val fromBytesRejected =
                try {
                    LpWorldPackage.fromBytes(zipBytes)
                    false
                } catch (_: IllegalArgumentException) {
                    true
                }
            check("fromBytes rejects unsafe path '$label'", fromBytesRejected)
        }
    }

    // 3. Validator catches seeded defects.
    val bad =
        LpWorldPackage(
            classic.copy(title = "", spawn = Spawn(listOf(999.0, 128.0, 5.0), listOf(0.0, 0.0, 0.0))),
            WorldScene(
                listOf(
                    WorldObject(
                        "dup",
                        "TooManyFaces",
                        listOf(10.0, 10.0, 25.0),
                        faces = 99,
                        materials = 12,
                        maxVerticesPerFace = 70000,
                        maxJointWeightsPerVertex = 5,
                        scale = listOf(300.0, 1.0, 1.0),
                        assetRefs = listOf("missing-asset"),
                    ),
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
    check("validator: joint weights cap (4/vertex)", "joint-weights" in codes)
    check("validator: extent cap (256m OpenSim)", "scale" in codes)
    check("validator: duplicate id", "object-id" in codes)
    check("validator: unnormalized rotation", "rotation" in codes)
    check("validator: dangling parent", "parent" in codes)
    check("validator: missing asset ref", "asset-ref" in codes)
    check("validator: terrain sample count", "terrain" in codes)
    check("validator: bad package not ok", !badReport.ok)

    // External assets satisfy references.
    val ext =
        LpWorldPackage(
            classic.copy(externalAssets = listOf("ext-1")),
            WorldScene(listOf(WorldObject("a", "A", listOf(1.0, 1.0, 25.0), assetRefs = listOf("ext-1")))),
            mapOf("map.png" to byteArrayOf(1)),
        )
    check("declared external asset resolves", ext.validate().errors.none { it.code == "asset-ref" })

    // Validator checks terrainTextures and taskInventory asset references.
    val missingTerrainTex = UUID.randomUUID().toString()
    val missingScriptAsset = UUID.randomUUID().toString()
    val missingRefsPkg =
        LpWorldPackage(
            classic.copy(
                classic =
                    classic.classic!!.copy(
                        terrainTextures = TerrainTextures(textures = listOf(missingTerrainTex, WorldValidator.ZERO_UUID)),
                    ),
            ),
            WorldScene(
                listOf(
                    WorldObject(
                        "scripted",
                        "Scripted Box",
                        listOf(128.0, 128.0, 25.0),
                        taskInventory =
                            listOf(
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
    val externalizedRefsPkg =
        LpWorldPackage(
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
    check(
        "oar import: child parented to root",
        imported.pkg.scene.objects
            .any { it.name == "Child" && it.parentId.isNotEmpty() },
    )
    check("oar import: terrain carried", imported.pkg.entries.containsKey("terrain/heightmap.r32"))
    check(
        "oar import: asset carried under assets/<uuid>",
        imported.pkg.assetIds().containsAll(listOf(texId, scriptAssetId, meshAssetId) + terrainTexIds),
    )
    check(
        "oar import: asset suffixes preserved",
        imported.pkg.manifest.assetSuffixes[texId] == "_texture.jp2" &&
            imported.pkg.manifest.assetSuffixes[scriptAssetId] == "_lsltext.lsl" &&
            imported.pkg.manifest.assetSuffixes[meshAssetId] == "_mesh.llmesh",
        "${imported.pkg.manifest.assetSuffixes}",
    )
    check(
        "oar import: TextureEntry face UUIDs extracted into assetRefs without duplicates",
        imported.pkg.scene.objects
            .all { it.assetRefs == listOf(texId) },
        "${imported.pkg.scene.objects.map { it.assetRefs }}",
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
    val impParcel =
        imported.pkg.scene.parcels
            .singleOrNull()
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
    val impSign =
        imported.pkg.scene.objects
            .first { it.name == "Sign" }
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
    val syntheticExportedPaths = OarImporter.readTarGz(exported).map { it.first }.toSet()
    check("oar export: includes settings/region.xml", "settings/region.xml" in syntheticExportedPaths, "$syntheticExportedPaths")
    check(
        "oar export: includes estates/estate_settings.xml",
        "estates/estate_settings.xml" in syntheticExportedPaths,
        "$syntheticExportedPaths",
    )
    check(
        "oar export: restores original asset suffixes",
        "assets/${texId}_texture.jp2" in syntheticExportedPaths &&
            "assets/${scriptAssetId}_lsltext.lsl" in syntheticExportedPaths &&
            "assets/${meshAssetId}_mesh.llmesh" in syntheticExportedPaths,
        "$syntheticExportedPaths",
    )

    val reimported = OarImporter.importOar(exported, title = "Synthetic OAR", id = "oar-1")
    check("oar round-trip: zero loss on re-import", reimported.loss.entries.isEmpty(), reimported.loss.render())
    check("oar round-trip: object count preserved", reimported.pkg.scene.objects.size == 3)
    val signRot = listOf(0.5, -0.5, 0.5, 0.5)
    check(
        "oar round-trip: names/positions/rotations/scales/taskInventory preserved",
        reimported.pkg.scene.objects
            .map { it.name }
            .toSet() == setOf("Root Box", "Child", "Sign") &&
            reimported.pkg.scene.objects
                .first { it.name == "Sign" }
                .text == "hello" &&
            reimported.pkg.scene.objects
                .first { it.name == "Sign" }
                .rotation == signRot &&
            reimported.pkg.scene.objects
                .first { it.name == "Sign" }
                .taskInventory == impSign.taskInventory &&
            reimported.pkg.scene.objects
                .first { it.name == "Child" }
                .position == listOf(0.0, 0.0, 1.5) &&
            reimported.pkg.scene.objects
                .first { it.name == "Root Box" }
                .scale == listOf(2.0, 2.0, 2.0),
        "${reimported.pkg.scene.objects}",
    )
    check(
        "oar round-trip: classic spec preserved",
        reimported.pkg.manifest.classic == imported.pkg.manifest.classic,
        "${reimported.pkg.manifest.classic}",
    )
    check(
        "oar round-trip: parcels preserved",
        reimported.pkg.scene.parcels == imported.pkg.scene.parcels,
        "${reimported.pkg.scene.parcels}",
    )
    check("oar round-trip: assetSuffixes preserved", reimported.pkg.manifest.assetSuffixes == imported.pkg.manifest.assetSuffixes)
    check(
        "oar round-trip: TextureEntry preserved verbatim",
        reimported.pkg.scene.objects
            .first { it.name == "Root Box" }
            .textureEntry ==
            imported.pkg.scene.objects
                .first { it.name == "Root Box" }
                .textureEntry,
    )
    check("oar round-trip validates", reimported.pkg.validate().ok, reimported.pkg.validate().render())

    // Export falls back to _asset.bin with explicit loss only when suffix is missing.
    val unsuffixedId = UUID.randomUUID().toString()
    val unsuffixedPkg =
        LpWorldPackage(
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
    fun classicErrors(
        manifest: WorldManifest,
        objects: List<WorldObject> = emptyList(),
    ): Set<String> =
        WorldValidator
            .validate(PackageContents(manifest = manifest, scene = WorldScene(objects), hasMapTile = true))
            .errors
            .map { it.code }
            .toSet()

    check(
        "validator: NaN waterHeight rejected",
        "water" in classicErrors(classic.copy(classic = classic.classic!!.copy(waterHeight = Double.NaN))),
    )
    check(
        "validator: +Inf waterHeight rejected",
        "water" in classicErrors(classic.copy(classic = classic.classic!!.copy(waterHeight = Double.POSITIVE_INFINITY))),
    )
    check(
        "validator: -Inf waterHeight rejected",
        "water" in classicErrors(classic.copy(classic = classic.classic!!.copy(waterHeight = Double.NEGATIVE_INFINITY))),
    )

    check(
        "validator: NaN spawn.position rejected",
        "spawn" in classicErrors(classic.copy(spawn = Spawn(listOf(128.0, 128.0, Double.NaN), listOf(129.0, 128.0, 25.0)))),
    )
    check(
        "validator: +Inf spawn.position rejected",
        "spawn" in classicErrors(classic.copy(spawn = Spawn(listOf(128.0, 128.0, Double.POSITIVE_INFINITY), listOf(129.0, 128.0, 25.0)))),
    )
    check(
        "validator: NaN spawn.lookAt rejected",
        "spawn" in classicErrors(classic.copy(spawn = Spawn(listOf(128.0, 128.0, 25.0), listOf(Double.NaN, 128.0, 25.0)))),
    )
    check(
        "validator: +Inf spawn.lookAt rejected",
        "spawn" in classicErrors(classic.copy(spawn = Spawn(listOf(128.0, 128.0, 25.0), listOf(129.0, Double.POSITIVE_INFINITY, 25.0)))),
    )
    check(
        "validator: wrong length spawn.lookAt rejected",
        "spawn" in classicErrors(classic.copy(spawn = Spawn(listOf(128.0, 128.0, 25.0), listOf(129.0, 128.0)))),
    )

    fun manifoldErrors(
        manifest: WorldManifest,
        entrySizes: Map<String, Long> = emptyMap(),
    ): Set<String> =
        WorldValidator
            .validate(PackageContents(manifest = manifest, entrySizes = entrySizes, hasMapTile = true))
            .errors
            .map { it.code }
            .toSet()

    check(
        "validator: NaN manifold radius rejected",
        "radius" in manifoldErrors(manifold.copy(manifold = manifold.manifold!!.copy(radius = Double.NaN))),
    )
    check(
        "validator: +Inf manifold radius rejected",
        "radius" in manifoldErrors(manifold.copy(manifold = manifold.manifold!!.copy(radius = Double.POSITIVE_INFINITY))),
    )
    check(
        "validator: NaN manifold spawn.position rejected",
        "spawn" in manifoldErrors(manifold.copy(spawn = Spawn(listOf(Double.NaN, 65.6, 0.0), listOf(1.0, 65.6, 0.0)))),
    )
    check(
        "validator: +Inf manifold spawn.lookAt rejected",
        "spawn" in manifoldErrors(manifold.copy(spawn = Spawn(listOf(0.0, 65.6, 0.0), listOf(1.0, Double.POSITIVE_INFINITY, 0.0)))),
    )

    check(
        "validator: NaN object.position rejected",
        "position" in classicErrors(classic, listOf(WorldObject("p1", "NaNPos", listOf(10.0, Double.NaN, 25.0)))),
    )
    check(
        "validator: +Inf object.position rejected",
        "position" in classicErrors(classic, listOf(WorldObject("p2", "InfPos", listOf(Double.POSITIVE_INFINITY, 10.0, 25.0)))),
    )
    check(
        "validator: short object.position rejected",
        "position" in classicErrors(classic, listOf(WorldObject("p3", "ShortPos", listOf(10.0, 10.0)))),
    )
    check(
        "validator: NaN object.scale rejected",
        "scale" in
            classicErrors(classic, listOf(WorldObject("s1", "NaNScale", listOf(10.0, 10.0, 25.0), scale = listOf(1.0, Double.NaN, 1.0)))),
    )
    check(
        "validator: +Inf object.scale rejected",
        "scale" in
            classicErrors(
                classic,
                listOf(WorldObject("s2", "InfScale", listOf(10.0, 10.0, 25.0), scale = listOf(1.0, 1.0, Double.POSITIVE_INFINITY))),
            ),
    )
    check(
        "validator: short object.scale rejected",
        "scale" in classicErrors(classic, listOf(WorldObject("s3", "ShortScale", listOf(10.0, 10.0, 25.0), scale = listOf(1.0, 1.0)))),
    )
    check(
        "validator: NaN object.rotation rejected",
        "rotation" in
            classicErrors(
                classic,
                listOf(WorldObject("r1", "NaNRot", listOf(10.0, 10.0, 25.0), rotation = listOf(0.0, 0.0, Double.NaN, 1.0))),
            ),
    )
    check(
        "validator: +Inf object.rotation rejected",
        "rotation" in
            classicErrors(
                classic,
                listOf(WorldObject("r2", "InfRot", listOf(10.0, 10.0, 25.0), rotation = listOf(0.0, 0.0, Double.POSITIVE_INFINITY, 1.0))),
            ),
    )
    check(
        "validator: short object.rotation rejected",
        "rotation" in
            classicErrors(classic, listOf(WorldObject("r3", "ShortRot", listOf(10.0, 10.0, 25.0), rotation = listOf(0.0, 0.0, 1.0)))),
    )

    // 7. Linkset hierarchy: self-parenting, 2-node cycle, 3-node cycle, grandchild (depth > 1), > 255 parts.
    check(
        "validator: self-parenting rejected",
        "parent" in classicErrors(classic, listOf(WorldObject("self", "Self", listOf(10.0, 10.0, 25.0), parentId = "self"))),
    )
    check(
        "validator: 2-node parent cycle rejected",
        "parent" in
            classicErrors(
                classic,
                listOf(
                    WorldObject("a", "A", listOf(10.0, 10.0, 25.0), parentId = "b"),
                    WorldObject("b", "B", listOf(0.0, 0.0, 1.0), parentId = "a"),
                ),
            ),
    )
    check(
        "validator: 3-node parent cycle rejected",
        "parent" in
            classicErrors(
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
        "parent" in
            classicErrors(
                classic,
                listOf(
                    WorldObject("root", "Root", listOf(10.0, 10.0, 25.0)),
                    WorldObject("child", "Child", listOf(0.0, 0.0, 1.0), parentId = "root"),
                    WorldObject("grand", "Grandchild", listOf(0.0, 0.0, 2.0), parentId = "child"),
                ),
            ),
    )
    val hugeLinkset =
        buildList {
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
    val validTeBase64 =
        buildTextureEntryBase64(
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
    val oarWithTe =
        syntheticOarWithMetadata(
            defaultTexId = defaultTexId,
            faceTexId = faceTexId,
            matId = matId,
            teBase64 = validTeBase64,
            includeFaceTextureAsset = false,
        )
    val importedTe = OarImporter.importOar(oarWithTe, title = "TE OAR", id = "oar-te")
    val importedBox =
        importedTe.pkg.scene.objects
            .first { it.name == "Textured Box" }
    val importedCyl =
        importedTe.pkg.scene.objects
            .first { it.name == "Cylinder" }
    val importedSphere =
        importedTe.pkg.scene.objects
            .first { it.name == "Sphere" }
    val importedMesh =
        importedTe.pkg.scene.objects
            .first { it.name == "Custom Mesh" }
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
    val hiddenTePkg =
        PackageContents(
            manifest = classic,
            scene =
                WorldScene(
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
    val meshObj =
        WorldObject(
            id = "m-obj",
            name = "MeshAsset",
            position = listOf(10.0, 10.0, 25.0),
            sculptTexture = defaultTexId,
            sculptType = 5, // LLMesh
            faces = null,
            materials = null,
            maxVerticesPerFace = null,
        )
    val coverageReport =
        WorldValidator.validate(
            PackageContents(
                manifest = classic,
                scene = WorldScene(listOf(meshObj)),
                assetIds = setOf(defaultTexId),
                hasMapTile = true,
            ),
        )
    val unverifiedCodes = coverageReport.unverifiedChecks.map { it.code }.toSet()
    check(
        "validator: records unverified checks without warnings when non-primitive geometry counts are null",
        setOf("faces", "materials", "vertices").all { it in unverifiedCodes } &&
            coverageReport.warnings.isEmpty() &&
            coverageReport.unverifiedChecks.any {
                it.code == "faces" && "face count" in it.reason && it.userMessage.isNotBlank() && it.actionHint.isNotBlank()
            },
        coverageReport.render(),
    )
    check(
        "validator: reports binary-only unverified checks in ValidationReport.unverifiedChecks",
        setOf("texture-bounds", "llmesh-skin", "llmesh-lods", "filament-mat", "environment").all { it in unverifiedCodes },
        "$unverifiedCodes",
    )

    // 11. OAR XML coordinate fallback behavior for missing tags and malformed axis values.
    val edgeImported = OarImporter.importOar(malformedCoordsOar(), title = "Edge Coords", id = "oar-edge")
    val edgeByName =
        edgeImported.pkg.scene.objects
            .associateBy { it.name }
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
    val shortRotPkg =
        LpWorldPackage(
            classic,
            WorldScene(listOf(WorldObject("short", "ShortRot", listOf(1.0, 2.0, 3.0), rotation = listOf(0.0, 0.0, 1.0)))),
            emptyMap(),
        )
    val threwForShortRot =
        try {
            OarImporter.exportOar(shortRotPkg)
            false
        } catch (_: IndexOutOfBoundsException) {
            true
        }
    check("oar export: short rotation list throws IndexOutOfBoundsException", threwForShortRot)

    // 6. Backward compatibility: legacy format 1 scene.json without parametric fields parses with box defaults.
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

    // 7. Parametric prims: cut, hollowed, twisted, sheared, tapered, skewed, revolved -> .lpworld -> .oar -> re-import.
    val paramOar = parametricPrimOar()
    val paramImport = OarImporter.importOar(paramOar, title = "Parametric Prim OAR", id = "param-1")
    val prim =
        paramImport.pkg.scene.objects
            .single()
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
    check(
        "parametric prim: survives .lpworld JSON round-trip",
        paramLpRoundTrip.scene == paramImport.pkg.scene,
        "${paramLpRoundTrip.scene}",
    )
    val (paramExportedOar, _) = OarImporter.exportOar(paramLpRoundTrip)
    val paramReimported = OarImporter.importOar(paramExportedOar, title = "Parametric Prim OAR", id = "param-1")
    check(
        "parametric prim: survives .oar export -> re-import identically",
        paramReimported.pkg.scene.objects
            .single() == prim,
        "${paramReimported.pkg.scene.objects.single()}",
    )

    // 8. Multi-part linkset exported XML coordinate verification (GroupPosition vs OffsetPosition).
    val linkRootId = UUID.randomUUID().toString()
    val linkChild1Id = UUID.randomUUID().toString()
    val linkChild2Id = UUID.randomUUID().toString()
    val linkPkg =
        LpWorldPackage(
            classicManifest(),
            WorldScene(
                objects =
                    listOf(
                        WorldObject(linkRootId, "LinkRoot", position = listOf(128.5, 130.25, 25.5), linkNum = 1),
                        WorldObject(linkChild1Id, "LinkChild1", position = listOf(1.5, -2.0, 3.0), linkNum = 2, parentId = linkRootId),
                        WorldObject(linkChild2Id, "LinkChild2", position = listOf(-0.5, 0.75, 1.25), linkNum = 3, parentId = linkRootId),
                    ),
            ),
            mapOf("terrain/heightmap.r32" to OarImporter.heightmapBytes(FloatArray(256 * 256) { 21f })),
        )
    val (linkExportedOar, _) = OarImporter.exportOar(linkPkg)
    val linkObjXml =
        OarImporter
            .readTarGz(linkExportedOar)
            .first { it.first.startsWith("objects/") }
            .second
            .decodeToString()
    val linkDoc = OarImporter.parseXml(linkObjXml)
    val partNodes = linkDoc.getElementsByTagName("SceneObjectPart")
    check("linkset export XML: 3 SceneObjectPart nodes", partNodes.length == 3, "got ${partNodes.length}")

    fun readVecFromEl(
        el: org.w3c.dom.Element,
        tag: String,
    ): List<Double> {
        val node = el.getElementsByTagName(tag).item(0) as org.w3c.dom.Element
        return listOf(
            node
                .getElementsByTagName("X")
                .item(0)
                .textContent
                .toDouble(),
            node
                .getElementsByTagName("Y")
                .item(0)
                .textContent
                .toDouble(),
            node
                .getElementsByTagName("Z")
                .item(0)
                .textContent
                .toDouble(),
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
        linkReimported.pkg.scene.objects
            .first { it.name == "LinkRoot" }
            .position == listOf(128.5, 130.25, 25.5) &&
            linkReimported.pkg.scene.objects
                .first { it.name == "LinkChild1" }
                .position == listOf(1.5, -2.0, 3.0) &&
            linkReimported.pkg.scene.objects
                .first { it.name == "LinkChild2" }
                .position == listOf(-0.5, 0.75, 1.25),
    )

    // 9. XML DOM edge cases: attributes, self-closing tags, nested duplicate <Scale>, direct <SceneObjectPart>,
    //    standard & numeric entities, unmapped field audit, and XXE rejection.
    val edgeOar = xmlEdgeCasesOar()
    val edgeImport = OarImporter.importOar(edgeOar, title = "XML Edge Cases", id = "xml-1")
    val edgeRoot =
        edgeImport.pkg.scene.objects
            .firstOrNull { it.parentId.isEmpty() }
    val edgeChild =
        edgeImport.pkg.scene.objects
            .firstOrNull { it.parentId.isNotEmpty() }
    check(
        "xml edge cases: root and direct SceneObjectPart child imported",
        edgeRoot != null && edgeChild != null,
        "${edgeImport.pkg.scene.objects}",
    )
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
        "xml edge cases: unmapped non-default Part & Shape fields logged to LossReport and TaskInventoryItem carried",
        edgeImport.loss.entries.any { it.contains("SceneObjectPart.CreatorID") } &&
            edgeImport.loss.entries.any { it.contains("SceneObjectPart.CustomPartMeta") } &&
            edgeImport.loss.entries.any { it.contains("Shape.FlexiEntry") } &&
            edgeImport.loss.entries.any { it.contains("Shape.FlexiGravity") } &&
            edgeImport.loss.entries.any { it.contains("Shape.UnknownShapeField") } &&
            edgeRoot?.taskInventory?.singleOrNull()?.name == "script.lsl",
        "${edgeImport.loss.render()} | taskInventory=${edgeRoot?.taskInventory}",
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
    val xxeXml =
        """<?xml version="1.0"?><!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]>""" +
            """<SceneObjectGroup><RootPart><SceneObjectPart><Name>&xxe;</Name>""" +
            """</SceneObjectPart></RootPart></SceneObjectGroup>"""
    val xxeRejected = runCatching { OarImporter.parseXml(xxeXml) }.isFailure
    check("xml security: XXE DOCTYPE rejected by parseXml", xxeRejected)
    val xxeTar = OarImporter.TarWriter().apply { add("objects/xxe.xml", xxeXml.toByteArray()) }
    val xxeGzip = ByteArrayOutputStream().also { GZIPOutputStream(it).use { gz -> gz.write(xxeTar.finish()) } }.toByteArray()
    val xxeImport = OarImporter.importOar(xxeGzip, title = "XXE Test", id = "xxe-1")
    check(
        "xml security: XXE object rejected safely and logged in LossReport",
        xxeImport.pkg.scene.objects
            .isEmpty() && xxeImport.loss.entries.any { it.contains("failed to parse XML") },
        xxeImport.loss.render(),
    )

    // 9a. StAX object parser XXE DOCTYPE-only and internal-entity payloads rejected cleanly.
    val doctypeOnlyXml =
        """<?xml version="1.0"?><!DOCTYPE SceneObjectGroup>""" +
            """<SceneObjectGroup><RootPart><SceneObjectPart><Name>DoctypeOnly</Name>""" +
            """</SceneObjectPart></RootPart></SceneObjectGroup>"""
    val doctypeOnlyTar = OarImporter.TarWriter().apply { add("objects/doctype_only.xml", doctypeOnlyXml.toByteArray()) }
    val doctypeOnlyGz = ByteArrayOutputStream().also { GZIPOutputStream(it).use { gz -> gz.write(doctypeOnlyTar.finish()) } }.toByteArray()
    val doctypeOnlyImport = OarImporter.importOar(doctypeOnlyGz, title = "DOCTYPE Only", id = "xxe-doctype-1")
    check(
        "xml security: StAX rejects DOCTYPE-only object payload without entity reference",
        doctypeOnlyImport.pkg.scene.objects
            .isEmpty() && doctypeOnlyImport.loss.entries.any { it.contains("failed to parse XML") },
        doctypeOnlyImport.loss.render(),
    )
    val internalEntityXml =
        """<?xml version="1.0"?><!DOCTYPE lolz [<!ENTITY lol "expanded">]>""" +
            """<SceneObjectGroup><RootPart><SceneObjectPart><Name>&lol;</Name>""" +
            """</SceneObjectPart></RootPart></SceneObjectGroup>"""
    val internalEntityTar = OarImporter.TarWriter().apply { add("objects/internal_entity.xml", internalEntityXml.toByteArray()) }
    val internalEntityGz =
        ByteArrayOutputStream()
            .also {
                GZIPOutputStream(it).use { gz ->
                    gz.write(internalEntityTar.finish())
                }
            }.toByteArray()
    val internalEntityImport = OarImporter.importOar(internalEntityGz, title = "Internal Entity", id = "xxe-entity-1")
    check(
        "xml security: StAX rejects internal entity DTD object payload",
        internalEntityImport.pkg.scene.objects
            .isEmpty() && internalEntityImport.loss.entries.any { it.contains("failed to parse XML") },
        internalEntityImport.loss.render(),
    )

    // 9b. StAX LightEntry ordering: LightEntry appearing AFTER LightColorA / LightIntensity, and Name appearing AFTER Shape.
    val lightOrderOffXml = """<?xml version="1.0" encoding="utf-8"?>
<SceneObjectGroup><RootPart><SceneObjectPart>
  <UUID><Guid>${UUID.randomUUID()}</Guid></UUID>
  <Shape>
    <ProfileCurve>1</ProfileCurve><PathCurve>16</PathCurve>
    <LightColorA>1</LightColorA>
    <LightIntensity>1.0</LightIntensity>
    <LightEntry>false</LightEntry>
  </Shape>
  <Name>LightAfterOff</Name>
</SceneObjectPart></RootPart></SceneObjectGroup>"""
    val lightOrderOffTar =
        OarImporter.TarWriter().apply {
            add("objects/light_off.xml", lightOrderOffXml.toByteArray())
            add("terrains/terrain.r32", OarImporter.heightmapBytes(FloatArray(256 * 256) { 21f }))
        }
    val lightOrderOffGz =
        ByteArrayOutputStream()
            .also {
                GZIPOutputStream(it).use { gz ->
                    gz.write(lightOrderOffTar.finish())
                }
            }.toByteArray()
    val lightOrderOffImport = OarImporter.importOar(lightOrderOffGz, title = "Light Off", id = "light-off-1")
    check(
        "xml edge cases: LightEntry=false after LightColorA/LightIntensity suppresses default light loss",
        lightOrderOffImport.pkg.scene.objects
            .singleOrNull()
            ?.name == "LightAfterOff" &&
            lightOrderOffImport.loss.entries.none { it.contains("Shape.LightColorA") } &&
            lightOrderOffImport.loss.entries.none { it.contains("Shape.LightIntensity") } &&
            lightOrderOffImport.loss.entries.none { it.contains("Shape.LightEntry") },
        lightOrderOffImport.loss.render(),
    )
    val lightOrderOnXml = """<?xml version="1.0" encoding="utf-8"?>
<SceneObjectGroup><RootPart><SceneObjectPart>
  <UUID><Guid>${UUID.randomUUID()}</Guid></UUID>
  <Shape>
    <ProfileCurve>1</ProfileCurve><PathCurve>16</PathCurve>
    <LightColorA>1</LightColorA>
    <LightIntensity>1.0</LightIntensity>
    <LightEntry>true</LightEntry>
  </Shape>
  <Name>LightAfterOn</Name>
</SceneObjectPart></RootPart></SceneObjectGroup>"""
    val lightOrderOnTar =
        OarImporter.TarWriter().apply {
            add("objects/light_on.xml", lightOrderOnXml.toByteArray())
            add("terrains/terrain.r32", OarImporter.heightmapBytes(FloatArray(256 * 256) { 21f }))
        }
    val lightOrderOnGz =
        ByteArrayOutputStream()
            .also {
                GZIPOutputStream(it).use { gz ->
                    gz.write(lightOrderOnTar.finish())
                }
            }.toByteArray()
    val lightOrderOnImport = OarImporter.importOar(lightOrderOnGz, title = "Light On", id = "light-on-1")
    check(
        "xml edge cases: LightEntry=true after LightColorA/LightIntensity logs all three with resolved Name",
        lightOrderOnImport.loss.entries.any { it.contains("LightAfterOn") && it.contains("Shape.LightColorA") } &&
            lightOrderOnImport.loss.entries.any { it.contains("LightAfterOn") && it.contains("Shape.LightIntensity") } &&
            lightOrderOnImport.loss.entries.any { it.contains("LightAfterOn") && it.contains("Shape.LightEntry") },
        lightOrderOnImport.loss.render(),
    )

    // 9c. Concurrent importOar & exportOar thread safety (shared cached XML factories/builders).
    val threadCount = 8
    val iterationsPerThread = 6
    val barrier = CyclicBarrier(threadCount)
    val pool = Executors.newFixedThreadPool(threadCount)
    try {
        val futures =
            (0 until threadCount).map { workerIdx ->
                pool.submit(
                    Callable {
                        barrier.await()
                        repeat(iterationsPerThread) { iter ->
                            // Exercise StAX + DOM parseXml + error recovery + XMLOutputFactory concurrently.
                            val impEdge = OarImporter.importOar(edgeOar, title = "Edge-$workerIdx-$iter", id = "conc-e-$workerIdx-$iter")

                            fun WorldScene.withoutRandomTaskItemIds() =
                                copy(
                                    objects =
                                        objects.map { obj ->
                                            obj.copy(taskInventory = obj.taskInventory.map { it.copy(itemId = "") })
                                        },
                                )
                            require(impEdge.pkg.scene.withoutRandomTaskItemIds() == edgeImport.pkg.scene.withoutRandomTaskItemIds()) {
                                "concurrent edge scene mismatch"
                            }
                            require(impEdge.loss == edgeImport.loss) { "concurrent edge loss mismatch" }

                            val impXxe = OarImporter.importOar(xxeGzip, title = "XXE-$workerIdx-$iter", id = "conc-x-$workerIdx-$iter")
                            require(
                                impXxe.pkg.scene.objects
                                    .isEmpty(),
                            ) { "concurrent XXE should fail" }

                            val (expBytes, expLoss) = OarImporter.exportOar(linkPkg)
                            require(expLoss.entries.isEmpty()) { "concurrent export loss: ${expLoss.render()}" }
                            val reimp = OarImporter.importOar(expBytes, title = "Link-$workerIdx-$iter", id = "conc-l-$workerIdx-$iter")
                            require(reimp.pkg.scene == linkReimported.pkg.scene) { "concurrent linkset round-trip mismatch" }
                        }
                        true
                    },
                )
            }
        val allConcurrentOk = futures.all { it.get() }
        check("xml concurrency: parallel importOar & exportOar across $threadCount threads are thread-safe", allConcurrentOk)
    } finally {
        pool.shutdownNow()
    }

    // 10. Tar long paths (> 100 bytes USTAR prefix, > 100 bytes single segment PAX, > 512 bytes multi-block PAX,
    //     UTF-8 long path, plus reading GNU LongLink 'L' and POSIX PAX 'x'/'g').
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

    // 11. Terrain codecs: .f32, .raw (13-channel LLRAW), .png, .bmp -> valid terrain/heightmap.r32.
    val f32Heights = FloatArray(64 * 64) { i -> 20.0f + (i % 64) * 0.25f }
    val f32Oar = singleTerrainOar("terrains/region.f32", OarImporter.heightmapBytes(f32Heights), size = 64)
    val f32Res = OarImporter.importOar(f32Oar, title = "F32 Terrain", id = "t-f32")
    check(
        "terrain .f32: produces valid heightmap.r32",
        f32Res.pkg.validate().ok && f32Res.pkg.entries["terrain/heightmap.r32"]?.size == 64 * 64 * 4,
        f32Res.pkg.validate().render(),
    )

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

    // 12. Asset type suffix preservation (_texture.jp2, _mesh.llmesh, _sound.ogg) without _asset.bin.
    val assetTexId = UUID.randomUUID().toString()
    val assetMeshId = UUID.randomUUID().toString()
    val assetSoundId = UUID.randomUUID().toString()
    val typedTar =
        OarImporter.TarWriter().apply {
            add(
                "archive.xml",
                "<archive major_version=\"0\" minor_version=\"8\"><region_info><size_x>256</size_x><size_y>256</size_y></region_info></archive>"
                    .toByteArray(),
            )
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

    // 12a. Bounded decompression limits for .lpworld (ZIP) and .oar (tar.gz).
    fun checkThrowsIAE(
        name: String,
        block: () -> Unit,
    ) {
        val caught =
            try {
                block()
                null
            } catch (e: IllegalArgumentException) {
                e
            }
        check(name, caught != null, if (caught == null) "expected IllegalArgumentException" else "")
    }

    val sixtyFourMiB = 64L * 1024L * 1024L
    val zipBomb = buildZeroFilledLpWorldZip(classic, sixtyFourMiB)
    check("zip bomb compressed size is small (< 256 KiB)", zipBomb.size < 256 * 1024, "size=${zipBomb.size}")
    checkThrowsIAE("lpworld rejects 64 MiB zip bomb under default limits") {
        LpWorldPackage.fromBytes(zipBomb)
    }

    val oarBomb = buildZeroFilledOarTarGz(sixtyFourMiB)
    check("oar bomb compressed size is small (< 256 KiB)", oarBomb.size < 256 * 1024, "size=${oarBomb.size}")
    checkThrowsIAE("oar rejects 64 MiB gzip bomb under default limits") {
        OarImporter.importOar(oarBomb, title = "BombTest", id = classic.id)
    }

    val multiEntryZip =
        LpWorldPackage(
            classic,
            WorldScene(),
            mapOf(
                "assets/a1" to ByteArray(600) { 1 },
                "assets/a2" to ByteArray(600) { 2 },
            ),
        ).toBytes()
    val manifestBytesSize =
        classic
            .toJson()
            .render()
            .toByteArray(Charsets.UTF_8)
            .size
            .toLong()
    val sceneBytesSize =
        WorldScene()
            .toJson()
            .render()
            .toByteArray(Charsets.UTF_8)
            .size
            .toLong()
    val multiZipTotalBytes = manifestBytesSize + sceneBytesSize + 1200L
    checkThrowsIAE("lpworld rejects ZIP exceeding maxEntries") {
        LpWorldPackage.fromBytes(multiEntryZip, ArchiveLimits(maxEntryBytes = 4096, maxTotalBytes = 16384, maxEntries = 3))
    }
    checkThrowsIAE("lpworld rejects ZIP exceeding maxTotalBytes across multiple entries") {
        LpWorldPackage.fromBytes(
            multiEntryZip,
            ArchiveLimits(maxEntryBytes = 1000, maxTotalBytes = multiZipTotalBytes - 1, maxEntries = 10),
        )
    }
    val exactZip =
        LpWorldPackage.fromBytes(
            multiEntryZip,
            ArchiveLimits(
                maxEntryBytes = maxOf(600L, manifestBytesSize, sceneBytesSize),
                maxTotalBytes = multiZipTotalBytes,
                maxEntries = 4,
            ),
        )
    check("lpworld accepts ZIP at exact entry/total/count limits", exactZip.entries.size == 2)

    val multiTarGz =
        buildMultiEntryTarGz(
            listOf(
                "archive.xml" to "<archive major_version=\"0\" minor_version=\"8\"/>".toByteArray(),
                "assets/a1_bin" to ByteArray(600) { 1 },
                "assets/a2_bin" to ByteArray(600) { 2 },
            ),
        )
    val archiveXmlSize = "<archive major_version=\"0\" minor_version=\"8\"/>".toByteArray().size.toLong()
    val multiTarTotalBytes = archiveXmlSize + 1200L
    checkThrowsIAE("oar rejects TAR exceeding maxEntries") {
        OarImporter.importOar(
            multiTarGz,
            title = "TooManyEntries",
            id = "oar-entries",
            limits = ArchiveLimits(maxEntryBytes = 4096, maxTotalBytes = 16384, maxEntries = 2),
        )
    }
    checkThrowsIAE("oar rejects TAR exceeding maxTotalBytes across multiple entries") {
        OarImporter.importOar(
            multiTarGz,
            title = "TooManyBytes",
            id = "oar-bytes",
            limits = ArchiveLimits(maxEntryBytes = 1000, maxTotalBytes = multiTarTotalBytes - 1, maxEntries = 10),
        )
    }
    val exactOar =
        OarImporter.importOar(
            multiTarGz,
            title = "ExactOar",
            id = "oar-exact",
            limits = ArchiveLimits(maxEntryBytes = 600, maxTotalBytes = multiTarTotalBytes, maxEntries = 3),
        )
    check("oar accepts TAR at exact entry/total/count limits", exactOar.pkg.entries.size == 2)

    // 12b. TextureEntry decoding: missing face textures, built-ins, and malformed blobs.
    val missingDefaultId = UUID.randomUUID().toString()
    val missingFaceId = UUID.randomUUID().toString()
    val missingTexPkg =
        LpWorldPackage(
            classic,
            WorldScene(
                listOf(
                    WorldObject(
                        "te-missing",
                        "MissingFaceTextures",
                        listOf(128.0, 128.0, 25.0),
                        // Face bitfield 0x400 exercises 2-byte continuation varint encoding.
                        textureEntry = encodeTextureEntry(missingDefaultId, listOf(0x400L to missingFaceId)),
                    ),
                ),
            ),
            mapOf("map.png" to byteArrayOf(1)),
        )
    val missingTexReport = missingTexPkg.validate()
    val missingAssetMessages = missingTexReport.errors.filter { it.code == "asset-ref" }.map { it.message }
    check(
        "validator: TextureEntry missing default + override UUIDs caught as asset-ref",
        missingAssetMessages.any { missingDefaultId in it } && missingAssetMessages.any { missingFaceId in it },
        missingTexReport.render(),
    )

    val builtinTexPkg =
        LpWorldPackage(
            classic,
            WorldScene(
                listOf(
                    WorldObject(
                        "te-builtin",
                        "StockPrim",
                        listOf(128.0, 128.0, 25.0),
                        textureEntry =
                            encodeTextureEntry(
                                "89556747-24cb-43ed-920b-47caed15465f", // default plywood
                                listOf(
                                    0x01L to "5748decc-f629-461c-9a36-a35a221fe21f", // blank
                                    0x02L to "8dcd4a48-2d37-4909-9f78-f7a9eb4ef903", // transparent
                                    0x04L to WorldValidator.ZERO_UUID,
                                ),
                            ),
                    ),
                ),
            ),
            mapOf("map.png" to byteArrayOf(1)),
        )
    val builtinReport = builtinTexPkg.validate()
    check("validator: built-in SL textures and ZERO_UUID skipped", builtinReport.ok, builtinReport.render())

    val malformedBlobs =
        listOf(
            "bad-base64" to "not-valid-base64!!!",
            "too-short" to "dGV4dHVyZQ==",
            "missing-terminator" to Base64.getEncoder().encodeToString(uuidBytes(texId)),
            "truncated-override" to Base64.getEncoder().encodeToString(uuidBytes(texId) + byteArrayOf(0x01, 1, 2, 3)),
        )
    for ((label, blob) in malformedBlobs) {
        val badTePkg =
            LpWorldPackage(
                classic,
                WorldScene(listOf(WorldObject("te-$label", "BadTE", listOf(128.0, 128.0, 25.0), textureEntry = blob))),
                mapOf("map.png" to byteArrayOf(1)),
            )
        val rep = badTePkg.validate()
        check("validator: malformed TextureEntry ($label)", rep.errors.any { it.code == "texture-entry" }, rep.render())
    }

    // 12c. Texture dimension checks: PNG, JP2, J2C, KTX2, non-positive, valid 2048px, and non-image assets.
    val validTexturesPkg =
        LpWorldPackage(
            classic,
            WorldScene(
                listOf(
                    WorldObject(
                        "tex-ok",
                        "Textured",
                        listOf(128.0, 128.0, 25.0),
                        assetRefs = listOf("png-ok", "jp2-ok", "j2c-ok", "ktx2-ok", "mesh-bin"),
                    ),
                ),
            ),
            mapOf(
                "assets/png-ok" to pngHeader(2048, 2048),
                "assets/jp2-ok" to jp2Header(2048, 1024),
                "assets/j2c-ok" to j2cHeader(2048, 2048),
                "assets/ktx2-ok" to ktx2Header(1024, 2048),
                "assets/mesh-bin" to byteArrayOf(0x4C, 0x4C, 0x4D, 0x65, 0x73, 0x68), // non-image bytes
                "map.png" to byteArrayOf(1),
            ),
        )
    val validTexReport = validTexturesPkg.validate()
    check("validator: valid 2048px PNG/JP2/J2C/KTX2 + non-image pass", validTexReport.ok, validTexReport.render())

    val oversizedCases =
        listOf(
            "png-oversized" to pngHeader(2049, 512),
            "jp2-oversized" to jp2Header(1024, 4096),
            "j2c-oversized" to j2cHeader(4096, 2048),
            "ktx2-oversized" to ktx2Header(2049, 2049),
            "png-zero" to pngHeader(0, 256),
        )
    for ((label, headerBytes) in oversizedCases) {
        val badTexPkg =
            LpWorldPackage(
                classic,
                WorldScene(listOf(WorldObject("o-$label", "Obj", listOf(128.0, 128.0, 25.0), assetRefs = listOf(label)))),
                mapOf("assets/$label" to headerBytes, "map.png" to byteArrayOf(1)),
            )
        val rep = badTexPkg.validate()
        check("validator: rejects texture ($label)", rep.errors.any { it.code == "texture-size" }, rep.render())
    }

    // 13. Unsigned 64-bit seed helper + sealed Destination round-trips.
    check("seed helper accepts 0", WorldSeeds.isValid("0") && WorldSeeds.parseOrNull("0") == 0UL)
    check(
        "seed helper accepts values above signed Long max",
        WorldSeeds.isValid("9223372036854775808") && WorldSeeds.isValid("18446744073709551615"),
    )
    check("seed helper rejects negative seed", !WorldSeeds.isValid("-1"))
    check("seed helper rejects u64 overflow", !WorldSeeds.isValid("18446744073709551616"))
    check("seed helper rejects non-numeric seed", !WorldSeeds.isValid("abc") && !WorldSeeds.isValid("") && !WorldSeeds.isValid("+42"))

    val lindenDest =
        Destination.LindenGrid(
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
    val legacyGrid =
        Destination.fromJson(
            Json.parse(
                """{"key":"agni","label":"Second Life","loginUrl":"https://login.agni.lindenlab.com/cgi-bin/login.cgi","extraLegacyField":true}""",
            ),
        )
    check(
        "legacy grid JSON defaults to LindenGrid and ignores unknown keys",
        legacyGrid is Destination.LindenGrid && legacyGrid.key == "agni",
    )

    val classicDest =
        Destination.ClassicPackage.fromManifest(
            key = "classic:harbor",
            packageUri = "/worlds/harbor.oar",
            manifest =
                imported.pkg.manifest.copy(
                    classic =
                        imported.pkg.manifest.classic
                            ?.copy(remoteGrid = "hop://login.osgrid.org:80/Harbor/128/128/25"),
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

    val failingClassicDest =
        Destination.ClassicPackage.fromManifest(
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

    val manifoldZero =
        Destination.ManifoldWorld(
            key = "world:origin",
            label = "Origin Planet",
            seed = "0",
            ticket = "iroh:ticket-example",
            shape = ManifoldShape.SPHERE,
            radius = 64.0,
            ownerKey = "ed25519:owner",
        )
    val manifoldMax =
        Destination.ManifoldWorld(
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

    fun rejectsManifoldSeed(badSeed: String): Boolean =
        try {
            Destination.ManifoldWorld(key = "world:bad", label = "Bad", seed = badSeed)
            false
        } catch (_: IllegalArgumentException) {
            true
        }
    check("ManifoldWorld rejects negative seed", rejectsManifoldSeed("-5"))
    check("ManifoldWorld rejects non-numeric seed", rejectsManifoldSeed("seed-xyz"))
    check("ManifoldWorld rejects overflowing u64 seed", rejectsManifoldSeed("18446744073709551616"))
    val rejectsNumericJsonSeed =
        try {
            Destination.fromJson(Json.parse("""{"kind":"manifold_world","key":"world:num","label":"Num","seed":42}"""))
            false
        } catch (_: IllegalArgumentException) {
            true
        }
    check("ManifoldWorld JSON rejects numeric seed (requires string)", rejectsNumericJsonSeed)

    // 14. Platform-tier classification (FLIP_PHONE, PHONE, DESKTOP) + plain-language validator feedback.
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

    // 15. Structured OAR LossReport covering parcel fields, settings, missing terrain, and task inventory.
    val lossyOar = syntheticLossyOar()
    val lossyImported = OarImporter.importOar(lossyOar, title = "Lossy OAR", id = "oar-lossy")
    val lossCategories =
        lossyImported.loss.items
            .map { it.category }
            .toSet()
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

    // 8b. Maturity ratings & contentWarnings round-trip + backward compatibility (format=1).
    for (rating in MaturityRating.values()) {
        val rated = classic.copy(maturity = rating, contentWarnings = listOf("flashing-lights", "loud-audio"))
        val roundTripped = WorldManifest.fromJson(Json.parse(rated.toJson().render()))
        check("manifest round-trip maturity=${rating.name}", roundTripped == rated && roundTripped.format == 1, "$roundTripped")
    }
    val legacyJson =
        Json.parse(
            """{"format":1,"id":"legacy-1","kind":"classic","title":"Legacy World","license":"MIT","classic":{"regionSize":[256,256]}}""",
        )
    val legacyManifest = WorldManifest.fromJson(legacyJson)
    check(
        "legacy format=1 manifest without maturity defaults safely",
        legacyManifest.maturity == null && legacyManifest.rawMaturity == null && legacyManifest.contentWarnings.isEmpty(),
        "$legacyManifest",
    )
    val legacyReport = LpWorldPackage(legacyManifest, entries = mapOf("map.png" to byteArrayOf(1))).validate()
    check(
        "validator warns on missing maturity",
        legacyReport.ok && legacyReport.warnings.any { it.code == "maturity" && it.userMessage.isNotBlank() && it.actionHint.isNotBlank() },
        legacyReport.render(),
    )

    val invalidMaturityJson =
        Json.parse(
            """{"format":1,"id":"bad-mat","kind":"classic","title":"Bad Mat","license":"MIT","maturity":"PG-13","classic":{"regionSize":[256,256]}}""",
        )
    val invalidMaturityManifest = WorldManifest.fromJson(invalidMaturityJson)
    val invalidMaturityReport = LpWorldPackage(invalidMaturityManifest, entries = mapOf("map.png" to byteArrayOf(1))).validate()
    check(
        "validator errors on unrecognized maturity value",
        !invalidMaturityReport.ok &&
            invalidMaturityReport.errors.any { it.code == "maturity" && it.userMessage.isNotBlank() && it.actionHint.isNotBlank() },
        invalidMaturityReport.render(),
    )

    // 8c. Directory listing maturity filtering and pre-download text summary.
    val listings =
        listOf(
            DirectoryListing.fromManifest(classic.copy(id = "w-g", title = "Park", maturity = MaturityRating.G)),
            DirectoryListing.fromManifest(
                classic.copy(id = "w-m", title = "Arena", maturity = MaturityRating.M, contentWarnings = listOf("fantasy-violence")),
            ),
            DirectoryListing.fromManifest(
                classic.copy(id = "w-a", title = "Club", maturity = MaturityRating.A, contentWarnings = listOf("adult-themes")),
            ),
            DirectoryListing.fromManifest(classic.copy(id = "w-u", title = "Mystery", maturity = null)),
        )
    val gOnly = DirectoryCatalog.filter(listings, MaturityPreferences(maxMaturity = MaturityRating.G, allowUnrated = false))
    check("directory filter G-only hides M, A, and unrated", gOnly.map { it.id } == listOf("w-g"), "${gOnly.map { it.id }}")
    val mAllowUnrated = DirectoryCatalog.filter(listings, MaturityPreferences(maxMaturity = MaturityRating.M, allowUnrated = true))
    check(
        "directory filter M + allowUnrated includes G, M, unrated and hides A",
        mAllowUnrated.map {
            it.id
        } == listOf("w-g", "w-m", "w-u"),
        "${mAllowUnrated.map { it.id }}",
    )
    val summaryM = DirectoryCatalog.formatSummary(listings[1])
    check(
        "directory summary displays maturity and content warnings beside author and license",
        summaryM.contains("M (Moderate)") && summaryM.contains("fantasy-violence") && summaryM.contains("Kaleaon") &&
            summaryM.contains("CC-BY-4.0"),
        summaryM,
    )
    val summaryUnrated = DirectoryCatalog.formatSummary(listings[3])
    check("directory summary labels unrated worlds clearly", summaryUnrated.contains("Unrated"), summaryUnrated)

    // 8d. Ed25519-signed abuse report round-trip, verification, tamper rejection, and curated queue.
    val kp = Ed25519ReportSigner.generateKeyPair()
    val signedReport =
        Ed25519ReportSigner.sign(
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
    val tamperedRejected =
        try {
            queue.submit(tampered)
            false
        } catch (_: IllegalArgumentException) {
            true
        }
    check("curated directory queue rejects tampered report", tamperedRejected)

    // 8e. OarImporter maps OpenSim RegionSettings.maturityRating (0->G, 1->M, 2->A) onto WorldManifest.maturity.
    runOarMaturityTests()

    // 16. Shared field asset ref extraction (sculptTexture / soundId) in helper, validation, and OAR import.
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

    val fieldRefsMissingPkg =
        LpWorldPackage(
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

    val fieldRefsPresentPkg =
        LpWorldPackage(
            classic,
            fieldRefsMissingPkg.scene,
            fieldRefsMissingPkg.entries +
                mapOf(
                    "assets/$sculptId" to byteArrayOf(1),
                    "assets/$soundId" to byteArrayOf(2),
                ),
        )
    val presentFieldRefReport = fieldRefsPresentPkg.validate()
    check("validator: resolved sculptTexture/soundId validates clean", presentFieldRefReport.ok, presentFieldRefReport.render())

    val assetRefOarPresent = syntheticAssetRefOar(sculptId, soundId, includeAssets = true)
    val importedWithAssets = OarImporter.importOar(assetRefOarPresent, title = "Asset Ref OAR", id = "oar-refs-1")
    val byName =
        importedWithAssets.pkg.scene.objects
            .associateBy { it.name }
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
    val oarMissingErrors =
        importedMissingAssets.pkg
            .validate()
            .errors
            .filter { it.code == "asset-ref" }
    check(
        "oar import: missing non-zero sculptTexture/soundId fail validation",
        oarMissingErrors.size == 2 &&
            oarMissingErrors.any { it.message.contains(sculptId) } &&
            oarMissingErrors.any { it.message.contains(soundId) },
        oarMissingErrors.toString(),
    )

    // 10. Malformed tar entry sizes in .oar fail fast with IllegalArgumentException (no infinite loop).
    fun checkInvalidOar(
        label: String,
        bytes: ByteArray,
    ) {
        val startMs = System.currentTimeMillis()
        val thrown =
            try {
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
    val dirThenFile =
        run {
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

    // 10. OarImporter linear XML scanning and limits regressions.
    fun singleFileOar(
        entryPath: String,
        content: ByteArray,
    ): ByteArray {
        val tar = OarImporter.TarWriter()
        tar.add(entryPath, content)
        val out = ByteArrayOutputStream()
        GZIPOutputStream(out).use { it.write(tar.finish()) }
        return out.toByteArray()
    }

    // 10a. Leading orphan </Part> tags must not cause duplicate object amplification or quadratic copying.
    val orphanCloseXml =
        "<SceneObjectGroup><OtherParts>" +
            "</Part>".repeat(5000) +
            "<Part><Name>x</Name></Part></OtherParts></SceneObjectGroup>"
    val orphanStartNs = System.nanoTime()
    val orphanRes = OarImporter.importOar(singleFileOar("objects/a.xml", orphanCloseXml.toByteArray()), "test", "orphan-1")
    val orphanMs = (System.nanoTime() - orphanStartNs) / 1_000_000L
    check(
        "oar import: orphan </Part> tags do not amplify objects",
        orphanRes.pkg.scene.objects
            .isEmpty() && orphanRes.loss.entries.any { it.contains("failed to parse XML") },
        "size=${orphanRes.pkg.scene.objects.size}, loss=${orphanRes.loss.render()}",
    )
    check("oar import: orphan </Part> scan completes fast (< 200ms)", orphanMs < 200, "took ${orphanMs}ms")

    // 10b. Thousands of unclosed <Name> tags must not trigger regex backtracking.
    val unclosedLandOar = singleFileOar("landdata/a.xml", "<Name>".repeat(9000).toByteArray())
    // Warm up once, then measure.
    OarImporter.importOar(unclosedLandOar, "warmup", "n2-warm")
    val unclosedStartNs = System.nanoTime()
    val unclosedRes = OarImporter.importOar(unclosedLandOar, "n2", "n2-1")
    val unclosedMs = (System.nanoTime() - unclosedStartNs) / 1_000_000L
    check(
        "oar import: 9000 unclosed <Name> tags rejected cleanly",
        unclosedRes.pkg.scene.parcels
            .isEmpty() && unclosedRes.loss.entries.any { it.contains("failed to parse parcel XML") },
        "parcels=${unclosedRes.pkg.scene.parcels.size}, loss=${unclosedRes.loss.render()}",
    )
    check("oar import: 9000 unclosed <Name> tags linear time (< 50ms)", unclosedMs < 50, "took ${unclosedMs}ms")

    // 10c. Malformed unclosed <Part> tag terminates cleanly without error.
    val unclosedPartXml =
        "<SceneObjectGroup><RootPart><Name>Root</Name></RootPart>" +
            "<OtherParts><Part><Name>Unclosed</Name></OtherParts></SceneObjectGroup>"
    val unclosedPartRes = OarImporter.importOar(singleFileOar("objects/unclosed.xml", unclosedPartXml.toByteArray()), "unclosed", "u-1")
    check(
        "oar import: unclosed <Part> rejected safely",
        unclosedPartRes.pkg.scene.objects
            .isEmpty() && unclosedPartRes.loss.entries.any { it.contains("failed to parse XML") },
        "size=${unclosedPartRes.pkg.scene.objects.size}, loss=${unclosedPartRes.loss.render()}",
    )

    // 10d. Valid linkset at ViewerLimits.MAX_LINKED_PARTS (255 = 1 root + 254 children) succeeds.
    val maxPartsXml =
        buildString {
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

    // 10e. Linkset exceeding MAX_PARTS_PER_GROUP (256 parts) is rejected with IllegalArgumentException.
    val tooManyPartsXml =
        buildString {
            append("<SceneObjectGroup><RootPart><Name>Root</Name></RootPart><OtherParts>")
            repeat(ViewerLimits.MAX_LINKED_PARTS) { i -> append("<Part><Name>Child$i</Name></Part>") }
            append("</OtherParts></SceneObjectGroup>")
        }
    val tooManyPartsRejected =
        try {
            OarImporter.importOar(singleFileOar("objects/too_many.xml", tooManyPartsXml.toByteArray()), "too-many", "tm-1")
            false
        } catch (_: IllegalArgumentException) {
            true
        }
    check("oar import: linkset exceeding MAX_PARTS_PER_GROUP throws IllegalArgumentException", tooManyPartsRejected)

    // 10f. Oversized XML entry (> MAX_XML_ENTRY_BYTES) is rejected with IllegalArgumentException.
    val oversizedXmlBytes = ByteArray(OarImporter.MAX_XML_ENTRY_BYTES + 1) { ' '.code.toByte() }
    val oversizedRejected =
        try {
            OarImporter.importOar(singleFileOar("objects/huge.xml", oversizedXmlBytes), "huge", "h-1")
            false
        } catch (_: IllegalArgumentException) {
            true
        }
    check("oar import: oversized XML entry throws IllegalArgumentException", oversizedRejected)

    // 11. Ustar header bounds regression tests.
    fun expectIllegalArg(
        label: String,
        block: () -> Unit,
    ) {
        val ok =
            try {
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
            val sizeText =
                h
                    .copyOfRange(124, 136)
                    .decodeToString()
                    .trimEnd('\u0000')
                    .trim()
            val size = sizeText.toLongOrNull(8)?.toInt() ?: 0
            off += 512 + ((size + 511) / 512) * 512
        }
        return headers
    }

    // 11a. 520-char object name: must not throw ArrayIndexOutOfBoundsException and must round-trip full name.
    val longName520 = "A".repeat(520)
    val pkg520 =
        LpWorldPackage.fromBytes(
            LpWorldPackage(
                classic,
                WorldScene(listOf(WorldObject(UUID.randomUUID().toString(), longName520, listOf(128.0, 128.0, 25.0)))),
            ).toBytes(),
        )
    val (oar520, _) = OarImporter.exportOar(pkg520)
    val reimport520 = OarImporter.importOar(oar520, title = "Long520", id = "long-520")
    check(
        "oar export/import: 520-char object name round-trips without overflow",
        reimport520.pkg.scene.objects
            .singleOrNull()
            ?.name == longName520,
        "got len=${reimport520.pkg.scene.objects.singleOrNull()?.name?.length}",
    )

    // 11b. 359-char object name containing SMUGGLED_PREFIX_MARKER: no overwritten linkname/prefix, intact round-trip.
    val marker = "SMUGGLED_PREFIX_MARKER"
    val smuggledName = "B".repeat(337) + marker
    val pkg359 =
        LpWorldPackage.fromBytes(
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
        reimport359.pkg.scene.objects
            .singleOrNull()
            ?.name == smuggledName,
    )

    // 11c. TarWriter direct ustar bounds, PAX extended header fallback, prefix/name split, and control-char rejection.
    val multiBytePaxName = "\u00e9".repeat(60)
    val multiBytePaxGz =
        ByteArrayOutputStream()
            .also { out ->
                GZIPOutputStream(out).use { gz ->
                    gz.write(OarImporter.TarWriter().apply { add(multiBytePaxName, byteArrayOf(1)) }.finish())
                }
            }.toByteArray()
    val multiBytePaxHeaders = inspectTarHeaders(multiBytePaxGz)
    check(
        "tar writer: multi-byte UTF-8 name > 100 bytes uses PAX without overflowing ustar headers",
        OarImporter.readTarGz(multiBytePaxGz).singleOrNull()?.first == multiBytePaxName &&
            multiBytePaxHeaders.size == 2 &&
            multiBytePaxHeaders.all { h -> h.copyOfRange(157, 257).all { it == 0.toByte() } } &&
            multiBytePaxHeaders.all { h -> h.copyOfRange(257, 265).decodeToString() == "ustar\u000000" },
    )
    val longUnsplittablePath = "a/".repeat(130) + "x.xml"
    val longUnsplittableGz =
        ByteArrayOutputStream()
            .also { out ->
                GZIPOutputStream(out).use { gz ->
                    gz.write(OarImporter.TarWriter().apply { add(longUnsplittablePath, byteArrayOf(1)) }.finish())
                }
            }.toByteArray()
    val longUnsplittableHeaders = inspectTarHeaders(longUnsplittableGz)
    check(
        "tar writer: unsplittable path > 256 UTF-8 bytes uses PAX without overflowing ustar headers",
        OarImporter.readTarGz(longUnsplittableGz).singleOrNull()?.first == longUnsplittablePath &&
            longUnsplittableHeaders.size == 2 &&
            longUnsplittableHeaders.all { h -> h.copyOfRange(157, 257).all { it == 0.toByte() } } &&
            longUnsplittableHeaders.all { h -> h.copyOfRange(257, 265).decodeToString() == "ustar\u000000" },
    )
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
            splitHeaders
                .single()
                .copyOfRange(345, 500)
                .decodeToString()
                .trimEnd('\u0000') == "dir/" + "p".repeat(80),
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

    // 12. JSON nesting depth limits (parse, LpWorldPackage.fromBytes, render).
    val deepArrJson = nestedArrayJson(20_000)
    val deepObjJson = nestedObjectJson(20_000)
    checkThrowsIae("Json.parse rejects 20000-level array") { Json.parse(deepArrJson) }
    checkThrowsIae("Json.parse rejects 20000-level object") { Json.parse(deepObjJson) }

    val badWorldZip = zipEntries("world.json" to deepArrJson.toByteArray(Charsets.UTF_8))
    checkThrowsIae("LpWorldPackage.fromBytes rejects deeply nested world.json") {
        LpWorldPackage.fromBytes(badWorldZip)
    }
    val badSceneZip =
        zipEntries(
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

    // 14. Archive entry path validation across OAR, LpWorldPackage, and WorldValidator.
    fun throwsIllegalArg(block: () -> Unit): Boolean =
        try {
            block()
            false
        } catch (_: IllegalArgumentException) {
            true
        }

    val canary = "canary".toByteArray(Charsets.UTF_8)
    val unsafeArchivePaths =
        listOf(
            "traversal" to "assets/../../canary.txt",
            "backslash traversal" to """assets\..\..\canary.txt""",
            "leading slash" to "/etc/passwd",
            "leading backslash" to """\etc\passwd""",
            "dot segment" to "assets/./canary.txt",
            "leading dot segment" to "./archive.xml",
            "windows drive slash" to "C:/canary.txt",
            "windows drive backslash" to """C:\canary.txt""",
            "windows drive relative" to "c:canary.txt",
            "colon stream" to "assets/foo:stream",
            "nul byte" to "assets/foo\u0000bar.txt",
            "newline control char" to "assets/foo\nbar.txt",
            "trailing slash" to "assets/",
            "empty segment" to "assets//canary.txt",
        )
    for ((label, unsafePath) in unsafeArchivePaths) {
        val oar = rawTarGz(Triple("", unsafePath, canary))
        check(
            "oar import rejects $label",
            throwsIllegalArg {
                OarImporter.importOar(oar, "Traversal Check", "00000000-0000-0000-0000-000000000001")
            },
        )
        val unsafePkg = LpWorldPackage(classic, entries = mapOf(unsafePath to canary))
        check("lpworld toBytes rejects $label", throwsIllegalArg { unsafePkg.toBytes() })
        check(
            "validator flags $label",
            unsafePkg.validate().errors.any { it.code == "entry-path" },
            unsafePkg.validate().render(),
        )
    }
    // Blank path rejected in LpWorldPackage.toBytes and WorldValidator.
    for ((label, blankPath) in listOf("empty path" to "", "whitespace path" to "   ")) {
        val blankPkg = LpWorldPackage(classic, entries = mapOf(blankPath to canary))
        check("lpworld toBytes rejects $label", throwsIllegalArg { blankPkg.toBytes() })
        check(
            "validator flags $label",
            blankPkg.validate().errors.any { it.code == "entry-path" },
            blankPkg.validate().render(),
        )
    }

    // Tar ustar prefix + name combinations that form traversal, leading slash, or drive prefix.
    val unsafePrefixPairs =
        listOf(
            "prefix+name traversal" to Pair("assets", "../../canary.txt"),
            "prefix+name leading slash" to Pair("/etc", "passwd"),
            "prefix+name dot segment" to Pair(".", "archive.xml"),
            "prefix+name drive letter" to Pair("C:", "canary.txt"),
        )
    for ((label, pair) in unsafePrefixPairs) {
        val oar = rawTarGz(Triple(pair.first, pair.second, canary))
        check(
            "oar import rejects $label",
            throwsIllegalArg { OarImporter.importOar(oar, "Prefix Check", "00000000-0000-0000-0000-000000000001") },
        )
    }

    // OAR assetId extraction cannot produce unsafe assets/$assetId keys.
    for ((label, assetPath) in listOf(
        "dotdot assetId before underscore" to "assets/.._texture.jp2",
        "dot assetId before underscore" to "assets/._texture.jp2",
        "empty assetId before underscore" to "assets/_texture.jp2",
    )) {
        val oar = rawTarGz(Triple("", assetPath, canary))
        check(
            "oar import rejects $label",
            throwsIllegalArg { OarImporter.importOar(oar, "Asset Key Check", "00000000-0000-0000-0000-000000000001") },
        )
    }

    // LpWorldPackage.fromBytes rejects unsafe zip entries.
    for ((label, unsafePath) in listOf(
        "zip traversal" to "assets/../../canary.txt",
        "zip backslash traversal" to """assets\..\..\canary.txt""",
        "zip leading slash" to "/etc/passwd",
        "zip dot segment" to "./world.json",
        "zip windows drive" to "C:/canary.txt",
    )) {
        val zipBytes =
            rawZip(
                "world.json" to classic.toJson().render().toByteArray(Charsets.UTF_8),
                unsafePath to canary,
            )
        check("lpworld fromBytes rejects $label", throwsIllegalArg { LpWorldPackage.fromBytes(zipBytes) })
    }

    // OarImporter.exportOar rejects unsafe entry keys, object ids, and parcel ids.
    check(
        "oar export rejects unsafe entry key",
        throwsIllegalArg {
            OarImporter.exportOar(LpWorldPackage(classic, entries = mapOf("assets/../../canary.txt" to canary)))
        },
    )
    check(
        "oar export rejects unsafe object id",
        throwsIllegalArg {
            OarImporter.exportOar(
                LpWorldPackage(classic, WorldScene(objects = listOf(WorldObject("../../evil", "Obj", listOf(10.0, 10.0, 25.0))))),
            )
        },
    )
    check(
        "oar export rejects unsafe parcel id",
        throwsIllegalArg {
            OarImporter.exportOar(
                LpWorldPackage(classic, WorldScene(parcels = listOf(Parcel("../../evil", "Bad")))),
            )
        },
    )

    // 15. JSON \uXXXX escape decoding (ASCII, BMP, surrogates, malformed signed).
    val unicodeObj = Json.parse("""{"ascii":"\u0041\u0000","bmp":"\u00e9\u2603\uFFFF","surrogate":"\uD83D\uDE00"}""") as Json.Obj
    check("json \\uXXXX ASCII escape", unicodeObj.str("ascii") == "A\u0000", "${unicodeObj.str("ascii")}")
    check("json \\uXXXX BMP escape", unicodeObj.str("bmp") == "\u00e9\u2603\uFFFF", "${unicodeObj.str("bmp")}")
    check("json \\uXXXX surrogate pair", unicodeObj.str("surrogate") == "\uD83D\uDE00", "${unicodeObj.str("surrogate")}")
    val badSignedEscapeThrew =
        try {
            Json.parse("""{"bad":"\u-001"}""")
            false
        } catch (_: IllegalArgumentException) {
            true
        }
    check("json \\uXXXX rejects malformed negative escape", badSignedEscapeThrew)

    // 16. Tar header typeflags (normal '0', null '\u0000', non-file '5', high-bit signed bytes).
    val tarEntries =
        OarImporter
            .readTarGz(
                syntheticTarGz(
                    listOf(
                        Triple("normal.txt", '0'.code.toByte(), "normal".toByteArray()),
                        Triple("legacy.txt", 0.toByte(), "legacy".toByteArray()),
                        Triple("dir/", '5'.code.toByte(), ByteArray(0)),
                        Triple("highbit-min.bin", 0x80.toByte(), "skip-min".toByteArray()),
                        Triple("highbit-max.bin", 0xFF.toByte(), "skip-max".toByteArray()),
                        Triple("after.txt", '0'.code.toByte(), "after".toByteArray()),
                    ),
                ),
            ).toMap()
    check("tar typeflag: normal '0' entry read", tarEntries["normal.txt"]?.decodeToString() == "normal", "${tarEntries.keys}")
    check("tar typeflag: null '\\u0000' entry read", tarEntries["legacy.txt"]?.decodeToString() == "legacy", "${tarEntries.keys}")
    check("tar typeflag: directory '5' entry skipped", "dir/" !in tarEntries, "${tarEntries.keys}")
    check(
        "tar typeflag: high-bit signed bytes skipped without throwing",
        "highbit-min.bin" !in tarEntries && "highbit-max.bin" !in tarEntries,
        "${tarEntries.keys}",
    )
    check(
        "tar typeflag: entry after high-bit entries still read",
        tarEntries["after.txt"]?.decodeToString() == "after",
        "${tarEntries.keys}",
    )

    // 17. TarWriter.add path validation.
    val invalidTarPaths =
        listOf(
            "blank" to "",
            "whitespace" to "   ",
            "nul byte" to "objects/a\u0000b.xml",
            "backslash" to "objects\\evil.xml",
            "windows traversal" to "..\\evil.xml",
            "leading slash" to "/etc/passwd",
            "trailing slash" to "objects/",
            "empty segment" to "objects//a.xml",
            "parent traversal" to "../escape.xml",
            "nested traversal" to "objects/foo/../../bar.xml",
            "dot segment leading" to "./archive.xml",
            "dot segment nested" to "objects/./a.xml",
        )
    for ((label, badPath) in invalidTarPaths) {
        checkThrowsIllegalArgument("TarWriter rejects $label") {
            OarImporter.TarWriter().add(badPath, byteArrayOf(1))
        }
    }
    val exact100 = "a".repeat(100)
    val writer100 = OarImporter.TarWriter()
    writer100.add(exact100, byteArrayOf(1))
    val gz100 = ByteArrayOutputStream().also { out -> GZIPOutputStream(out).use { it.write(writer100.finish()) } }.toByteArray()
    check("TarWriter accepts 100-byte name", OarImporter.readTarGz(gz100).singleOrNull()?.first == exact100)
    val exact101 = "a".repeat(101)
    val writer101 = OarImporter.TarWriter()
    writer101.add(exact101, byteArrayOf(1))
    val gz101 = ByteArrayOutputStream().also { out -> GZIPOutputStream(out).use { it.write(writer101.finish()) } }.toByteArray()
    check("TarWriter encodes 101-byte name via PAX", OarImporter.readTarGz(gz101).singleOrNull()?.first == exact101)

    // 18. OarImporter.exportOar rejects traversal IDs and asset paths.
    val worldJson = """{"format":1,"id":"w1","kind":"classic","title":"T","classic":{"regionSize":[256,256]}}"""
    val sceneJson =
        """{"objects":[{"id":"/../../canary_obj","name":"box","position":[10,20,30]}],""" +
            """"parcels":[{"id":"../../canary","name":"Parcel"}]}"""
    val maliciousZipPkg = LpWorldPackage.fromBytes(buildLpWorldZip(worldJson, sceneJson))
    checkThrowsIllegalArgument("oar export rejects traversal object/parcel IDs from .lpworld zip") {
        OarImporter.exportOar(maliciousZipPkg)
    }

    for ((label, badId) in listOf(
        "leading slash traversal" to "/../../canary_obj",
        "nested traversal" to "foo/../../bar",
        "windows backslash" to "..\\canary",
        "dot-dot" to "..",
        "dot" to ".",
        "nul byte" to "abc\u0000def",
    )) {
        val badObjPkg =
            LpWorldPackage(
                classic,
                WorldScene(objects = listOf(WorldObject(badId, "Box", listOf(10.0, 20.0, 30.0)))),
            )
        checkThrowsIllegalArgument("oar export rejects object id ($label)") {
            OarImporter.exportOar(badObjPkg)
        }
    }

    checkThrowsIllegalArgument("oar export rejects traversal parcel id") {
        val badParcelPkg =
            LpWorldPackage(
                classic,
                WorldScene(parcels = listOf(Parcel("../../canary", "Parcel"))),
            )
        OarImporter.exportOar(badParcelPkg)
    }

    for ((label, badAssetPath) in listOf(
        "parent traversal" to "assets/../../canary_asset.bin",
        "windows backslash" to "assets/..\\canary_asset.bin",
        "nested traversal" to "assets/foo/../../bar",
    )) {
        val badAssetPkg =
            LpWorldPackage(
                classic,
                WorldScene(),
                mapOf(badAssetPath to byteArrayOf(1, 2, 3)),
            )
        checkThrowsIllegalArgument("oar export rejects asset path ($label)") {
            OarImporter.exportOar(badAssetPkg)
        }
    }

    // 19. OarImporter.importOar rejects traversal tar entries before entering LpWorldPackage.entries.
    for ((label, badEntry) in listOf(
        "asset traversal" to "assets/../../canary_asset.bin",
        "parent traversal" to "../escape.xml",
        "leading slash" to "/abs/archive.xml",
        "backslash asset" to "assets/..\\canary.bin",
        "dot-dot asset id" to "assets/.._asset.bin",
        "nested asset path" to "assets/sub/nested_asset.bin",
        "nul byte" to "objects/foo\u0000bar.xml",
    )) {
        val rawOar = buildRawTarGz(listOf(badEntry to byteArrayOf(1, 2, 3)))
        checkThrowsIllegalArgument("oar import rejects tar entry ($label)") {
            OarImporter.importOar(rawOar, title = "Malicious OAR", id = "bad-oar")
        }
    }

    // 20. XMLStreamWriter regression: XML injection payloads across all fields + no double-escaping + safe tar paths.
    verifyOarExportXmlSafety()

    // 21. Hardened validator limits & finite JSON number parsing.
    // 21a. MANIFOLD asset >= MAX_ASSET_BYTES fails validation.
    val oversizedManifoldReport =
        WorldValidator.validate(
            PackageContents(
                manifest = manifold,
                entrySizes = mapOf("assets/huge-asset" to ViewerLimits.MAX_ASSET_BYTES),
                hasMapTile = true,
            ),
        )
    check(
        "validator: MANIFOLD oversized asset rejected",
        !oversizedManifoldReport.ok && oversizedManifoldReport.errors.any { it.code == "asset-size" },
        oversizedManifoldReport.render(),
    )

    // 21b. CLASSIC regionSize [65536, 65536] with 0-byte terrain fails (no 32-bit Int overflow).
    val overflowPkg =
        LpWorldPackage(
            classic.copy(classic = ClassicSpec(regionSize = listOf(65536, 65536), waterHeight = 20.0)),
            WorldScene(),
            mapOf("terrain/heightmap.r32" to ByteArray(0), "map.png" to byteArrayOf(1)),
        )
    val overflowReport = overflowPkg.validate()
    val overflowCodes = overflowReport.errors.map { it.code }.toSet()
    check(
        "validator: regionSize [65536, 65536] rejected without Int overflow",
        !overflowReport.ok && "region-size" in overflowCodes && "terrain" in overflowCodes,
        overflowReport.render(),
    )

    // Non-positive regionSize emits region-size error without misleading terrain mismatch.
    val zeroRegionReport =
        LpWorldPackage(
            classic.copy(classic = ClassicSpec(regionSize = listOf(0, 256), waterHeight = 20.0)),
            WorldScene(),
            mapOf("terrain/heightmap.r32" to ByteArray(0), "map.png" to byteArrayOf(1)),
        ).validate()
    val zeroRegionCodes = zeroRegionReport.errors.map { it.code }.toSet()
    check(
        "validator: non-positive regionSize skips misleading terrain error",
        !zeroRegionReport.ok && "region-size" in zeroRegionCodes && "terrain" !in zeroRegionCodes,
        zeroRegionReport.render(),
    )

    // 21c. Cyclic linksets (self-parent and A <-> B) and 2-level 403-part linkset rejected.
    val selfCyclePkg =
        LpWorldPackage(
            classic,
            WorldScene(listOf(WorldObject("a", "Self", listOf(10.0, 10.0, 25.0), parentId = "a"))),
            mapOf("map.png" to byteArrayOf(1)),
        )
    val selfCycleReport = selfCyclePkg.validate()
    check(
        "validator: self-parent cycle rejected",
        !selfCycleReport.ok && selfCycleReport.errors.any { it.code == "parent" },
        selfCycleReport.render(),
    )

    val cyclePkg =
        LpWorldPackage(
            classic,
            WorldScene(
                listOf(
                    WorldObject("a", "A", listOf(10.0, 10.0, 25.0), parentId = "b"),
                    WorldObject("b", "B", listOf(10.0, 10.0, 25.0), parentId = "a"),
                ),
            ),
            mapOf("map.png" to byteArrayOf(1)),
        )
    val cycleReport = cyclePkg.validate()
    check(
        "validator: A <-> B parent cycle rejected",
        !cycleReport.ok && cycleReport.errors.any { it.code == "parent" },
        cycleReport.render(),
    )

    val multiLevelObjects = mutableListOf(WorldObject("root", "Root", listOf(128.0, 128.0, 25.0), linkNum = 1))
    for (i in 1..20) {
        val midId = "mid-$i"
        multiLevelObjects += WorldObject(midId, "Mid$i", listOf(1.0, 0.0, 0.0), parentId = "root")
        val leaves = if (i <= 2) 20 else 19 // 1 + 20 + (2*20 + 18*19) = 403 parts
        for (j in 1..leaves) {
            multiLevelObjects += WorldObject("leaf-$i-$j", "Leaf$i-$j", listOf(0.0, 1.0, 0.0), parentId = midId)
        }
    }
    val multiLevelPkg = LpWorldPackage(classic, WorldScene(multiLevelObjects), mapOf("map.png" to byteArrayOf(1)))
    val multiLevelReport = multiLevelPkg.validate()
    val multiLevelCodes = multiLevelReport.errors.map { it.code }.toSet()
    check(
        "validator: 2-level 403-part linkset rejected",
        !multiLevelReport.ok && "parent" in multiLevelCodes && "linkset" in multiLevelCodes,
        multiLevelReport.render(),
    )

    // 21d. Non-finite JSON numbers rejected on parse and render.
    checkThrows("json: 1e999 rejected on parse") { Json.parse("""{"radius":1e999}""") }
    checkThrows("json: -1e999 rejected on parse") { Json.parse("-1e999") }
    checkThrows("json: Num(NaN) rejected on render") { Json.Num(Double.NaN).render() }
    checkThrows("json: Num(+Infinity) rejected on render") { Json.Num(Double.POSITIVE_INFINITY).render() }

    // 21e. Non-finite numeric fields rejected by WorldValidator even when constructed directly.
    val nonFiniteClassicReport =
        LpWorldPackage(
            classic.copy(
                spawn = Spawn(listOf(128.0, 128.0, Double.POSITIVE_INFINITY), listOf(Double.NaN, 0.0, 0.0)),
                classic = ClassicSpec(regionSize = listOf(256, 256), waterHeight = Double.NaN),
            ),
            WorldScene(
                listOf(
                    WorldObject(
                        "nf",
                        "NonFinite",
                        position = listOf(Double.NaN, 10.0, 25.0),
                        rotation = listOf(Double.NaN, 0.0, 0.0, 1.0),
                        scale = listOf(Double.NaN, 1.0, 1.0),
                    ),
                ),
            ),
            mapOf("map.png" to byteArrayOf(1)),
        ).validate()
    val nonFiniteClassicCodes = nonFiniteClassicReport.errors.map { it.code }.toSet()
    check(
        "validator: non-finite classic fields rejected",
        !nonFiniteClassicReport.ok &&
            setOf("water", "spawn", "position", "rotation", "scale").all { it in nonFiniteClassicCodes },
        nonFiniteClassicReport.render(),
    )

    val nonFiniteManifoldReport =
        WorldValidator.validate(
            PackageContents(
                manifest =
                    manifold.copy(
                        spawn = Spawn(listOf(Double.POSITIVE_INFINITY, 0.0, 0.0), listOf(1.0, 0.0, 0.0)),
                        manifold = manifold.manifold!!.copy(radius = Double.POSITIVE_INFINITY),
                    ),
                hasMapTile = true,
            ),
        )
    val nonFiniteManifoldCodes = nonFiniteManifoldReport.errors.map { it.code }.toSet()
    check(
        "validator: non-finite manifold fields rejected",
        !nonFiniteManifoldReport.ok && "radius" in nonFiniteManifoldCodes && "spawn" in nonFiniteManifoldCodes,
        nonFiniteManifoldReport.render(),
    )

    // 22. LpWorldArchive (ZipFile-backed) open, lazy validation, openEntry, and writeTo.
    val tmpDir = Files.createTempDirectory("lpworld-test-").toFile()
    try {
        val pkgFile = File(tmpDir, "world.lpworld")
        pkgFile.outputStream().use { pkg.writeTo(it) }
        LpWorldArchive.open(pkgFile).use { archive ->
            check("archive open: manifest matches", archive.manifest == classic)
            check("archive open: scene matches", archive.scene == scene)
            check("archive open: contents match in-memory package", archive.contents() == pkg.contents())
            val archiveReport = archive.validate()
            check(
                "archive open: validates clean with zero warnings and Valid headline",
                archiveReport.ok &&
                    archiveReport.warnings.isEmpty() &&
                    archiveReport.toSummary().headline == "Valid - Flip-phone ready" &&
                    "texture-bounds" !in archiveReport.unverifiedChecks.map { it.code },
                archiveReport.render(),
            )
            val assetBytes = archive.openEntry("assets/$texId")?.use { it.readBytes() }
            check("archive openEntry: reads asset bytes", assetBytes?.contentEquals(byteArrayOf(1, 2, 3)) == true)
            check("archive openEntry: missing entry returns null", archive.openEntry("assets/does-not-exist") == null)
        }

        // Lazy validation proof: corrupt compressed deflate stream of assets/<uuid> while keeping
        // valid zip central directory; open() + validate() must succeed without decompressing assets/*.
        val lazyAssetId = UUID.randomUUID().toString()
        val lazyPayload = ByteArray(128 * 1024) { i -> ((i * 31 + 7) and 0xFF).toByte() }
        val lazyPkg =
            LpWorldPackage(
                classic,
                WorldScene(listOf(WorldObject("o1", "Box", listOf(128.0, 128.0, 25.0), assetRefs = listOf(lazyAssetId)))),
                mapOf("assets/$lazyAssetId" to lazyPayload, "map.png" to byteArrayOf(1)),
            )
        val zipBytes = lazyPkg.toBytes()
        val lazyMarker = "assets/$lazyAssetId".toByteArray(Charsets.UTF_8)
        val localHeaderNamePos = indexOfBytes(zipBytes, lazyMarker)
        check("lazy test setup: located asset local header", localHeaderNamePos > 0)
        // Corrupt a byte well inside the compressed asset payload (after local header + name).
        val corruptPos = localHeaderNamePos + lazyMarker.size + 32
        zipBytes[corruptPos] = (zipBytes[corruptPos].toInt() xor 0xFF).toByte()
        val corruptAssetFile = File(tmpDir, "lazy-proof.lpworld")
        corruptAssetFile.writeBytes(zipBytes)
        LpWorldArchive.open(corruptAssetFile).use { archive ->
            val lazyReport = archive.validate()
            check("archive lazy validate: succeeds without decompressing assets/*", lazyReport.ok, lazyReport.render())
            check(
                "archive lazy validate: central-directory size matches",
                archive.entrySizes["assets/$lazyAssetId"] == lazyPayload.size.toLong(),
            )
            val readFailed =
                try {
                    archive.openEntry("assets/$lazyAssetId")?.use { it.readBytes() }
                    false
                } catch (_: Exception) {
                    true
                }
            check("archive lazy validate: openEntry detects corrupted compressed asset", readFailed)
        }

        // 23. Unsafe entry path rejection in LpWorldArchive.open.
        for (badPath in listOf("../escape.txt", "/etc/passwd", "assets/../../escape.bin", "C:\\canary.txt", "assets/foo:stream")) {
            val evilZip = File(tmpDir, "evil-${UUID.randomUUID()}.lpworld")
            ZipOutputStream(evilZip.outputStream()).use { z ->
                z.putNextEntry(ZipEntry("world.json"))
                z.write(classic.toJson().render().toByteArray(Charsets.UTF_8))
                z.closeEntry()
                z.putNextEntry(ZipEntry(badPath))
                z.write(byteArrayOf(42))
                z.closeEntry()
            }
            val rejected =
                try {
                    LpWorldArchive.open(evilZip).use { }
                    false
                } catch (_: IllegalArgumentException) {
                    true
                }
            check("archive rejects unsafe path '$badPath'", rejected)
        }

        // 23b & 23c. LpWorldArchive.open ArchiveLimits, duplicate paths, and lazy texture header inspection.
        verifyLpWorldArchiveLimitsAndTextures(tmpDir, classic, scene, validTexturesPkg, oversizedCases)

        // 24. Streaming importOar -> LpWorldArchive -> streaming exportOar -> re-import parity.
        val streamedLpWorld = File(tmpDir, "streamed.lpworld")
        val streamedImportLoss =
            ByteArrayInputStream(oarBytes).use { input ->
                streamedLpWorld.outputStream().use { output ->
                    OarImporter.importOar(input, output, title = "Synthetic OAR", id = "oar-1")
                }
            }
        check(
            "streaming importOar: LossReport matches ByteArray API",
            streamedImportLoss == imported.loss,
            "${streamedImportLoss.entries} vs ${imported.loss.entries}",
        )

        LpWorldArchive.open(streamedLpWorld).use { archive ->
            check("streaming importOar: manifest matches ByteArray API", archive.manifest == imported.pkg.manifest)
            check("streaming importOar: scene matches ByteArray API", archive.scene == imported.pkg.scene)
            check("streaming importOar: entrySizes match ByteArray API", archive.entrySizes == imported.pkg.contents().entrySizes)
            val streamedAsset = archive.openEntry("assets/$texId")?.use { it.readBytes() }
            check(
                "streaming importOar: asset bytes match ByteArray API",
                streamedAsset?.contentEquals(imported.pkg.entries.getValue("assets/$texId")) == true,
            )
            val streamedTerrain = archive.openEntry("terrain/heightmap.r32")?.use { it.readBytes() }
            check(
                "streaming importOar: terrain bytes match ByteArray API",
                streamedTerrain?.contentEquals(imported.pkg.entries.getValue("terrain/heightmap.r32")) == true,
            )
            check("streaming importOar: archive validates ok", archive.validate().ok, archive.validate().render())

            val streamedOarFile = File(tmpDir, "exported-from-archive.oar")
            val archiveExportLoss =
                streamedOarFile.outputStream().use { out ->
                    OarImporter.exportOar(archive, out)
                }
            check(
                "streaming exportOar(archive): LossReport matches ByteArray API",
                archiveExportLoss == exportLoss,
                "${archiveExportLoss.entries} vs ${exportLoss.entries}",
            )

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
            check(
                "streaming exportOar(archive) round-trip: validates",
                roundTripFromArchive.pkg.validate().ok,
                roundTripFromArchive.pkg.validate().render(),
            )
        }
    } finally {
        tmpDir.deleteRecursively()
    }

    // 25. Pure-Kotlin glTF 2.0 (.glb) -> LLMesh + GltfMaterial transcoder.
    runGltfTranscoderTests(::check)

    // 26. Archive security hardening: path sanitizer, ratio bombs, entry caps, duplicates, tar size edge cases.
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

    // 26a. Zip (.lpworld) compression ratio, caps, duplicate normalized paths, and unsafe paths.
    val validManifestBytes = classic.toJson().render().toByteArray(Charsets.UTF_8)
    val ratioZipBomb =
        rawZip(
            "world.json" to validManifestBytes,
            "assets/bomb" to ByteArray(2 * 1024 * 1024), // 2 MiB zeros -> ~2 KiB compressed (>100x ratio)
        )
    checkThrows("zip: rejects decompression bomb (ratio)") { LpWorldPackage.fromBytes(ratioZipBomb) }

    val zipEntryCap =
        rawZip(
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

    val zipDuplicate =
        rawZip(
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
        val badZip = rawZip("world.json" to validManifestBytes, entryName to byteArrayOf(1))
        checkThrows("zip: rejects unsafe path ($label)") { LpWorldPackage.fromBytes(badZip) }
    }

    // 26b. Tar.gz (.oar) compression ratio, caps, duplicate paths, malformed octal sizes, and unsafe/duplicate assetIds.
    val gzipBomb =
        buildTarGzWithHeaders(
            rawTarEntry("archive.xml", "<archive/>".toByteArray()),
            rawTarEntry("assets/bomb_bin", ByteArray(2 * 1024 * 1024)), // 2 MiB zeros -> ~2 KiB compressed
        )
    checkThrows("oar: rejects gzip decompression bomb (ratio)") { OarImporter.readTarGz(gzipBomb) }

    val tarSized =
        buildTarGzWithHeaders(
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

    val tarDuplicate =
        buildTarGzWithHeaders(
            rawTarEntry("assets/dup_bin", byteArrayOf(1)),
            rawTarEntry("assets\\dup_bin", byteArrayOf(2)),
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
        val badAssetOar =
            buildTarGzWithHeaders(
                rawTarEntry("archive.xml", "<archive/>".toByteArray()),
                rawTarEntry(assetPath, byteArrayOf(1, 2, 3)),
            )
        checkThrows("oar import: rejects unsafe assetId ($label)") {
            OarImporter.importOar(badAssetOar, title = "Bad Asset")
        }
    }

    val dupAssetOar =
        buildTarGzWithHeaders(
            rawTarEntry("archive.xml", "<archive/>".toByteArray()),
            rawTarEntry("assets/${texId}_texture.jp2", byteArrayOf(1)),
            rawTarEntry("assets/${texId}_mesh.bin", byteArrayOf(2)),
        )
    checkThrows("oar import: rejects duplicate normalized assetId", "duplicate") {
        OarImporter.importOar(dupAssetOar, title = "Dup Asset")
    }

    // 27. OAR XML edge cases, 255-part linkset round-trip, and sanitized export names.
    run {
        val tar = OarImporter.TarWriter()
        tar.add(
            "archive.xml",
            "<archive major_version=\"0\" minor_version=\"8\"><region_info><size_x>256</size_x><size_y>256</size_y></region_info></archive>"
                .toByteArray(),
        )
        tar.add("terrains/terrain.r32", OarImporter.heightmapBytes(FloatArray(256 * 256) { 21f }))

        fun edgePart(
            name: String,
            uuid: String,
            x: Double,
            y: Double,
            z: Double,
            link: Int,
            extra: String = "",
        ) = "<SceneObjectPart><UUID><Guid>$uuid</Guid></UUID><Name>$name</Name>" +
            "<GroupPosition><X>128.0</X><Y>128.0</Y><Z>25.0</Z></GroupPosition>" +
            "<OffsetPosition><X>$x</X><Y>$y</Y><Z>$z</Z></OffsetPosition>" +
            "<RotationOffset><X>0</X><Y>0</Y><Z>0</Z><W>1</W></RotationOffset>" +
            "<LinkNum>$link</LinkNum><Shape><ProfileCurve>1</ProfileCurve><PathCurve>16</PathCurve>" +
            "<SculptTexture><Guid>${WorldValidator.ZERO_UUID}</Guid></SculptTexture><SculptType>0</SculptType></Shape>" +
            "<Scale><X>1</X><Y>1</Y><Z>1</Z></Scale>$extra</SceneObjectPart>"

        val multiId = UUID.randomUUID().toString()
        val emptyTagId = UUID.randomUUID().toString()
        val missingTagId = UUID.randomUUID().toString()

        // Multiline <Text> + special characters in root name.
        tar.add(
            "objects/multiline__$multiId.xml",
            (
                "<?xml version=\"1.0\"?><SceneObjectGroup><RootPart>" +
                    edgePart("Sign: A/B (v1)!", multiId, 128.0, 128.0, 25.0, 0, "<Text>\n  line 1\n  line 2\n</Text>") +
                    "</RootPart><OtherParts /></SceneObjectGroup>"
            ).toByteArray(),
        )
        // Empty <Text></Text> tag.
        tar.add(
            "objects/empty__$emptyTagId.xml",
            (
                "<?xml version=\"1.0\"?><SceneObjectGroup><RootPart>" +
                    edgePart("EmptyText", emptyTagId, 129.0, 128.0, 25.0, 0, "<Text></Text>") +
                    "</RootPart><OtherParts /></SceneObjectGroup>"
            ).toByteArray(),
        )
        // Missing <Text> and <ParticleSystem> tags.
        tar.add(
            "objects/missing__$missingTagId.xml",
            (
                "<?xml version=\"1.0\"?><SceneObjectGroup><RootPart>" +
                    edgePart("MissingTags", missingTagId, 130.0, 128.0, 25.0, 0) +
                    "</RootPart><OtherParts /></SceneObjectGroup>"
            ).toByteArray(),
        )

        val edgeOut = ByteArrayOutputStream()
        GZIPOutputStream(edgeOut).use { it.write(tar.finish()) }
        val edgeImported = OarImporter.importOar(edgeOut.toByteArray(), title = "Edge OAR", id = "edge-1")
        val byName =
            edgeImported.pkg.scene.objects
                .associateBy { it.name }

        check(
            "oar edge: multiline <Text> preserved",
            byName["Sign: A/B (v1)!"]?.text == "\n  line 1\n  line 2\n",
            "got=${byName["Sign: A/B (v1)!"]?.text?.replace("\n", "\\n")}",
        )
        check(
            "oar edge: empty <Text></Text> returns empty string",
            byName["EmptyText"]?.text == "",
            "got=${byName["EmptyText"]?.text}",
        )
        check(
            "oar edge: missing tags fall back to empty",
            byName["MissingTags"]?.text == "" && byName["MissingTags"]?.particleSystem == "",
            "got=${byName["MissingTags"]}",
        )

        // Export and verify sanitized filename + multiline text round-trip.
        val (edgeExported, _) = OarImporter.exportOar(edgeImported.pkg)
        val tarPaths = OarImporter.readTarGz(edgeExported).map { it.first }
        check(
            "oar export: root name sanitized in tar path",
            tarPaths.any { it.startsWith("objects/Sign__A_B__v1___128-128-25__$multiId.xml") },
            "paths=$tarPaths",
        )
        val edgeReimported = OarImporter.importOar(edgeExported, title = "Edge OAR", id = "edge-1")
        val multiBack =
            edgeReimported.pkg.scene.objects
                .firstOrNull { it.id == multiId }
        check(
            "oar round-trip: multiline text and original name preserved",
            multiBack?.name == "Sign: A/B (v1)!" && multiBack.text == "\n  line 1\n  line 2\n",
            "got=$multiBack",
        )
    }

    // 255-part linkset (ViewerLimits.MAX_LINKED_PARTS) round-trip.
    run {
        val linksetTar = OarImporter.TarWriter()
        linksetTar.add(
            "archive.xml",
            "<archive major_version=\"0\" minor_version=\"8\"><region_info><size_x>256</size_x><size_y>256</size_y></region_info></archive>"
                .toByteArray(),
        )
        linksetTar.add("terrains/terrain.r32", OarImporter.heightmapBytes(FloatArray(256 * 256) { 21f }))

        val rootId = UUID.randomUUID().toString()

        fun lsPart(
            name: String,
            uuid: String,
            z: Double,
            link: Int,
        ) = "<SceneObjectPart><UUID><Guid>$uuid</Guid></UUID><Name>$name</Name>" +
            "<GroupPosition><X>128.0</X><Y>128.0</Y><Z>25.0</Z></GroupPosition>" +
            "<OffsetPosition><X>0.0</X><Y>0.0</Y><Z>$z</Z></OffsetPosition>" +
            "<RotationOffset><X>0</X><Y>0</Y><Z>0</Z><W>1</W></RotationOffset>" +
            "<LinkNum>$link</LinkNum><Shape><ProfileCurve>1</ProfileCurve><PathCurve>16</PathCurve>" +
            "<SculptTexture><Guid>${WorldValidator.ZERO_UUID}</Guid></SculptTexture><SculptType>0</SculptType></Shape>" +
            "<Scale><X>1</X><Y>1</Y><Z>1</Z></Scale></SceneObjectPart>"

        val linksetXml =
            buildString {
                append("<?xml version=\"1.0\"?><SceneObjectGroup><RootPart>")
                append(lsPart("LinkRoot", rootId, 25.0, 1))
                append("</RootPart><OtherParts>")
                for (i in 2..ViewerLimits.MAX_LINKED_PARTS) {
                    append("<Part>")
                    append(lsPart("LinkChild_$i", UUID.randomUUID().toString(), i * 0.1, i))
                    append("</Part>")
                }
                append("</OtherParts></SceneObjectGroup>")
            }
        linksetTar.add("objects/LinkRoot_128-128-25__$rootId.xml", linksetXml.toByteArray())

        val lsOut = ByteArrayOutputStream()
        GZIPOutputStream(lsOut).use { it.write(linksetTar.finish()) }
        val lsImported = OarImporter.importOar(lsOut.toByteArray(), title = "255 Linkset", id = "ls-255")
        check(
            "oar 255-part linkset import count",
            lsImported.pkg.scene.objects.size == ViewerLimits.MAX_LINKED_PARTS,
            "size=${lsImported.pkg.scene.objects.size}",
        )
        val lsImportReport = lsImported.pkg.validate()
        check("oar 255-part linkset validates", lsImportReport.ok, lsImportReport.render())

        val (lsExported, _) = OarImporter.exportOar(lsImported.pkg)
        val lsReimported = OarImporter.importOar(lsExported, title = "255 Linkset", id = "ls-255")
        val reObjs = lsReimported.pkg.scene.objects
        check(
            "oar 255-part linkset round-trip preserves all parts and parenting",
            reObjs.size == ViewerLimits.MAX_LINKED_PARTS &&
                reObjs.count { it.parentId.isEmpty() } == 1 &&
                reObjs.count { it.parentId == rootId } == ViewerLimits.MAX_LINKED_PARTS - 1 &&
                reObjs.last().name == "LinkChild_${ViewerLimits.MAX_LINKED_PARTS}",
            "size=${reObjs.size}, last=${reObjs.lastOrNull()?.name}",
        )
        val lsRoundTripReport = lsReimported.pkg.validate()
        check("oar 255-part linkset round-trip validates", lsRoundTripReport.ok, lsRoundTripReport.render())
    }

    runProceduralAndXmlEscapeTests(classic)
    runProceduralRegistryValidationTests(classic) { name, cond, detail -> check(name, cond, detail) }
    runBase64Tests()

    println("world-format tests: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
}

private fun runProceduralRegistryValidationTests(
    classic: WorldManifest,
    check: (String, Boolean, String) -> Unit,
) {
    fun procReport(spec: ProceduralSpec) =
        WorldValidator.validate(
            PackageContents(manifest = classic.copy(procedural = spec), hasMapTile = true),
        )

    for ((kind, unsupportedOp) in listOf(
        ProceduralOperatorKind.ARCHITECTURE to "stair_flight",
        ProceduralOperatorKind.ARCHITECTURE to "facade_grammar",
        ProceduralOperatorKind.MATERIAL to "pbr_compose",
    )) {
        val rep =
            procReport(
                ProceduralSpec(
                    seed = "1",
                    operators = listOf(ProceduralOperator("bad_op", kind, unsupportedOp)),
                ),
            )
        val opErr = rep.errors.firstOrNull { it.code == "procedural-op" }
        check(
            "procedural validator: unsupported '$unsupportedOp' rejected with remediation",
            opErr != null && opErr.userMessage.isNotBlank() && opErr.actionHint.isNotBlank(),
            rep.render(),
        )
    }

    // Kind-to-op mismatch rejected.
    val kindMismatchRep =
        procReport(
            ProceduralSpec(
                seed = "1",
                operators = listOf(ProceduralOperator("wrong_kind", ProceduralOperatorKind.TERRAIN, "cellular_stone")),
            ),
        )
    check(
        "procedural validator: kind-mismatched op rejected with remediation",
        kindMismatchRep.errors.any { it.code == "procedural-op" && it.actionHint.contains("material") },
        kindMismatchRep.render(),
    )

    // Missing required terrain input on hydraulic_erosion and terrace_clamp.
    for (reqOp in listOf("hydraulic_erosion", "terrace_clamp")) {
        val rep =
            procReport(
                ProceduralSpec(
                    seed = "1",
                    operators = listOf(ProceduralOperator("no_in", ProceduralOperatorKind.TERRAIN, reqOp, inputs = emptyList())),
                ),
            )
        check(
            "procedural validator: $reqOp missing terrain input rejected with remediation",
            rep.errors.any { it.code == "procedural-input" && it.actionHint.contains("terrain") },
            rep.render(),
        )
    }

    // Wrong-kind upstream input on hydraulic_erosion.
    val wrongInputKindRep =
        procReport(
            ProceduralSpec(
                seed = "1",
                operators =
                    listOf(
                        ProceduralOperator("mat", ProceduralOperatorKind.MATERIAL, "cellular_stone"),
                        ProceduralOperator("erode", ProceduralOperatorKind.TERRAIN, "hydraulic_erosion", inputs = listOf("mat")),
                    ),
            ),
        )
    check(
        "procedural validator: hydraulic_erosion with material input rejected",
        wrongInputKindRep.errors.any { it.code == "procedural-input" && it.actionHint.contains("terrain") },
        wrongInputKindRep.render(),
    )

    // Parameter caps: terrain resolution > 512, erosion iterations > 100000, material resolution > effectiveMaxTextureResolution.
    val highResTerrainRep =
        procReport(
            ProceduralSpec(
                seed = "1",
                operators =
                    listOf(
                        ProceduralOperator(
                            "big_terrain",
                            ProceduralOperatorKind.TERRAIN,
                            "fbm_heightfield",
                            params = mapOf("resolution" to ProceduralParam.Num(513.0)),
                        ),
                    ),
            ),
        )
    check(
        "procedural validator: terrain resolution > 512 rejected with remediation",
        highResTerrainRep.errors.any { it.code == "procedural-param" && it.actionHint.contains("512") },
        highResTerrainRep.render(),
    )

    val highErosionRep =
        procReport(
            ProceduralSpec(
                seed = "1",
                operators =
                    listOf(
                        ProceduralOperator("base", ProceduralOperatorKind.TERRAIN, "fbm_heightfield"),
                        ProceduralOperator(
                            "erode",
                            ProceduralOperatorKind.TERRAIN,
                            "hydraulic_erosion",
                            inputs = listOf("base"),
                            params = mapOf("iterations" to ProceduralParam.Num(100_001.0)),
                        ),
                    ),
            ),
        )
    check(
        "procedural validator: erosion iterations > 100000 rejected with remediation",
        highErosionRep.errors.any { it.code == "procedural-param" && it.actionHint.contains("100000") },
        highErosionRep.render(),
    )

    val highMatResRep =
        procReport(
            ProceduralSpec(
                seed = "1",
                operators =
                    listOf(
                        ProceduralOperator(
                            "stone",
                            ProceduralOperatorKind.MATERIAL,
                            "cellular_stone",
                            params = mapOf("resolution" to ProceduralParam.Num(512.0)), // default maxTextureResolution is 256
                        ),
                    ),
            ),
        )
    check(
        "procedural validator: material resolution > default maxTextureResolution (256) rejected",
        highMatResRep.errors.any { it.code == "procedural-param" && it.actionHint.contains("256") },
        highMatResRep.render(),
    )

    // Default maxOperators (128) enforced when budgets is omitted.
    val ops129 =
        List(129) { i ->
            ProceduralOperator(id = "n$i", kind = ProceduralOperatorKind.TERRAIN, op = "fbm_heightfield")
        }
    val defaultCapRep = procReport(ProceduralSpec(seed = "1", budgets = null, operators = ops129))
    check(
        "procedural validator: 129 operators with omitted budgets rejected against DEFAULT_MAX_OPERATORS (128)",
        defaultCapRep.errors.any { it.code == "procedural-budget" && it.actionHint.contains("128") },
        defaultCapRep.render(),
    )
}

private fun indexOfBytes(
    haystack: ByteArray,
    needle: ByteArray,
): Int {
    outer@ for (i in 0..(haystack.size - needle.size)) {
        for (j in needle.indices) {
            if (haystack[i + j] != needle[j]) continue@outer
        }
        return i
    }
    return -1
}

private fun parseXml(bytes: ByteArray): Document {
    val factory =
        DocumentBuilderFactory.newInstance().apply {
            isNamespaceAware = true
            setFeature("http://apache.org/xml/features/disallow-doctype-decl", true)
        }
    return factory.newDocumentBuilder().parse(ByteArrayInputStream(bytes))
}

private fun verifyOarExportXmlSafety() {
    val manifestIdMarker = "m</id><InjectedManifestTag>canary-manifest</InjectedManifestTag><id>m"
    val rootObjectId = "obj-root-1"
    val validParcelId = "parcel-1"
    val childIdMarker = "child-id</Guid><InjectedChildTag>canary-child</InjectedChildTag><Guid>"
    val textureEntryMarker = "AA==</TextureEntry><InjectedTextureTag>canary-tex</InjectedTextureTag><TextureEntry>BB=="
    val extraParamsMarker = "CC==</ExtraParams><InjectedExtraTag>canary-extra</InjectedExtraTag><ExtraParams>DD=="
    val sculptTextureMarker = "s</Guid><InjectedSculptTag>canary-sculpt</InjectedSculptTag><Guid>s"
    val particleSystemMarker = "EE==</ParticleSystem><InjectedParticleTag>canary-particle</InjectedParticleTag><ParticleSystem>FF=="
    val soundIdMarker = "snd</Guid><InjectedSoundTag>canary-sound</InjectedSoundTag><Guid>snd"

    val rawObjName = "Box & <Root>"
    val rawObjText = "Hello <world> & friends"
    val rawParcelName = "Parcel & <Land>"
    val rawParcelDesc = "Desc <1> & <2>"

    // Root object IDs and parcel IDs with XML metacharacters are rejected at the tar segment boundary.
    checkThrowsIllegalArgument("xml safety: exportOar rejects root object id with XML metacharacters") {
        OarImporter.exportOar(
            LpWorldPackage(
                manifest = classicManifest(),
                scene =
                    WorldScene(
                        objects = listOf(WorldObject("o<InjectedObjectIdTag>canary-obj", "Obj", listOf(10.0, 10.0, 25.0))),
                    ),
            ),
        )
    }
    checkThrowsIllegalArgument("xml safety: exportOar rejects parcel id with XML metacharacters") {
        OarImporter.exportOar(
            LpWorldPackage(
                manifest = classicManifest(),
                scene =
                    WorldScene(
                        parcels = listOf(Parcel("p<InjectedParcelTag>canary-parcel", "Parcel")),
                    ),
            ),
        )
    }

    val untrustedPkg =
        LpWorldPackage(
            manifest = classicManifest().copy(id = manifestIdMarker),
            scene =
                WorldScene(
                    objects =
                        listOf(
                            WorldObject(
                                id = rootObjectId,
                                name = rawObjName,
                                position = listOf(128.0, 128.0, 25.0),
                                sculptTexture = sculptTextureMarker,
                                textureEntry = textureEntryMarker,
                                extraParams = extraParamsMarker,
                                particleSystem = particleSystemMarker,
                                text = rawObjText,
                                soundId = soundIdMarker,
                            ),
                            WorldObject(
                                id = childIdMarker,
                                name = "Child & <Part>",
                                position = listOf(0.0, 0.0, 1.0),
                                linkNum = 2,
                                parentId = rootObjectId,
                            ),
                            WorldObject(
                                id = "solo-id",
                                name = "Solo",
                                position = listOf(10.0, 20.0, 30.0),
                            ),
                        ),
                    parcels = listOf(Parcel(id = validParcelId, name = rawParcelName, description = rawParcelDesc)),
                ),
            entries = emptyMap(),
        )

    // Round-trip through .lpworld bytes to mirror untrusted package ingestion.
    val loadedPkg = LpWorldPackage.fromBytes(untrustedPkg.toBytes())
    val (oarBytes, _) = OarImporter.exportOar(loadedPkg)
    val oarFiles = OarImporter.readTarGz(oarBytes).toMap()

    // Check archive.xml
    val archiveBytes = oarFiles["archive.xml"]
    check("xml safety: archive.xml present", archiveBytes != null)
    if (archiveBytes != null) {
        val archiveDoc = parseXml(archiveBytes)
        check("xml safety: no InjectedManifestTag in archive.xml", archiveDoc.getElementsByTagName("InjectedManifestTag").length == 0)
        check(
            "xml safety: manifest id preserved verbatim in DOM",
            archiveDoc.getElementsByTagName("id").item(0)?.textContent == manifestIdMarker,
        )
    }

    // Check tar entry path sanitization
    val objectPaths = oarFiles.keys.filter { it.startsWith("objects/") }
    val landdataPaths = oarFiles.keys.filter { it.startsWith("landdata/") }
    val safePathRegex = Regex("^(objects|landdata)/[A-Za-z0-9._-]+\\.xml$")
    check("xml safety: 2 object files exported", objectPaths.size == 2, "$objectPaths")
    check("xml safety: object tar paths sanitized", objectPaths.all { safePathRegex.matches(it) }, "$objectPaths")
    check("xml safety: 1 landdata file exported", landdataPaths.size == 1, "$landdataPaths")
    check("xml safety: landdata tar path sanitized", landdataPaths.all { safePathRegex.matches(it) }, "$landdataPaths")

    // Check objects/*.xml (injected root + child)
    val injectedObjPath = objectPaths.firstOrNull { !it.contains("Solo") }
    check("xml safety: injected object xml present", injectedObjPath != null, "$objectPaths")
    if (injectedObjPath != null) {
        val objDoc = parseXml(oarFiles.getValue(injectedObjPath))
        val injectedTags =
            listOf(
                "InjectedTextureTag",
                "InjectedExtraTag",
                "InjectedSculptTag",
                "InjectedParticleTag",
                "InjectedSoundTag",
                "InjectedChildTag",
            )
        for (tagName in injectedTags) {
            check("xml safety: no $tagName in object xml", objDoc.getElementsByTagName(tagName).length == 0)
        }
        val rootPart = objDoc.getElementsByTagName("SceneObjectPart").item(0)
        check(
            "xml safety: SceneObjectPart preserves xsi/xsd namespaces",
            rootPart?.attributes?.getNamedItem("xmlns:xsi")?.nodeValue == "http://www.w3.org/2001/XMLSchema-instance" &&
                rootPart.attributes?.getNamedItem("xmlns:xsd")?.nodeValue == "http://www.w3.org/2001/XMLSchema",
        )
        check("xml safety: object id preserved verbatim", objDoc.getElementsByTagName("Guid").item(0)?.textContent == rootObjectId)
        val allGuids = (0 until objDoc.getElementsByTagName("Guid").length).map { objDoc.getElementsByTagName("Guid").item(it).textContent }
        check("xml safety: child id preserved verbatim", childIdMarker in allGuids, "$allGuids")
        check("xml safety: object name not double-escaped", objDoc.getElementsByTagName("Name").item(0)?.textContent == rawObjName)
        check("xml safety: object text not double-escaped", objDoc.getElementsByTagName("Text").item(0)?.textContent == rawObjText)
        check(
            "xml safety: textureEntry preserved verbatim",
            objDoc.getElementsByTagName("TextureEntry").item(0)?.textContent == textureEntryMarker,
        )
        check(
            "xml safety: extraParams preserved verbatim",
            objDoc.getElementsByTagName("ExtraParams").item(0)?.textContent == extraParamsMarker,
        )
        check(
            "xml safety: particleSystem preserved verbatim",
            objDoc.getElementsByTagName("ParticleSystem").item(0)?.textContent == particleSystemMarker,
        )
    }

    // Check solo object optional elements omitted & empty OtherParts
    val soloObjPath = objectPaths.firstOrNull { it.contains("Solo") }
    if (soloObjPath != null) {
        val soloDoc = parseXml(oarFiles.getValue(soloObjPath))
        check(
            "xml safety: solo object has empty OtherParts",
            soloDoc
                .getElementsByTagName("OtherParts")
                .item(0)
                ?.childNodes
                ?.length == 0,
        )
        check(
            "xml safety: solo object omits empty optional elements",
            soloDoc.getElementsByTagName("TextureEntry").length == 0 &&
                soloDoc.getElementsByTagName("ExtraParams").length == 0 &&
                soloDoc.getElementsByTagName("Text").length == 0 &&
                soloDoc.getElementsByTagName("ParticleSystem").length == 0 &&
                soloDoc.getElementsByTagName("SoundID").length == 0,
        )
    }

    // Check landdata/*.xml
    val landPath = landdataPaths.singleOrNull()
    if (landPath != null) {
        val landDoc = parseXml(oarFiles.getValue(landPath))
        check("xml safety: parcel id preserved verbatim", landDoc.getElementsByTagName("GlobalID").item(0)?.textContent == validParcelId)
        check("xml safety: parcel name not double-escaped", landDoc.getElementsByTagName("Name").item(0)?.textContent == rawParcelName)
        check(
            "xml safety: parcel description not double-escaped",
            landDoc.getElementsByTagName("Description").item(0)?.textContent == rawParcelDesc,
        )
    }
}

/** Builds a raw tar.gz with arbitrary typeflag bytes to test readTarGz edge cases. */
private fun syntheticTarGz(entries: List<Triple<String, Byte, ByteArray>>): ByteArray {
    val tar = ByteArrayOutputStream()
    for ((name, typeFlag, data) in entries) {
        val h = ByteArray(512)

        fun put(
            off: Int,
            s: String,
        ) {
            s.toByteArray().copyInto(h, off)
        }
        put(0, name)
        put(100, "0000644\u0000")
        put(108, "0000000\u0000")
        put(116, "0000000\u0000")
        put(124, "%011o\u0000".format(data.size))
        put(136, "%011o\u0000".format(1700000000L))
        h[156] = typeFlag
        put(257, "ustar\u000000")
        for (i in 148 until 156) h[i] = ' '.code.toByte()
        put(148, "%06o\u0000 ".format(h.sumOf { it.toInt() and 0xFF }))
        tar.write(h)
        tar.write(data)
        tar.write(ByteArray((512 - data.size % 512) % 512))
    }
    tar.write(ByteArray(1024))
    val out = ByteArrayOutputStream()
    GZIPOutputStream(out).use { it.write(tar.toByteArray()) }
    return out.toByteArray()
}

/** Raw tar.gz builder (bypasses TarWriter validation) for negative path-safety tests. */
private fun rawTarGz(vararg entries: Triple<String, String, ByteArray>): ByteArray {
    val tar = ByteArrayOutputStream()
    for ((prefix, name, data) in entries) {
        val h = ByteArray(512)

        fun put(
            off: Int,
            s: String,
        ) {
            s.toByteArray(Charsets.UTF_8).copyInto(h, off)
        }
        put(0, name)
        if (prefix.isNotEmpty()) put(345, prefix)
        put(100, "0000644\u0000")
        put(108, "0000000\u0000")
        put(116, "0000000\u0000")
        put(124, "%011o\u0000".format(data.size))
        put(136, "%011o\u0000".format(1700000000L))
        h[156] = '0'.code.toByte()
        put(257, "ustar\u000000")
        for (i in 148 until 156) h[i] = ' '.code.toByte()
        put(148, "%06o\u0000 ".format(h.sumOf { it.toInt() and 0xFF }))
        tar.write(h)
        tar.write(data)
        tar.write(ByteArray((512 - data.size % 512) % 512))
    }
    tar.write(ByteArray(1024))
    val gz = ByteArrayOutputStream()
    GZIPOutputStream(gz).use { it.write(tar.toByteArray()) }
    return gz.toByteArray()
}

/** Raw zip builder (bypasses LpWorldPackage.toBytes validation) for negative path-safety tests. */
private fun rawZip(vararg entries: Pair<String, ByteArray>): ByteArray {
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

    fun put(
        off: Int,
        s: String,
    ) {
        s.toByteArray(Charsets.UTF_8).copyInto(h, off)
    }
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
        "<archive major_version=\"0\" minor_version=\"8\"><creation_info><datetime>1700000000</datetime><id>x</id></creation_info><region_info><is_megaregion>false</is_megaregion></region_info></archive>"
            .toByteArray(),
    )

    fun part(
        name: String,
        profileCurve: Int,
        pathCurve: Int,
        sculptType: Int = 0,
        sculptTex: String = WorldValidator.ZERO_UUID,
        te: String = "",
    ) = "<SceneObjectPart><UUID><Guid>${UUID.randomUUID()}</Guid></UUID><Name>$name</Name>" +
        "<GroupPosition><X>128.0</X><Y>128.0</Y><Z>25.0</Z></GroupPosition>" +
        "<OffsetPosition><X>0</X><Y>0</Y><Z>0</Z></OffsetPosition>" +
        "<RotationOffset><X>0</X><Y>0</Y><Z>0</Z><W>1</W></RotationOffset>" +
        "<LinkNum>0</LinkNum><Shape><ProfileCurve>$profileCurve</ProfileCurve><PathCurve>$pathCurve</PathCurve>" +
        (if (te.isNotEmpty()) "<TextureEntry>$te</TextureEntry>" else "") +
        "<SculptTexture><Guid>$sculptTex</Guid></SculptTexture><SculptType>$sculptType</SculptType></Shape>" +
        "<Scale><X>2</X><Y>2</Y><Z>2</Z></Scale></SceneObjectPart>"

    fun addSingle(
        file: String,
        partXml: String,
    ) {
        tar.add(
            "objects/$file.xml",
            "<?xml version=\"1.0\"?><SceneObjectGroup><RootPart>$partXml</RootPart><OtherParts /></SceneObjectGroup>".toByteArray(),
        )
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
        "<archive major_version=\"0\" minor_version=\"8\"><region_info><size_x>256</size_x><size_y>256</size_y></region_info></archive>"
            .toByteArray(),
    )
    val objId = UUID.randomUUID().toString()
    tar.add(
        "objects/Scripted_Box_128-128-25__$objId.xml",
        (
            "<?xml version=\"1.0\"?><SceneObjectGroup><RootPart><SceneObjectPart>" +
                "<UUID><Guid>$objId</Guid></UUID><Name>Scripted Box</Name>" +
                "<GroupPosition><X>128</X><Y>128</Y><Z>25</Z></GroupPosition>" +
                "<OffsetPosition><X>128</X><Y>128</Y><Z>25</Z></OffsetPosition>" +
                "<RotationOffset><X>0</X><Y>0</Y><Z>0</Z><W>1</W></RotationOffset>" +
                "<Scale><X>1</X><Y>1</Y><Z>1</Z></Scale>" +
                "<TaskInventory><TaskInventoryItem><Name>greeter.lsl</Name></TaskInventoryItem>" +
                "<CustomScriptState>raw</CustomScriptState></TaskInventory>" +
                "</SceneObjectPart></RootPart><OtherParts /></SceneObjectGroup>"
        ).toByteArray(),
    )
    tar.add(
        "landdata/${UUID.randomUUID()}.xml",
        (
            "<?xml version=\"1.0\"?><LandData><GlobalID>${UUID.randomUUID()}</GlobalID><Name>Plaza</Name>" +
                "<MediaURL>https://example.invalid/stream.mp4</MediaURL><SalePrice>500</SalePrice></LandData>"
        ).toByteArray(),
    )
    tar.add(
        "estates/estate.xml",
        "<EstateSettings><EstateBans><Guid>11111111-1111-1111-1111-111111111111</Guid></EstateBans></EstateSettings>".toByteArray(),
    )
    val out = ByteArrayOutputStream()
    GZIPOutputStream(out).use { it.write(tar.finish()) }
    return out.toByteArray()
}

private fun syntheticAssetRefOar(
    sculptId: String,
    soundId: String,
    includeAssets: Boolean,
): ByteArray {
    val tar = OarImporter.TarWriter()
    tar.add(
        "archive.xml",
        "<archive major_version=\"0\" minor_version=\"8\"><creation_info><datetime>1700000000</datetime><id>x</id></creation_info><region_info><is_megaregion>false</is_megaregion></region_info></archive>"
            .toByteArray(),
    )

    fun groupXml(
        name: String,
        uuid: String,
        sculptTag: String,
        soundTag: String,
    ) = "<?xml version=\"1.0\"?><SceneObjectGroup><RootPart><SceneObjectPart>" +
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
        groupXml(
            "BothNonZero",
            id1,
            "<SculptTexture><Guid>$sculptId</Guid></SculptTexture>",
            "<SoundID><Guid>$soundId</Guid></SoundID>",
        ).toByteArray(),
    )
    tar.add(
        "objects/DupNonZero__$id2.xml",
        groupXml(
            "DupNonZero",
            id2,
            "<SculptTexture><Guid>$sculptId</Guid></SculptTexture>",
            "<SoundID><Guid>$sculptId</Guid></SoundID>",
        ).toByteArray(),
    )
    tar.add(
        "objects/ZeroBoth__$id3.xml",
        groupXml(
            "ZeroBoth",
            id3,
            "<SculptTexture><Guid>${WorldValidator.ZERO_UUID}</Guid></SculptTexture>",
            "<SoundID><Guid>${WorldValidator.ZERO_UUID}</Guid></SoundID>",
        ).toByteArray(),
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

private fun rawTarHeader(
    name: String,
    type: Char,
    sizeField: String,
): ByteArray {
    val h = ByteArray(512)

    fun put(
        off: Int,
        s: String,
    ) {
        s.toByteArray().copyInto(h, off)
    }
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
        "<archive major_version=\"0\" minor_version=\"8\"><creation_info><datetime>1700000000</datetime><id>x</id></creation_info><region_info><is_megaregion>false</is_megaregion></region_info></archive>"
            .toByteArray(),
    )
    val encodedTe = encodeTextureEntry(texId, listOf(0x01L to texId))

    fun part(
        name: String,
        uuid: String,
        x: Double,
        y: Double,
        z: Double,
        link: Int,
        extra: String = "",
        rot: List<Double> = listOf(0.0, 0.0, 0.0, 1.0),
    ) = "<SceneObjectPart><UUID><Guid>$uuid</Guid></UUID><Name>$name</Name>" +
        "<GroupPosition><X>128.0</X><Y>128.0</Y><Z>25.0</Z></GroupPosition>" +
        "<OffsetPosition><X>$x</X><Y>$y</Y><Z>$z</Z></OffsetPosition>" +
        "<RotationOffset><X>${rot[0]}</X><Y>${rot[1]}</Y><Z>${rot[2]}</Z><W>${rot[3]}</W></RotationOffset>" +
        "<LinkNum>$link</LinkNum><Shape><ProfileCurve>1</ProfileCurve><PathCurve>16</PathCurve>" +
        "<TextureEntry>$encodedTe</TextureEntry>" +
        "<SculptTexture><Guid>${WorldValidator.ZERO_UUID}</Guid></SculptTexture><SculptType>0</SculptType></Shape>" +
        "<Scale><X>2</X><Y>2</Y><Z>2</Z></Scale>$extra</SceneObjectPart>"
    val rootId = UUID.randomUUID().toString()
    val childId = UUID.randomUUID().toString()
    val signId = UUID.randomUUID().toString()
    val scriptItemId = UUID.randomUUID().toString()
    val taskInvXml =
        "<TaskInventory><TaskInventoryItem>" +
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
        (
            "<?xml version=\"1.0\"?><SceneObjectGroup><RootPart>" + part("Root Box", rootId, 128.0, 128.0, 25.0, 1) +
                "</RootPart><OtherParts><Part>" + part("Child", childId, 0.0, 0.0, 1.5, 2) + "</Part></OtherParts></SceneObjectGroup>"
        ).toByteArray(),
    )
    tar.add(
        "objects/Sign_130-128-25__$signId.xml",
        (
            "<?xml version=\"1.0\"?><SceneObjectGroup><RootPart>" +
                part("Sign", signId, 130.0, 128.0, 25.0, 0, "<Text>hello</Text>$taskInvXml", listOf(0.5, -0.5, 0.5, 0.5)) +
                "</RootPart><OtherParts /></SceneObjectGroup>"
        ).toByteArray(),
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
        (
            "<?xml version=\"1.0\"?><LandData><GlobalID>${UUID.randomUUID()}</GlobalID><Name>Media parcel</Name>" +
                "<Description>d</Description><OwnerID><Guid>$ownerUuid</Guid></OwnerID>" +
                "<MediaURL>http://example.invalid/clip.mp4</MediaURL>" +
                "<MusicURL>http://example.invalid/stream.ogg</MusicURL>" +
                "<Bitmap>AAAA////</Bitmap><SalePrice>500</SalePrice></LandData>"
        ).toByteArray(),
    )
    tar.add(
        "settings/region.xml",
        (
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><RegionSettings>" +
                "<General><AllowDamage>True</AllowDamage><BlockFly>True</BlockFly><AgentLimit>50</AgentLimit></General>" +
                "<GroundTextures>" +
                "<Texture1>${terrainTexIds[0]}</Texture1><Texture2>${terrainTexIds[1]}</Texture2>" +
                "<Texture3>${terrainTexIds[2]}</Texture3><Texture4>${terrainTexIds[3]}</Texture4>" +
                "<ElevationLowSW>11</ElevationLowSW><ElevationLowNW>12</ElevationLowNW>" +
                "<ElevationLowSE>13</ElevationLowSE><ElevationLowNE>14</ElevationLowNE>" +
                "<ElevationHighSW>61</ElevationHighSW><ElevationHighNW>62</ElevationHighNW>" +
                "<ElevationHighSE>63</ElevationHighSE><ElevationHighNE>64</ElevationHighNE>" +
                "</GroundTextures>" +
                "<Terrain><WaterHeight>23.5</WaterHeight><TerrainRaiseLimit>80</TerrainRaiseLimit>" +
                "<SunPosition>14.5</SunPosition></Terrain>" +
                "<Environment>eep:coastal-sunset</Environment>" +
                "<CustomModule>experimental</CustomModule>" +
                "</RegionSettings>"
        ).toByteArray(),
    )
    tar.add(
        "estates/estate_settings.xml",
        (
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><EstateSettings>" +
                "<EstateName>Harbor Estate</EstateName><EstateOwner>$ownerUuid</EstateOwner>" +
                "<AllowVoice>False</AllowVoice>" +
                "<EstateManagers><Guid>$managerUuid</Guid></EstateManagers>" +
                "<EstateBans><Guid>${UUID.randomUUID()}</Guid></EstateBans>" +
                "</EstateSettings>"
        ).toByteArray(),
    )
    val out = ByteArrayOutputStream()
    GZIPOutputStream(out).use { it.write(tar.finish()) }
    return out.toByteArray()
}

/** Realistic OpenSim 0.8 multi-parcel archive fixture with no unmapped extensions. */
private fun openSim08Fixture(): ByteArray {
    val tar = OarImporter.TarWriter()
    val ownerId = "aaaaaaaa-1111-4111-8111-111111111111"
    val terrainTex =
        listOf(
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
        "<archive major_version=\"0\" minor_version=\"8\"><creation_info><datetime>1730000000</datetime><id>harbor-1</id></creation_info><region_info><is_megaregion>false</is_megaregion><size_x>256</size_x><size_y>256</size_y></region_info></archive>"
            .toByteArray(),
    )
    tar.add(
        "settings/Harbor_Sanctuary.xml",
        (
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><RegionSettings>" +
                "<General><AllowDamage>False</AllowDamage><AllowLandResell>True</AllowLandResell>" +
                "<AllowLandJoinDivide>True</AllowLandJoinDivide>" +
                "<BlockFly>False</BlockFly><BlockLandShowInSearch>False</BlockLandShowInSearch><BlockTerraform>True</BlockTerraform>" +
                "<DisableCollisions>False</DisableCollisions><DisablePhysics>False</DisablePhysics><DisableScripts>False</DisableScripts>" +
                "<MaturityRating>0</MaturityRating><RestrictPushing>True</RestrictPushing>" +
                "<AgentLimit>64</AgentLimit><ObjectBonus>1.5</ObjectBonus></General>" +
                "<GroundTextures><Texture1>${terrainTex[0]}</Texture1><Texture2>${terrainTex[1]}</Texture2>" +
                "<Texture3>${terrainTex[2]}</Texture3><Texture4>${terrainTex[3]}</Texture4>" +
                "<ElevationLowSW>10</ElevationLowSW><ElevationLowNW>10</ElevationLowNW>" +
                "<ElevationLowSE>10</ElevationLowSE><ElevationLowNE>10</ElevationLowNE>" +
                "<ElevationHighSW>60</ElevationHighSW><ElevationHighNW>60</ElevationHighNW>" +
                "<ElevationHighSE>60</ElevationHighSE><ElevationHighNE>60</ElevationHighNE></GroundTextures>" +
                "<Terrain><WaterHeight>20.5</WaterHeight><TerrainRaiseLimit>100</TerrainRaiseLimit>" +
                "<TerrainLowerLimit>-100</TerrainLowerLimit>" +
                "<UseEstateSun>True</UseEstateSun><FixedSun>False</FixedSun><SunPosition>0</SunPosition></Terrain>" +
                "<Environment>$envAssetId</Environment></RegionSettings>"
        ).toByteArray(),
    )
    tar.add(
        "estates/estate_settings.xml",
        (
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><EstateSettings>" +
                "<EstateName>Sanctuary Estate</EstateName><EstateOwner>$ownerId</EstateOwner><ParentEstateID>1</ParentEstateID>" +
                "<PublicAccess>True</PublicAccess><AllowVoice>True</AllowVoice><AllowDirectTeleport>True</AllowDirectTeleport>" +
                "<AllowLandmark>True</AllowLandmark><AllowParcelChanges>False</AllowParcelChanges><AllowSetHome>True</AllowSetHome>" +
                "<AllowEnvironmentOverride>True</AllowEnvironmentOverride><EstateManagers /><EstateBans /></EstateSettings>"
        ).toByteArray(),
    )
    tar.add(
        "objects/Harbor_Lamp_128-128-24__$pierRootId.xml",
        (
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><SceneObjectGroup><RootPart>" +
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
                "</SceneObjectPart></RootPart><OtherParts /></SceneObjectGroup>"
        ).toByteArray(),
    )
    tar.add(
        "landdata/p-north.xml",
        (
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><LandData><GlobalID>p-north</GlobalID>" +
                "<Name>North Pier</Name><Description>Public docks</Description>" +
                "<OwnerID><Guid>$ownerId</Guid></OwnerID><MediaURL>https://harbor.invalid/info</MediaURL>" +
                "<MusicURL>https://harbor.invalid/waves.ogg</MusicURL><Bitmap>////AAAA</Bitmap></LandData>"
        ).toByteArray(),
    )
    tar.add(
        "landdata/p-south.xml",
        (
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><LandData><GlobalID>p-south</GlobalID>" +
                "<Name>South Cove</Name><Description>Quiet bay</Description>" +
                "<OwnerID><Guid>$ownerId</Guid></OwnerID><Bitmap>AAAA////</Bitmap></LandData>"
        ).toByteArray(),
    )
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
        (
            "<?xml version=\"1.0\"?><SceneObjectGroup>" +
                "<RootPart><SceneObjectPart><UUID><Guid>$missingRootId</Guid></UUID><Name>MissingRoot</Name></SceneObjectPart></RootPart>" +
                "<OtherParts><Part><SceneObjectPart><UUID><Guid>$missingChildId</Guid></UUID>" +
                "<Name>MissingChild</Name></SceneObjectPart></Part></OtherParts>" +
                "</SceneObjectGroup>"
        ).toByteArray(),
    )
    tar.add(
        "objects/Bad__$badRootId.xml",
        (
            "<?xml version=\"1.0\"?><SceneObjectGroup>" +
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
                "</SceneObjectGroup>"
        ).toByteArray(),
    )
    val out = ByteArrayOutputStream()
    GZIPOutputStream(out).use { it.write(tar.finish()) }
    return out.toByteArray()
}

private fun parametricPrimOar(): ByteArray {
    val tar = OarImporter.TarWriter()
    val id = UUID.randomUUID().toString()
    tar.add(
        "archive.xml",
        "<archive major_version=\"0\" minor_version=\"8\"><region_info><size_x>256</size_x><size_y>256</size_y></region_info></archive>"
            .toByteArray(),
    )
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

/** Streams a zero-filled asset entry into a valid .lpworld ZIP without allocating [assetSizeBytes]. */
private fun buildZeroFilledLpWorldZip(
    manifest: WorldManifest,
    assetSizeBytes: Long,
): ByteArray {
    val out = ByteArrayOutputStream()
    val zeros = ByteArray(8192)
    ZipOutputStream(out).use { zip ->
        zip.putNextEntry(ZipEntry("world.json"))
        zip.write(manifest.toJson().render().toByteArray(Charsets.UTF_8))
        zip.closeEntry()

        zip.putNextEntry(ZipEntry("assets/bomb"))
        var remaining = assetSizeBytes
        while (remaining > 0L) {
            val chunk = minOf(zeros.size.toLong(), remaining).toInt()
            zip.write(zeros, 0, chunk)
            remaining -= chunk
        }
        zip.closeEntry()
    }
    return out.toByteArray()
}

private fun buildLpWorldZip(
    worldJson: String,
    sceneJson: String,
): ByteArray {
    val out = ByteArrayOutputStream()
    ZipOutputStream(out).use { zip ->
        zip.putNextEntry(ZipEntry("world.json"))
        zip.write(worldJson.toByteArray(Charsets.UTF_8))
        zip.closeEntry()
        zip.putNextEntry(ZipEntry("scene.json"))
        zip.write(sceneJson.toByteArray(Charsets.UTF_8))
        zip.closeEntry()
    }
    return out.toByteArray()
}

/** Streams a zero-filled asset entry into a valid .oar tar.gz without allocating [assetSizeBytes]. */
private fun buildZeroFilledOarTarGz(assetSizeBytes: Long): ByteArray {
    val out = ByteArrayOutputStream()
    val zeros = ByteArray(8192)
    GZIPOutputStream(out).use { gz ->
        fun writeHeader(
            name: String,
            size: Long,
        ) {
            val h = ByteArray(512)

            fun put(
                off: Int,
                s: String,
            ) {
                s.toByteArray().copyInto(h, off)
            }
            put(0, name)
            put(100, "0000644\u0000")
            put(108, "0000000\u0000")
            put(116, "0000000\u0000")
            put(124, "%011o\u0000".format(size))
            put(136, "%011o\u0000".format(1700000000L))
            h[156] = '0'.code.toByte()
            put(257, "ustar\u000000")
            for (i in 148 until 156) h[i] = ' '.code.toByte()
            put(148, "%06o\u0000 ".format(h.sumOf { it.toInt() and 0xFF }))
            gz.write(h)
        }
        val archiveXml = "<archive major_version=\"0\" minor_version=\"8\"/>".toByteArray()
        writeHeader("archive.xml", archiveXml.size.toLong())
        gz.write(archiveXml)
        val xmlPad = ((512 - archiveXml.size % 512) % 512)
        if (xmlPad > 0) gz.write(zeros, 0, xmlPad)

        writeHeader("assets/bomb_asset.bin", assetSizeBytes)
        var remaining = assetSizeBytes
        while (remaining > 0L) {
            val chunk = minOf(zeros.size.toLong(), remaining).toInt()
            gz.write(zeros, 0, chunk)
            remaining -= chunk
        }
        val assetPad = ((512L - (assetSizeBytes % 512L)) % 512L).toInt()
        if (assetPad > 0) gz.write(zeros, 0, assetPad)

        gz.write(zeros, 0, 1024)
    }
    return out.toByteArray()
}

private fun buildMultiEntryTarGz(entries: List<Pair<String, ByteArray>>): ByteArray {
    val tar = OarImporter.TarWriter()
    for ((name, data) in entries) tar.add(name, data)
    val out = ByteArrayOutputStream()
    GZIPOutputStream(out).use { it.write(tar.finish()) }
    return out.toByteArray()
}

private fun xmlEdgeCasesOar(): ByteArray {
    val tar = OarImporter.TarWriter()
    val rootId = UUID.randomUUID().toString()
    val childId = UUID.randomUUID().toString()
    tar.add(
        "archive.xml",
        "<archive major_version=\"0\" minor_version=\"8\"><region_info><size_x>256</size_x><size_y>256</size_y></region_info></archive>"
            .toByteArray(),
    )
    // Includes UTF-8 BOM, attributes, self-closing tags, nested duplicate <Scale>, direct <OtherParts><SceneObjectPart>,
    // standard + numeric entities, unmapped non-default fields, and default/empty fields that must not be falsely flagged.
    val xml =
        "\uFEFF" + """<?xml version="1.0" encoding="utf-8"?>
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

    fun writeRawHeader(
        name: String,
        typeFlag: Char,
        data: ByteArray,
    ) {
        val h = ByteArray(512)

        fun put(
            off: Int,
            maxLen: Int,
            s: String,
        ) {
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

    fun paxRec(
        key: String,
        value: String,
    ): ByteArray {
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

private fun singleTerrainOar(
    terrainPath: String,
    terrainBytes: ByteArray,
    size: Int,
): ByteArray {
    val tar = OarImporter.TarWriter()
    tar.add(
        "archive.xml",
        "<archive major_version=\"0\" minor_version=\"8\"><region_info><size_x>$size</size_x><size_y>$size</size_y></region_info></archive>"
            .toByteArray(),
    )
    tar.add(terrainPath, terrainBytes)
    val out = ByteArrayOutputStream()
    GZIPOutputStream(out).use { it.write(tar.finish()) }
    return out.toByteArray()
}

private fun readFloat32s(bytes: ByteArray): FloatArray {
    val buf = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
    return FloatArray(bytes.size / 4) { buf.getFloat() }
}

/** Builds raw tar.gz bytes bypassing TarWriter validation so importOar defenses can be tested. */
private fun buildRawTarGz(entries: List<Pair<String, ByteArray>>): ByteArray {
    val tarOut = ByteArrayOutputStream()
    for ((name, data) in entries) {
        val h = ByteArray(512)

        fun put(
            off: Int,
            s: String,
        ) {
            s.toByteArray(Charsets.UTF_8).copyInto(h, off)
        }
        put(0, name)
        put(100, "0000644\u0000")
        put(108, "0000000\u0000")
        put(116, "0000000\u0000")
        put(124, "%011o\u0000".format(data.size))
        put(136, "%011o\u0000".format(1700000000L))
        h[156] = '0'.code.toByte()
        put(257, "ustar\u000000")
        for (i in 148 until 156) h[i] = ' '.code.toByte()
        put(148, "%06o\u0000 ".format(h.sumOf { it.toInt() and 0xFF }))
        tarOut.write(h)
        tarOut.write(data)
        tarOut.write(ByteArray((512 - data.size % 512) % 512))
    }
    tarOut.write(ByteArray(1024))
    val gzOut = ByteArrayOutputStream()
    GZIPOutputStream(gzOut).use { it.write(tarOut.toByteArray()) }
    return gzOut.toByteArray()
}

private fun uuidBytes(uuid: String): ByteArray {
    val parsed = UUID.fromString(uuid)
    return ByteBuffer
        .allocate(16)
        .order(ByteOrder.BIG_ENDIAN)
        .putLong(parsed.mostSignificantBits)
        .putLong(parsed.leastSignificantBits)
        .array()
}

private fun encodeFaceBitfield(bits: Long): ByteArray {
    require(bits > 0L)
    val chunks = mutableListOf<Int>()
    var v = bits
    while (v > 0L) {
        chunks += (v and 0x7FL).toInt()
        v = v ushr 7
    }
    chunks.reverse()
    return ByteArray(chunks.size) { idx ->
        val b = chunks[idx]
        if (idx < chunks.lastIndex) (b or 0x80).toByte() else b.toByte()
    }
}

private fun encodeTextureEntry(
    defaultUuid: String,
    overrides: List<Pair<Long, String>> = emptyList(),
): String {
    val out = ByteArrayOutputStream()
    out.write(uuidBytes(defaultUuid))
    for ((faceBits, uuid) in overrides) {
        out.write(encodeFaceBitfield(faceBits))
        out.write(uuidBytes(uuid))
    }
    out.write(0) // 0x00 face-override terminator
    return Base64.getEncoder().encodeToString(out.toByteArray())
}

private fun pngHeader(
    width: Int,
    height: Int,
): ByteArray =
    ByteBuffer
        .allocate(24)
        .order(ByteOrder.BIG_ENDIAN)
        .put(byteArrayOf(0x89.toByte(), 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A))
        .putInt(13)
        .put("IHDR".toByteArray())
        .putInt(width)
        .putInt(height)
        .array()

private fun j2cHeader(
    width: Int,
    height: Int,
    xOffset: Int = 0,
    yOffset: Int = 0,
): ByteArray =
    ByteBuffer
        .allocate(24)
        .order(ByteOrder.BIG_ENDIAN)
        .put(byteArrayOf(0xFF.toByte(), 0x4F, 0xFF.toByte(), 0x51))
        .putShort(38) // Lsiz
        .putShort(0) // Rsiz
        .putInt(width + xOffset) // Xsiz
        .putInt(height + yOffset) // Ysiz
        .putInt(xOffset) // XOsiz
        .putInt(yOffset) // YOsiz
        .array()

private fun jp2Header(
    width: Int,
    height: Int,
): ByteArray {
    val ihdr =
        ByteBuffer
            .allocate(22)
            .order(ByteOrder.BIG_ENDIAN)
            .putInt(22)
            .put("ihdr".toByteArray())
            .putInt(height) // JP2 ihdr: height first
            .putInt(width) // then width
            .putShort(3) // num components
            .put(7) // bpc
            .put(7) // compression
            .put(0) // colorspace unknown
            .put(0) // ipr
            .array()
    val jp2h =
        ByteBuffer
            .allocate(8 + ihdr.size)
            .order(ByteOrder.BIG_ENDIAN)
            .putInt(8 + ihdr.size)
            .put("jp2h".toByteArray())
            .put(ihdr)
            .array()
    val sig = byteArrayOf(0x00, 0x00, 0x00, 0x0C, 0x6A, 0x50, 0x20, 0x20, 0x0D, 0x0A, 0x87.toByte(), 0x0A)
    return sig + jp2h
}

private fun ktx2Header(
    width: Int,
    height: Int,
): ByteArray =
    ByteBuffer
        .allocate(28)
        .order(ByteOrder.LITTLE_ENDIAN)
        .put(byteArrayOf(0xAB.toByte(), 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB.toByte(), 0x0D, 0x0A, 0x1A, 0x0A))
        .putInt(37) // vkFormat (R8G8B8A8_UNORM)
        .putInt(1) // typeSize
        .putInt(width)
        .putInt(height)
        .array()

private fun verifyLpWorldArchiveLimitsAndTextures(
    tmpDir: File,
    classic: WorldManifest,
    scene: WorldScene,
    validTexturesPkg: LpWorldPackage,
    oversizedCases: List<Pair<String, ByteArray>>,
) {
    val archiveManifestBytes = classic.toJson().render().toByteArray(Charsets.UTF_8)
    val archiveSceneBytes = scene.toJson().render().toByteArray(Charsets.UTF_8)

    val dupArchiveFile =
        File(tmpDir, "dup.lpworld").apply {
            writeBytes(
                rawZip(
                    "world.json" to archiveManifestBytes,
                    "assets/dup" to byteArrayOf(1),
                    "assets\\dup" to byteArrayOf(2),
                ),
            )
        }
    checkThrows("archive open: rejects duplicate normalized entry paths", "duplicate") {
        LpWorldArchive.open(dupArchiveFile).use { }
    }

    val cappedArchiveFile =
        File(tmpDir, "capped.lpworld").apply {
            writeBytes(
                rawZip(
                    "world.json" to archiveManifestBytes,
                    "scene.json" to archiveSceneBytes,
                    "assets/big" to ByteArray(2048) { (it * 31).toByte() },
                ),
            )
        }
    checkThrows("archive open: rejects entry count exceeding maxEntries") {
        LpWorldArchive.open(cappedArchiveFile, ArchiveLimits(maxEntries = 2)).use { }
    }
    checkThrows("archive open: rejects oversized asset entry exceeding maxEntryBytes") {
        LpWorldArchive.open(cappedArchiveFile, ArchiveLimits(maxEntryBytes = 1024)).use { }
    }
    checkThrows("archive open: rejects archive exceeding maxTotalBytes") {
        LpWorldArchive.open(cappedArchiveFile, ArchiveLimits(maxTotalBytes = 1500)).use { }
    }

    val bigManifestFile =
        File(tmpDir, "big-manifest.lpworld").apply {
            val paddedManifest =
                classic
                    .copy(description = "x".repeat(4096))
                    .toJson()
                    .render()
                    .toByteArray(Charsets.UTF_8)
            writeBytes(rawZip("world.json" to paddedManifest))
        }
    checkThrows("archive open: rejects oversized world.json exceeding maxEntryBytes") {
        LpWorldArchive.open(bigManifestFile, ArchiveLimits(maxEntryBytes = 1024)).use { }
    }

    val bigSceneFile =
        File(tmpDir, "big-scene.lpworld").apply {
            val bigScene =
                WorldScene(
                    objects = (1..30).map { i -> WorldObject("obj-$i", "Object $i", listOf(10.0, 10.0, 25.0)) },
                ).toJson().render().toByteArray(Charsets.UTF_8)
            writeBytes(rawZip("world.json" to archiveManifestBytes, "scene.json" to bigScene))
        }
    checkThrows("archive open: rejects oversized scene.json exceeding maxEntryBytes") {
        LpWorldArchive
            .open(
                bigSceneFile,
                ArchiveLimits(maxEntryBytes = maxOf(archiveManifestBytes.size.toLong() + 32L, 1024L)),
            ).use { }
    }

    val bombArchiveFile =
        File(tmpDir, "bomb.lpworld").apply {
            writeBytes(
                rawZip(
                    "world.json" to archiveManifestBytes,
                    "assets/bomb" to ByteArray(2 * 1024 * 1024), // 2 MiB zeros -> >100x compression ratio
                ),
            )
        }
    checkThrows("archive open: rejects compression-ratio decompression bomb") {
        LpWorldArchive.open(bombArchiveFile).use { }
    }
    java.util.zip.ZipFile(bombArchiveFile).use { zf ->
        val bombEntry = zf.getEntry("assets/bomb")
        val unknownSizeBudget = ArchiveBudget(ArchiveLimits.DEFAULT) { maxOf(1L, bombArchiveFile.length()) }
        checkThrows("archive open: bounded unknown-size measurement rejects decompression bomb") {
            LpWorldArchive.measureEntrySizeBounded(zf, bombEntry, "assets/bomb", unknownSizeBudget, ByteArray(8192))
        }
    }

    val validTexArchiveFile =
        File(tmpDir, "valid-textures.lpworld").apply {
            outputStream().use { validTexturesPkg.writeTo(it) }
        }
    LpWorldArchive.open(validTexArchiveFile).use { archive ->
        val contents1 = archive.contents()
        val contents2 = archive.contents()
        val rep = archive.validate()
        check(
            "archive texture validation: valid 2048px PNG/JP2/J2C/KTX2 match in-memory package and pass with zero warnings",
            contents1 == validTexturesPkg.contents() &&
                contents1.textureDimensions == contents2.textureDimensions &&
                rep.ok &&
                rep.warnings.isEmpty() &&
                rep.toSummary().headline == "Valid - Flip-phone ready" &&
                "texture-bounds" !in rep.unverifiedChecks.map { it.code },
            rep.render(),
        )
    }
    for ((label, headerBytes) in oversizedCases) {
        val badTexArchiveFile =
            File(tmpDir, "bad-tex-$label.lpworld").apply {
                val badTexPkg =
                    LpWorldPackage(
                        classic,
                        WorldScene(listOf(WorldObject("o-$label", "Obj", listOf(128.0, 128.0, 25.0), assetRefs = listOf(label)))),
                        mapOf("assets/$label" to headerBytes, "map.png" to byteArrayOf(1)),
                    )
                outputStream().use { badTexPkg.writeTo(it) }
            }
        LpWorldArchive.open(badTexArchiveFile).use { archive ->
            val rep = archive.validate()
            check(
                "archive texture validation: rejects oversized/invalid texture ($label)",
                rep.errors.any { it.code == "texture-size" },
                rep.render(),
            )
        }
    }
}

private fun runOarMaturityTests() {
    for ((rawRating, expectedMaturity) in listOf(0 to MaturityRating.G, 1 to MaturityRating.M, 2 to MaturityRating.A)) {
        val oarPkg =
            LpWorldPackage(
                manifest =
                    WorldManifest(
                        id = "oar-maturity-$rawRating",
                        kind = WorldKind.CLASSIC,
                        title = "OAR Maturity $rawRating",
                        classic = ClassicSpec(regionSettings = RegionSettings(maturityRating = rawRating)),
                    ),
                scene = WorldScene(),
            )
        val (oarBytes, _) = OarImporter.exportOar(oarPkg)
        val reimported = OarImporter.importOar(oarBytes, "OAR Maturity $rawRating")
        check(
            "OAR import maps MaturityRating $rawRating to $expectedMaturity",
            reimported.pkg.manifest.maturity == expectedMaturity,
            "got ${reimported.pkg.manifest.maturity}",
        )
    }
}

private fun runProceduralAndXmlEscapeTests(classic: WorldManifest) {
    // 12. Optional .kkrieger-inspired procedural generator block: round-trip, backward compat, and validator guardrails.
    run {
        val sampleProcedural =
            ProceduralSpec(
                version = 1,
                seed = "18446744073709551615",
                budgets =
                    ProceduralBudgets(
                        maxVertices = 250_000,
                        maxTextureResolution = 1024,
                        maxInstances = 4096,
                        maxOperators = 32,
                    ),
                operators =
                    listOf(
                        ProceduralOperator(
                            id = "base_noise",
                            kind = ProceduralOperatorKind.TERRAIN,
                            op = "fbm_heightfield",
                            inputs = emptyList(),
                            params =
                                mapOf(
                                    "octaves" to ProceduralParam.Num(5.0),
                                    "frequency" to ProceduralParam.Num(0.015),
                                    "amplitude" to ProceduralParam.Num(32.0),
                                ),
                        ),
                        ProceduralOperator(
                            id = "ridge_mask",
                            kind = ProceduralOperatorKind.TERRAIN,
                            op = "ridged_multifractal",
                            inputs = listOf("base_noise"),
                            params = mapOf("gain" to ProceduralParam.Num(0.5)),
                        ),
                        ProceduralOperator(
                            id = "eroded_height",
                            kind = ProceduralOperatorKind.TERRAIN,
                            op = "hydraulic_erosion",
                            inputs = listOf("base_noise", "ridge_mask"), // diamond DAG
                            params =
                                mapOf(
                                    "iterations" to ProceduralParam.Num(1000.0),
                                    "talusAngle" to ProceduralParam.Num(0.75),
                                ),
                        ),
                        ProceduralOperator(
                            id = "stone_albedo",
                            kind = ProceduralOperatorKind.MATERIAL,
                            op = "cellular_stone",
                            inputs = emptyList(),
                            params =
                                mapOf(
                                    "scale" to ProceduralParam.Num(8.0),
                                    "palette" to ProceduralParam.Str("coastal_granite"),
                                    "tint" to ProceduralParam.Vec(listOf(0.85, 0.82, 0.78, 1.0)),
                                ),
                        ),
                        ProceduralOperator(
                            id = "harbor_keep",
                            kind = ProceduralOperatorKind.ARCHITECTURE,
                            op = "modular_bastion",
                            inputs = listOf("eroded_height", "stone_albedo"),
                            params =
                                mapOf(
                                    "floors" to ProceduralParam.Num(3.0),
                                    "footprint" to ProceduralParam.Vec(listOf(24.0, 24.0)),
                                    "crenellations" to ProceduralParam.Bool(true),
                                ),
                        ),
                    ),
                outputs =
                    ProceduralOutputs(
                        terrainHeightmap = "eroded_height",
                        architectureMeshes = listOf("harbor_keep"),
                        materials = mapOf("slot_stone" to "stone_albedo"),
                    ),
            )

        val procManifest = classic.copy(procedural = sampleProcedural)
        val procJsonText = procManifest.toJson().render()
        val procBack = WorldManifest.fromJson(Json.parse(procJsonText))
        check("procedural: manifest JSON round-trip preserves full graph", procBack == procManifest, "$procBack")

        // .lpworld zip package round-trip + clean validation (including no false 'empty' warning).
        val procPkg = LpWorldPackage(procManifest, WorldScene(), mapOf("map.png" to byteArrayOf(1)))
        val procReread = LpWorldPackage.fromBytes(procPkg.toBytes())
        check("procedural: lpworld zip round-trip preserves procedural spec", procReread.manifest.procedural == sampleProcedural)
        val procReport = procReread.validate()
        check(
            "procedural: valid diamond DAG package validates clean without empty warning",
            procReport.ok && procReport.warnings.none { it.code == "empty" || it.code.startsWith("procedural") },
            procReport.render(),
        )

        // Backward compatibility: absent or null procedural field deserializes to null and is omitted on render.
        val legacyNoProc =
            WorldManifest.fromJson(
                Json.parse("""{"format":1,"id":"legacy-np","kind":"classic","title":"NoProc","classic":{"regionSize":[256,256]}}"""),
            )
        check("procedural: absent field defaults to null", legacyNoProc.procedural == null)
        check("procedural: null procedural omitted on render", !legacyNoProc.toJson().render().contains("\"procedural\""))
        val nullProc =
            WorldManifest.fromJson(
                Json.parse(
                    """{"format":1,"id":"legacy-null","kind":"classic","title":"NullProc","classic":{"regionSize":[256,256]},"procedural":null}""",
                ),
            )
        check("procedural: explicit null field deserializes to null", nullProc.procedural == null)

        // Numeric seed tolerance in fromJson.
        val numericSeedManifest =
            WorldManifest.fromJson(
                Json.parse(
                    """{"format":1,"id":"num-seed","kind":"classic","title":"NumSeed","classic":{"regionSize":[256,256]},"procedural":{"version":1,"seed":42,"operators":[]}}""",
                ),
            )
        check("procedural: numeric seed normalized to decimal string", numericSeedManifest.procedural?.seed == "42")

        // Helper for procedural validation errors.
        fun procErrors(spec: ProceduralSpec): Set<String> =
            WorldValidator
                .validate(
                    PackageContents(manifest = classic.copy(procedural = spec), hasMapTile = true),
                ).errors
                .map { it.code }
                .toSet()

        // Version & seed checks.
        check("procedural validator: unsupported version rejected", "procedural-version" in procErrors(sampleProcedural.copy(version = 2)))
        check("procedural validator: zero version rejected", "procedural-version" in procErrors(sampleProcedural.copy(version = 0)))
        check("procedural validator: blank seed rejected", "procedural-seed" in procErrors(sampleProcedural.copy(seed = "")))
        check("procedural validator: negative seed rejected", "procedural-seed" in procErrors(sampleProcedural.copy(seed = "-5")))
        check("procedural validator: non-numeric seed rejected", "procedural-seed" in procErrors(sampleProcedural.copy(seed = "abc")))
        check(
            "procedural validator: u64 overflow seed rejected",
            "procedural-seed" in procErrors(sampleProcedural.copy(seed = "18446744073709551616")),
        )

        // Budget checks.
        check(
            "procedural validator: maxVertices > cap rejected",
            "procedural-budget" in
                procErrors(sampleProcedural.copy(budgets = ProceduralBudgets(maxVertices = ProceduralLimits.MAX_VERTICES + 1))),
        )
        check(
            "procedural validator: maxVertices <= 0 rejected",
            "procedural-budget" in procErrors(sampleProcedural.copy(budgets = ProceduralBudgets(maxVertices = 0))),
        )
        check(
            "procedural validator: maxTextureResolution > cap rejected",
            "procedural-budget" in
                procErrors(
                    sampleProcedural.copy(
                        budgets =
                            ProceduralBudgets(
                                maxTextureResolution =
                                    ProceduralLimits.MAX_TEXTURE_RESOLUTION + 1,
                            ),
                    ),
                ),
        )
        check(
            "procedural validator: maxInstances > cap rejected",
            "procedural-budget" in
                procErrors(sampleProcedural.copy(budgets = ProceduralBudgets(maxInstances = ProceduralLimits.MAX_INSTANCES + 1))),
        )
        check(
            "procedural validator: maxOperators > cap rejected",
            "procedural-budget" in
                procErrors(sampleProcedural.copy(budgets = ProceduralBudgets(maxOperators = ProceduralLimits.MAX_OPERATORS + 1))),
        )
        check(
            "procedural validator: operators exceeding declared budgets.maxOperators rejected",
            "procedural-budget" in procErrors(sampleProcedural.copy(budgets = ProceduralBudgets(maxOperators = 2))),
        )

        // Hard operator count cap.
        val tooManyOps =
            List(ProceduralLimits.MAX_OPERATORS + 1) { i ->
                ProceduralOperator(id = "n$i", kind = ProceduralOperatorKind.TERRAIN, op = "flat")
            }
        check(
            "procedural validator: operators exceeding hard cap rejected",
            "procedural-operators" in procErrors(ProceduralSpec(seed = "1", operators = tooManyOps)),
        )

        // Node ID & op name checks.
        check(
            "procedural validator: blank operator id rejected",
            "procedural-id" in
                procErrors(ProceduralSpec(seed = "1", operators = listOf(ProceduralOperator("", ProceduralOperatorKind.TERRAIN, "fbm")))),
        )
        check(
            "procedural validator: invalid operator id chars rejected",
            "procedural-id" in
                procErrors(
                    ProceduralSpec(seed = "1", operators = listOf(ProceduralOperator("bad id!", ProceduralOperatorKind.TERRAIN, "fbm"))),
                ),
        )
        check(
            "procedural validator: duplicate operator id rejected",
            "procedural-id" in
                procErrors(
                    ProceduralSpec(
                        seed = "1",
                        operators =
                            listOf(
                                ProceduralOperator("dup", ProceduralOperatorKind.TERRAIN, "fbm"),
                                ProceduralOperator("dup", ProceduralOperatorKind.MATERIAL, "stone"),
                            ),
                    ),
                ),
        )
        check(
            "procedural validator: invalid op name rejected",
            "procedural-op" in
                procErrors(
                    ProceduralSpec(seed = "1", operators = listOf(ProceduralOperator("n1", ProceduralOperatorKind.TERRAIN, "Bad Op"))),
                ),
        )

        // Unknown input references.
        check(
            "procedural validator: unknown input reference rejected",
            "procedural-input" in
                procErrors(
                    ProceduralSpec(
                        seed = "1",
                        operators =
                            listOf(
                                ProceduralOperator("n1", ProceduralOperatorKind.TERRAIN, "erode", inputs = listOf("missing_node")),
                            ),
                    ),
                ),
        )

        // Cycle detection: self-cycle, 2-node cycle, 3-node cycle.
        check(
            "procedural validator: self-cycle rejected",
            "procedural-cycle" in
                procErrors(
                    ProceduralSpec(
                        seed = "1",
                        operators = listOf(ProceduralOperator("a", ProceduralOperatorKind.TERRAIN, "erode", inputs = listOf("a"))),
                    ),
                ),
        )
        check(
            "procedural validator: 2-node cycle rejected",
            "procedural-cycle" in
                procErrors(
                    ProceduralSpec(
                        seed = "1",
                        operators =
                            listOf(
                                ProceduralOperator("a", ProceduralOperatorKind.TERRAIN, "erode", inputs = listOf("b")),
                                ProceduralOperator("b", ProceduralOperatorKind.TERRAIN, "erode", inputs = listOf("a")),
                            ),
                    ),
                ),
        )
        check(
            "procedural validator: 3-node cycle rejected",
            "procedural-cycle" in
                procErrors(
                    ProceduralSpec(
                        seed = "1",
                        operators =
                            listOf(
                                ProceduralOperator("a", ProceduralOperatorKind.TERRAIN, "erode", inputs = listOf("b")),
                                ProceduralOperator("b", ProceduralOperatorKind.TERRAIN, "erode", inputs = listOf("c")),
                                ProceduralOperator("c", ProceduralOperatorKind.TERRAIN, "erode", inputs = listOf("a")),
                            ),
                    ),
                ),
        )

        // Non-finite and malformed parameter checks.
        check(
            "procedural validator: NaN param rejected",
            "procedural-param" in
                procErrors(
                    ProceduralSpec(
                        seed = "1",
                        operators =
                            listOf(
                                ProceduralOperator(
                                    "a",
                                    ProceduralOperatorKind.TERRAIN,
                                    "fbm",
                                    params =
                                        mapOf("amp" to ProceduralParam.Num(Double.NaN)),
                                ),
                            ),
                    ),
                ),
        )
        check(
            "procedural validator: +Inf param rejected",
            "procedural-param" in
                procErrors(
                    ProceduralSpec(
                        seed = "1",
                        operators =
                            listOf(
                                ProceduralOperator(
                                    "a",
                                    ProceduralOperatorKind.TERRAIN,
                                    "fbm",
                                    params =
                                        mapOf("amp" to ProceduralParam.Num(Double.POSITIVE_INFINITY)),
                                ),
                            ),
                    ),
                ),
        )
        check(
            "procedural validator: -Inf in vector param rejected",
            "procedural-param" in
                procErrors(
                    ProceduralSpec(
                        seed = "1",
                        operators =
                            listOf(
                                ProceduralOperator(
                                    "a",
                                    ProceduralOperatorKind.TERRAIN,
                                    "fbm",
                                    params =
                                        mapOf("v" to ProceduralParam.Vec(listOf(1.0, Double.NEGATIVE_INFINITY))),
                                ),
                            ),
                    ),
                ),
        )
        check(
            "procedural validator: empty vector param rejected",
            "procedural-param" in
                procErrors(
                    ProceduralSpec(
                        seed = "1",
                        operators =
                            listOf(
                                ProceduralOperator(
                                    "a",
                                    ProceduralOperatorKind.TERRAIN,
                                    "fbm",
                                    params =
                                        mapOf("v" to ProceduralParam.Vec(emptyList())),
                                ),
                            ),
                    ),
                ),
        )
        check(
            "procedural validator: control char in string param rejected",
            "procedural-param" in
                procErrors(
                    ProceduralSpec(
                        seed = "1",
                        operators =
                            listOf(
                                ProceduralOperator(
                                    "a",
                                    ProceduralOperatorKind.MATERIAL,
                                    "stone",
                                    params =
                                        mapOf("p" to ProceduralParam.Str("bad\nval")),
                                ),
                            ),
                    ),
                ),
        )

        // Output binding checks: unknown node, kind mismatch, duplicate mesh output, invalid material slot.
        check(
            "procedural validator: unknown terrainHeightmap output rejected",
            "procedural-output" in procErrors(sampleProcedural.copy(outputs = ProceduralOutputs(terrainHeightmap = "ghost"))),
        )
        check(
            "procedural validator: wrong-kind terrainHeightmap output rejected",
            "procedural-output" in procErrors(sampleProcedural.copy(outputs = ProceduralOutputs(terrainHeightmap = "stone_albedo"))),
        )
        check(
            "procedural validator: wrong-kind architectureMeshes output rejected",
            "procedural-output" in
                procErrors(sampleProcedural.copy(outputs = ProceduralOutputs(architectureMeshes = listOf("eroded_height")))),
        )
        check(
            "procedural validator: duplicate architectureMeshes output rejected",
            "procedural-output" in
                procErrors(sampleProcedural.copy(outputs = ProceduralOutputs(architectureMeshes = listOf("harbor_keep", "harbor_keep")))),
        )
        check(
            "procedural validator: wrong-kind materials output rejected",
            "procedural-output" in
                procErrors(sampleProcedural.copy(outputs = ProceduralOutputs(materials = mapOf("slot_a" to "harbor_keep")))),
        )
        check(
            "procedural validator: invalid materials slot key rejected",
            "procedural-output" in
                procErrors(sampleProcedural.copy(outputs = ProceduralOutputs(materials = mapOf("bad slot!" to "stone_albedo")))),
        )

        // Warning when operators declared without any outputs.
        val noOutputsReport =
            WorldValidator.validate(
                PackageContents(
                    manifest = classic.copy(procedural = sampleProcedural.copy(outputs = ProceduralOutputs())),
                    hasMapTile = true,
                ),
            )
        check(
            "procedural validator: warns when operators have no outputs",
            noOutputsReport.ok && noOutputsReport.warnings.any { it.code == "procedural-outputs" },
            noOutputsReport.render(),
        )

        // Decoder rejects malformed procedural JSON.
        checkThrows("procedural decode: non-object procedural rejected", "procedural") {
            WorldManifest.fromJson(Json.parse("""{"kind":"classic","procedural":123}"""))
        }
        checkThrows("procedural decode: unknown operator kind rejected", "kind") {
            WorldManifest.fromJson(
                Json.parse(
                    """{"kind":"classic","procedural":{"version":1,"seed":"1","operators":[{"id":"a","kind":"audio","op":"synth"}]}}""",
                ),
            )
        }
        checkThrows("procedural decode: nested object param rejected", "param") {
            WorldManifest.fromJson(
                Json.parse(
                    """{"kind":"classic","procedural":{"version":1,"seed":"1","operators":[{"id":"a","kind":"terrain","op":"fbm","params":{"bad":{"nested":1}}}]}}""",
                ),
            )
        }
        checkThrows("procedural decode: fractional budget rejected", "maxVertices") {
            WorldManifest.fromJson(
                Json.parse("""{"kind":"classic","procedural":{"version":1,"seed":"1","budgets":{"maxVertices":12.5},"operators":[]}}"""),
            )
        }
    }

    // XmlEscape round-trip and LlsdXml.encodeGltfMaterial entity escaping.
    run {
        val raw = """A & B <tag attr="val"> "quoted""""
        val escaped = XmlEscape.escape(raw)
        check(
            "XmlEscape.escape encodes &, <, >, and \"",
            escaped == "A &amp; B &lt;tag attr=&quot;val&quot;&gt; &quot;quoted&quot;",
            escaped,
        )
        check("XmlEscape round-trip restores &, <, >, and \"", XmlEscape.unescape(escaped) == raw, XmlEscape.unescape(escaped))

        val preEscaped = "&lt;div&gt; &quot;a &amp; b&quot; &amp;lt;"
        val doubleEscaped = XmlEscape.escape(preEscaped)
        check(
            "XmlEscape.escape escapes pre-escaped entities without mangling",
            doubleEscaped == "&amp;lt;div&amp;gt; &amp;quot;a &amp;amp; b&amp;quot; &amp;amp;lt;",
            doubleEscaped,
        )
        check(
            "XmlEscape.unescape preserves pre-escaped entities on round-trip",
            XmlEscape.unescape(doubleEscaped) == preEscaped,
            XmlEscape.unescape(doubleEscaped),
        )
        check("XmlEscape.unescape decodes &amp;lt; to &lt;", XmlEscape.unescape("&amp;lt;") == "&lt;", XmlEscape.unescape("&amp;lt;"))
        check(
            "XmlEscape.unescape decodes &amp;quot; to &quot;",
            XmlEscape.unescape("&amp;quot;") == "&quot;",
            XmlEscape.unescape("&amp;quot;"),
        )
        check("XmlEscape empty and plain strings unchanged", XmlEscape.escape("") == "" && XmlEscape.unescape("plain") == "plain")

        val gltfJson = """{"name":"A & B <mesh> \"1\""}"""
        val llsdXml = LlsdXml.encodeGltfMaterial(gltfJson).decodeToString()
        check(
            "LlsdXml.encodeGltfMaterial escapes quotes and XML entities",
            llsdXml.contains("&quot;name&quot;:&quot;A &amp; B &lt;mesh&gt; \\&quot;1\\&quot;&quot;"),
            llsdXml,
        )
        val doc =
            DocumentBuilderFactory
                .newInstance()
                .newDocumentBuilder()
                .parse(ByteArrayInputStream(llsdXml.encodeToByteArray()))
        val strings = doc.getElementsByTagName("string")
        val decodedData = strings.item(strings.length - 1).textContent
        check("LlsdXml.encodeGltfMaterial XML parses back to original JSON", decodedData == gltfJson, decodedData)
    }
}

private fun runBase64Tests() {
    // Empty and whitespace-only inputs.
    check("PureBase64.encode empty", PureBase64.encode(ByteArray(0)) == "")
    check("PureBase64.decode empty", PureBase64.decode("").isEmpty())
    check("PureBase64.decode ASCII whitespace-only", PureBase64.decode(" \t\r\n ").isEmpty())
    check("TextureEntryDecoder.decodeBase64 empty", TextureEntryDecoder.decodeBase64("")?.isEmpty() == true)
    check(
        "TextureEntryDecoder.decodeBase64 ASCII whitespace-only",
        TextureEntryDecoder.decodeBase64(" \t\r\n ")?.isEmpty() == true,
    )

    // RFC 4648 1-, 2-, and 3-byte padding vectors.
    val vectors =
        listOf(
            "f" to "Zg==",
            "fo" to "Zm8=",
            "foo" to "Zm9v",
            "foob" to "Zm9vYg==",
            "fooba" to "Zm9vYmE=",
            "foobar" to "Zm9vYmFy",
        )
    for ((plain, expectedB64) in vectors) {
        val raw = plain.encodeToByteArray()
        val encoded = PureBase64.encode(raw)
        check("PureBase64.encode('$plain')", encoded == expectedB64, "got='$encoded'")
        check("PureBase64.decode('$expectedB64')", PureBase64.decode(expectedB64).contentEquals(raw))
        check(
            "TextureEntryDecoder.decodeBase64('$expectedB64')",
            TextureEntryDecoder.decodeBase64(expectedB64)?.contentEquals(raw) == true,
        )
    }

    // Full 0x00..0xFF binary round-trip.
    val allBytes = ByteArray(256) { it.toByte() }
    val allBytesEncoded = PureBase64.encode(allBytes)
    check(
        "PureBase64.encode matches java.util.Base64 for 0x00..0xFF",
        allBytesEncoded == Base64.getEncoder().encodeToString(allBytes),
    )
    check("PureBase64.decode round-trips 0x00..0xFF", PureBase64.decode(allBytesEncoded).contentEquals(allBytes))
    check(
        "TextureEntryDecoder.decodeBase64 round-trips 0x00..0xFF",
        TextureEntryDecoder.decodeBase64(allBytesEncoded)?.contentEquals(allBytes) == true,
    )

    // ASCII whitespace (' ', '\n', '\r', '\t') is ignored during decode.
    val withAsciiWs = " \tZm9v\r\nYmFy \n"
    val foobarBytes = "foobar".encodeToByteArray()
    check("PureBase64.decode strips ASCII whitespace", PureBase64.decode(withAsciiWs).contentEquals(foobarBytes))
    check(
        "TextureEntryDecoder.decodeBase64 strips ASCII whitespace",
        TextureEntryDecoder.decodeBase64(withAsciiWs)?.contentEquals(foobarBytes) == true,
    )

    // Invalid inputs: mid-string padding, malformed padding, non-zero trailing pad bits,
    // invalid characters, invalid lengths, and non-ASCII Unicode whitespace.
    val invalidInputs =
        listOf(
            "mid-string-double-pad" to "AA==AA==",
            "mid-string-single-pad" to "AAA=AAAA",
            "single-pad-char" to "=",
            "double-pad-only" to "==",
            "triple-pad-only" to "===",
            "quad-pad-only" to "====",
            "three-pad-chars" to "A===",
            "pad-in-third-pos-only" to "AA=A",
            "pad-in-second-pos" to "A=AA",
            "missing-double-pad" to "Zg",
            "missing-single-pad" to "Zm8",
            "non-zero-pad-bits-2" to "Zh==",
            "non-zero-pad-bits-1" to "Zm9=",
            "invalid-char-bang" to "Zm9!",
            "invalid-char-url-safe" to "Zm-_",
            "invalid-length-1" to "A",
            "invalid-length-5" to "AAAAA",
            "unicode-nbsp-whitespace" to "Zm9v\u00A0YmFy",
        )
    for ((label, bad) in invalidInputs) {
        checkThrows("PureBase64.decode rejects $label") {
            PureBase64.decode(bad)
        }
        check(
            "PureBase64.decodeOrNull returns null for $label",
            PureBase64.decodeOrNull(bad) == null,
        )
        check(
            "TextureEntryDecoder.decodeBase64 returns null for $label",
            TextureEntryDecoder.decodeBase64(bad) == null,
        )
    }
}

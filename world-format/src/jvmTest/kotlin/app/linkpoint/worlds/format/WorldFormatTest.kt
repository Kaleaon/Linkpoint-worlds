package app.linkpoint.worlds.format

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.util.UUID
import java.util.zip.GZIPOutputStream
import javax.xml.parsers.DocumentBuilderFactory
import org.w3c.dom.Document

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

    // 5. XMLStreamWriter regression: XML injection payloads across all 8 fields + no double-escaping + safe tar paths.
    verifyOarExportXmlSafety()

    println("world-format tests: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
}

private fun parseXml(bytes: ByteArray): Document {
    val factory = DocumentBuilderFactory.newInstance().apply {
        isNamespaceAware = true
        setFeature("http://apache.org/xml/features/disallow-doctype-decl", true)
    }
    return factory.newDocumentBuilder().parse(ByteArrayInputStream(bytes))
}

private fun verifyOarExportXmlSafety() {
    val manifestIdMarker = "m</id><InjectedManifestTag>canary-manifest</InjectedManifestTag><id>m"
    val parcelIdMarker = "../p</GlobalID><InjectedParcelTag>canary-parcel</InjectedParcelTag><GlobalID>p"
    val objectIdMarker = "../o</Guid><InjectedObjectIdTag>canary-obj-id</InjectedObjectIdTag><Guid>o"
    val textureEntryMarker = "AA==</TextureEntry><InjectedTextureTag>canary-tex</InjectedTextureTag><TextureEntry>BB=="
    val extraParamsMarker = "CC==</ExtraParams><InjectedExtraTag>canary-extra</InjectedExtraTag><ExtraParams>DD=="
    val sculptTextureMarker = "s</Guid><InjectedSculptTag>canary-sculpt</InjectedSculptTag><Guid>s"
    val particleSystemMarker = "EE==</ParticleSystem><InjectedParticleTag>canary-particle</InjectedParticleTag><ParticleSystem>FF=="
    val soundIdMarker = "snd</Guid><InjectedSoundTag>canary-sound</InjectedSoundTag><Guid>snd"

    val rawObjName = "Box & <Root>"
    val rawObjText = "Hello <world> & friends"
    val rawParcelName = "Parcel & <Land>"
    val rawParcelDesc = "Desc <1> & <2>"

    val untrustedPkg = LpWorldPackage(
        manifest = classicManifest().copy(id = manifestIdMarker),
        scene = WorldScene(
            objects = listOf(
                WorldObject(
                    id = objectIdMarker,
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
                    id = "child-id</Guid><InjectedChildTag>canary-child</InjectedChildTag><Guid>",
                    name = "Child & <Part>",
                    position = listOf(0.0, 0.0, 1.0),
                    linkNum = 2,
                    parentId = objectIdMarker,
                ),
                WorldObject(
                    id = "solo-id",
                    name = "Solo",
                    position = listOf(10.0, 20.0, 30.0),
                ),
            ),
            parcels = listOf(Parcel(id = parcelIdMarker, name = rawParcelName, description = rawParcelDesc)),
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
        check("xml safety: manifest id preserved verbatim in DOM", archiveDoc.getElementsByTagName("id").item(0)?.textContent == manifestIdMarker)
    }

    // Check tar entry path sanitization
    val objectPaths = oarFiles.keys.filter { it.startsWith("objects/") }
    val landdataPaths = oarFiles.keys.filter { it.startsWith("landdata/") }
    val safePathRegex = Regex("^(objects|landdata)/[A-Za-z0-9_-]+\\.xml$")
    check("xml safety: 2 object files exported", objectPaths.size == 2, "$objectPaths")
    check("xml safety: object tar paths sanitized", objectPaths.all { safePathRegex.matches(it) }, "$objectPaths")
    check("xml safety: 1 landdata file exported", landdataPaths.size == 1, "$landdataPaths")
    check("xml safety: landdata tar path sanitized", landdataPaths.all { safePathRegex.matches(it) }, "$landdataPaths")

    // Check objects/*.xml (injected root + child)
    val injectedObjPath = objectPaths.firstOrNull { !it.contains("Solo") }
    check("xml safety: injected object xml present", injectedObjPath != null, "$objectPaths")
    if (injectedObjPath != null) {
        val objDoc = parseXml(oarFiles.getValue(injectedObjPath))
        val injectedTags = listOf(
            "InjectedObjectIdTag",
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
        check("xml safety: object name not double-escaped", objDoc.getElementsByTagName("Name").item(0)?.textContent == rawObjName)
        check("xml safety: object text not double-escaped", objDoc.getElementsByTagName("Text").item(0)?.textContent == rawObjText)
        check("xml safety: textureEntry preserved verbatim", objDoc.getElementsByTagName("TextureEntry").item(0)?.textContent == textureEntryMarker)
        check("xml safety: extraParams preserved verbatim", objDoc.getElementsByTagName("ExtraParams").item(0)?.textContent == extraParamsMarker)
        check("xml safety: particleSystem preserved verbatim", objDoc.getElementsByTagName("ParticleSystem").item(0)?.textContent == particleSystemMarker)
    }

    // Check solo object optional elements omitted & empty OtherParts
    val soloObjPath = objectPaths.firstOrNull { it.contains("Solo") }
    if (soloObjPath != null) {
        val soloDoc = parseXml(oarFiles.getValue(soloObjPath))
        check("xml safety: solo object has empty OtherParts", soloDoc.getElementsByTagName("OtherParts").item(0)?.childNodes?.length == 0)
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
        check("xml safety: no InjectedParcelTag in landdata xml", landDoc.getElementsByTagName("InjectedParcelTag").length == 0)
        check("xml safety: parcel id preserved verbatim", landDoc.getElementsByTagName("GlobalID").item(0)?.textContent == parcelIdMarker)
        check("xml safety: parcel name not double-escaped", landDoc.getElementsByTagName("Name").item(0)?.textContent == rawParcelName)
        check("xml safety: parcel description not double-escaped", landDoc.getElementsByTagName("Description").item(0)?.textContent == rawParcelDesc)
    }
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

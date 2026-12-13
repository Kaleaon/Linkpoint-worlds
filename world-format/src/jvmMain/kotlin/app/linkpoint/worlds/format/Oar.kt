package app.linkpoint.worlds.format

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.StringReader
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Locale
import java.util.UUID
import java.util.zip.GZIPInputStream
import java.util.zip.GZIPOutputStream
import javax.imageio.ImageIO
import javax.xml.XMLConstants
import javax.xml.parsers.DocumentBuilderFactory
import org.w3c.dom.Document
import org.w3c.dom.Element
import org.w3c.dom.Node
import org.xml.sax.ErrorHandler
import org.xml.sax.InputSource
import org.xml.sax.SAXParseException

/**
 * Explicit account of everything an import/export could not carry.
 * The rule from docs/WORLD-FORMAT.md: never silent drops.
 */
data class LossReport(val entries: List<String>) {
    fun render(): String =
        if (entries.isEmpty()) "loss report: nothing dropped"
        else entries.joinToString("\n", prefix = "loss report (${entries.size}):\n") { "  - $it" }
}

data class OarImportResult(val pkg: LpWorldPackage, val loss: LossReport)

/**
 * OpenSim .oar (tar.gz: archive.xml, objects/ SceneObjectGroup XML,
 * assets/ uuid_type files, landdata/ XML, terrains/ .r32/.f32/.raw/.png/.bmp)
 * <-> classic .lpworld. Structured fields are mapped; opaque blobs
 * (TextureEntry, ExtraParams, ParticleSystem) are preserved verbatim as
 * base64; anything else is named in the loss report.
 */
object OarImporter {

    private val MAPPED_PART_TAGS = setOf(
        "UUID", "Name", "GroupPosition", "OffsetPosition", "RotationOffset",
        "Scale", "LinkNum", "Shape", "Text", "ParticleSystem", "SoundID", "Flags",
        "TaskInventory",
    )

    private val MAPPED_SHAPE_TAGS = setOf(
        "ProfileCurve", "ProfileShape", "PathCurve",
        "PathBegin", "PathEnd",
        "PathScaleX", "PathScaleY",
        "PathShearX", "PathShearY",
        "PathTwist", "PathTwistBegin",
        "PathTaperX", "PathTaperY",
        "PathRevolutions", "PathRadiusOffset", "PathSkew",
        "ProfileBegin", "ProfileEnd", "ProfileHollow", "HollowShape",
        "PCode", "SculptTexture", "SculptType",
        "TextureEntry", "ExtraParams", "Scale",
    )

    fun importOar(bytes: ByteArray, title: String, id: String = UUID.randomUUID().toString()): OarImportResult {
        val loss = mutableListOf<String>()
        val files = readTarGz(bytes)
        val objects = mutableListOf<WorldObject>()
        val parcels = mutableListOf<Parcel>()
        val entries = LinkedHashMap<String, ByteArray>()
        val assetTypes = LinkedHashMap<String, String>()
        var terrainSamples: Int? = null
        var regionSize = listOf(256, 256)
        var hasArchiveRegionSize = false

        for ((rawPath, data) in files) {
            val path = rawPath.removePrefix("./")
            val lower = path.lowercase(Locale.ROOT)
            when {
                path == "archive.xml" -> {
                    val doc = runCatching { parseXml(data.decodeToString()) }.getOrElse { e ->
                        loss += "archive.xml: failed to parse XML (${e.message})"
                        null
                    }
                    if (doc != null) {
                        val root = doc.documentElement
                        val regionInfo = firstChild(root, "region_info") ?: root
                        val sizeX = childText(regionInfo, "size_x")?.toIntOrNull()
                        val sizeY = childText(regionInfo, "size_y")?.toIntOrNull()
                        if (sizeX != null && sizeY != null && sizeX > 0 && sizeY > 0) {
                            regionSize = listOf(sizeX, sizeY)
                            hasArchiveRegionSize = true
                        }
                    }
                }
                path.startsWith("objects/") && lower.endsWith(".xml") -> {
                    objects += parseObjectGroup(data.decodeToString(), path, loss)
                }
                path.startsWith("assets/") -> {
                    val file = path.removePrefix("assets/")
                    val underscore = file.indexOf('_')
                    if (underscore > 0 && underscore < file.lastIndex) {
                        val assetId = file.substring(0, underscore)
                        val suffix = file.substring(underscore + 1)
                        entries["assets/$assetId"] = data
                        assetTypes[assetId] = suffix
                    } else {
                        val assetId = file.substringBefore('_')
                        entries["assets/$assetId"] = data
                        loss += "asset '$file' has no <uuid>_<type> name; stored under '$assetId'"
                    }
                }
                path.startsWith("terrains/") && (lower.endsWith(".r32") || lower.endsWith(".f32")) -> {
                    if (data.isEmpty() || data.size % 4 != 0) {
                        loss += "$path: invalid float32 terrain byte size (${data.size}); terrain not carried"
                    } else {
                        entries["terrain/heightmap.r32"] = data
                        terrainSamples = data.size / 4
                        if (!hasArchiveRegionSize) {
                            val side = kotlin.math.sqrt(terrainSamples.toDouble()).toInt()
                            if (side * side == terrainSamples && side > 0) regionSize = listOf(side, side)
                        }
                    }
                }
                path.startsWith("terrains/") && lower.endsWith(".raw") -> {
                    val decoded = decodeRawTerrain(data, if (hasArchiveRegionSize) regionSize else null)
                    if (decoded == null) {
                        loss += "$path: invalid 13-channel LLRAW terrain (${data.size} bytes); terrain not carried"
                    } else {
                        val (r32Bytes, width, height) = decoded
                        entries["terrain/heightmap.r32"] = r32Bytes
                        terrainSamples = width * height
                        if (!hasArchiveRegionSize) regionSize = listOf(width, height)
                        loss += "$path: LLRAW channels 2-12 (water/parcel/permission flags) not carried into terrain/heightmap.r32"
                    }
                }
                path.startsWith("terrains/") && (lower.endsWith(".png") || lower.endsWith(".bmp")) -> {
                    val decoded = decodeImageTerrain(data)
                    if (decoded == null) {
                        loss += "$path: failed to decode image terrain; terrain not carried"
                    } else {
                        val (r32Bytes, width, height) = decoded
                        entries["terrain/heightmap.r32"] = r32Bytes
                        terrainSamples = width * height
                        if (!hasArchiveRegionSize) regionSize = listOf(width, height)
                    }
                }
                path.startsWith("terrains/") -> {
                    loss += "$path: unsupported terrain format, not carried"
                }
                path.startsWith("landdata/") && lower.endsWith(".xml") -> {
                    val doc = runCatching { parseXml(data.decodeToString()) }.getOrElse { e ->
                        loss += "$path: failed to parse parcel XML (${e.message})"
                        null
                    }
                    if (doc != null) {
                        val root = doc.documentElement
                        val parcelName = childText(root, "Name") ?: ""
                        parcels += Parcel(
                            id = guid(root, "GlobalID") ?: path,
                            name = parcelName,
                            description = childText(root, "Description") ?: "",
                        )
                        val mappedParcelTags = setOf("GlobalID", "Name", "Description")
                        val reportedKnown = setOf("MediaURL", "MusicURL", "Bitmap", "OwnerID")
                        for (dropped in reportedKnown) {
                            val child = firstChild(root, dropped)
                            if (child != null && !isDefaultElement(child)) {
                                loss += "parcel ${parcelName.ifEmpty { path }}: $dropped not carried into .lpworld v1"
                            }
                        }
                        for (child in childElements(root)) {
                            if (child.tagName in mappedParcelTags || child.tagName in reportedKnown) continue
                            if (!isDefaultElement(child)) {
                                loss += "parcel ${parcelName.ifEmpty { path }}: ${child.tagName} not carried into .lpworld v1"
                            }
                        }
                    }
                }
                path.startsWith("settings/") || path.startsWith("estates/") ->
                    loss += "$path: region/estate settings not carried into .lpworld v1"
                else -> loss += "$path: unrecognized .oar entry, not carried"
            }
        }
        if (terrainSamples == null) loss += "no supported terrain in archive; world has no heightmap (host will use flat terrain)"

        val manifest = WorldManifest(
            id = id,
            kind = WorldKind.CLASSIC,
            title = title,
            description = "Imported from OpenSim .oar",
            spawn = Spawn(
                listOf(regionSize[0] / 2.0, regionSize[1] / 2.0, 25.0),
                listOf(regionSize[0] / 2.0 + 1.0, regionSize[1] / 2.0, 25.0),
            ),
            classic = ClassicSpec(regionSize = regionSize),
            assetTypes = assetTypes,
        )
        return OarImportResult(LpWorldPackage(manifest, WorldScene(objects, parcels), entries), LossReport(loss))
    }

    /** Export a classic package back to .oar; losses named, never silent. */
    fun exportOar(pkg: LpWorldPackage): Pair<ByteArray, LossReport> {
        require(pkg.manifest.kind == WorldKind.CLASSIC) { "only classic worlds export to .oar" }
        val loss = mutableListOf<String>()
        val tar = TarWriter()
        val c = pkg.manifest.classic ?: ClassicSpec()
        tar.add(
            "archive.xml",
            ("<archive major_version=\"0\" minor_version=\"8\"><creation_info>" +
                "<datetime>${System.currentTimeMillis() / 1000}</datetime><id>${escape(pkg.manifest.id)}</id></creation_info>" +
                "<region_info><is_megaregion>false</is_megaregion>" +
                "<size_x>${c.regionSize[0]}</size_x><size_y>${c.regionSize[1]}</size_y></region_info></archive>")
                .toByteArray(Charsets.UTF_8),
        )
        val roots = pkg.scene.objects.filter { it.parentId.isEmpty() }
        val children = pkg.scene.objects.filter { it.parentId.isNotEmpty() }.groupBy { it.parentId }
        for (root in roots) {
            val group = buildString {
                append("<?xml version=\"1.0\" encoding=\"utf-8\"?><SceneObjectGroup><RootPart>")
                append(partXml(root, isRoot = true, groupPosition = root.position))
                append("</RootPart>")
                val kids = children[root.id].orEmpty()
                if (kids.isEmpty()) append("<OtherParts />") else {
                    append("<OtherParts>")
                    for (kid in kids) {
                        append("<Part>").append(partXml(kid, isRoot = false, groupPosition = root.position)).append("</Part>")
                    }
                    append("</OtherParts>")
                }
                append("</SceneObjectGroup>")
            }
            val safe = root.name.replace(Regex("[^A-Za-z0-9_-]"), "_")
            tar.add(
                "objects/${safe}_${root.position[0].toInt()}-${root.position[1].toInt()}-${root.position[2].toInt()}__${root.id}.xml",
                group.toByteArray(Charsets.UTF_8),
            )
        }
        for ((path, data) in pkg.entries) {
            when {
                path.startsWith("assets/") -> {
                    val assetId = path.removePrefix("assets/")
                    val suffix = pkg.manifest.assetTypes[assetId]
                    if (!suffix.isNullOrEmpty()) {
                        tar.add("assets/${assetId}_$suffix", data)
                    } else {
                        tar.add("assets/${assetId}_asset.bin", data)
                        loss += "asset $assetId exported as ${assetId}_asset.bin (original type suffix not recorded in manifest.assetTypes)"
                    }
                }
                path == "terrain/heightmap.r32" -> tar.add("terrains/terrain.r32", data)
                path == "map.png" -> loss += "map.png has no .oar equivalent; not exported"
                else -> loss += "$path not exported to .oar"
            }
        }
        for (p in pkg.scene.parcels) {
            tar.add(
                "landdata/${p.id}.xml",
                ("<?xml version=\"1.0\" encoding=\"utf-8\"?><LandData><GlobalID>${escape(p.id)}</GlobalID>" +
                    "<Name>${escape(p.name)}</Name><Description>${escape(p.description)}</Description></LandData>")
                    .toByteArray(Charsets.UTF_8),
            )
            loss += "parcel '${p.name}' exported with name/description only (bitmap, media, owner were not in .lpworld v1)"
        }
        val out = ByteArrayOutputStream()
        GZIPOutputStream(out).use { it.write(tar.finish()) }
        return out.toByteArray() to LossReport(loss)
    }

    // --- SceneObjectGroup XML (DOM with XXE protections) ---

    internal fun parseXml(xml: String): Document {
        val factory = DocumentBuilderFactory.newInstance()
        factory.isNamespaceAware = false
        factory.setFeature(XMLConstants.FEATURE_SECURE_PROCESSING, true)
        factory.setFeature("http://apache.org/xml/features/disallow-doctype-decl", true)
        factory.setFeature("http://xml.org/sax/features/external-general-entities", false)
        factory.setFeature("http://xml.org/sax/features/external-parameter-entities", false)
        factory.setFeature("http://apache.org/xml/features/nonvalidating/load-external-dtd", false)
        factory.isXIncludeAware = false
        factory.isExpandEntityReferences = false
        val builder = factory.newDocumentBuilder()
        builder.setErrorHandler(object : ErrorHandler {
            override fun warning(e: SAXParseException) {}
            override fun error(e: SAXParseException) { throw e }
            override fun fatalError(e: SAXParseException) { throw e }
        })
        val cleaned = xml.removePrefix("\uFEFF")
        return builder.parse(InputSource(StringReader(cleaned)))
    }

    private fun parseObjectGroup(xml: String, path: String, loss: MutableList<String>): List<WorldObject> {
        val doc = runCatching { parseXml(xml) }.getOrElse { e ->
            loss += "$path: failed to parse XML (${e.message}); object not imported"
            return emptyList()
        }
        val root = doc.documentElement
        val parts = mutableListOf<Pair<Element, Boolean>>() // element, isRoot

        if (root.tagName == "SceneObjectPart") {
            parts += root to true
        } else {
            val rootPartContainer = firstChild(root, "RootPart")
            if (rootPartContainer != null) {
                val rootPart = firstChild(rootPartContainer, "SceneObjectPart") ?: rootPartContainer
                parts += rootPart to true
            }
            val otherParts = firstChild(root, "OtherParts")
            if (otherParts != null) {
                for (child in childElements(otherParts)) {
                    when (child.tagName) {
                        "Part" -> {
                            val partEl = firstChild(child, "SceneObjectPart") ?: child
                            parts += partEl to false
                        }
                        "SceneObjectPart" -> {
                            parts += child to false
                        }
                    }
                }
            }
        }

        if (parts.isEmpty()) {
            loss += "$path: no SceneObjectPart found; object not imported"
            return emptyList()
        }

        val rootId = guid(parts.first().first, "UUID") ?: ""
        return parts.map { (part, isRoot) ->
            val name = childText(part, "Name") ?: ""
            val shape = firstChild(part, "Shape")

            // Audit unmapped non-default fields on SceneObjectPart (no silent drops).
            for (child in childElements(part)) {
                val tagName = child.tagName
                if (tagName == "TaskInventory") {
                    if (childElements(child).isNotEmpty() || child.textContent.isNotBlank()) {
                        loss += "object '$name': task inventory (scripts/contents) not carried into .lpworld v1"
                    }
                } else if (tagName !in MAPPED_PART_TAGS) {
                    if (!isDefaultElement(child)) {
                        loss += "object '$name': SceneObjectPart.$tagName not carried into .lpworld v1"
                    }
                }
            }

            // Audit unmapped non-default fields on Shape (no silent drops).
            if (shape != null) {
                val lightEnabled = childText(shape, "LightEntry")?.equals("true", ignoreCase = true) == true
                for (child in childElements(shape)) {
                    val tagName = child.tagName
                    if (tagName in MAPPED_SHAPE_TAGS) continue
                    if (!lightEnabled && tagName in setOf("LightColorA", "LightIntensity") &&
                        child.textContent.trim().toDoubleOrNull() == 1.0
                    ) {
                        continue
                    }
                    if (!isDefaultElement(child)) {
                        loss += "object '$name': Shape.$tagName not carried into .lpworld v1"
                    }
                }
            }

            val sculptTex = (shape?.let { guid(it, "SculptTexture") } ?: guid(part, "SculptTexture")).orEmpty()
            val sound = guid(part, "SoundID") ?: ""
            val refs = mutableListOf<String>()
            if (sculptTex.isNotEmpty() && sculptTex != WorldValidator.ZERO_UUID) refs += sculptTex
            if (sound.isNotEmpty() && sound != WorldValidator.ZERO_UUID) refs += sound

            val rawFlags = childText(part, "Flags")?.trim() ?: ""
            val flags = if (rawFlags.equals("None", ignoreCase = true)) "" else rawFlags

            val partScale = vecOrNull(part, "Scale") ?: shape?.let { vecOrNull(it, "Scale") } ?: listOf(1.0, 1.0, 1.0)
            val pathScaleX = shape?.let { childInt(it, "PathScaleX") } ?: 100
            val pathScaleY = shape?.let { childInt(it, "PathScaleY") } ?: 100
            val pathShearX = shape?.let { childInt(it, "PathShearX") } ?: 0
            val pathShearY = shape?.let { childInt(it, "PathShearY") } ?: 0
            val pathTaperX = shape?.let { childInt(it, "PathTaperX") } ?: 0
            val pathTaperY = shape?.let { childInt(it, "PathTaperY") } ?: 0

            WorldObject(
                id = guid(part, "UUID") ?: UUID.randomUUID().toString(),
                name = name,
                position = vec(part, if (isRoot) "GroupPosition" else "OffsetPosition"),
                rotation = quat(part, "RotationOffset"),
                scale = partScale,
                linkNum = childInt(part, "LinkNum") ?: 0,
                parentId = if (isRoot) "" else rootId,
                profileCurve = shape?.let { childInt(it, "ProfileCurve") } ?: 1,
                pathCurve = shape?.let { childInt(it, "PathCurve") } ?: 16,
                pathBegin = shape?.let { childInt(it, "PathBegin") } ?: 0,
                pathEnd = shape?.let { childInt(it, "PathEnd") } ?: 0,
                pathScale = listOf(pathScaleX, pathScaleY),
                pathShear = listOf(pathShearX, pathShearY),
                pathTwist = shape?.let { childInt(it, "PathTwist") } ?: 0,
                pathTwistBegin = shape?.let { childInt(it, "PathTwistBegin") } ?: 0,
                pathTaper = listOf(pathTaperX, pathTaperY),
                pathRevolutions = shape?.let { childInt(it, "PathRevolutions") } ?: 0,
                pathRadiusOffset = shape?.let { childInt(it, "PathRadiusOffset") } ?: 0,
                pathSkew = shape?.let { childInt(it, "PathSkew") } ?: 0,
                profileBegin = shape?.let { childInt(it, "ProfileBegin") } ?: 0,
                profileEnd = shape?.let { childInt(it, "ProfileEnd") } ?: 0,
                profileHollow = shape?.let { childInt(it, "ProfileHollow") } ?: 0,
                hollowShape = shape?.let { childText(it, "HollowShape")?.trim()?.ifEmpty { "Same" } } ?: "Same",
                pCode = shape?.let { childInt(it, "PCode") } ?: 9,
                flags = flags,
                sculptTexture = sculptTex,
                sculptType = shape?.let { childInt(it, "SculptType") } ?: 0,
                textureEntry = shape?.let { childText(it, "TextureEntry")?.trim() } ?: "",
                extraParams = shape?.let { childText(it, "ExtraParams")?.trim() } ?: "",
                particleSystem = childText(part, "ParticleSystem")?.trim() ?: "",
                text = childText(part, "Text") ?: "",
                soundId = sound,
                assetRefs = refs,
            )
        }
    }

    private fun partXml(o: WorldObject, isRoot: Boolean, groupPosition: List<Double>): String = buildString {
        val offsetPos = if (isRoot) listOf(0.0, 0.0, 0.0) else o.position
        append("<SceneObjectPart xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\">")
        append("<UUID><Guid>${escape(o.id)}</Guid></UUID><Name>${escape(o.name)}</Name>")
        append(vecXml("GroupPosition", groupPosition))
        append(vecXml("OffsetPosition", offsetPos))
        append("<RotationOffset><X>${o.rotation[0]}</X><Y>${o.rotation[1]}</Y><Z>${o.rotation[2]}</Z><W>${o.rotation[3]}</W></RotationOffset>")
        append("<LinkNum>${o.linkNum}</LinkNum>")
        if (o.flags.isNotEmpty()) append("<Flags>${escape(o.flags)}</Flags>")
        append("<Shape>")
        append("<ProfileCurve>${o.profileCurve}</ProfileCurve>")
        append("<PathCurve>${o.pathCurve}</PathCurve>")
        append("<PathBegin>${o.pathBegin}</PathBegin>")
        append("<PathEnd>${o.pathEnd}</PathEnd>")
        append("<PathScaleX>${o.pathScale.getOrElse(0) { 100 }}</PathScaleX>")
        append("<PathScaleY>${o.pathScale.getOrElse(1) { 100 }}</PathScaleY>")
        append("<PathShearX>${o.pathShear.getOrElse(0) { 0 }}</PathShearX>")
        append("<PathShearY>${o.pathShear.getOrElse(1) { 0 }}</PathShearY>")
        append("<PathTwist>${o.pathTwist}</PathTwist>")
        append("<PathTwistBegin>${o.pathTwistBegin}</PathTwistBegin>")
        append("<PathTaperX>${o.pathTaper.getOrElse(0) { 0 }}</PathTaperX>")
        append("<PathTaperY>${o.pathTaper.getOrElse(1) { 0 }}</PathTaperY>")
        append("<PathRevolutions>${o.pathRevolutions}</PathRevolutions>")
        append("<PathRadiusOffset>${o.pathRadiusOffset}</PathRadiusOffset>")
        append("<PathSkew>${o.pathSkew}</PathSkew>")
        append("<ProfileBegin>${o.profileBegin}</ProfileBegin>")
        append("<ProfileEnd>${o.profileEnd}</ProfileEnd>")
        append("<ProfileHollow>${o.profileHollow}</ProfileHollow>")
        append("<HollowShape>${escape(o.hollowShape.ifEmpty { "Same" })}</HollowShape>")
        append("<PCode>${o.pCode}</PCode>")
        if (o.textureEntry.isNotEmpty()) append("<TextureEntry>${escape(o.textureEntry)}</TextureEntry>")
        if (o.extraParams.isNotEmpty()) append("<ExtraParams>${escape(o.extraParams)}</ExtraParams>")
        append("<SculptTexture><Guid>${escape(o.sculptTexture.ifEmpty { WorldValidator.ZERO_UUID })}</Guid></SculptTexture>")
        append("<SculptType>${o.sculptType}</SculptType>")
        append("</Shape>")
        append(vecXml("Scale", o.scale))
        if (o.text.isNotEmpty()) append("<Text>${escape(o.text)}</Text>")
        if (o.particleSystem.isNotEmpty()) append("<ParticleSystem>${escape(o.particleSystem)}</ParticleSystem>")
        if (o.soundId.isNotEmpty()) append("<SoundID><Guid>${escape(o.soundId)}</Guid></SoundID>")
        append("</SceneObjectPart>")
    }

    // --- DOM XML helpers ---

    private fun childElements(parent: Element): List<Element> {
        val result = mutableListOf<Element>()
        var node: Node? = parent.firstChild
        while (node != null) {
            if (node.nodeType == Node.ELEMENT_NODE) result += node as Element
            node = node.nextSibling
        }
        return result
    }

    private fun firstChild(parent: Element, name: String): Element? {
        var node: Node? = parent.firstChild
        while (node != null) {
            if (node.nodeType == Node.ELEMENT_NODE && (node as Element).tagName == name) return node
            node = node.nextSibling
        }
        return null
    }

    private fun childText(parent: Element, name: String): String? =
        firstChild(parent, name)?.textContent

    private fun childInt(parent: Element, name: String): Int? =
        childText(parent, name)?.trim()?.toIntOrNull()

    private fun guid(parent: Element, name: String): String? {
        val el = firstChild(parent, name) ?: return null
        val guidChild = firstChild(el, "Guid")
        val raw = (guidChild ?: el).textContent?.trim()
        return raw?.takeIf { it.isNotEmpty() }
    }

    private fun vecOrNull(parent: Element, name: String): List<Double>? {
        val el = firstChild(parent, name) ?: return null
        val x = childText(el, "X")?.trim()?.toDoubleOrNull()
        val y = childText(el, "Y")?.trim()?.toDoubleOrNull()
        val z = childText(el, "Z")?.trim()?.toDoubleOrNull()
        return if (x != null && y != null && z != null) listOf(x, y, z) else null
    }

    private fun vec(parent: Element, name: String, fallback: List<Double> = listOf(0.0, 0.0, 0.0)): List<Double> =
        vecOrNull(parent, name) ?: fallback

    private fun quat(parent: Element, name: String): List<Double> {
        val el = firstChild(parent, name) ?: return listOf(0.0, 0.0, 0.0, 1.0)
        val x = childText(el, "X")?.trim()?.toDoubleOrNull()
        val y = childText(el, "Y")?.trim()?.toDoubleOrNull()
        val z = childText(el, "Z")?.trim()?.toDoubleOrNull()
        val w = childText(el, "W")?.trim()?.toDoubleOrNull()
        return if (x != null && y != null && z != null && w != null) listOf(x, y, z, w) else listOf(0.0, 0.0, 0.0, 1.0)
    }

    /** Returns true when an unmapped XML element holds only an empty or OpenSim default value. */
    private fun isDefaultElement(el: Element): Boolean {
        val kids = childElements(el)
        if (kids.isEmpty()) {
            val t = el.textContent.trim()
            if (t.isEmpty()) return true
            if (t.equals("false", ignoreCase = true) || t.equals("none", ignoreCase = true)) return true
            if (t == WorldValidator.ZERO_UUID) return true
            val num = t.toDoubleOrNull()
            if (num != null && num == 0.0) return true
            return false
        }
        val names = kids.map { it.tagName }.toSet()
        // <Guid>00000000-0000-0000-0000-000000000000</Guid>
        if (kids.size == 1 && kids[0].tagName == "Guid") {
            val g = kids[0].textContent.trim()
            return g.isEmpty() || g == WorldValidator.ZERO_UUID
        }
        // Zero vector <X>0</X><Y>0</Y><Z>0</Z>
        if (names == setOf("X", "Y", "Z")) {
            return kids.all { it.textContent.trim().toDoubleOrNull() == 0.0 }
        }
        // Identity quaternion <X>0</X><Y>0</Y><Z>0</Z><W>1</W>
        if (names == setOf("X", "Y", "Z", "W")) {
            val map = kids.associate { it.tagName to it.textContent.trim().toDoubleOrNull() }
            return map["X"] == 0.0 && map["Y"] == 0.0 && map["Z"] == 0.0 && (map["W"] == 1.0 || map["W"] == 0.0)
        }
        return kids.all { isDefaultElement(it) }
    }

    private fun vecXml(name: String, v: List<Double>) =
        "<$name><X>${v[0]}</X><Y>${v[1]}</Y><Z>${v[2]}</Z></$name>"

    private fun escape(s: String) = s
        .replace("&", "&amp;")
        .replace("<", "&lt;")
        .replace(">", "&gt;")
        .replace("\"", "&quot;")
        .replace("'", "&apos;")

    // --- Terrain codecs (.raw 13-channel LLRAW, .png/.bmp via ImageIO) ---

    private fun decodeRawTerrain(data: ByteArray, explicitSize: List<Int>?): Triple<ByteArray, Int, Int>? {
        if (data.isEmpty() || data.size % 13 != 0) return null
        val samples = data.size / 13
        val (width, height) = if (explicitSize != null && explicitSize[0] * explicitSize[1] == samples) {
            explicitSize[0] to explicitSize[1]
        } else {
            val side = kotlin.math.sqrt(samples.toDouble()).toInt()
            if (side <= 0 || side * side != samples) return null
            side to side
        }
        val heights = FloatArray(samples)
        // LLRAW stores rows top-down (North -> South); .r32 stores rows bottom-up (South -> North).
        for (rawY in 0 until height) {
            val dstY = (height - 1) - rawY
            for (x in 0 until width) {
                val cellOff = (rawY * width + x) * 13
                val red = data[cellOff].toInt() and 0xFF
                val green = data[cellOff + 1].toInt() and 0xFF
                heights[dstY * width + x] = red * (green / 128.0f)
            }
        }
        return Triple(heightmapBytes(heights), width, height)
    }

    private fun decodeImageTerrain(data: ByteArray): Triple<ByteArray, Int, Int>? {
        val img = runCatching { ImageIO.read(ByteArrayInputStream(data)) }.getOrNull() ?: return null
        val width = img.width
        val height = img.height
        if (width <= 0 || height <= 0) return null
        val heights = FloatArray(width * height)
        for (imgY in 0 until height) {
            val dstY = (height - 1) - imgY
            for (x in 0 until width) {
                val argb = img.getRGB(x, imgY)
                val r = (argb ushr 16) and 0xFF
                val g = (argb ushr 8) and 0xFF
                val b = argb and 0xFF
                // Luminance scaled to [0, 128] meters (OpenSim GenericSystemDrawing convention).
                val lum = (0.299f * r + 0.587f * g + 0.114f * b) / 255.0f
                heights[dstY * width + x] = lum * 128.0f
            }
        }
        return Triple(heightmapBytes(heights), width, height)
    }

    // --- tar.gz (USTAR prefix + GNU LongLink 'L' + POSIX PAX 'x'/'g') ---

    internal fun readTarGz(bytes: ByteArray): List<Pair<String, ByteArray>> {
        val tar = GZIPInputStream(ByteArrayInputStream(bytes)).readBytes()
        val out = mutableListOf<Pair<String, ByteArray>>()
        val globalPax = LinkedHashMap<String, String>()
        var nextPax: Map<String, String>? = null
        var gnuLongName: String? = null
        var off = 0
        while (off + 512 <= tar.size) {
            val header = tar.copyOfRange(off, off + 512)
            if (header.all { it == 0.toByte() }) break
            val headerSize = parseTarSize(header, 124, 12)
            val type = header[156].toInt().toChar()
            val dataStart = off + 512
            val effectiveSize = if (type == '0' || type == '\u0000') {
                (nextPax?.get("size")?.toLongOrNull() ?: globalPax["size"]?.toLongOrNull() ?: headerSize).toInt()
            } else {
                headerSize.toInt()
            }
            val dataEnd = minOf(dataStart + effectiveSize, tar.size)

            when (type) {
                'L' -> {
                    gnuLongName = readNullTerminatedUtf8(tar, dataStart, dataEnd - dataStart)
                }
                'x' -> {
                    nextPax = parsePaxHeaders(tar.copyOfRange(dataStart, dataEnd))
                }
                'g' -> {
                    globalPax.putAll(parsePaxHeaders(tar.copyOfRange(dataStart, dataEnd)))
                }
                '0', '\u0000' -> {
                    val name = readNullTerminatedUtf8(header, 0, 100)
                    val magic = readNullTerminatedUtf8(header, 257, 6)
                    val prefix = if (magic.startsWith("ustar")) readNullTerminatedUtf8(header, 345, 155) else ""
                    val ustarFull = if (prefix.isNotEmpty()) "$prefix/$name" else name
                    val full = nextPax?.get("path") ?: gnuLongName ?: globalPax["path"] ?: ustarFull
                    if (full.isNotEmpty()) {
                        out += full to tar.copyOfRange(dataStart, dataEnd)
                    }
                    nextPax = null
                    gnuLongName = null
                }
                else -> {
                    // Directories ('5'), symlinks, etc. consume any pending per-entry extended headers.
                    nextPax = null
                    gnuLongName = null
                }
            }
            val blocks = (effectiveSize + 511) / 512
            off = dataStart + blocks * 512
        }
        return out
    }

    private fun readNullTerminatedUtf8(buf: ByteArray, offset: Int, maxLen: Int): String {
        val end = minOf(offset + maxLen, buf.size)
        var i = offset
        while (i < end && buf[i] != 0.toByte()) i++
        return String(buf, offset, i - offset, Charsets.UTF_8)
    }

    private fun parseTarSize(header: ByteArray, offset: Int, len: Int): Long {
        val first = header[offset].toInt() and 0xFF
        // GNU/POSIX base-256 binary size when high bit is set.
        if ((first and 0x80) != 0) {
            var v = (first and 0x7F).toLong()
            for (i in 1 until len) {
                v = (v shl 8) or (header[offset + i].toLong() and 0xFFL)
            }
            return v
        }
        val text = readNullTerminatedUtf8(header, offset, len).trim()
        return text.toLongOrNull(8) ?: 0L
    }

    private fun parsePaxHeaders(data: ByteArray): Map<String, String> {
        val result = LinkedHashMap<String, String>()
        var i = 0
        while (i < data.size) {
            var sp = i
            while (sp < data.size && data[sp] != ' '.code.toByte()) sp++
            if (sp >= data.size) break
            val recLen = String(data, i, sp - i, Charsets.US_ASCII).toIntOrNull() ?: break
            if (recLen <= 0 || i + recLen > data.size) break
            val recEnd = i + recLen
            val contentEnd = if (recEnd > sp + 1 && data[recEnd - 1] == '\n'.code.toByte()) recEnd - 1 else recEnd
            val record = String(data, sp + 1, contentEnd - (sp + 1), Charsets.UTF_8)
            val eq = record.indexOf('=')
            if (eq > 0) {
                result[record.substring(0, eq)] = record.substring(eq + 1)
            }
            i = recEnd
        }
        return result
    }

    internal class TarWriter {
        private val out = ByteArrayOutputStream()

        fun add(name: String, data: ByteArray) {
            val nameBytes = name.toByteArray(Charsets.UTF_8)
            if (nameBytes.size <= 100) {
                writeEntry(name = name, prefix = "", typeFlag = '0', data = data)
                return
            }
            // Try standard USTAR prefix/name split at a '/' boundary (prefix <= 155, name <= 100).
            val split = findUstarSplit(name)
            if (split != null) {
                writeEntry(name = split.second, prefix = split.first, typeFlag = '0', data = data)
                return
            }
            // Fall back to POSIX PAX extended header ('x') for arbitrarily long paths (> 255 / > 512 bytes).
            val paxPayload = paxRecord("path", name)
            val fallbackName = truncateUtf8(name, 100)
            val paxHeaderName = truncateUtf8("PaxHeaders/${name.substringAfterLast('/')}", 100)
            writeEntry(name = paxHeaderName, prefix = "", typeFlag = 'x', data = paxPayload)
            writeEntry(name = fallbackName, prefix = "", typeFlag = '0', data = data)
        }

        private fun writeEntry(name: String, prefix: String, typeFlag: Char, data: ByteArray) {
            val h = ByteArray(512)
            fun putBounded(off: Int, maxLen: Int, s: String) {
                val b = s.toByteArray(Charsets.UTF_8)
                b.copyInto(h, off, 0, minOf(b.size, maxLen))
            }
            putBounded(0, 100, name)
            putBounded(100, 8, "0000644\u0000")
            putBounded(108, 8, "0000000\u0000")
            putBounded(116, 8, "0000000\u0000")
            putBounded(124, 12, String.format(Locale.ROOT, "%011o\u0000", data.size))
            putBounded(136, 12, String.format(Locale.ROOT, "%011o\u0000", System.currentTimeMillis() / 1000))
            h[156] = typeFlag.code.toByte()
            putBounded(257, 8, "ustar\u000000")
            if (prefix.isNotEmpty()) putBounded(345, 155, prefix)
            for (i in 148 until 156) h[i] = ' '.code.toByte()
            val checksum = h.sumOf { it.toInt() and 0xFF }
            putBounded(148, 8, String.format(Locale.ROOT, "%06o\u0000 ", checksum))
            out.write(h)
            out.write(data)
            val pad = (512 - data.size % 512) % 512
            if (pad > 0) out.write(ByteArray(pad))
        }

        private fun findUstarSplit(path: String): Pair<String, String>? {
            var idx = path.lastIndexOf('/')
            while (idx > 0) {
                val prefix = path.substring(0, idx)
                val shortName = path.substring(idx + 1)
                val prefixLen = prefix.toByteArray(Charsets.UTF_8).size
                val nameLen = shortName.toByteArray(Charsets.UTF_8).size
                if (prefixLen in 1..155 && nameLen in 1..100) {
                    return prefix to shortName
                }
                idx = path.lastIndexOf('/', idx - 1)
            }
            return null
        }

        private fun paxRecord(key: String, value: String): ByteArray {
            val body = " $key=$value\n".toByteArray(Charsets.UTF_8)
            var len = body.size + 1
            while (true) {
                val digits = len.toString().toByteArray(Charsets.US_ASCII)
                val total = digits.size + body.size
                if (total == len) return digits + body
                len = total
            }
        }

        private fun truncateUtf8(s: String, maxBytes: Int): String {
            val sb = StringBuilder()
            var used = 0
            for (ch in s) {
                val charBytes = ch.toString().toByteArray(Charsets.UTF_8).size
                if (used + charBytes > maxBytes) break
                sb.append(ch)
                used += charBytes
            }
            return sb.toString()
        }

        fun finish(): ByteArray {
            out.write(ByteArray(1024))
            return out.toByteArray()
        }
    }

    /** Float32 heightmap helper for tests/host: row-major, little-endian (OpenSim .r32). */
    fun heightmapBytes(samples: FloatArray): ByteArray {
        val buf = ByteBuffer.allocate(samples.size * 4).order(ByteOrder.LITTLE_ENDIAN)
        samples.forEach { buf.putFloat(it) }
        return buf.array()
    }
}

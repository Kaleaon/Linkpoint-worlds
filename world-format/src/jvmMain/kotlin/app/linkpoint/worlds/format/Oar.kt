package app.linkpoint.worlds.format

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Locale
import java.util.UUID
import java.util.zip.GZIPInputStream
import java.util.zip.GZIPOutputStream
import javax.xml.stream.XMLOutputFactory
import javax.xml.stream.XMLStreamWriter

enum class LossCategory(val label: String) {
    PARCEL_FIELD("Parcel setting"),
    REGION_SETTINGS("Region or estate setting"),
    MISSING_TERRAIN("Missing terrain"),
    TASK_INVENTORY("Object scripts or inventory"),
    ASSET_METADATA("Asset naming"),
    UNRECOGNIZED_ENTRY("Unrecognized archive file"),
    OBJECT_PARSE("Object import"),
    EXPORT_OMISSION("Export difference"),
}

/**
 * Structured record for a field, file, or capability that could not be carried
 * losslessly between OpenSim `.oar` and `.lpworld`.
 */
data class LossEntry(
    val category: LossCategory,
    val subject: String,
    val userMessage: String,
    val guidance: String,
    val technicalDetail: String,
)

/**
 * Explicit account of everything an import/export could not carry.
 * The rule from docs/WORLD-FORMAT.md: never silent drops.
 */
data class LossReport(val items: List<LossEntry>) {
    /** Backwards-compatible diagnostic text entries for CI logs and scripts. */
    val entries: List<String> get() = items.map { it.technicalDetail }

    /** Plain-language single-item summaries for picker cards and import dialogs. */
    fun userSummaries(): List<String> = items.map { item ->
        if (item.guidance.isNotBlank()) "${item.userMessage} ${item.guidance}"
        else item.userMessage
    }

    /** Machine/diagnostic rendering matching previous log output. */
    fun render(): String =
        if (items.isEmpty()) "loss report: nothing dropped"
        else items.joinToString("\n", prefix = "loss report (${items.size}):\n") { "  - ${it.technicalDetail}" }

    /** Plain-language rendering with next-step guidance for UI dialogs. */
    fun renderUserFacing(): String =
        if (items.isEmpty()) "Everything in this archive carried over cleanly."
        else buildString {
            append("Import/export notes (${items.size} item(s) not carried verbatim):")
            for (item in items) {
                append("\n  - [${item.category.label}] ${item.userMessage}")
                if (item.guidance.isNotBlank()) {
                    append("\n    Next step: ${item.guidance}")
                }
            }
        }
}

data class OarImportResult(val pkg: LpWorldPackage, val loss: LossReport)

/**
 * OpenSim .oar (tar.gz: archive.xml, objects/ SceneObjectGroup XML,
 * assets/ uuid_type files, landdata/ XML, terrains/ .r32) <-> classic
 * .lpworld. Structured fields are mapped; opaque blobs (TextureEntry,
 * ExtraParams, ParticleSystem) are preserved verbatim as base64; anything
 * else is named in the loss report.
 */
object OarImporter {

    /** Maximum decoded XML entry size (bytes) accepted from an .oar archive. */
    const val MAX_XML_ENTRY_BYTES = 8 * 1024 * 1024

    /** Maximum parts (root + linked children) allowed in a single SceneObjectGroup. */
    const val MAX_PARTS_PER_GROUP = ViewerLimits.MAX_LINKED_PARTS

    @JvmOverloads
    fun importOar(
        bytes: ByteArray,
        title: String,
        id: String = UUID.randomUUID().toString(),
        limits: ArchiveLimits = ArchiveLimits.DEFAULT,
    ): OarImportResult {
        val loss = mutableListOf<LossEntry>()
        val files = readTarGz(bytes, limits)
        val objects = mutableListOf<WorldObject>()
        val parcels = mutableListOf<Parcel>()
        val entries = LinkedHashMap<String, ByteArray>()
        var terrainSamples: Int? = null
        var regionSize = listOf(256, 256)

        for ((path, data) in files) {
            requireSafeTarPath(path)
            when {
                path == "archive.xml" -> {
                    val xml = decodeXmlEntry(path, data)
                    // Varregion archives declare size in region_info in newer OpenSim.
                    val sizeX = tag(xml, "size_x")?.toIntOrNull()
                    val sizeY = tag(xml, "size_y")?.toIntOrNull()
                    if (sizeX != null && sizeY != null) regionSize = listOf(sizeX, sizeY)
                }
                path.startsWith("objects/") && path.endsWith(".xml") -> {
                    objects += parseObjectGroup(decodeXmlEntry(path, data), path, loss)
                }
                path.startsWith("assets/") -> {
                    val file = path.removePrefix("assets/")
                    require(!file.contains('/')) { "unsafe asset path: $path" }
                    val assetId = requireSafeSegment(file.substringBefore('_'), "asset id")
                    val assetKey = validateArchiveEntryPath("assets/$assetId")
                    if (entries.containsKey(assetKey)) {
                        throw IllegalArgumentException("duplicate asset entry path: $assetKey")
                    }
                    entries[assetKey] = data
                    if (!file.contains('_')) {
                        loss += LossEntry(
                            category = LossCategory.ASSET_METADATA,
                            subject = file,
                            userMessage = "Asset '$file' did not include a standard type label and was stored under '$assetId'.",
                            guidance = "Preview the world to confirm the asset still loads as expected.",
                            technicalDetail = "asset '$file' has no <uuid>_<type> name; stored under '$assetId'",
                        )
                    }
                }
                path.startsWith("terrains/") && path.endsWith(".r32") -> {
                    entries["terrain/heightmap.r32"] = data
                    terrainSamples = data.size / 4
                    // .r32 is square float32; derive region size when archive.xml didn't say.
                    val side = kotlin.math.sqrt(terrainSamples.toDouble()).toInt()
                    if (side * side == terrainSamples && side > 0) regionSize = listOf(side, side)
                }
                path.startsWith("landdata/") && path.endsWith(".xml") -> {
                    val xml = decodeXmlEntry(path, data)
                    val rawName = tag(xml, "Name")
                    val parcelName = unescape(rawName ?: "")
                    val displayParcel = parcelName.ifBlank { path }
                    parcels += Parcel(
                        id = tag(xml, "GlobalID") ?: path,
                        name = parcelName,
                        description = unescape(tag(xml, "Description") ?: ""),
                    )
                    for (dropped in listOf("MediaURL", "MusicURL", "Bitmap", "OwnerID")) {
                        if (tag(xml, dropped)?.isNotEmpty() == true) {
                            loss += parcelFieldLoss(displayParcel, rawName ?: path, dropped)
                        }
                    }
                }
                path.startsWith("settings/") || path.startsWith("estates/") -> {
                    loss += LossEntry(
                        category = LossCategory.REGION_SETTINGS,
                        subject = path,
                        userMessage = "Region or estate settings from '$path' are not carried into .lpworld v1.",
                        guidance = "Review water height, environment preset, and region options in world.json after import.",
                        technicalDetail = "$path: region/estate settings not carried into .lpworld v1",
                    )
                }
                else -> {
                    loss += LossEntry(
                        category = LossCategory.UNRECOGNIZED_ENTRY,
                        subject = path,
                        userMessage = "Archive file '$path' is not recognized and was skipped during import.",
                        guidance = "No action is needed unless this file holds custom data you want to keep separately.",
                        technicalDetail = "$path: unrecognized .oar entry, not carried",
                    )
                }
            }
        }
        if (terrainSamples == null) {
            loss += LossEntry(
                category = LossCategory.MISSING_TERRAIN,
                subject = "terrains/*.r32",
                userMessage = "This archive did not include a terrain heightmap, so the world will start with flat ground.",
                guidance = "Include a terrains/*.r32 file in the .oar or add terrain/heightmap.r32 if you want sculpted terrain.",
                technicalDetail = "no terrains/*.r32 in archive; world has no heightmap (host will use flat terrain)",
            )
        }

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
        )
        return OarImportResult(LpWorldPackage(manifest, WorldScene(objects, parcels), entries), LossReport(loss))
    }

    /** Export a classic package back to .oar; losses named, never silent. */
    fun exportOar(pkg: LpWorldPackage): Pair<ByteArray, LossReport> {
        require(pkg.manifest.kind == WorldKind.CLASSIC) { "only classic worlds export to .oar" }
        val loss = mutableListOf<LossEntry>()
        val tar = TarWriter()
        val c = pkg.manifest.classic ?: ClassicSpec()
        tar.add(
            "archive.xml",
            writeXmlBytes(includeDeclaration = false) {
                writeStartElement("archive")
                writeAttribute("major_version", "0")
                writeAttribute("minor_version", "8")
                element("creation_info") {
                    textElement("datetime", (System.currentTimeMillis() / 1000).toString())
                    textElement("id", pkg.manifest.id)
                }
                element("region_info") {
                    textElement("is_megaregion", "false")
                    textElement("size_x", c.regionSize[0].toString())
                    textElement("size_y", c.regionSize[1].toString())
                }
                writeEndElement()
            },
        )
        val roots = pkg.scene.objects.filter { it.parentId.isEmpty() }
        val children = pkg.scene.objects.filter { it.parentId.isNotEmpty() }.groupBy { it.parentId }
        for (root in roots) {
            val group = writeXmlBytes(includeDeclaration = true) {
                element("SceneObjectGroup") {
                    element("RootPart") {
                        writePartXml(root)
                    }
                    val kids = children[root.id].orEmpty()
                    if (kids.isEmpty()) {
                        writeEmptyElement("OtherParts")
                    } else {
                        element("OtherParts") {
                            for (kid in kids) {
                                element("Part") {
                                    writePartXml(kid)
                                }
                            }
                        }
                    }
                }
            }
            val safeId = requireSafeSegment(root.id, "object id")
            val pos = "${root.position[0].toInt()}-${root.position[1].toInt()}-${root.position[2].toInt()}"
            val suffix = "_${pos}__${safeId}.xml"
            val maxSafeBytes = TarWriter.MAX_NAME_BYTES - "objects/".length - suffix.toByteArray(Charsets.UTF_8).size
            require(maxSafeBytes >= 0) {
                "object id '$safeId' exceeds ustar 100-byte entry name limit"
            }
            val safe = sanitizeFilename(root.name).take(minOf(MAX_OBJECT_NAME_PREFIX, maxSafeBytes))
            tar.add("objects/$safe$suffix", group)
        }
        for ((path, data) in pkg.entries) {
            requireSafeTarPath(path)
            val safePath = validateArchiveEntryPath(path)
            when {
                safePath.startsWith("assets/") -> {
                    val assetId = requireSafeSegment(safePath.removePrefix("assets/"), "asset id")
                    val entryPath = "assets/${assetId}_asset.bin"
                    require(entryPath.toByteArray(Charsets.UTF_8).size <= TarWriter.MAX_NAME_BYTES) {
                        "asset id '$assetId' exceeds ustar 100-byte entry name limit"
                    }
                    // Type/extension were normalized away on import; OpenSim
                    // keys assets by UUID, the suffix is advisory.
                    tar.add(entryPath, data)
                    loss += LossEntry(
                        category = LossCategory.ASSET_METADATA,
                        subject = assetId,
                        userMessage = "Asset '$assetId' was exported with a generic filename because .lpworld v1 does not store original .oar type suffixes.",
                        guidance = "OpenSim matches assets by UUID, so this usually loads fine; verify custom asset types if needed.",
                        technicalDetail = "asset $assetId exported as ${assetId}_asset.bin (original type suffix not preserved in .lpworld v1)",
                    )
                }
                safePath == "terrain/heightmap.r32" -> tar.add("terrains/terrain.r32", data)
                safePath == "map.png" -> {
                    loss += LossEntry(
                        category = LossCategory.EXPORT_OMISSION,
                        subject = "map.png",
                        userMessage = "The map.png preview image was not exported because OpenSim .oar archives have no map tile slot.",
                        guidance = "Keep the .lpworld package if you want to preserve the custom picker map tile.",
                        technicalDetail = "map.png has no .oar equivalent; not exported",
                    )
                }
                else -> {
                    loss += LossEntry(
                        category = LossCategory.EXPORT_OMISSION,
                        subject = safePath,
                        userMessage = "Package file '$safePath' has no OpenSim .oar equivalent and was not exported.",
                        guidance = "Keep the original .lpworld file if you need '$safePath' preserved.",
                        technicalDetail = "$safePath not exported to .oar",
                    )
                }
            }
        }
        for (p in pkg.scene.parcels) {
            val parcelId = requireSafeSegment(p.id, "parcel id")
            val entryPath = "landdata/${parcelId}.xml"
            require(entryPath.toByteArray(Charsets.UTF_8).size <= TarWriter.MAX_NAME_BYTES) {
                "parcel id '$parcelId' exceeds ustar 100-byte entry name limit"
            }
            tar.add(
                entryPath,
                writeXmlBytes(includeDeclaration = true) {
                    element("LandData") {
                        textElement("GlobalID", parcelId)
                        textElement("Name", p.name)
                        textElement("Description", p.description)
                    }
                },
            )
            loss += LossEntry(
                category = LossCategory.PARCEL_FIELD,
                subject = p.name.ifBlank { p.id },
                userMessage = "Parcel '${p.name.ifBlank { p.id }}' was exported with its name and description only.",
                guidance = "Reconfigure parcel media, music, land boundaries, and ownership after loading the .oar in OpenSim.",
                technicalDetail = "parcel '${p.name}' exported with name/description only (bitmap, media, owner were not in .lpworld v1)",
            )
        }
        val out = ByteArrayOutputStream()
        GZIPOutputStream(out).use { it.write(tar.finish()) }
        return out.toByteArray() to LossReport(loss)
    }

    private fun parcelFieldLoss(displayParcel: String, rawParcel: String, field: String): LossEntry {
        val (userMessage, guidance) = when (field) {
            "MediaURL" -> (
                "Parcel '$displayParcel' had a media stream URL that is not carried into .lpworld v1." to
                    "Set the parcel media stream again in your host or viewer if you need web or video playback."
                )
            "MusicURL" -> (
                "Parcel '$displayParcel' had a music stream URL that is not carried into .lpworld v1." to
                    "Configure the parcel audio stream again on your host if you want background music."
                )
            "Bitmap" -> (
                "Parcel '$displayParcel' had custom land-boundary data that is not carried into .lpworld v1." to
                    "Parcel name and description were preserved; recreate parcel subdivisions later if needed."
                )
            "OwnerID" -> (
                "Parcel '$displayParcel' had an OpenSim owner ID that is not carried into .lpworld v1." to
                    "Local and federated world ownership is managed by your host or Ed25519 key instead."
                )
            else -> (
                "Parcel '$displayParcel' had setting '$field' that is not carried into .lpworld v1." to
                    "Review parcel settings after opening the world."
                )
        }
        return LossEntry(
            category = LossCategory.PARCEL_FIELD,
            subject = displayParcel,
            userMessage = userMessage,
            guidance = guidance,
            technicalDetail = "parcel $rawParcel: $field not carried into .lpworld v1",
        )
    }

    // --- SceneObjectGroup XML (the subset .lpworld v1 maps) ---

    private fun decodeXmlEntry(path: String, data: ByteArray): String {
        require(data.size <= MAX_XML_ENTRY_BYTES) {
            "$path: XML entry size ${data.size} bytes exceeds maximum of $MAX_XML_ENTRY_BYTES bytes"
        }
        return data.decodeToString()
    }

    private fun parseObjectGroup(xml: String, path: String, loss: MutableList<LossEntry>): List<WorldObject> {
        val parts = mutableListOf<Pair<String, Boolean>>() // xml, isRoot
        val rootXml = between(xml, "<RootPart>", "</RootPart>")
        if (rootXml != null) parts += rootXml to true
        val other = between(xml, "<OtherParts>", "</OtherParts>") ?: ""
        val openTag = "<Part>"
        val closeTag = "</Part>"
        var pos = 0
        while (pos < other.length) {
            val openIdx = other.indexOf(openTag, pos)
            if (openIdx < 0) break
            val openEnd = openIdx + openTag.length
            val closeIdx = other.indexOf(closeTag, openEnd)
            if (closeIdx < 0) break
            require(parts.size < MAX_PARTS_PER_GROUP) {
                "$path: object group exceeds maximum of $MAX_PARTS_PER_GROUP parts"
            }
            parts += other.substring(openEnd, closeIdx) to false
            pos = closeIdx + closeTag.length
        }
        if (parts.isEmpty()) {
            loss += LossEntry(
                category = LossCategory.OBJECT_PARSE,
                subject = path,
                userMessage = "Object file '$path' did not contain any valid object parts and was skipped.",
                guidance = "Inspect the source .oar archive if an expected object is missing from the scene.",
                technicalDetail = "$path: no SceneObjectPart found; object not imported",
            )
            return emptyList()
        }
        val rootId = guid(parts.first().first, "UUID") ?: ""
        return parts.map { (part, isRoot) ->
            val name = unescape(tag(part, "Name") ?: "")
            if (part.contains("<TaskInventory>") && !part.contains("<TaskInventory />")) {
                val displayName = name.ifBlank { path }
                loss += LossEntry(
                    category = LossCategory.TASK_INVENTORY,
                    subject = displayName,
                    userMessage = "Scripts and stored contents inside object '$displayName' are not carried into .lpworld v1.",
                    guidance = "The object's appearance was imported, but LSL scripts and object inventory do not run in .lpworld v1.",
                    technicalDetail = "object '$name': task inventory (scripts/contents) not carried into .lpworld v1",
                )
            }
            val sculptTex = guid(part, "SculptTexture") ?: ""
            val sculptType = tag(part, "SculptType")?.toIntOrNull() ?: 0
            val sound = guid(part, "SoundID") ?: ""
            val profileCurve = tag(part, "ProfileCurve")?.toIntOrNull() ?: 1
            val pathCurve = tag(part, "PathCurve")?.toIntOrNull() ?: 16
            val textureEntry = tag(part, "TextureEntry") ?: ""
            val refs = WorldObject.extractFieldAssetRefs(sculptTex, sound).toMutableList()
            if (textureEntry.isNotBlank()) {
                when (val decoded = TextureEntryDecoder.decode(textureEntry)) {
                    is TextureEntryDecodeResult.Decoded -> {
                        for (assetId in decoded.allAssetIds) {
                            if (assetId !in refs) refs += assetId
                        }
                    }
                    is TextureEntryDecodeResult.Malformed -> Unit // preserved verbatim; validator reports error
                }
            }
            val faces = PrimGeometry.estimateFaces(
                profileCurve = profileCurve,
                pathCurve = pathCurve,
                sculptType = sculptType,
                sculptTexture = sculptTex,
                profileHollow = tag(part, "ProfileHollow")?.toIntOrNull() ?: 0,
                pathBegin = tag(part, "PathBegin")?.toIntOrNull() ?: 0,
                pathEnd = tag(part, "PathEnd")?.toIntOrNull() ?: 0,
                profileBegin = tag(part, "ProfileBegin")?.toIntOrNull() ?: 0,
                profileEnd = tag(part, "ProfileEnd")?.toIntOrNull() ?: 0,
            )
            WorldObject(
                id = guid(part, "UUID") ?: UUID.randomUUID().toString(),
                name = name,
                position = coords(part, if (isRoot) "GroupPosition" else "OffsetPosition", VEC3_AXES, listOf(0.0, 0.0, 0.0)),
                rotation = coords(part, "RotationOffset", QUAT_AXES, listOf(0.0, 0.0, 0.0, 1.0)),
                scale = coords(part, "Scale", VEC3_AXES, listOf(1.0, 1.0, 1.0)),
                linkNum = tag(part, "LinkNum")?.toIntOrNull() ?: 0,
                parentId = if (isRoot) "" else rootId,
                profileCurve = profileCurve,
                pathCurve = pathCurve,
                faces = faces,
                sculptTexture = sculptTex,
                sculptType = sculptType,
                textureEntry = textureEntry,
                extraParams = tag(part, "ExtraParams") ?: "",
                particleSystem = tag(part, "ParticleSystem") ?: "",
                text = unescape(tag(part, "Text") ?: ""),
                soundId = sound,
                assetRefs = refs,
            )
        }
    }

    private fun XMLStreamWriter.writePartXml(o: WorldObject) {
        writeStartElement("SceneObjectPart")
        writeNamespace("xsi", "http://www.w3.org/2001/XMLSchema-instance")
        writeNamespace("xsd", "http://www.w3.org/2001/XMLSchema")
        element("UUID") { textElement("Guid", o.id) }
        textElement("Name", o.name)
        coordsElement("GroupPosition", VEC3_AXES, o.position)
        coordsElement("OffsetPosition", VEC3_AXES, o.position)
        coordsElement("RotationOffset", QUAT_AXES, o.rotation)
        textElement("LinkNum", o.linkNum.toString())
        element("Shape") {
            textElement("ProfileCurve", o.profileCurve.toString())
            textElement("PathCurve", o.pathCurve.toString())
            if (o.textureEntry.isNotEmpty()) textElement("TextureEntry", o.textureEntry)
            if (o.extraParams.isNotEmpty()) textElement("ExtraParams", o.extraParams)
            element("SculptTexture") { textElement("Guid", o.sculptTexture.ifEmpty { WorldValidator.ZERO_UUID }) }
            textElement("SculptType", o.sculptType.toString())
        }
        coordsElement("Scale", VEC3_AXES, o.scale)
        if (o.text.isNotEmpty()) textElement("Text", o.text)
        if (o.particleSystem.isNotEmpty()) textElement("ParticleSystem", o.particleSystem)
        if (o.soundId.isNotEmpty()) element("SoundID") { textElement("Guid", o.soundId) }
        writeEndElement()
    }

    private fun writeXmlBytes(
        includeDeclaration: Boolean = true,
        block: XMLStreamWriter.() -> Unit,
    ): ByteArray {
        val out = ByteArrayOutputStream()
        val writer = XMLOutputFactory.newInstance().createXMLStreamWriter(out, "UTF-8")
        try {
            if (includeDeclaration) {
                writer.writeStartDocument("utf-8", "1.0")
            }
            writer.block()
            if (includeDeclaration) {
                writer.writeEndDocument()
            }
            writer.flush()
        } finally {
            writer.close()
        }
        return out.toByteArray()
    }

    private fun XMLStreamWriter.element(name: String, block: XMLStreamWriter.() -> Unit) {
        writeStartElement(name)
        block()
        writeEndElement()
    }

    private fun XMLStreamWriter.textElement(name: String, value: String) {
        writeStartElement(name)
        writeCharacters(value)
        writeEndElement()
    }

    private fun XMLStreamWriter.coordsElement(name: String, axes: List<String>, values: List<Double>) {
        element(name) {
            for (i in axes.indices) {
                textElement(axes[i], values[i].toString())
            }
        }
    }

    private val safeFilenameRegex = Regex("[^A-Za-z0-9_-]")

    private fun sanitizeFilename(s: String): String =
        s.replace(safeFilenameRegex, "_")

    // --- tiny XML helpers (elements are machine-generated, no namespaces in tags we read) ---

    private fun tag(xml: String, name: String): String? =
        between(xml, "<$name>", "</$name>")?.trim()

    private fun guid(xml: String, name: String): String? {
        val inner = tag(xml, name) ?: return null
        return tag(inner, "Guid") ?: inner.takeIf { it.isNotEmpty() }
    }

    private fun between(s: String, open: String, close: String): String? {
        val a = s.indexOf(open); if (a < 0) return null
        val b = s.indexOf(close, a + open.length); if (b < 0) return null
        return s.substring(a + open.length, b)
    }

    private val VEC3_AXES = listOf("X", "Y", "Z")
    private val QUAT_AXES = listOf("X", "Y", "Z", "W")

    private fun coords(xml: String, name: String, axes: List<String>, fallback: List<Double>): List<Double> {
        val inner = tag(xml, name) ?: return fallback
        return axes.map { axis -> tag(inner, axis)?.toDoubleOrNull() ?: return fallback }
    }

    private fun unescape(s: String) = s.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")

    // --- path safety ---

    private val SAFE_SEGMENT_RE = Regex("^[A-Za-z0-9._-]+$")

    internal fun requireSafeSegment(value: String, label: String): String {
        require(value.isNotBlank() && value != "." && value != ".." && SAFE_SEGMENT_RE.matches(value)) {
            "unsafe $label: '$value'"
        }
        return value
    }

    internal fun requireSafeTarPath(name: String, maxBytes: Int? = null) {
        require(name.isNotBlank()) { "unsafe tar entry path: blank name" }
        require(name.none { it == '\u0000' || it.isISOControl() } && !name.contains('\\')) {
            "unsafe tar entry path: '$name'"
        }
        require(!name.startsWith("/") && !name.endsWith("/")) {
            "unsafe tar entry path: '$name'"
        }
        val segments = name.split('/')
        require(segments.none { it.isEmpty() || it == "." || it == ".." }) {
            "unsafe tar entry path: '$name'"
        }
        if (maxBytes != null) {
            require(name.toByteArray(Charsets.UTF_8).size <= maxBytes) {
                "tar entry path exceeds $maxBytes-byte ustar name limit: '$name'"
            }
        }
    }

    // --- tar.gz ---

    internal fun readTarGz(
        bytes: ByteArray,
        limits: ArchiveLimits = ArchiveLimits.DEFAULT,
    ): List<Pair<String, ByteArray>> {
        val out = mutableListOf<Pair<String, ByteArray>>()
        val seen = HashSet<String>()
        val counting = CountingInputStream(ByteArrayInputStream(bytes))
        val budget = ArchiveBudget(limits) { counting.bytesRead }
        val header = ByteArray(512)
        GZIPInputStream(counting).use { gz ->
            while (true) {
                val read = readFullyOrEof(gz, header, budget)
                if (read == 0) break
                if (read < 512) {
                    throw IllegalArgumentException("truncated tar header ($read bytes)")
                }
                if (header.all { it == 0.toByte() }) break
                val name = header.copyOfRange(0, 100).decodeToString().trimEnd('\u0000').trim()
                val prefix = header.copyOfRange(345, 500).decodeToString().trimEnd('\u0000').trim()
                val sizeText = header.copyOfRange(124, 136).decodeToString().trimEnd('\u0000', ' ').trimStart(' ')
                val type = Char(header[156].toInt() and 0xFF)
                val isRegularFile = type == '0' || type == '\u0000'
                val size = if (sizeText.isEmpty()) {
                    if (isRegularFile) {
                        throw IllegalArgumentException("invalid tar octal size '$sizeText' for '$name'")
                    }
                    0L
                } else {
                    if (!sizeText.all { it in '0'..'7' }) {
                        throw IllegalArgumentException("invalid tar octal size '$sizeText' for '$name'")
                    }
                    sizeText.toLongOrNull(8)
                        ?: throw IllegalArgumentException("overflowing tar octal size '$sizeText' for '$name'")
                }
                if (size < 0L) {
                    throw IllegalArgumentException("negative tar entry size ($size) for '$name'")
                }
                val remainder = size % 512L
                val padding = if (remainder == 0L) 0L else 512L - remainder
                budget.recordEntry(name)
                if (isRegularFile) {
                    val rawPath = if (prefix.isNotEmpty()) "$prefix/$name" else name
                    val full = validateArchiveEntryPath(rawPath)
                    if (!seen.add(full)) {
                        throw IllegalArgumentException("duplicate archive entry path: $full")
                    }
                    val payload = readExactBounded(gz, size, budget, full)
                    out += full to payload
                    if (padding > 0L) {
                        discardExactBounded(gz, padding, budget, "padding for '$full'", countAgainstTotal = false)
                    }
                } else {
                    if (size > 0L) {
                        discardExactBounded(gz, size, budget, "non-file entry '$name'", countAgainstTotal = true)
                    }
                    if (padding > 0L) {
                        discardExactBounded(gz, padding, budget, "padding for '$name'", countAgainstTotal = false)
                    }
                }
            }
        }
        return out
    }

    private const val MAX_OBJECT_NAME_PREFIX = 32

    internal class TarWriter {
        companion object {
            const val MAX_NAME_BYTES = 100
            const val MAX_PREFIX_BYTES = 155
        }

        private val out = ByteArrayOutputStream()

        fun add(name: String, data: ByteArray) {
            requireSafeTarPath(name)
            val safeName = validateArchiveEntryPath(name)
            val (prefix, entryName) = splitUstarPath(safeName)
            val h = ByteArray(512)
            fun put(off: Int, maxLen: Int, s: String) {
                val bytes = s.toByteArray(Charsets.UTF_8)
                require(off >= 0 && maxLen >= 0 && off + maxLen <= h.size) {
                    "tar header field out of bounds: off=$off maxLen=$maxLen"
                }
                require(bytes.size <= maxLen) {
                    "tar header field at offset $off exceeds $maxLen UTF-8 bytes (${bytes.size})"
                }
                bytes.copyInto(h, off)
            }
            put(0, MAX_NAME_BYTES, entryName)
            put(100, 8, "0000644\u0000")
            put(108, 8, "0000000\u0000")
            put(116, 8, "0000000\u0000")
            put(124, 12, String.format(Locale.ROOT, "%011o\u0000", data.size))
            val mtime = (System.currentTimeMillis() / 1000L).coerceAtLeast(0L)
            put(136, 12, String.format(Locale.ROOT, "%011o\u0000", mtime))
            h[156] = '0'.code.toByte()
            put(257, 8, "ustar\u000000")
            if (prefix.isNotEmpty()) {
                put(345, MAX_PREFIX_BYTES, prefix)
            }
            for (i in 148 until 156) h[i] = ' '.code.toByte()
            put(148, 8, String.format(Locale.ROOT, "%06o\u0000 ", h.sumOf { it.toInt() and 0xFF }))
            out.write(h); out.write(data)
            out.write(ByteArray((512 - data.size % 512) % 512))
        }

        private fun splitUstarPath(path: String): Pair<String, String> {
            if (path.toByteArray(Charsets.UTF_8).size <= MAX_NAME_BYTES) return "" to path
            var idx = path.lastIndexOf('/')
            while (idx > 0) {
                val prefix = path.substring(0, idx)
                val entryName = path.substring(idx + 1)
                if (entryName.isNotEmpty()) {
                    val nameBytes = entryName.toByteArray(Charsets.UTF_8).size
                    if (nameBytes > MAX_NAME_BYTES) break
                    val prefixBytes = prefix.toByteArray(Charsets.UTF_8).size
                    if (prefixBytes <= MAX_PREFIX_BYTES) return prefix to entryName
                }
                idx = path.lastIndexOf('/', idx - 1)
            }
            throw IllegalArgumentException(
                "tar entry name cannot fit in ustar prefix ($MAX_PREFIX_BYTES) / name ($MAX_NAME_BYTES) UTF-8 bytes: $path",
            )
        }

        fun finish(): ByteArray { out.write(ByteArray(1024)); return out.toByteArray() }
    }

    /** Float32 heightmap helper for tests/host: row-major, little-endian (OpenSim .r32). */
    fun heightmapBytes(samples: FloatArray): ByteArray {
        val buf = ByteBuffer.allocate(samples.size * 4).order(ByteOrder.LITTLE_ENDIAN)
        samples.forEach { buf.putFloat(it) }
        return buf.array()
    }
}

package app.linkpoint.worlds.format

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.EOFException
import java.io.InputStream
import java.io.OutputStream
import java.io.StringReader
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Locale
import java.util.UUID
import java.util.zip.GZIPInputStream
import java.util.zip.GZIPOutputStream
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream
import javax.imageio.ImageIO
import javax.xml.XMLConstants
import javax.xml.parsers.DocumentBuilderFactory
import javax.xml.stream.XMLOutputFactory
import javax.xml.stream.XMLStreamWriter
import org.w3c.dom.Document
import org.w3c.dom.Element
import org.w3c.dom.Node
import org.xml.sax.ErrorHandler
import org.xml.sax.InputSource
import org.xml.sax.SAXParseException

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
 * assets/ uuid_type files, landdata/ XML, terrains/ .r32/.f32/.raw/.png/.bmp)
 * <-> classic .lpworld. Structured fields are mapped; opaque blobs
 * (TextureEntry, ExtraParams, ParticleSystem) are preserved verbatim as
 * base64; anything else is named in the loss report.
 */
object OarImporter {

    /** Maximum decoded XML entry size (bytes) accepted from an .oar archive. */
    const val MAX_XML_ENTRY_BYTES = 8 * 1024 * 1024

    /** Maximum parts (root + linked children) allowed in a single SceneObjectGroup. */
    const val MAX_PARTS_PER_GROUP = ViewerLimits.MAX_LINKED_PARTS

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

    private val ZERO_BLOCK_512 = ByteArray(512)
    private val ZERO_BLOCK_1024 = ByteArray(1024)

    @JvmOverloads
    fun importOar(
        bytes: ByteArray,
        title: String,
        id: String = UUID.randomUUID().toString(),
        limits: ArchiveLimits = ArchiveLimits.DEFAULT,
    ): OarImportResult {
        val entries = LinkedHashMap<String, ByteArray>()
        val (manifest, scene, loss) = streamOarEntries(
            input = ByteArrayInputStream(bytes),
            title = title,
            id = id,
            limits = limits,
            onBinaryEntry = { zipPath, size, stream ->
                val data = readBoundedBytes(stream, size)
                entries[zipPath] = data
                data.size.toLong()
            },
        )
        return OarImportResult(LpWorldPackage(manifest, scene, entries), loss)
    }

    /** Stream an OpenSim .oar directly into a .lpworld zip stream without buffering asset payloads in RAM. */
    @JvmOverloads
    fun importOar(
        input: InputStream,
        output: OutputStream,
        title: String,
        id: String = UUID.randomUUID().toString(),
        limits: ArchiveLimits = ArchiveLimits.DEFAULT,
    ): LossReport {
        val copyBuf = ByteArray(STREAM_COPY_BUFFER_BYTES)
        val writtenEntries = HashSet<String>()
        lateinit var report: LossReport
        ZipOutputStream(NonClosingOutputStream(output)).use { zip ->
            val (manifest, scene, loss) = streamOarEntries(
                input = input,
                title = title,
                id = id,
                limits = limits,
                onBinaryEntry = { zipPath, _, stream ->
                    val safePath = validateEntryPath(zipPath)
                    if (writtenEntries.add(safePath)) {
                        zip.putNextEntry(ZipEntry(safePath))
                        val written = copyStream(stream, zip, copyBuf)
                        zip.closeEntry()
                        written
                    } else {
                        drainStream(stream, copyBuf)
                    }
                },
            )
            zip.putNextEntry(ZipEntry("world.json"))
            zip.write(manifest.toJson().render().toByteArray(Charsets.UTF_8))
            zip.closeEntry()

            zip.putNextEntry(ZipEntry("scene.json"))
            zip.write(scene.toJson().render().toByteArray(Charsets.UTF_8))
            zip.closeEntry()

            report = loss
        }
        return report
    }

    private fun streamOarEntries(
        input: InputStream,
        title: String,
        id: String,
        limits: ArchiveLimits,
        onBinaryEntry: (zipPath: String, size: Long, stream: InputStream) -> Long,
    ): Triple<WorldManifest, WorldScene, LossReport> {
        val loss = mutableListOf<LossEntry>()
        val objects = mutableListOf<WorldObject>()
        val parcels = mutableListOf<Parcel>()
        val assetTypes = LinkedHashMap<String, String>()
        var terrainSamples: Int? = null
        var regionSize = listOf(256, 256)
        var hasArchiveRegionSize = false

        forEachTarGzEntry(input, limits) { rawPath, size, stream ->
            val path = rawPath.removePrefix("./")
            requireSafeTarPath(path)
            val lower = path.lowercase(Locale.ROOT)
            when {
                path == "archive.xml" -> {
                    val xml = decodeXmlEntry(path, size, stream)
                    val doc = runCatching { parseXml(xml) }.getOrElse { e ->
                        loss += LossEntry(
                            category = LossCategory.REGION_SETTINGS,
                            subject = "archive.xml",
                            userMessage = "Region metadata in 'archive.xml' could not be parsed and default region dimensions were used.",
                            guidance = "Verify region size in world.json after import.",
                            technicalDetail = "archive.xml: failed to parse XML (${e.message})",
                        )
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
                    objects += parseObjectGroup(decodeXmlEntry(path, size, stream), path, loss)
                }
                path.startsWith("assets/") -> {
                    val file = path.removePrefix("assets/")
                    require(!file.contains('/')) { "unsafe asset path: $path" }
                    val underscore = file.indexOf('_')
                    if (underscore > 0 && underscore < file.lastIndex) {
                        val assetId = requireSafeSegment(file.substring(0, underscore), "asset id")
                        val suffix = requireSafeSegment(file.substring(underscore + 1), "asset suffix")
                        val assetKey = validateArchiveEntryPath("assets/$assetId")
                        onBinaryEntry(assetKey, size, stream)
                        assetTypes[assetId] = suffix
                    } else {
                        val assetId = requireSafeSegment(file.substringBefore('_'), "asset id")
                        val assetKey = validateArchiveEntryPath("assets/$assetId")
                        onBinaryEntry(assetKey, size, stream)
                        loss += LossEntry(
                            category = LossCategory.ASSET_METADATA,
                            subject = file,
                            userMessage = "Asset '$file' did not include a standard type label and was stored under '$assetId'.",
                            guidance = "Preview the world to confirm the asset still loads as expected.",
                            technicalDetail = "asset '$file' has no <uuid>_<type> name; stored under '$assetId'",
                        )
                    }
                }
                path.startsWith("terrains/") && (lower.endsWith(".r32") || lower.endsWith(".f32")) -> {
                    if (size <= 0L || size % 4L != 0L) {
                        loss += LossEntry(
                            category = LossCategory.MISSING_TERRAIN,
                            subject = path,
                            userMessage = "Terrain file '$path' has an invalid size and was skipped.",
                            guidance = "Provide a valid float32 .r32 or .f32 heightmap if you want sculpted terrain.",
                            technicalDetail = "$path: invalid float32 terrain byte size ($size); terrain not carried",
                        )
                    } else {
                        val byteCount = onBinaryEntry("terrain/heightmap.r32", size, stream)
                        val samples = (byteCount / 4L).toInt()
                        terrainSamples = samples
                        if (!hasArchiveRegionSize) {
                            val side = kotlin.math.sqrt(samples.toDouble()).toInt()
                            if (side * side == samples && side > 0) regionSize = listOf(side, side)
                        }
                    }
                }
                path.startsWith("terrains/") && lower.endsWith(".raw") -> {
                    val data = readBoundedBytes(stream, size)
                    val decoded = decodeRawTerrain(data, if (hasArchiveRegionSize) regionSize else null)
                    if (decoded == null) {
                        loss += LossEntry(
                            category = LossCategory.MISSING_TERRAIN,
                            subject = path,
                            userMessage = "Terrain file '$path' could not be decoded as a 13-channel LLRAW heightmap and was skipped.",
                            guidance = "Export terrain as .r32 or a valid 13-channel LLRAW .raw file and re-import.",
                            technicalDetail = "$path: invalid 13-channel LLRAW terrain (${data.size} bytes); terrain not carried",
                        )
                    } else {
                        val (r32Bytes, width, height) = decoded
                        onBinaryEntry("terrain/heightmap.r32", r32Bytes.size.toLong(), ByteArrayInputStream(r32Bytes))
                        terrainSamples = width * height
                        if (!hasArchiveRegionSize) regionSize = listOf(width, height)
                        loss += LossEntry(
                            category = LossCategory.REGION_SETTINGS,
                            subject = path,
                            userMessage = "Terrain height was imported from '$path', but extra LLRAW channels (water, parcel, and permission flags) are not carried into terrain/heightmap.r32.",
                            guidance = "Adjust water height and parcel permissions in world.json or your host if needed.",
                            technicalDetail = "$path: LLRAW channels 2-12 (water/parcel/permission flags) not carried into terrain/heightmap.r32",
                        )
                    }
                }
                path.startsWith("terrains/") && (lower.endsWith(".png") || lower.endsWith(".bmp")) -> {
                    val data = readBoundedBytes(stream, size)
                    val decoded = decodeImageTerrain(data)
                    if (decoded == null) {
                        loss += LossEntry(
                            category = LossCategory.MISSING_TERRAIN,
                            subject = path,
                            userMessage = "Image terrain file '$path' could not be decoded and was skipped.",
                            guidance = "Provide a valid PNG, BMP, or .r32 terrain file if you want sculpted terrain.",
                            technicalDetail = "$path: failed to decode image terrain; terrain not carried",
                        )
                    } else {
                        val (r32Bytes, width, height) = decoded
                        onBinaryEntry("terrain/heightmap.r32", r32Bytes.size.toLong(), ByteArrayInputStream(r32Bytes))
                        terrainSamples = width * height
                        if (!hasArchiveRegionSize) regionSize = listOf(width, height)
                    }
                }
                path.startsWith("terrains/") -> {
                    loss += LossEntry(
                        category = LossCategory.MISSING_TERRAIN,
                        subject = path,
                        userMessage = "Terrain file '$path' uses an unsupported format and was skipped.",
                        guidance = "Convert the terrain to .r32, .f32, .raw, .png, or .bmp and re-import.",
                        technicalDetail = "$path: unsupported terrain format, not carried",
                    )
                }
                path.startsWith("landdata/") && lower.endsWith(".xml") -> {
                    val xml = decodeXmlEntry(path, size, stream)
                    val doc = runCatching { parseXml(xml) }.getOrElse { e ->
                        if (xml.contains("<!DOCTYPE", ignoreCase = true)) {
                            loss += LossEntry(
                                category = LossCategory.PARCEL_FIELD,
                                subject = path,
                                userMessage = "Parcel file '$path' could not be parsed and was skipped.",
                                guidance = "Inspect the parcel XML in the source .oar archive if land metadata is missing.",
                                technicalDetail = "$path: failed to parse parcel XML (${e.message})",
                            )
                        } else {
                            // Linear fallback for malformed non-DOCTYPE parcel XML.
                            val rawName = tag(xml, "Name")
                            val parcelName = unescape(rawName ?: "")
                            val displayParcel = parcelName.ifBlank { path }
                            val rawParcel = parcelName.ifEmpty { path }
                            parcels += Parcel(
                                id = guid(xml, "GlobalID") ?: path,
                                name = parcelName,
                                description = unescape(tag(xml, "Description") ?: ""),
                            )
                            for (dropped in listOf("MediaURL", "MusicURL", "Bitmap", "OwnerID")) {
                                val v = tag(xml, dropped)
                                if (!v.isNullOrBlank() && v != WorldValidator.ZERO_UUID) {
                                    loss += parcelFieldLoss(displayParcel, rawParcel, dropped)
                                }
                            }
                        }
                        null
                    }
                    if (doc != null) {
                        val root = doc.documentElement
                        val parcelName = childText(root, "Name") ?: ""
                        val displayParcel = parcelName.ifBlank { path }
                        val rawParcel = parcelName.ifEmpty { path }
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
                                loss += parcelFieldLoss(displayParcel, rawParcel, dropped)
                            }
                        }
                        for (child in childElements(root)) {
                            if (child.tagName in mappedParcelTags || child.tagName in reportedKnown) continue
                            if (!isDefaultElement(child)) {
                                loss += parcelFieldLoss(displayParcel, rawParcel, child.tagName)
                            }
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
                technicalDetail = "no supported terrain in archive; world has no heightmap (host will use flat terrain)",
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
            assetTypes = assetTypes,
        )
        return Triple(manifest, WorldScene(objects, parcels), LossReport(loss))
    }

    /** Export a classic package back to .oar; losses named, never silent. */
    fun exportOar(pkg: LpWorldPackage): Pair<ByteArray, LossReport> {
        val out = ByteArrayOutputStream()
        val loss = exportOar(pkg, out)
        return out.toByteArray() to loss
    }

    /** Stream a classic in-memory package directly to a .oar tar.gz OutputStream. */
    fun exportOar(pkg: LpWorldPackage, output: OutputStream): LossReport =
        exportOarStreaming(
            manifest = pkg.manifest,
            scene = pkg.scene,
            entryPaths = pkg.entries.keys,
            writeEntry = { sourcePath, tarPath, tar ->
                tar.add(tarPath, pkg.entries.getValue(sourcePath))
            },
            output = output,
        )
    /** Stream a lazy ZipFile-backed classic archive directly to a .oar tar.gz OutputStream. */
    fun exportOar(archive: LpWorldArchive, output: OutputStream): LossReport =
        exportOarStreaming(
            manifest = archive.manifest,
            scene = archive.scene,
            entryPaths = archive.entrySizes.keys,
            writeEntry = { sourcePath, tarPath, tar ->
                val size = archive.entrySizes.getValue(sourcePath)
                val stream = archive.openEntry(sourcePath)
                    ?: throw IllegalStateException("missing archive entry: $sourcePath")
                stream.use { tar.add(tarPath, size, it) }
            },
            output = output,
        )

    private fun exportOarStreaming(
        manifest: WorldManifest,
        scene: WorldScene,
        entryPaths: Iterable<String>,
        writeEntry: (sourcePath: String, tarPath: String, tar: TarWriter) -> Unit,
        output: OutputStream,
    ): LossReport {
        require(manifest.kind == WorldKind.CLASSIC) { "only classic worlds export to .oar" }
        val loss = mutableListOf<LossEntry>()
        val c = manifest.classic ?: ClassicSpec()
        GZIPOutputStream(NonClosingOutputStream(output), STREAM_COPY_BUFFER_BYTES).use { gz ->
            val tar = TarWriter(gz)
            tar.add(
                "archive.xml",
                writeXmlBytes(includeDeclaration = false) {
                    writeStartElement("archive")
                    writeAttribute("major_version", "0")
                    writeAttribute("minor_version", "8")
                    element("creation_info") {
                        textElement("datetime", (System.currentTimeMillis() / 1000).toString())
                        textElement("id", manifest.id)
                    }
                    element("region_info") {
                        textElement("is_megaregion", "false")
                        textElement("size_x", c.regionSize[0].toString())
                        textElement("size_y", c.regionSize[1].toString())
                    }
                    writeEndElement()
                },
            )
            val roots = scene.objects.filter { it.parentId.isEmpty() }
            val children = scene.objects.filter { it.parentId.isNotEmpty() }.groupBy { it.parentId }
            for (root in roots) {
                val group = writeXmlBytes(includeDeclaration = true) {
                    element("SceneObjectGroup") {
                        element("RootPart") {
                            writePartXml(root, isRoot = true, groupPosition = root.position)
                        }
                        val kids = children[root.id].orEmpty()
                        if (kids.isEmpty()) {
                            writeEmptyElement("OtherParts")
                        } else {
                            element("OtherParts") {
                                for (kid in kids) {
                                    element("Part") {
                                        writePartXml(kid, isRoot = false, groupPosition = root.position)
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
            for (path in entryPaths) {
                requireSafeTarPath(path)
                val safePath = validateArchiveEntryPath(path)
                when {
                    safePath.startsWith("assets/") -> {
                        val assetId = requireSafeSegment(safePath.removePrefix("assets/"), "asset id")
                        val suffix = manifest.assetTypes[assetId]
                        if (!suffix.isNullOrEmpty()) {
                            val safeSuffix = requireSafeSegment(suffix, "asset suffix")
                            writeEntry(path, "assets/${assetId}_$safeSuffix", tar)
                        } else {
                            val entryPath = "assets/${assetId}_asset.bin"
                            require(entryPath.toByteArray(Charsets.UTF_8).size <= TarWriter.MAX_NAME_BYTES) {
                                "asset id '$assetId' exceeds ustar 100-byte entry name limit"
                            }
                            writeEntry(path, entryPath, tar)
                            loss += LossEntry(
                                category = LossCategory.ASSET_METADATA,
                                subject = assetId,
                                userMessage = "Asset '$assetId' was exported with a generic filename because its original .oar type suffix was not recorded.",
                                guidance = "OpenSim matches assets by UUID, so this usually loads fine; verify custom asset types if needed.",
                                technicalDetail = "asset $assetId exported as ${assetId}_asset.bin (original type suffix not recorded in manifest.assetTypes)",
                            )
                        }
                    }
                    safePath == "terrain/heightmap.r32" -> writeEntry(path, "terrains/terrain.r32", tar)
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
            for (p in scene.parcels) {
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
            tar.finish()
        }
        return LossReport(loss)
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

    private fun decodeXmlEntry(path: String, size: Long, stream: InputStream): String {
        require(size <= MAX_XML_ENTRY_BYTES.toLong()) {
            "$path: XML entry size $size bytes exceeds maximum of $MAX_XML_ENTRY_BYTES bytes"
        }
        val data = readBoundedBytes(stream, size)
        require(data.size <= MAX_XML_ENTRY_BYTES) {
            "$path: XML entry size ${data.size} bytes exceeds maximum of $MAX_XML_ENTRY_BYTES bytes"
        }
        return data.decodeToString()
    }

    private fun parseObjectGroup(xml: String, path: String, loss: MutableList<LossEntry>): List<WorldObject> {
        val doc = runCatching { parseXml(xml) }.getOrElse { e ->
            if (!xml.contains("<!DOCTYPE", ignoreCase = true)) {
                val fallback = parseObjectGroupLinear(xml, path, loss)
                if (fallback != null) return fallback
            }
            loss += LossEntry(
                category = LossCategory.OBJECT_PARSE,
                subject = path,
                userMessage = "Object file '$path' could not be parsed as valid XML and was skipped.",
                guidance = "Inspect the source .oar archive if an expected object is missing from the scene.",
                technicalDetail = "$path: failed to parse XML (${e.message}); object not imported",
            )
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
                            require(parts.size < MAX_PARTS_PER_GROUP) {
                                "$path: object group exceeds maximum of $MAX_PARTS_PER_GROUP parts"
                            }
                            val partEl = firstChild(child, "SceneObjectPart") ?: child
                            parts += partEl to false
                        }
                        "SceneObjectPart" -> {
                            require(parts.size < MAX_PARTS_PER_GROUP) {
                                "$path: object group exceeds maximum of $MAX_PARTS_PER_GROUP parts"
                            }
                            parts += child to false
                        }
                    }
                }
            }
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
            val name = childText(part, "Name") ?: ""
            val displayName = name.ifBlank { path }
            val shape = firstChild(part, "Shape")

            // Audit unmapped non-default fields on SceneObjectPart (no silent drops).
            for (child in childElements(part)) {
                val tagName = child.tagName
                if (tagName == "TaskInventory") {
                    if (childElements(child).isNotEmpty() || child.textContent.isNotBlank()) {
                        loss += LossEntry(
                            category = LossCategory.TASK_INVENTORY,
                            subject = displayName,
                            userMessage = "Scripts and stored contents inside object '$displayName' are not carried into .lpworld v1.",
                            guidance = "The object's appearance was imported, but LSL scripts and object inventory do not run in .lpworld v1.",
                            technicalDetail = "object '$name': task inventory (scripts/contents) not carried into .lpworld v1",
                        )
                    }
                } else if (tagName !in MAPPED_PART_TAGS) {
                    if (!isDefaultElement(child)) {
                        loss += LossEntry(
                            category = LossCategory.OBJECT_PARSE,
                            subject = displayName,
                            userMessage = "Field '$tagName' on object '$displayName' is not carried into .lpworld v1.",
                            guidance = "Preview the object after import to confirm its appearance matches expectations.",
                            technicalDetail = "object '$name': SceneObjectPart.$tagName not carried into .lpworld v1",
                        )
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
                        loss += LossEntry(
                            category = LossCategory.OBJECT_PARSE,
                            subject = displayName,
                            userMessage = "Shape field '$tagName' on object '$displayName' is not carried into .lpworld v1.",
                            guidance = "Preview the object after import to confirm its shape matches expectations.",
                            technicalDetail = "object '$name': Shape.$tagName not carried into .lpworld v1",
                        )
                    }
                }
            }

            val sculptTex = (shape?.let { guid(it, "SculptTexture") } ?: guid(part, "SculptTexture")).orEmpty()
            val sculptType = shape?.let { childInt(it, "SculptType") } ?: 0
            val sound = guid(part, "SoundID") ?: ""
            val rawFlags = childText(part, "Flags")?.trim() ?: ""
            val flags = if (rawFlags.equals("None", ignoreCase = true)) "" else rawFlags

            val partScale = coordsOrNull(part, "Scale", VEC3_AXES)
                ?: shape?.let { coordsOrNull(it, "Scale", VEC3_AXES) }
                ?: listOf(1.0, 1.0, 1.0)
            val profileCurve = shape?.let { childInt(it, "ProfileCurve") } ?: 1
            val pathCurve = shape?.let { childInt(it, "PathCurve") } ?: 16
            val pathBegin = shape?.let { childInt(it, "PathBegin") } ?: 0
            val pathEnd = shape?.let { childInt(it, "PathEnd") } ?: 0
            val pathScaleX = shape?.let { childInt(it, "PathScaleX") } ?: 100
            val pathScaleY = shape?.let { childInt(it, "PathScaleY") } ?: 100
            val pathShearX = shape?.let { childInt(it, "PathShearX") } ?: 0
            val pathShearY = shape?.let { childInt(it, "PathShearY") } ?: 0
            val pathTaperX = shape?.let { childInt(it, "PathTaperX") } ?: 0
            val pathTaperY = shape?.let { childInt(it, "PathTaperY") } ?: 0
            val profileBegin = shape?.let { childInt(it, "ProfileBegin") } ?: 0
            val profileEnd = shape?.let { childInt(it, "ProfileEnd") } ?: 0
            val profileHollow = shape?.let { childInt(it, "ProfileHollow") } ?: 0
            val textureEntry = shape?.let { childText(it, "TextureEntry")?.trim() } ?: ""

            val refs = WorldObject.extractFieldAssetRefs(sculptTex, sound).toMutableList()
            if (textureEntry.isNotEmpty()) {
                when (val decoded = TextureEntryDecoder.decode(textureEntry)) {
                    is TextureEntryDecodeResult.Decoded -> {
                        for (assetId in decoded.allAssetIds) {
                            if (assetId !in refs) refs += assetId
                        }
                    }
                    is TextureEntryDecodeResult.Malformed -> Unit // preserved verbatim; validator warns
                }
            }
            val faces = PrimGeometry.estimateFaces(
                profileCurve = profileCurve,
                pathCurve = pathCurve,
                sculptType = sculptType,
                sculptTexture = sculptTex,
                profileHollow = profileHollow,
                pathBegin = pathBegin,
                pathEnd = pathEnd,
                profileBegin = profileBegin,
                profileEnd = profileEnd,
            )
            WorldObject(
                id = guid(part, "UUID") ?: UUID.randomUUID().toString(),
                name = name,
                position = coords(part, if (isRoot) "GroupPosition" else "OffsetPosition", VEC3_AXES, listOf(0.0, 0.0, 0.0)),
                rotation = coords(part, "RotationOffset", QUAT_AXES, listOf(0.0, 0.0, 0.0, 1.0)),
                scale = partScale,
                linkNum = childInt(part, "LinkNum") ?: 0,
                parentId = if (isRoot) "" else rootId,
                profileCurve = profileCurve,
                pathCurve = pathCurve,
                pathBegin = pathBegin,
                pathEnd = pathEnd,
                pathScale = listOf(pathScaleX, pathScaleY),
                pathShear = listOf(pathShearX, pathShearY),
                pathTwist = shape?.let { childInt(it, "PathTwist") } ?: 0,
                pathTwistBegin = shape?.let { childInt(it, "PathTwistBegin") } ?: 0,
                pathTaper = listOf(pathTaperX, pathTaperY),
                pathRevolutions = shape?.let { childInt(it, "PathRevolutions") } ?: 0,
                pathRadiusOffset = shape?.let { childInt(it, "PathRadiusOffset") } ?: 0,
                pathSkew = shape?.let { childInt(it, "PathSkew") } ?: 0,
                profileBegin = profileBegin,
                profileEnd = profileEnd,
                profileHollow = profileHollow,
                hollowShape = shape?.let { childText(it, "HollowShape")?.trim()?.ifEmpty { "Same" } } ?: "Same",
                pCode = shape?.let { childInt(it, "PCode") } ?: 9,
                flags = flags,
                faces = faces,
                sculptTexture = sculptTex,
                sculptType = sculptType,
                textureEntry = textureEntry,
                extraParams = shape?.let { childText(it, "ExtraParams")?.trim() } ?: "",
                particleSystem = childText(part, "ParticleSystem")?.trim() ?: "",
                text = childText(part, "Text") ?: "",
                soundId = sound,
                assetRefs = refs,
            )
        }
    }

    // --- Linear XML fallback (for malformed non-DOCTYPE .oar XML) ---

    private fun parseObjectGroupLinear(xml: String, path: String, loss: MutableList<LossEntry>): List<WorldObject>? {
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
        if (parts.isEmpty()) return null
        val rootId = guid(parts.first().first, "UUID") ?: ""
        return parts.map { (part, isRoot) ->
            val name = unescape(tag(part, "Name") ?: "")
            val displayName = name.ifBlank { path }
            val inv = between(part, "<TaskInventory>", "</TaskInventory>")?.trim()
            if (!inv.isNullOrEmpty()) {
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
                position = coordsLinear(part, if (isRoot) "GroupPosition" else "OffsetPosition", VEC3_AXES, listOf(0.0, 0.0, 0.0)),
                rotation = coordsLinear(part, "RotationOffset", QUAT_AXES, listOf(0.0, 0.0, 0.0, 1.0)),
                scale = coordsLinear(part, "Scale", VEC3_AXES, listOf(1.0, 1.0, 1.0)),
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

    private fun XMLStreamWriter.writePartXml(
        o: WorldObject,
        isRoot: Boolean,
        groupPosition: List<Double>,
    ) {
        val offsetPos = if (isRoot) listOf(0.0, 0.0, 0.0) else o.position
        writeStartElement("SceneObjectPart")
        writeNamespace("xsi", "http://www.w3.org/2001/XMLSchema-instance")
        writeNamespace("xsd", "http://www.w3.org/2001/XMLSchema")
        element("UUID") { textElement("Guid", o.id) }
        textElement("Name", o.name)
        coordsElement("GroupPosition", VEC3_AXES, groupPosition)
        coordsElement("OffsetPosition", VEC3_AXES, offsetPos)
        coordsElement("RotationOffset", QUAT_AXES, o.rotation)
        textElement("LinkNum", o.linkNum.toString())
        if (o.flags.isNotEmpty()) textElement("Flags", o.flags)
        element("Shape") {
            textElement("ProfileCurve", o.profileCurve.toString())
            textElement("PathCurve", o.pathCurve.toString())
            textElement("PathBegin", o.pathBegin.toString())
            textElement("PathEnd", o.pathEnd.toString())
            textElement("PathScaleX", o.pathScale.getOrElse(0) { 100 }.toString())
            textElement("PathScaleY", o.pathScale.getOrElse(1) { 100 }.toString())
            textElement("PathShearX", o.pathShear.getOrElse(0) { 0 }.toString())
            textElement("PathShearY", o.pathShear.getOrElse(1) { 0 }.toString())
            textElement("PathTwist", o.pathTwist.toString())
            textElement("PathTwistBegin", o.pathTwistBegin.toString())
            textElement("PathTaperX", o.pathTaper.getOrElse(0) { 0 }.toString())
            textElement("PathTaperY", o.pathTaper.getOrElse(1) { 0 }.toString())
            textElement("PathRevolutions", o.pathRevolutions.toString())
            textElement("PathRadiusOffset", o.pathRadiusOffset.toString())
            textElement("PathSkew", o.pathSkew.toString())
            textElement("ProfileBegin", o.profileBegin.toString())
            textElement("ProfileEnd", o.profileEnd.toString())
            textElement("ProfileHollow", o.profileHollow.toString())
            textElement("HollowShape", o.hollowShape.ifEmpty { "Same" })
            textElement("PCode", o.pCode.toString())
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

    // --- tiny XML helpers (for linear fallback on malformed non-DOCTYPE XML) ---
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

    private fun coordsLinear(xml: String, name: String, axes: List<String>, fallback: List<Double>): List<Double> {
        val block = tag(xml, name) ?: return fallback
        return axes.map { axis -> tag(block, axis)?.toDoubleOrNull() ?: return fallback }
    }

    private fun unescape(s: String) = s
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")

    // --- DOM XML helpers ---

    private val VEC3_AXES = listOf("X", "Y", "Z")
    private val QUAT_AXES = listOf("X", "Y", "Z", "W")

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

    private fun coordsOrNull(parent: Element, name: String, axes: List<String>): List<Double>? {
        val el = firstChild(parent, name) ?: return null
        return axes.map { axis -> childText(el, axis)?.trim()?.toDoubleOrNull() ?: return null }
    }

    private fun coords(parent: Element, name: String, axes: List<String>, fallback: List<Double>): List<Double> =
        coordsOrNull(parent, name, axes) ?: fallback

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

    // --- tar.gz streaming (USTAR prefix + GNU LongLink 'L' + POSIX PAX 'x'/'g') ---

    internal fun forEachTarGzEntry(
        input: InputStream,
        limits: ArchiveLimits = ArchiveLimits.DEFAULT,
        onEntry: (name: String, size: Long, stream: InputStream) -> Unit,
    ) {
        val header = ByteArray(512)
        val skipBuf = ByteArray(STREAM_COPY_BUFFER_BYTES)
        val globalPax = LinkedHashMap<String, String>()
        var nextPax: Map<String, String>? = null
        var gnuLongName: String? = null
        var entryCount = 0
        var totalBytes = 0L
        GZIPInputStream(NonClosingInputStream(input), STREAM_COPY_BUFFER_BYTES).use { gz ->
            while (true) {
                val read = readExactOrEof(gz, header, 0, 512)
                if (read < 512) break
                if (header.all { it == 0.toByte() }) break

                entryCount++
                if (entryCount > limits.maxEntries) {
                    throw IllegalArgumentException(
                        "archive exceeds max entry count of ${limits.maxEntries}",
                    )
                }

                val rawName = readTrimmedUtf8(header, 0, 100)
                val headerSize = parseTarSize(header, 124, 12, rawName)
                val type = Char(header[156].toInt() and 0xFF)
                val effectiveSize = if (type == '0' || type == '\u0000') {
                    val paxSizeText = nextPax?.get("size") ?: globalPax["size"]
                    if (paxSizeText != null) {
                        val parsed = paxSizeText.toLongOrNull()
                        require(parsed != null && parsed >= 0L && parsed <= Int.MAX_VALUE.toLong()) {
                            "Invalid PAX tar entry size for '$rawName': '$paxSizeText'"
                        }
                        parsed
                    } else {
                        headerSize
                    }
                } else {
                    headerSize
                }

                val magic = readNullTerminatedUtf8(header, 257, 6)
                val prefix = if (magic.startsWith("ustar")) readTrimmedUtf8(header, 345, 155) else ""
                val ustarFull = if (prefix.isNotEmpty()) "$prefix/$rawName" else rawName
                val displayName = if (type == '0' || type == '\u0000') {
                    nextPax?.get("path") ?: gnuLongName ?: globalPax["path"] ?: ustarFull
                } else {
                    ustarFull
                }

                if (effectiveSize > limits.maxEntryBytes) {
                    throw IllegalArgumentException(
                        "archive entry '$displayName' exceeds max entry size of ${limits.maxEntryBytes} bytes",
                    )
                }
                if (effectiveSize > limits.maxTotalBytes - totalBytes) {
                    throw IllegalArgumentException(
                        "archive exceeds max total decompressed size of ${limits.maxTotalBytes} bytes (while reading '$displayName')",
                    )
                }

                val entryStream = BoundedInputStream(gz, effectiveSize)
                when (type) {
                    'L' -> {
                        val data = readBoundedBytes(entryStream, effectiveSize)
                        gnuLongName = readTrimmedUtf8(data, 0, data.size)
                    }
                    'x' -> {
                        val data = readBoundedBytes(entryStream, effectiveSize)
                        nextPax = parsePaxHeaders(data)
                    }
                    'g' -> {
                        val data = readBoundedBytes(entryStream, effectiveSize)
                        globalPax.putAll(parsePaxHeaders(data))
                    }
                    '0', '\u0000' -> {
                        val rawFull = nextPax?.get("path") ?: gnuLongName ?: globalPax["path"] ?: ustarFull
                        if (rawFull.isNotEmpty()) {
                            val safeFull = validateArchiveEntryPath(rawFull)
                            onEntry(safeFull, effectiveSize, entryStream)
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

                // Drain any unread bytes of this entry and verify archive was not truncated.
                drainStream(entryStream, skipBuf)
                require(entryStream.remainingBytes == 0L) {
                    "Tar entry '$displayName' size $effectiveSize exceeds remaining archive bytes"
                }
                totalBytes += effectiveSize
                val pad = ((512L - (effectiveSize % 512L)) % 512L).toInt()
                if (pad > 0) {
                    discardExact(gz, pad, skipBuf)
                }
            }
        }
    }

    internal fun readTarGz(
        bytes: ByteArray,
        limits: ArchiveLimits = ArchiveLimits.DEFAULT,
    ): List<Pair<String, ByteArray>> {
        val out = mutableListOf<Pair<String, ByteArray>>()
        forEachTarGzEntry(ByteArrayInputStream(bytes), limits) { name, size, stream ->
            out += name to readBoundedBytes(stream, size)
        }
        return out
    }

    private fun readNullTerminatedUtf8(buf: ByteArray, offset: Int, maxLen: Int): String {
        val end = minOf(offset + maxLen, buf.size)
        var i = offset
        while (i < end && buf[i] != 0.toByte()) i++
        return String(buf, offset, i - offset, Charsets.UTF_8)
    }

    private fun readTrimmedUtf8(buf: ByteArray, offset: Int, maxLen: Int): String {
        var end = minOf(offset + maxLen, buf.size)
        while (end > offset && buf[end - 1] == 0.toByte()) end--
        return String(buf, offset, end - offset, Charsets.UTF_8)
    }

    private fun parseTarSize(header: ByteArray, offset: Int, len: Int, entryName: String): Long {
        val first = header[offset].toInt() and 0xFF
        // GNU/POSIX base-256 binary size when high bit is set.
        if ((first and 0x80) != 0) {
            require((first and 0x40) == 0) {
                "Negative base-256 tar entry size for '$entryName'"
            }
            var v = (first and 0x7F).toLong()
            for (i in 1 until len) {
                require(v <= (Long.MAX_VALUE ushr 8)) {
                    "Tar entry size out of range for '$entryName'"
                }
                v = (v shl 8) or (header[offset + i].toLong() and 0xFFL)
            }
            require(v >= 0L && v <= Int.MAX_VALUE.toLong()) {
                "Tar entry size out of range for '$entryName': $v"
            }
            return v
        }
        val sizeText = header.copyOfRange(offset, offset + len).decodeToString().trimEnd('\u0000', ' ').trimStart(' ')
        require(sizeText.all { it in '0'..'7' }) {
            "Invalid octal tar entry size for '$entryName': '$sizeText'"
        }
        val sizeLong = if (sizeText.isEmpty()) 0L else sizeText.toLong(8)
        require(sizeLong >= 0L && sizeLong <= Int.MAX_VALUE.toLong()) {
            "Tar entry size out of range for '$entryName': $sizeLong"
        }
        return sizeLong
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

    private const val MAX_OBJECT_NAME_PREFIX = 32

    private class BoundedInputStream(
        private val delegate: InputStream,
        private var remaining: Long,
    ) : InputStream() {
        val remainingBytes: Long get() = remaining

        override fun read(): Int {
            if (remaining <= 0L) return -1
            val b = delegate.read()
            if (b >= 0) remaining--
            return b
        }

        override fun read(b: ByteArray, off: Int, len: Int): Int {
            if (len == 0) return 0
            if (remaining <= 0L) return -1
            val toRead = minOf(len.toLong(), remaining).toInt()
            val n = delegate.read(b, off, toRead)
            if (n > 0) remaining -= n.toLong()
            return n
        }

        override fun available(): Int = minOf(delegate.available().toLong(), remaining).toInt()

        override fun close() {
            // Do not close the underlying GZIPInputStream; caller owns tar stream lifecycle.
        }
    }

    private fun readExactOrEof(stream: InputStream, buf: ByteArray, off: Int, len: Int): Int {
        var total = 0
        while (total < len) {
            val n = stream.read(buf, off + total, len - total)
            if (n < 0) break
            total += n
        }
        return total
    }

    private fun discardExact(stream: InputStream, count: Int, scratch: ByteArray) {
        var remaining = count
        while (remaining > 0) {
            val n = stream.read(scratch, 0, minOf(remaining, scratch.size))
            if (n < 0) break
            remaining -= n
        }
    }

    private fun copyStream(input: InputStream, output: OutputStream, buf: ByteArray): Long {
        var total = 0L
        while (true) {
            val n = input.read(buf)
            if (n < 0) break
            output.write(buf, 0, n)
            total += n.toLong()
        }
        return total
    }

    private fun drainStream(input: InputStream, buf: ByteArray): Long {
        var total = 0L
        while (true) {
            val n = input.read(buf)
            if (n < 0) break
            total += n.toLong()
        }
        return total
    }

    private fun readBoundedBytes(stream: InputStream, expectedSize: Long): ByteArray {
        if (expectedSize <= 0L) return ByteArray(0)
        require(expectedSize <= Int.MAX_VALUE) { "entry too large to buffer in memory: $expectedSize bytes" }
        val buf = ByteArray(minOf(expectedSize, STREAM_COPY_BUFFER_BYTES.toLong()).toInt())
        val out = ByteArrayOutputStream(minOf(expectedSize, STREAM_COPY_BUFFER_BYTES.toLong()).toInt())
        var total = 0L
        while (total < expectedSize) {
            val toRead = minOf(buf.size.toLong(), expectedSize - total).toInt()
            val n = stream.read(buf, 0, toRead)
            if (n < 0) break
            out.write(buf, 0, n)
            total += n.toLong()
        }
        require(total == expectedSize) {
            "Tar entry size $expectedSize exceeds remaining archive bytes ($total)"
        }
        return out.toByteArray()
    }

    internal class TarWriter(private val out: OutputStream) : Closeable {
        companion object {
            const val MAX_NAME_BYTES = 100
            const val MAX_PREFIX_BYTES = 155
        }

        private var finished = false
        private val copyBuf = ByteArray(STREAM_COPY_BUFFER_BYTES)

        /** In-memory convenience constructor for small archives and tests. */
        constructor() : this(ByteArrayOutputStream())

        fun add(name: String, data: ByteArray) {
            writeHeader(name, data.size.toLong())
            out.write(data)
            writePadding(data.size.toLong())
        }

        fun add(name: String, size: Long, input: InputStream) {
            require(size >= 0L) { "tar entry size must be non-negative: $size" }
            writeHeader(name, size)
            var remaining = size
            while (remaining > 0L) {
                val toRead = minOf(remaining, copyBuf.size.toLong()).toInt()
                val read = input.read(copyBuf, 0, toRead)
                if (read < 0) {
                    throw EOFException("unexpected EOF while writing tar entry '$name' ($remaining bytes remaining)")
                }
                out.write(copyBuf, 0, read)
                remaining -= read.toLong()
            }
            writePadding(size)
        }

        private fun writeHeader(fullName: String, size: Long) {
            requireSafeTarPath(fullName)
            val safeName = validateArchiveEntryPath(fullName)
            val nameBytes = safeName.toByteArray(Charsets.UTF_8)
            if (nameBytes.size <= MAX_NAME_BYTES) {
                writeRawHeader(name = safeName, prefix = "", typeFlag = '0', size = size)
                return
            }
            // Try standard USTAR prefix/name split at a '/' boundary (prefix <= 155, name <= 100).
            val split = findUstarSplit(safeName)
            if (split != null) {
                writeRawHeader(name = split.second, prefix = split.first, typeFlag = '0', size = size)
                return
            }
            // Fall back to POSIX PAX extended header ('x') for arbitrarily long paths (> 255 / > 512 bytes).
            val paxPayload = paxRecord("path", safeName)
            val fallbackName = truncateUtf8(safeName, MAX_NAME_BYTES)
            val paxHeaderName = truncateUtf8("PaxHeaders/${safeName.substringAfterLast('/')}", MAX_NAME_BYTES)
            writeRawHeader(name = paxHeaderName, prefix = "", typeFlag = 'x', size = paxPayload.size.toLong())
            out.write(paxPayload)
            writePadding(paxPayload.size.toLong())
            writeRawHeader(name = fallbackName, prefix = "", typeFlag = '0', size = size)
        }

        private fun writeRawHeader(name: String, prefix: String, typeFlag: Char, size: Long) {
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
            put(0, MAX_NAME_BYTES, name)
            put(100, 8, "0000644\u0000")
            put(108, 8, "0000000\u0000")
            put(116, 8, "0000000\u0000")
            put(124, 12, String.format(Locale.ROOT, "%011o\u0000", size))
            val mtime = (System.currentTimeMillis() / 1000L).coerceAtLeast(0L)
            put(136, 12, String.format(Locale.ROOT, "%011o\u0000", mtime))
            h[156] = typeFlag.code.toByte()
            put(257, 8, "ustar\u000000")
            if (prefix.isNotEmpty()) put(345, MAX_PREFIX_BYTES, prefix)
            for (i in 148 until 156) h[i] = ' '.code.toByte()
            put(148, 8, String.format(Locale.ROOT, "%06o\u0000 ", h.sumOf { it.toInt() and 0xFF }))
            out.write(h)
        }

        private fun findUstarSplit(path: String): Pair<String, String>? {
            var idx = path.lastIndexOf('/')
            while (idx > 0) {
                val prefix = path.substring(0, idx)
                val shortName = path.substring(idx + 1)
                val prefixLen = prefix.toByteArray(Charsets.UTF_8).size
                val nameLen = shortName.toByteArray(Charsets.UTF_8).size
                if (prefixLen in 1..MAX_PREFIX_BYTES && nameLen in 1..MAX_NAME_BYTES) {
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

        private fun writePadding(size: Long) {
            val pad = ((512L - (size % 512L)) % 512L).toInt()
            if (pad > 0) out.write(ZERO_BLOCK_512, 0, pad)
        }

        fun finish(): ByteArray {
            if (!finished) {
                out.write(ZERO_BLOCK_1024)
                out.flush()
                finished = true
            }
            return (out as? ByteArrayOutputStream)?.toByteArray() ?: ByteArray(0)
        }

        override fun close() {
            finish()
            out.close()
        }
    }

    /** Float32 heightmap helper for tests/host: row-major, little-endian (OpenSim .r32). */
    fun heightmapBytes(samples: FloatArray): ByteArray {
        val buf = ByteBuffer.allocate(samples.size * 4).order(ByteOrder.LITTLE_ENDIAN)
        samples.forEach { buf.putFloat(it) }
        return buf.array()
    }
}

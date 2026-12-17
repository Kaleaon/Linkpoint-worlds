package app.linkpoint.worlds.format

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.EOFException
import java.io.InputStream
import java.io.OutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Locale
import java.util.UUID
import java.util.zip.GZIPInputStream
import java.util.zip.GZIPOutputStream
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream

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

    private val ZERO_BLOCK_512 = ByteArray(512)
    private val ZERO_BLOCK_1024 = ByteArray(1024)

    fun importOar(bytes: ByteArray, title: String, id: String = UUID.randomUUID().toString()): OarImportResult {
        val entries = LinkedHashMap<String, ByteArray>()
        val (manifest, scene, loss) = streamOarEntries(
            input = ByteArrayInputStream(bytes),
            title = title,
            id = id,
            onBinaryEntry = { zipPath, size, stream ->
                val data = readBoundedBytes(stream, size)
                entries[zipPath] = data
                data.size.toLong()
            },
        )
        return OarImportResult(LpWorldPackage(manifest, scene, entries), loss)
    }

    /** Stream an OpenSim .oar directly into a .lpworld zip stream without buffering asset payloads in RAM. */
    fun importOar(
        input: InputStream,
        output: OutputStream,
        title: String,
        id: String = UUID.randomUUID().toString(),
    ): LossReport {
        val copyBuf = ByteArray(STREAM_COPY_BUFFER_BYTES)
        val writtenEntries = HashSet<String>()
        lateinit var report: LossReport
        ZipOutputStream(NonClosingOutputStream(output)).use { zip ->
            val (manifest, scene, loss) = streamOarEntries(
                input = input,
                title = title,
                id = id,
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
        onBinaryEntry: (zipPath: String, size: Long, stream: InputStream) -> Long,
    ): Triple<WorldManifest, WorldScene, LossReport> {
        val loss = mutableListOf<LossEntry>()
        val objects = mutableListOf<WorldObject>()
        val parcels = mutableListOf<Parcel>()
        var terrainSamples: Int? = null
        var regionSize = listOf(256, 256)

        forEachTarGzEntry(input) { path, size, stream ->
            when {
                path == "archive.xml" -> {
                    val xml = decodeXmlEntry(path, size, stream)
                    // Varregion archives declare size in region_info in newer OpenSim.
                    val sizeX = tag(xml, "size_x")?.toIntOrNull()
                    val sizeY = tag(xml, "size_y")?.toIntOrNull()
                    if (sizeX != null && sizeY != null) regionSize = listOf(sizeX, sizeY)
                }
                path.startsWith("objects/") && path.endsWith(".xml") -> {
                    objects += parseObjectGroup(decodeXmlEntry(path, size, stream), path, loss)
                }
                path.startsWith("assets/") -> {
                    val file = path.removePrefix("assets/")
                    val assetId = file.substringBefore('_')
                    onBinaryEntry("assets/$assetId", size, stream)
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
                    val byteCount = onBinaryEntry("terrain/heightmap.r32", size, stream)
                    val samples = (byteCount / 4L).toInt()
                    terrainSamples = samples
                    // .r32 is square float32; derive region size when archive.xml didn't say.
                    val side = kotlin.math.sqrt(samples.toDouble()).toInt()
                    if (side * side == samples && side > 0) regionSize = listOf(side, side)
                }
                path.startsWith("landdata/") && path.endsWith(".xml") -> {
                    val xml = decodeXmlEntry(path, size, stream)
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
                ("<archive major_version=\"0\" minor_version=\"8\"><creation_info>" +
                    "<datetime>${System.currentTimeMillis() / 1000}</datetime><id>${manifest.id}</id></creation_info>" +
                    "<region_info><is_megaregion>false</is_megaregion>" +
                    "<size_x>${c.regionSize[0]}</size_x><size_y>${c.regionSize[1]}</size_y></region_info></archive>")
                    .toByteArray(),
            )
            val roots = scene.objects.filter { it.parentId.isEmpty() }
            val children = scene.objects.filter { it.parentId.isNotEmpty() }.groupBy { it.parentId }
            for (root in roots) {
                val group = buildString {
                    append("<?xml version=\"1.0\" encoding=\"utf-8\"?><SceneObjectGroup><RootPart>")
                    append(partXml(root))
                    append("</RootPart>")
                    val kids = children[root.id].orEmpty()
                    if (kids.isEmpty()) append("<OtherParts />") else {
                        append("<OtherParts>")
                        for (kid in kids) append("<Part>").append(partXml(kid)).append("</Part>")
                        append("</OtherParts>")
                    }
                    append("</SceneObjectGroup>")
                }
                validateTarId("object id", root.id)
                val pos = "${root.position[0].toInt()}-${root.position[1].toInt()}-${root.position[2].toInt()}"
                val suffix = "_${pos}__${root.id}.xml"
                val maxSafeBytes = TarWriter.MAX_NAME_BYTES - "objects/".length - suffix.toByteArray(Charsets.UTF_8).size
                require(maxSafeBytes >= 0) {
                    "object id '${root.id}' exceeds ustar 100-byte entry name limit"
                }
                val safe = root.name.replace(Regex("[^A-Za-z0-9_-]"), "_").take(minOf(MAX_OBJECT_NAME_PREFIX, maxSafeBytes))
                tar.add("objects/$safe$suffix", group.toByteArray())
            }
            for (path in entryPaths) {
                when {
                    path.startsWith("assets/") -> {
                        val assetId = path.removePrefix("assets/")
                        validateTarId("asset id", assetId)
                        val entryPath = "assets/${assetId}_asset.bin"
                        require(entryPath.toByteArray(Charsets.UTF_8).size <= TarWriter.MAX_NAME_BYTES) {
                            "asset id '$assetId' exceeds ustar 100-byte entry name limit"
                        }
                        // Type/extension were normalized away on import; OpenSim
                        // keys assets by UUID, the suffix is advisory.
                        writeEntry(path, entryPath, tar)
                        loss += LossEntry(
                            category = LossCategory.ASSET_METADATA,
                            subject = assetId,
                            userMessage = "Asset '$assetId' was exported with a generic filename because .lpworld v1 does not store original .oar type suffixes.",
                            guidance = "OpenSim matches assets by UUID, so this usually loads fine; verify custom asset types if needed.",
                            technicalDetail = "asset $assetId exported as ${assetId}_asset.bin (original type suffix not preserved in .lpworld v1)",
                        )
                    }
                    path == "terrain/heightmap.r32" -> writeEntry(path, "terrains/terrain.r32", tar)
                    path == "map.png" -> {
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
                            subject = path,
                            userMessage = "Package file '$path' has no OpenSim .oar equivalent and was not exported.",
                            guidance = "Keep the original .lpworld file if you need '$path' preserved.",
                            technicalDetail = "$path not exported to .oar",
                        )
                    }
                }
            }
            for (p in scene.parcels) {
                validateTarId("parcel id", p.id)
                val entryPath = "landdata/${p.id}.xml"
                require(entryPath.toByteArray(Charsets.UTF_8).size <= TarWriter.MAX_NAME_BYTES) {
                    "parcel id '${p.id}' exceeds ustar 100-byte entry name limit"
                }
                tar.add(
                    entryPath,
                    ("<?xml version=\"1.0\" encoding=\"utf-8\"?><LandData><GlobalID>${p.id}</GlobalID>" +
                        "<Name>${escape(p.name)}</Name><Description>${escape(p.description)}</Description></LandData>")
                        .toByteArray(),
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

    // --- SceneObjectGroup XML (the subset .lpworld v1 maps) ---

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

    private fun partXml(o: WorldObject): String = buildString {
        append("<SceneObjectPart xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\">")
        append("<UUID><Guid>${o.id}</Guid></UUID><Name>${escape(o.name)}</Name>")
        append(coordsXml("GroupPosition", VEC3_AXES, o.position))
        append(coordsXml("OffsetPosition", VEC3_AXES, o.position))
        append(coordsXml("RotationOffset", QUAT_AXES, o.rotation))
        append("<LinkNum>${o.linkNum}</LinkNum>")
        append("<Shape><ProfileCurve>${o.profileCurve}</ProfileCurve><PathCurve>${o.pathCurve}</PathCurve>")
        if (o.textureEntry.isNotEmpty()) append("<TextureEntry>${o.textureEntry}</TextureEntry>")
        if (o.extraParams.isNotEmpty()) append("<ExtraParams>${o.extraParams}</ExtraParams>")
        append("<SculptTexture><Guid>${o.sculptTexture.ifEmpty { WorldValidator.ZERO_UUID }}</Guid></SculptTexture>")
        append("<SculptType>${o.sculptType}</SculptType></Shape>")
        append(coordsXml("Scale", VEC3_AXES, o.scale))
        if (o.text.isNotEmpty()) append("<Text>${escape(o.text)}</Text>")
        if (o.particleSystem.isNotEmpty()) append("<ParticleSystem>${o.particleSystem}</ParticleSystem>")
        if (o.soundId.isNotEmpty()) append("<SoundID><Guid>${o.soundId}</Guid></SoundID>")
        append("</SceneObjectPart>")
    }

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

    private fun coordsXml(name: String, axes: List<String>, values: List<Double>): String = buildString {
        append('<').append(name).append('>')
        for (i in axes.indices) {
            val axis = axes[i]
            append('<').append(axis).append('>').append(values[i]).append("</").append(axis).append('>')
        }
        append("</").append(name).append('>')
    }

    private fun escape(s: String) = s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
    private fun unescape(s: String) = s.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")

    // --- tar.gz streaming ---

    internal fun forEachTarGzEntry(
        input: InputStream,
        onEntry: (name: String, size: Long, stream: InputStream) -> Unit,
    ) {
        val header = ByteArray(512)
        val skipBuf = ByteArray(STREAM_COPY_BUFFER_BYTES)
        GZIPInputStream(NonClosingInputStream(input), STREAM_COPY_BUFFER_BYTES).use { gz ->
            while (true) {
                val read = readExactOrEof(gz, header, 0, 512)
                if (read < 512) break
                if (header.all { it == 0.toByte() }) break
                val name = header.decodeToString(0, 100).trimEnd('\u0000').trim()
                val prefix = header.decodeToString(345, 500).trimEnd('\u0000').trim()
                val sizeText = header.decodeToString(124, 136).trimEnd('\u0000', ' ').trimStart(' ')
                require(sizeText.all { it in '0'..'7' }) {
                    "Invalid octal tar entry size for '$name': '$sizeText'"
                }
                val size = if (sizeText.isEmpty()) 0L else {
                    sizeText.toLongOrNull(8)
                        ?: throw IllegalArgumentException("Tar entry size out of range for '$name': '$sizeText'")
                }
                require(size >= 0L && size <= Int.MAX_VALUE.toLong()) {
                    "Tar entry size out of range for '$name': $size"
                }
                val type = header[156].toInt().toChar()

                val entryStream = BoundedInputStream(gz, size)
                if (name.isNotEmpty() && (type == '0' || type == '\u0000')) {
                    val full = if (prefix.isNotEmpty()) "$prefix/$name" else name
                    onEntry(full, size, entryStream)
                }
                // Drain any unread bytes of this entry and verify archive was not truncated.
                drainStream(entryStream, skipBuf)
                require(entryStream.remainingBytes == 0L) {
                    "Tar entry '$name' size $size exceeds remaining archive bytes"
                }
                val pad = ((512L - (size % 512L)) % 512L).toInt()
                if (pad > 0) {
                    discardExact(gz, pad, skipBuf)
                }
            }
        }
    }

    internal fun readTarGz(bytes: ByteArray): List<Pair<String, ByteArray>> {
        val out = mutableListOf<Pair<String, ByteArray>>()
        forEachTarGzEntry(ByteArrayInputStream(bytes)) { name, size, stream ->
            out += name to readBoundedBytes(stream, size)
        }
        return out
    }

    private const val MAX_OBJECT_NAME_PREFIX = 32

    private fun validateTarId(label: String, id: String) {
        require(id.isNotBlank()) { "$label must not be blank" }
        require(id != "." && id != "..") { "$label must not be '.' or '..': '$id'" }
        require('/' !in id && '\\' !in id) { "$label must not contain path separators: '$id'" }
        require(id.none { it == '\u0000' || it.isISOControl() }) {
            "$label must not contain control characters or null bytes"
        }
    }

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
            require(fullName.isNotEmpty()) { "tar entry name must not be empty" }
            require(fullName.none { it == '\u0000' || it.isISOControl() }) {
                "tar entry name must not contain control characters or null bytes"
            }
            val (prefix, entryName) = splitUstarPath(fullName)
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
            put(124, 12, String.format(Locale.ROOT, "%011o\u0000", size))
            val mtime = (System.currentTimeMillis() / 1000L).coerceAtLeast(0L)
            put(136, 12, String.format(Locale.ROOT, "%011o\u0000", mtime))
            h[156] = '0'.code.toByte()
            put(257, 8, "ustar\u000000")
            if (prefix.isNotEmpty()) {
                put(345, MAX_PREFIX_BYTES, prefix)
            }
            for (i in 148 until 156) h[i] = ' '.code.toByte()
            put(148, 8, String.format(Locale.ROOT, "%06o\u0000 ", h.sumOf { it.toInt() and 0xFF }))
            out.write(h)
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

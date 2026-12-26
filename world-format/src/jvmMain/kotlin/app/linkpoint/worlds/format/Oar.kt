package app.linkpoint.worlds.format

import org.w3c.dom.Document
import org.w3c.dom.Element
import org.w3c.dom.Node
import org.xml.sax.ErrorHandler
import org.xml.sax.InputSource
import org.xml.sax.SAXParseException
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
import javax.xml.parsers.DocumentBuilder
import javax.xml.parsers.DocumentBuilderFactory
import javax.xml.stream.XMLInputFactory
import javax.xml.stream.XMLOutputFactory
import javax.xml.stream.XMLStreamConstants
import javax.xml.stream.XMLStreamException
import javax.xml.stream.XMLStreamReader
import javax.xml.stream.XMLStreamWriter

data class OarImportResult(
    val pkg: LpWorldPackage,
    val loss: LossReport,
)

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

    private val MAPPED_PART_TAGS =
        setOf(
            "UUID",
            "Name",
            "GroupPosition",
            "OffsetPosition",
            "RotationOffset",
            "Scale",
            "LinkNum",
            "Shape",
            "Text",
            "ParticleSystem",
            "SoundID",
            "Flags",
            "TaskInventory",
        )

    private val MAPPED_SHAPE_TAGS =
        setOf(
            "ProfileCurve",
            "ProfileShape",
            "PathCurve",
            "PathBegin",
            "PathEnd",
            "PathScaleX",
            "PathScaleY",
            "PathShearX",
            "PathShearY",
            "PathTwist",
            "PathTwistBegin",
            "PathTaperX",
            "PathTaperY",
            "PathRevolutions",
            "PathRadiusOffset",
            "PathSkew",
            "ProfileBegin",
            "ProfileEnd",
            "ProfileHollow",
            "HollowShape",
            "PCode",
            "SculptTexture",
            "SculptType",
            "TextureEntry",
            "ExtraParams",
            "Scale",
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
        val (manifest, scene, loss) =
            streamOarEntries(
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
            val (manifest, scene, loss) =
                streamOarEntries(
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
        val seenAssetKeys = HashSet<String>()
        val objects = mutableListOf<WorldObject>()
        val parcels = mutableListOf<Parcel>()
        val assetSuffixes = LinkedHashMap<String, String>()
        val assetTypes = LinkedHashMap<String, String>()
        var terrainSamples: Int? = null
        var regionSize = listOf(256, 256)
        var hasArchiveRegionSize = false
        var waterHeight = 20.0
        var environment = ""
        var terrainTextures: TerrainTextures? = null
        var regionSettings: RegionSettings? = null
        var estateSettings: EstateSettings? = null

        forEachTarGzEntry(input, limits) { path, size, stream ->
            requireSafeTarPath(path)
            val lower = path.lowercase(Locale.ROOT)
            when {
                path == "archive.xml" -> {
                    val xml = decodeXmlEntry(path, size, stream)
                    val doc =
                        runCatching { parseXml(xml) }.getOrElse { e ->
                            loss +=
                                LossEntry(
                                    category = LossCategory.REGION_SETTINGS,
                                    subject = "archive.xml",
                                    userMessage =
                                        "Region metadata in 'archive.xml' could not be parsed and " +
                                            "default region settings were used.",
                                    guidance = "Check archive.xml in the source .oar if the region size looks wrong.",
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
                        val suffix = requireSafeSegment(file.substring(underscore + 1), "asset type suffix")
                        val assetKey = validateArchiveEntryPath("assets/$assetId")
                        if (!seenAssetKeys.add(assetKey)) {
                            throw IllegalArgumentException("duplicate asset entry path: $assetKey")
                        }
                        onBinaryEntry(assetKey, size, stream)
                        assetSuffixes[assetId] = "_$suffix"
                        assetTypes[assetId] = suffix
                    } else {
                        val assetId = requireSafeSegment(file.substringBefore('_'), "asset id")
                        val assetKey = validateArchiveEntryPath("assets/$assetId")
                        if (!seenAssetKeys.add(assetKey)) {
                            throw IllegalArgumentException("duplicate asset entry path: $assetKey")
                        }
                        onBinaryEntry(assetKey, size, stream)
                        loss +=
                            LossEntry(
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
                        loss +=
                            LossEntry(
                                category = LossCategory.MISSING_TERRAIN,
                                subject = path,
                                userMessage = "Terrain file '$path' has an invalid size and could not be imported.",
                                guidance = "Re-export the terrain as a valid float32 .r32/.f32 heightmap if you need sculpted ground.",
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
                        loss +=
                            LossEntry(
                                category = LossCategory.MISSING_TERRAIN,
                                subject = path,
                                userMessage = "LLRAW terrain file '$path' has an invalid size and could not be imported.",
                                guidance = "Provide a valid 13-channel .raw or .r32 terrain file if you need sculpted ground.",
                                technicalDetail = "$path: invalid 13-channel LLRAW terrain (${data.size} bytes); terrain not carried",
                            )
                    } else {
                        val (r32Bytes, width, height) = decoded
                        onBinaryEntry("terrain/heightmap.r32", r32Bytes.size.toLong(), ByteArrayInputStream(r32Bytes))
                        terrainSamples = width * height
                        if (!hasArchiveRegionSize) regionSize = listOf(width, height)
                        loss +=
                            LossEntry(
                                category = LossCategory.REGION_SETTINGS,
                                subject = path,
                                userMessage =
                                    "Terrain file '$path' carried elevation data, but extra LLRAW channels " +
                                        "(water/parcel/permission flags) are not carried into terrain/heightmap.r32.",
                                guidance = "Review water height and parcel settings after import if needed.",
                                technicalDetail =
                                    "$path: LLRAW channels 2-12 (water/parcel/permission flags) " +
                                        "not carried into terrain/heightmap.r32",
                            )
                    }
                }

                path.startsWith("terrains/") && (lower.endsWith(".png") || lower.endsWith(".bmp")) -> {
                    val data = readBoundedBytes(stream, size)
                    val decoded = decodeImageTerrain(data)
                    if (decoded == null) {
                        loss +=
                            LossEntry(
                                category = LossCategory.MISSING_TERRAIN,
                                subject = path,
                                userMessage = "Image terrain file '$path' could not be decoded and was skipped.",
                                guidance = "Re-save the terrain image as a valid PNG/BMP or .r32 heightmap.",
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
                    loss +=
                        LossEntry(
                            category = LossCategory.UNRECOGNIZED_ENTRY,
                            subject = path,
                            userMessage = "Terrain file '$path' uses an unsupported format and was skipped.",
                            guidance = "Convert the terrain to .r32, .f32, .raw, .png, or .bmp before importing.",
                            technicalDetail = "$path: unsupported terrain format, not carried",
                        )
                }

                path.startsWith("landdata/") && lower.endsWith(".xml") -> {
                    parseParcel(decodeXmlEntry(path, size, stream), path, loss)?.let { parcels += it }
                }

                path.startsWith("settings/") && lower.endsWith(".xml") -> {
                    val parsed = parseRegionSettings(decodeXmlEntry(path, size, stream), path, loss)
                    parsed.waterHeight?.let { waterHeight = it }
                    parsed.environment?.let { environment = it }
                    parsed.terrainTextures?.let { terrainTextures = it }
                    parsed.regionSettings?.let { regionSettings = it }
                }

                path.startsWith("estates/") && lower.endsWith(".xml") -> {
                    parseEstateSettings(decodeXmlEntry(path, size, stream), path, loss)?.let { estateSettings = it }
                }

                else -> {
                    loss +=
                        LossEntry(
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
            loss +=
                LossEntry(
                    category = LossCategory.MISSING_TERRAIN,
                    subject = "terrains/*.r32",
                    userMessage = "This archive did not include a terrain heightmap, so the world will start with flat ground.",
                    guidance = "Include a terrains/*.r32 file in the .oar or add terrain/heightmap.r32 if you want sculpted terrain.",
                    technicalDetail = "no supported terrain in archive; world has no heightmap (host will use flat terrain)",
                )
        }

        val spawnZ = if (waterHeight >= 25.0) waterHeight + 5.0 else 25.0
        val maturity =
            when (regionSettings?.maturityRating) {
                0 -> MaturityRating.G
                1 -> MaturityRating.M
                2 -> MaturityRating.A
                else -> null
            }
        val manifest =
            WorldManifest(
                id = id,
                kind = WorldKind.CLASSIC,
                title = title,
                description = "Imported from OpenSim .oar",
                maturity = maturity,
                spawn =
                    Spawn(
                        listOf(regionSize[0] / 2.0, regionSize[1] / 2.0, spawnZ),
                        listOf(regionSize[0] / 2.0 + 1.0, regionSize[1] / 2.0, spawnZ),
                    ),
                classic =
                    ClassicSpec(
                        regionSize = regionSize,
                        waterHeight = waterHeight,
                        environment = environment,
                        terrainTextures = terrainTextures,
                        regionSettings = regionSettings,
                        estateSettings = estateSettings,
                    ),
                assetSuffixes = assetSuffixes,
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
    fun exportOar(
        pkg: LpWorldPackage,
        output: OutputStream,
    ): LossReport =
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
    fun exportOar(
        archive: LpWorldArchive,
        output: OutputStream,
    ): LossReport =
        exportOarStreaming(
            manifest = archive.manifest,
            scene = archive.scene,
            entryPaths = archive.entrySizes.keys,
            writeEntry = { sourcePath, tarPath, tar ->
                val size = archive.entrySizes.getValue(sourcePath)
                val stream =
                    archive.openEntry(sourcePath)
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
            if (c.regionSettings != null || c.terrainTextures != null || c.environment.isNotEmpty() || c.waterHeight != 20.0) {
                tar.add("settings/region.xml", regionSettingsXml(c))
            }
            c.estateSettings?.let { estate ->
                tar.add("estates/estate_settings.xml", estateSettingsXml(estate))
            }
            val roots = scene.objects.filter { it.parentId.isEmpty() }
            val children = scene.objects.filter { it.parentId.isNotEmpty() }.groupBy { it.parentId }
            for (root in roots) {
                val group =
                    writeXmlBytes(includeDeclaration = true) {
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
                val suffix = "_${pos}__$safeId.xml"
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
                        val rawSuffix =
                            manifest.assetSuffixes[assetId]?.takeIf { it.isNotBlank() }
                                ?: manifest.assetTypes[assetId]?.takeIf { it.isNotBlank() }
                        if (rawSuffix != null) {
                            val safeSuffix = requireSafeSegment(rawSuffix.removePrefix("_"), "asset type suffix")
                            val entryPath = "assets/${assetId}_$safeSuffix"
                            require(entryPath.toByteArray(Charsets.UTF_8).size <= TarWriter.MAX_NAME_BYTES) {
                                "asset id '$assetId' exceeds ustar 100-byte entry name limit"
                            }
                            writeEntry(path, entryPath, tar)
                        } else {
                            val entryPath = "assets/${assetId}_asset.bin"
                            require(entryPath.toByteArray(Charsets.UTF_8).size <= TarWriter.MAX_NAME_BYTES) {
                                "asset id '$assetId' exceeds ustar 100-byte entry name limit"
                            }
                            // Type/extension were not recorded in manifest.assetSuffixes/assetTypes; OpenSim
                            // keys assets by UUID, the suffix is advisory.
                            writeEntry(path, entryPath, tar)
                            loss +=
                                LossEntry(
                                    category = LossCategory.ASSET_METADATA,
                                    subject = assetId,
                                    userMessage =
                                        "Asset '$assetId' was exported with a generic filename because " +
                                            "no original .oar type suffix was recorded.",
                                    guidance =
                                        "OpenSim matches assets by UUID, so this usually loads fine; " +
                                            "verify custom asset types if needed.",
                                    technicalDetail =
                                        "asset $assetId exported as ${assetId}_asset.bin " +
                                            "(original type suffix not recorded in manifest)",
                                )
                        }
                    }

                    safePath == "terrain/heightmap.r32" -> {
                        writeEntry(path, "terrains/terrain.r32", tar)
                    }

                    safePath == "map.png" -> {
                        loss +=
                            LossEntry(
                                category = LossCategory.EXPORT_OMISSION,
                                subject = "map.png",
                                userMessage =
                                    "The map.png preview image was not exported because " +
                                        "OpenSim .oar archives have no map tile slot.",
                                guidance = "Keep the .lpworld package if you want to preserve the custom picker map tile.",
                                technicalDetail = "map.png has no .oar equivalent; not exported",
                            )
                    }

                    else -> {
                        loss +=
                            LossEntry(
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
                val entryPath = "landdata/$parcelId.xml"
                require(entryPath.toByteArray(Charsets.UTF_8).size <= TarWriter.MAX_NAME_BYTES) {
                    "parcel id '$parcelId' exceeds ustar 100-byte entry name limit"
                }
                tar.add(entryPath, parcelXml(p, parcelId))
            }
            tar.finish()
        }
        return LossReport(loss)
    }

    // --- RegionSettings, EstateSettings, LandData XML ---

    private data class ParsedRegionSettings(
        val waterHeight: Double? = null,
        val environment: String? = null,
        val terrainTextures: TerrainTextures? = null,
        val regionSettings: RegionSettings? = null,
    )

    private fun unmappedSettingsLoss(
        path: String,
        section: String,
        tagName: String,
    ): LossEntry =
        LossEntry(
            category = LossCategory.REGION_SETTINGS,
            subject = path,
            userMessage = "Unmapped $section tag '<$tagName>' in '$path' is not carried into .lpworld v1.",
            guidance = "Review custom region or estate settings after import if this option is required.",
            technicalDetail = "$path: unmapped $section tag '<$tagName>'",
        )

    private fun parseRegionSettings(
        xml: String,
        path: String,
        loss: MutableList<LossEntry>,
    ): ParsedRegionSettings {
        val doc =
            runCatching { parseXml(xml) }.getOrElse { e ->
                loss +=
                    LossEntry(
                        category = LossCategory.REGION_SETTINGS,
                        subject = path,
                        userMessage = "Region settings file '$path' could not be parsed and default settings were used.",
                        guidance = "Inspect '$path' in the source .oar if expected region settings are missing.",
                        technicalDetail = "$path: failed to parse RegionSettings XML (${e.message})",
                    )
                return ParsedRegionSettings()
            }
        val root = doc.documentElement
        val regionEl = if (root.tagName == "RegionSettings") root else firstChild(root, "RegionSettings") ?: return ParsedRegionSettings()
        val sections = childElements(regionEl)
        if (sections.isEmpty()) return ParsedRegionSettings()

        var waterHeight: Double? = null
        var environment: String? = null
        var terrainTextures: TerrainTextures? = null

        var hasRegionSettings = false
        var allowDamage = false
        var allowLandResell = true
        var allowLandJoinDivide = true
        var blockFly = false
        var blockLandShowInSearch = false
        var blockTerraform = false
        var disableCollisions = false
        var disablePhysics = false
        var disableScripts = false
        var maturityRating = 0
        var restrictPushing = false
        var agentLimit = 100
        var objectBonus = 1.0
        var terrainRaiseLimit = 100.0
        var terrainLowerLimit = -100.0
        var useEstateSun = true
        var fixedSun = false
        var sunPosition = 0.0

        for (section in sections) {
            when (section.tagName) {
                "General" -> {
                    val children = childElements(section)
                    if (children.isNotEmpty()) hasRegionSettings = true
                    for (child in children) {
                        val k = child.tagName
                        val v = child.textContent.trim()
                        when (k) {
                            "AllowDamage" -> parseBool(v)?.let { allowDamage = it }
                            "AllowLandResell" -> parseBool(v)?.let { allowLandResell = it }
                            "AllowLandJoinDivide" -> parseBool(v)?.let { allowLandJoinDivide = it }
                            "BlockFly" -> parseBool(v)?.let { blockFly = it }
                            "BlockLandShowInSearch" -> parseBool(v)?.let { blockLandShowInSearch = it }
                            "BlockTerraform" -> parseBool(v)?.let { blockTerraform = it }
                            "DisableCollisions" -> parseBool(v)?.let { disableCollisions = it }
                            "DisablePhysics" -> parseBool(v)?.let { disablePhysics = it }
                            "DisableScripts" -> parseBool(v)?.let { disableScripts = it }
                            "MaturityRating" -> v.toIntOrNull()?.let { maturityRating = it }
                            "RestrictPushing" -> parseBool(v)?.let { restrictPushing = it }
                            "AgentLimit" -> v.toIntOrNull()?.let { agentLimit = it }
                            "ObjectBonus" -> v.toDoubleOrNull()?.let { objectBonus = it }
                            else -> if (hasNonEmptyContent(child)) loss += unmappedSettingsLoss(path, "RegionSettings/General", k)
                        }
                    }
                }

                "GroundTextures" -> {
                    val texMap = mutableMapOf<Int, String>()
                    val lowMap = mutableMapOf<String, Double>()
                    val highMap = mutableMapOf<String, Double>()
                    for (child in childElements(section)) {
                        val k = child.tagName
                        val v = child.textContent.trim()
                        when (k) {
                            "Texture1" -> {
                                if (v.isNotEmpty()) texMap[0] = v
                            }

                            "Texture2" -> {
                                if (v.isNotEmpty()) texMap[1] = v
                            }

                            "Texture3" -> {
                                if (v.isNotEmpty()) texMap[2] = v
                            }

                            "Texture4" -> {
                                if (v.isNotEmpty()) texMap[3] = v
                            }

                            "ElevationLowSW", "ElevationLowNW", "ElevationLowSE", "ElevationLowNE" -> {
                                v.toDoubleOrNull()?.let { lowMap[k] = it }
                            }

                            "ElevationHighSW", "ElevationHighNW", "ElevationHighSE", "ElevationHighNE" -> {
                                v.toDoubleOrNull()?.let { highMap[k] = it }
                            }

                            else -> {
                                if (hasNonEmptyContent(child)) loss += unmappedSettingsLoss(path, "RegionSettings/GroundTextures", k)
                            }
                        }
                    }
                    if (texMap.isNotEmpty() || lowMap.isNotEmpty() || highMap.isNotEmpty()) {
                        val textures =
                            if (texMap.isEmpty()) {
                                emptyList()
                            } else {
                                val maxIdx = texMap.keys.maxOrNull() ?: -1
                                (0..maxIdx).map { idx -> texMap[idx] ?: WorldValidator.ZERO_UUID }
                            }
                        val lowKeys = listOf("ElevationLowSW", "ElevationLowNW", "ElevationLowSE", "ElevationLowNE")
                        val highKeys = listOf("ElevationHighSW", "ElevationHighNW", "ElevationHighSE", "ElevationHighNE")
                        val elevLow = if (lowMap.isEmpty()) emptyList() else lowKeys.map { lowMap[it] ?: 10.0 }
                        val elevHigh = if (highMap.isEmpty()) emptyList() else highKeys.map { highMap[it] ?: 60.0 }
                        terrainTextures = TerrainTextures(textures, elevLow, elevHigh)
                    }
                }

                "Terrain" -> {
                    for (child in childElements(section)) {
                        val k = child.tagName
                        val v = child.textContent.trim()
                        when (k) {
                            "WaterHeight" -> {
                                v.toDoubleOrNull()?.let { waterHeight = it }
                            }

                            "TerrainRaiseLimit" -> {
                                v.toDoubleOrNull()?.let {
                                    terrainRaiseLimit = it
                                    hasRegionSettings = true
                                }
                            }

                            "TerrainLowerLimit" -> {
                                v.toDoubleOrNull()?.let {
                                    terrainLowerLimit = it
                                    hasRegionSettings = true
                                }
                            }

                            "UseEstateSun" -> {
                                parseBool(v)?.let {
                                    useEstateSun = it
                                    hasRegionSettings = true
                                }
                            }

                            "FixedSun" -> {
                                parseBool(v)?.let {
                                    fixedSun = it
                                    hasRegionSettings = true
                                }
                            }

                            "SunPosition" -> {
                                v.toDoubleOrNull()?.let {
                                    sunPosition = it
                                    hasRegionSettings = true
                                }
                            }

                            else -> {
                                if (hasNonEmptyContent(child)) loss += unmappedSettingsLoss(path, "RegionSettings/Terrain", k)
                            }
                        }
                    }
                }

                "Environment", "EnvironmentAsset" -> {
                    val v = (firstChild(section, "Guid") ?: section).textContent.trim()
                    if (v.isNotEmpty()) environment = v
                }

                else -> {
                    if (hasNonEmptyContent(section)) {
                        loss += unmappedSettingsLoss(path, "RegionSettings", section.tagName)
                    }
                }
            }
        }

        val rs =
            if (hasRegionSettings) {
                RegionSettings(
                    allowDamage = allowDamage,
                    allowLandResell = allowLandResell,
                    allowLandJoinDivide = allowLandJoinDivide,
                    blockFly = blockFly,
                    blockLandShowInSearch = blockLandShowInSearch,
                    blockTerraform = blockTerraform,
                    disableCollisions = disableCollisions,
                    disablePhysics = disablePhysics,
                    disableScripts = disableScripts,
                    maturityRating = maturityRating,
                    restrictPushing = restrictPushing,
                    agentLimit = agentLimit,
                    objectBonus = objectBonus,
                    terrainRaiseLimit = terrainRaiseLimit,
                    terrainLowerLimit = terrainLowerLimit,
                    useEstateSun = useEstateSun,
                    fixedSun = fixedSun,
                    sunPosition = sunPosition,
                )
            } else {
                null
            }

        return ParsedRegionSettings(
            waterHeight = waterHeight,
            environment = environment,
            terrainTextures = terrainTextures,
            regionSettings = rs,
        )
    }

    private fun regionSettingsXml(c: ClassicSpec): ByteArray =
        writeXmlBytes(includeDeclaration = true) {
            element("RegionSettings") {
                c.regionSettings?.let { rs ->
                    element("General") {
                        textElement("AllowDamage", boolXml(rs.allowDamage))
                        textElement("AllowLandResell", boolXml(rs.allowLandResell))
                        textElement("AllowLandJoinDivide", boolXml(rs.allowLandJoinDivide))
                        textElement("BlockFly", boolXml(rs.blockFly))
                        textElement("BlockLandShowInSearch", boolXml(rs.blockLandShowInSearch))
                        textElement("BlockTerraform", boolXml(rs.blockTerraform))
                        textElement("DisableCollisions", boolXml(rs.disableCollisions))
                        textElement("DisablePhysics", boolXml(rs.disablePhysics))
                        textElement("DisableScripts", boolXml(rs.disableScripts))
                        textElement("MaturityRating", rs.maturityRating.toString())
                        textElement("RestrictPushing", boolXml(rs.restrictPushing))
                        textElement("AgentLimit", rs.agentLimit.toString())
                        textElement("ObjectBonus", rs.objectBonus.toString())
                    }
                }
                c.terrainTextures?.let { tt ->
                    element("GroundTextures") {
                        tt.textures.forEachIndexed { idx, tex ->
                            if (idx < 4) textElement("Texture${idx + 1}", tex)
                        }
                        val lowTags = listOf("ElevationLowSW", "ElevationLowNW", "ElevationLowSE", "ElevationLowNE")
                        tt.elevationLow.forEachIndexed { idx, v ->
                            if (idx < lowTags.size) textElement(lowTags[idx], v.toString())
                        }
                        val highTags = listOf("ElevationHighSW", "ElevationHighNW", "ElevationHighSE", "ElevationHighNE")
                        tt.elevationHigh.forEachIndexed { idx, v ->
                            if (idx < highTags.size) textElement(highTags[idx], v.toString())
                        }
                    }
                }
                element("Terrain") {
                    textElement("WaterHeight", c.waterHeight.toString())
                    c.regionSettings?.let { rs ->
                        textElement("TerrainRaiseLimit", rs.terrainRaiseLimit.toString())
                        textElement("TerrainLowerLimit", rs.terrainLowerLimit.toString())
                        textElement("UseEstateSun", boolXml(rs.useEstateSun))
                        textElement("FixedSun", boolXml(rs.fixedSun))
                        textElement("SunPosition", rs.sunPosition.toString())
                    }
                }
                if (c.environment.isNotEmpty()) {
                    textElement("Environment", c.environment)
                }
            }
        }

    private fun parseEstateSettings(
        xml: String,
        path: String,
        loss: MutableList<LossEntry>,
    ): EstateSettings? {
        val doc =
            runCatching { parseXml(xml) }.getOrElse { e ->
                loss +=
                    LossEntry(
                        category = LossCategory.REGION_SETTINGS,
                        subject = path,
                        userMessage = "Estate settings file '$path' could not be parsed and was skipped.",
                        guidance = "Inspect '$path' in the source .oar if expected estate settings are missing.",
                        technicalDetail = "$path: failed to parse EstateSettings XML (${e.message})",
                    )
                return null
            }
        val root = doc.documentElement
        val estateEl = if (root.tagName == "EstateSettings") root else firstChild(root, "EstateSettings") ?: return null
        val children = childElements(estateEl)
        if (children.isEmpty()) return null

        var estateName = ""
        var estateOwner = ""
        var parentEstateId = 1
        var publicAccess = true
        var allowVoice = true
        var allowDirectTeleport = true
        var allowLandmark = true
        var allowParcelChanges = true
        var allowSetHome = true
        var allowEnvironmentOverride = true
        var blockDwell = false
        var denyAnonymous = false
        var denyIdentified = false
        var denyTransacted = false
        var denyMinors = false
        var fixedSun = false
        var sunPosition = 0.0
        var taxFree = false
        var abuseEmailToEstateOwner = false
        var estateSkipScripts = false
        var resetHomeOnTeleport = false
        val estateManagers = mutableListOf<String>()

        for (child in children) {
            val k = child.tagName
            val v = child.textContent.trim()
            when (k) {
                "EstateName" -> {
                    estateName = v
                }

                "EstateOwner" -> {
                    estateOwner = (firstChild(child, "Guid") ?: child).textContent.trim()
                }

                "ParentEstateID" -> {
                    v.toIntOrNull()?.let { parentEstateId = it }
                }

                "PublicAccess" -> {
                    parseBool(v)?.let { publicAccess = it }
                }

                "AllowVoice" -> {
                    parseBool(v)?.let { allowVoice = it }
                }

                "AllowDirectTeleport" -> {
                    parseBool(v)?.let { allowDirectTeleport = it }
                }

                "AllowLandmark" -> {
                    parseBool(v)?.let { allowLandmark = it }
                }

                "AllowParcelChanges" -> {
                    parseBool(v)?.let { allowParcelChanges = it }
                }

                "AllowSetHome" -> {
                    parseBool(v)?.let { allowSetHome = it }
                }

                "AllowEnvironmentOverride" -> {
                    parseBool(v)?.let { allowEnvironmentOverride = it }
                }

                "BlockDwell" -> {
                    parseBool(v)?.let { blockDwell = it }
                }

                "DenyAnonymous" -> {
                    parseBool(v)?.let { denyAnonymous = it }
                }

                "DenyIdentified" -> {
                    parseBool(v)?.let { denyIdentified = it }
                }

                "DenyTransacted" -> {
                    parseBool(v)?.let { denyTransacted = it }
                }

                "DenyMinors" -> {
                    parseBool(v)?.let { denyMinors = it }
                }

                "FixedSun" -> {
                    parseBool(v)?.let { fixedSun = it }
                }

                "SunPosition" -> {
                    v.toDoubleOrNull()?.let { sunPosition = it }
                }

                "TaxFree" -> {
                    parseBool(v)?.let { taxFree = it }
                }

                "AbuseEmailToEstateOwner" -> {
                    parseBool(v)?.let { abuseEmailToEstateOwner = it }
                }

                "EstateSkipScripts" -> {
                    parseBool(v)?.let { estateSkipScripts = it }
                }

                "ResetHomeOnTeleport" -> {
                    parseBool(v)?.let { resetHomeOnTeleport = it }
                }

                "EstateManagers" -> {
                    for (mgrEl in childElements(child)) {
                        val mid =
                            if (mgrEl.tagName == "Guid") {
                                mgrEl.textContent.trim()
                            } else {
                                (firstChild(mgrEl, "Guid") ?: mgrEl).textContent.trim()
                            }
                        if (mid.isNotEmpty()) estateManagers += mid
                    }
                }

                else -> {
                    if (hasNonEmptyContent(child)) loss += unmappedSettingsLoss(path, "EstateSettings", k)
                }
            }
        }

        return EstateSettings(
            estateName = estateName,
            estateOwner = estateOwner,
            parentEstateId = parentEstateId,
            publicAccess = publicAccess,
            allowVoice = allowVoice,
            allowDirectTeleport = allowDirectTeleport,
            allowLandmark = allowLandmark,
            allowParcelChanges = allowParcelChanges,
            allowSetHome = allowSetHome,
            allowEnvironmentOverride = allowEnvironmentOverride,
            blockDwell = blockDwell,
            denyAnonymous = denyAnonymous,
            denyIdentified = denyIdentified,
            denyTransacted = denyTransacted,
            denyMinors = denyMinors,
            fixedSun = fixedSun,
            sunPosition = sunPosition,
            taxFree = taxFree,
            abuseEmailToEstateOwner = abuseEmailToEstateOwner,
            estateSkipScripts = estateSkipScripts,
            resetHomeOnTeleport = resetHomeOnTeleport,
            estateManagers = estateManagers,
        )
    }

    private fun estateSettingsXml(e: EstateSettings): ByteArray =
        writeXmlBytes(includeDeclaration = true) {
            element("EstateSettings") {
                if (e.estateName.isNotEmpty()) textElement("EstateName", e.estateName)
                if (e.estateOwner.isNotEmpty()) textElement("EstateOwner", e.estateOwner)
                textElement("ParentEstateID", e.parentEstateId.toString())
                textElement("PublicAccess", boolXml(e.publicAccess))
                textElement("AllowVoice", boolXml(e.allowVoice))
                textElement("AllowDirectTeleport", boolXml(e.allowDirectTeleport))
                textElement("AllowLandmark", boolXml(e.allowLandmark))
                textElement("AllowParcelChanges", boolXml(e.allowParcelChanges))
                textElement("AllowSetHome", boolXml(e.allowSetHome))
                textElement("AllowEnvironmentOverride", boolXml(e.allowEnvironmentOverride))
                textElement("BlockDwell", boolXml(e.blockDwell))
                textElement("DenyAnonymous", boolXml(e.denyAnonymous))
                textElement("DenyIdentified", boolXml(e.denyIdentified))
                textElement("DenyTransacted", boolXml(e.denyTransacted))
                textElement("DenyMinors", boolXml(e.denyMinors))
                textElement("FixedSun", boolXml(e.fixedSun))
                textElement("SunPosition", e.sunPosition.toString())
                textElement("TaxFree", boolXml(e.taxFree))
                textElement("AbuseEmailToEstateOwner", boolXml(e.abuseEmailToEstateOwner))
                textElement("EstateSkipScripts", boolXml(e.estateSkipScripts))
                textElement("ResetHomeOnTeleport", boolXml(e.resetHomeOnTeleport))
                if (e.estateManagers.isEmpty()) {
                    writeEmptyElement("EstateManagers")
                } else {
                    element("EstateManagers") {
                        for (mgr in e.estateManagers) textElement("Guid", mgr)
                    }
                }
            }
        }

    private fun parseParcel(
        xml: String,
        path: String,
        loss: MutableList<LossEntry>,
    ): Parcel? {
        val doc =
            runCatching { parseXml(xml) }.getOrElse { e ->
                loss +=
                    LossEntry(
                        category = LossCategory.PARCEL_FIELD,
                        subject = path,
                        userMessage = "Parcel file '$path' could not be parsed and was skipped.",
                        guidance = "Inspect the parcel XML in the source .oar if expected parcel metadata is missing.",
                        technicalDetail = "$path: failed to parse parcel XML (${e.message})",
                    )
                return null
            }
        val root = doc.documentElement
        val landEl = if (root.tagName == "LandData") root else firstChild(root, "LandData") ?: root
        var id = path
        var name = ""
        var description = ""
        var ownerId = ""
        var mediaUrl = ""
        var musicUrl = ""
        var bitmap = ""

        val unmapped = mutableListOf<String>()
        for (child in childElements(landEl)) {
            val k = child.tagName
            val v = child.textContent.trim()
            when (k) {
                "GlobalID" -> id = (firstChild(child, "Guid") ?: child).textContent.trim().ifEmpty { path }
                "Name" -> name = child.textContent
                "Description" -> description = child.textContent
                "OwnerID" -> ownerId = (firstChild(child, "Guid") ?: child).textContent.trim()
                "MediaURL" -> mediaUrl = v
                "MusicURL" -> musicUrl = v
                "Bitmap" -> bitmap = v
                else -> if (!isDefaultElement(child)) unmapped += k
            }
        }
        val label = name.ifBlank { path }
        for (k in unmapped) {
            loss +=
                LossEntry(
                    category = LossCategory.PARCEL_FIELD,
                    subject = label,
                    userMessage = "Parcel '$label' had unmapped setting '<$k>' that is not carried into .lpworld v1.",
                    guidance = "Review parcel settings after opening the world if '$k' is needed.",
                    technicalDetail = "parcel $label: unmapped LandData tag '<$k>'",
                )
        }
        return Parcel(
            id = id,
            name = name,
            description = description,
            ownerId = ownerId,
            mediaUrl = mediaUrl,
            musicUrl = musicUrl,
            bitmap = bitmap,
        )
    }

    private fun parcelXml(
        p: Parcel,
        parcelId: String,
    ): ByteArray =
        writeXmlBytes(includeDeclaration = true) {
            element("LandData") {
                textElement("GlobalID", parcelId)
                textElement("Name", p.name)
                textElement("Description", p.description)
                if (p.ownerId.isNotEmpty()) element("OwnerID") { textElement("Guid", p.ownerId) }
                if (p.mediaUrl.isNotEmpty()) textElement("MediaURL", p.mediaUrl)
                if (p.musicUrl.isNotEmpty()) textElement("MusicURL", p.musicUrl)
                if (p.bitmap.isNotEmpty()) textElement("Bitmap", p.bitmap)
            }
        }

    // --- Cached thread-safe XML factories/builders (XXE-hardened) ---

    private val STRICT_ERROR_HANDLER =
        object : ErrorHandler {
            override fun warning(e: SAXParseException) {}

            override fun error(e: SAXParseException): Unit = throw e

            override fun fatalError(e: SAXParseException): Unit = throw e
        }

    private val documentBuilderLocal: ThreadLocal<DocumentBuilder> =
        ThreadLocal.withInitial {
            val factory = DocumentBuilderFactory.newInstance()
            factory.isNamespaceAware = false
            factory.setFeature(XMLConstants.FEATURE_SECURE_PROCESSING, true)
            factory.setFeature("http://apache.org/xml/features/disallow-doctype-decl", true)
            factory.setFeature("http://xml.org/sax/features/external-general-entities", false)
            factory.setFeature("http://xml.org/sax/features/external-parameter-entities", false)
            factory.setFeature("http://apache.org/xml/features/nonvalidating/load-external-dtd", false)
            factory.isXIncludeAware = false
            factory.isExpandEntityReferences = false
            factory.newDocumentBuilder()
        }

    private val xmlInputFactoryLocal: ThreadLocal<XMLInputFactory> =
        ThreadLocal.withInitial {
            val factory = XMLInputFactory.newInstance()
            factory.setProperty(XMLInputFactory.SUPPORT_DTD, false)
            factory.setProperty(XMLInputFactory.IS_SUPPORTING_EXTERNAL_ENTITIES, false)
            factory.setProperty(XMLInputFactory.IS_REPLACING_ENTITY_REFERENCES, false)
            factory.setProperty(XMLInputFactory.IS_NAMESPACE_AWARE, false)
            factory
        }

    private val xmlOutputFactoryLocal: ThreadLocal<XMLOutputFactory> =
        ThreadLocal.withInitial {
            XMLOutputFactory.newInstance()
        }

    internal fun parseXml(xml: String): Document {
        val builder = documentBuilderLocal.get()
        builder.reset()
        builder.setErrorHandler(STRICT_ERROR_HANDLER)
        val cleaned = xml.removePrefix("\uFEFF")
        return builder.parse(InputSource(StringReader(cleaned)))
    }

    private fun decodeXmlEntry(
        path: String,
        size: Long,
        stream: InputStream,
    ): String {
        require(size <= MAX_XML_ENTRY_BYTES.toLong()) {
            "$path: XML entry size $size bytes exceeds maximum of $MAX_XML_ENTRY_BYTES bytes"
        }
        val data = readBoundedBytes(stream, size)
        require(data.size <= MAX_XML_ENTRY_BYTES) {
            "$path: XML entry size ${data.size} bytes exceeds maximum of $MAX_XML_ENTRY_BYTES bytes"
        }
        return data.decodeToString()
    }

    // --- SceneObjectGroup XML (single-pass StAX with XXE protections) ---

    private class UnmappedShapeCandidate(
        val tagName: String,
        val isLightDefaultOne: Boolean,
    )

    private class ParsedShape {
        var seenProfileCurve = false
        var profileCurve: Int? = null
        var seenPathCurve = false
        var pathCurve: Int? = null
        var seenPathBegin = false
        var pathBegin: Int? = null
        var seenPathEnd = false
        var pathEnd: Int? = null
        var seenPathScaleX = false
        var pathScaleX: Int? = null
        var seenPathScaleY = false
        var pathScaleY: Int? = null
        var seenPathShearX = false
        var pathShearX: Int? = null
        var seenPathShearY = false
        var pathShearY: Int? = null
        var seenPathTwist = false
        var pathTwist: Int? = null
        var seenPathTwistBegin = false
        var pathTwistBegin: Int? = null
        var seenPathTaperX = false
        var pathTaperX: Int? = null
        var seenPathTaperY = false
        var pathTaperY: Int? = null
        var seenPathRevolutions = false
        var pathRevolutions: Int? = null
        var seenPathRadiusOffset = false
        var pathRadiusOffset: Int? = null
        var seenPathSkew = false
        var pathSkew: Int? = null
        var seenProfileBegin = false
        var profileBegin: Int? = null
        var seenProfileEnd = false
        var profileEnd: Int? = null
        var seenProfileHollow = false
        var profileHollow: Int? = null
        var seenHollowShape = false
        var hollowShape: String? = null
        var seenPCode = false
        var pCode: Int? = null
        var seenSculptTexture = false
        var sculptTexture: String? = null
        var seenSculptType = false
        var sculptType: Int? = null
        var seenTextureEntry = false
        var textureEntry: String? = null
        var seenExtraParams = false
        var extraParams: String? = null
        var seenScale = false
        var scale: List<Double>? = null
        var seenLightEntry = false
        var lightEnabled = false
        val unmappedCandidates = mutableListOf<UnmappedShapeCandidate>()
    }

    private class ParsedTaskInventory(
        val items: List<TaskInventoryItem>,
        val hasUnmappedText: Boolean,
        val unmappedTags: List<String>,
    )

    private class ParsedPart(
        val isRoot: Boolean,
    ) {
        var seenUuid = false
        var uuid: String? = null
        var seenName = false
        var name: String? = null
        var seenGroupPosition = false
        var groupPosition: List<Double>? = null
        var seenOffsetPosition = false
        var offsetPosition: List<Double>? = null
        var seenRotationOffset = false
        var rotationOffset: List<Double>? = null
        var seenScale = false
        var scale: List<Double>? = null
        var seenLinkNum = false
        var linkNum: Int? = null
        var seenShape = false
        var shape: ParsedShape? = null
        var seenText = false
        var text: String? = null
        var seenParticleSystem = false
        var particleSystem: String? = null
        var seenSoundId = false
        var soundId: String? = null
        var seenFlags = false
        var flags: String? = null
        var seenTaskInventory = false
        var taskInventory: ParsedTaskInventory? = null
        var seenFallbackSculptTexture = false
        var fallbackSculptTexture: String? = null
        val unmappedPartTags = mutableListOf<String>()
    }

    private class ElementAudit(
        val tag: String,
        val isDefault: Boolean,
        val text: String,
    )

    private fun nextSafeEvent(reader: XMLStreamReader): Int {
        val event = reader.next()
        when (event) {
            XMLStreamConstants.DTD -> {
                throw XMLStreamException("DOCTYPE is disallowed")
            }

            XMLStreamConstants.ENTITY_REFERENCE -> {
                throw XMLStreamException("Entity reference is disallowed: &${reader.localName};")
            }
        }
        return event
    }

    private fun skipElement(reader: XMLStreamReader) {
        var depth = 1
        while (depth > 0) {
            when (nextSafeEvent(reader)) {
                XMLStreamConstants.START_ELEMENT -> depth++
                XMLStreamConstants.END_ELEMENT -> depth--
            }
        }
    }

    private fun readElementText(reader: XMLStreamReader): String {
        var firstChunk: String? = null
        var sb: StringBuilder? = null
        var depth = 1
        while (depth > 0) {
            when (nextSafeEvent(reader)) {
                XMLStreamConstants.START_ELEMENT -> {
                    depth++
                }

                XMLStreamConstants.END_ELEMENT -> {
                    depth--
                }

                XMLStreamConstants.CHARACTERS, XMLStreamConstants.CDATA, XMLStreamConstants.SPACE -> {
                    val chunk = reader.text
                    if (chunk.isNotEmpty()) {
                        if (sb != null) {
                            sb.append(chunk)
                        } else if (firstChunk == null) {
                            firstChunk = chunk
                        } else {
                            sb = StringBuilder(firstChunk.length + chunk.length).append(firstChunk).append(chunk)
                        }
                    }
                }
            }
        }
        return sb?.toString() ?: firstChunk ?: ""
    }

    private fun readGuid(reader: XMLStreamReader): String? {
        var guidText: String? = null
        var seenGuid = false
        var directText: StringBuilder? = null
        var firstDirect: String? = null
        while (true) {
            when (nextSafeEvent(reader)) {
                XMLStreamConstants.START_ELEMENT -> {
                    val tag = reader.localName
                    val childText = readElementText(reader)
                    if (tag == "Guid" && !seenGuid) {
                        seenGuid = true
                        guidText = childText
                    }
                    if (!seenGuid && childText.isNotEmpty()) {
                        if (directText != null) {
                            directText.append(childText)
                        } else if (firstDirect == null) {
                            firstDirect = childText
                        } else {
                            directText =
                                StringBuilder(firstDirect.length + childText.length)
                                    .append(firstDirect)
                                    .append(childText)
                        }
                    }
                }

                XMLStreamConstants.CHARACTERS, XMLStreamConstants.CDATA, XMLStreamConstants.SPACE -> {
                    if (!seenGuid) {
                        val chunk = reader.text
                        if (chunk.isNotEmpty()) {
                            if (directText != null) {
                                directText.append(chunk)
                            } else if (firstDirect == null) {
                                firstDirect = chunk
                            } else {
                                directText =
                                    StringBuilder(firstDirect.length + chunk.length)
                                        .append(firstDirect)
                                        .append(chunk)
                            }
                        }
                    }
                }

                XMLStreamConstants.END_ELEMENT -> {
                    break
                }
            }
        }
        val raw = (if (seenGuid) guidText else (directText?.toString() ?: firstDirect))?.trim()
        return raw?.takeIf { it.isNotEmpty() }
    }

    private fun readCoords(
        reader: XMLStreamReader,
        isQuat: Boolean,
    ): List<Double>? {
        var seenX = false
        var x: Double? = null
        var seenY = false
        var y: Double? = null
        var seenZ = false
        var z: Double? = null
        var seenW = false
        var w: Double? = null
        while (true) {
            when (nextSafeEvent(reader)) {
                XMLStreamConstants.START_ELEMENT -> {
                    when (reader.localName) {
                        "X" -> {
                            if (!seenX) {
                                seenX = true
                                x = readElementText(reader).trim().toDoubleOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "Y" -> {
                            if (!seenY) {
                                seenY = true
                                y = readElementText(reader).trim().toDoubleOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "Z" -> {
                            if (!seenZ) {
                                seenZ = true
                                z = readElementText(reader).trim().toDoubleOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "W" -> {
                            if (isQuat &&
                                !seenW
                            ) {
                                seenW = true
                                w = readElementText(reader).trim().toDoubleOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        else -> {
                            skipElement(reader)
                        }
                    }
                }

                XMLStreamConstants.END_ELEMENT -> {
                    break
                }
            }
        }
        return if (isQuat) {
            if (x != null && y != null && z != null && w != null) listOf(x, y, z, w) else null
        } else {
            if (x != null && y != null && z != null) listOf(x, y, z) else null
        }
    }

    private fun hasNonEmptyContentStax(reader: XMLStreamReader): Boolean {
        var hasContent = false
        var depth = 1
        while (depth > 0) {
            when (nextSafeEvent(reader)) {
                XMLStreamConstants.START_ELEMENT -> {
                    hasContent = true
                    depth++
                }

                XMLStreamConstants.END_ELEMENT -> {
                    depth--
                }

                XMLStreamConstants.CHARACTERS, XMLStreamConstants.CDATA, XMLStreamConstants.SPACE -> {
                    if (!hasContent && reader.text.isNotBlank()) hasContent = true
                }
            }
        }
        return hasContent
    }

    private fun readElementDefaultCheck(
        reader: XMLStreamReader,
        tag: String,
    ): ElementAudit {
        var firstChunk: String? = null
        var sb: StringBuilder? = null
        var kids: MutableList<ElementAudit>? = null
        while (true) {
            when (nextSafeEvent(reader)) {
                XMLStreamConstants.START_ELEMENT -> {
                    val childTag = reader.localName
                    val childAudit = readElementDefaultCheck(reader, childTag)
                    if (kids == null) kids = mutableListOf()
                    kids.add(childAudit)
                    if (childAudit.text.isNotEmpty()) {
                        if (sb != null) {
                            sb.append(childAudit.text)
                        } else if (firstChunk == null) {
                            firstChunk = childAudit.text
                        } else {
                            sb =
                                StringBuilder(firstChunk.length + childAudit.text.length)
                                    .append(firstChunk)
                                    .append(childAudit.text)
                        }
                    }
                }

                XMLStreamConstants.CHARACTERS, XMLStreamConstants.CDATA, XMLStreamConstants.SPACE -> {
                    val chunk = reader.text
                    if (chunk.isNotEmpty()) {
                        if (sb != null) {
                            sb.append(chunk)
                        } else if (firstChunk == null) {
                            firstChunk = chunk
                        } else {
                            sb = StringBuilder(firstChunk.length + chunk.length).append(firstChunk).append(chunk)
                        }
                    }
                }

                XMLStreamConstants.END_ELEMENT -> {
                    break
                }
            }
        }
        val text = sb?.toString() ?: firstChunk ?: ""
        val isDefault =
            if (kids == null) {
                isDefaultLeafText(text.trim())
            } else if (kids.size == 1 && kids[0].tag == "Guid") {
                val g = kids[0].text.trim()
                g.isEmpty() || g == WorldValidator.ZERO_UUID
            } else {
                val names = HashSet<String>(kids.size)
                for (k in kids) names.add(k.tag)
                when {
                    names.size == 3 && names.contains("X") && names.contains("Y") && names.contains("Z") -> {
                        kids.all { it.text.trim().toDoubleOrNull() == 0.0 }
                    }

                    names.size == 4 && names.contains("X") && names.contains("Y") && names.contains("Z") && names.contains("W") -> {
                        val map = HashMap<String, Double?>(4)
                        for (k in kids) map[k.tag] = k.text.trim().toDoubleOrNull()
                        map["X"] == 0.0 && map["Y"] == 0.0 && map["Z"] == 0.0 && (map["W"] == 1.0 || map["W"] == 0.0)
                    }

                    else -> {
                        kids.all { it.isDefault }
                    }
                }
            }
        return ElementAudit(tag, isDefault, text)
    }

    private fun parseShapeStax(reader: XMLStreamReader): ParsedShape {
        val s = ParsedShape()
        while (true) {
            when (nextSafeEvent(reader)) {
                XMLStreamConstants.START_ELEMENT -> {
                    when (val tag = reader.localName) {
                        "ProfileCurve" -> {
                            if (!s.seenProfileCurve) {
                                s.seenProfileCurve = true
                                s.profileCurve =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "ProfileShape" -> {
                            skipElement(reader)
                        }

                        "PathCurve" -> {
                            if (!s.seenPathCurve) {
                                s.seenPathCurve = true
                                s.pathCurve =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "PathBegin" -> {
                            if (!s.seenPathBegin) {
                                s.seenPathBegin = true
                                s.pathBegin =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "PathEnd" -> {
                            if (!s.seenPathEnd) {
                                s.seenPathEnd = true
                                s.pathEnd = readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "PathScaleX" -> {
                            if (!s.seenPathScaleX) {
                                s.seenPathScaleX = true
                                s.pathScaleX =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "PathScaleY" -> {
                            if (!s.seenPathScaleY) {
                                s.seenPathScaleY = true
                                s.pathScaleY =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "PathShearX" -> {
                            if (!s.seenPathShearX) {
                                s.seenPathShearX = true
                                s.pathShearX =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "PathShearY" -> {
                            if (!s.seenPathShearY) {
                                s.seenPathShearY = true
                                s.pathShearY =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "PathTwist" -> {
                            if (!s.seenPathTwist) {
                                s.seenPathTwist = true
                                s.pathTwist =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "PathTwistBegin" -> {
                            if (!s.seenPathTwistBegin) {
                                s.seenPathTwistBegin = true
                                s.pathTwistBegin =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "PathTaperX" -> {
                            if (!s.seenPathTaperX) {
                                s.seenPathTaperX = true
                                s.pathTaperX =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "PathTaperY" -> {
                            if (!s.seenPathTaperY) {
                                s.seenPathTaperY = true
                                s.pathTaperY =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "PathRevolutions" -> {
                            if (!s.seenPathRevolutions) {
                                s.seenPathRevolutions = true
                                s.pathRevolutions =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "PathRadiusOffset" -> {
                            if (!s.seenPathRadiusOffset) {
                                s.seenPathRadiusOffset = true
                                s.pathRadiusOffset =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "PathSkew" -> {
                            if (!s.seenPathSkew) {
                                s.seenPathSkew = true
                                s.pathSkew =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "ProfileBegin" -> {
                            if (!s.seenProfileBegin) {
                                s.seenProfileBegin = true
                                s.profileBegin =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "ProfileEnd" -> {
                            if (!s.seenProfileEnd) {
                                s.seenProfileEnd = true
                                s.profileEnd =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "ProfileHollow" -> {
                            if (!s.seenProfileHollow) {
                                s.seenProfileHollow = true
                                s.profileHollow =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "HollowShape" -> {
                            if (!s.seenHollowShape) {
                                s.seenHollowShape = true
                                s.hollowShape =
                                    readElementText(reader).trim().ifEmpty { "Same" }
                            } else {
                                skipElement(reader)
                            }
                        }

                        "PCode" -> {
                            if (!s.seenPCode) {
                                s.seenPCode = true
                                s.pCode = readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "SculptTexture" -> {
                            if (!s.seenSculptTexture) {
                                s.seenSculptTexture = true
                                s.sculptTexture = readGuid(reader)
                            } else {
                                skipElement(reader)
                            }
                        }

                        "SculptType" -> {
                            if (!s.seenSculptType) {
                                s.seenSculptType = true
                                s.sculptType =
                                    readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "TextureEntry" -> {
                            if (!s.seenTextureEntry) {
                                s.seenTextureEntry = true
                                s.textureEntry =
                                    readElementText(reader).trim()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "ExtraParams" -> {
                            if (!s.seenExtraParams) {
                                s.seenExtraParams = true
                                s.extraParams = readElementText(reader).trim()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "Scale" -> {
                            if (!s.seenScale) {
                                s.seenScale = true
                                s.scale = readCoords(reader, isQuat = false)
                            } else {
                                skipElement(reader)
                            }
                        }

                        else -> {
                            val audit = readElementDefaultCheck(reader, tag)
                            if (tag == "LightEntry" && !s.seenLightEntry) {
                                s.seenLightEntry = true
                                s.lightEnabled = audit.text.equals("true", ignoreCase = true)
                            }
                            if (tag !in MAPPED_SHAPE_TAGS && !audit.isDefault) {
                                val isLightOne =
                                    (tag == "LightColorA" || tag == "LightIntensity") &&
                                        audit.text.trim().toDoubleOrNull() == 1.0
                                s.unmappedCandidates += UnmappedShapeCandidate(tag, isLightOne)
                            }
                        }
                    }
                }

                XMLStreamConstants.END_ELEMENT -> {
                    break
                }
            }
        }
        return s
    }

    private fun parseTaskInventoryItemStax(reader: XMLStreamReader): TaskInventoryItem {
        var seenItemId = false
        var itemId: String? = null
        var seenAssetId = false
        var assetId: String? = null
        var seenName = false
        var name: String? = null
        var seenDescription = false
        var description: String? = null
        var seenType = false
        var type: Int? = null
        var seenInvType = false
        var invType: Int? = null
        var seenCreatorId = false
        var creatorId: String? = null
        var seenOwnerId = false
        var ownerId: String? = null
        var seenBasePerms = false
        var basePerms: Long? = null
        var seenCurrPerms = false
        var currPerms: Long? = null
        var seenEveryonePerms = false
        var everyonePerms: Long? = null
        var seenGroupPerms = false
        var groupPerms: Long? = null
        var seenNextPerms = false
        var nextPerms: Long? = null
        var seenFlags = false
        var flags: Int? = null
        var seenCreationDate = false
        var creationDate: Long? = null
        while (true) {
            when (nextSafeEvent(reader)) {
                XMLStreamConstants.START_ELEMENT -> {
                    when (reader.localName) {
                        "ItemID" -> {
                            if (!seenItemId) {
                                seenItemId = true
                                itemId = readGuid(reader)
                            } else {
                                skipElement(reader)
                            }
                        }

                        "AssetID" -> {
                            if (!seenAssetId) {
                                seenAssetId = true
                                assetId = readGuid(reader)
                            } else {
                                skipElement(reader)
                            }
                        }

                        "Name" -> {
                            if (!seenName) {
                                seenName = true
                                name = readElementText(reader)
                            } else {
                                skipElement(reader)
                            }
                        }

                        "Description" -> {
                            if (!seenDescription) {
                                seenDescription = true
                                description = readElementText(reader)
                            } else {
                                skipElement(reader)
                            }
                        }

                        "Type" -> {
                            if (!seenType) {
                                seenType = true
                                type = readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "InvType" -> {
                            if (!seenInvType) {
                                seenInvType = true
                                invType = readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "CreatorID" -> {
                            if (!seenCreatorId) {
                                seenCreatorId = true
                                creatorId = readGuid(reader)
                            } else {
                                skipElement(reader)
                            }
                        }

                        "OwnerID" -> {
                            if (!seenOwnerId) {
                                seenOwnerId = true
                                ownerId = readGuid(reader)
                            } else {
                                skipElement(reader)
                            }
                        }

                        "BasePermissions" -> {
                            if (!seenBasePerms) {
                                seenBasePerms = true
                                basePerms =
                                    readElementText(reader).trim().toLongOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "CurrentPermissions" -> {
                            if (!seenCurrPerms) {
                                seenCurrPerms = true
                                currPerms =
                                    readElementText(reader).trim().toLongOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "EveryonePermissions" -> {
                            if (!seenEveryonePerms) {
                                seenEveryonePerms = true
                                everyonePerms =
                                    readElementText(reader).trim().toLongOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "GroupPermissions" -> {
                            if (!seenGroupPerms) {
                                seenGroupPerms = true
                                groupPerms =
                                    readElementText(reader).trim().toLongOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "NextPermissions" -> {
                            if (!seenNextPerms) {
                                seenNextPerms = true
                                nextPerms =
                                    readElementText(reader).trim().toLongOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "Flags" -> {
                            if (!seenFlags) {
                                seenFlags = true
                                flags = readElementText(reader).trim().toIntOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        "CreationDate" -> {
                            if (!seenCreationDate) {
                                seenCreationDate = true
                                creationDate =
                                    readElementText(reader).trim().toLongOrNull()
                            } else {
                                skipElement(reader)
                            }
                        }

                        else -> {
                            skipElement(reader)
                        }
                    }
                }

                XMLStreamConstants.END_ELEMENT -> {
                    break
                }
            }
        }
        return TaskInventoryItem(
            itemId = itemId ?: UUID.randomUUID().toString(),
            assetId = assetId ?: "",
            name = name ?: "",
            description = description ?: "",
            type = type ?: 10,
            invType = invType ?: 10,
            creatorId = creatorId ?: "",
            ownerId = ownerId ?: "",
            basePermissions = basePerms ?: 0L,
            currentPermissions = currPerms ?: 0L,
            everyonePermissions = everyonePerms ?: 0L,
            groupPermissions = groupPerms ?: 0L,
            nextPermissions = nextPerms ?: 0L,
            flags = flags ?: 0,
            creationDate = creationDate ?: 0L,
        )
    }

    private fun parseTaskInventoryStax(reader: XMLStreamReader): ParsedTaskInventory {
        var hasChildElement = false
        var hasNonBlankText = false
        var items: MutableList<TaskInventoryItem>? = null
        var unmappedTags: MutableList<String>? = null
        while (true) {
            when (nextSafeEvent(reader)) {
                XMLStreamConstants.START_ELEMENT -> {
                    hasChildElement = true
                    val childName = reader.localName
                    if (childName == "TaskInventoryItem") {
                        if (items == null) items = mutableListOf()
                        items.add(parseTaskInventoryItemStax(reader))
                    } else if (hasNonEmptyContentStax(reader)) {
                        if (unmappedTags == null) unmappedTags = mutableListOf()
                        unmappedTags.add(childName)
                    }
                }

                XMLStreamConstants.CHARACTERS, XMLStreamConstants.CDATA, XMLStreamConstants.SPACE -> {
                    if (!hasChildElement && !hasNonBlankText && reader.text.isNotBlank()) {
                        hasNonBlankText = true
                    }
                }

                XMLStreamConstants.END_ELEMENT -> {
                    break
                }
            }
        }
        return ParsedTaskInventory(
            items = items ?: emptyList(),
            hasUnmappedText = !hasChildElement && hasNonBlankText,
            unmappedTags = unmappedTags ?: emptyList(),
        )
    }

    private fun handlePartChildStax(
        reader: XMLStreamReader,
        tag: String,
        part: ParsedPart,
    ) {
        when (tag) {
            "UUID" -> {
                if (!part.seenUuid) {
                    part.seenUuid = true
                    part.uuid = readGuid(reader)
                } else {
                    skipElement(reader)
                }
            }

            "Name" -> {
                if (!part.seenName) {
                    part.seenName = true
                    part.name = readElementText(reader)
                } else {
                    skipElement(reader)
                }
            }

            "GroupPosition" -> {
                if (!part.seenGroupPosition) {
                    part.seenGroupPosition = true
                    part.groupPosition =
                        readCoords(reader, isQuat = false)
                } else {
                    skipElement(reader)
                }
            }

            "OffsetPosition" -> {
                if (!part.seenOffsetPosition) {
                    part.seenOffsetPosition = true
                    part.offsetPosition =
                        readCoords(reader, isQuat = false)
                } else {
                    skipElement(reader)
                }
            }

            "RotationOffset" -> {
                if (!part.seenRotationOffset) {
                    part.seenRotationOffset = true
                    part.rotationOffset =
                        readCoords(reader, isQuat = true)
                } else {
                    skipElement(reader)
                }
            }

            "Scale" -> {
                if (!part.seenScale) {
                    part.seenScale = true
                    part.scale = readCoords(reader, isQuat = false)
                } else {
                    skipElement(reader)
                }
            }

            "LinkNum" -> {
                if (!part.seenLinkNum) {
                    part.seenLinkNum = true
                    part.linkNum = readElementText(reader).trim().toIntOrNull()
                } else {
                    skipElement(reader)
                }
            }

            "Shape" -> {
                if (!part.seenShape) {
                    part.seenShape = true
                    part.shape = parseShapeStax(reader)
                } else {
                    skipElement(reader)
                }
            }

            "Text" -> {
                if (!part.seenText) {
                    part.seenText = true
                    part.text = readElementText(reader)
                } else {
                    skipElement(reader)
                }
            }

            "ParticleSystem" -> {
                if (!part.seenParticleSystem) {
                    part.seenParticleSystem = true
                    part.particleSystem =
                        readElementText(reader).trim()
                } else {
                    skipElement(reader)
                }
            }

            "SoundID" -> {
                if (!part.seenSoundId) {
                    part.seenSoundId = true
                    part.soundId = readGuid(reader)
                } else {
                    skipElement(reader)
                }
            }

            "Flags" -> {
                if (!part.seenFlags) {
                    part.seenFlags = true
                    val raw = readElementText(reader).trim()
                    part.flags = if (raw.equals("None", ignoreCase = true)) "" else raw
                } else {
                    skipElement(reader)
                }
            }

            "TaskInventory" -> {
                if (!part.seenTaskInventory) {
                    part.seenTaskInventory = true
                    part.taskInventory =
                        parseTaskInventoryStax(reader)
                } else {
                    skipElement(reader)
                }
            }

            "SculptTexture" -> {
                val audit = readElementDefaultCheck(reader, tag)
                if (!part.seenFallbackSculptTexture) {
                    part.seenFallbackSculptTexture = true
                    part.fallbackSculptTexture = audit.text.trim().takeIf { it.isNotEmpty() }
                }
                if (!audit.isDefault) part.unmappedPartTags += tag
            }

            else -> {
                val audit = readElementDefaultCheck(reader, tag)
                if (tag !in MAPPED_PART_TAGS && !audit.isDefault) part.unmappedPartTags += tag
            }
        }
    }

    private fun parsePartElementStax(
        reader: XMLStreamReader,
        isRoot: Boolean,
    ): ParsedPart {
        val part = ParsedPart(isRoot)
        while (true) {
            when (nextSafeEvent(reader)) {
                XMLStreamConstants.START_ELEMENT -> handlePartChildStax(reader, reader.localName, part)
                XMLStreamConstants.END_ELEMENT -> break
            }
        }
        return part
    }

    private fun parsePartContainerStax(
        reader: XMLStreamReader,
        isRoot: Boolean,
    ): ParsedPart {
        var directPart: ParsedPart? = null
        while (true) {
            when (nextSafeEvent(reader)) {
                XMLStreamConstants.START_ELEMENT -> {
                    val tag = reader.localName
                    if (tag == "SceneObjectPart") {
                        val nested = parsePartElementStax(reader, isRoot)
                        skipElement(reader)
                        return nested
                    }
                    if (directPart == null) directPart = ParsedPart(isRoot)
                    handlePartChildStax(reader, tag, directPart)
                }

                XMLStreamConstants.END_ELEMENT -> {
                    return directPart ?: ParsedPart(isRoot)
                }
            }
        }
    }

    private fun parseObjectGroup(
        xml: String,
        path: String,
        loss: MutableList<LossEntry>,
    ): List<WorldObject> {
        val cleaned = xml.removePrefix("\uFEFF")
        val parsedParts = mutableListOf<ParsedPart>()
        var rootPart: ParsedPart? = null
        val otherParts = mutableListOf<ParsedPart>()

        val reader =
            try {
                xmlInputFactoryLocal.get().createXMLStreamReader(StringReader(cleaned))
            } catch (e: Exception) {
                loss +=
                    LossEntry(
                        category = LossCategory.OBJECT_PARSE,
                        subject = path,
                        userMessage = "Object file '$path' could not be parsed as valid XML and was skipped.",
                        guidance = "Inspect the source .oar archive if an expected object is missing from the scene.",
                        technicalDetail = "$path: failed to parse XML (${e.message}); object not imported",
                    )
                return emptyList()
            }

        try {
            var rootTag: String? = null
            while (reader.hasNext()) {
                val event = nextSafeEvent(reader)
                if (event == XMLStreamConstants.START_ELEMENT) {
                    rootTag = reader.localName
                    break
                }
            }
            if (rootTag == null) {
                throw XMLStreamException("Premature end of file.")
            }

            if (rootTag == "SceneObjectPart") {
                rootPart = parsePartElementStax(reader, isRoot = true)
            } else {
                var seenRootPart = false
                var seenOtherParts = false
                while (true) {
                    when (nextSafeEvent(reader)) {
                        XMLStreamConstants.START_ELEMENT -> {
                            when (reader.localName) {
                                "RootPart" -> {
                                    if (!seenRootPart) {
                                        seenRootPart = true
                                        require((if (rootPart != null) 1 else 0) + otherParts.size < MAX_PARTS_PER_GROUP) {
                                            "$path: object group exceeds maximum of $MAX_PARTS_PER_GROUP parts"
                                        }
                                        rootPart = parsePartContainerStax(reader, isRoot = true)
                                    } else {
                                        skipElement(reader)
                                    }
                                }

                                "OtherParts" -> {
                                    if (!seenOtherParts) {
                                        seenOtherParts = true
                                        while (true) {
                                            when (nextSafeEvent(reader)) {
                                                XMLStreamConstants.START_ELEMENT -> {
                                                    when (reader.localName) {
                                                        "Part" -> {
                                                            require(
                                                                (
                                                                    if (rootPart !=
                                                                        null
                                                                    ) {
                                                                        1
                                                                    } else {
                                                                        0
                                                                    }
                                                                ) + otherParts.size < MAX_PARTS_PER_GROUP,
                                                            ) {
                                                                "$path: object group exceeds maximum of $MAX_PARTS_PER_GROUP parts"
                                                            }
                                                            otherParts += parsePartContainerStax(reader, isRoot = false)
                                                        }

                                                        "SceneObjectPart" -> {
                                                            require(
                                                                (
                                                                    if (rootPart !=
                                                                        null
                                                                    ) {
                                                                        1
                                                                    } else {
                                                                        0
                                                                    }
                                                                ) + otherParts.size < MAX_PARTS_PER_GROUP,
                                                            ) {
                                                                "$path: object group exceeds maximum of $MAX_PARTS_PER_GROUP parts"
                                                            }
                                                            otherParts += parsePartElementStax(reader, isRoot = false)
                                                        }

                                                        else -> {
                                                            skipElement(reader)
                                                        }
                                                    }
                                                }

                                                XMLStreamConstants.END_ELEMENT -> {
                                                    break
                                                }
                                            }
                                        }
                                    } else {
                                        skipElement(reader)
                                    }
                                }

                                else -> {
                                    skipElement(reader)
                                }
                            }
                        }

                        XMLStreamConstants.END_ELEMENT -> {
                            break
                        }
                    }
                }
            }
            while (reader.hasNext()) {
                nextSafeEvent(reader)
            }
        } catch (e: IllegalArgumentException) {
            throw e
        } catch (e: Exception) {
            loss +=
                LossEntry(
                    category = LossCategory.OBJECT_PARSE,
                    subject = path,
                    userMessage = "Object file '$path' could not be parsed as valid XML and was skipped.",
                    guidance = "Inspect the source .oar archive if an expected object is missing from the scene.",
                    technicalDetail = "$path: failed to parse XML (${e.message}); object not imported",
                )
            return emptyList()
        } finally {
            runCatching { reader.close() }
        }

        if (rootPart != null) parsedParts += rootPart
        parsedParts += otherParts

        if (parsedParts.isEmpty()) {
            loss +=
                LossEntry(
                    category = LossCategory.OBJECT_PARSE,
                    subject = path,
                    userMessage = "Object file '$path' did not contain any valid object parts and was skipped.",
                    guidance = "Inspect the source .oar archive if an expected object is missing from the scene.",
                    technicalDetail = "$path: no SceneObjectPart found; object not imported",
                )
            return emptyList()
        }

        val rootId = parsedParts.first().uuid ?: ""
        return parsedParts.map { part ->
            val isRoot = part.isRoot
            val name = part.name ?: ""
            val displayName = name.ifBlank { path }
            val shape = part.shape
            val parsedInv = part.taskInventory
            if (parsedInv != null) {
                if (parsedInv.hasUnmappedText) {
                    loss +=
                        LossEntry(
                            category = LossCategory.TASK_INVENTORY,
                            subject = displayName,
                            userMessage =
                                "Unmapped text in object '$displayName' scripts and stored contents " +
                                    "is not carried into .lpworld v1.",
                            guidance = "Standard TaskInventoryItem entries are imported, but raw text inside TaskInventory is skipped.",
                            technicalDetail = "object '$displayName': unmapped TaskInventory text",
                        )
                }
                for (childName in parsedInv.unmappedTags) {
                    loss +=
                        LossEntry(
                            category = LossCategory.TASK_INVENTORY,
                            subject = displayName,
                            userMessage =
                                "Unmapped tag '<$childName>' in object '$displayName' scripts and " +
                                    "stored contents is not carried into .lpworld v1.",
                            guidance = "Standard task inventory items were imported, but custom '<$childName>' entries are skipped.",
                            technicalDetail = "object '$displayName': unmapped TaskInventory tag '<$childName>'",
                        )
                }
            }
            for (tagName in part.unmappedPartTags) {
                loss +=
                    LossEntry(
                        category = LossCategory.OBJECT_PARSE,
                        subject = displayName,
                        userMessage =
                            "Object '$displayName' had an unsupported field 'SceneObjectPart.$tagName' " +
                                "that is not carried into .lpworld v1.",
                        guidance = "Preview the imported object to verify its appearance.",
                        technicalDetail = "object '$name': SceneObjectPart.$tagName not carried into .lpworld v1",
                    )
            }
            if (shape != null) {
                val lightEnabled = shape.lightEnabled
                for (candidate in shape.unmappedCandidates) {
                    if (!lightEnabled && candidate.isLightDefaultOne) continue
                    val tagName = candidate.tagName
                    loss +=
                        LossEntry(
                            category = LossCategory.OBJECT_PARSE,
                            subject = displayName,
                            userMessage =
                                "Object '$displayName' had an unsupported field 'Shape.$tagName' " +
                                    "that is not carried into .lpworld v1.",
                            guidance = "Preview the imported object to verify its appearance.",
                            technicalDetail = "object '$name': Shape.$tagName not carried into .lpworld v1",
                        )
                }
            }

            val sculptTex = (shape?.sculptTexture ?: part.fallbackSculptTexture).orEmpty()
            val sculptType = shape?.sculptType ?: 0
            val sound = part.soundId ?: ""
            val flags = part.flags ?: ""

            val partScale =
                part.scale
                    ?: shape?.scale
                    ?: listOf(1.0, 1.0, 1.0)
            val profileCurve = shape?.profileCurve ?: 1
            val pathCurve = shape?.pathCurve ?: 16
            val pathBegin = shape?.pathBegin ?: 0
            val pathEnd = shape?.pathEnd ?: 0
            val pathScaleX = shape?.pathScaleX ?: 100
            val pathScaleY = shape?.pathScaleY ?: 100
            val pathShearX = shape?.pathShearX ?: 0
            val pathShearY = shape?.pathShearY ?: 0
            val pathTaperX = shape?.pathTaperX ?: 0
            val pathTaperY = shape?.pathTaperY ?: 0
            val profileBegin = shape?.profileBegin ?: 0
            val profileEnd = shape?.profileEnd ?: 0
            val profileHollow = shape?.profileHollow ?: 0
            val textureEntry = shape?.textureEntry ?: ""

            val refs = WorldObject.extractFieldAssetRefs(sculptTex, sound).toMutableList()
            if (textureEntry.isNotBlank()) {
                when (val decoded = TextureEntryDecoder.decode(textureEntry)) {
                    is TextureEntryDecodeResult.Decoded -> {
                        for (assetId in decoded.allAssetIds) {
                            if (assetId !in refs) refs += assetId
                        }
                    }

                    is TextureEntryDecodeResult.Malformed -> {
                        Unit
                    } // preserved verbatim; validator reports error
                }
            }
            val faces =
                PrimGeometry.estimateFaces(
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
                id = part.uuid ?: UUID.randomUUID().toString(),
                name = name,
                position = (if (isRoot) part.groupPosition else part.offsetPosition) ?: listOf(0.0, 0.0, 0.0),
                rotation = part.rotationOffset ?: listOf(0.0, 0.0, 0.0, 1.0),
                scale = partScale,
                linkNum = part.linkNum ?: 0,
                parentId = if (isRoot) "" else rootId,
                profileCurve = profileCurve,
                pathCurve = pathCurve,
                faces = faces,
                pathBegin = pathBegin,
                pathEnd = pathEnd,
                pathScale = listOf(pathScaleX, pathScaleY),
                pathShear = listOf(pathShearX, pathShearY),
                pathTwist = shape?.pathTwist ?: 0,
                pathTwistBegin = shape?.pathTwistBegin ?: 0,
                pathTaper = listOf(pathTaperX, pathTaperY),
                pathRevolutions = shape?.pathRevolutions ?: 0,
                pathRadiusOffset = shape?.pathRadiusOffset ?: 0,
                pathSkew = shape?.pathSkew ?: 0,
                profileBegin = profileBegin,
                profileEnd = profileEnd,
                profileHollow = profileHollow,
                hollowShape = shape?.hollowShape ?: "Same",
                pCode = shape?.pCode ?: 9,
                flags = flags,
                sculptTexture = sculptTex,
                sculptType = sculptType,
                textureEntry = textureEntry,
                extraParams = shape?.extraParams ?: "",
                particleSystem = part.particleSystem ?: "",
                text = part.text ?: "",
                soundId = sound,
                assetRefs = refs,
                taskInventory = parsedInv?.items ?: emptyList(),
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
        if (o.taskInventory.isEmpty()) {
            writeEmptyElement("TaskInventory")
        } else {
            element("TaskInventory") {
                for (item in o.taskInventory) {
                    element("TaskInventoryItem") {
                        element("AssetID") { textElement("Guid", item.assetId) }
                        textElement("BasePermissions", item.basePermissions.toString())
                        textElement("CreationDate", item.creationDate.toString())
                        if (item.creatorId.isNotEmpty()) element("CreatorID") { textElement("Guid", item.creatorId) }
                        textElement("Description", item.description)
                        textElement("EveryonePermissions", item.everyonePermissions.toString())
                        textElement("Flags", item.flags.toString())
                        textElement("GroupPermissions", item.groupPermissions.toString())
                        textElement("InvType", item.invType.toString())
                        element("ItemID") { textElement("Guid", item.itemId) }
                        textElement("Name", item.name)
                        textElement("NextPermissions", item.nextPermissions.toString())
                        if (item.ownerId.isNotEmpty()) element("OwnerID") { textElement("Guid", item.ownerId) }
                        textElement("CurrentPermissions", item.currentPermissions.toString())
                        textElement("Type", item.type.toString())
                    }
                }
            }
        }
        writeEndElement()
    }

    private fun writeXmlBytes(
        includeDeclaration: Boolean = true,
        block: XMLStreamWriter.() -> Unit,
    ): ByteArray {
        val out = ByteArrayOutputStream()
        val writer = xmlOutputFactoryLocal.get().createXMLStreamWriter(out, "UTF-8")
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

    private fun XMLStreamWriter.element(
        name: String,
        block: XMLStreamWriter.() -> Unit,
    ) {
        writeStartElement(name)
        block()
        writeEndElement()
    }

    private fun XMLStreamWriter.textElement(
        name: String,
        value: String,
    ) {
        writeStartElement(name)
        writeCharacters(value)
        writeEndElement()
    }

    private fun XMLStreamWriter.coordsElement(
        name: String,
        axes: List<String>,
        values: List<Double>,
    ) {
        element(name) {
            for (i in axes.indices) {
                textElement(axes[i], values[i].toString())
            }
        }
    }

    private val safeFilenameRegex = Regex("[^A-Za-z0-9_-]")

    private fun sanitizeFilename(s: String): String = s.replace(safeFilenameRegex, "_")

    // --- DOM XML helpers ---

    private fun parseBool(s: String?): Boolean? =
        when (s?.trim()?.lowercase()) {
            "true", "1" -> true
            "false", "0" -> false
            else -> null
        }

    private fun boolXml(b: Boolean): String = if (b) "True" else "False"

    private fun hasNonEmptyContent(el: Element): Boolean = childElements(el).isNotEmpty() || el.textContent.trim().isNotEmpty()

    private fun childElements(parent: Element): List<Element> {
        val result = mutableListOf<Element>()
        var node: Node? = parent.firstChild
        while (node != null) {
            if (node.nodeType == Node.ELEMENT_NODE) result += node as Element
            node = node.nextSibling
        }
        return result
    }

    private fun firstChild(
        parent: Element,
        name: String,
    ): Element? {
        var node: Node? = parent.firstChild
        while (node != null) {
            if (node.nodeType == Node.ELEMENT_NODE && (node as Element).tagName == name) return node
            node = node.nextSibling
        }
        return null
    }

    private val VEC3_AXES = listOf("X", "Y", "Z")
    private val QUAT_AXES = listOf("X", "Y", "Z", "W")

    private fun childText(
        parent: Element,
        name: String,
    ): String? = firstChild(parent, name)?.textContent

    private fun isDefaultLeafText(trimmed: String): Boolean {
        if (trimmed.isEmpty()) return true
        if (trimmed.equals("false", ignoreCase = true) || trimmed.equals("none", ignoreCase = true)) return true
        if (trimmed == WorldValidator.ZERO_UUID) return true
        val num = trimmed.toDoubleOrNull()
        return num != null && num == 0.0
    }

    /** Returns true when an unmapped XML element holds only an empty or OpenSim default value. */
    private fun isDefaultElement(el: Element): Boolean {
        val kids = childElements(el)
        if (kids.isEmpty()) {
            return isDefaultLeafText(el.textContent.trim())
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

    internal fun requireSafeSegment(
        value: String,
        label: String,
    ): String {
        require(value.isNotBlank() && value != "." && value != ".." && SAFE_SEGMENT_RE.matches(value)) {
            "unsafe $label: '$value'"
        }
        return value
    }

    internal fun requireSafeTarPath(
        name: String,
        maxBytes: Int? = null,
    ) {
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

    private fun decodeRawTerrain(
        data: ByteArray,
        explicitSize: List<Int>?,
    ): Triple<ByteArray, Int, Int>? {
        if (data.isEmpty() || data.size % 13 != 0) return null
        val samples = data.size / 13
        val (width, height) =
            if (explicitSize != null && explicitSize[0] * explicitSize[1] == samples) {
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
        val seenPaths = HashSet<String>()
        var nextPax: Map<String, String>? = null
        var gnuLongName: String? = null
        var entryCount = 0
        var totalBytes = 0L
        val counting = CountingInputStream(NonClosingInputStream(input))
        RatioCheckingInputStream(
            GZIPInputStream(counting, STREAM_COPY_BUFFER_BYTES),
            limits,
        ) { counting.bytesRead }.use { gz ->
            while (true) {
                val read = readExactOrEof(gz, header, 0, 512)
                if (read == 0) break
                if (read < 512) {
                    throw IllegalArgumentException("truncated tar header ($read bytes)")
                }
                if (header.all { it == 0.toByte() }) break

                entryCount++
                if (entryCount > limits.maxEntries) {
                    throw IllegalArgumentException(
                        "archive exceeds max entry count of ${limits.maxEntries}",
                    )
                }

                val rawName = readNullTerminatedUtf8(header, 0, 100).trim()
                val type = Char(header[156].toInt() and 0xFF)
                val isRegularFile = type == '0' || type == '\u0000'
                val headerSize = parseTarSize(header, 124, 12, rawName, isRegularFile)
                val effectiveSize =
                    if (isRegularFile) {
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
                require(effectiveSize >= 0L && effectiveSize <= Int.MAX_VALUE.toLong()) {
                    "Tar entry size out of range for '$rawName': $effectiveSize"
                }
                if (effectiveSize > limits.maxEntryBytes) {
                    throw IllegalArgumentException(
                        "archive entry '$rawName' exceeds max entry size of ${limits.maxEntryBytes} bytes",
                    )
                }
                if (effectiveSize > limits.maxTotalBytes - totalBytes) {
                    throw IllegalArgumentException(
                        "archive exceeds max total decompressed size of ${limits.maxTotalBytes} bytes (while reading '$rawName')",
                    )
                }

                val entryStream = BoundedInputStream(gz, effectiveSize)
                when (type) {
                    'L' -> {
                        val data = readBoundedBytes(entryStream, effectiveSize)
                        gnuLongName = data.decodeToString().trimEnd('\u0000')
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
                        val name = header.copyOfRange(0, 100).decodeToString().trimEnd('\u0000')
                        val magic = readNullTerminatedUtf8(header, 257, 6)
                        val prefix =
                            if (magic.startsWith("ustar")) {
                                header.copyOfRange(345, 500).decodeToString().trimEnd('\u0000')
                            } else {
                                ""
                            }
                        val ustarFull = if (prefix.isNotEmpty()) "$prefix/$name" else name
                        val full = nextPax?.get("path") ?: gnuLongName ?: globalPax["path"] ?: ustarFull
                        nextPax = null
                        gnuLongName = null
                        if (full.isNotEmpty()) {
                            val safeFull = validateArchiveEntryPath(full)
                            if (!seenPaths.add(safeFull)) {
                                throw IllegalArgumentException("duplicate archive entry path: $safeFull")
                            }
                            onEntry(safeFull, effectiveSize, entryStream)
                        }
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
                    "Tar entry '$rawName' size $effectiveSize exceeds remaining archive bytes"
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

    private fun readNullTerminatedUtf8(
        buf: ByteArray,
        offset: Int,
        maxLen: Int,
    ): String {
        val end = minOf(offset + maxLen, buf.size)
        var i = offset
        while (i < end && buf[i] != 0.toByte()) i++
        return String(buf, offset, i - offset, Charsets.UTF_8)
    }

    private fun parseTarSize(
        header: ByteArray,
        offset: Int,
        len: Int,
        name: String,
        isRegularFile: Boolean = true,
    ): Long {
        val first = header[offset].toInt() and 0xFF
        // GNU/POSIX base-256 binary size when high bit is set.
        if ((first and 0x80) != 0) {
            require((first and 0x40) == 0) {
                "Negative base-256 tar entry size for '$name'"
            }
            var v = (first and 0x7F).toLong()
            for (i in 1 until len) {
                require(v <= (Long.MAX_VALUE ushr 8)) {
                    "Tar entry size out of range for '$name'"
                }
                v = (v shl 8) or (header[offset + i].toLong() and 0xFFL)
            }
            require(v >= 0L && v <= Int.MAX_VALUE.toLong()) {
                "Tar entry size out of range for '$name': $v"
            }
            return v
        }
        val sizeText =
            header
                .copyOfRange(offset, offset + len)
                .decodeToString()
                .trimEnd('\u0000', ' ')
                .trimStart(' ')
        require(sizeText.all { it in '0'..'7' } && !(sizeText.isEmpty() && isRegularFile)) {
            "Invalid octal tar entry size for '$name': '$sizeText'"
        }
        val sizeLong =
            if (sizeText.isEmpty()) {
                0L
            } else {
                sizeText.toLongOrNull(8)
                    ?: throw IllegalArgumentException("Invalid octal tar entry size for '$name': '$sizeText'")
            }
        require(sizeLong >= 0L && sizeLong <= Int.MAX_VALUE.toLong()) {
            "Tar entry size out of range for '$name': $sizeLong"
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
        private val budget: ArchiveBudget? = null,
    ) : InputStream() {
        val remainingBytes: Long get() = remaining

        override fun read(): Int {
            if (remaining <= 0L) return -1
            val b = delegate.read()
            if (b >= 0) {
                remaining--
                budget?.addDecompressedBytes(1L)
            }
            return b
        }

        override fun read(
            b: ByteArray,
            off: Int,
            len: Int,
        ): Int {
            if (len == 0) return 0
            if (remaining <= 0L) return -1
            val toRead = minOf(len.toLong(), remaining).toInt()
            val n = delegate.read(b, off, toRead)
            if (n > 0) {
                remaining -= n.toLong()
                budget?.addDecompressedBytes(n.toLong())
            }
            return n
        }

        override fun available(): Int = minOf(delegate.available().toLong(), remaining).toInt()

        override fun close() {
            // Do not close the underlying GZIPInputStream; caller owns tar stream lifecycle.
        }
    }

    private fun readExactOrEof(
        stream: InputStream,
        buf: ByteArray,
        off: Int,
        len: Int,
    ): Int {
        var total = 0
        while (total < len) {
            val n = stream.read(buf, off + total, len - total)
            if (n < 0) break
            total += n
        }
        return total
    }

    private fun discardExact(
        stream: InputStream,
        count: Int,
        scratch: ByteArray,
    ) {
        var remaining = count
        while (remaining > 0) {
            val n = stream.read(scratch, 0, minOf(remaining, scratch.size))
            if (n < 0) break
            remaining -= n
        }
    }

    private fun copyStream(
        input: InputStream,
        output: OutputStream,
        buf: ByteArray,
    ): Long {
        var total = 0L
        while (true) {
            val n = input.read(buf)
            if (n < 0) break
            output.write(buf, 0, n)
            total += n.toLong()
        }
        return total
    }

    private fun drainStream(
        input: InputStream,
        buf: ByteArray,
    ): Long {
        var total = 0L
        while (true) {
            val n = input.read(buf)
            if (n < 0) break
            total += n.toLong()
        }
        return total
    }

    private fun readBoundedBytes(
        stream: InputStream,
        expectedSize: Long,
    ): ByteArray {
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

    internal class TarWriter(
        private val out: OutputStream,
    ) : Closeable {
        companion object {
            const val MAX_NAME_BYTES = 100
            const val MAX_PREFIX_BYTES = 155
        }

        private var finished = false
        private val copyBuf = ByteArray(STREAM_COPY_BUFFER_BYTES)

        /** In-memory convenience constructor for small archives and tests. */
        constructor() : this(ByteArrayOutputStream())

        fun add(
            name: String,
            data: ByteArray,
        ) {
            writeEntryHeaders(name, data.size.toLong())
            out.write(data)
            writePadding(data.size.toLong())
        }

        fun add(
            name: String,
            size: Long,
            input: InputStream,
        ) {
            require(size >= 0L) { "tar entry size must be non-negative: $size" }
            writeEntryHeaders(name, size)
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

        private fun writeEntryHeaders(
            fullName: String,
            size: Long,
        ) {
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

        private fun writeRawHeader(
            name: String,
            prefix: String,
            typeFlag: Char,
            size: Long,
        ) {
            val h = ByteArray(512)

            fun put(
                off: Int,
                maxLen: Int,
                s: String,
            ) {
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
            val checksum = h.sumOf { it.toInt() and 0xFF }
            put(148, 8, String.format(Locale.ROOT, "%06o\u0000 ", checksum))
            out.write(h)
        }

        private fun findUstarSplit(path: String): Pair<String, String>? {
            var idx = path.lastIndexOf('/')
            while (idx > 0) {
                val prefix = path.substring(0, idx)
                val shortName = path.substring(idx + 1)
                if (shortName.isNotEmpty()) {
                    val nameLen = shortName.toByteArray(Charsets.UTF_8).size
                    if (nameLen > MAX_NAME_BYTES) break
                    val prefixLen = prefix.toByteArray(Charsets.UTF_8).size
                    if (prefixLen in 1..MAX_PREFIX_BYTES) return prefix to shortName
                }
                idx = path.lastIndexOf('/', idx - 1)
            }
            return null
        }

        private fun paxRecord(
            key: String,
            value: String,
        ): ByteArray {
            val body = " $key=$value\n".toByteArray(Charsets.UTF_8)
            var len = body.size + 1
            while (true) {
                val digits = len.toString().toByteArray(Charsets.US_ASCII)
                val total = digits.size + body.size
                if (total == len) return digits + body
                len = total
            }
        }

        private fun truncateUtf8(
            s: String,
            maxBytes: Int,
        ): String {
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

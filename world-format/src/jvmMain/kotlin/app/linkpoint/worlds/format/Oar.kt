package app.linkpoint.worlds.format

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Locale
import java.util.UUID
import java.util.zip.GZIPInputStream
import java.util.zip.GZIPOutputStream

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

    fun importOar(bytes: ByteArray, title: String, id: String = UUID.randomUUID().toString()): OarImportResult {
        val loss = mutableListOf<LossEntry>()
        val files = readTarGz(bytes)
        val objects = mutableListOf<WorldObject>()
        val parcels = mutableListOf<Parcel>()
        val entries = LinkedHashMap<String, ByteArray>()
        val assetSuffixes = LinkedHashMap<String, String>()
        var terrainSamples: Int? = null
        var regionSize = listOf(256, 256)
        var waterHeight = 20.0
        var environment = ""
        var terrainTextures: TerrainTextures? = null
        var regionSettings: RegionSettings? = null
        var estateSettings: EstateSettings? = null

        for ((path, data) in files) {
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
                    val assetId = file.substringBefore('_')
                    entries["assets/$assetId"] = data
                    if (file.contains('_')) {
                        assetSuffixes[assetId] = file.substring(assetId.length)
                    } else {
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
                    parcels += parseParcel(decodeXmlEntry(path, data), path, loss)
                }
                path.startsWith("settings/") && path.endsWith(".xml") -> {
                    val parsed = parseRegionSettings(decodeXmlEntry(path, data), path, loss)
                    parsed.waterHeight?.let { waterHeight = it }
                    parsed.environment?.let { environment = it }
                    parsed.terrainTextures?.let { terrainTextures = it }
                    parsed.regionSettings?.let { regionSettings = it }
                }
                path.startsWith("estates/") && path.endsWith(".xml") -> {
                    parseEstateSettings(decodeXmlEntry(path, data), path, loss)?.let { estateSettings = it }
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

        val spawnZ = if (waterHeight >= 25.0) waterHeight + 5.0 else 25.0
        val manifest = WorldManifest(
            id = id,
            kind = WorldKind.CLASSIC,
            title = title,
            description = "Imported from OpenSim .oar",
            spawn = Spawn(
                listOf(regionSize[0] / 2.0, regionSize[1] / 2.0, spawnZ),
                listOf(regionSize[0] / 2.0 + 1.0, regionSize[1] / 2.0, spawnZ),
            ),
            classic = ClassicSpec(
                regionSize = regionSize,
                waterHeight = waterHeight,
                environment = environment,
                terrainTextures = terrainTextures,
                regionSettings = regionSettings,
                estateSettings = estateSettings,
            ),
            assetSuffixes = assetSuffixes,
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
            ("<archive major_version=\"0\" minor_version=\"8\"><creation_info>" +
                "<datetime>${System.currentTimeMillis() / 1000}</datetime><id>${pkg.manifest.id}</id></creation_info>" +
                "<region_info><is_megaregion>false</is_megaregion>" +
                "<size_x>${c.regionSize[0]}</size_x><size_y>${c.regionSize[1]}</size_y></region_info></archive>")
                .toByteArray(),
        )
        if (c.regionSettings != null || c.terrainTextures != null || c.environment.isNotEmpty() || c.waterHeight != 20.0) {
            tar.add("settings/region.xml", regionSettingsXml(c).toByteArray())
        }
        c.estateSettings?.let { estate ->
            tar.add("estates/estate_settings.xml", estateSettingsXml(estate).toByteArray())
        }
        val roots = pkg.scene.objects.filter { it.parentId.isEmpty() }
        val children = pkg.scene.objects.filter { it.parentId.isNotEmpty() }.groupBy { it.parentId }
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
        for ((path, data) in pkg.entries) {
            when {
                path.startsWith("assets/") -> {
                    val assetId = path.removePrefix("assets/")
                    validateTarId("asset id", assetId)
                    val rawSuffix = pkg.manifest.assetSuffixes[assetId]
                    if (!rawSuffix.isNullOrBlank()) {
                        val suffix = if (rawSuffix.startsWith("_")) rawSuffix else "_$rawSuffix"
                        validateTarId("asset suffix", suffix)
                        val entryPath = "assets/${assetId}$suffix"
                        require(entryPath.toByteArray(Charsets.UTF_8).size <= TarWriter.MAX_NAME_BYTES) {
                            "asset id '$assetId' exceeds ustar 100-byte entry name limit"
                        }
                        tar.add(entryPath, data)
                    } else {
                        val entryPath = "assets/${assetId}_asset.bin"
                        require(entryPath.toByteArray(Charsets.UTF_8).size <= TarWriter.MAX_NAME_BYTES) {
                            "asset id '$assetId' exceeds ustar 100-byte entry name limit"
                        }
                        tar.add(entryPath, data)
                        loss += LossEntry(
                            category = LossCategory.ASSET_METADATA,
                            subject = assetId,
                            userMessage = "Asset '$assetId' was exported with a generic filename because no original .oar type suffix was recorded in the manifest.",
                            guidance = "OpenSim matches assets by UUID, so this usually loads fine; verify custom asset types if needed.",
                            technicalDetail = "asset $assetId exported as ${assetId}_asset.bin (no asset suffix recorded in manifest)",
                        )
                    }
                }
                path == "terrain/heightmap.r32" -> tar.add("terrains/terrain.r32", data)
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
        for (p in pkg.scene.parcels) {
            validateTarId("parcel id", p.id)
            val entryPath = "landdata/${p.id}.xml"
            require(entryPath.toByteArray(Charsets.UTF_8).size <= TarWriter.MAX_NAME_BYTES) {
                "parcel id '${p.id}' exceeds ustar 100-byte entry name limit"
            }
            tar.add(entryPath, parcelXml(p).toByteArray())
        }
        val out = ByteArrayOutputStream()
        GZIPOutputStream(out).use { it.write(tar.finish()) }
        return out.toByteArray() to LossReport(loss)
    }

    // --- RegionSettings, EstateSettings, LandData XML ---

    private data class ParsedRegionSettings(
        val waterHeight: Double? = null,
        val environment: String? = null,
        val terrainTextures: TerrainTextures? = null,
        val regionSettings: RegionSettings? = null,
    )

    private fun unmappedSettingsLoss(path: String, section: String, tagName: String): LossEntry = LossEntry(
        category = LossCategory.REGION_SETTINGS,
        subject = path,
        userMessage = "Unmapped $section tag '<$tagName>' in '$path' is not carried into .lpworld v1.",
        guidance = "Review custom region or estate settings after import if this option is required.",
        technicalDetail = "$path: unmapped $section tag '<$tagName>'",
    )

    private fun parseRegionSettings(xml: String, path: String, loss: MutableList<LossEntry>): ParsedRegionSettings {
        val rootInner = tag(xml, "RegionSettings") ?: return ParsedRegionSettings()
        if (rootInner.isBlank()) return ParsedRegionSettings()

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

        for ((sectionName, sectionBody) in directChildTags(rootInner)) {
            when (sectionName) {
                "General" -> {
                    val children = directChildTags(sectionBody)
                    if (children.isNotEmpty()) hasRegionSettings = true
                    for ((k, raw) in children) {
                        val v = raw.trim()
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
                            else -> if (v.isNotEmpty()) loss += unmappedSettingsLoss(path, "RegionSettings/General", k)
                        }
                    }
                }
                "GroundTextures" -> {
                    val texMap = mutableMapOf<Int, String>()
                    val lowMap = mutableMapOf<String, Double>()
                    val highMap = mutableMapOf<String, Double>()
                    for ((k, raw) in directChildTags(sectionBody)) {
                        val v = raw.trim()
                        when (k) {
                            "Texture1" -> if (v.isNotEmpty()) texMap[0] = v
                            "Texture2" -> if (v.isNotEmpty()) texMap[1] = v
                            "Texture3" -> if (v.isNotEmpty()) texMap[2] = v
                            "Texture4" -> if (v.isNotEmpty()) texMap[3] = v
                            "ElevationLowSW", "ElevationLowNW", "ElevationLowSE", "ElevationLowNE" ->
                                v.toDoubleOrNull()?.let { lowMap[k] = it }
                            "ElevationHighSW", "ElevationHighNW", "ElevationHighSE", "ElevationHighNE" ->
                                v.toDoubleOrNull()?.let { highMap[k] = it }
                            else -> if (v.isNotEmpty()) loss += unmappedSettingsLoss(path, "RegionSettings/GroundTextures", k)
                        }
                    }
                    if (texMap.isNotEmpty() || lowMap.isNotEmpty() || highMap.isNotEmpty()) {
                        val textures = if (texMap.isEmpty()) emptyList() else {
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
                    for ((k, raw) in directChildTags(sectionBody)) {
                        val v = raw.trim()
                        when (k) {
                            "WaterHeight" -> v.toDoubleOrNull()?.let { waterHeight = it }
                            "TerrainRaiseLimit" -> v.toDoubleOrNull()?.let { terrainRaiseLimit = it; hasRegionSettings = true }
                            "TerrainLowerLimit" -> v.toDoubleOrNull()?.let { terrainLowerLimit = it; hasRegionSettings = true }
                            "UseEstateSun" -> parseBool(v)?.let { useEstateSun = it; hasRegionSettings = true }
                            "FixedSun" -> parseBool(v)?.let { fixedSun = it; hasRegionSettings = true }
                            "SunPosition" -> v.toDoubleOrNull()?.let { sunPosition = it; hasRegionSettings = true }
                            else -> if (v.isNotEmpty()) loss += unmappedSettingsLoss(path, "RegionSettings/Terrain", k)
                        }
                    }
                }
                "Environment", "EnvironmentAsset" -> {
                    val v = sectionBody.trim()
                    if (v.isNotEmpty()) {
                        environment = tag(v, "Guid") ?: unescape(v)
                    }
                }
                else -> {
                    if (sectionBody.trim().isNotEmpty()) {
                        loss += unmappedSettingsLoss(path, "RegionSettings", sectionName)
                    }
                }
            }
        }

        val rs = if (hasRegionSettings) {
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
        } else null

        return ParsedRegionSettings(
            waterHeight = waterHeight,
            environment = environment,
            terrainTextures = terrainTextures,
            regionSettings = rs,
        )
    }

    private fun regionSettingsXml(c: ClassicSpec): String = buildString {
        append("<?xml version=\"1.0\" encoding=\"utf-8\"?><RegionSettings>")
        c.regionSettings?.let { rs ->
            append("<General>")
            append("<AllowDamage>${boolXml(rs.allowDamage)}</AllowDamage>")
            append("<AllowLandResell>${boolXml(rs.allowLandResell)}</AllowLandResell>")
            append("<AllowLandJoinDivide>${boolXml(rs.allowLandJoinDivide)}</AllowLandJoinDivide>")
            append("<BlockFly>${boolXml(rs.blockFly)}</BlockFly>")
            append("<BlockLandShowInSearch>${boolXml(rs.blockLandShowInSearch)}</BlockLandShowInSearch>")
            append("<BlockTerraform>${boolXml(rs.blockTerraform)}</BlockTerraform>")
            append("<DisableCollisions>${boolXml(rs.disableCollisions)}</DisableCollisions>")
            append("<DisablePhysics>${boolXml(rs.disablePhysics)}</DisablePhysics>")
            append("<DisableScripts>${boolXml(rs.disableScripts)}</DisableScripts>")
            append("<MaturityRating>${rs.maturityRating}</MaturityRating>")
            append("<RestrictPushing>${boolXml(rs.restrictPushing)}</RestrictPushing>")
            append("<AgentLimit>${rs.agentLimit}</AgentLimit>")
            append("<ObjectBonus>${rs.objectBonus}</ObjectBonus>")
            append("</General>")
        }
        c.terrainTextures?.let { tt ->
            append("<GroundTextures>")
            tt.textures.forEachIndexed { idx, tex ->
                if (idx < 4) append("<Texture${idx + 1}>${escape(tex)}</Texture${idx + 1}>")
            }
            val lowTags = listOf("ElevationLowSW", "ElevationLowNW", "ElevationLowSE", "ElevationLowNE")
            tt.elevationLow.forEachIndexed { idx, v ->
                if (idx < lowTags.size) append("<${lowTags[idx]}>$v</${lowTags[idx]}>")
            }
            val highTags = listOf("ElevationHighSW", "ElevationHighNW", "ElevationHighSE", "ElevationHighNE")
            tt.elevationHigh.forEachIndexed { idx, v ->
                if (idx < highTags.size) append("<${highTags[idx]}>$v</${highTags[idx]}>")
            }
            append("</GroundTextures>")
        }
        append("<Terrain>")
        append("<WaterHeight>${c.waterHeight}</WaterHeight>")
        c.regionSettings?.let { rs ->
            append("<TerrainRaiseLimit>${rs.terrainRaiseLimit}</TerrainRaiseLimit>")
            append("<TerrainLowerLimit>${rs.terrainLowerLimit}</TerrainLowerLimit>")
            append("<UseEstateSun>${boolXml(rs.useEstateSun)}</UseEstateSun>")
            append("<FixedSun>${boolXml(rs.fixedSun)}</FixedSun>")
            append("<SunPosition>${rs.sunPosition}</SunPosition>")
        }
        append("</Terrain>")
        if (c.environment.isNotEmpty()) {
            append("<Environment>${escape(c.environment)}</Environment>")
        }
        append("</RegionSettings>")
    }

    private fun parseEstateSettings(xml: String, path: String, loss: MutableList<LossEntry>): EstateSettings? {
        val rootInner = tag(xml, "EstateSettings") ?: return null
        val children = directChildTags(rootInner)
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

        for ((k, raw) in children) {
            val v = raw.trim()
            when (k) {
                "EstateName" -> estateName = unescape(v)
                "EstateOwner" -> estateOwner = tag(v, "Guid") ?: v
                "ParentEstateID" -> v.toIntOrNull()?.let { parentEstateId = it }
                "PublicAccess" -> parseBool(v)?.let { publicAccess = it }
                "AllowVoice" -> parseBool(v)?.let { allowVoice = it }
                "AllowDirectTeleport" -> parseBool(v)?.let { allowDirectTeleport = it }
                "AllowLandmark" -> parseBool(v)?.let { allowLandmark = it }
                "AllowParcelChanges" -> parseBool(v)?.let { allowParcelChanges = it }
                "AllowSetHome" -> parseBool(v)?.let { allowSetHome = it }
                "AllowEnvironmentOverride" -> parseBool(v)?.let { allowEnvironmentOverride = it }
                "BlockDwell" -> parseBool(v)?.let { blockDwell = it }
                "DenyAnonymous" -> parseBool(v)?.let { denyAnonymous = it }
                "DenyIdentified" -> parseBool(v)?.let { denyIdentified = it }
                "DenyTransacted" -> parseBool(v)?.let { denyTransacted = it }
                "DenyMinors" -> parseBool(v)?.let { denyMinors = it }
                "FixedSun" -> parseBool(v)?.let { fixedSun = it }
                "SunPosition" -> v.toDoubleOrNull()?.let { sunPosition = it }
                "TaxFree" -> parseBool(v)?.let { taxFree = it }
                "AbuseEmailToEstateOwner" -> parseBool(v)?.let { abuseEmailToEstateOwner = it }
                "EstateSkipScripts" -> parseBool(v)?.let { estateSkipScripts = it }
                "ResetHomeOnTeleport" -> parseBool(v)?.let { resetHomeOnTeleport = it }
                "EstateManagers" -> {
                    for ((mk, mraw) in directChildTags(v)) {
                        val mid = if (mk == "Guid") mraw.trim() else (tag(mraw, "Guid") ?: mraw.trim())
                        if (mid.isNotEmpty()) estateManagers += mid
                    }
                }
                else -> if (v.isNotEmpty()) loss += unmappedSettingsLoss(path, "EstateSettings", k)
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

    private fun estateSettingsXml(e: EstateSettings): String = buildString {
        append("<?xml version=\"1.0\" encoding=\"utf-8\"?><EstateSettings>")
        if (e.estateName.isNotEmpty()) append("<EstateName>${escape(e.estateName)}</EstateName>")
        if (e.estateOwner.isNotEmpty()) append("<EstateOwner>${escape(e.estateOwner)}</EstateOwner>")
        append("<ParentEstateID>${e.parentEstateId}</ParentEstateID>")
        append("<PublicAccess>${boolXml(e.publicAccess)}</PublicAccess>")
        append("<AllowVoice>${boolXml(e.allowVoice)}</AllowVoice>")
        append("<AllowDirectTeleport>${boolXml(e.allowDirectTeleport)}</AllowDirectTeleport>")
        append("<AllowLandmark>${boolXml(e.allowLandmark)}</AllowLandmark>")
        append("<AllowParcelChanges>${boolXml(e.allowParcelChanges)}</AllowParcelChanges>")
        append("<AllowSetHome>${boolXml(e.allowSetHome)}</AllowSetHome>")
        append("<AllowEnvironmentOverride>${boolXml(e.allowEnvironmentOverride)}</AllowEnvironmentOverride>")
        append("<BlockDwell>${boolXml(e.blockDwell)}</BlockDwell>")
        append("<DenyAnonymous>${boolXml(e.denyAnonymous)}</DenyAnonymous>")
        append("<DenyIdentified>${boolXml(e.denyIdentified)}</DenyIdentified>")
        append("<DenyTransacted>${boolXml(e.denyTransacted)}</DenyTransacted>")
        append("<DenyMinors>${boolXml(e.denyMinors)}</DenyMinors>")
        append("<FixedSun>${boolXml(e.fixedSun)}</FixedSun>")
        append("<SunPosition>${e.sunPosition}</SunPosition>")
        append("<TaxFree>${boolXml(e.taxFree)}</TaxFree>")
        append("<AbuseEmailToEstateOwner>${boolXml(e.abuseEmailToEstateOwner)}</AbuseEmailToEstateOwner>")
        append("<EstateSkipScripts>${boolXml(e.estateSkipScripts)}</EstateSkipScripts>")
        append("<ResetHomeOnTeleport>${boolXml(e.resetHomeOnTeleport)}</ResetHomeOnTeleport>")
        if (e.estateManagers.isEmpty()) {
            append("<EstateManagers />")
        } else {
            append("<EstateManagers>")
            for (mgr in e.estateManagers) append("<Guid>${escape(mgr)}</Guid>")
            append("</EstateManagers>")
        }
        append("</EstateSettings>")
    }

    private fun parseParcel(xml: String, path: String, loss: MutableList<LossEntry>): Parcel {
        val rootInner = tag(xml, "LandData") ?: xml
        var id = path
        var name = ""
        var description = ""
        var ownerId = ""
        var mediaUrl = ""
        var musicUrl = ""
        var bitmap = ""

        val unmapped = mutableListOf<String>()
        for ((k, raw) in directChildTags(rootInner)) {
            val v = raw.trim()
            when (k) {
                "GlobalID" -> id = tag(v, "Guid") ?: v.ifEmpty { path }
                "Name" -> name = unescape(v)
                "Description" -> description = unescape(v)
                "OwnerID" -> ownerId = tag(v, "Guid") ?: v
                "MediaURL" -> mediaUrl = unescape(v)
                "MusicURL" -> musicUrl = unescape(v)
                "Bitmap" -> bitmap = unescape(v)
                else -> if (v.isNotEmpty()) unmapped += k
            }
        }
        val label = name.ifEmpty { path }
        for (k in unmapped) {
            loss += LossEntry(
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

    private fun parcelXml(p: Parcel): String = buildString {
        append("<?xml version=\"1.0\" encoding=\"utf-8\"?><LandData>")
        append("<GlobalID>${escape(p.id)}</GlobalID>")
        append("<Name>${escape(p.name)}</Name>")
        append("<Description>${escape(p.description)}</Description>")
        if (p.ownerId.isNotEmpty()) append("<OwnerID><Guid>${escape(p.ownerId)}</Guid></OwnerID>")
        if (p.mediaUrl.isNotEmpty()) append("<MediaURL>${escape(p.mediaUrl)}</MediaURL>")
        if (p.musicUrl.isNotEmpty()) append("<MusicURL>${escape(p.musicUrl)}</MusicURL>")
        if (p.bitmap.isNotEmpty()) append("<Bitmap>${escape(p.bitmap)}</Bitmap>")
        append("</LandData>")
    }

    // --- SceneObjectGroup XML ---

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
            val taskInventory = parseTaskInventory(part, name.ifBlank { path }, loss)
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
                taskInventory = taskInventory,
            )
        }
    }

    private fun parseTaskInventory(partXml: String, objectName: String, loss: MutableList<LossEntry>): List<TaskInventoryItem> {
        val invXml = tag(partXml, "TaskInventory") ?: return emptyList()
        if (invXml.isBlank()) return emptyList()
        val items = mutableListOf<TaskInventoryItem>()
        for ((childName, childBody) in directChildTags(invXml)) {
            if (childName != "TaskInventoryItem") {
                if (childBody.trim().isNotEmpty()) {
                    loss += LossEntry(
                        category = LossCategory.TASK_INVENTORY,
                        subject = objectName,
                        userMessage = "Unmapped tag '<$childName>' in object '$objectName' scripts and stored contents is not carried into .lpworld v1.",
                        guidance = "Standard task inventory items were imported, but custom '<$childName>' entries are skipped.",
                        technicalDetail = "object '$objectName': unmapped TaskInventory tag '<$childName>'",
                    )
                }
                continue
            }
            items += TaskInventoryItem(
                itemId = guid(childBody, "ItemID") ?: UUID.randomUUID().toString(),
                assetId = guid(childBody, "AssetID") ?: "",
                name = unescape(tag(childBody, "Name") ?: ""),
                description = unescape(tag(childBody, "Description") ?: ""),
                type = tag(childBody, "Type")?.toIntOrNull() ?: 10,
                invType = tag(childBody, "InvType")?.toIntOrNull() ?: 10,
                creatorId = guid(childBody, "CreatorID") ?: "",
                ownerId = guid(childBody, "OwnerID") ?: "",
                basePermissions = tag(childBody, "BasePermissions")?.toLongOrNull() ?: 0L,
                currentPermissions = tag(childBody, "CurrentPermissions")?.toLongOrNull() ?: 0L,
                everyonePermissions = tag(childBody, "EveryonePermissions")?.toLongOrNull() ?: 0L,
                groupPermissions = tag(childBody, "GroupPermissions")?.toLongOrNull() ?: 0L,
                nextPermissions = tag(childBody, "NextPermissions")?.toLongOrNull() ?: 0L,
                flags = tag(childBody, "Flags")?.toIntOrNull() ?: 0,
                creationDate = tag(childBody, "CreationDate")?.toLongOrNull() ?: 0L,
            )
        }
        return items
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
        if (o.taskInventory.isEmpty()) {
            append("<TaskInventory />")
        } else {
            append("<TaskInventory>")
            for (item in o.taskInventory) {
                append("<TaskInventoryItem>")
                append("<AssetID><Guid>${escape(item.assetId)}</Guid></AssetID>")
                append("<BasePermissions>${item.basePermissions}</BasePermissions>")
                append("<CreationDate>${item.creationDate}</CreationDate>")
                if (item.creatorId.isNotEmpty()) append("<CreatorID><Guid>${escape(item.creatorId)}</Guid></CreatorID>")
                append("<Description>${escape(item.description)}</Description>")
                append("<EveryonePermissions>${item.everyonePermissions}</EveryonePermissions>")
                append("<Flags>${item.flags}</Flags>")
                append("<GroupPermissions>${item.groupPermissions}</GroupPermissions>")
                append("<InvType>${item.invType}</InvType>")
                append("<ItemID><Guid>${escape(item.itemId)}</Guid></ItemID>")
                append("<Name>${escape(item.name)}</Name>")
                append("<NextPermissions>${item.nextPermissions}</NextPermissions>")
                if (item.ownerId.isNotEmpty()) append("<OwnerID><Guid>${escape(item.ownerId)}</Guid></OwnerID>")
                append("<CurrentPermissions>${item.currentPermissions}</CurrentPermissions>")
                append("<Type>${item.type}</Type>")
                append("</TaskInventoryItem>")
            }
            append("</TaskInventory>")
        }
        append("</SceneObjectPart>")
    }

    // --- tiny XML helpers (elements are machine-generated, no external XML parser) ---

    private fun tag(xml: String, name: String): String? {
        val openPrefix = "<$name"
        val closeTag = "</$name>"
        var pos = 0
        while (pos < xml.length) {
            val openIdx = xml.indexOf(openPrefix, pos)
            if (openIdx < 0) return null
            val afterName = openIdx + openPrefix.length
            if (afterName >= xml.length) return null
            val nextChar = xml[afterName]
            if (nextChar == '>' || nextChar.isWhitespace() || nextChar == '/') {
                val gt = findTagEnd(xml, afterName)
                if (gt < 0) return null
                if (xml[gt - 1] == '/') {
                    pos = gt + 1
                    continue
                }
                val closeIdx = xml.indexOf(closeTag, gt + 1)
                if (closeIdx < 0) return null
                return xml.substring(gt + 1, closeIdx).trim()
            }
            pos = afterName
        }
        return null
    }

    private fun directChildTags(innerXml: String): List<Pair<String, String>> {
        val out = mutableListOf<Pair<String, String>>()
        val n = innerXml.length
        var i = 0
        while (i < n) {
            val lt = innerXml.indexOf('<', i)
            if (lt < 0) break
            i = lt
            when {
                innerXml.startsWith("<!--", i) -> {
                    val end = innerXml.indexOf("-->", i + 4)
                    i = if (end < 0) n else end + 3
                }
                innerXml.startsWith("<?", i) -> {
                    val end = innerXml.indexOf("?>", i + 2)
                    i = if (end < 0) n else end + 2
                }
                innerXml.startsWith("<![CDATA[", i) -> {
                    val end = innerXml.indexOf("]]>", i + 9)
                    i = if (end < 0) n else end + 3
                }
                i + 1 < n && innerXml[i + 1] == '/' -> {
                    val gt = innerXml.indexOf('>', i + 2)
                    i = if (gt < 0) n else gt + 1
                }
                else -> {
                    var nameEnd = i + 1
                    while (nameEnd < n) {
                        val c = innerXml[nameEnd]
                        if (c.isLetterOrDigit() || c == '_' || c == '-' || c == ':' || c == '.') nameEnd++
                        else break
                    }
                    if (nameEnd == i + 1) {
                        i++
                        continue
                    }
                    val tagName = innerXml.substring(i + 1, nameEnd)
                    val gt = findTagEnd(innerXml, nameEnd)
                    if (gt < 0) break
                    if (innerXml[gt - 1] == '/') {
                        // Self-closing tag: empty, no content.
                        i = gt + 1
                        continue
                    }
                    val contentStart = gt + 1
                    var depth = 1
                    var cur = contentStart
                    var closeStart = -1
                    var closeEnd = -1
                    while (cur < n && depth > 0) {
                        val nextLt = innerXml.indexOf('<', cur)
                        if (nextLt < 0) break
                        when {
                            innerXml.startsWith("<!--", nextLt) -> {
                                val end = innerXml.indexOf("-->", nextLt + 4)
                                cur = if (end < 0) n else end + 3
                            }
                            innerXml.startsWith("<![CDATA[", nextLt) -> {
                                val end = innerXml.indexOf("]]>", nextLt + 9)
                                cur = if (end < 0) n else end + 3
                            }
                            innerXml.startsWith("</$tagName", nextLt) && isTagBoundary(innerXml, nextLt + 2 + tagName.length) -> {
                                val endGt = innerXml.indexOf('>', nextLt + 2 + tagName.length)
                                if (endGt < 0) { cur = n; break }
                                depth--
                                if (depth == 0) {
                                    closeStart = nextLt
                                    closeEnd = endGt + 1
                                }
                                cur = endGt + 1
                            }
                            innerXml.startsWith("<$tagName", nextLt) && isTagBoundary(innerXml, nextLt + 1 + tagName.length) -> {
                                val endGt = findTagEnd(innerXml, nextLt + 1 + tagName.length)
                                if (endGt < 0) { cur = n; break }
                                if (innerXml[endGt - 1] != '/') depth++
                                cur = endGt + 1
                            }
                            else -> cur = nextLt + 1
                        }
                    }
                    if (closeStart >= 0) {
                        out += tagName to innerXml.substring(contentStart, closeStart)
                        i = closeEnd
                    } else {
                        break
                    }
                }
            }
        }
        return out
    }

    private fun isTagBoundary(s: String, idx: Int): Boolean =
        idx < s.length && (s[idx] == '>' || s[idx] == '/' || s[idx].isWhitespace())

    private fun findTagEnd(s: String, start: Int): Int {
        var i = start
        var quote: Char? = null
        while (i < s.length) {
            val c = s[i]
            if (quote != null) {
                if (c == quote) quote = null
            } else {
                when (c) {
                    '"', '\'' -> quote = c
                    '>' -> return i
                }
            }
            i++
        }
        return -1
    }

    private fun parseBool(s: String?): Boolean? = when (s?.trim()?.lowercase()) {
        "true", "1" -> true
        "false", "0" -> false
        else -> null
    }

    private fun boolXml(b: Boolean): String = if (b) "True" else "False"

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

    // --- tar.gz ---

    internal fun readTarGz(bytes: ByteArray): List<Pair<String, ByteArray>> {
        val tar = GZIPInputStream(ByteArrayInputStream(bytes)).readBytes()
        val out = mutableListOf<Pair<String, ByteArray>>()
        var off = 0
        while (off <= tar.size - 512) {
            val header = tar.copyOfRange(off, off + 512)
            if (header.all { it == 0.toByte() }) break
            val name = header.copyOfRange(0, 100).decodeToString().trimEnd('\u0000').trim()
            val prefix = header.copyOfRange(345, 500).decodeToString().trimEnd('\u0000').trim()
            val sizeText = header.copyOfRange(124, 136).decodeToString().trimEnd('\u0000', ' ').trimStart(' ')
            require(sizeText.all { it in '0'..'7' }) {
                "Invalid octal tar entry size for '$name': '$sizeText'"
            }
            val sizeLong = if (sizeText.isEmpty()) 0L else sizeText.toLong(8)
            require(sizeLong >= 0L && sizeLong <= Int.MAX_VALUE.toLong()) {
                "Tar entry size out of range for '$name': $sizeLong"
            }
            val type = header[156].toInt().toChar()
            val dataStart = off + 512
            val remaining = (tar.size - dataStart).toLong()
            require(sizeLong <= remaining) {
                "Tar entry '$name' size $sizeLong exceeds remaining archive bytes ($remaining)"
            }
            val size = sizeLong.toInt()
            if (name.isNotEmpty() && (type == '0' || type == '\u0000')) {
                val full = if (prefix.isNotEmpty()) "$prefix/$name" else name
                out += full to tar.copyOfRange(dataStart, dataStart + size)
            }
            val padded = ((sizeLong + 511L) / 512L) * 512L
            val nextOff = dataStart.toLong() + padded
            require(nextOff > off.toLong()) {
                "Tar parser failed to advance offset at $off for '$name'"
            }
            if (nextOff > tar.size.toLong()) break
            off = nextOff.toInt()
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

    internal class TarWriter {
        companion object {
            const val MAX_NAME_BYTES = 100
            const val MAX_PREFIX_BYTES = 155
        }

        private val out = ByteArrayOutputStream()

        fun add(name: String, data: ByteArray) {
            require(name.isNotEmpty()) { "tar entry name must not be empty" }
            require(name.none { it == '\u0000' || it.isISOControl() }) {
                "tar entry name must not contain control characters or null bytes"
            }
            val (prefix, entryName) = splitUstarPath(name)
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

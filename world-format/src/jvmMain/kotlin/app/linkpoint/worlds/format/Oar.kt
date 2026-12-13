package app.linkpoint.worlds.format

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.UUID
import java.util.zip.GZIPInputStream
import java.util.zip.GZIPOutputStream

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
 * assets/ uuid_type files, landdata/ XML, terrains/ .r32) <-> classic
 * .lpworld. Structured fields are mapped; opaque blobs (TextureEntry,
 * ExtraParams, ParticleSystem) are preserved verbatim as base64; anything
 * else is named in the loss report.
 */
object OarImporter {

    fun importOar(bytes: ByteArray, title: String, id: String = UUID.randomUUID().toString()): OarImportResult {
        val loss = mutableListOf<String>()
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
                    val xml = data.decodeToString()
                    // Varregion archives declare size in region_info in newer OpenSim.
                    val sizeX = tag(xml, "size_x")?.toIntOrNull()
                    val sizeY = tag(xml, "size_y")?.toIntOrNull()
                    if (sizeX != null && sizeY != null) regionSize = listOf(sizeX, sizeY)
                }
                path.startsWith("objects/") && path.endsWith(".xml") -> {
                    objects += parseObjectGroup(data.decodeToString(), path, loss)
                }
                path.startsWith("assets/") -> {
                    val file = path.removePrefix("assets/")
                    val assetId = file.substringBefore('_')
                    entries["assets/$assetId"] = data
                    if (file.contains('_')) {
                        assetSuffixes[assetId] = file.substring(assetId.length)
                    } else {
                        loss += "asset '$file' has no <uuid>_<type> name; stored under '$assetId'"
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
                    parcels += parseParcel(data.decodeToString(), path, loss)
                }
                path.startsWith("settings/") && path.endsWith(".xml") -> {
                    val parsed = parseRegionSettings(data.decodeToString(), path, loss)
                    parsed.waterHeight?.let { waterHeight = it }
                    parsed.environment?.let { environment = it }
                    parsed.terrainTextures?.let { terrainTextures = it }
                    parsed.regionSettings?.let { regionSettings = it }
                }
                path.startsWith("estates/") && path.endsWith(".xml") -> {
                    parseEstateSettings(data.decodeToString(), path, loss)?.let { estateSettings = it }
                }
                else -> loss += "$path: unrecognized .oar entry, not carried"
            }
        }
        if (terrainSamples == null) loss += "no terrains/*.r32 in archive; world has no heightmap (host will use flat terrain)"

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
        val loss = mutableListOf<String>()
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
                append(partXml(root, isRoot = true))
                append("</RootPart>")
                val kids = children[root.id].orEmpty()
                if (kids.isEmpty()) append("<OtherParts />") else {
                    append("<OtherParts>")
                    for (kid in kids) append("<Part>").append(partXml(kid, isRoot = false)).append("</Part>")
                    append("</OtherParts>")
                }
                append("</SceneObjectGroup>")
            }
            val safe = root.name.replace(Regex("[^A-Za-z0-9_-]"), "_")
            tar.add("objects/${safe}_${root.position[0].toInt()}-${root.position[1].toInt()}-${root.position[2].toInt()}__${root.id}.xml", group.toByteArray())
        }
        for ((path, data) in pkg.entries) {
            when {
                path.startsWith("assets/") -> {
                    val assetId = path.removePrefix("assets/")
                    val rawSuffix = pkg.manifest.assetSuffixes[assetId]
                    if (!rawSuffix.isNullOrBlank()) {
                        val suffix = if (rawSuffix.startsWith("_")) rawSuffix else "_$rawSuffix"
                        tar.add("assets/${assetId}$suffix", data)
                    } else {
                        tar.add("assets/${assetId}_asset.bin", data)
                        loss += "asset $assetId exported as ${assetId}_asset.bin (no asset suffix recorded in manifest)"
                    }
                }
                path == "terrain/heightmap.r32" -> tar.add("terrains/terrain.r32", data)
                path == "map.png" -> loss += "map.png has no .oar equivalent; not exported"
                else -> loss += "$path not exported to .oar"
            }
        }
        for (p in pkg.scene.parcels) {
            tar.add("landdata/${p.id}.xml", parcelXml(p).toByteArray())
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

    private fun parseRegionSettings(xml: String, path: String, loss: MutableList<String>): ParsedRegionSettings {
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
                            else -> if (v.isNotEmpty()) loss += "$path: unmapped RegionSettings/General tag '<$k>'"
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
                            else -> if (v.isNotEmpty()) loss += "$path: unmapped RegionSettings/GroundTextures tag '<$k>'"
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
                            else -> if (v.isNotEmpty()) loss += "$path: unmapped RegionSettings/Terrain tag '<$k>'"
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
                        loss += "$path: unmapped RegionSettings tag '<$sectionName>'"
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

    private fun parseEstateSettings(xml: String, path: String, loss: MutableList<String>): EstateSettings? {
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
                else -> if (v.isNotEmpty()) loss += "$path: unmapped EstateSettings tag '<$k>'"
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

    private fun parseParcel(xml: String, path: String, loss: MutableList<String>): Parcel {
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
            loss += "parcel $label: unmapped LandData tag '<$k>'"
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

    private fun parseObjectGroup(xml: String, path: String, loss: MutableList<String>): List<WorldObject> {
        val parts = mutableListOf<Pair<String, Boolean>>() // xml, isRoot
        val rootXml = between(xml, "<RootPart>", "</RootPart>")
        if (rootXml != null) parts += rootXml to true
        val other = between(xml, "<OtherParts>", "</OtherParts>") ?: ""
        var rest = other
        while (true) {
            val part = between(rest, "<Part>", "</Part>") ?: break
            parts += part to false
            rest = rest.substringAfter("</Part>")
        }
        if (parts.isEmpty()) {
            loss += "$path: no SceneObjectPart found; object not imported"
            return emptyList()
        }
        val rootId = guid(parts.first().first, "UUID") ?: ""
        return parts.map { (part, isRoot) ->
            val name = unescape(tag(part, "Name") ?: "")
            val taskInventory = parseTaskInventory(part, name, loss)
            val sculptTex = guid(part, "SculptTexture") ?: ""
            val sound = guid(part, "SoundID") ?: ""
            val refs = mutableListOf<String>()
            if (sculptTex.isNotEmpty() && sculptTex != WorldValidator.ZERO_UUID) refs += sculptTex
            if (sound.isNotEmpty() && sound != WorldValidator.ZERO_UUID) refs += sound
            // TextureEntry asset UUIDs are inside the opaque blob; the blob
            // is preserved verbatim and the host resolves them at serve time.
            WorldObject(
                id = guid(part, "UUID") ?: UUID.randomUUID().toString(),
                name = name,
                position = vec(part, if (isRoot) "GroupPosition" else "OffsetPosition"),
                rotation = quat(part, "RotationOffset"),
                scale = vec(part, "Scale", listOf(1.0, 1.0, 1.0)),
                linkNum = tag(part, "LinkNum")?.toIntOrNull() ?: 0,
                parentId = if (isRoot) "" else rootId,
                profileCurve = tag(part, "ProfileCurve")?.toIntOrNull() ?: 1,
                pathCurve = tag(part, "PathCurve")?.toIntOrNull() ?: 16,
                sculptTexture = sculptTex,
                sculptType = tag(part, "SculptType")?.toIntOrNull() ?: 0,
                textureEntry = tag(part, "TextureEntry") ?: "",
                extraParams = tag(part, "ExtraParams") ?: "",
                particleSystem = tag(part, "ParticleSystem") ?: "",
                text = unescape(tag(part, "Text") ?: ""),
                soundId = sound,
                assetRefs = refs,
                taskInventory = taskInventory,
            )
        }
    }

    private fun parseTaskInventory(partXml: String, objectName: String, loss: MutableList<String>): List<TaskInventoryItem> {
        val invXml = tag(partXml, "TaskInventory") ?: return emptyList()
        if (invXml.isBlank()) return emptyList()
        val items = mutableListOf<TaskInventoryItem>()
        for ((childName, childBody) in directChildTags(invXml)) {
            if (childName != "TaskInventoryItem") {
                if (childBody.trim().isNotEmpty()) {
                    loss += "object '$objectName': unmapped TaskInventory tag '<$childName>'"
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

    private fun partXml(o: WorldObject, isRoot: Boolean): String = buildString {
        append("<SceneObjectPart xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\">")
        append("<UUID><Guid>${o.id}</Guid></UUID><Name>${escape(o.name)}</Name>")
        append(vecXml("GroupPosition", o.position))
        append(vecXml("OffsetPosition", o.position))
        append("<RotationOffset><X>${o.rotation[0]}</X><Y>${o.rotation[1]}</Y><Z>${o.rotation[2]}</Z><W>${o.rotation[3]}</W></RotationOffset>")
        append("<LinkNum>${o.linkNum}</LinkNum>")
        append("<Shape><ProfileCurve>${o.profileCurve}</ProfileCurve><PathCurve>${o.pathCurve}</PathCurve>")
        if (o.textureEntry.isNotEmpty()) append("<TextureEntry>${o.textureEntry}</TextureEntry>")
        if (o.extraParams.isNotEmpty()) append("<ExtraParams>${o.extraParams}</ExtraParams>")
        append("<SculptTexture><Guid>${o.sculptTexture.ifEmpty { WorldValidator.ZERO_UUID }}</Guid></SculptTexture>")
        append("<SculptType>${o.sculptType}</SculptType></Shape>")
        append(vecXml("Scale", o.scale))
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

    private fun tag(xml: String, name: String): String? =
        Regex("<$name(?:\\s[^>]*)?>(.*?)</$name>", RegexOption.DOT_MATCHES_ALL).find(xml)?.groupValues?.get(1)?.trim()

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

    private fun vec(xml: String, name: String, fallback: List<Double> = listOf(0.0, 0.0, 0.0)): List<Double> {
        val inner = tag(xml, name) ?: return fallback
        val x = tag(inner, "X")?.toDoubleOrNull(); val y = tag(inner, "Y")?.toDoubleOrNull(); val z = tag(inner, "Z")?.toDoubleOrNull()
        return if (x != null && y != null && z != null) listOf(x, y, z) else fallback
    }

    private fun quat(xml: String, name: String): List<Double> {
        val inner = tag(xml, name) ?: return listOf(0.0, 0.0, 0.0, 1.0)
        val x = tag(inner, "X")?.toDoubleOrNull(); val y = tag(inner, "Y")?.toDoubleOrNull()
        val z = tag(inner, "Z")?.toDoubleOrNull(); val w = tag(inner, "W")?.toDoubleOrNull()
        return if (x != null && y != null && z != null && w != null) listOf(x, y, z, w) else listOf(0.0, 0.0, 0.0, 1.0)
    }

    private fun vecXml(name: String, v: List<Double>) =
        "<$name><X>${v[0]}</X><Y>${v[1]}</Y><Z>${v[2]}</Z></$name>"

    private fun escape(s: String) = s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
    private fun unescape(s: String) = s.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")

    // --- tar.gz ---

    internal fun readTarGz(bytes: ByteArray): List<Pair<String, ByteArray>> {
        val tar = GZIPInputStream(ByteArrayInputStream(bytes)).readBytes()
        val out = mutableListOf<Pair<String, ByteArray>>()
        var off = 0
        while (off + 512 <= tar.size) {
            val header = tar.copyOfRange(off, off + 512)
            if (header.all { it == 0.toByte() }) break
            val name = header.copyOfRange(0, 100).decodeToString().trimEnd('\u0000').trim()
            val prefix = header.copyOfRange(345, 500).decodeToString().trimEnd('\u0000').trim()
            val sizeText = header.copyOfRange(124, 136).decodeToString().trimEnd('\u0000').trim()
            val size = sizeText.toLongOrNull(8)?.toInt() ?: 0
            val type = header[156].toInt().toChar()
            val dataStart = off + 512
            if (name.isNotEmpty() && (type == '0' || type == '\u0000')) {
                val full = if (prefix.isNotEmpty()) "$prefix/$name" else name
                out += full to tar.copyOfRange(dataStart, minOf(dataStart + size, tar.size))
            }
            off = dataStart + ((size + 511) / 512) * 512
        }
        return out
    }

    internal class TarWriter {
        private val out = ByteArrayOutputStream()
        fun add(name: String, data: ByteArray) {
            val h = ByteArray(512)
            fun put(off: Int, s: String) { s.toByteArray().copyInto(h, off) }
            put(0, name); put(100, "0000644\u0000"); put(108, "0000000\u0000"); put(116, "0000000\u0000")
            put(124, "%011o\u0000".format(data.size)); put(136, "%011o\u0000".format(System.currentTimeMillis() / 1000))
            h[156] = '0'.code.toByte(); put(257, "ustar\u000000")
            for (i in 148 until 156) h[i] = ' '.code.toByte()
            put(148, "%06o\u0000 ".format(h.sumOf { it.toInt() and 0xFF }))
            out.write(h); out.write(data)
            out.write(ByteArray((512 - data.size % 512) % 512))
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

package app.linkpoint.worlds.explorer

import app.linkpoint.worlds.directory.DirectoryEntry
import app.linkpoint.worlds.directory.EntryKind
import app.linkpoint.worlds.directory.GridRef
import app.linkpoint.worlds.directory.PlatformSupport
import app.linkpoint.worlds.directory.Verification
import app.linkpoint.worlds.format.Author
import app.linkpoint.worlds.format.ClassicSpec
import app.linkpoint.worlds.format.LpWorldPackage
import app.linkpoint.worlds.format.ManifoldShape
import app.linkpoint.worlds.format.ManifoldSpec
import app.linkpoint.worlds.format.MaturityRating
import app.linkpoint.worlds.format.ProceduralBudgets
import app.linkpoint.worlds.format.ProceduralLimits
import app.linkpoint.worlds.format.ProceduralOperator
import app.linkpoint.worlds.format.ProceduralOperatorKind
import app.linkpoint.worlds.format.ProceduralOutputs
import app.linkpoint.worlds.format.ProceduralParam
import app.linkpoint.worlds.format.ProceduralSpec
import app.linkpoint.worlds.format.Spawn
import app.linkpoint.worlds.format.WorldKind
import app.linkpoint.worlds.format.WorldManifest
import app.linkpoint.worlds.format.WorldObject
import app.linkpoint.worlds.format.WorldScene
import app.linkpoint.worlds.format.WorldSeeds
import java.io.ByteArrayOutputStream
import java.util.zip.CRC32
import java.util.zip.Deflater

/**
 * Built-in starter world templates for `explorer init` and `explorer create`.
 *
 * Every template produces a deterministic [LpWorldPackage] with valid spawn
 * coordinates, a valid [ProceduralSpec] DAG, and a small deterministic
 * `map.png` preview tile using zero external dependencies.
 */
enum class StarterTemplate(
    val id: String,
    val aliases: Set<String>,
    val kind: WorldKind,
    val defaultTitle: String,
    val description: String,
) {
    CLASSIC_HOME(
        id = "classic-home",
        aliases = setOf("classic-home", "home", "classic", "starter"),
        kind = WorldKind.CLASSIC,
        defaultTitle = "Linkpoint Home",
        description = "Starter classic plaza with welcome arch and arrival beacon, ready to host locally.",
    ),
    CLASSIC_SANDBOX(
        id = "classic-sandbox",
        aliases = setOf("classic-sandbox", "sandbox"),
        kind = WorldKind.CLASSIC,
        defaultTitle = "Classic Sandbox",
        description = "Open classic builder deck with corner beacons and flat terrain.",
    ),
    MY_WORLD(
        id = "my-world",
        aliases = setOf("my-world", "manifold", "planet"),
        kind = WorldKind.MANIFOLD,
        defaultTitle = "My World",
        description = "Offline manifold sphere starter world with deterministic 64-bit seed.",
    ),
    ;

    companion object {
        fun defaultFor(kind: WorldKind): StarterTemplate =
            when (kind) {
                WorldKind.CLASSIC -> CLASSIC_HOME
                WorldKind.MANIFOLD -> MY_WORLD
            }

        fun resolve(
            templateName: String?,
            kind: WorldKind?,
        ): StarterTemplate {
            val resolved =
                if (templateName.isNullOrBlank()) {
                    defaultFor(kind ?: WorldKind.CLASSIC)
                } else {
                    val normalized = templateName.trim().lowercase()
                    entries.firstOrNull { normalized in it.aliases }
                        ?: throw IllegalArgumentException(
                            "unknown template '$templateName' (expected one of: ${entries.joinToString(", ") { it.id }})",
                        )
                }
            if (kind != null && resolved.kind != kind) {
                throw IllegalArgumentException(
                    "template '${resolved.id}' is ${resolved.kind.name.lowercase()}, not ${kind.name.lowercase()}",
                )
            }
            return resolved
        }
    }
}

/**
 * Deterministic generator for starter `.lpworld` packages and preset live-grid
 * bookmarks. Pure Kotlin + JDK stdlib only (zero external dependencies).
 */
object StarterWorldGenerator {
    const val DEFAULT_STARTER_WORLD_ID = "starter-classic-home"
    const val DEFAULT_STARTER_ENTRY_ID = "world:$DEFAULT_STARTER_WORLD_ID"

    /**
     * Four public live-grid bookmarks matching docs/VIEWER-INTEGRATION.md
     * (Agni, Aditi, OSgrid, Kitely). TPV-isolated: public grid URIs and
     * metadata only, never credentials.
     */
    fun presetGridBookmarks(): List<DirectoryEntry> =
        listOf(
            DirectoryEntry(
                entryId = "grid:agni",
                entryKind = EntryKind.LIVE_GRID,
                title = "Second Life (Agni)",
                description = "Second Life main grid (Agni).",
                maturity = MaturityRating.G,
                tags = listOf("preset", "second-life", "agni"),
                grid =
                    GridRef(
                        gridKey = "agni",
                        gridName = "Second Life (Agni)",
                        loginUri = "https://login.agni.lindenlab.com/cgi-bin/login.cgi",
                    ),
                verification = Verification(validationStatus = "not_applicable"),
                platformSupport = PlatformSupport(classicViewer = true, manifoldViewer = false, textClient = true),
            ),
            DirectoryEntry(
                entryId = "grid:aditi",
                entryKind = EntryKind.LIVE_GRID,
                title = "Second Life Beta (Aditi)",
                description = "Second Life preview and beta grid (Aditi).",
                maturity = MaturityRating.G,
                tags = listOf("preset", "second-life", "aditi", "beta"),
                grid =
                    GridRef(
                        gridKey = "aditi",
                        gridName = "Second Life Beta (Aditi)",
                        loginUri = "https://login.aditi.lindenlab.com/cgi-bin/login.cgi",
                    ),
                verification = Verification(validationStatus = "not_applicable"),
                platformSupport = PlatformSupport(classicViewer = true, manifoldViewer = false, textClient = true),
            ),
            DirectoryEntry(
                entryId = "grid:osgrid",
                entryKind = EntryKind.LIVE_GRID,
                title = "OSgrid",
                description = "OpenSimulator community grid (OSgrid).",
                maturity = MaturityRating.G,
                tags = listOf("preset", "opensim", "osgrid"),
                grid =
                    GridRef(
                        gridKey = "osgrid",
                        gridName = "OSgrid",
                        loginUri = "http://login.osgrid.org/",
                        gridInfoUri = "http://login.osgrid.org/get_grid_info",
                        regionName = "Wright Plaza",
                    ),
                verification = Verification(validationStatus = "not_applicable"),
                platformSupport = PlatformSupport(classicViewer = true, manifoldViewer = false, textClient = true),
            ),
            DirectoryEntry(
                entryId = "grid:kitely",
                entryKind = EntryKind.LIVE_GRID,
                title = "Kitely",
                description = "Hosted OpenSimulator grid (Kitely).",
                maturity = MaturityRating.G,
                tags = listOf("preset", "opensim", "kitely"),
                grid =
                    GridRef(
                        gridKey = "kitely",
                        gridName = "Kitely",
                        loginUri = "http://grid.kitely.com:8002/",
                        gridInfoUri = "http://grid.kitely.com:8002/get_grid_info",
                    ),
                verification = Verification(validationStatus = "not_applicable"),
                platformSupport = PlatformSupport(classicViewer = true, manifoldViewer = false, textClient = true),
            ),
        )

    /** Generate the default Classic starter home world used by first-run seeding. */
    fun generateDefaultStarter(): LpWorldPackage =
        generate(
            template = StarterTemplate.CLASSIC_HOME,
            title = StarterTemplate.CLASSIC_HOME.defaultTitle,
            worldId = DEFAULT_STARTER_WORLD_ID,
        )

    /**
     * Deterministically generate a validated starter [LpWorldPackage] for the
     * given [template], [title], and [worldId].
     */
    fun generate(
        template: StarterTemplate,
        title: String = template.defaultTitle,
        worldId: String = slugify(title).ifBlank { template.id },
    ): LpWorldPackage {
        val cleanTitle = title.trim().ifBlank { template.defaultTitle }
        val cleanId = slugify(worldId).ifBlank { template.id }
        val seed = deterministicU64Seed("${template.id}:$cleanId:$cleanTitle")
        return when (template) {
            StarterTemplate.CLASSIC_HOME -> buildClassicHome(cleanId, cleanTitle, seed)
            StarterTemplate.CLASSIC_SANDBOX -> buildClassicSandbox(cleanId, cleanTitle, seed)
            StarterTemplate.MY_WORLD -> buildManifoldMyWorld(cleanId, cleanTitle, seed)
        }
    }

    /** Derive a canonical unsigned 64-bit decimal seed string (FNV-1a 64-bit). */
    fun deterministicU64Seed(key: String): String {
        var hash = 0xcbf29ce484222325UL
        val prime = 0x100000001b3UL
        for (b in key.encodeToByteArray()) {
            hash = hash xor (b.toUByte().toULong())
            hash *= prime
        }
        return WorldSeeds.requireValid(hash.toString())
    }

    fun slugify(text: String): String =
        text
            .lowercase()
            .replace(Regex("[^a-z0-9]+"), "-")
            .trim('-')
            .take(48)

    private fun buildClassicHome(
        worldId: String,
        title: String,
        seed: String,
    ): LpWorldPackage {
        val manifest =
            WorldManifest(
                id = worldId,
                kind = WorldKind.CLASSIC,
                title = title,
                description = StarterTemplate.CLASSIC_HOME.description,
                tags = listOf("starter", "classic", "home"),
                author = Author(name = "Linkpoint Worlds"),
                license = "CC0-1.0",
                maturity = MaturityRating.G,
                spawn =
                    Spawn(
                        position = listOf(128.0, 128.0, 23.0),
                        lookAt = listOf(128.0, 136.0, 23.0),
                    ),
                classic =
                    ClassicSpec(
                        regionSize = listOf(256, 256),
                        waterHeight = 20.0,
                    ),
                procedural =
                    ProceduralSpec(
                        version = ProceduralLimits.CURRENT_VERSION,
                        seed = seed,
                        budgets =
                            ProceduralBudgets(
                                maxVertices = 65_536,
                                maxTextureResolution = 512,
                                maxInstances = 256,
                                maxOperators = 16,
                            ),
                        operators =
                            listOf(
                                ProceduralOperator(
                                    id = "terrain_base",
                                    kind = ProceduralOperatorKind.TERRAIN,
                                    op = "fbm_heightfield",
                                    params =
                                        mapOf(
                                            "resolution" to ProceduralParam.Num(32.0),
                                            "amplitude" to ProceduralParam.Num(2.5),
                                            "octaves" to ProceduralParam.Num(4.0),
                                        ),
                                ),
                                ProceduralOperator(
                                    id = "stone_mat",
                                    kind = ProceduralOperatorKind.MATERIAL,
                                    op = "cellular_stone",
                                    params =
                                        mapOf(
                                            "resolution" to ProceduralParam.Num(32.0),
                                            "scale" to ProceduralParam.Num(2.0),
                                        ),
                                ),
                                ProceduralOperator(
                                    id = "plaza_pad",
                                    kind = ProceduralOperatorKind.ARCHITECTURE,
                                    op = "column_arcade",
                                    inputs = listOf("terrain_base", "stone_mat"),
                                    params =
                                        mapOf(
                                            "columns" to ProceduralParam.Num(4.0),
                                        ),
                                ),
                            ),
                        outputs =
                            ProceduralOutputs(
                                terrainHeightmap = "terrain_base",
                                architectureMeshes = listOf("plaza_pad"),
                                materials = mapOf("plaza" to "stone_mat"),
                            ),
                    ),
            )
        val scene =
            WorldScene(
                objects =
                    listOf(
                        WorldObject(
                            id = "starter-plaza-floor",
                            name = "Welcome Plaza",
                            position = listOf(128.0, 128.0, 21.5),
                            scale = listOf(24.0, 24.0, 1.0),
                        ),
                        WorldObject(
                            id = "starter-arch-west",
                            name = "West Arch Pillar",
                            position = listOf(124.0, 134.0, 25.0),
                            scale = listOf(1.5, 1.5, 6.0),
                        ),
                        WorldObject(
                            id = "starter-arch-east",
                            name = "East Arch Pillar",
                            position = listOf(132.0, 134.0, 25.0),
                            scale = listOf(1.5, 1.5, 6.0),
                        ),
                        WorldObject(
                            id = "starter-arch-lintel",
                            name = "Welcome Arch",
                            position = listOf(128.0, 134.0, 28.6),
                            scale = listOf(10.0, 1.8, 1.2),
                            text = "Welcome to $title",
                        ),
                        WorldObject(
                            id = "starter-arrival-beacon",
                            name = "Arrival Beacon",
                            position = listOf(128.0, 131.0, 23.1),
                            scale = listOf(0.8, 0.8, 2.2),
                            text = "Linkpoint Worlds Starter",
                        ),
                    ),
            )
        return LpWorldPackage(
            manifest = manifest,
            scene = scene,
            entries =
                mapOf("map.png" to generateMapTilePng(baseR = 72, baseG = 148, baseB = 112, accentR = 214, accentG = 196, accentB = 152)),
        )
    }

    private fun buildClassicSandbox(
        worldId: String,
        title: String,
        seed: String,
    ): LpWorldPackage {
        val manifest =
            WorldManifest(
                id = worldId,
                kind = WorldKind.CLASSIC,
                title = title,
                description = StarterTemplate.CLASSIC_SANDBOX.description,
                tags = listOf("starter", "classic", "sandbox"),
                author = Author(name = "Linkpoint Worlds"),
                license = "CC0-1.0",
                maturity = MaturityRating.G,
                spawn =
                    Spawn(
                        position = listOf(128.0, 128.0, 23.0),
                        lookAt = listOf(128.0, 144.0, 23.0),
                    ),
                classic =
                    ClassicSpec(
                        regionSize = listOf(256, 256),
                        waterHeight = 20.0,
                    ),
                procedural =
                    ProceduralSpec(
                        version = ProceduralLimits.CURRENT_VERSION,
                        seed = seed,
                        budgets =
                            ProceduralBudgets(
                                maxVertices = 32_768,
                                maxTextureResolution = 512,
                                maxInstances = 128,
                                maxOperators = 16,
                            ),
                        operators =
                            listOf(
                                ProceduralOperator(
                                    id = "flat_terrain",
                                    kind = ProceduralOperatorKind.TERRAIN,
                                    op = "fbm_heightfield",
                                    params =
                                        mapOf(
                                            "resolution" to ProceduralParam.Num(32.0),
                                            "amplitude" to ProceduralParam.Num(0.0),
                                            "octaves" to ProceduralParam.Num(1.0),
                                        ),
                                ),
                                ProceduralOperator(
                                    id = "grid_mat",
                                    kind = ProceduralOperatorKind.MATERIAL,
                                    op = "brushed_metal",
                                    params = mapOf("resolution" to ProceduralParam.Num(32.0)),
                                ),
                                ProceduralOperator(
                                    id = "sandbox_deck",
                                    kind = ProceduralOperatorKind.ARCHITECTURE,
                                    op = "modular_bastion",
                                    inputs = listOf("flat_terrain", "grid_mat"),
                                    params =
                                        mapOf(
                                            "floors" to ProceduralParam.Num(1.0),
                                            "footprint" to ProceduralParam.Vec(listOf(24.0, 24.0)),
                                        ),
                                ),
                            ),
                        outputs =
                            ProceduralOutputs(
                                terrainHeightmap = "flat_terrain",
                                architectureMeshes = listOf("sandbox_deck"),
                                materials = mapOf("deck" to "grid_mat"),
                            ),
                    ),
            )
        val scene =
            WorldScene(
                objects =
                    listOf(
                        WorldObject(
                            id = "sandbox-deck",
                            name = "Builder Deck",
                            position = listOf(128.0, 128.0, 21.5),
                            scale = listOf(48.0, 48.0, 1.0),
                        ),
                        WorldObject(
                            id = "sandbox-marker-sw",
                            name = "SW Corner Marker",
                            position = listOf(106.0, 106.0, 23.0),
                            scale = listOf(1.0, 1.0, 2.0),
                        ),
                        WorldObject(
                            id = "sandbox-marker-ne",
                            name = "NE Corner Marker",
                            position = listOf(150.0, 150.0, 23.0),
                            scale = listOf(1.0, 1.0, 2.0),
                        ),
                    ),
            )
        return LpWorldPackage(
            manifest = manifest,
            scene = scene,
            entries =
                mapOf("map.png" to generateMapTilePng(baseR = 96, baseG = 132, baseB = 168, accentR = 230, accentG = 230, accentB = 230)),
        )
    }

    private fun buildManifoldMyWorld(
        worldId: String,
        title: String,
        seed: String,
    ): LpWorldPackage {
        val radius = 64.0
        val manifest =
            WorldManifest(
                id = worldId,
                kind = WorldKind.MANIFOLD,
                title = title,
                description = StarterTemplate.MY_WORLD.description,
                tags = listOf("starter", "manifold", "my-world"),
                author = Author(name = "Linkpoint Worlds"),
                license = "CC0-1.0",
                maturity = MaturityRating.G,
                spawn =
                    Spawn(
                        position = listOf(0.0, 0.0, radius + 1.5),
                        lookAt = listOf(1.0, 0.0, radius + 1.5),
                    ),
                manifold =
                    ManifoldSpec(
                        shape = ManifoldShape.SPHERE,
                        seed = seed,
                        genVersion = 1,
                        radius = radius,
                        ownerKey = "",
                    ),
                procedural =
                    ProceduralSpec(
                        version = ProceduralLimits.CURRENT_VERSION,
                        seed = seed,
                        budgets =
                            ProceduralBudgets(
                                maxVertices = 131_072,
                                maxTextureResolution = 512,
                                maxInstances = 512,
                                maxOperators = 16,
                            ),
                        operators =
                            listOf(
                                ProceduralOperator(
                                    id = "planet_terrain",
                                    kind = ProceduralOperatorKind.TERRAIN,
                                    op = "ridged_multifractal",
                                    params =
                                        mapOf(
                                            "resolution" to ProceduralParam.Num(32.0),
                                            "octaves" to ProceduralParam.Num(5.0),
                                            "amplitude" to ProceduralParam.Num(3.5),
                                        ),
                                ),
                                ProceduralOperator(
                                    id = "surface_mat",
                                    kind = ProceduralOperatorKind.MATERIAL,
                                    op = "cellular_stone",
                                    params = mapOf("resolution" to ProceduralParam.Num(32.0)),
                                ),
                                ProceduralOperator(
                                    id = "landing_pad",
                                    kind = ProceduralOperatorKind.ARCHITECTURE,
                                    op = "modular_bastion",
                                    inputs = listOf("planet_terrain", "surface_mat"),
                                    params =
                                        mapOf(
                                            "floors" to ProceduralParam.Num(1.0),
                                            "footprint" to ProceduralParam.Vec(listOf(12.0, 12.0)),
                                        ),
                                ),
                            ),
                        outputs =
                            ProceduralOutputs(
                                terrainHeightmap = "planet_terrain",
                                architectureMeshes = listOf("landing_pad"),
                                materials = mapOf("surface" to "surface_mat"),
                            ),
                    ),
            )
        return LpWorldPackage(
            manifest = manifest,
            scene = WorldScene(),
            entries =
                mapOf("map.png" to generateMapTilePng(baseR = 54, baseG = 92, baseB = 158, accentR = 118, accentG = 196, accentB = 148)),
        )
    }

    /**
     * Generates a valid, deterministic 16x16 RGB PNG tile using only JDK's
     * [Deflater] and [CRC32] (no AWT or external dependencies).
     */
    private fun generateMapTilePng(
        baseR: Int,
        baseG: Int,
        baseB: Int,
        accentR: Int,
        accentG: Int,
        accentB: Int,
    ): ByteArray {
        val width = 16
        val height = 16
        val raw = ByteArrayOutputStream(height * (1 + width * 3))
        for (y in 0 until height) {
            raw.write(0) // PNG filter type 0 (None)
            for (x in 0 until width) {
                val inCenter = x in 5..10 && y in 5..10
                val onBorder = x == 0 || y == 0 || x == width - 1 || y == height - 1
                when {
                    inCenter -> {
                        raw.write(accentR)
                        raw.write(accentG)
                        raw.write(accentB)
                    }

                    onBorder -> {
                        raw.write((baseR * 3) / 4)
                        raw.write((baseG * 3) / 4)
                        raw.write((baseB * 3) / 4)
                    }

                    else -> {
                        raw.write(baseR)
                        raw.write(baseG)
                        raw.write(baseB)
                    }
                }
            }
        }
        val compressed = zlibCompress(raw.toByteArray())
        val out = ByteArrayOutputStream()
        // PNG signature
        out.write(byteArrayOf(0x89.toByte(), 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A))
        // IHDR: width, height, bit depth=8, color type=2 (RGB), compression=0, filter=0, interlace=0
        val ihdr =
            ByteArrayOutputStream(13)
                .apply {
                    writeIntBe(width)
                    writeIntBe(height)
                    write(8)
                    write(2)
                    write(0)
                    write(0)
                    write(0)
                }.toByteArray()
        writePngChunk(out, "IHDR", ihdr)
        writePngChunk(out, "IDAT", compressed)
        writePngChunk(out, "IEND", ByteArray(0))
        return out.toByteArray()
    }

    private fun zlibCompress(data: ByteArray): ByteArray {
        val deflater = Deflater(Deflater.DEFAULT_COMPRESSION)
        try {
            deflater.setInput(data)
            deflater.finish()
            val out = ByteArrayOutputStream()
            val buf = ByteArray(1024)
            while (!deflater.finished()) {
                val n = deflater.deflate(buf)
                if (n > 0) out.write(buf, 0, n)
            }
            return out.toByteArray()
        } finally {
            deflater.end()
        }
    }

    private fun writePngChunk(
        out: ByteArrayOutputStream,
        type: String,
        payload: ByteArray,
    ) {
        val typeBytes = type.toByteArray(Charsets.US_ASCII)
        out.writeIntBe(payload.size)
        out.write(typeBytes)
        out.write(payload)
        val crc =
            CRC32()
                .apply {
                    update(typeBytes)
                    update(payload)
                }.value
        out.writeIntBe(crc.toInt())
    }

    private fun ByteArrayOutputStream.writeIntBe(v: Int) {
        write((v ushr 24) and 0xFF)
        write((v ushr 16) and 0xFF)
        write((v ushr 8) and 0xFF)
        write(v and 0xFF)
    }
}

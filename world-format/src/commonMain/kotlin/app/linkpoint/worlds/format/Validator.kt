package app.linkpoint.worlds.format

import kotlin.math.abs
import kotlin.math.sqrt

enum class Severity { ERROR, WARNING }

data class ValidationIssue(val severity: Severity, val code: String, val message: String)

data class UnverifiedCheck(val code: String, val reason: String)

data class ValidationReport(
    val issues: List<ValidationIssue>,
    val unverifiedChecks: List<UnverifiedCheck> = emptyList(),
) {
    val errors: List<ValidationIssue> get() = issues.filter { it.severity == Severity.ERROR }
    val warnings: List<ValidationIssue> get() = issues.filter { it.severity == Severity.WARNING }
    val ok: Boolean get() = errors.isEmpty()
    fun render(): String =
        if (issues.isEmpty()) "valid: no issues"
        else issues.joinToString("\n") { "${it.severity} ${it.code}: ${it.message}" }
}

/**
 * Everything the validator needs to know about a package without caring
 * whether it came from a .lpworld zip, an .oar import, or memory.
 */
data class PackageContents(
    val manifest: WorldManifest,
    val scene: WorldScene = WorldScene(),
    /** Asset ids present in the package (UUID or content hash). */
    val assetIds: Set<String> = emptySet(),
    /** Byte sizes by package path, for budget checks. */
    val entrySizes: Map<String, Long> = emptyMap(),
    val hasMapTile: Boolean = false,
    /** Classic terrain heightmap sample count, when present (256x256 = 65536). */
    val terrainSamples: Int? = null,
)

/**
 * Viewer/grid limits for the glTF->llMesh/PBR transcoder and validator
 * (Joe's federated blueprint, Dec 11, 2026). Conversion notes that live
 * with the transcoder, not the validator: glTF V-axis inversion vs
 * Blinn-Phong, OpenGL Y+ normal maps, linear alpha.
 */
object ViewerLimits {
    const val MAX_MESH_EXTENT_SL = 64.0        // m, Second Life profile
    const val MAX_MESH_EXTENT_OPENSIM = 256.0  // m, OpenSim profile
    const val MIN_PART_SIZE = 0.01             // m
    const val MAX_VERTICES_PER_FACE = 65_534
    const val MAX_MATERIALS_PER_PART = 8
    const val MAX_LINKED_PARTS = 255           // < 256
    const val MAX_ASSET_BYTES = 52_428_800L    // < 50 MiB
    const val MAX_JOINT_WEIGHTS_PER_VERTEX = 4
    const val MAX_TEXTURE_DIMENSION = 2048
}

object WorldValidator {
    const val MAX_FACES_PER_OBJECT = 45
    const val MAX_PRIM_SCALE = ViewerLimits.MAX_MESH_EXTENT_SL
    /** Directory entries must stay listable on the flip-phone tier. */
    const val MAX_PACKAGE_BYTES_WARNING = 512L * 1024 * 1024

    fun validate(pkg: PackageContents): ValidationReport {
        val issues = mutableListOf<ValidationIssue>()
        val unverified = mutableListOf<UnverifiedCheck>()
        fun err(code: String, msg: String) { issues += ValidationIssue(Severity.ERROR, code, msg) }
        fun warn(code: String, msg: String) { issues += ValidationIssue(Severity.WARNING, code, msg) }
        fun unverifiedCheck(code: String, reason: String) {
            unverified += UnverifiedCheck(code, reason)
            warn("unverified", "$code: $reason")
        }
        val m = pkg.manifest

        if (m.format != 1) err("format", "unsupported format ${m.format} (this reader understands 1)")
        if (m.id.isBlank()) err("id", "manifest id is blank")
        if (m.title.isBlank()) err("title", "manifest title is blank")
        if (m.license.isBlank()) warn("license", "no license declared; directory will show 'license unknown'")
        if (!pkg.hasMapTile) warn("map", "no map.png tile; directory/picker will show a placeholder")

        val spawnPosValid = m.spawn.position.size == 3 && m.spawn.position.all { it.isFinite() }
        if (!spawnPosValid) {
            err("spawn", "spawn.position must have 3 finite values, was ${m.spawn.position}")
        }
        val spawnLookAtValid = m.spawn.lookAt.size == 3 && m.spawn.lookAt.all { it.isFinite() }
        if (!spawnLookAtValid) {
            err("spawn", "spawn.lookAt must have 3 finite values, was ${m.spawn.lookAt}")
        }

        when (m.kind) {
            WorldKind.CLASSIC -> validateClassic(pkg, spawnPosValid, ::err, ::warn, ::unverifiedCheck)
            WorldKind.MANIFOLD -> validateManifold(pkg, spawnPosValid, ::err, ::warn)
        }

        // Per-asset byte limit applies to both Classic and Manifold worlds.
        for ((path, size) in pkg.entrySizes) {
            if (path.startsWith("assets/") && size >= ViewerLimits.MAX_ASSET_BYTES) {
                err("asset-size", "$path is $size bytes, asset cap is < ${ViewerLimits.MAX_ASSET_BYTES}")
            }
        }

        // Asset reference integrity: every reference resolves in-package or
        // is declared external. Never silently dangling, including UUIDs inside TextureEntry blobs.
        val known = pkg.assetIds + m.externalAssets.toSet()
        val refs = mutableSetOf<String>()
        for (o in pkg.scene.objects) {
            refs += o.assetRefs
            if (o.sculptTexture.isNotEmpty() && o.sculptTexture != ZERO_UUID) refs += o.sculptTexture
            if (o.soundId.isNotEmpty() && o.soundId != ZERO_UUID) refs += o.soundId
            if (o.textureEntry.isNotEmpty()) {
                when (val decoded = TextureEntryDecoder.decode(o.textureEntry)) {
                    is TextureEntryDecodeResult.Decoded -> refs += decoded.allAssetIds
                    is TextureEntryDecodeResult.Malformed ->
                        warn("texture-entry", "'${o.name}' (${o.id}) textureEntry could not be decoded: ${decoded.reason}")
                }
            }
        }
        m.classic?.environment?.takeIf { UUID_RE.matches(it) }?.let { refs += it }
        for (ref in refs.sorted()) {
            if (ref !in known) err("asset-ref", "asset $ref is referenced but neither in the package nor declared external")
        }

        val total = pkg.entrySizes.values.sum()
        if (total > MAX_PACKAGE_BYTES_WARNING) {
            warn("size", "package is ${total / (1024 * 1024)} MiB; over the ${MAX_PACKAGE_BYTES_WARNING / (1024 * 1024)} MiB listing budget")
        }

        // Binary-only viewer limits cannot be verified from metadata-only PackageContents.
        unverifiedCheck(
            "texture-bounds",
            "MAX_TEXTURE_DIMENSION (${ViewerLimits.MAX_TEXTURE_DIMENSION} px) not verified: PackageContents lacks decoded asset bytes",
        )
        unverifiedCheck(
            "llmesh-skin",
            "MAX_JOINT_WEIGHTS_PER_VERTEX (${ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX}) not verified: PackageContents lacks decoded asset bytes",
        )
        unverifiedCheck(
            "llmesh-lods",
            "LLMesh LOD chains not verified: PackageContents lacks decoded asset bytes",
        )
        unverifiedCheck(
            "filament-mat",
            "Filament material compatibility not verified: PackageContents lacks decoded asset bytes",
        )
        if (m.kind == WorldKind.CLASSIC) {
            unverifiedCheck(
                "environment",
                "EEP environment preset existence not verified: PackageContents lacks decoded environment assets",
            )
        }

        return ValidationReport(issues, unverified)
    }

    private fun validateClassic(
        pkg: PackageContents,
        spawnPosValid: Boolean,
        err: (String, String) -> Unit,
        warn: (String, String) -> Unit,
        unverifiedCheck: (String, String) -> Unit,
    ) {
        val m = pkg.manifest
        val c = m.classic ?: run { err("classic", "kind=classic but no classic block"); return }
        if (c.regionSize.size != 2) {
            err("region-size", "regionSize must have 2 elements, was ${c.regionSize}")
            return
        }
        val (sx, sy) = c.regionSize
        if (sx <= 0 || sy <= 0) err("region-size", "regionSize must be positive, was ${c.regionSize}")
        if (sx % 16 != 0 || sy % 16 != 0) warn("region-size", "regionSize ${c.regionSize} is not a multiple of 16 m (terrain patch size)")
        if (!c.waterHeight.isFinite() || c.waterHeight < -10.0 || c.waterHeight > 1000.0) {
            err("water", "waterHeight ${c.waterHeight} must be finite and within [-10, 1000]")
        }
        if (spawnPosValid) {
            val p = m.spawn.position
            if (p[0] !in 0.0..sx.toDouble() || p[1] !in 0.0..sy.toDouble()) {
                err("spawn", "spawn $p is outside the ${sx}x$sy region (classic worlds are Z-up meters)")
            } else if (c.waterHeight.isFinite() && p[2] < c.waterHeight) {
                warn("spawn", "spawn z=${p[2]} is below waterHeight ${c.waterHeight}")
            }
        }
        if (c.remoteGrid.isEmpty() && pkg.scene.objects.isEmpty() && pkg.terrainSamples == null) {
            warn("empty", "classic world has no objects, no terrain and no remoteGrid pointer")
        }
        pkg.terrainSamples?.let { samples ->
            val expected = sx * sy
            if (samples != expected) {
                err("terrain", "heightmap has $samples samples, expected $expected for ${sx}x$sy (1 sample/m)")
            }
        }
        validateObjects(pkg, sx.toDouble(), sy.toDouble(), err, warn, unverifiedCheck)
    }

    private fun validateManifold(
        pkg: PackageContents,
        spawnPosValid: Boolean,
        err: (String, String) -> Unit,
        warn: (String, String) -> Unit,
    ) {
        val m = pkg.manifest
        val mf = m.manifold ?: run { err("manifold", "kind=manifold but no manifold block"); return }
        if (!mf.radius.isFinite() || mf.radius <= 0.0) {
            err("radius", "manifold radius must be finite and positive, was ${mf.radius}")
        }
        if (mf.seed.toULongOrNull() == null) err("seed", "manifold seed '${mf.seed}' is not an unsigned 64-bit integer")
        if (mf.genVersion < 1) err("gen-version", "genVersion must be >= 1, was ${mf.genVersion}")
        if (mf.ownerKey.isBlank()) warn("owner", "no ownerKey; world cannot prove ownership for hosting/editing")
        if (spawnPosValid && mf.radius.isFinite() && mf.radius > 0.0) {
            val p = m.spawn.position
            val d = sqrt(p[0] * p[0] + p[1] * p[1] + p[2] * p[2])
            if (d.isFinite() && d > mf.radius * 1.5) {
                warn("spawn", "spawn is ${d.toInt()} m from center, well above the ${mf.radius} m surface")
            }
        }
    }

    private fun validateObjects(
        pkg: PackageContents,
        sx: Double,
        sy: Double,
        err: (String, String) -> Unit,
        warn: (String, String) -> Unit,
        unverifiedCheck: (String, String) -> Unit,
    ) {
        val seen = mutableSetOf<String>()
        for (o in pkg.scene.objects) {
            if (o.id.isBlank()) err("object-id", "object '${o.name}' has a blank id")
            else if (!seen.add(o.id)) err("object-id", "duplicate object id ${o.id} ('${o.name}')")

            val nonPrimitive = PrimGeometry.isNonPrimitive(o)
            if (o.faces != null) {
                if (o.faces > MAX_FACES_PER_OBJECT) err("faces", "'${o.name}' has ${o.faces} faces, viewer cap is $MAX_FACES_PER_OBJECT")
            } else if (nonPrimitive) {
                unverifiedCheck("faces", "face count is null on non-primitive object '${o.name}' (${o.id}); viewer cap is $MAX_FACES_PER_OBJECT")
            }
            if (o.materials != null) {
                if (o.materials > ViewerLimits.MAX_MATERIALS_PER_PART) err("materials", "'${o.name}' has ${o.materials} materials, cap is ${ViewerLimits.MAX_MATERIALS_PER_PART} per part")
            } else if (nonPrimitive) {
                unverifiedCheck("materials", "material count is null on non-primitive object '${o.name}' (${o.id}); cap is ${ViewerLimits.MAX_MATERIALS_PER_PART}")
            }
            if (o.maxVerticesPerFace != null) {
                if (o.maxVerticesPerFace > ViewerLimits.MAX_VERTICES_PER_FACE) err("vertices", "'${o.name}' face has ${o.maxVerticesPerFace} vertices, cap is ${ViewerLimits.MAX_VERTICES_PER_FACE}")
            } else if (nonPrimitive) {
                unverifiedCheck("vertices", "maxVerticesPerFace is null on non-primitive object '${o.name}' (${o.id}); cap is ${ViewerLimits.MAX_VERTICES_PER_FACE}")
            }

            if (o.scale.size != 3 || o.scale.any { !it.isFinite() || it <= 0.0 }) {
                err("scale", "'${o.name}' scale must have 3 finite positive values, was ${o.scale}")
            } else {
                if (o.scale.any { it <= ViewerLimits.MIN_PART_SIZE }) {
                    warn("scale", "'${o.name}' scale ${o.scale} has a dimension at/below the ${ViewerLimits.MIN_PART_SIZE} m minimum part size")
                }
                if (o.scale.any { it > ViewerLimits.MAX_MESH_EXTENT_OPENSIM }) {
                    err("scale", "'${o.name}' scale ${o.scale} exceeds even the ${ViewerLimits.MAX_MESH_EXTENT_OPENSIM} m OpenSim extent")
                } else if (o.scale.any { it > MAX_PRIM_SCALE }) {
                    warn("scale", "'${o.name}' scale ${o.scale} exceeds the $MAX_PRIM_SCALE m SL extent (OpenSim allows ${ViewerLimits.MAX_MESH_EXTENT_OPENSIM} m)")
                }
            }

            if (o.rotation.size != 4 || o.rotation.any { !it.isFinite() }) {
                err("rotation", "'${o.name}' rotation must have 4 finite values, was ${o.rotation}")
            } else {
                val n = sqrt(o.rotation.sumOf { it * it })
                if (!n.isFinite() || abs(n - 1.0) > 0.01) {
                    err("rotation", "'${o.name}' rotation quaternion is not normalized (|q|=$n)")
                }
            }

            if (o.position.size != 3 || o.position.any { !it.isFinite() }) {
                err("position", "'${o.name}' position must have 3 finite values, was ${o.position}")
            } else if (o.parentId.isEmpty() &&
                (o.position[0] !in -64.0..(sx + 64.0) || o.position[1] !in -64.0..(sy + 64.0))
            ) {
                // Children are parent-relative; only roots are region-checked.
                warn("position", "'${o.name}' at ${o.position} is outside the region")
            }
        }

        // Linkset hierarchy validation: no self-parenting, no dangling parents,
        // no parent cycles, no multi-level nesting (depth > 1), and <= 255 parts per root.
        val byId = pkg.scene.objects.filter { it.id.isNotBlank() }.associateBy { it.id }
        val partsByRoot = LinkedHashMap<String, Int>()
        for (o in pkg.scene.objects) {
            if (o.parentId.isEmpty()) continue
            if (o.parentId == o.id) {
                err("parent", "'${o.name}' (${o.id}) cannot be its own parent")
                continue
            }
            val directParent = byId[o.parentId]
            if (directParent == null) {
                err("parent", "'${o.name}' parent ${o.parentId} is not in the scene")
                continue
            }
            val visited = mutableSetOf(o.id)
            var cur: WorldObject? = directParent
            var depth = 1
            var cyclic = false
            var rootId = directParent.id
            while (cur != null && cur.parentId.isNotEmpty()) {
                if (!visited.add(cur.id)) {
                    cyclic = true
                    break
                }
                if (cur.parentId == cur.id) {
                    cyclic = true
                    break
                }
                val next = byId[cur.parentId]
                if (next == null) {
                    rootId = cur.id
                    break
                }
                if (next.id in visited) {
                    cyclic = true
                    break
                }
                depth++
                rootId = next.id
                cur = next
            }
            if (cyclic) {
                err("parent", "'${o.name}' (${o.id}) is part of a cyclic parent chain")
            } else {
                if (directParent.parentId.isNotEmpty()) {
                    err("parent", "'${o.name}' (${o.id}) has multi-level parent nesting (depth $depth); children must link directly to a root object")
                }
                partsByRoot[rootId] = (partsByRoot[rootId] ?: 1) + 1
            }
        }
        for ((rootId, totalParts) in partsByRoot) {
            if (totalParts > ViewerLimits.MAX_LINKED_PARTS) {
                err("linkset", "linkset rooted at $rootId has $totalParts parts, cap is ${ViewerLimits.MAX_LINKED_PARTS}")
            }
        }
    }

    const val ZERO_UUID = "00000000-0000-0000-0000-000000000000"
    private val UUID_RE = Regex("[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
}

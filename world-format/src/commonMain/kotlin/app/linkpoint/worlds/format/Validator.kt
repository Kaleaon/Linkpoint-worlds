package app.linkpoint.worlds.format

import kotlin.math.abs
import kotlin.math.sqrt

enum class Severity { ERROR, WARNING }

/**
 * Target device tiers with explicit package size budgets so the world picker
 * can surface honest readiness badges across flip-phone, phone, and desktop
 * shells (docs/WORLD-FORMAT.md).
 */
enum class PlatformTier(val label: String, val maxPackageBytes: Long) {
    FLIP_PHONE("Flip-phone", WorldValidator.FLIP_PHONE_PACKAGE_BUDGET_BYTES),
    PHONE("Phone", WorldValidator.PHONE_PACKAGE_BUDGET_BYTES),
    DESKTOP("Desktop", WorldValidator.DESKTOP_PACKAGE_BUDGET_BYTES),
}

enum class TierStatus(val label: String) {
    COMPATIBLE("Compatible"),
    COMPATIBLE_WITH_WARNINGS("Compatible with warnings"),
    OVER_BUDGET("Over size budget"),
    BLOCKED("Blocked by validation errors"),
}

data class PlatformTierStatus(
    val tier: PlatformTier,
    val status: TierStatus,
    val budgetBytes: Long,
    val packageBytes: Long,
    val summary: String,
) {
    val supported: Boolean
        get() = status == TierStatus.COMPATIBLE || status == TierStatus.COMPATIBLE_WITH_WARNINGS
}

enum class PlatformTierBadge(val label: String) {
    FLIP_PHONE_READY("Flip-phone ready"),
    PHONE_READY("Phone ready"),
    DESKTOP_ONLY("Desktop only"),
    EXCEEDS_DESKTOP("Exceeds desktop budget"),
    NEEDS_FIXES("Needs fixes"),
    UNKNOWN("Unchecked"),
}

data class PlatformTierSummary(
    val totalPackageBytes: Long,
    val tiers: List<PlatformTierStatus>,
    val badge: PlatformTierBadge,
) {
    fun statusFor(tier: PlatformTier): PlatformTierStatus =
        tiers.first { it.tier == tier }

    fun renderUserFacing(): String = buildString {
        append("Platform readiness: ${badge.label} (${formatBytes(totalPackageBytes)})")
        for (t in tiers) {
            append("\n  - ${t.tier.label}: ${t.status.label} - ${t.summary}")
        }
    }
}

data class ValidationIssue(
    val severity: Severity,
    val code: String,
    val message: String,
    val userMessage: String = message,
    val actionHint: String = "",
)

data class ValidationReport(
    val issues: List<ValidationIssue>,
    val tierSummary: PlatformTierSummary = WorldValidator.classifyTiers(0L, issues),
) {
    val errors: List<ValidationIssue> get() = issues.filter { it.severity == Severity.ERROR }
    val warnings: List<ValidationIssue> get() = issues.filter { it.severity == Severity.WARNING }
    val ok: Boolean get() = errors.isEmpty()

    /** Machine-friendly diagnostic output for CI logs and power users. */
    fun render(): String =
        if (issues.isEmpty()) "valid: no issues"
        else issues.joinToString("\n") { "${it.severity} ${it.code}: ${it.message}" }

    /** Plain-language summary with tier readiness and next steps for picker/import UI. */
    fun renderUserFacing(): String = buildString {
        append(tierSummary.renderUserFacing())
        if (issues.isEmpty()) {
            append("\nNo validation issues found.")
        } else {
            append("\nIssues (${errors.size} error(s), ${warnings.size} warning(s)):")
            for (issue in issues) {
                val label = if (issue.severity == Severity.ERROR) "Error" else "Warning"
                append("\n  - [$label] ${issue.userMessage}")
                if (issue.actionHint.isNotBlank()) {
                    append("\n    Next step: ${issue.actionHint}")
                }
            }
        }
    }

    /** Compact summary suitable for listing packages in the unified picker. */
    fun toSummary(): ValidationSummary {
        val headline = when {
            errors.isNotEmpty() -> "${errors.size} error(s) and ${warnings.size} warning(s) - ${tierSummary.badge.label}"
            warnings.isNotEmpty() -> "Ready with ${warnings.size} warning(s) - ${tierSummary.badge.label}"
            else -> "Valid - ${tierSummary.badge.label}"
        }
        val issueSummaries = issues.map { issue ->
            if (issue.actionHint.isNotBlank()) "${issue.userMessage} Next step: ${issue.actionHint}"
            else issue.userMessage
        }
        return ValidationSummary(
            ok = ok,
            errorCount = errors.size,
            warningCount = warnings.size,
            headline = headline,
            issues = issueSummaries,
        )
    }
}

internal fun formatBytes(bytes: Long): String {
    val mib = 1024L * 1024L
    val kib = 1024L
    return when {
        bytes >= mib -> "${bytes / mib} MiB"
        bytes >= kib -> "${bytes / kib} KiB"
        else -> "$bytes B"
    }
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
    /** Image texture dimensions (width to height) by package path, when known. */
    val textureDimensions: Map<String, Pair<Int, Int>> = emptyMap(),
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

    /** Per-platform package size budgets (docs/WORLD-FORMAT.md). */
    const val FLIP_PHONE_PACKAGE_BUDGET_BYTES = 16L * 1024 * 1024
    const val PHONE_PACKAGE_BUDGET_BYTES = 128L * 1024 * 1024
    const val DESKTOP_PACKAGE_BUDGET_BYTES = 512L * 1024 * 1024

    /** Backwards-compatible alias for the top-end desktop listing budget. */
    const val MAX_PACKAGE_BYTES_WARNING = DESKTOP_PACKAGE_BUDGET_BYTES

    fun classifyTiers(totalPackageBytes: Long, issues: List<ValidationIssue>): PlatformTierSummary {
        val errorCount = issues.count { it.severity == Severity.ERROR }
        val warningCount = issues.count { it.severity == Severity.WARNING }
        val statuses = PlatformTier.entries.map { tier ->
            val budget = tier.maxPackageBytes
            val budgetLabel = formatBytes(budget)
            val pkgLabel = formatBytes(totalPackageBytes)
            val overBudget = totalPackageBytes > budget
            val (status, summary) = when {
                errorCount > 0 && overBudget -> TierStatus.BLOCKED to
                    "Blocked by $errorCount validation error(s) and exceeds the $budgetLabel ${tier.label.lowercase()} budget ($pkgLabel)."
                errorCount > 0 -> TierStatus.BLOCKED to
                    "Blocked by $errorCount validation error(s); fix errors before launching."
                overBudget -> TierStatus.OVER_BUDGET to
                    "Package is $pkgLabel, over the $budgetLabel ${tier.label.lowercase()} budget."
                warningCount > 0 -> TierStatus.COMPATIBLE_WITH_WARNINGS to
                    "Fits the $budgetLabel ${tier.label.lowercase()} budget with $warningCount warning(s)."
                else -> TierStatus.COMPATIBLE to
                    "Ready for ${tier.label.lowercase()} (within the $budgetLabel budget)."
            }
            PlatformTierStatus(
                tier = tier,
                status = status,
                budgetBytes = budget,
                packageBytes = totalPackageBytes,
                summary = summary,
            )
        }
        val badge = when {
            errorCount > 0 -> PlatformTierBadge.NEEDS_FIXES
            statuses.first { it.tier == PlatformTier.FLIP_PHONE }.supported -> PlatformTierBadge.FLIP_PHONE_READY
            statuses.first { it.tier == PlatformTier.PHONE }.supported -> PlatformTierBadge.PHONE_READY
            statuses.first { it.tier == PlatformTier.DESKTOP }.supported -> PlatformTierBadge.DESKTOP_ONLY
            else -> PlatformTierBadge.EXCEEDS_DESKTOP
        }
        return PlatformTierSummary(totalPackageBytes, statuses, badge)
    }

    fun validate(pkg: PackageContents): ValidationReport {
        val issues = mutableListOf<ValidationIssue>()
        fun err(code: String, msg: String, userMsg: String, hint: String) {
            issues += ValidationIssue(Severity.ERROR, code, msg, userMsg, hint)
        }
        fun warn(code: String, msg: String, userMsg: String, hint: String) {
            issues += ValidationIssue(Severity.WARNING, code, msg, userMsg, hint)
        }
        val m = pkg.manifest

        if (m.format != 1) {
            err(
                "format",
                "unsupported format ${m.format} (this reader understands 1)",
                "This world uses format version ${m.format}, which this version of Linkpoint cannot read.",
                "Update Linkpoint or re-export the world in format version 1.",
            )
        }
        if (m.id.isBlank()) {
            err(
                "id",
                "manifest id is blank",
                "This world is missing its unique identifier.",
                "Add a unique UUID in the world.json id field.",
            )
        }
        if (m.title.isBlank()) {
            err(
                "title",
                "manifest title is blank",
                "This world does not have a title.",
                "Add a readable title in world.json so it appears clearly in the world picker.",
            )
        }
        if (m.license.isBlank()) {
            warn(
                "license",
                "no license declared; directory will show 'license unknown'",
                "No content license is listed for this world.",
                "Set a license such as CC-BY-4.0 in world.json so visitors know how the world can be shared.",
            )
        }
        if (!pkg.hasMapTile) {
            warn(
                "map",
                "no map.png tile; directory/picker will show a placeholder",
                "This world does not include a map preview image.",
                "Add a 256x256 or 512x512 map.png tile so the picker shows a preview instead of a placeholder.",
            )
        }

        when (m.kind) {
            WorldKind.CLASSIC -> validateClassic(pkg, ::err, ::warn)
            WorldKind.MANIFOLD -> validateManifold(pkg, ::err, ::warn)
        }

        // Asset reference integrity: every reference resolves in-package or
        // is declared external. Never silently dangling.
        val known = pkg.assetIds + m.externalAssets.toSet()
        val refs = mutableSetOf<String>()
        for (o in pkg.scene.objects) {
            refs += o.assetRefs
            refs += WorldObject.extractFieldAssetRefs(o.sculptTexture, o.soundId)
            if (o.textureEntry.isNotBlank()) {
                when (val decoded = TextureEntryDecoder.extractTextureIds(o.textureEntry)) {
                    is TextureEntryResult.Ok -> refs += decoded.textureIds
                    is TextureEntryResult.Invalid -> {
                        val label = o.name.ifBlank { o.id.ifBlank { "Unnamed object" } }
                        err(
                            "texture-entry",
                            "'${o.name}' has malformed TextureEntry: ${decoded.reason}",
                            "Object '$label' has a malformed or truncated texture entry.",
                            "Re-export the object's textures or repair its base64 TextureEntry payload in scene.json.",
                        )
                    }
                }
            }
        }
        m.classic?.environment?.takeIf { UUID_RE.matches(it) }?.let { refs += it }
        for (ref in refs.sorted()) {
            if (ref !in known) {
                err(
                    "asset-ref",
                    "asset $ref is referenced but neither in the package nor declared external",
                    "Referenced asset '$ref' is missing from this world package.",
                    "Bundle '$ref' inside assets/ or list it under externalAssets in world.json.",
                )
            }
        }

        val total = pkg.entrySizes.values.sum()
        if (total > DESKTOP_PACKAGE_BUDGET_BYTES) {
            warn(
                "size",
                "package is ${total / (1024 * 1024)} MiB; over the ${DESKTOP_PACKAGE_BUDGET_BYTES / (1024 * 1024)} MiB listing budget",
                "This world package is ${formatBytes(total)}, which exceeds the ${formatBytes(DESKTOP_PACKAGE_BUDGET_BYTES)} desktop budget.",
                "Compress large textures or meshes and remove unused assets to reduce the package size.",
            )
        }
        val tierSummary = classifyTiers(total, issues)
        return ValidationReport(issues, tierSummary)
    }

    private fun validateClassic(
        pkg: PackageContents,
        err: (String, String, String, String) -> Unit,
        warn: (String, String, String, String) -> Unit,
    ) {
        val m = pkg.manifest
        val c = m.classic ?: run {
            err(
                "classic",
                "kind=classic but no classic block",
                "This Classic world is missing its region settings.",
                "Add a classic section with regionSize and waterHeight to world.json.",
            )
            return
        }
        val (sx, sy) = c.regionSize
        if (sx <= 0 || sy <= 0) {
            err(
                "region-size",
                "regionSize must be positive, was ${c.regionSize}",
                "The region dimensions must be greater than zero.",
                "Set classic.regionSize to positive meter values such as [256, 256].",
            )
        }
        if (sx % 16 != 0 || sy % 16 != 0) {
            warn(
                "region-size",
                "regionSize ${c.regionSize} is not a multiple of 16 m (terrain patch size)",
                "The region size (${sx}x${sy} m) is not a multiple of 16 meters, which can cause terrain seam issues.",
                "Resize the region to multiples of 16 meters, such as 256x256 or 512x512.",
            )
        }
        if (c.waterHeight < -10.0 || c.waterHeight > 1000.0) {
            err(
                "water",
                "waterHeight ${c.waterHeight} is outside the sane range [-10, 1000]",
                "The water height (${c.waterHeight} m) is outside the supported range of -10 m to 1000 m.",
                "Set classic.waterHeight to a value between -10 and 1000 meters (20 m is standard).",
            )
        }
        val p = m.spawn.position
        if (p.size != 3 || p[0] !in 0.0..sx.toDouble() || p[1] !in 0.0..sy.toDouble()) {
            err(
                "spawn",
                "spawn $p is outside the ${sx}x$sy region (classic worlds are Z-up meters)",
                "The arrival point is outside the ${sx}x${sy} m region boundaries.",
                "Move spawn.position inside 0..$sx on X and 0..$sy on Y.",
            )
        } else if (p[2] < c.waterHeight) {
            warn(
                "spawn",
                "spawn z=${p[2]} is below waterHeight ${c.waterHeight}",
                "The arrival point is underwater (below the ${c.waterHeight} m water level).",
                "Raise spawn.position Z above ${c.waterHeight} m so visitors arrive on dry ground.",
            )
        }
        if (c.remoteGrid.isEmpty() && pkg.scene.objects.isEmpty() && pkg.terrainSamples == null) {
            warn(
                "empty",
                "classic world has no objects, no terrain and no remoteGrid pointer",
                "This Classic world has no objects, no terrain heightmap, and no live grid link.",
                "Add scene objects or terrain, or set classic.remoteGrid to point to a live grid.",
            )
        }
        pkg.terrainSamples?.let { samples ->
            val expected = sx * sy
            if (samples != expected) {
                err(
                    "terrain",
                    "heightmap has $samples samples, expected $expected for ${sx}x$sy (1 sample/m)",
                    "The terrain heightmap does not match the ${sx}x${sy} m region size.",
                    "Export terrain/heightmap.r32 with exactly $expected height samples (1 sample per meter).",
                )
            }
        }
        validateObjects(pkg, sx.toDouble(), sy.toDouble(), err, warn)
    }

    private fun validateManifold(
        pkg: PackageContents,
        err: (String, String, String, String) -> Unit,
        warn: (String, String, String, String) -> Unit,
    ) {
        val m = pkg.manifest
        val mf = m.manifold ?: run {
            err(
                "manifold",
                "kind=manifold but no manifold block",
                "This Manifold world is missing its planet generation settings.",
                "Add a manifold section with shape, seed, and radius to world.json.",
            )
            return
        }
        if (mf.radius <= 0.0) {
            err(
                "radius",
                "manifold radius must be positive, was ${mf.radius}",
                "The planet radius must be greater than zero.",
                "Set manifold.radius to a positive size in meters (for example, 64.0).",
            )
        }
        if (!WorldSeeds.isValid(mf.seed)) {
            err(
                "seed",
                "manifold seed '${mf.seed}' is not an unsigned 64-bit integer",
                "The world seed '${mf.seed}' is not a valid 64-bit unsigned whole number.",
                "Enter a whole number from ${WorldSeeds.MIN_SEED} to ${WorldSeeds.MAX_SEED} stored as text.",
            )
        }
        if (mf.genVersion < 1) {
            err(
                "gen-version",
                "genVersion must be >= 1, was ${mf.genVersion}",
                "The terrain generator version must be 1 or higher.",
                "Set manifold.genVersion to at least 1 in world.json.",
            )
        }
        if (mf.ownerKey.isBlank()) {
            warn(
                "owner",
                "no ownerKey; world cannot prove ownership for hosting/editing",
                "No owner key is recorded, so this world cannot verify host or editor permissions.",
                "Add your Ed25519 public key to manifold.ownerKey before sharing or hosting.",
            )
        }
        val p = m.spawn.position
        if (p.size == 3 && mf.radius > 0) {
            val d = sqrt(p[0] * p[0] + p[1] * p[1] + p[2] * p[2])
            if (d > mf.radius * 1.5) {
                warn(
                    "spawn",
                    "spawn is ${d.toInt()} m from center, well above the ${mf.radius} m surface",
                    "The arrival point starts far above the planet surface.",
                    "Move spawn.position closer to the ${mf.radius} m surface radius so visitors land near the ground.",
                )
            }
        }
    }

    private fun validateObjects(
        pkg: PackageContents,
        sx: Double,
        sy: Double,
        err: (String, String, String, String) -> Unit,
        warn: (String, String, String, String) -> Unit,
    ) {
        val seen = mutableSetOf<String>()
        for (o in pkg.scene.objects) {
            val label = o.name.ifBlank { o.id.ifBlank { "Unnamed object" } }
            if (o.id.isBlank()) {
                err(
                    "object-id",
                    "object '${o.name}' has a blank id",
                    "Object '$label' is missing its identifier.",
                    "Assign a unique ID to every object in scene.json.",
                )
            } else if (!seen.add(o.id)) {
                err(
                    "object-id",
                    "duplicate object id ${o.id} ('${o.name}')",
                    "Object '$label' shares its identifier with another object.",
                    "Give each object in scene.json a unique ID.",
                )
            }
            o.faces?.let {
                if (it > MAX_FACES_PER_OBJECT) {
                    err(
                        "faces",
                        "'${o.name}' has $it faces, viewer cap is $MAX_FACES_PER_OBJECT",
                        "Object '$label' has $it faces, which exceeds the $MAX_FACES_PER_OBJECT-face viewer limit.",
                        "Reduce the object to $MAX_FACES_PER_OBJECT faces or fewer, or split it into linked parts.",
                    )
                }
            }
            o.materials?.let {
                if (it > ViewerLimits.MAX_MATERIALS_PER_PART) {
                    err(
                        "materials",
                        "'${o.name}' has $it materials, cap is ${ViewerLimits.MAX_MATERIALS_PER_PART} per part",
                        "Object '$label' uses $it materials, which exceeds the limit of ${ViewerLimits.MAX_MATERIALS_PER_PART} materials per part.",
                        "Combine materials or split the mesh into linked parts with at most ${ViewerLimits.MAX_MATERIALS_PER_PART} materials each.",
                    )
                }
            }
            o.maxVerticesPerFace?.let {
                if (it > ViewerLimits.MAX_VERTICES_PER_FACE) {
                    err(
                        "vertices",
                        "'${o.name}' face has $it vertices, cap is ${ViewerLimits.MAX_VERTICES_PER_FACE}",
                        "A face on object '$label' has $it vertices, exceeding the ${ViewerLimits.MAX_VERTICES_PER_FACE}-vertex limit.",
                        "Decimate or split the mesh so no single face exceeds ${ViewerLimits.MAX_VERTICES_PER_FACE} vertices.",
                    )
                }
            }
            o.maxJointWeightsPerVertex?.let {
                if (it > ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX) {
                    err(
                        "joint-weights",
                        "'${o.name}' has $it joint weights/vertex, cap is ${ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX}",
                        "Object '$label' uses $it joint weights per vertex, exceeding the ${ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX}-weight limit.",
                        "Re-rig or normalize vertex weights so each vertex is influenced by at most ${ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX} joints.",
                    )
                }
            }
            if (o.scale.any { it <= 0.0 }) {
                err(
                    "scale",
                    "'${o.name}' has non-positive scale ${o.scale}",
                    "Object '$label' has a zero or negative size.",
                    "Set all three scale dimensions to positive values of at least ${ViewerLimits.MIN_PART_SIZE} m.",
                )
            }
            if (o.scale.any { it in 0.0..ViewerLimits.MIN_PART_SIZE }) {
                warn(
                    "scale",
                    "'${o.name}' scale ${o.scale} has a dimension at/below the ${ViewerLimits.MIN_PART_SIZE} m minimum part size",
                    "Object '$label' is extremely thin or small and may flicker or disappear.",
                    "Increase dimensions above ${ViewerLimits.MIN_PART_SIZE} m if the part should stay visible.",
                )
            }
            if (o.scale.any { it > ViewerLimits.MAX_MESH_EXTENT_OPENSIM }) {
                err(
                    "scale",
                    "'${o.name}' scale ${o.scale} exceeds even the ${ViewerLimits.MAX_MESH_EXTENT_OPENSIM} m OpenSim extent",
                    "Object '$label' is larger than the ${ViewerLimits.MAX_MESH_EXTENT_OPENSIM.toInt()}-meter maximum part size.",
                    "Scale the object down to ${ViewerLimits.MAX_MESH_EXTENT_OPENSIM.toInt()} m or less (or ${MAX_PRIM_SCALE.toInt()} m for Second Life), or split it into multiple parts.",
                )
            } else if (o.scale.any { it > MAX_PRIM_SCALE }) {
                warn(
                    "scale",
                    "'${o.name}' scale ${o.scale} exceeds the $MAX_PRIM_SCALE m SL extent (OpenSim allows ${ViewerLimits.MAX_MESH_EXTENT_OPENSIM} m)",
                    "Object '$label' is larger than Second Life's ${MAX_PRIM_SCALE.toInt()}-meter part limit (OpenSim allows up to ${ViewerLimits.MAX_MESH_EXTENT_OPENSIM.toInt()} m).",
                    "Keep parts at ${MAX_PRIM_SCALE.toInt()} m or smaller if you need Second Life size compatibility.",
                )
            }
            if (o.rotation.size == 4) {
                val n = sqrt(o.rotation.sumOf { it * it })
                if (abs(n - 1.0) > 0.01) {
                    err(
                        "rotation",
                        "'${o.name}' rotation quaternion is not normalized (|q|=$n)",
                        "Object '$label' has an invalid 3D rotation.",
                        "Re-export or normalize the object's rotation so it represents a valid orientation.",
                    )
                }
            }
            // Children are parent-relative; only roots are region-checked.
            if (o.parentId.isEmpty() && o.position.size == 3 &&
                (o.position[0] !in -64.0..(sx + 64.0) || o.position[1] !in -64.0..(sy + 64.0))
            ) {
                warn(
                    "position",
                    "'${o.name}' at ${o.position} is outside the region",
                    "Object '$label' is placed outside the region boundaries.",
                    "Move the object back inside the region area so visitors can reach and see it.",
                )
            }
        }
        // Linkset size: root + children must stay under 256 parts.
        val childCounts = pkg.scene.objects.filter { it.parentId.isNotEmpty() }.groupingBy { it.parentId }.eachCount()
        for ((rootId, kids) in childCounts) {
            if (kids + 1 > ViewerLimits.MAX_LINKED_PARTS) {
                err(
                    "linkset",
                    "linkset rooted at $rootId has ${kids + 1} parts, cap is ${ViewerLimits.MAX_LINKED_PARTS}",
                    "A linked object group has ${kids + 1} parts, exceeding the ${ViewerLimits.MAX_LINKED_PARTS}-part limit.",
                    "Split the linkset into smaller groups of ${ViewerLimits.MAX_LINKED_PARTS} parts or fewer.",
                )
            }
        }
        for ((path, size) in pkg.entrySizes) {
            if (path.startsWith("assets/") && size >= ViewerLimits.MAX_ASSET_BYTES) {
                err(
                    "asset-size",
                    "$path is $size bytes, asset cap is < ${ViewerLimits.MAX_ASSET_BYTES}",
                    "Asset '$path' (${formatBytes(size)}) exceeds the 50 MiB single-asset limit.",
                    "Compress or split '$path' so each file under assets/ stays below 50 MiB.",
                )
            }
        }
        for ((path, dims) in pkg.textureDimensions) {
            val (width, height) = dims
            if (width <= 0 || height <= 0) {
                err(
                    "texture-size",
                    "$path has non-positive texture dimensions ${width}x$height",
                    "Texture '$path' has invalid dimensions (${width}x$height px).",
                    "Replace '$path' with a valid image whose width and height are both greater than zero.",
                )
            } else if (width > ViewerLimits.MAX_TEXTURE_DIMENSION || height > ViewerLimits.MAX_TEXTURE_DIMENSION) {
                err(
                    "texture-size",
                    "$path is ${width}x$height px, texture cap is ${ViewerLimits.MAX_TEXTURE_DIMENSION} px",
                    "Texture '$path' (${width}x$height px) exceeds the ${ViewerLimits.MAX_TEXTURE_DIMENSION} px maximum texture dimension.",
                    "Resize '$path' to ${ViewerLimits.MAX_TEXTURE_DIMENSION}x${ViewerLimits.MAX_TEXTURE_DIMENSION} px or smaller.",
                )
            }
        }
        val ids = pkg.scene.objects.map { it.id }.toSet()
        for (o in pkg.scene.objects) {
            val label = o.name.ifBlank { o.id.ifBlank { "Unnamed object" } }
            if (o.parentId.isNotEmpty() && o.parentId !in ids) {
                err(
                    "parent",
                    "'${o.name}' parent ${o.parentId} is not in the scene",
                    "Object '$label' links to a parent object that is missing from the scene.",
                    "Include the parent object '${o.parentId}' in scene.json or clear parentId to unlink it.",
                )
            }
        }
    }

    const val ZERO_UUID = "00000000-0000-0000-0000-000000000000"
    /**
     * Built-in Second Life / OpenSim stock texture UUIDs that viewers resolve
     * natively without requiring an asset entry inside the package.
     */
    val BUILTIN_TEXTURE_UUIDS: Set<String> = setOf(
        "89556747-24cb-43ed-920b-47caed15465f", // default plywood
        "5748decc-f629-461c-9a36-a35a221fe21f", // blank (white)
        "8dcd4a48-2d37-4909-9f78-f7a9eb4ef903", // transparent
        "8b5fec65-8d8d-9dc5-cda8-8fdf2716e361", // media
        "c228d1cf-4b5d-4ba8-84f4-899a0796aa97", // default sculpt
        "38b86f85-2575-52a9-a531-23108d8da837", // default invisible
    )
    private val UUID_RE = Regex("[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
}

sealed class TextureEntryResult {
    data class Ok(val textureIds: List<String>) : TextureEntryResult()
    data class Invalid(val reason: String) : TextureEntryResult()
}

/**
 * Pure-Kotlin decoder for Second Life / OpenSim binary TextureEntry blobs
 * (base64-encoded). Reads the 16-byte default texture UUID followed by
 * per-face bitfield override UUIDs up to the 0x00 terminator byte.
 */
object TextureEntryDecoder {

    fun extractTextureIds(base64: String): TextureEntryResult {
        if (base64.isBlank()) return TextureEntryResult.Ok(emptyList())
        val bytes = decodeBase64(base64)
            ?: return TextureEntryResult.Invalid("invalid base64 encoding")
        if (bytes.size < 16) {
            return TextureEntryResult.Invalid("truncated default texture UUID (${bytes.size} bytes, need at least 16)")
        }

        val ids = LinkedHashSet<String>()
        fun addIfCustom(uuid: String) {
            if (uuid != WorldValidator.ZERO_UUID && uuid !in WorldValidator.BUILTIN_TEXTURE_UUIDS) {
                ids += uuid
            }
        }

        addIfCustom(formatUuid(bytes, 0))
        var pos = 16
        while (true) {
            if (pos >= bytes.size) {
                return TextureEntryResult.Invalid("truncated TextureEntry: missing 0x00 face-override terminator")
            }
            var faceBits = 0L
            var bitfieldBytes = 0
            while (true) {
                if (pos >= bytes.size) {
                    return TextureEntryResult.Invalid("truncated TextureEntry face bitfield at byte $pos")
                }
                val b = bytes[pos++].toInt() and 0xFF
                bitfieldBytes++
                if (bitfieldBytes > 8) {
                    return TextureEntryResult.Invalid("overlong TextureEntry face bitfield")
                }
                faceBits = (faceBits shl 7) or (b and 0x7F).toLong()
                if ((b and 0x80) == 0) break
            }
            if (faceBits == 0L) break
            if (pos + 16 > bytes.size) {
                return TextureEntryResult.Invalid("truncated override texture UUID at byte $pos")
            }
            addIfCustom(formatUuid(bytes, pos))
            pos += 16
        }
        return TextureEntryResult.Ok(ids.toList())
    }

    internal fun decodeBase64(input: String): ByteArray? {
        val clean = StringBuilder(input.length)
        for (ch in input) {
            if (ch != ' ' && ch != '\t' && ch != '\r' && ch != '\n') clean.append(ch)
        }
        val len = clean.length
        if (len == 0) return ByteArray(0)
        if (len % 4 != 0) return null

        val pad = when {
            clean[len - 1] == '=' && clean[len - 2] == '=' -> 2
            clean[len - 1] == '=' -> 1
            else -> 0
        }
        val out = ByteArray((len / 4) * 3 - pad)
        var outPos = 0
        var i = 0
        while (i < len) {
            val c0 = base64Value(clean[i])
            val c1 = base64Value(clean[i + 1])
            val isLast = i + 4 == len
            val ch2 = clean[i + 2]
            val ch3 = clean[i + 3]
            if (c0 < 0 || c1 < 0) return null

            val c2 = if (ch2 == '=') {
                if (!isLast || ch3 != '=') return null
                -1
            } else {
                base64Value(ch2).also { if (it < 0) return null }
            }
            val c3 = if (ch3 == '=') {
                if (!isLast) return null
                -1
            } else {
                base64Value(ch3).also { if (it < 0) return null }
            }

            out[outPos++] = ((c0 shl 2) or (c1 shr 4)).toByte()
            if (c2 >= 0) {
                out[outPos++] = (((c1 and 0x0F) shl 4) or (c2 shr 2)).toByte()
                if (c3 >= 0) {
                    out[outPos++] = (((c2 and 0x03) shl 6) or c3).toByte()
                }
            }
            i += 4
        }
        return out
    }

    private fun base64Value(c: Char): Int = when (c) {
        in 'A'..'Z' -> c.code - 'A'.code
        in 'a'..'z' -> c.code - 'a'.code + 26
        in '0'..'9' -> c.code - '0'.code + 52
        '+' -> 62
        '/' -> 63
        else -> -1
    }

    private val HEX = charArrayOf('0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f')

    private fun formatUuid(bytes: ByteArray, offset: Int): String {
        val chars = CharArray(36)
        var out = 0
        for (i in 0 until 16) {
            if (i == 4 || i == 6 || i == 8 || i == 10) chars[out++] = '-'
            val v = bytes[offset + i].toInt() and 0xFF
            chars[out++] = HEX[v ushr 4]
            chars[out++] = HEX[v and 0x0F]
        }
        return chars.concatToString()
    }
}

/**
 * Pure-Kotlin texture header reader for PNG, JPEG2000 (JP2 & J2C), and KTX2.
 * Returns null for non-image payloads (meshes, audio, unknown binary assets).
 */
object TextureHeaderReader {

    private val PNG_MAGIC = byteArrayOf(
        0x89.toByte(), 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A,
    )
    private val JP2_MAGIC = byteArrayOf(
        0x00, 0x00, 0x00, 0x0C, 0x6A, 0x50, 0x20, 0x20, 0x0D, 0x0A, 0x87.toByte(), 0x0A,
    )
    private val J2C_MAGIC = byteArrayOf(
        0xFF.toByte(), 0x4F, 0xFF.toByte(), 0x51,
    )
    private val KTX2_MAGIC = byteArrayOf(
        0xAB.toByte(), 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB.toByte(), 0x0D, 0x0A, 0x1A, 0x0A,
    )

    fun readDimensions(bytes: ByteArray): Pair<Int, Int>? = when {
        hasPrefix(bytes, PNG_MAGIC) -> readPng(bytes)
        hasPrefix(bytes, JP2_MAGIC) -> readJp2(bytes)
        hasPrefix(bytes, J2C_MAGIC) -> readJ2c(bytes, 0)
        hasPrefix(bytes, KTX2_MAGIC) -> readKtx2(bytes)
        else -> null
    }

    private fun readPng(bytes: ByteArray): Pair<Int, Int>? {
        if (bytes.size < 24) return null
        if (bytes[12] != 'I'.code.toByte() || bytes[13] != 'H'.code.toByte() ||
            bytes[14] != 'D'.code.toByte() || bytes[15] != 'R'.code.toByte()
        ) return null
        val w = clampDimension(u32Be(bytes, 16))
        val h = clampDimension(u32Be(bytes, 20))
        return w to h
    }

    private fun readJ2c(bytes: ByteArray, offset: Int): Pair<Int, Int>? {
        if (offset + 24 > bytes.size) return null
        if (bytes[offset] != 0xFF.toByte() || bytes[offset + 1] != 0x4F.toByte() ||
            bytes[offset + 2] != 0xFF.toByte() || bytes[offset + 3] != 0x51.toByte()
        ) return null
        val xSiz = u32Be(bytes, offset + 8)
        val ySiz = u32Be(bytes, offset + 12)
        val xOsiz = u32Be(bytes, offset + 16)
        val yOsiz = u32Be(bytes, offset + 20)
        val w = clampDimension(xSiz - xOsiz)
        val h = clampDimension(ySiz - yOsiz)
        return w to h
    }

    private fun readJp2(bytes: ByteArray): Pair<Int, Int>? {
        var pos = 0
        val end = bytes.size
        while (pos + 8 <= end) {
            val lBox = u32Be(bytes, pos)
            val headerSize: Int
            val boxEnd: Long
            when {
                lBox == 0L -> {
                    headerSize = 8
                    boxEnd = end.toLong()
                }
                lBox == 1L -> {
                    if (pos + 16 > end) return null
                    headerSize = 16
                    val xlBox = u64Be(bytes, pos + 8)
                    if (xlBox < 16L) return null
                    boxEnd = pos.toLong() + xlBox
                }
                lBox < 8L -> return null
                else -> {
                    headerSize = 8
                    boxEnd = pos.toLong() + lBox
                }
            }
            if (boxEnd > end.toLong() || boxEnd <= pos.toLong()) return null
            val payloadStart = pos + headerSize
            val payloadEnd = boxEnd.toInt()
            if (matchBoxType(bytes, pos + 4, 'j', 'p', '2', 'h')) {
                readJp2HeaderBox(bytes, payloadStart, payloadEnd)?.let { return it }
            } else if (matchBoxType(bytes, pos + 4, 'j', 'p', '2', 'c')) {
                readJ2c(bytes, payloadStart)?.let { return it }
            }
            pos = payloadEnd
        }
        return null
    }

    private fun readJp2HeaderBox(bytes: ByteArray, start: Int, end: Int): Pair<Int, Int>? {
        var pos = start
        while (pos + 8 <= end) {
            val lBox = u32Be(bytes, pos)
            val headerSize: Int
            val boxEnd: Long
            when {
                lBox == 0L -> {
                    headerSize = 8
                    boxEnd = end.toLong()
                }
                lBox == 1L -> {
                    if (pos + 16 > end) return null
                    headerSize = 16
                    val xlBox = u64Be(bytes, pos + 8)
                    if (xlBox < 16L) return null
                    boxEnd = pos.toLong() + xlBox
                }
                lBox < 8L -> return null
                else -> {
                    headerSize = 8
                    boxEnd = pos.toLong() + lBox
                }
            }
            if (boxEnd > end.toLong() || boxEnd <= pos.toLong()) return null
            val payloadStart = pos + headerSize
            val payloadEnd = boxEnd.toInt()
            if (matchBoxType(bytes, pos + 4, 'i', 'h', 'd', 'r')) {
                if (payloadStart + 8 > payloadEnd) return null
                // JP2 ihdr stores height first, then width (big-endian uint32).
                val h = clampDimension(u32Be(bytes, payloadStart))
                val w = clampDimension(u32Be(bytes, payloadStart + 4))
                return w to h
            }
            pos = payloadEnd
        }
        return null
    }

    private fun readKtx2(bytes: ByteArray): Pair<Int, Int>? {
        if (bytes.size < 28) return null
        val w = clampDimension(u32Le(bytes, 20))
        val h = clampDimension(u32Le(bytes, 24))
        return w to h
    }

    private fun hasPrefix(bytes: ByteArray, prefix: ByteArray): Boolean {
        if (bytes.size < prefix.size) return false
        for (i in prefix.indices) {
            if (bytes[i] != prefix[i]) return false
        }
        return true
    }

    private fun matchBoxType(bytes: ByteArray, offset: Int, c0: Char, c1: Char, c2: Char, c3: Char): Boolean =
        bytes[offset] == c0.code.toByte() &&
            bytes[offset + 1] == c1.code.toByte() &&
            bytes[offset + 2] == c2.code.toByte() &&
            bytes[offset + 3] == c3.code.toByte()

    private fun u32Be(bytes: ByteArray, offset: Int): Long =
        ((bytes[offset].toLong() and 0xFF) shl 24) or
            ((bytes[offset + 1].toLong() and 0xFF) shl 16) or
            ((bytes[offset + 2].toLong() and 0xFF) shl 8) or
            (bytes[offset + 3].toLong() and 0xFF)

    private fun u64Be(bytes: ByteArray, offset: Int): Long =
        (u32Be(bytes, offset) shl 32) or u32Be(bytes, offset + 4)

    private fun u32Le(bytes: ByteArray, offset: Int): Long =
        (bytes[offset].toLong() and 0xFF) or
            ((bytes[offset + 1].toLong() and 0xFF) shl 8) or
            ((bytes[offset + 2].toLong() and 0xFF) shl 16) or
            ((bytes[offset + 3].toLong() and 0xFF) shl 24)

    private fun clampDimension(raw: Long): Int = when {
        raw <= 0L -> 0
        raw > Int.MAX_VALUE.toLong() -> Int.MAX_VALUE
        else -> raw.toInt()
    }
}

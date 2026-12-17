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

data class UnverifiedCheck(val code: String, val reason: String)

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
    val unverifiedChecks: List<UnverifiedCheck> = emptyList(),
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
    /** Safe upper bound for 1-sample/m float32 heightmaps (< 2 GiB). */
    const val MAX_TERRAIN_SAMPLES = (Int.MAX_VALUE / 4).toLong()

    /** Per-platform package size budgets (docs/WORLD-FORMAT.md). */
    const val FLIP_PHONE_PACKAGE_BUDGET_BYTES = 16L * 1024 * 1024
    const val PHONE_PACKAGE_BUDGET_BYTES = 128L * 1024 * 1024
    const val DESKTOP_PACKAGE_BUDGET_BYTES = 512L * 1024 * 1024

    /** Backwards-compatible alias for the top-end desktop listing budget. */
    const val MAX_PACKAGE_BYTES_WARNING = DESKTOP_PACKAGE_BUDGET_BYTES

    fun classifyTiers(totalPackageBytes: Long, issues: List<ValidationIssue>): PlatformTierSummary {
        val errorCount = issues.count { it.severity == Severity.ERROR }
        val warningCount = issues.count { it.severity == Severity.WARNING && it.code != "unverified" }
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
        val unverified = mutableListOf<UnverifiedCheck>()
        fun err(code: String, msg: String, userMsg: String, hint: String) {
            issues += ValidationIssue(Severity.ERROR, code, msg, userMsg, hint)
        }
        fun warn(code: String, msg: String, userMsg: String, hint: String) {
            issues += ValidationIssue(Severity.WARNING, code, msg, userMsg, hint)
        }
        fun unverifiedCheck(code: String, reason: String, userMsg: String, hint: String) {
            unverified += UnverifiedCheck(code, reason)
            warn("unverified", "$code: $reason", userMsg, hint)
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

        val spawnPosValid = m.spawn.position.size == 3 && m.spawn.position.all { it.isFinite() }
        if (!spawnPosValid) {
            err(
                "spawn",
                "spawn.position must have 3 finite values, was ${m.spawn.position}",
                "The arrival position is invalid or incomplete.",
                "Set spawn.position to three finite numbers [x, y, z] in world.json.",
            )
        }
        val spawnLookAtValid = m.spawn.lookAt.size == 3 && m.spawn.lookAt.all { it.isFinite() }
        if (!spawnLookAtValid) {
            err(
                "spawn",
                "spawn.lookAt must have 3 finite values, was ${m.spawn.lookAt}",
                "The arrival look-at direction is invalid or incomplete.",
                "Set spawn.lookAt to three finite numbers [x, y, z] in world.json.",
            )
        }

        when (m.kind) {
            WorldKind.CLASSIC -> validateClassic(pkg, spawnPosValid, ::err, ::warn, ::unverifiedCheck)
            WorldKind.MANIFOLD -> validateManifold(pkg, spawnPosValid, ::err, ::warn)
        }

        // Asset reference integrity: every reference resolves in-package or
        // is declared external. Never silently dangling, including UUIDs inside TextureEntry blobs.
        val known = pkg.assetIds + m.externalAssets.toSet()
        val refs = mutableSetOf<String>()
        for (o in pkg.scene.objects) {
            val label = o.name.ifBlank { o.id.ifBlank { "Unnamed object" } }
            refs += o.assetRefs
            refs += WorldObject.extractFieldAssetRefs(o.sculptTexture, o.soundId)
            if (o.textureEntry.isNotEmpty()) {
                when (val decoded = TextureEntryDecoder.decode(o.textureEntry)) {
                    is TextureEntryDecodeResult.Decoded -> refs += decoded.allAssetIds
                    is TextureEntryDecodeResult.Malformed -> warn(
                        "texture-entry",
                        "'${o.name}' (${o.id}) textureEntry could not be decoded: ${decoded.reason}",
                        "Object '$label' has texture data that could not be decoded.",
                        "Re-export the object from OpenSim or verify its base64 textureEntry field in scene.json.",
                    )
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
        val total = pkg.entrySizes.values.sum()
        if (total > DESKTOP_PACKAGE_BUDGET_BYTES) {
            warn(
                "size",
                "package is ${total / (1024 * 1024)} MiB; over the ${DESKTOP_PACKAGE_BUDGET_BYTES / (1024 * 1024)} MiB listing budget",
                "This world package is ${formatBytes(total)}, which exceeds the ${formatBytes(DESKTOP_PACKAGE_BUDGET_BYTES)} desktop budget.",
                "Compress large textures or meshes and remove unused assets to reduce the package size.",
            )
        }
        // Binary-only viewer limits cannot be verified from metadata-only PackageContents.
        unverifiedCheck(
            "texture-bounds",
            "MAX_TEXTURE_DIMENSION (${ViewerLimits.MAX_TEXTURE_DIMENSION} px) not verified: PackageContents lacks decoded asset bytes",
            "Texture pixel dimensions were not checked during metadata-only validation.",
            "Keep textures at or below ${ViewerLimits.MAX_TEXTURE_DIMENSION}x${ViewerLimits.MAX_TEXTURE_DIMENSION} px or run binary asset inspection.",
        )
        unverifiedCheck(
            "llmesh-skin",
            "MAX_JOINT_WEIGHTS_PER_VERTEX (${ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX}) not verified: PackageContents lacks decoded asset bytes",
            "Rigged mesh skin weights were not checked during metadata-only validation.",
            "Limit rigged meshes to ${ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX} joint weights per vertex.",
        )
        unverifiedCheck(
            "llmesh-lods",
            "LLMesh LOD chains not verified: PackageContents lacks decoded asset bytes",
            "Mesh level-of-detail chains were not checked during metadata-only validation.",
            "Verify mesh LOD chains in the viewer or asset pipeline before publishing.",
        )
        unverifiedCheck(
            "filament-mat",
            "Filament material compatibility not verified: PackageContents lacks decoded asset bytes",
            "Filament material compatibility was not checked during metadata-only validation.",
            "Test material appearance in the Linkpoint viewer before publishing.",
        )
        if (m.kind == WorldKind.CLASSIC) {
            unverifiedCheck(
                "environment",
                "EEP environment preset existence not verified: PackageContents lacks decoded environment assets",
                "EEP environment preset assets were not verified during metadata-only validation.",
                "Confirm the referenced environment preset exists and loads in the viewer.",
            )
        }

        val tierSummary = classifyTiers(total, issues)
        return ValidationReport(issues, tierSummary, unverified)
    }

    private fun validateClassic(
        pkg: PackageContents,
        spawnPosValid: Boolean,
        err: (String, String, String, String) -> Unit,
        warn: (String, String, String, String) -> Unit,
        unverifiedCheck: (String, String, String, String) -> Unit,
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
        if (c.regionSize.size != 2) {
            err(
                "region-size",
                "regionSize must have 2 elements, was ${c.regionSize}",
                "The region dimensions must specify both width and depth.",
                "Set classic.regionSize to two positive meter values such as [256, 256].",
            )
            return
        }
        val (sx, sy) = c.regionSize
        val regionSizeValid = sx > 0 && sy > 0
        if (!regionSizeValid) {
            err(
                "region-size",
                "regionSize must be positive, was ${c.regionSize}",
                "The region dimensions must be greater than zero.",
                "Set classic.regionSize to positive meter values such as [256, 256].",
            )
        } else {
            if (sx % 16 != 0 || sy % 16 != 0) {
                warn(
                    "region-size",
                    "regionSize ${c.regionSize} is not a multiple of 16 m (terrain patch size)",
                    "The region size (${sx}x${sy} m) is not a multiple of 16 meters, which can cause terrain seam issues.",
                    "Resize the region to multiples of 16 meters, such as 256x256 or 512x512.",
                )
            }
            val expected = sx.toLong() * sy.toLong()
            if (expected > MAX_TERRAIN_SAMPLES) {
                err(
                    "region-size",
                    "regionSize ${c.regionSize} exceeds max terrain sample cap of $MAX_TERRAIN_SAMPLES",
                    "The region size (${sx}x${sy} m) exceeds the maximum supported terrain heightmap size.",
                    "Reduce classic.regionSize so width * depth does not exceed $MAX_TERRAIN_SAMPLES samples.",
                )
            }
        }
        if (!c.waterHeight.isFinite() || c.waterHeight < -10.0 || c.waterHeight > 1000.0) {
            err(
                "water",
                "waterHeight ${c.waterHeight} must be finite and within [-10, 1000]",
                "The water height (${c.waterHeight} m) is outside the supported range of -10 m to 1000 m.",
                "Set classic.waterHeight to a finite value between -10 and 1000 meters (20 m is standard).",
            )
        }
        if (spawnPosValid) {
            val p = m.spawn.position
            if (regionSizeValid && (p[0] !in 0.0..sx.toDouble() || p[1] !in 0.0..sy.toDouble())) {
                err(
                    "spawn",
                    "spawn $p is outside the ${sx}x$sy region (classic worlds are Z-up meters)",
                    "The arrival point is outside the ${sx}x${sy} m region boundaries.",
                    "Move spawn.position inside 0..$sx on X and 0..$sy on Y.",
                )
            } else if (c.waterHeight.isFinite() && p[2] < c.waterHeight) {
                warn(
                    "spawn",
                    "spawn z=${p[2]} is below waterHeight ${c.waterHeight}",
                    "The arrival point is underwater (below the ${c.waterHeight} m water level).",
                    "Raise spawn.position Z above ${c.waterHeight} m so visitors arrive on dry ground.",
                )
            }
        }
        if (c.remoteGrid.isEmpty() && pkg.scene.objects.isEmpty() && pkg.terrainSamples == null) {
            warn(
                "empty",
                "classic world has no objects, no terrain and no remoteGrid pointer",
                "This Classic world has no objects, no terrain heightmap, and no live grid link.",
                "Add scene objects or terrain, or set classic.remoteGrid to point to a live grid.",
            )
        }
        if (regionSizeValid) {
            pkg.terrainSamples?.let { samples ->
                val expected = sx.toLong() * sy.toLong()
                if (samples.toLong() != expected) {
                    err(
                        "terrain",
                        "heightmap has $samples samples, expected $expected for ${sx}x$sy (1 sample/m)",
                        "The terrain heightmap does not match the ${sx}x${sy} m region size.",
                        "Export terrain/heightmap.r32 with exactly $expected height samples (1 sample per meter).",
                    )
                }
            }
        }
        validateObjects(pkg, sx.toDouble(), sy.toDouble(), err, warn, unverifiedCheck)
    }

    private fun validateManifold(
        pkg: PackageContents,
        spawnPosValid: Boolean,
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
        if (!mf.radius.isFinite() || mf.radius <= 0.0) {
            err(
                "radius",
                "manifold radius must be finite and positive, was ${mf.radius}",
                "The planet radius must be a finite number greater than zero.",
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
        if (spawnPosValid && mf.radius.isFinite() && mf.radius > 0.0) {
            val p = m.spawn.position
            val d = sqrt(p[0] * p[0] + p[1] * p[1] + p[2] * p[2])
            if (d.isFinite() && d > mf.radius * 1.5) {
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
        unverifiedCheck: (String, String, String, String) -> Unit,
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

            val nonPrimitive = PrimGeometry.isNonPrimitive(o)
            if (o.faces != null) {
                if (o.faces > MAX_FACES_PER_OBJECT) {
                    err(
                        "faces",
                        "'${o.name}' has ${o.faces} faces, viewer cap is $MAX_FACES_PER_OBJECT",
                        "Object '$label' has ${o.faces} faces, which exceeds the $MAX_FACES_PER_OBJECT-face viewer limit.",
                        "Reduce the object to $MAX_FACES_PER_OBJECT faces or fewer, or split it into linked parts.",
                    )
                }
            } else if (nonPrimitive) {
                unverifiedCheck(
                    "faces",
                    "face count is null on non-primitive object '${o.name}' (${o.id}); viewer cap is $MAX_FACES_PER_OBJECT",
                    "Face count for non-primitive object '$label' is not recorded in metadata.",
                    "Populate faces in scene.json or inspect the mesh asset to ensure it stays within $MAX_FACES_PER_OBJECT faces.",
                )
            }
            if (o.materials != null) {
                if (o.materials > ViewerLimits.MAX_MATERIALS_PER_PART) {
                    err(
                        "materials",
                        "'${o.name}' has ${o.materials} materials, cap is ${ViewerLimits.MAX_MATERIALS_PER_PART} per part",
                        "Object '$label' uses ${o.materials} materials, which exceeds the limit of ${ViewerLimits.MAX_MATERIALS_PER_PART} materials per part.",
                        "Combine materials or split the mesh into linked parts with at most ${ViewerLimits.MAX_MATERIALS_PER_PART} materials each.",
                    )
                }
            } else if (nonPrimitive) {
                unverifiedCheck(
                    "materials",
                    "material count is null on non-primitive object '${o.name}' (${o.id}); cap is ${ViewerLimits.MAX_MATERIALS_PER_PART}",
                    "Material count for non-primitive object '$label' is not recorded in metadata.",
                    "Populate materials in scene.json or inspect the mesh asset to ensure it uses at most ${ViewerLimits.MAX_MATERIALS_PER_PART} materials.",
                )
            }
            if (o.maxVerticesPerFace != null) {
                if (o.maxVerticesPerFace > ViewerLimits.MAX_VERTICES_PER_FACE) {
                    err(
                        "vertices",
                        "'${o.name}' face has ${o.maxVerticesPerFace} vertices, cap is ${ViewerLimits.MAX_VERTICES_PER_FACE}",
                        "A face on object '$label' has ${o.maxVerticesPerFace} vertices, exceeding the ${ViewerLimits.MAX_VERTICES_PER_FACE}-vertex limit.",
                        "Decimate or split the mesh so no single face exceeds ${ViewerLimits.MAX_VERTICES_PER_FACE} vertices.",
                    )
                }
            } else if (nonPrimitive) {
                unverifiedCheck(
                    "vertices",
                    "maxVerticesPerFace is null on non-primitive object '${o.name}' (${o.id}); cap is ${ViewerLimits.MAX_VERTICES_PER_FACE}",
                    "Vertex count per face for non-primitive object '$label' is not recorded in metadata.",
                    "Populate maxVerticesPerFace in scene.json or inspect the mesh asset to ensure no face exceeds ${ViewerLimits.MAX_VERTICES_PER_FACE} vertices.",
                )
            }
            if (o.scale.size != 3 || o.scale.any { !it.isFinite() || it <= 0.0 }) {
                err(
                    "scale",
                    "'${o.name}' scale must have 3 finite positive values, was ${o.scale}",
                    "Object '$label' has an invalid, zero, or negative size.",
                    "Set all three scale dimensions to finite positive values of at least ${ViewerLimits.MIN_PART_SIZE} m.",
                )
            } else {
                if (o.scale.any { it <= ViewerLimits.MIN_PART_SIZE }) {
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
            }
            if (o.rotation.size != 4 || o.rotation.any { !it.isFinite() }) {
                err(
                    "rotation",
                    "'${o.name}' rotation must have 4 finite values, was ${o.rotation}",
                    "Object '$label' has an invalid 3D rotation.",
                    "Re-export or set the object's rotation to four finite quaternion components [x, y, z, w].",
                )
            } else {
                val n = sqrt(o.rotation.sumOf { it * it })
                if (!n.isFinite() || abs(n - 1.0) > 0.01) {
                    err(
                        "rotation",
                        "'${o.name}' rotation quaternion is not normalized (|q|=$n)",
                        "Object '$label' has an invalid 3D rotation.",
                        "Re-export or normalize the object's rotation so it represents a valid orientation.",
                    )
                }
            }

            if (o.position.size != 3 || o.position.any { !it.isFinite() }) {
                err(
                    "position",
                    "'${o.name}' position must have 3 finite values, was ${o.position}",
                    "Object '$label' has an invalid 3D position.",
                    "Set the object's position to three finite coordinates [x, y, z] in scene.json.",
                )
            } else if (o.parentId.isEmpty() && sx > 0.0 && sy > 0.0 &&
                (o.position[0] !in -64.0..(sx + 64.0) || o.position[1] !in -64.0..(sy + 64.0))
            ) {
                // Children are parent-relative; only roots are region-checked.
                warn(
                    "position",
                    "'${o.name}' at ${o.position} is outside the region",
                    "Object '$label' is placed outside the region boundaries.",
                    "Move the object back inside the region area so visitors can reach and see it.",
                )
            }
        }

        // Linkset hierarchy validation: no self-parenting, no dangling parents,
        // no parent cycles, no multi-level nesting (depth > 1), and <= 255 parts per root.
        val byId = pkg.scene.objects.filter { it.id.isNotBlank() }.associateBy { it.id }
        val partsByRoot = LinkedHashMap<String, Int>()
        for (o in pkg.scene.objects) {
            if (o.parentId.isEmpty()) continue
            val label = o.name.ifBlank { o.id.ifBlank { "Unnamed object" } }
            if (o.parentId == o.id) {
                err(
                    "parent",
                    "'${o.name}' (${o.id}) cannot be its own parent",
                    "Object '$label' is linked to itself as its own parent.",
                    "Clear parentId on '$label' or point it to a different root object.",
                )
                continue
            }
            val directParent = byId[o.parentId]
            if (directParent == null) {
                err(
                    "parent",
                    "'${o.name}' parent ${o.parentId} is not in the scene",
                    "Object '$label' links to a parent object that is missing from the scene.",
                    "Include the parent object '${o.parentId}' in scene.json or clear parentId to unlink it.",
                )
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
                err(
                    "parent",
                    "'${o.name}' (${o.id}) is part of a cyclic parent chain",
                    "Object '$label' is part of a circular parent linkset.",
                    "Break the parent loop in scene.json so every child links directly to a root object.",
                )
            } else {
                if (directParent.parentId.isNotEmpty()) {
                    err(
                        "parent",
                        "'${o.name}' (${o.id}) has multi-level parent nesting (depth $depth); children must link directly to a root object",
                        "Object '$label' is nested more than one level deep in a linkset.",
                        "Link '$label' directly to the root object '$rootId' instead of another child part.",
                    )
                }
                partsByRoot[rootId] = (partsByRoot[rootId] ?: 1) + 1
            }
        }
        for ((rootId, totalParts) in partsByRoot) {
            if (totalParts > ViewerLimits.MAX_LINKED_PARTS) {
                err(
                    "linkset",
                    "linkset rooted at $rootId has $totalParts parts, cap is ${ViewerLimits.MAX_LINKED_PARTS}",
                    "A linked object group has $totalParts parts, exceeding the ${ViewerLimits.MAX_LINKED_PARTS}-part limit.",
                    "Split the linkset into smaller groups of ${ViewerLimits.MAX_LINKED_PARTS} parts or fewer.",
                )
            }
        }
    }

    const val ZERO_UUID = "00000000-0000-0000-0000-000000000000"
    private val UUID_RE = Regex("[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
}

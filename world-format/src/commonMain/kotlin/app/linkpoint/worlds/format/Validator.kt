package app.linkpoint.worlds.format

import kotlin.math.abs
import kotlin.math.sqrt

enum class Severity { ERROR, WARNING }

/**
 * Target device tiers with explicit package size budgets so the world picker
 * can surface honest readiness badges across flip-phone, phone, and desktop
 * shells (docs/WORLD-FORMAT.md).
 */
enum class PlatformTier(
    val label: String,
    val maxPackageBytes: Long,
) {
    FLIP_PHONE("Flip-phone", WorldValidator.FLIP_PHONE_PACKAGE_BUDGET_BYTES),
    PHONE("Phone", WorldValidator.PHONE_PACKAGE_BUDGET_BYTES),
    DESKTOP("Desktop", WorldValidator.DESKTOP_PACKAGE_BUDGET_BYTES),
}

data class UnverifiedCheck(
    val code: String,
    val reason: String,
    val userMessage: String = reason,
    val actionHint: String = "",
)

enum class TierStatus(
    val label: String,
) {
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

enum class PlatformTierBadge(
    val label: String,
) {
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
    fun statusFor(tier: PlatformTier): PlatformTierStatus = tiers.first { it.tier == tier }

    fun renderUserFacing(): String =
        buildString {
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
        if (issues.isEmpty()) {
            "valid: no issues"
        } else {
            issues.joinToString("\n") { "${it.severity} ${it.code}: ${it.message}" }
        }

    /** Plain-language summary with tier readiness and next steps for picker/import UI. */
    fun renderUserFacing(): String =
        buildString {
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
            if (unverifiedChecks.isNotEmpty()) {
                append("\nNot verified (${unverifiedChecks.size} check(s)):")
                for (check in unverifiedChecks) {
                    append("\n  - ${check.userMessage}")
                    if (check.actionHint.isNotBlank()) {
                        append("\n    Note: ${check.actionHint}")
                    }
                }
            }
        }

    /** Compact summary suitable for listing packages in the unified picker. */
    fun toSummary(): ValidationSummary {
        val headline =
            when {
                errors.isNotEmpty() -> "${errors.size} error(s) and ${warnings.size} warning(s) - ${tierSummary.badge.label}"
                warnings.isNotEmpty() -> "Ready with ${warnings.size} warning(s) - ${tierSummary.badge.label}"
                else -> "Valid - ${tierSummary.badge.label}"
            }
        val issueSummaries =
            issues.map { issue ->
                if (issue.actionHint.isNotBlank()) {
                    "${issue.userMessage} Next step: ${issue.actionHint}"
                } else {
                    issue.userMessage
                }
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
    /** Whether texture asset headers were inspected (e.g. via [TextureHeaderReader]). */
    val textureHeadersInspected: Boolean = false,
)

/**
 * Viewer/grid limits for the glTF->llMesh/PBR transcoder and validator
 * (Joe's federated blueprint, Dec 11, 2026). Conversion notes that live
 * with the transcoder, not the validator: glTF V-axis inversion vs
 * Blinn-Phong, OpenGL Y+ normal maps, linear alpha.
 */
object ViewerLimits {
    const val MAX_MESH_EXTENT_SL = 64.0 // m, Second Life profile
    const val MAX_MESH_EXTENT_OPENSIM = 256.0 // m, OpenSim profile
    const val MIN_PART_SIZE = 0.01 // m
    const val MAX_VERTICES_PER_FACE = 65_534
    const val MAX_MATERIALS_PER_PART = 8
    const val MAX_LINKED_PARTS = 255 // < 256
    const val MAX_ASSET_BYTES = 52_428_800L // < 50 MiB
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

    fun classifyTiers(
        totalPackageBytes: Long,
        issues: List<ValidationIssue>,
    ): PlatformTierSummary {
        val errorCount = issues.count { it.severity == Severity.ERROR }
        val warningCount = issues.count { it.severity == Severity.WARNING }
        val statuses =
            PlatformTier.entries.map { tier ->
                val budget = tier.maxPackageBytes
                val budgetLabel = formatBytes(budget)
                val pkgLabel = formatBytes(totalPackageBytes)
                val overBudget = totalPackageBytes > budget
                val (status, summary) =
                    when {
                        errorCount > 0 && overBudget -> {
                            TierStatus.BLOCKED to
                                "Blocked by $errorCount validation error(s) and exceeds the $budgetLabel ${tier.label.lowercase()} budget ($pkgLabel)."
                        }

                        errorCount > 0 -> {
                            TierStatus.BLOCKED to
                                "Blocked by $errorCount validation error(s); fix errors before launching."
                        }

                        overBudget -> {
                            TierStatus.OVER_BUDGET to
                                "Package is $pkgLabel, over the $budgetLabel ${tier.label.lowercase()} budget."
                        }

                        warningCount > 0 -> {
                            TierStatus.COMPATIBLE_WITH_WARNINGS to
                                "Fits the $budgetLabel ${tier.label.lowercase()} budget with $warningCount warning(s)."
                        }

                        else -> {
                            TierStatus.COMPATIBLE to
                                "Ready for ${tier.label.lowercase()} (within the $budgetLabel budget)."
                        }
                    }
                PlatformTierStatus(
                    tier = tier,
                    status = status,
                    budgetBytes = budget,
                    packageBytes = totalPackageBytes,
                    summary = summary,
                )
            }
        val badge =
            when {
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

        fun err(
            code: String,
            msg: String,
            userMsg: String,
            hint: String,
        ) {
            issues += ValidationIssue(Severity.ERROR, code, msg, userMsg, hint)
        }

        fun warn(
            code: String,
            msg: String,
            userMsg: String,
            hint: String,
        ) {
            issues += ValidationIssue(Severity.WARNING, code, msg, userMsg, hint)
        }

        fun unverifiedCheck(
            code: String,
            reason: String,
            userMsg: String,
            hint: String,
        ) {
            unverified += UnverifiedCheck(code, reason, userMsg, hint)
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
        when {
            m.rawMaturity != null -> {
                err(
                    "maturity",
                    "unrecognized maturity rating '${m.rawMaturity}' (expected G, M, or A)",
                    "This world has an unrecognized maturity rating ('${m.rawMaturity}').",
                    "Set maturity in world.json to G (General), M (Moderate), or A (Adult).",
                )
            }

            m.maturity == null -> {
                warn(
                    "maturity",
                    "no maturity rating declared; directory will show 'unrated'",
                    "No maturity rating is listed for this world, so directories will treat it as unrated.",
                    "Set maturity in world.json to G (General), M (Moderate), or A (Adult).",
                )
            }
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
        m.procedural?.let { validateProcedural(it, ::err, ::warn) }

        // Per-asset byte limit and texture dimension limits apply to both Classic and Manifold worlds.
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
        // Asset reference integrity: every reference resolves in-package or
        // is declared external. Never silently dangling, including UUIDs inside TextureEntry blobs.
        val known = pkg.assetIds + m.externalAssets.toSet()
        val refs = mutableSetOf<String>()
        for (o in pkg.scene.objects) {
            val label = o.name.ifBlank { o.id.ifBlank { "Unnamed object" } }
            refs += o.assetRefs
            refs += WorldObject.extractFieldAssetRefs(o.sculptTexture, o.soundId)
            for (item in o.taskInventory) {
                if (item.assetId.isNotEmpty() && item.assetId != ZERO_UUID) refs += item.assetId
            }
            if (o.textureEntry.isNotBlank()) {
                when (val decoded = TextureEntryDecoder.decode(o.textureEntry)) {
                    is TextureEntryDecodeResult.Decoded -> {
                        refs += decoded.allAssetIds
                    }

                    is TextureEntryDecodeResult.Malformed -> {
                        err(
                            "texture-entry",
                            "'${o.name}' (${o.id}) has malformed TextureEntry: ${decoded.reason}",
                            "Object '$label' has a malformed or truncated texture entry.",
                            "Re-export the object's textures or repair its base64 TextureEntry payload in scene.json.",
                        )
                    }
                }
            }
        }
        m.classic
            ?.environment
            ?.takeIf { UUID_RE.matches(it) && it != ZERO_UUID }
            ?.let { refs += it }
        m.classic?.terrainTextures?.textures?.forEach { tex ->
            if (tex.isNotEmpty() && tex != ZERO_UUID) refs += tex
        }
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
        for (path in pkg.entrySizes.keys.sorted()) {
            try {
                validateArchiveEntryPath(path)
            } catch (e: IllegalArgumentException) {
                err(
                    "entry-path",
                    e.message ?: "unsafe package entry path: $path",
                    "Package entry '$path' uses an unsafe file path.",
                    "Use relative forward-slash paths inside the package without '..', leading slashes, drive prefixes, or control characters.",
                )
            }
        }
        if (total > DESKTOP_PACKAGE_BUDGET_BYTES) {
            warn(
                "size",
                "package is ${total / (1024 * 1024)} MiB; over the ${DESKTOP_PACKAGE_BUDGET_BYTES / (1024 * 1024)} MiB listing budget",
                "This world package is ${formatBytes(
                    total,
                )}, which exceeds the ${formatBytes(DESKTOP_PACKAGE_BUDGET_BYTES)} desktop budget.",
                "Compress large textures or meshes and remove unused assets to reduce the package size.",
            )
        }
        // Binary-only viewer limits cannot be verified from metadata-only PackageContents.
        if (!pkg.textureHeadersInspected && pkg.textureDimensions.isEmpty()) {
            unverifiedCheck(
                "texture-bounds",
                "MAX_TEXTURE_DIMENSION (${ViewerLimits.MAX_TEXTURE_DIMENSION} px) not verified: PackageContents lacks decoded asset bytes",
                "Texture pixel dimensions were not checked during metadata-only validation.",
                "Keep textures at or below ${ViewerLimits.MAX_TEXTURE_DIMENSION}x${ViewerLimits.MAX_TEXTURE_DIMENSION} px or run binary asset inspection.",
            )
        }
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
        val c =
            m.classic ?: run {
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
                    "The region size (${sx}x$sy m) is not a multiple of 16 meters, which can cause terrain seam issues.",
                    "Resize the region to multiples of 16 meters, such as 256x256 or 512x512.",
                )
            }
            val expected = sx.toLong() * sy.toLong()
            if (expected > MAX_TERRAIN_SAMPLES) {
                err(
                    "region-size",
                    "regionSize ${c.regionSize} exceeds max terrain sample cap of $MAX_TERRAIN_SAMPLES",
                    "The region size (${sx}x$sy m) exceeds the maximum supported terrain heightmap size.",
                    "Reduce classic.regionSize so width * height stays within $MAX_TERRAIN_SAMPLES samples.",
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
                    "The arrival point is outside the ${sx}x$sy m region boundaries.",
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
        val hasProceduralOutputs = m.procedural?.outputs?.hasAny() == true
        if (c.remoteGrid.isEmpty() && pkg.scene.objects.isEmpty() && pkg.terrainSamples == null && !hasProceduralOutputs) {
            warn(
                "empty",
                "classic world has no objects, no terrain, no procedural outputs, and no remoteGrid pointer",
                "This Classic world has no objects, no terrain heightmap, no procedural outputs, and no live grid link.",
                "Add scene objects, terrain, or procedural outputs, or set classic.remoteGrid to point to a live grid.",
            )
        }
        if (regionSizeValid) {
            pkg.terrainSamples?.let { samples ->
                val expected = sx.toLong() * sy.toLong()
                if (samples.toLong() != expected) {
                    err(
                        "terrain",
                        "heightmap has $samples samples, expected $expected for ${sx}x$sy (1 sample/m)",
                        "The terrain heightmap does not match the ${sx}x$sy m region size.",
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
        val mf =
            m.manifold ?: run {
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
        val byId =
            pkg.scene.objects
                .filter { it.id.isNotBlank() }
                .associateBy { it.id }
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

    private fun validateProcedural(
        spec: ProceduralSpec,
        err: (String, String, String, String) -> Unit,
        warn: (String, String, String, String) -> Unit,
    ) {
        if (spec.version != ProceduralLimits.CURRENT_VERSION) {
            err(
                "procedural-version",
                "unsupported procedural.version ${spec.version} (expected ${ProceduralLimits.CURRENT_VERSION})",
                "This world uses procedural generator schema version ${spec.version}, which is not supported.",
                "Set procedural.version to ${ProceduralLimits.CURRENT_VERSION} in world.json.",
            )
        }
        if (!WorldSeeds.isValid(spec.seed)) {
            err(
                "procedural-seed",
                "procedural.seed '${spec.seed}' is not an unsigned 64-bit decimal integer",
                "The procedural generator seed '${spec.seed}' is not a valid 64-bit unsigned whole number.",
                "Set procedural.seed to a decimal integer string from ${WorldSeeds.MIN_SEED} to ${WorldSeeds.MAX_SEED}.",
            )
        }

        spec.budgets?.let { b ->
            fun checkBudget(
                name: String,
                value: Int?,
                cap: Int,
            ) {
                if (value == null) return
                if (value <= 0 || value > cap) {
                    err(
                        "procedural-budget",
                        "procedural.budgets.$name ($value) must be within 1..$cap",
                        "Procedural budget '$name' ($value) is outside the supported safety range (1..$cap).",
                        "Set procedural.budgets.$name to a positive integer at most $cap.",
                    )
                }
            }
            checkBudget("maxVertices", b.maxVertices, ProceduralLimits.MAX_VERTICES)
            checkBudget("maxTextureResolution", b.maxTextureResolution, ProceduralLimits.MAX_TEXTURE_RESOLUTION)
            checkBudget("maxInstances", b.maxInstances, ProceduralLimits.MAX_INSTANCES)
            checkBudget("maxOperators", b.maxOperators, ProceduralLimits.MAX_OPERATORS)
            if (b.maxOperators != null && b.maxOperators > 0 && spec.operators.size > b.maxOperators) {
                err(
                    "procedural-budget",
                    "procedural.operators has ${spec.operators.size} nodes, exceeding declared budgets.maxOperators (${b.maxOperators})",
                    "The procedural graph has ${spec.operators.size} operators, exceeding its declared budget of ${b.maxOperators}.",
                    "Reduce the operator count or raise procedural.budgets.maxOperators (up to ${ProceduralLimits.MAX_OPERATORS}).",
                )
            }
        }

        val declaredMaxOperators = spec.budgets?.maxOperators
        if (declaredMaxOperators == null && spec.operators.size > ProceduralLimits.DEFAULT_MAX_OPERATORS) {
            err(
                "procedural-budget",
                "procedural.operators has ${spec.operators.size} nodes, exceeding default maxOperators (${ProceduralLimits.DEFAULT_MAX_OPERATORS})",
                "The procedural graph has ${spec.operators.size} operators, exceeding the default budget of ${ProceduralLimits.DEFAULT_MAX_OPERATORS}.",
                "Reduce the operator count to ${ProceduralLimits.DEFAULT_MAX_OPERATORS} or fewer, or set procedural.budgets.maxOperators explicitly (up to ${ProceduralLimits.MAX_OPERATORS}).",
            )
        }

        val effectiveMaxTextureResolution = (spec.budgets?.maxTextureResolution
            ?: ProceduralLimits.DEFAULT_MAX_TEXTURE_RESOLUTION)
            .coerceIn(1, ProceduralLimits.MAX_TEXTURE_RESOLUTION)

        if (spec.operators.size > ProceduralLimits.MAX_OPERATORS) {
            err(
                "procedural-operators",
                "procedural.operators has ${spec.operators.size} nodes, hard cap is ${ProceduralLimits.MAX_OPERATORS}",
                "The procedural graph has ${spec.operators.size} operators, exceeding the ${ProceduralLimits.MAX_OPERATORS}-operator limit.",
                "Simplify the procedural recipe to ${ProceduralLimits.MAX_OPERATORS} operators or fewer.",
            )
        }

        val operatorsById = LinkedHashMap<String, ProceduralOperator>()
        for ((index, op) in spec.operators.withIndex()) {
            val label = op.id.ifBlank { "operators[$index]" }
            if (!PROCEDURAL_ID_RE.matches(op.id)) {
                err(
                    "procedural-id",
                    "procedural operator[$index] id '${op.id}' must match ${PROCEDURAL_ID_RE.pattern} (1..${ProceduralLimits.MAX_ID_LENGTH} chars)",
                    "Procedural operator at index $index has an invalid identifier '${op.id}'.",
                    "Use a unique ASCII identifier starting with a letter or digit (letters, digits, '_', '-') up to ${ProceduralLimits.MAX_ID_LENGTH} characters.",
                )
            } else if (operatorsById.containsKey(op.id)) {
                err(
                    "procedural-id",
                    "duplicate procedural operator id '${op.id}'",
                    "Procedural operator '${op.id}' shares its identifier with another node.",
                    "Assign a unique id to every node in procedural.operators.",
                )
            } else {
                operatorsById[op.id] = op
            }

            val supportedForKind = ProceduralOperatorRegistry.opsForKind(op.kind).joinToString(", ") { "'$it'" }
            val registered = ProceduralOperatorRegistry.findByOp(op.op)
            if (!PROCEDURAL_OP_RE.matches(op.op)) {
                err(
                    "procedural-op",
                    "procedural operator '$label' has invalid op name '${op.op}' (must match ${PROCEDURAL_OP_RE.pattern})",
                    "Procedural operator '$label' has an invalid operation name '${op.op}'.",
                    "Set op to one of the supported '${op.kind.jsonName()}' operators: $supportedForKind.",
                )
            } else if (registered == null) {
                err(
                    "procedural-op",
                    "procedural operator '$label' uses unsupported op '${op.op}' for kind '${op.kind.jsonName()}'",
                    "Procedural operator '$label' uses '${op.op}', which is not implemented in worlds-core.",
                    "Replace '${op.op}' with a supported '${op.kind.jsonName()}' operator ($supportedForKind).",
                )
            } else if (registered.kind != op.kind) {
                err(
                    "procedural-op",
                    "procedural operator '$label' uses op '${op.op}' (kind '${registered.kind.jsonName()}') on node declared as kind '${op.kind.jsonName()}'",
                    "Procedural operator '$label' pairs '${op.op}' with kind '${op.kind.jsonName()}', but '${op.op}' is a '${registered.kind.jsonName()}' operator.",
                    "Change '$label' kind to '${registered.kind.jsonName()}' or choose a supported '${op.kind.jsonName()}' operator ($supportedForKind).",
                )
            }

            if (op.inputs.size > ProceduralLimits.MAX_INPUTS_PER_OPERATOR) {
                err(
                    "procedural-input",
                    "procedural operator '$label' has ${op.inputs.size} inputs, cap is ${ProceduralLimits.MAX_INPUTS_PER_OPERATOR}",
                    "Procedural operator '$label' declares too many inputs (${op.inputs.size} > ${ProceduralLimits.MAX_INPUTS_PER_OPERATOR}).",
                    "Reduce the number of upstream inputs on '$label' to ${ProceduralLimits.MAX_INPUTS_PER_OPERATOR} or fewer.",
                )
            }

            if (op.params.size > ProceduralLimits.MAX_PARAMS_PER_OPERATOR) {
                err(
                    "procedural-param",
                    "procedural operator '$label' has ${op.params.size} params, cap is ${ProceduralLimits.MAX_PARAMS_PER_OPERATOR}",
                    "Procedural operator '$label' declares too many parameters (${op.params.size} > ${ProceduralLimits.MAX_PARAMS_PER_OPERATOR}).",
                    "Keep parameters per operator at or below ${ProceduralLimits.MAX_PARAMS_PER_OPERATOR}.",
                )
            }

            for ((paramKey, paramVal) in op.params) {
                if (!PROCEDURAL_PARAM_KEY_RE.matches(paramKey)) {
                    err(
                        "procedural-param",
                        "procedural operator '$label' has invalid param key '$paramKey'",
                        "Procedural operator '$label' has an invalid parameter name '$paramKey'.",
                        "Use non-blank ASCII parameter names starting with a letter or '_' (up to ${ProceduralLimits.MAX_ID_LENGTH} chars).",
                    )
                }
                when (paramVal) {
                    is ProceduralParam.Num -> {
                        if (!paramVal.value.isFinite()) {
                            err(
                                "procedural-param",
                                "procedural operator '$label' param '$paramKey' must be finite, was ${paramVal.value}",
                                "Procedural operator '$label' parameter '$paramKey' is not a finite number.",
                                "Replace NaN or Infinity with a finite numeric value.",
                            )
                        }
                    }

                    is ProceduralParam.Vec -> {
                        if (paramVal.values.isEmpty() || paramVal.values.size > ProceduralLimits.MAX_VEC_LENGTH) {
                            err(
                                "procedural-param",
                                "procedural operator '$label' vector param '$paramKey' length ${paramVal.values.size} must be within 1..${ProceduralLimits.MAX_VEC_LENGTH}",
                                "Procedural operator '$label' vector parameter '$paramKey' has an invalid length (${paramVal.values.size}).",
                                "Provide between 1 and ${ProceduralLimits.MAX_VEC_LENGTH} finite numbers for '$paramKey'.",
                            )
                        } else if (paramVal.values.any { !it.isFinite() }) {
                            err(
                                "procedural-param",
                                "procedural operator '$label' vector param '$paramKey' contains non-finite value ${paramVal.values}",
                                "Procedural operator '$label' vector parameter '$paramKey' contains NaN or Infinity.",
                                "Use only finite numbers in vector parameter '$paramKey'.",
                            )
                        }
                    }

                    is ProceduralParam.Str -> {
                        if (paramVal.value.length > ProceduralLimits.MAX_STRING_PARAM_LENGTH) {
                            err(
                                "procedural-param",
                                "procedural operator '$label' string param '$paramKey' length ${paramVal.value.length} exceeds cap ${ProceduralLimits.MAX_STRING_PARAM_LENGTH}",
                                "Procedural operator '$label' string parameter '$paramKey' is too long.",
                                "Shorten '$paramKey' to at most ${ProceduralLimits.MAX_STRING_PARAM_LENGTH} characters.",
                            )
                        } else if (paramVal.value.any { it.isISOControl() }) {
                            err(
                                "procedural-param",
                                "procedural operator '$label' string param '$paramKey' contains control characters",
                                "Procedural operator '$label' string parameter '$paramKey' contains disallowed control characters.",
                                "Remove control characters from '$paramKey'.",
                            )
                        }
                    }

                    is ProceduralParam.Bool -> {
                        Unit
                    }
                }
            }

            // Runtime parameter caps matching worlds-core/src/procedural.rs and docs/procedural-operator-registry.json.
            if (registered != null && registered.kind == op.kind) {
                when (op.op) {
                    "fbm_heightfield", "ridged_multifractal" -> {
                        op.params["resolution"]?.let { rawRes ->
                            when (rawRes) {
                                is ProceduralParam.Num -> if (rawRes.value.isFinite()) {
                                    val res = kotlin.math.round(rawRes.value).toLong()
                                    if (rawRes.value < 0.0 || res < ProceduralLimits.MIN_TERRAIN_RESOLUTION || res > ProceduralLimits.MAX_TERRAIN_RESOLUTION) {
                                        err(
                                            "procedural-param",
                                            "procedural operator '$label' (${op.op}) param 'resolution' (${rawRes.value}) must be within ${ProceduralLimits.MIN_TERRAIN_RESOLUTION}..${ProceduralLimits.MAX_TERRAIN_RESOLUTION}",
                                            "Terrain operator '$label' requests resolution ${rawRes.value}, outside the supported ${ProceduralLimits.MIN_TERRAIN_RESOLUTION}..${ProceduralLimits.MAX_TERRAIN_RESOLUTION} range.",
                                            "Set params.resolution on '$label' to an integer between ${ProceduralLimits.MIN_TERRAIN_RESOLUTION} and ${ProceduralLimits.MAX_TERRAIN_RESOLUTION}.",
                                        )
                                    }
                                }
                                else -> err(
                                    "procedural-param",
                                    "procedural operator '$label' (${op.op}) param 'resolution' must be a number",
                                    "Terrain operator '$label' has a non-numeric 'resolution' parameter.",
                                    "Set params.resolution on '$label' to an integer between ${ProceduralLimits.MIN_TERRAIN_RESOLUTION} and ${ProceduralLimits.MAX_TERRAIN_RESOLUTION}.",
                                )
                            }
                        }
                    }
                    "hydraulic_erosion" -> {
                        op.params["iterations"]?.let { rawIter ->
                            when (rawIter) {
                                is ProceduralParam.Num -> if (rawIter.value.isFinite()) {
                                    val iter = kotlin.math.round(rawIter.value).toLong()
                                    if (rawIter.value < 0.0 || iter > ProceduralLimits.MAX_EROSION_ITERATIONS) {
                                        err(
                                            "procedural-param",
                                            "procedural operator '$label' (hydraulic_erosion) param 'iterations' (${rawIter.value}) must be within 0..${ProceduralLimits.MAX_EROSION_ITERATIONS}",
                                            "Hydraulic erosion operator '$label' requests ${rawIter.value} iterations, exceeding the ${ProceduralLimits.MAX_EROSION_ITERATIONS} limit.",
                                            "Set params.iterations on '$label' to a non-negative integer at most ${ProceduralLimits.MAX_EROSION_ITERATIONS}.",
                                        )
                                    }
                                }
                                else -> err(
                                    "procedural-param",
                                    "procedural operator '$label' (hydraulic_erosion) param 'iterations' must be a number",
                                    "Hydraulic erosion operator '$label' has a non-numeric 'iterations' parameter.",
                                    "Set params.iterations on '$label' to a non-negative integer at most ${ProceduralLimits.MAX_EROSION_ITERATIONS}.",
                                )
                            }
                        }
                    }
                    "cellular_stone", "weathered_timber", "brushed_metal" -> {
                        op.params["resolution"]?.let { rawRes ->
                            when (rawRes) {
                                is ProceduralParam.Num -> if (rawRes.value.isFinite()) {
                                    val res = kotlin.math.round(rawRes.value).toLong()
                                    if (rawRes.value < 0.0 || res < 1 || res > effectiveMaxTextureResolution) {
                                        err(
                                            "procedural-param",
                                            "procedural operator '$label' (${op.op}) param 'resolution' (${rawRes.value}) must be within 1..$effectiveMaxTextureResolution",
                                            "Material operator '$label' requests texture resolution ${rawRes.value}, outside the effective budget 1..$effectiveMaxTextureResolution.",
                                            "Set params.resolution on '$label' to an integer between 1 and $effectiveMaxTextureResolution, or raise procedural.budgets.maxTextureResolution (up to ${ProceduralLimits.MAX_TEXTURE_RESOLUTION}).",
                                        )
                                    }
                                }
                                else -> err(
                                    "procedural-param",
                                    "procedural operator '$label' (${op.op}) param 'resolution' must be a number",
                                    "Material operator '$label' has a non-numeric 'resolution' parameter.",
                                    "Set params.resolution on '$label' to an integer between 1 and $effectiveMaxTextureResolution.",
                                )
                            }
                        }
                    }
                }
            }
        }

        // Input reference integrity, upstream input kinds, and self-cycle checks.
        for ((index, op) in spec.operators.withIndex()) {
            val label = op.id.ifBlank { "operators[$index]" }
            for (inputId in op.inputs) {
                when {
                    inputId.isBlank() -> {
                        err(
                            "procedural-input",
                            "procedural operator '$label' has a blank input reference",
                            "Procedural operator '$label' has an empty input reference.",
                            "Reference a declared operator id in procedural.operators.",
                        )
                    }

                    op.id.isNotBlank() && inputId == op.id -> {
                        err(
                            "procedural-cycle",
                            "procedural operator '${op.id}' references itself as an input",
                            "Procedural operator '${op.id}' depends on itself.",
                            "Remove the self-reference so procedural.operators forms an acyclic DAG.",
                        )
                    }

                    inputId !in operatorsById -> {
                        err(
                            "procedural-input",
                            "procedural operator '$label' references unknown input '$inputId'",
                            "Procedural operator '$label' references missing input node '$inputId'.",
                            "Declare operator '$inputId' in procedural.operators or fix the input reference.",
                        )
                    }
                }
            }

            val registered = ProceduralOperatorRegistry.find(op.kind, op.op)
            if (registered != null) {
                if (registered.requiredInputKinds.isNotEmpty()) {
                    val expectedKind = registered.requiredInputKinds.first()
                    val firstInputId = op.inputs.firstOrNull()
                    if (firstInputId == null) {
                        err(
                            "procedural-input",
                            "procedural operator '$label' (${op.op}) requires an upstream '${expectedKind.jsonName()}' input",
                            "Operator '$label' (${op.op}) cannot run without an upstream '${expectedKind.jsonName()}' input.",
                            "Add a declared '${expectedKind.jsonName()}' operator id as the first entry in inputs for '$label'.",
                        )
                    } else {
                        val upstream = operatorsById[firstInputId]
                        if (upstream != null && upstream.kind != expectedKind) {
                            err(
                                "procedural-input",
                                "procedural operator '$label' (${op.op}) input '$firstInputId' has kind '${upstream.kind.jsonName()}' (expected '${expectedKind.jsonName()}')",
                                "Operator '$label' (${op.op}) expects a '${expectedKind.jsonName()}' input first, but '$firstInputId' has kind '${upstream.kind.jsonName()}'.",
                                "Point the first input of '$label' to a declared '${expectedKind.jsonName()}' operator id.",
                            )
                        }
                    }
                } else if (op.op == "ridged_multifractal" && op.inputs.isNotEmpty()) {
                    val firstInputId = op.inputs.first()
                    val upstream = operatorsById[firstInputId]
                    if (upstream != null && upstream.kind != ProceduralOperatorKind.TERRAIN) {
                        err(
                            "procedural-input",
                            "procedural operator '$label' (ridged_multifractal) input '$firstInputId' has kind '${upstream.kind.jsonName()}' (expected 'terrain')",
                            "Operator '$label' (ridged_multifractal) only accepts an upstream 'terrain' input, not '${upstream.kind.jsonName()}'.",
                            "Point the first input of '$label' to a 'terrain' operator id or leave inputs empty.",
                        )
                    }
                }
            }
        }

        // Acyclic DAG verification via 3-color DFS (0 = unvisited, 1 = visiting, 2 = visited).
        val color = HashMap<String, Int>(operatorsById.size)
        val reportedCycleNodes = HashSet<String>()
        val stack = ArrayList<String>()

        fun dfs(nodeId: String) {
            color[nodeId] = 1
            stack.add(nodeId)
            val op = operatorsById[nodeId]
            if (op != null) {
                for (dep in op.inputs) {
                    if (dep == nodeId || dep !in operatorsById) continue
                    when (color[dep] ?: 0) {
                        0 -> {
                            dfs(dep)
                        }

                        1 -> {
                            if (reportedCycleNodes.add(dep)) {
                                val startIdx = stack.indexOf(dep)
                                val cyclePath = (stack.subList(startIdx, stack.size) + dep).joinToString(" -> ")
                                err(
                                    "procedural-cycle",
                                    "procedural operator graph contains a cycle: $cyclePath",
                                    "The procedural generator graph contains a circular dependency ($cyclePath).",
                                    "Break the cycle so procedural.operators forms a directed acyclic graph (DAG).",
                                )
                            }
                        }
                    }
                }
            }
            stack.removeAt(stack.lastIndex)
            color[nodeId] = 2
        }
        for (id in operatorsById.keys) {
            if ((color[id] ?: 0) == 0) dfs(id)
        }

        // Output slot bindings and kind compatibility.
        val outputs = spec.outputs
        outputs.terrainHeightmap?.let { nodeId ->
            val target = operatorsById[nodeId]
            when {
                target == null -> {
                    err(
                        "procedural-output",
                        "procedural.outputs.terrainHeightmap references unknown operator '$nodeId'",
                        "Procedural terrain heightmap output references missing operator '$nodeId'.",
                        "Point procedural.outputs.terrainHeightmap to a declared 'terrain' operator id.",
                    )
                }

                target.kind != ProceduralOperatorKind.TERRAIN -> {
                    err(
                        "procedural-output",
                        "procedural.outputs.terrainHeightmap references operator '$nodeId' of kind '${target.kind.jsonName()}' (expected 'terrain')",
                        "Procedural terrain heightmap output must reference a 'terrain' operator, not '${target.kind.jsonName()}'.",
                        "Bind procedural.outputs.terrainHeightmap to a node with kind 'terrain'.",
                    )
                }
            }
        }

        if (outputs.architectureMeshes.size > ProceduralLimits.MAX_OUTPUT_MESHES) {
            err(
                "procedural-output",
                "procedural.outputs.architectureMeshes has ${outputs.architectureMeshes.size} entries, cap is ${ProceduralLimits.MAX_OUTPUT_MESHES}",
                "Too many procedural architecture mesh outputs (${outputs.architectureMeshes.size} > ${ProceduralLimits.MAX_OUTPUT_MESHES}).",
                "Reduce procedural.outputs.architectureMeshes to at most ${ProceduralLimits.MAX_OUTPUT_MESHES} entries.",
            )
        }
        val seenMeshOutputs = HashSet<String>()
        for (nodeId in outputs.architectureMeshes) {
            if (!seenMeshOutputs.add(nodeId)) {
                err(
                    "procedural-output",
                    "duplicate operator '$nodeId' in procedural.outputs.architectureMeshes",
                    "Procedural architecture mesh output '$nodeId' is listed more than once.",
                    "List each architecture output node id at most once in procedural.outputs.architectureMeshes.",
                )
                continue
            }
            val target = operatorsById[nodeId]
            when {
                target == null -> {
                    err(
                        "procedural-output",
                        "procedural.outputs.architectureMeshes references unknown operator '$nodeId'",
                        "Procedural architecture output references missing operator '$nodeId'.",
                        "Point each entry in procedural.outputs.architectureMeshes to a declared 'architecture' operator id.",
                    )
                }

                target.kind != ProceduralOperatorKind.ARCHITECTURE -> {
                    err(
                        "procedural-output",
                        "procedural.outputs.architectureMeshes references operator '$nodeId' of kind '${target.kind.jsonName()}' (expected 'architecture')",
                        "Procedural architecture output '$nodeId' must have kind 'architecture', not '${target.kind.jsonName()}'.",
                        "Bind procedural.outputs.architectureMeshes entries only to 'architecture' operators.",
                    )
                }
            }
        }

        if (outputs.materials.size > ProceduralLimits.MAX_OUTPUT_MATERIALS) {
            err(
                "procedural-output",
                "procedural.outputs.materials has ${outputs.materials.size} entries, cap is ${ProceduralLimits.MAX_OUTPUT_MATERIALS}",
                "Too many procedural material outputs (${outputs.materials.size} > ${ProceduralLimits.MAX_OUTPUT_MATERIALS}).",
                "Reduce procedural.outputs.materials to at most ${ProceduralLimits.MAX_OUTPUT_MATERIALS} entries.",
            )
        }
        for ((slot, nodeId) in outputs.materials) {
            if (!PROCEDURAL_ID_RE.matches(slot)) {
                err(
                    "procedural-output",
                    "procedural.outputs.materials slot '$slot' must match ${PROCEDURAL_ID_RE.pattern}",
                    "Procedural material output slot '$slot' has an invalid name.",
                    "Use an ASCII identifier starting with a letter or digit for material slot names.",
                )
            }
            val target = operatorsById[nodeId]
            when {
                target == null -> {
                    err(
                        "procedural-output",
                        "procedural.outputs.materials['$slot'] references unknown operator '$nodeId'",
                        "Procedural material slot '$slot' references missing operator '$nodeId'.",
                        "Point procedural.outputs.materials['$slot'] to a declared 'material' operator id.",
                    )
                }

                target.kind != ProceduralOperatorKind.MATERIAL -> {
                    err(
                        "procedural-output",
                        "procedural.outputs.materials['$slot'] references operator '$nodeId' of kind '${target.kind.jsonName()}' (expected 'material')",
                        "Procedural material slot '$slot' must reference a 'material' operator, not '${target.kind.jsonName()}'.",
                        "Bind procedural.outputs.materials['$slot'] to a node with kind 'material'.",
                    )
                }
            }
        }

        if (spec.operators.isNotEmpty() && !outputs.hasAny()) {
            warn(
                "procedural-outputs",
                "procedural block declares ${spec.operators.size} operator(s) but no outputs",
                "This world defines procedural operators without binding any terrain, architecture, or material outputs.",
                "Wire at least one operator id in procedural.outputs or remove the unused procedural block.",
            )
        }
    }

    const val ZERO_UUID = "00000000-0000-0000-0000-000000000000"

    /**
     * Built-in Second Life / OpenSim stock texture UUIDs that viewers resolve
     * natively without requiring an asset entry inside the package.
     */
    val BUILTIN_TEXTURE_UUIDS: Set<String> =
        setOf(
            "89556747-24cb-43ed-920b-47caed15465f", // default plywood
            "5748decc-f629-461c-9a36-a35a221fe21f", // blank (white)
            "8dcd4a48-2d37-4909-9f78-f7a9eb4ef903", // transparent
            "8b5fec65-8d8d-9dc5-cda8-8fdf2716e361", // media
            "c228d1cf-4b5d-4ba8-84f4-899a0796aa97", // default sculpt
            "38b86f85-2575-52a9-a531-23108d8da837", // default invisible
        )
    private val UUID_RE = Regex("[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
    private val PROCEDURAL_ID_RE = Regex("[a-zA-Z0-9][a-zA-Z0-9_-]{0,${ProceduralLimits.MAX_ID_LENGTH - 1}}")
    private val PROCEDURAL_OP_RE = Regex("[a-z][a-z0-9_.-]{0,${ProceduralLimits.MAX_ID_LENGTH - 1}}")
    private val PROCEDURAL_PARAM_KEY_RE = Regex("[a-zA-Z_][a-zA-Z0-9_.-]{0,${ProceduralLimits.MAX_ID_LENGTH - 1}}")
}

/**
 * Normalizes `\` to `/` and validates that an archive/package entry path is a
 * safe relative path (non-blank, no colons / Windows drive prefixes, no ISO
 * control characters including NUL, no leading or trailing `/`, and no empty,
 * `.`, or `..` segments).
 */
internal fun validateArchiveEntryPath(path: String): String {
    val normalized = path.replace('\\', '/')
    val segments = normalized.split('/')
    val valid =
        normalized.isNotBlank() &&
            !normalized.startsWith("/") &&
            !normalized.endsWith("/") &&
            ':' !in normalized &&
            normalized.none { it.isISOControl() } &&
            segments.none { it.isEmpty() || it == "." || it == ".." }
    require(valid) { "unsafe package entry path: $path" }
    return normalized
}

/**
 * Pure-Kotlin texture header reader for PNG, JPEG2000 (JP2 & J2C), and KTX2.
 * Returns null for non-image payloads (meshes, audio, unknown binary assets).
 */
object TextureHeaderReader {
    private val PNG_MAGIC =
        byteArrayOf(
            0x89.toByte(),
            0x50,
            0x4E,
            0x47,
            0x0D,
            0x0A,
            0x1A,
            0x0A,
        )
    private val JP2_MAGIC =
        byteArrayOf(
            0x00,
            0x00,
            0x00,
            0x0C,
            0x6A,
            0x50,
            0x20,
            0x20,
            0x0D,
            0x0A,
            0x87.toByte(),
            0x0A,
        )
    private val J2C_MAGIC =
        byteArrayOf(
            0xFF.toByte(),
            0x4F,
            0xFF.toByte(),
            0x51,
        )
    private val KTX2_MAGIC =
        byteArrayOf(
            0xAB.toByte(),
            0x4B,
            0x54,
            0x58,
            0x20,
            0x32,
            0x30,
            0xBB.toByte(),
            0x0D,
            0x0A,
            0x1A,
            0x0A,
        )

    internal const val MAGIC_PEEK_BYTES: Int = 12

    fun readDimensions(bytes: ByteArray): Pair<Int, Int>? =
        when {
            hasPrefix(bytes, bytes.size, PNG_MAGIC) -> readPng(bytes)
            hasPrefix(bytes, bytes.size, JP2_MAGIC) -> readJp2(bytes)
            hasPrefix(bytes, bytes.size, J2C_MAGIC) -> readJ2c(bytes, 0)
            hasPrefix(bytes, bytes.size, KTX2_MAGIC) -> readKtx2(bytes)
            else -> null
        }

    /**
     * Returns the maximum number of header bytes needed to parse dimensions
     * given the first [length] bytes of an asset, or 0 if the prefix does not
     * match any supported texture format.
     */
    internal fun headerBytesNeeded(
        prefix: ByteArray,
        length: Int,
        maxBytes: Int,
    ): Int =
        when {
            hasPrefix(prefix, length, PNG_MAGIC) -> minOf(24, maxBytes)
            hasPrefix(prefix, length, J2C_MAGIC) -> minOf(24, maxBytes)
            hasPrefix(prefix, length, KTX2_MAGIC) -> minOf(28, maxBytes)
            hasPrefix(prefix, length, JP2_MAGIC) -> maxBytes
            else -> 0
        }

    private fun readPng(bytes: ByteArray): Pair<Int, Int>? {
        if (bytes.size < 24) return null
        if (bytes[12] != 'I'.code.toByte() || bytes[13] != 'H'.code.toByte() ||
            bytes[14] != 'D'.code.toByte() || bytes[15] != 'R'.code.toByte()
        ) {
            return null
        }
        val w = clampDimension(u32Be(bytes, 16))
        val h = clampDimension(u32Be(bytes, 20))
        return w to h
    }

    private fun readJ2c(
        bytes: ByteArray,
        offset: Int,
    ): Pair<Int, Int>? {
        if (offset + 24 > bytes.size) return null
        if (bytes[offset] != 0xFF.toByte() || bytes[offset + 1] != 0x4F.toByte() ||
            bytes[offset + 2] != 0xFF.toByte() || bytes[offset + 3] != 0x51.toByte()
        ) {
            return null
        }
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

                lBox < 8L -> {
                    return null
                }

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

    private fun readJp2HeaderBox(
        bytes: ByteArray,
        start: Int,
        end: Int,
    ): Pair<Int, Int>? {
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

                lBox < 8L -> {
                    return null
                }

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

    private fun hasPrefix(
        bytes: ByteArray,
        length: Int,
        prefix: ByteArray,
    ): Boolean {
        if (length < prefix.size || bytes.size < prefix.size) return false
        for (i in prefix.indices) {
            if (bytes[i] != prefix[i]) return false
        }
        return true
    }

    private fun matchBoxType(
        bytes: ByteArray,
        offset: Int,
        c0: Char,
        c1: Char,
        c2: Char,
        c3: Char,
    ): Boolean =
        bytes[offset] == c0.code.toByte() &&
            bytes[offset + 1] == c1.code.toByte() &&
            bytes[offset + 2] == c2.code.toByte() &&
            bytes[offset + 3] == c3.code.toByte()

    private fun u32Be(
        bytes: ByteArray,
        offset: Int,
    ): Long =
        ((bytes[offset].toLong() and 0xFF) shl 24) or
            ((bytes[offset + 1].toLong() and 0xFF) shl 16) or
            ((bytes[offset + 2].toLong() and 0xFF) shl 8) or
            (bytes[offset + 3].toLong() and 0xFF)

    private fun u64Be(
        bytes: ByteArray,
        offset: Int,
    ): Long = (u32Be(bytes, offset) shl 32) or u32Be(bytes, offset + 4)

    private fun u32Le(
        bytes: ByteArray,
        offset: Int,
    ): Long =
        (bytes[offset].toLong() and 0xFF) or
            ((bytes[offset + 1].toLong() and 0xFF) shl 8) or
            ((bytes[offset + 2].toLong() and 0xFF) shl 16) or
            ((bytes[offset + 3].toLong() and 0xFF) shl 24)

    private fun clampDimension(raw: Long): Int =
        when {
            raw <= 0L -> 0
            raw > Int.MAX_VALUE.toLong() -> Int.MAX_VALUE
            else -> raw.toInt()
        }
}

package app.linkpoint.worlds.format

/**
 * Shared validation helpers for unsigned 64-bit decimal world seeds.
 *
 * Manifold seeds span the full u64 range (`0`..`18446744073709551615`). Storing
 * them as decimal strings avoids both signed-Long overflow and IEEE-754 JSON
 * double rounding above 2^53.
 */
object WorldSeeds {
    const val MIN_SEED: String = "0"
    const val MAX_SEED: String = "18446744073709551615"

    fun parseOrNull(raw: String): ULong? {
        if (raw.isEmpty() || !raw.all { it in '0'..'9' }) return null
        return raw.toULongOrNull()
    }

    fun isValid(raw: String): Boolean = parseOrNull(raw) != null

    fun requireValid(raw: String): String {
        require(parseOrNull(raw) != null) {
            "manifold seed '$raw' must be an unsigned 64-bit decimal integer ($MIN_SEED..$MAX_SEED)"
        }
        return raw
    }
}

/** Source file format for a local Classic world package. */
enum class ClassicSourceFormat { LPWORLD, OAR }

/**
 * Compact, serializable summary of a [ValidationReport] attached to a picker
 * destination so packages with warnings or errors still list visibly.
 */
data class ValidationSummary(
    val ok: Boolean,
    val errorCount: Int = 0,
    val warningCount: Int = 0,
    val headline: String = "",
    val issues: List<String> = emptyList(),
) {
    fun toJson(): Json.Obj =
        jsonObj(
            "ok" to ok.json(),
            "errorCount" to errorCount.json(),
            "warningCount" to warningCount.json(),
            "headline" to headline.takeIf { it.isNotEmpty() }.json(),
            "issues" to issues.takeIf { it.isNotEmpty() }?.jsonArr(),
        )

    companion object {
        fun fromJson(o: Json.Obj): ValidationSummary =
            ValidationSummary(
                ok = o.bool("ok") ?: true,
                errorCount = o.num("errorCount")?.toInt() ?: 0,
                warningCount = o.num("warningCount")?.toInt() ?: 0,
                headline = o.str("headline") ?: "",
                issues = o.arr("issues").mapNotNull { (it as? Json.Str)?.value },
            )
    }
}

/**
 * Canonical unified picker destination contract across live Linden/OpenSim
 * grids, local Classic `.lpworld` / `.oar` packages, and Track B Manifold
 * worlds.
 *
 * Kept pure common Kotlin with zero external dependencies so every Linkpoint
 * shell and the standalone explorer share one destination model without
 * leaking Linden login fields into Manifold worlds.
 */
sealed class Destination {
    abstract val key: String
    abstract val label: String
    abstract val description: String
    abstract val mapTileUri: String

    abstract fun toJson(): Json.Obj

    /** Live Second Life or OpenSimulator grid entry. */
    data class LindenGrid(
        override val key: String,
        override val label: String,
        val loginUrl: String,
        val splashUrl: String = "",
        val destinationsUrl: String = "",
        val gridInfoUrl: String = "",
        val statusApiUrl: String = "",
        val termsUrl: String = "",
        val regionName: String = "",
        val slurl: String = "",
        override val mapTileUri: String = "",
        override val description: String = "",
    ) : Destination() {
        override fun toJson(): Json.Obj =
            jsonObj(
                "kind" to KIND.json(),
                "key" to key.json(),
                "label" to label.json(),
                "loginUrl" to loginUrl.json(),
                "splashUrl" to splashUrl.takeIf { it.isNotEmpty() }.json(),
                "destinationsUrl" to destinationsUrl.takeIf { it.isNotEmpty() }.json(),
                "gridInfoUrl" to gridInfoUrl.takeIf { it.isNotEmpty() }.json(),
                "statusApiUrl" to statusApiUrl.takeIf { it.isNotEmpty() }.json(),
                "termsUrl" to termsUrl.takeIf { it.isNotEmpty() }.json(),
                "regionName" to regionName.takeIf { it.isNotEmpty() }.json(),
                "slurl" to slurl.takeIf { it.isNotEmpty() }.json(),
                "mapTileUri" to mapTileUri.takeIf { it.isNotEmpty() }.json(),
                "description" to description.takeIf { it.isNotEmpty() }.json(),
            )

        companion object {
            const val KIND = "linden_grid"
        }
    }

    /**
     * Local Classic `.lpworld` or `.oar` file (optionally with a `remoteGrid`
     * pointer). Carries platform-tier badge, validation summary, and `.oar`
     * import loss summaries so failing worlds remain listable with visible
     * issues rather than being silently hidden.
     */
    data class ClassicPackage(
        override val key: String,
        override val label: String,
        /** Local file path or content URI for the `.lpworld` or `.oar` file. */
        val packageUri: String,
        val sourceFormat: ClassicSourceFormat = ClassicSourceFormat.LPWORLD,
        /** Optional live SL/OpenSim login URI or SLURL pointer (`classic.remoteGrid`). */
        val remoteGrid: String = "",
        override val mapTileUri: String = "",
        override val description: String = "",
        val tierBadge: PlatformTierBadge = PlatformTierBadge.UNKNOWN,
        val validationSummary: ValidationSummary? = null,
        val importLossSummaries: List<String> = emptyList(),
    ) : Destination() {
        override fun toJson(): Json.Obj =
            jsonObj(
                "kind" to KIND.json(),
                "key" to key.json(),
                "label" to label.json(),
                "packageUri" to packageUri.json(),
                "sourceFormat" to sourceFormat.name.lowercase().json(),
                "remoteGrid" to remoteGrid.takeIf { it.isNotEmpty() }.json(),
                "mapTileUri" to mapTileUri.takeIf { it.isNotEmpty() }.json(),
                "description" to description.takeIf { it.isNotEmpty() }.json(),
                "tierBadge" to tierBadge.name.lowercase().json(),
                "validationSummary" to validationSummary?.toJson(),
                "importLossSummaries" to importLossSummaries.takeIf { it.isNotEmpty() }?.jsonArr(),
            )

        companion object {
            const val KIND = "classic_package"

            /**
             * Build a picker entry from a parsed manifest and its
             * [ValidationReport] so even packages with validation errors list
             * visibly with their badge and plain-language summary.
             */
            fun fromManifest(
                key: String,
                packageUri: String,
                manifest: WorldManifest,
                report: ValidationReport,
                sourceFormat: ClassicSourceFormat = ClassicSourceFormat.LPWORLD,
                mapTileUri: String = "",
                importLossSummaries: List<String> = emptyList(),
            ): ClassicPackage =
                ClassicPackage(
                    key = key,
                    label = manifest.title.ifBlank { packageUri },
                    packageUri = packageUri,
                    sourceFormat = sourceFormat,
                    remoteGrid = manifest.classic?.remoteGrid ?: "",
                    mapTileUri = mapTileUri,
                    description = manifest.description,
                    tierBadge = report.tierSummary.badge,
                    validationSummary = report.toSummary(),
                    importLossSummaries = importLossSummaries,
                )
        }
    }

    /**
     * Track B Manifold world destination (offline planet or peer-hosted by
     * ticket). Deliberately excludes Linden login URLs, passwords, and
     * `ViewerSession` state.
     */
    data class ManifoldWorld(
        override val key: String,
        override val label: String,
        /** Unsigned 64-bit decimal seed (`0`..`18446744073709551615`). */
        val seed: String = WorldSeeds.MIN_SEED,
        /** Optional saved iroh invite ticket (host key + world metadata). */
        val ticket: String = "",
        val shape: ManifoldShape = ManifoldShape.SPHERE,
        val genVersion: Int = 1,
        val radius: Double = 64.0,
        val ownerKey: String = "",
        override val mapTileUri: String = "",
        override val description: String = "",
    ) : Destination() {
        init {
            WorldSeeds.requireValid(seed)
        }

        override fun toJson(): Json.Obj =
            jsonObj(
                "kind" to KIND.json(),
                "key" to key.json(),
                "label" to label.json(),
                "seed" to seed.json(),
                "ticket" to ticket.takeIf { it.isNotEmpty() }.json(),
                "shape" to shape.name.lowercase().json(),
                "genVersion" to genVersion.json(),
                "radius" to radius.json(),
                "ownerKey" to ownerKey.takeIf { it.isNotEmpty() }.json(),
                "mapTileUri" to mapTileUri.takeIf { it.isNotEmpty() }.json(),
                "description" to description.takeIf { it.isNotEmpty() }.json(),
            )

        companion object {
            const val KIND = "manifold_world"
        }
    }

    companion object {
        fun fromJson(root: Json): Destination {
            val o = root as? Json.Obj ?: throw IllegalArgumentException("destination root must be an object")
            // Default to linden_grid when kind is omitted so legacy stored custom
            // grids decode cleanly without migration.
            val kind = (o.str("kind") ?: LindenGrid.KIND).lowercase()
            val key = o.str("key") ?: ""
            val label = o.str("label") ?: ""
            val mapTileUri = o.str("mapTileUri") ?: ""
            val description = o.str("description") ?: ""
            return when (kind) {
                LindenGrid.KIND -> {
                    LindenGrid(
                        key = key,
                        label = label,
                        loginUrl = o.str("loginUrl") ?: "",
                        splashUrl = o.str("splashUrl") ?: "",
                        destinationsUrl = o.str("destinationsUrl") ?: "",
                        gridInfoUrl = o.str("gridInfoUrl") ?: "",
                        statusApiUrl = o.str("statusApiUrl") ?: "",
                        termsUrl = o.str("termsUrl") ?: "",
                        regionName = o.str("regionName") ?: "",
                        slurl = o.str("slurl") ?: "",
                        mapTileUri = mapTileUri,
                        description = description,
                    )
                }

                ClassicPackage.KIND -> {
                    ClassicPackage(
                        key = key,
                        label = label,
                        packageUri = o.str("packageUri") ?: "",
                        sourceFormat =
                            when (o.str("sourceFormat")?.lowercase()) {
                                "oar" -> ClassicSourceFormat.OAR
                                else -> ClassicSourceFormat.LPWORLD
                            },
                        remoteGrid = o.str("remoteGrid") ?: "",
                        mapTileUri = mapTileUri,
                        description = description,
                        tierBadge = parseTierBadge(o.str("tierBadge")),
                        validationSummary = o.obj("validationSummary")?.let(ValidationSummary::fromJson),
                        importLossSummaries = o.arr("importLossSummaries").mapNotNull { (it as? Json.Str)?.value },
                    )
                }

                ManifoldWorld.KIND -> {
                    val rawSeedField = o["seed"]
                    val seed =
                        when (rawSeedField) {
                            null, Json.Null -> WorldSeeds.MIN_SEED

                            is Json.Str -> WorldSeeds.requireValid(rawSeedField.value)

                            else -> throw IllegalArgumentException(
                                "manifold destination seed must be an unsigned 64-bit decimal string",
                            )
                        }
                    ManifoldWorld(
                        key = key,
                        label = label,
                        seed = seed,
                        ticket = o.str("ticket") ?: "",
                        shape =
                            when (o.str("shape")?.lowercase()) {
                                "ring" -> ManifoldShape.RING
                                "flat" -> ManifoldShape.FLAT
                                else -> ManifoldShape.SPHERE
                            },
                        genVersion = o.num("genVersion")?.toInt() ?: 1,
                        radius = o.num("radius") ?: 64.0,
                        ownerKey = o.str("ownerKey") ?: "",
                        mapTileUri = mapTileUri,
                        description = description,
                    )
                }

                else -> {
                    throw IllegalArgumentException("unknown destination kind '$kind'")
                }
            }
        }

        private fun parseTierBadge(raw: String?): PlatformTierBadge =
            PlatformTierBadge.entries.firstOrNull { it.name.equals(raw, ignoreCase = true) }
                ?: PlatformTierBadge.UNKNOWN
    }
}

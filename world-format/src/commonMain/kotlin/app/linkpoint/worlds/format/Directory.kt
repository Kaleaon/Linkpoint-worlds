package app.linkpoint.worlds.format

/**
 * User maturity ceiling preference for the A4 explorer and world-directory.
 * Defaults to General (G) only and hides unrated worlds before download.
 */
data class MaturityPreferences(
    val maxMaturity: MaturityRating = MaturityRating.G,
    val allowUnrated: Boolean = false,
) {
    fun permits(
        maturity: MaturityRating?,
        rawMaturity: String? = null,
    ): Boolean {
        if (rawMaturity != null) return false
        if (maturity == null) return allowUnrated
        return maturity.ordinal <= maxMaturity.ordinal
    }
}

/**
 * Pre-download world directory listing metadata (text-first, zero GPU requirement).
 * Displays author, license, maturity rating, content warnings, and validation state
 * before downloading any .lpworld bundle or connecting to a host.
 */
data class DirectoryListing(
    val id: String,
    val kind: WorldKind,
    val title: String,
    val description: String = "",
    val author: Author = Author(),
    val license: String = "",
    val maturity: MaturityRating? = null,
    val rawMaturity: String? = null,
    val contentWarnings: List<String> = emptyList(),
    val tags: List<String> = emptyList(),
    val downloadUrl: String = "",
    val curated: Boolean = true,
    val validationIssues: List<ValidationIssue> = emptyList(),
) {
    val maturityDisplayLabel: String
        get() =
            when {
                rawMaturity != null -> "Invalid ($rawMaturity)"
                maturity != null -> "${maturity.name} (${maturity.label})"
                else -> "Unrated"
            }

    val licenseDisplayLabel: String
        get() = license.ifBlank { "license unknown" }

    val authorDisplayLabel: String
        get() = author.name.ifBlank { "unknown author" }

    fun toJson(): Json.Obj =
        jsonObj(
            "id" to id.json(),
            "kind" to kind.name.lowercase().json(),
            "title" to title.json(),
            "description" to description.takeIf { it.isNotEmpty() }.json(),
            "author" to
                jsonObj(
                    "name" to author.name.takeIf { it.isNotEmpty() }.json(),
                    "key" to author.key.takeIf { it.isNotEmpty() }.json(),
                ).takeIf { it.fields.isNotEmpty() },
            "license" to license.takeIf { it.isNotEmpty() }.json(),
            "maturity" to (maturity?.name ?: rawMaturity).json(),
            "contentWarnings" to contentWarnings.takeIf { it.isNotEmpty() }?.jsonArr(),
            "tags" to tags.takeIf { it.isNotEmpty() }?.jsonArr(),
            "downloadUrl" to downloadUrl.takeIf { it.isNotEmpty() }.json(),
            "curated" to curated.json(),
        )

    companion object {
        fun fromManifest(
            manifest: WorldManifest,
            validation: ValidationReport = ValidationReport(emptyList()),
            downloadUrl: String = "",
            curated: Boolean = true,
        ): DirectoryListing =
            DirectoryListing(
                id = manifest.id,
                kind = manifest.kind,
                title = manifest.title,
                description = manifest.description,
                author = manifest.author,
                license = manifest.license,
                maturity = manifest.maturity,
                rawMaturity = manifest.rawMaturity,
                contentWarnings = manifest.contentWarnings,
                tags = manifest.tags,
                downloadUrl = downloadUrl,
                curated = curated,
                validationIssues = validation.issues,
            )

        fun fromJson(root: Json): DirectoryListing {
            val o = root as? Json.Obj ?: throw IllegalArgumentException("directory listing must be an object")
            val kind =
                when (o.str("kind")?.lowercase()) {
                    "classic" -> WorldKind.CLASSIC
                    "manifold" -> WorldKind.MANIFOLD
                    else -> throw IllegalArgumentException("listing kind must be classic|manifold, was '${o.str("kind")}'")
                }
            val (maturity, rawMaturity) = parseMaturityField(o["maturity"])
            return DirectoryListing(
                id = o.str("id") ?: "",
                kind = kind,
                title = o.str("title") ?: "",
                description = o.str("description") ?: "",
                author = Author(o.obj("author")?.str("name") ?: "", o.obj("author")?.str("key") ?: ""),
                license = o.str("license") ?: "",
                maturity = maturity,
                rawMaturity = rawMaturity,
                contentWarnings = o.arr("contentWarnings").mapNotNull { (it as? Json.Str)?.value },
                tags = o.arr("tags").mapNotNull { (it as? Json.Str)?.value },
                downloadUrl = o.str("downloadUrl") ?: "",
                curated = (o["curated"] as? Json.Bool)?.value ?: true,
            )
        }
    }
}

/**
 * Filters and renders directory listings for the A4 explorer, grid picker,
 * and text-only / flip-phone clients.
 */
object DirectoryCatalog {
    fun filter(
        listings: List<DirectoryListing>,
        preferences: MaturityPreferences = MaturityPreferences(),
    ): List<DirectoryListing> = listings.filter { preferences.permits(it.maturity, it.rawMaturity) }

    /**
     * Text-first pre-download summary displaying maturity rating and content warnings
     * beside author and license without requiring 3D rendering or GPU features.
     */
    fun formatSummary(listing: DirectoryListing): String =
        buildString {
            append(listing.title.ifBlank { "(untitled world)" })
            append(" [").append(listing.maturityDisplayLabel).append("]")
            append(" | Author: ").append(listing.authorDisplayLabel)
            append(" | License: ").append(listing.licenseDisplayLabel)
            if (listing.contentWarnings.isNotEmpty()) {
                append(" | Warnings: ").append(listing.contentWarnings.joinToString(", "))
            }
            if (listing.maturity == null && listing.rawMaturity == null) {
                append(" | Notice: Unrated world")
            }
        }
}

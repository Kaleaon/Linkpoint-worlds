package app.linkpoint.worlds.format

enum class LossCategory(
    val label: String,
) {
    PARCEL_FIELD("Parcel setting"),
    REGION_SETTINGS("Region or estate setting"),
    MISSING_TERRAIN("Missing terrain"),
    TASK_INVENTORY("Object scripts or inventory"),
    ASSET_METADATA("Asset naming"),
    UNRECOGNIZED_ENTRY("Unrecognized archive file"),
    OBJECT_PARSE("Object import"),
    EXPORT_OMISSION("Export difference"),
    GLTF_TRANSCODE("glTF import"),
}

/**
 * Structured record for a field, file, or capability that could not be carried
 * losslessly between OpenSim `.oar`, `.glb`, and `.lpworld`.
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
data class LossReport(
    val items: List<LossEntry>,
) {
    /** Backwards-compatible diagnostic text entries for CI logs and scripts. */
    val entries: List<String> get() = items.map { it.technicalDetail }

    /** Plain-language single-item summaries for picker cards and import dialogs. */
    fun userSummaries(): List<String> =
        items.map { item ->
            if (item.guidance.isNotBlank()) {
                "${item.userMessage} ${item.guidance}"
            } else {
                item.userMessage
            }
        }

    /** Machine/diagnostic rendering matching previous log output. */
    fun render(): String =
        if (items.isEmpty()) {
            "loss report: nothing dropped"
        } else {
            items.joinToString("\n", prefix = "loss report (${items.size}):\n") { "  - ${it.technicalDetail}" }
        }

    /** Plain-language rendering with next-step guidance for UI dialogs. */
    fun renderUserFacing(): String =
        if (items.isEmpty()) {
            "Everything in this archive carried over cleanly."
        } else {
            buildString {
                append("Import/export notes (${items.size} item(s) not carried verbatim):")
                for (item in items) {
                    append("\n  - [${item.category.label}] ${item.userMessage}")
                    if (item.guidance.isNotBlank()) {
                        append("\n    Next step: ${item.guidance}")
                    }
                }
            }
        }

    companion object {
        fun fromDetails(
            details: List<String>,
            category: LossCategory = LossCategory.GLTF_TRANSCODE,
            subject: String = "glb",
            guidance: String = "Review the transcoded asset in Linkpoint Worlds or adjust the source glTF file before re-importing.",
        ): LossReport =
            LossReport(
                details.map { detail ->
                    LossEntry(
                        category = category,
                        subject = subject,
                        userMessage = detail,
                        guidance = guidance,
                        technicalDetail = detail,
                    )
                },
            )
    }
}

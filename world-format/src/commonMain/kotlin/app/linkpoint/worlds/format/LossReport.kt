package app.linkpoint.worlds.format

/**
 * Explicit account of everything an import/export could not carry.
 * The rule from docs/WORLD-FORMAT.md: never silent drops.
 */
data class LossReport(val entries: List<String>) {
    fun render(): String =
        if (entries.isEmpty()) "loss report: nothing dropped"
        else entries.joinToString("\n", prefix = "loss report (${entries.size}):\n") { "  - $it" }
}

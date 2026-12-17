package app.linkpoint.worlds.format

/**
 * Decompression safety limits for untrusted .lpworld (ZIP) and .oar (tar.gz)
 * archives. Enforced while streaming so oversized or high-ratio archives fail
 * fast before exhausting heap memory.
 */
data class ArchiveLimits(
    val maxEntryBytes: Long = ViewerLimits.MAX_ASSET_BYTES,
    val maxTotalBytes: Long = WorldValidator.MAX_PACKAGE_BYTES_WARNING,
    val maxEntries: Int = DEFAULT_MAX_ENTRIES,
) {
    init {
        require(maxEntryBytes > 0L) { "maxEntryBytes must be positive, was $maxEntryBytes" }
        require(maxTotalBytes > 0L) { "maxTotalBytes must be positive, was $maxTotalBytes" }
        require(maxEntries > 0) { "maxEntries must be positive, was $maxEntries" }
    }

    companion object {
        const val DEFAULT_MAX_ENTRIES: Int = 10_000
        val DEFAULT: ArchiveLimits = ArchiveLimits()
    }
}

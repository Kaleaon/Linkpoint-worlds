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
    val maxCompressionRatio: Int = DEFAULT_MAX_COMPRESSION_RATIO,
    /**
     * Minimum total decompressed bytes before enforcing [maxCompressionRatio],
     * so small valid archives with repetitive XML or flat heightmaps are not
     * rejected as decompression bombs.
     */
    val minBytesForRatioCheck: Long = DEFAULT_MIN_BYTES_FOR_RATIO_CHECK,
) {
    init {
        require(maxEntryBytes > 0L) { "maxEntryBytes must be positive, was $maxEntryBytes" }
        require(maxTotalBytes > 0L) { "maxTotalBytes must be positive, was $maxTotalBytes" }
        require(maxEntries > 0) { "maxEntries must be positive, was $maxEntries" }
        require(maxCompressionRatio > 0) { "maxCompressionRatio must be positive, was $maxCompressionRatio" }
        require(minBytesForRatioCheck >= 0L) { "minBytesForRatioCheck must be non-negative, was $minBytesForRatioCheck" }
    }

    companion object {
        const val DEFAULT_MAX_ENTRIES: Int = 10_000
        const val DEFAULT_MAX_COMPRESSION_RATIO: Int = 100
        const val DEFAULT_MIN_BYTES_FOR_RATIO_CHECK: Long = 1024L * 1024L
        val DEFAULT: ArchiveLimits = ArchiveLimits()
    }
}

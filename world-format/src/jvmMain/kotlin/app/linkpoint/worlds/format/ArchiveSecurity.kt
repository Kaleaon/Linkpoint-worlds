package app.linkpoint.worlds.format

import java.io.ByteArrayOutputStream
import java.io.FilterInputStream
import java.io.InputStream

/**
 * Normalizes and validates an archive entry path, rejecting blank paths,
 * ISO control characters (including null bytes), leading/trailing slashes,
 * colons / Windows drive prefixes, empty segments, and `.` / `..` traversal
 * segments. Leading `./` segments (common in OpenSim `.oar` archives) are
 * stripped before segment validation.
 */
fun sanitizeArchivePath(rawPath: String): String {
    if (rawPath.isBlank() || rawPath.any { it.isISOControl() }) {
        throw IllegalArgumentException("unsafe archive entry path: $rawPath")
    }
    var normalized = rawPath.replace('\\', '/')
    if (normalized.startsWith("/") || ':' in normalized) {
        throw IllegalArgumentException("unsafe archive entry path: $rawPath")
    }
    while (normalized.startsWith("./")) {
        normalized = normalized.removePrefix("./")
    }
    if (normalized.isEmpty() || normalized.startsWith("/") || normalized.endsWith("/") || ':' in normalized) {
        throw IllegalArgumentException("unsafe archive entry path: $rawPath")
    }
    val segments = normalized.split('/')
    for (segment in segments) {
        if (segment.isEmpty() || segment == "." || segment == "..") {
            throw IllegalArgumentException("unsafe archive entry path: $rawPath")
        }
    }
    return segments.joinToString("/")
}

internal class CountingInputStream(
    input: InputStream,
) : FilterInputStream(input) {
    var bytesRead: Long = 0L
        private set

    override fun read(): Int {
        val b = super.read()
        if (b >= 0) bytesRead += 1L
        return b
    }

    override fun read(
        b: ByteArray,
        off: Int,
        len: Int,
    ): Int {
        val n = super.read(b, off, len)
        if (n > 0) bytesRead += n.toLong()
        return n
    }

    override fun skip(n: Long): Long {
        val skipped = super.skip(n)
        if (skipped > 0L) bytesRead += skipped
        return skipped
    }
}

internal class RatioCheckingInputStream(
    input: InputStream,
    private val limits: ArchiveLimits,
    private val compressedBytesRead: () -> Long,
) : FilterInputStream(input) {
    private var totalDecompressedBytes: Long = 0L

    private fun account(delta: Long) {
        if (delta <= 0L) return
        totalDecompressedBytes += delta
        if (totalDecompressedBytes >= limits.minBytesForRatioCheck) {
            val compressed = maxOf(1L, compressedBytesRead())
            val ratio = totalDecompressedBytes.toDouble() / compressed.toDouble()
            if (ratio > limits.maxCompressionRatio.toDouble()) {
                throw IllegalArgumentException(
                    "archive exceeds max compression ratio (${limits.maxCompressionRatio}x)",
                )
            }
        }
    }

    override fun read(): Int {
        val b = super.read()
        if (b >= 0) account(1L)
        return b
    }

    override fun read(
        b: ByteArray,
        off: Int,
        len: Int,
    ): Int {
        val n = super.read(b, off, len)
        if (n > 0) account(n.toLong())
        return n
    }

    override fun skip(n: Long): Long {
        val skipped = super.skip(n)
        if (skipped > 0L) account(skipped)
        return skipped
    }
}

internal class ArchiveBudget(
    val limits: ArchiveLimits,
    private val compressedBytesRead: () -> Long,
) {
    var totalDecompressedBytes: Long = 0L
        private set
    var totalStreamBytes: Long = 0L
        private set
    var entryCount: Int = 0
        private set

    fun recordEntry(label: String) {
        entryCount += 1
        if (entryCount > limits.maxEntries) {
            throw IllegalArgumentException(
                "archive exceeds max entry count (${limits.maxEntries}) at '$label'",
            )
        }
    }

    fun addStreamBytes(delta: Long) {
        if (delta <= 0L) return
        totalStreamBytes += delta
        if (totalStreamBytes >= limits.minBytesForRatioCheck) {
            val compressed = maxOf(1L, compressedBytesRead())
            val ratio = totalStreamBytes.toDouble() / compressed.toDouble()
            if (ratio > limits.maxCompressionRatio.toDouble()) {
                throw IllegalArgumentException(
                    "archive exceeds max compression ratio (${limits.maxCompressionRatio}x)",
                )
            }
        }
    }

    fun addDecompressedBytes(delta: Long) {
        if (delta <= 0L) return
        totalDecompressedBytes += delta
        if (totalDecompressedBytes > limits.maxTotalBytes) {
            throw IllegalArgumentException(
                "archive exceeds max total decompressed size (${limits.maxTotalBytes} bytes)",
            )
        }
        addStreamBytes(delta)
    }
}

private const val STREAM_CHUNK_SIZE = 8192

internal fun readStreamBounded(
    input: InputStream,
    budget: ArchiveBudget,
    entryName: String,
    maxEntryBytes: Long = budget.limits.maxEntryBytes,
): ByteArray {
    val out = ByteArrayOutputStream()
    val buf = ByteArray(STREAM_CHUNK_SIZE)
    var entryBytes = 0L
    while (true) {
        val n = input.read(buf)
        if (n < 0) break
        if (n == 0) continue
        entryBytes += n.toLong()
        if (entryBytes > maxEntryBytes) {
            throw IllegalArgumentException(
                "archive entry '$entryName' exceeds max entry size ($maxEntryBytes bytes)",
            )
        }
        budget.addDecompressedBytes(n.toLong())
        out.write(buf, 0, n)
    }
    return out.toByteArray()
}

internal fun readFullyOrEof(
    input: InputStream,
    buffer: ByteArray,
    budget: ArchiveBudget,
): Int {
    var total = 0
    while (total < buffer.size) {
        val n = input.read(buffer, total, buffer.size - total)
        if (n < 0) break
        if (n == 0) continue
        budget.addStreamBytes(n.toLong())
        total += n
    }
    return total
}

internal fun readExactBounded(
    input: InputStream,
    size: Long,
    budget: ArchiveBudget,
    entryName: String,
): ByteArray {
    if (size < 0L) {
        throw IllegalArgumentException("negative archive entry size ($size) for '$entryName'")
    }
    if (size > budget.limits.maxEntryBytes || size > Int.MAX_VALUE.toLong()) {
        throw IllegalArgumentException(
            "archive entry '$entryName' size ($size bytes) exceeds max entry size (${budget.limits.maxEntryBytes} bytes)",
        )
    }
    if (size == 0L) return ByteArray(0)
    val out = ByteArrayOutputStream(minOf(size, STREAM_CHUNK_SIZE.toLong()).toInt())
    val buf = ByteArray(STREAM_CHUNK_SIZE)
    var remaining = size
    while (remaining > 0L) {
        val toRead = minOf(remaining, buf.size.toLong()).toInt()
        val n = input.read(buf, 0, toRead)
        if (n < 0) {
            throw IllegalArgumentException(
                "truncated archive entry '$entryName': expected $size bytes, got ${size - remaining}",
            )
        }
        if (n == 0) continue
        budget.addDecompressedBytes(n.toLong())
        out.write(buf, 0, n)
        remaining -= n.toLong()
    }
    return out.toByteArray()
}

internal fun discardExactBounded(
    input: InputStream,
    count: Long,
    budget: ArchiveBudget,
    context: String,
    countAgainstTotal: Boolean = true,
) {
    if (count < 0L) {
        throw IllegalArgumentException("negative skip count ($count) while skipping $context")
    }
    if (count == 0L) return
    if (countAgainstTotal && count > budget.limits.maxTotalBytes) {
        throw IllegalArgumentException(
            "archive exceeds max total decompressed size (${budget.limits.maxTotalBytes} bytes) while skipping $context",
        )
    }
    val buf = ByteArray(STREAM_CHUNK_SIZE)
    var remaining = count
    while (remaining > 0L) {
        val toRead = minOf(remaining, buf.size.toLong()).toInt()
        val n = input.read(buf, 0, toRead)
        if (n < 0) {
            throw IllegalArgumentException(
                "truncated archive stream while skipping $context: $remaining bytes remaining",
            )
        }
        if (n == 0) continue
        if (countAgainstTotal) {
            budget.addDecompressedBytes(n.toLong())
        } else {
            budget.addStreamBytes(n.toLong())
        }
        remaining -= n.toLong()
    }
}

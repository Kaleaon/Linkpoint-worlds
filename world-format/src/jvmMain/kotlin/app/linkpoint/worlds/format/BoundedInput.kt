package app.linkpoint.worlds.format

import java.io.InputStream

internal const val DEFAULT_CHUNK_BYTES = 8192

/**
 * Reads all bytes from [input] in fixed chunks until EOF, throwing
 * [IllegalArgumentException] immediately if the actual decompressed byte count
 * exceeds [maxEntryBytes] or [remainingTotalBytes].
 *
 * Uses chunked accumulation rather than a doubling ByteArrayOutputStream so an
 * oversized entry cannot trigger a 2x buffer allocation spike past the limit.
 */
internal fun readBounded(
    input: InputStream,
    maxEntryBytes: Long,
    remainingTotalBytes: Long,
    entryName: String,
    maxTotalBytes: Long,
    chunkSize: Int = DEFAULT_CHUNK_BYTES,
): ByteArray {
    require(chunkSize > 0) { "chunkSize must be positive, was $chunkSize" }
    val buf = ByteArray(chunkSize)
    var firstChunk: ByteArray? = null
    var chunks: ArrayList<ByteArray>? = null
    var entryRead = 0L

    while (true) {
        val n = input.read(buf)
        if (n < 0) break
        if (n == 0) continue

        entryRead += n
        if (entryRead > maxEntryBytes) {
            throw IllegalArgumentException(
                "archive entry '$entryName' exceeds max entry size of $maxEntryBytes bytes",
            )
        }
        if (entryRead > remainingTotalBytes) {
            throw IllegalArgumentException(
                "archive exceeds max total decompressed size of $maxTotalBytes bytes (while reading '$entryName')",
            )
        }

        val copy = buf.copyOf(n)
        if (firstChunk == null) {
            firstChunk = copy
        } else {
            val list =
                chunks ?: ArrayList<ByteArray>().also {
                    it.add(firstChunk)
                    chunks = it
                }
            list.add(copy)
        }
    }

    if (entryRead == 0L) return ByteArray(0)
    val list = chunks ?: return firstChunk!!
    require(entryRead <= Int.MAX_VALUE) {
        "archive entry '$entryName' size $entryRead exceeds maximum ByteArray size"
    }
    val result = ByteArray(entryRead.toInt())
    var offset = 0
    for (chunk in list) {
        chunk.copyInto(result, offset)
        offset += chunk.size
    }
    return result
}

/**
 * Reads up to [target].size bytes from [input], looping across partial reads
 * until [target] is full or EOF is reached.
 */
internal fun readUpTo(
    input: InputStream,
    target: ByteArray,
): Int {
    var offset = 0
    while (offset < target.size) {
        val n = input.read(target, offset, target.size - offset)
        if (n < 0) break
        offset += n
    }
    return offset
}

/**
 * Reads up to [expectedBytes] bytes from [input] in fixed chunks, stopping
 * early if EOF is reached. Caller must validate [expectedBytes] against
 * archive limits before invoking.
 */
internal fun readExactBounded(
    input: InputStream,
    expectedBytes: Long,
    chunkSize: Int = DEFAULT_CHUNK_BYTES,
): ByteArray {
    if (expectedBytes <= 0L) return ByteArray(0)
    require(expectedBytes <= Int.MAX_VALUE) {
        "entry size $expectedBytes exceeds maximum ByteArray size"
    }
    val buf = ByteArray(minOf(chunkSize.toLong(), expectedBytes).toInt())
    val chunks = ArrayList<ByteArray>()
    var remaining = expectedBytes
    var totalRead = 0

    while (remaining > 0L) {
        val toRead = minOf(buf.size.toLong(), remaining).toInt()
        val n = input.read(buf, 0, toRead)
        if (n < 0) break
        if (n == 0) continue
        chunks.add(buf.copyOf(n))
        remaining -= n
        totalRead += n
    }

    if (totalRead == 0) return ByteArray(0)
    if (chunks.size == 1) return chunks[0]
    val result = ByteArray(totalRead)
    var offset = 0
    for (chunk in chunks) {
        chunk.copyInto(result, offset)
        offset += chunk.size
    }
    return result
}

/**
 * Discards up to [bytesToSkip] bytes from [input] using a fixed buffer.
 * Returns the actual number of bytes discarded.
 */
internal fun skipExact(
    input: InputStream,
    bytesToSkip: Long,
    chunkSize: Int = DEFAULT_CHUNK_BYTES,
): Long {
    if (bytesToSkip <= 0L) return 0L
    val buf = ByteArray(minOf(chunkSize.toLong(), bytesToSkip).toInt())
    var remaining = bytesToSkip
    var skipped = 0L
    while (remaining > 0L) {
        val toRead = minOf(buf.size.toLong(), remaining).toInt()
        val n = input.read(buf, 0, toRead)
        if (n < 0) break
        remaining -= n
        skipped += n
    }
    return skipped
}

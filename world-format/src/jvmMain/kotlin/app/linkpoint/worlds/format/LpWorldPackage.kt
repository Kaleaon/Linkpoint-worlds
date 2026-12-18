package app.linkpoint.worlds.format

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.nio.file.Path
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipInputStream
import java.util.zip.ZipOutputStream

internal const val STREAM_COPY_BUFFER_BYTES = 65_536
private const val DEFAULT_CHUNK_BYTES = 8192

internal fun validateEntryPath(rawPath: String): String = LpWorldPackage.validateEntryPath(rawPath)

internal class NonClosingOutputStream(
    private val delegate: OutputStream,
) : OutputStream() {
    override fun write(b: Int) = delegate.write(b)

    override fun write(b: ByteArray) = delegate.write(b)

    override fun write(
        b: ByteArray,
        off: Int,
        len: Int,
    ) = delegate.write(b, off, len)

    override fun flush() = delegate.flush()

    override fun close() = delegate.flush()
}

internal class NonClosingInputStream(
    private val delegate: InputStream,
) : InputStream() {
    override fun read(): Int = delegate.read()

    override fun read(b: ByteArray): Int = delegate.read(b)

    override fun read(
        b: ByteArray,
        off: Int,
        len: Int,
    ): Int = delegate.read(b, off, len)

    override fun skip(n: Long): Long = delegate.skip(n)

    override fun available(): Int = delegate.available()

    override fun close() {}
}

/**
 * A .lpworld package in memory: manifest + scene + raw entries
 * (terrain/, assets/, map.png, ...). Zip layout per docs/WORLD-FORMAT.md.
 */
class LpWorldPackage(
    val manifest: WorldManifest,
    val scene: WorldScene = WorldScene(),
    /** Non-manifest/scene entries by path, e.g. "assets/<uuid>", "terrain/heightmap.r32". */
    val entries: Map<String, ByteArray> = emptyMap(),
) {
    fun assetIds(): Set<String> =
        entries.keys
            .filter { it.startsWith("assets/") }
            .map { it.removePrefix("assets/").substringBefore('.').substringBefore('/') }
            .toSet()

    fun contents(): PackageContents =
        PackageContents(
            manifest = manifest,
            scene = scene,
            assetIds = assetIds(),
            entrySizes = entries.mapValues { it.value.size.toLong() },
            hasMapTile = entries.containsKey("map.png"),
            terrainSamples = entries["terrain/heightmap.r32"]?.let { it.size / 4 },
            textureDimensions =
                entries
                    .filterKeys { it.startsWith("assets/") }
                    .mapNotNull { (path, data) -> TextureHeaderReader.readDimensions(data)?.let { path to it } }
                    .toMap(),
            textureHeadersInspected = true,
        )

    fun validate(): ValidationReport = WorldValidator.validate(contents())

    fun writeTo(output: OutputStream) {
        ZipOutputStream(NonClosingOutputStream(output)).use { zip ->
            fun add(
                path: String,
                data: ByteArray,
            ) {
                val safePath = validateEntryPath(path)
                zip.putNextEntry(ZipEntry(safePath))
                zip.write(data)
                zip.closeEntry()
            }
            add("world.json", manifest.toJson().render().toByteArray(Charsets.UTF_8))
            add("scene.json", scene.toJson().render().toByteArray(Charsets.UTF_8))
            for ((path, data) in entries.toSortedMap()) add(path, data)
        }
    }

    fun toBytes(): ByteArray {
        val out = ByteArrayOutputStream()
        writeTo(out)
        return out.toByteArray()
    }

    companion object {
        internal fun validateEntryPath(rawPath: String): String = validateArchiveEntryPath(rawPath)

        @JvmOverloads
        fun fromBytes(
            bytes: ByteArray,
            limits: ArchiveLimits = ArchiveLimits.DEFAULT,
        ): LpWorldPackage {
            val raw = LinkedHashMap<String, ByteArray>()
            val counting = CountingInputStream(ByteArrayInputStream(bytes))
            val budget = ArchiveBudget(limits) { counting.bytesRead }
            ZipInputStream(counting).use { zip ->
                var e = zip.nextEntry
                while (e != null) {
                    budget.recordEntry(e.name)
                    if (!e.isDirectory) {
                        val name = validateEntryPath(e.name)
                        if (raw.containsKey(name)) {
                            throw IllegalArgumentException("duplicate archive entry path: $name")
                        }
                        raw[name] = readStreamBounded(zip, budget, name)
                    }
                    zip.closeEntry()
                    e = zip.nextEntry
                }
            }
            val manifestJson =
                raw.remove("world.json")
                    ?: throw IllegalArgumentException(".lpworld has no world.json")
            val manifest = WorldManifest.fromJson(Json.parse(manifestJson.decodeToString()))
            val scene =
                raw.remove("scene.json")?.let { WorldScene.fromJson(Json.parse(it.decodeToString())) }
                    ?: WorldScene()
            return LpWorldPackage(manifest, scene, raw)
        }
    }
}

/**
 * A lazy, ZipFile-backed .lpworld archive. Reads only world.json, scene.json,
 * and zip central-directory metadata on open; asset payloads are never
 * decompressed until explicitly opened via [openEntry].
 */
class LpWorldArchive private constructor(
    private val zipFile: ZipFile,
    val manifest: WorldManifest,
    val scene: WorldScene,
    /** Non-manifest/scene entry byte sizes by normalized package path. */
    val entrySizes: Map<String, Long>,
    private val entriesByPath: Map<String, ZipEntry>,
    private val limits: ArchiveLimits,
    private val archiveFileBytes: Long,
) : Closeable {
    private data class TextureInspection(
        val dimensions: Map<String, Pair<Int, Int>>,
        val allInspected: Boolean,
    )

    private val textureInspection: TextureInspection by lazy { inspectTextureHeaders() }

    val hasMapTile: Boolean get() = entrySizes.containsKey("map.png")

    val terrainSamples: Int? get() = entrySizes["terrain/heightmap.r32"]?.let { (it / 4L).toInt() }

    fun assetIds(): Set<String> =
        entrySizes.keys
            .filter { it.startsWith("assets/") }
            .map { it.removePrefix("assets/").substringBefore('.').substringBefore('/') }
            .toSet()

    fun contents(): PackageContents {
        val inspection = textureInspection
        return PackageContents(
            manifest = manifest,
            scene = scene,
            assetIds = assetIds(),
            entrySizes = entrySizes,
            hasMapTile = hasMapTile,
            terrainSamples = terrainSamples,
            textureDimensions = inspection.dimensions,
            textureHeadersInspected = inspection.allInspected,
        )
    }

    fun validate(): ValidationReport = WorldValidator.validate(contents())

    fun openEntry(path: String): InputStream? {
        val normalized = validateEntryPath(path)
        val entry = entriesByPath[normalized] ?: return null
        return zipFile.getInputStream(entry)
    }

    override fun close() {
        zipFile.close()
    }

    private fun inspectTextureHeaders(): TextureInspection {
        val dimensions = LinkedHashMap<String, Pair<Int, Int>>()
        var allInspected = true
        val headerBudget = ArchiveBudget(limits) { archiveFileBytes }
        val maxPrefixBytes = minOf(MAX_TEXTURE_HEADER_BYTES.toLong(), limits.maxEntryBytes).toInt()
        for ((path, entry) in entriesByPath) {
            if (!path.startsWith("assets/")) continue
            try {
                val prefix = readTextureHeaderPrefix(entry, headerBudget, maxPrefixBytes) ?: continue
                TextureHeaderReader.readDimensions(prefix)?.let { dimensions[path] = it }
            } catch (_: IOException) {
                allInspected = false
            }
        }
        return TextureInspection(dimensions, allInspected)
    }

    private fun readTextureHeaderPrefix(
        entry: ZipEntry,
        budget: ArchiveBudget,
        maxPrefixBytes: Int,
    ): ByteArray? {
        if (maxPrefixBytes <= 0) return null
        zipFile.getInputStream(entry).use { stream ->
            val peekLimit = minOf(TextureHeaderReader.MAGIC_PEEK_BYTES, maxPrefixBytes)
            val peekBuf = ByteArray(peekLimit)
            val peeked = readUpToBounded(stream, peekBuf, 0, peekLimit, budget)
            if (peeked == 0) return null
            val needed = TextureHeaderReader.headerBytesNeeded(peekBuf, peeked, maxPrefixBytes)
            if (needed <= 0) return null
            if (needed <= peeked) return peekBuf.copyOf(peeked)
            val fullBuf = ByteArray(needed)
            peekBuf.copyInto(fullBuf, 0, 0, peeked)
            val extra = readUpToBounded(stream, fullBuf, peeked, needed - peeked, budget)
            val total = peeked + extra
            return if (total == fullBuf.size) fullBuf else fullBuf.copyOf(total)
        }
    }

    companion object {
        internal const val MAX_TEXTURE_HEADER_BYTES: Int = 64 * 1024

        @JvmOverloads
        fun open(
            path: Path,
            limits: ArchiveLimits = ArchiveLimits.DEFAULT,
        ): LpWorldArchive = open(path.toFile(), limits)

        @JvmOverloads
        fun open(
            file: File,
            limits: ArchiveLimits = ArchiveLimits.DEFAULT,
        ): LpWorldArchive {
            val zipFile = ZipFile(file)
            try {
                val archiveFileBytes = maxOf(1L, file.length())
                val budget = ArchiveBudget(limits) { archiveFileBytes }
                val entriesByPath = LinkedHashMap<String, ZipEntry>()
                val entrySizes = LinkedHashMap<String, Long>()
                var scratchBuf: ByteArray? = null

                val enumEntries = zipFile.entries()
                while (enumEntries.hasMoreElements()) {
                    val entry = enumEntries.nextElement()
                    budget.recordEntry(entry.name)
                    if (!entry.isDirectory) {
                        val name = validateEntryPath(entry.name)
                        if (entriesByPath.containsKey(name)) {
                            throw IllegalArgumentException("duplicate archive entry path: $name")
                        }
                        entriesByPath[name] = entry
                        if (name != "world.json" && name != "scene.json") {
                            val size =
                                if (entry.size >= 0L) {
                                    if (entry.size > limits.maxEntryBytes) {
                                        throw IllegalArgumentException(
                                            "archive entry '$name' exceeds max entry size (${limits.maxEntryBytes} bytes)",
                                        )
                                    }
                                    budget.addDecompressedBytes(entry.size)
                                    entry.size
                                } else {
                                    val buf = scratchBuf ?: ByteArray(DEFAULT_CHUNK_BYTES).also { scratchBuf = it }
                                    measureEntrySizeBounded(zipFile, entry, name, budget, buf)
                                }
                            entrySizes[name] = size
                        }
                    }
                }

                val manifestEntry =
                    entriesByPath["world.json"]
                        ?: throw IllegalArgumentException(".lpworld has no world.json")
                val manifestBytes =
                    zipFile.getInputStream(manifestEntry).use { stream ->
                        readStreamBounded(stream, budget, "world.json")
                    }
                val manifest = WorldManifest.fromJson(Json.parse(manifestBytes.decodeToString()))
                val scene =
                    entriesByPath["scene.json"]?.let { sceneEntry ->
                        val sceneBytes =
                            zipFile.getInputStream(sceneEntry).use { stream ->
                                readStreamBounded(stream, budget, "scene.json")
                            }
                        WorldScene.fromJson(Json.parse(sceneBytes.decodeToString()))
                    } ?: WorldScene()

                return LpWorldArchive(
                    zipFile = zipFile,
                    manifest = manifest,
                    scene = scene,
                    entrySizes = entrySizes,
                    entriesByPath = entriesByPath,
                    limits = limits,
                    archiveFileBytes = archiveFileBytes,
                )
            } catch (t: Throwable) {
                try {
                    zipFile.close()
                } catch (_: Throwable) {
                    // Preserve original failure.
                }
                throw t
            }
        }

        private fun readUpToBounded(
            stream: InputStream,
            dest: ByteArray,
            offset: Int,
            length: Int,
            budget: ArchiveBudget,
        ): Int {
            var total = 0
            while (total < length) {
                val n = stream.read(dest, offset + total, length - total)
                if (n < 0) break
                if (n == 0) continue
                budget.addDecompressedBytes(n.toLong())
                total += n
            }
            return total
        }

        internal fun measureEntrySizeBounded(
            zipFile: ZipFile,
            entry: ZipEntry,
            entryName: String,
            budget: ArchiveBudget,
            buf: ByteArray,
        ): Long {
            var total = 0L
            zipFile.getInputStream(entry).use { stream ->
                while (true) {
                    val n = stream.read(buf)
                    if (n < 0) break
                    if (n == 0) continue
                    total += n.toLong()
                    if (total > budget.limits.maxEntryBytes) {
                        throw IllegalArgumentException(
                            "archive entry '$entryName' exceeds max entry size (${budget.limits.maxEntryBytes} bytes)",
                        )
                    }
                    budget.addDecompressedBytes(n.toLong())
                }
            }
            return total
        }
    }
}

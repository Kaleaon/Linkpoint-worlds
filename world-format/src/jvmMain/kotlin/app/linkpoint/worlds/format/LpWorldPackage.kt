package app.linkpoint.worlds.format

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.File
import java.io.InputStream
import java.io.OutputStream
import java.nio.file.Path
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipInputStream
import java.util.zip.ZipOutputStream

internal const val STREAM_COPY_BUFFER_BYTES = 65_536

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
) : Closeable {
    val hasMapTile: Boolean get() = entrySizes.containsKey("map.png")

    val terrainSamples: Int? get() = entrySizes["terrain/heightmap.r32"]?.let { (it / 4L).toInt() }

    fun assetIds(): Set<String> =
        entrySizes.keys
            .filter { it.startsWith("assets/") }
            .map { it.removePrefix("assets/").substringBefore('.').substringBefore('/') }
            .toSet()

    fun contents(): PackageContents =
        PackageContents(
            manifest = manifest,
            scene = scene,
            assetIds = assetIds(),
            entrySizes = entrySizes,
            hasMapTile = hasMapTile,
            terrainSamples = terrainSamples,
        )

    fun validate(): ValidationReport = WorldValidator.validate(contents())

    fun openEntry(path: String): InputStream? {
        val normalized = validateEntryPath(path)
        val entry = entriesByPath[normalized] ?: return null
        return zipFile.getInputStream(entry)
    }

    override fun close() {
        zipFile.close()
    }

    companion object {
        fun open(path: Path): LpWorldArchive = open(path.toFile())

        fun open(file: File): LpWorldArchive {
            val zipFile = ZipFile(file)
            try {
                val entriesByPath = LinkedHashMap<String, ZipEntry>()
                val entrySizes = LinkedHashMap<String, Long>()
                var scratchBuf: ByteArray? = null

                val enumEntries = zipFile.entries()
                while (enumEntries.hasMoreElements()) {
                    val entry = enumEntries.nextElement()
                    if (!entry.isDirectory) {
                        val name = validateEntryPath(entry.name)
                        entriesByPath[name] = entry
                        if (name != "world.json" && name != "scene.json") {
                            val size =
                                if (entry.size >= 0L) {
                                    entry.size
                                } else {
                                    val buf = scratchBuf ?: ByteArray(STREAM_COPY_BUFFER_BYTES).also { scratchBuf = it }
                                    measureEntrySize(zipFile, entry, buf)
                                }
                            entrySizes[name] = size
                        }
                    }
                }

                val manifestEntry =
                    entriesByPath["world.json"]
                        ?: throw IllegalArgumentException(".lpworld has no world.json")
                val manifest =
                    zipFile.getInputStream(manifestEntry).use { stream ->
                        WorldManifest.fromJson(Json.parse(stream.readBytes().decodeToString()))
                    }
                val scene =
                    entriesByPath["scene.json"]?.let { sceneEntry ->
                        zipFile.getInputStream(sceneEntry).use { stream ->
                            WorldScene.fromJson(Json.parse(stream.readBytes().decodeToString()))
                        }
                    } ?: WorldScene()

                return LpWorldArchive(
                    zipFile = zipFile,
                    manifest = manifest,
                    scene = scene,
                    entrySizes = entrySizes,
                    entriesByPath = entriesByPath,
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

        private fun measureEntrySize(
            zipFile: ZipFile,
            entry: ZipEntry,
            buf: ByteArray,
        ): Long {
            var total = 0L
            zipFile.getInputStream(entry).use { stream ->
                while (true) {
                    val n = stream.read(buf)
                    if (n < 0) break
                    total += n.toLong()
                }
            }
            return total
        }
    }
}

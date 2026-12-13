package app.linkpoint.worlds.format

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.util.zip.ZipEntry
import java.util.zip.ZipInputStream
import java.util.zip.ZipOutputStream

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
    fun assetIds(): Set<String> = entries.keys
        .filter { it.startsWith("assets/") }
        .map { it.removePrefix("assets/").substringBefore('.').substringBefore('/') }
        .toSet()

    fun contents(): PackageContents = PackageContents(
        manifest = manifest,
        scene = scene,
        assetIds = assetIds(),
        entrySizes = entries.mapValues { it.value.size.toLong() },
        hasMapTile = entries.containsKey("map.png"),
        terrainSamples = entries["terrain/heightmap.r32"]?.let { it.size / 4 },
    )

    fun validate(): ValidationReport = WorldValidator.validate(contents())

    fun toBytes(): ByteArray {
        val out = ByteArrayOutputStream()
        ZipOutputStream(out).use { zip ->
            fun add(path: String, data: ByteArray) {
                val normalized = validateEntryPath(path)
                zip.putNextEntry(ZipEntry(normalized))
                zip.write(data)
                zip.closeEntry()
            }
            add("world.json", manifest.toJson().render().toByteArray(Charsets.UTF_8))
            add("scene.json", scene.toJson().render().toByteArray(Charsets.UTF_8))
            for ((path, data) in entries.toSortedMap()) add(path, data)
        }
        return out.toByteArray()
    }

    companion object {
        internal fun validateEntryPath(rawPath: String): String {
            val normalized = rawPath.replace('\\', '/')
            val segments = normalized.split('/')
            val valid = normalized.isNotEmpty() &&
                !normalized.startsWith("/") &&
                !normalized.endsWith("/") &&
                ':' !in normalized &&
                normalized.none { it.isISOControl() } &&
                segments.none { it.isEmpty() || it == "." || it == ".." }
            require(valid) { "unsafe package entry path: $rawPath" }
            return normalized
        }

        @JvmOverloads
        fun fromBytes(bytes: ByteArray, limits: ArchiveLimits = ArchiveLimits.DEFAULT): LpWorldPackage {
            val raw = LinkedHashMap<String, ByteArray>()
            var entryCount = 0
            var totalBytes = 0L
            ZipInputStream(ByteArrayInputStream(bytes)).use { zip ->
                var e = zip.nextEntry
                while (e != null) {
                    entryCount++
                    if (entryCount > limits.maxEntries) {
                        throw IllegalArgumentException(
                            "archive exceeds max entry count of ${limits.maxEntries}",
                        )
                    }
                    if (!e.isDirectory) {
                        val name = validateEntryPath(e.name)
                        val data = readBounded(
                            input = zip,
                            maxEntryBytes = limits.maxEntryBytes,
                            remainingTotalBytes = limits.maxTotalBytes - totalBytes,
                            entryName = name,
                            maxTotalBytes = limits.maxTotalBytes,
                        )
                        totalBytes += data.size
                        raw[name] = data
                    }
                    e = zip.nextEntry
                }
            }
            val manifestJson = raw.remove("world.json")
                ?: throw IllegalArgumentException(".lpworld has no world.json")
            val manifest = WorldManifest.fromJson(Json.parse(manifestJson.decodeToString()))
            val scene = raw.remove("scene.json")?.let { WorldScene.fromJson(Json.parse(it.decodeToString())) }
                ?: WorldScene()
            return LpWorldPackage(manifest, scene, raw)
        }
    }
}

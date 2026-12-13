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
        textureDimensions = entries
            .filterKeys { it.startsWith("assets/") }
            .mapNotNull { (path, data) -> TextureHeaderReader.readDimensions(data)?.let { path to it } }
            .toMap(),
    )

    fun validate(): ValidationReport = WorldValidator.validate(contents())

    fun toBytes(): ByteArray {
        val out = ByteArrayOutputStream()
        ZipOutputStream(out).use { zip ->
            fun add(path: String, data: ByteArray) {
                zip.putNextEntry(ZipEntry(path))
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
        fun fromBytes(bytes: ByteArray): LpWorldPackage {
            val raw = LinkedHashMap<String, ByteArray>()
            ZipInputStream(ByteArrayInputStream(bytes)).use { zip ->
                var e = zip.nextEntry
                while (e != null) {
                    if (!e.isDirectory) {
                        val name = e.name.replace('\\', '/')
                        require(!name.startsWith("/") && !name.split('/').contains("..")) {
                            "unsafe package entry path: ${e.name}"
                        }
                        raw[name] = zip.readBytes()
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

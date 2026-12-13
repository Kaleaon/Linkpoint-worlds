package app.linkpoint.worlds.format

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.EOFException
import java.io.InputStream
import java.io.OutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.UUID
import java.util.zip.GZIPInputStream
import java.util.zip.GZIPOutputStream
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream

/**
 * Explicit account of everything an import/export could not carry.
 * The rule from docs/WORLD-FORMAT.md: never silent drops.
 */
data class LossReport(val entries: List<String>) {
    fun render(): String =
        if (entries.isEmpty()) "loss report: nothing dropped"
        else entries.joinToString("\n", prefix = "loss report (${entries.size}):\n") { "  - $it" }
}

data class OarImportResult(val pkg: LpWorldPackage, val loss: LossReport)

/**
 * OpenSim .oar (tar.gz: archive.xml, objects/ SceneObjectGroup XML,
 * assets/ uuid_type files, landdata/ XML, terrains/ .r32) <-> classic
 * .lpworld. Structured fields are mapped; opaque blobs (TextureEntry,
 * ExtraParams, ParticleSystem) are preserved verbatim as base64; anything
 * else is named in the loss report.
 */
object OarImporter {

    private val ZERO_BLOCK_512 = ByteArray(512)
    private val ZERO_BLOCK_1024 = ByteArray(1024)

    fun importOar(bytes: ByteArray, title: String, id: String = UUID.randomUUID().toString()): OarImportResult {
        val entries = LinkedHashMap<String, ByteArray>()
        val (manifest, scene, loss) = streamOarEntries(
            input = ByteArrayInputStream(bytes),
            title = title,
            id = id,
            onBinaryEntry = { zipPath, size, stream ->
                val data = readBoundedBytes(stream, size)
                entries[zipPath] = data
                data.size.toLong()
            },
        )
        return OarImportResult(LpWorldPackage(manifest, scene, entries), loss)
    }

    /** Stream an OpenSim .oar directly into a .lpworld zip stream without buffering asset payloads in RAM. */
    fun importOar(
        input: InputStream,
        output: OutputStream,
        title: String,
        id: String = UUID.randomUUID().toString(),
    ): LossReport {
        val copyBuf = ByteArray(STREAM_COPY_BUFFER_BYTES)
        val writtenEntries = HashSet<String>()
        lateinit var report: LossReport
        ZipOutputStream(NonClosingOutputStream(output)).use { zip ->
            val (manifest, scene, loss) = streamOarEntries(
                input = input,
                title = title,
                id = id,
                onBinaryEntry = { zipPath, _, stream ->
                    val safePath = validateEntryPath(zipPath)
                    if (writtenEntries.add(safePath)) {
                        zip.putNextEntry(ZipEntry(safePath))
                        val written = copyStream(stream, zip, copyBuf)
                        zip.closeEntry()
                        written
                    } else {
                        drainStream(stream, copyBuf)
                    }
                },
            )
            zip.putNextEntry(ZipEntry("world.json"))
            zip.write(manifest.toJson().render().toByteArray(Charsets.UTF_8))
            zip.closeEntry()

            zip.putNextEntry(ZipEntry("scene.json"))
            zip.write(scene.toJson().render().toByteArray(Charsets.UTF_8))
            zip.closeEntry()

            report = loss
        }
        return report
    }

    private fun streamOarEntries(
        input: InputStream,
        title: String,
        id: String,
        onBinaryEntry: (zipPath: String, size: Long, stream: InputStream) -> Long,
    ): Triple<WorldManifest, WorldScene, LossReport> {
        val loss = mutableListOf<String>()
        val objects = mutableListOf<WorldObject>()
        val parcels = mutableListOf<Parcel>()
        var terrainSamples: Int? = null
        var regionSize = listOf(256, 256)

        forEachTarGzEntry(input) { path, size, stream ->
            when {
                path == "archive.xml" -> {
                    val xml = readBoundedBytes(stream, size).decodeToString()
                    // Varregion archives declare size in region_info in newer OpenSim.
                    val sizeX = tag(xml, "size_x")?.toIntOrNull()
                    val sizeY = tag(xml, "size_y")?.toIntOrNull()
                    if (sizeX != null && sizeY != null) regionSize = listOf(sizeX, sizeY)
                }
                path.startsWith("objects/") && path.endsWith(".xml") -> {
                    objects += parseObjectGroup(readBoundedBytes(stream, size).decodeToString(), path, loss)
                }
                path.startsWith("assets/") -> {
                    val file = path.removePrefix("assets/")
                    val assetId = file.substringBefore('_')
                    onBinaryEntry("assets/$assetId", size, stream)
                    if (!file.contains('_')) loss += "asset '$file' has no <uuid>_<type> name; stored under '$assetId'"
                }
                path.startsWith("terrains/") && path.endsWith(".r32") -> {
                    val byteCount = onBinaryEntry("terrain/heightmap.r32", size, stream)
                    val samples = (byteCount / 4L).toInt()
                    terrainSamples = samples
                    // .r32 is square float32; derive region size when archive.xml didn't say.
                    val side = kotlin.math.sqrt(samples.toDouble()).toInt()
                    if (side * side == samples && side > 0) regionSize = listOf(side, side)
                }
                path.startsWith("landdata/") && path.endsWith(".xml") -> {
                    val xml = readBoundedBytes(stream, size).decodeToString()
                    parcels += Parcel(
                        id = tag(xml, "GlobalID") ?: path,
                        name = unescape(tag(xml, "Name") ?: ""),
                        description = unescape(tag(xml, "Description") ?: ""),
                    )
                    for (dropped in listOf("MediaURL", "MusicURL", "Bitmap", "OwnerID")) {
                        if (tag(xml, dropped)?.isNotEmpty() == true) {
                            loss += "parcel ${tag(xml, "Name") ?: path}: $dropped not carried into .lpworld v1"
                        }
                    }
                }
                path.startsWith("settings/") || path.startsWith("estates/") ->
                    loss += "$path: region/estate settings not carried into .lpworld v1"
                else -> loss += "$path: unrecognized .oar entry, not carried"
            }
        }
        if (terrainSamples == null) loss += "no terrains/*.r32 in archive; world has no heightmap (host will use flat terrain)"

        val manifest = WorldManifest(
            id = id,
            kind = WorldKind.CLASSIC,
            title = title,
            description = "Imported from OpenSim .oar",
            spawn = Spawn(
                listOf(regionSize[0] / 2.0, regionSize[1] / 2.0, 25.0),
                listOf(regionSize[0] / 2.0 + 1.0, regionSize[1] / 2.0, 25.0),
            ),
            classic = ClassicSpec(regionSize = regionSize),
        )
        return Triple(manifest, WorldScene(objects, parcels), LossReport(loss))
    }

    /** Export a classic package back to .oar; losses named, never silent. */
    fun exportOar(pkg: LpWorldPackage): Pair<ByteArray, LossReport> {
        val out = ByteArrayOutputStream()
        val loss = exportOar(pkg, out)
        return out.toByteArray() to loss
    }

    /** Stream a classic in-memory package directly to a .oar tar.gz OutputStream. */
    fun exportOar(pkg: LpWorldPackage, output: OutputStream): LossReport =
        exportOarStreaming(
            manifest = pkg.manifest,
            scene = pkg.scene,
            entryPaths = pkg.entries.keys,
            writeEntry = { sourcePath, tarPath, tar ->
                tar.add(tarPath, pkg.entries.getValue(sourcePath))
            },
            output = output,
        )

    /** Stream a lazy ZipFile-backed classic archive directly to a .oar tar.gz OutputStream. */
    fun exportOar(archive: LpWorldArchive, output: OutputStream): LossReport =
        exportOarStreaming(
            manifest = archive.manifest,
            scene = archive.scene,
            entryPaths = archive.entrySizes.keys,
            writeEntry = { sourcePath, tarPath, tar ->
                val size = archive.entrySizes.getValue(sourcePath)
                val stream = archive.openEntry(sourcePath)
                    ?: throw IllegalStateException("missing archive entry: $sourcePath")
                stream.use { tar.add(tarPath, size, it) }
            },
            output = output,
        )

    private fun exportOarStreaming(
        manifest: WorldManifest,
        scene: WorldScene,
        entryPaths: Iterable<String>,
        writeEntry: (sourcePath: String, tarPath: String, tar: TarWriter) -> Unit,
        output: OutputStream,
    ): LossReport {
        require(manifest.kind == WorldKind.CLASSIC) { "only classic worlds export to .oar" }
        val loss = mutableListOf<String>()
        val c = manifest.classic ?: ClassicSpec()
        GZIPOutputStream(NonClosingOutputStream(output), STREAM_COPY_BUFFER_BYTES).use { gz ->
            val tar = TarWriter(gz)
            tar.add(
                "archive.xml",
                ("<archive major_version=\"0\" minor_version=\"8\"><creation_info>" +
                    "<datetime>${System.currentTimeMillis() / 1000}</datetime><id>${manifest.id}</id></creation_info>" +
                    "<region_info><is_megaregion>false</is_megaregion>" +
                    "<size_x>${c.regionSize[0]}</size_x><size_y>${c.regionSize[1]}</size_y></region_info></archive>")
                    .toByteArray(),
            )
            val roots = scene.objects.filter { it.parentId.isEmpty() }
            val children = scene.objects.filter { it.parentId.isNotEmpty() }.groupBy { it.parentId }
            for (root in roots) {
                val group = buildString {
                    append("<?xml version=\"1.0\" encoding=\"utf-8\"?><SceneObjectGroup><RootPart>")
                    append(partXml(root, isRoot = true))
                    append("</RootPart>")
                    val kids = children[root.id].orEmpty()
                    if (kids.isEmpty()) append("<OtherParts />") else {
                        append("<OtherParts>")
                        for (kid in kids) append("<Part>").append(partXml(kid, isRoot = false)).append("</Part>")
                        append("</OtherParts>")
                    }
                    append("</SceneObjectGroup>")
                }
                val safe = root.name.replace(Regex("[^A-Za-z0-9_-]"), "_")
                tar.add("objects/${safe}_${root.position[0].toInt()}-${root.position[1].toInt()}-${root.position[2].toInt()}__${root.id}.xml", group.toByteArray())
            }
            for (path in entryPaths) {
                when {
                    path.startsWith("assets/") -> {
                        val assetId = path.removePrefix("assets/")
                        // Type/extension were normalized away on import; OpenSim
                        // keys assets by UUID, the suffix is advisory.
                        writeEntry(path, "assets/${assetId}_asset.bin", tar)
                        loss += "asset $assetId exported as ${assetId}_asset.bin (original type suffix not preserved in .lpworld v1)"
                    }
                    path == "terrain/heightmap.r32" -> writeEntry(path, "terrains/terrain.r32", tar)
                    path == "map.png" -> loss += "map.png has no .oar equivalent; not exported"
                    else -> loss += "$path not exported to .oar"
                }
            }
            for (p in scene.parcels) {
                tar.add(
                    "landdata/${p.id}.xml",
                    ("<?xml version=\"1.0\" encoding=\"utf-8\"?><LandData><GlobalID>${p.id}</GlobalID>" +
                        "<Name>${escape(p.name)}</Name><Description>${escape(p.description)}</Description></LandData>")
                        .toByteArray(),
                )
                loss += "parcel '${p.name}' exported with name/description only (bitmap, media, owner were not in .lpworld v1)"
            }
            tar.finish()
        }
        return LossReport(loss)
    }

    // --- SceneObjectGroup XML (the subset .lpworld v1 maps) ---

    private fun parseObjectGroup(xml: String, path: String, loss: MutableList<String>): List<WorldObject> {
        val parts = mutableListOf<Pair<String, Boolean>>() // xml, isRoot
        val rootXml = between(xml, "<RootPart>", "</RootPart>")
        if (rootXml != null) parts += rootXml to true
        val other = between(xml, "<OtherParts>", "</OtherParts>") ?: ""
        var rest = other
        while (true) {
            val part = between(rest, "<Part>", "</Part>") ?: break
            parts += part to false
            rest = rest.substringAfter("</Part>")
        }
        if (parts.isEmpty()) {
            loss += "$path: no SceneObjectPart found; object not imported"
            return emptyList()
        }
        val rootId = guid(parts.first().first, "UUID") ?: ""
        return parts.map { (part, isRoot) ->
            val name = unescape(tag(part, "Name") ?: "")
            if (part.contains("<TaskInventory>") && !part.contains("<TaskInventory />")) {
                loss += "object '$name': task inventory (scripts/contents) not carried into .lpworld v1"
            }
            val sculptTex = guid(part, "SculptTexture") ?: ""
            val sound = guid(part, "SoundID") ?: ""
            val refs = mutableListOf<String>()
            if (sculptTex.isNotEmpty() && sculptTex != WorldValidator.ZERO_UUID) refs += sculptTex
            if (sound.isNotEmpty() && sound != WorldValidator.ZERO_UUID) refs += sound
            // TextureEntry asset UUIDs are inside the opaque blob; the blob
            // is preserved verbatim and the host resolves them at serve time.
            WorldObject(
                id = guid(part, "UUID") ?: UUID.randomUUID().toString(),
                name = name,
                position = vec(part, if (isRoot) "GroupPosition" else "OffsetPosition"),
                rotation = quat(part, "RotationOffset"),
                scale = vec(part, "Scale", listOf(1.0, 1.0, 1.0)),
                linkNum = tag(part, "LinkNum")?.toIntOrNull() ?: 0,
                parentId = if (isRoot) "" else rootId,
                profileCurve = tag(part, "ProfileCurve")?.toIntOrNull() ?: 1,
                pathCurve = tag(part, "PathCurve")?.toIntOrNull() ?: 16,
                sculptTexture = sculptTex,
                sculptType = tag(part, "SculptType")?.toIntOrNull() ?: 0,
                textureEntry = tag(part, "TextureEntry") ?: "",
                extraParams = tag(part, "ExtraParams") ?: "",
                particleSystem = tag(part, "ParticleSystem") ?: "",
                text = unescape(tag(part, "Text") ?: ""),
                soundId = sound,
                assetRefs = refs,
            )
        }
    }

    private fun partXml(o: WorldObject, isRoot: Boolean): String = buildString {
        append("<SceneObjectPart xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\">")
        append("<UUID><Guid>${o.id}</Guid></UUID><Name>${escape(o.name)}</Name>")
        append(vecXml("GroupPosition", o.position))
        append(vecXml("OffsetPosition", o.position))
        append("<RotationOffset><X>${o.rotation[0]}</X><Y>${o.rotation[1]}</Y><Z>${o.rotation[2]}</Z><W>${o.rotation[3]}</W></RotationOffset>")
        append("<LinkNum>${o.linkNum}</LinkNum>")
        append("<Shape><ProfileCurve>${o.profileCurve}</ProfileCurve><PathCurve>${o.pathCurve}</PathCurve>")
        if (o.textureEntry.isNotEmpty()) append("<TextureEntry>${o.textureEntry}</TextureEntry>")
        if (o.extraParams.isNotEmpty()) append("<ExtraParams>${o.extraParams}</ExtraParams>")
        append("<SculptTexture><Guid>${o.sculptTexture.ifEmpty { WorldValidator.ZERO_UUID }}</Guid></SculptTexture>")
        append("<SculptType>${o.sculptType}</SculptType></Shape>")
        append(vecXml("Scale", o.scale))
        if (o.text.isNotEmpty()) append("<Text>${escape(o.text)}</Text>")
        if (o.particleSystem.isNotEmpty()) append("<ParticleSystem>${o.particleSystem}</ParticleSystem>")
        if (o.soundId.isNotEmpty()) append("<SoundID><Guid>${o.soundId}</Guid></SoundID>")
        append("</SceneObjectPart>")
    }

    // --- tiny XML helpers (elements are machine-generated, no namespaces in tags we read) ---

    private fun tag(xml: String, name: String): String? =
        Regex("<$name>(.*?)</$name>", RegexOption.DOT_MATCHES_ALL).find(xml)?.groupValues?.get(1)?.trim()

    private fun guid(xml: String, name: String): String? {
        val inner = tag(xml, name) ?: return null
        return tag(inner, "Guid") ?: inner.takeIf { it.isNotEmpty() }
    }

    private fun between(s: String, open: String, close: String): String? {
        val a = s.indexOf(open); if (a < 0) return null
        val b = s.indexOf(close, a + open.length); if (b < 0) return null
        return s.substring(a + open.length, b)
    }

    private fun vec(xml: String, name: String, fallback: List<Double> = listOf(0.0, 0.0, 0.0)): List<Double> {
        val inner = tag(xml, name) ?: return fallback
        val x = tag(inner, "X")?.toDoubleOrNull(); val y = tag(inner, "Y")?.toDoubleOrNull(); val z = tag(inner, "Z")?.toDoubleOrNull()
        return if (x != null && y != null && z != null) listOf(x, y, z) else fallback
    }

    private fun quat(xml: String, name: String): List<Double> {
        val inner = tag(xml, name) ?: return listOf(0.0, 0.0, 0.0, 1.0)
        val x = tag(inner, "X")?.toDoubleOrNull(); val y = tag(inner, "Y")?.toDoubleOrNull()
        val z = tag(inner, "Z")?.toDoubleOrNull(); val w = tag(inner, "W")?.toDoubleOrNull()
        return if (x != null && y != null && z != null && w != null) listOf(x, y, z, w) else listOf(0.0, 0.0, 0.0, 1.0)
    }

    private fun vecXml(name: String, v: List<Double>) =
        "<$name><X>${v[0]}</X><Y>${v[1]}</Y><Z>${v[2]}</Z></$name>"

    private fun escape(s: String) = s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
    private fun unescape(s: String) = s.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")

    // --- tar.gz streaming ---

    internal fun forEachTarGzEntry(
        input: InputStream,
        onEntry: (name: String, size: Long, stream: InputStream) -> Unit,
    ) {
        val header = ByteArray(512)
        val skipBuf = ByteArray(STREAM_COPY_BUFFER_BYTES)
        GZIPInputStream(NonClosingInputStream(input), STREAM_COPY_BUFFER_BYTES).use { gz ->
            while (true) {
                val read = readExactOrEof(gz, header, 0, 512)
                if (read < 512) break
                if (header.all { it == 0.toByte() }) break
                val name = header.decodeToString(0, 100).trimEnd('\u0000').trim()
                val prefix = header.decodeToString(345, 500).trimEnd('\u0000').trim()
                val sizeText = header.decodeToString(124, 136).trimEnd('\u0000').trim()
                val size = (sizeText.toLongOrNull(8) ?: 0L).coerceAtLeast(0L)
                val type = header[156].toInt().toChar()

                val entryStream = BoundedInputStream(gz, size)
                if (name.isNotEmpty() && (type == '0' || type == '\u0000')) {
                    val full = if (prefix.isNotEmpty()) "$prefix/$name" else name
                    onEntry(full, size, entryStream)
                }
                // Drain any unread bytes of this entry and skip 512-byte tar alignment padding.
                drainStream(entryStream, skipBuf)
                val pad = ((512L - (size % 512L)) % 512L).toInt()
                if (pad > 0) {
                    discardExact(gz, pad, skipBuf)
                }
            }
        }
    }

    internal fun readTarGz(bytes: ByteArray): List<Pair<String, ByteArray>> {
        val out = mutableListOf<Pair<String, ByteArray>>()
        forEachTarGzEntry(ByteArrayInputStream(bytes)) { name, size, stream ->
            out += name to readBoundedBytes(stream, size)
        }
        return out
    }

    private class BoundedInputStream(
        private val delegate: InputStream,
        private var remaining: Long,
    ) : InputStream() {
        override fun read(): Int {
            if (remaining <= 0L) return -1
            val b = delegate.read()
            if (b >= 0) remaining--
            return b
        }

        override fun read(b: ByteArray, off: Int, len: Int): Int {
            if (len == 0) return 0
            if (remaining <= 0L) return -1
            val toRead = minOf(len.toLong(), remaining).toInt()
            val n = delegate.read(b, off, toRead)
            if (n > 0) remaining -= n.toLong()
            return n
        }

        override fun available(): Int = minOf(delegate.available().toLong(), remaining).toInt()

        override fun close() {
            // Do not close the underlying GZIPInputStream; caller owns tar stream lifecycle.
        }
    }

    private fun readExactOrEof(stream: InputStream, buf: ByteArray, off: Int, len: Int): Int {
        var total = 0
        while (total < len) {
            val n = stream.read(buf, off + total, len - total)
            if (n < 0) break
            total += n
        }
        return total
    }

    private fun discardExact(stream: InputStream, count: Int, scratch: ByteArray) {
        var remaining = count
        while (remaining > 0) {
            val n = stream.read(scratch, 0, minOf(remaining, scratch.size))
            if (n < 0) break
            remaining -= n
        }
    }

    private fun copyStream(input: InputStream, output: OutputStream, buf: ByteArray): Long {
        var total = 0L
        while (true) {
            val n = input.read(buf)
            if (n < 0) break
            output.write(buf, 0, n)
            total += n.toLong()
        }
        return total
    }

    private fun drainStream(input: InputStream, buf: ByteArray): Long {
        var total = 0L
        while (true) {
            val n = input.read(buf)
            if (n < 0) break
            total += n.toLong()
        }
        return total
    }

    private fun readBoundedBytes(stream: InputStream, expectedSize: Long): ByteArray {
        if (expectedSize <= 0L) return ByteArray(0)
        require(expectedSize <= Int.MAX_VALUE) { "entry too large to buffer in memory: $expectedSize bytes" }
        val target = ByteArray(expectedSize.toInt())
        val read = readExactOrEof(stream, target, 0, target.size)
        return if (read == target.size) target else target.copyOf(read)
    }

    internal class TarWriter(private val out: OutputStream) : Closeable {
        private var finished = false
        private val copyBuf = ByteArray(STREAM_COPY_BUFFER_BYTES)

        /** In-memory convenience constructor for small archives and tests. */
        constructor() : this(ByteArrayOutputStream())

        fun add(name: String, data: ByteArray) {
            writeHeader(name, data.size.toLong())
            out.write(data)
            writePadding(data.size.toLong())
        }

        fun add(name: String, size: Long, input: InputStream) {
            require(size >= 0L) { "tar entry size must be non-negative: $size" }
            writeHeader(name, size)
            var remaining = size
            while (remaining > 0L) {
                val toRead = minOf(remaining, copyBuf.size.toLong()).toInt()
                val read = input.read(copyBuf, 0, toRead)
                if (read < 0) {
                    throw EOFException("unexpected EOF while writing tar entry '$name' ($remaining bytes remaining)")
                }
                out.write(copyBuf, 0, read)
                remaining -= read.toLong()
            }
            writePadding(size)
        }

        private fun writeHeader(fullName: String, size: Long) {
            val h = ByteArray(512)
            fun put(off: Int, s: String) { s.toByteArray().copyInto(h, off) }
            val nameBytes = fullName.toByteArray()
            if (nameBytes.size <= 100) {
                nameBytes.copyInto(h, 0)
            } else {
                val splitIdx = fullName.lastIndexOf('/')
                require(splitIdx > 0) { "tar entry name exceeds 100 bytes without '/' separator: $fullName" }
                val prefixBytes = fullName.substring(0, splitIdx).toByteArray()
                val baseBytes = fullName.substring(splitIdx + 1).toByteArray()
                require(prefixBytes.size <= 155 && baseBytes.size <= 100) {
                    "tar entry name exceeds ustar limits: $fullName"
                }
                baseBytes.copyInto(h, 0)
                prefixBytes.copyInto(h, 345)
            }
            put(100, "0000644\u0000"); put(108, "0000000\u0000"); put(116, "0000000\u0000")
            put(124, "%011o\u0000".format(size)); put(136, "%011o\u0000".format(System.currentTimeMillis() / 1000))
            h[156] = '0'.code.toByte(); put(257, "ustar\u000000")
            for (i in 148 until 156) h[i] = ' '.code.toByte()
            put(148, "%06o\u0000 ".format(h.sumOf { it.toInt() and 0xFF }))
            out.write(h)
        }

        private fun writePadding(size: Long) {
            val pad = ((512L - (size % 512L)) % 512L).toInt()
            if (pad > 0) out.write(ZERO_BLOCK_512, 0, pad)
        }

        fun finish(): ByteArray {
            if (!finished) {
                out.write(ZERO_BLOCK_1024)
                out.flush()
                finished = true
            }
            return (out as? ByteArrayOutputStream)?.toByteArray() ?: ByteArray(0)
        }

        override fun close() {
            finish()
            out.close()
        }
    }

    /** Float32 heightmap helper for tests/host: row-major, little-endian (OpenSim .r32). */
    fun heightmapBytes(samples: FloatArray): ByteArray {
        val buf = ByteBuffer.allocate(samples.size * 4).order(ByteOrder.LITTLE_ENDIAN)
        samples.forEach { buf.putFloat(it) }
        return buf.array()
    }
}

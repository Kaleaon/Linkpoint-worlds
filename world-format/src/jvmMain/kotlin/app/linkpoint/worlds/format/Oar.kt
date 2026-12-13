package app.linkpoint.worlds.format

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.UUID
import java.util.zip.GZIPInputStream
import java.util.zip.GZIPOutputStream
import javax.xml.stream.XMLOutputFactory
import javax.xml.stream.XMLStreamWriter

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

    fun importOar(bytes: ByteArray, title: String, id: String = UUID.randomUUID().toString()): OarImportResult {
        val loss = mutableListOf<String>()
        val files = readTarGz(bytes)
        val objects = mutableListOf<WorldObject>()
        val parcels = mutableListOf<Parcel>()
        val entries = LinkedHashMap<String, ByteArray>()
        var terrainSamples: Int? = null
        var regionSize = listOf(256, 256)

        for ((path, data) in files) {
            when {
                path == "archive.xml" -> {
                    val xml = data.decodeToString()
                    // Varregion archives declare size in region_info in newer OpenSim.
                    val sizeX = tag(xml, "size_x")?.toIntOrNull()
                    val sizeY = tag(xml, "size_y")?.toIntOrNull()
                    if (sizeX != null && sizeY != null) regionSize = listOf(sizeX, sizeY)
                }
                path.startsWith("objects/") && path.endsWith(".xml") -> {
                    objects += parseObjectGroup(data.decodeToString(), path, loss)
                }
                path.startsWith("assets/") -> {
                    val file = path.removePrefix("assets/")
                    val assetId = file.substringBefore('_')
                    entries["assets/$assetId"] = data
                    if (!file.contains('_')) loss += "asset '$file' has no <uuid>_<type> name; stored under '$assetId'"
                }
                path.startsWith("terrains/") && path.endsWith(".r32") -> {
                    entries["terrain/heightmap.r32"] = data
                    terrainSamples = data.size / 4
                    // .r32 is square float32; derive region size when archive.xml didn't say.
                    val side = kotlin.math.sqrt(terrainSamples.toDouble()).toInt()
                    if (side * side == terrainSamples && side > 0) regionSize = listOf(side, side)
                }
                path.startsWith("landdata/") && path.endsWith(".xml") -> {
                    val xml = data.decodeToString()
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
        return OarImportResult(LpWorldPackage(manifest, WorldScene(objects, parcels), entries), LossReport(loss))
    }

    /** Export a classic package back to .oar; losses named, never silent. */
    fun exportOar(pkg: LpWorldPackage): Pair<ByteArray, LossReport> {
        require(pkg.manifest.kind == WorldKind.CLASSIC) { "only classic worlds export to .oar" }
        val loss = mutableListOf<String>()
        val tar = TarWriter()
        val c = pkg.manifest.classic ?: ClassicSpec()
        tar.add(
            "archive.xml",
            writeXmlBytes(includeDeclaration = false) {
                writeStartElement("archive")
                writeAttribute("major_version", "0")
                writeAttribute("minor_version", "8")
                element("creation_info") {
                    textElement("datetime", (System.currentTimeMillis() / 1000).toString())
                    textElement("id", pkg.manifest.id)
                }
                element("region_info") {
                    textElement("is_megaregion", "false")
                    textElement("size_x", c.regionSize[0].toString())
                    textElement("size_y", c.regionSize[1].toString())
                }
                writeEndElement()
            },
        )
        val roots = pkg.scene.objects.filter { it.parentId.isEmpty() }
        val children = pkg.scene.objects.filter { it.parentId.isNotEmpty() }.groupBy { it.parentId }
        for (root in roots) {
            val group = writeXmlBytes(includeDeclaration = true) {
                element("SceneObjectGroup") {
                    element("RootPart") {
                        writePartXml(root)
                    }
                    val kids = children[root.id].orEmpty()
                    if (kids.isEmpty()) {
                        writeEmptyElement("OtherParts")
                    } else {
                        element("OtherParts") {
                            for (kid in kids) {
                                element("Part") {
                                    writePartXml(kid)
                                }
                            }
                        }
                    }
                }
            }
            val safeName = sanitizeFilename(root.name, maxLen = 32)
            val safeId = sanitizeFilename(root.id, maxLen = 40)
            tar.add(
                "objects/${safeName}_${root.position[0].toInt()}-${root.position[1].toInt()}-${root.position[2].toInt()}__${safeId}.xml",
                group,
            )
        }
        for ((path, data) in pkg.entries) {
            when {
                path.startsWith("assets/") -> {
                    val assetId = path.removePrefix("assets/")
                    // Type/extension were normalized away on import; OpenSim
                    // keys assets by UUID, the suffix is advisory.
                    tar.add("assets/${assetId}_asset.bin", data)
                    loss += "asset $assetId exported as ${assetId}_asset.bin (original type suffix not preserved in .lpworld v1)"
                }
                path == "terrain/heightmap.r32" -> tar.add("terrains/terrain.r32", data)
                path == "map.png" -> loss += "map.png has no .oar equivalent; not exported"
                else -> loss += "$path not exported to .oar"
            }
        }
        for (p in pkg.scene.parcels) {
            val safeParcelId = sanitizeFilename(p.id, maxLen = 64).ifEmpty { "parcel" }
            tar.add(
                "landdata/$safeParcelId.xml",
                writeXmlBytes(includeDeclaration = true) {
                    element("LandData") {
                        textElement("GlobalID", p.id)
                        textElement("Name", p.name)
                        textElement("Description", p.description)
                    }
                },
            )
            loss += "parcel '${p.name}' exported with name/description only (bitmap, media, owner were not in .lpworld v1)"
        }
        val out = ByteArrayOutputStream()
        GZIPOutputStream(out).use { it.write(tar.finish()) }
        return out.toByteArray() to LossReport(loss)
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

    private fun XMLStreamWriter.writePartXml(o: WorldObject) {
        writeStartElement("SceneObjectPart")
        writeNamespace("xsi", "http://www.w3.org/2001/XMLSchema-instance")
        writeNamespace("xsd", "http://www.w3.org/2001/XMLSchema")
        element("UUID") { textElement("Guid", o.id) }
        textElement("Name", o.name)
        vecElement("GroupPosition", o.position)
        vecElement("OffsetPosition", o.position)
        element("RotationOffset") {
            textElement("X", o.rotation[0].toString())
            textElement("Y", o.rotation[1].toString())
            textElement("Z", o.rotation[2].toString())
            textElement("W", o.rotation[3].toString())
        }
        textElement("LinkNum", o.linkNum.toString())
        element("Shape") {
            textElement("ProfileCurve", o.profileCurve.toString())
            textElement("PathCurve", o.pathCurve.toString())
            if (o.textureEntry.isNotEmpty()) textElement("TextureEntry", o.textureEntry)
            if (o.extraParams.isNotEmpty()) textElement("ExtraParams", o.extraParams)
            element("SculptTexture") { textElement("Guid", o.sculptTexture.ifEmpty { WorldValidator.ZERO_UUID }) }
            textElement("SculptType", o.sculptType.toString())
        }
        vecElement("Scale", o.scale)
        if (o.text.isNotEmpty()) textElement("Text", o.text)
        if (o.particleSystem.isNotEmpty()) textElement("ParticleSystem", o.particleSystem)
        if (o.soundId.isNotEmpty()) element("SoundID") { textElement("Guid", o.soundId) }
        writeEndElement()
    }

    private fun writeXmlBytes(
        includeDeclaration: Boolean = true,
        block: XMLStreamWriter.() -> Unit,
    ): ByteArray {
        val out = ByteArrayOutputStream()
        val writer = XMLOutputFactory.newInstance().createXMLStreamWriter(out, "UTF-8")
        try {
            if (includeDeclaration) {
                writer.writeStartDocument("utf-8", "1.0")
            }
            writer.block()
            if (includeDeclaration) {
                writer.writeEndDocument()
            }
            writer.flush()
        } finally {
            writer.close()
        }
        return out.toByteArray()
    }

    private fun XMLStreamWriter.element(name: String, block: XMLStreamWriter.() -> Unit) {
        writeStartElement(name)
        block()
        writeEndElement()
    }

    private fun XMLStreamWriter.textElement(name: String, value: String) {
        writeStartElement(name)
        writeCharacters(value)
        writeEndElement()
    }

    private fun XMLStreamWriter.vecElement(name: String, v: List<Double>) {
        element(name) {
            textElement("X", v[0].toString())
            textElement("Y", v[1].toString())
            textElement("Z", v[2].toString())
        }
    }

    private val safeFilenameRegex = Regex("[^A-Za-z0-9_-]")

    private fun sanitizeFilename(s: String, maxLen: Int): String =
        s.replace(safeFilenameRegex, "_").take(maxLen)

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

    private fun unescape(s: String) = s.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")

    // --- tar.gz ---

    internal fun readTarGz(bytes: ByteArray): List<Pair<String, ByteArray>> {
        val tar = GZIPInputStream(ByteArrayInputStream(bytes)).readBytes()
        val out = mutableListOf<Pair<String, ByteArray>>()
        var off = 0
        while (off + 512 <= tar.size) {
            val header = tar.copyOfRange(off, off + 512)
            if (header.all { it == 0.toByte() }) break
            val name = header.copyOfRange(0, 100).decodeToString().trimEnd('\u0000').trim()
            val prefix = header.copyOfRange(345, 500).decodeToString().trimEnd('\u0000').trim()
            val sizeText = header.copyOfRange(124, 136).decodeToString().trimEnd('\u0000').trim()
            val size = sizeText.toLongOrNull(8)?.toInt() ?: 0
            val type = header[156].toInt().toChar()
            val dataStart = off + 512
            if (name.isNotEmpty() && (type == '0' || type == '\u0000')) {
                val full = if (prefix.isNotEmpty()) "$prefix/$name" else name
                out += full to tar.copyOfRange(dataStart, minOf(dataStart + size, tar.size))
            }
            off = dataStart + ((size + 511) / 512) * 512
        }
        return out
    }

    internal class TarWriter {
        private val out = ByteArrayOutputStream()
        fun add(name: String, data: ByteArray) {
            val h = ByteArray(512)
            fun put(off: Int, s: String) { s.toByteArray().copyInto(h, off) }
            put(0, name); put(100, "0000644\u0000"); put(108, "0000000\u0000"); put(116, "0000000\u0000")
            put(124, "%011o\u0000".format(data.size)); put(136, "%011o\u0000".format(System.currentTimeMillis() / 1000))
            h[156] = '0'.code.toByte(); put(257, "ustar\u000000")
            for (i in 148 until 156) h[i] = ' '.code.toByte()
            put(148, "%06o\u0000 ".format(h.sumOf { it.toInt() and 0xFF }))
            out.write(h); out.write(data)
            out.write(ByteArray((512 - data.size % 512) % 512))
        }
        fun finish(): ByteArray { out.write(ByteArray(1024)); return out.toByteArray() }
    }

    /** Float32 heightmap helper for tests/host: row-major, little-endian (OpenSim .r32). */
    fun heightmapBytes(samples: FloatArray): ByteArray {
        val buf = ByteBuffer.allocate(samples.size * 4).order(ByteOrder.LITTLE_ENDIAN)
        samples.forEach { buf.putFloat(it) }
        return buf.array()
    }
}

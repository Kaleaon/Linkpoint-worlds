package app.linkpoint.worlds.format

import kotlin.math.abs
import kotlin.math.sqrt

enum class Severity { ERROR, WARNING }

data class ValidationIssue(val severity: Severity, val code: String, val message: String)

data class ValidationReport(val issues: List<ValidationIssue>) {
    val errors: List<ValidationIssue> get() = issues.filter { it.severity == Severity.ERROR }
    val warnings: List<ValidationIssue> get() = issues.filter { it.severity == Severity.WARNING }
    val ok: Boolean get() = errors.isEmpty()
    fun render(): String =
        if (issues.isEmpty()) "valid: no issues"
        else issues.joinToString("\n") { "${it.severity} ${it.code}: ${it.message}" }
}

/**
 * Everything the validator needs to know about a package without caring
 * whether it came from a .lpworld zip, an .oar import, or memory.
 */
data class PackageContents(
    val manifest: WorldManifest,
    val scene: WorldScene = WorldScene(),
    /** Asset ids present in the package (UUID or content hash). */
    val assetIds: Set<String> = emptySet(),
    /** Byte sizes by package path, for budget checks. */
    val entrySizes: Map<String, Long> = emptyMap(),
    val hasMapTile: Boolean = false,
    /** Classic terrain heightmap sample count, when present (256x256 = 65536). */
    val terrainSamples: Int? = null,
    /** Image texture dimensions (width to height) by package path, when known. */
    val textureDimensions: Map<String, Pair<Int, Int>> = emptyMap(),
)

/**
 * Viewer/grid limits for the glTF->llMesh/PBR transcoder and validator
 * (Joe's federated blueprint, Dec 11, 2026). Conversion notes that live
 * with the transcoder, not the validator: glTF V-axis inversion vs
 * Blinn-Phong, OpenGL Y+ normal maps, linear alpha.
 */
object ViewerLimits {
    const val MAX_MESH_EXTENT_SL = 64.0        // m, Second Life profile
    const val MAX_MESH_EXTENT_OPENSIM = 256.0  // m, OpenSim profile
    const val MIN_PART_SIZE = 0.01             // m
    const val MAX_VERTICES_PER_FACE = 65_534
    const val MAX_MATERIALS_PER_PART = 8
    const val MAX_LINKED_PARTS = 255           // < 256
    const val MAX_ASSET_BYTES = 52_428_800L    // < 50 MiB
    const val MAX_JOINT_WEIGHTS_PER_VERTEX = 4
    const val MAX_TEXTURE_DIMENSION = 2048
}

object WorldValidator {
    const val MAX_FACES_PER_OBJECT = 45
    const val MAX_PRIM_SCALE = ViewerLimits.MAX_MESH_EXTENT_SL
    /** Directory entries must stay listable on the flip-phone tier. */
    const val MAX_PACKAGE_BYTES_WARNING = 512L * 1024 * 1024

    fun validate(pkg: PackageContents): ValidationReport {
        val issues = mutableListOf<ValidationIssue>()
        fun err(code: String, msg: String) { issues += ValidationIssue(Severity.ERROR, code, msg) }
        fun warn(code: String, msg: String) { issues += ValidationIssue(Severity.WARNING, code, msg) }
        val m = pkg.manifest

        if (m.format != 1) err("format", "unsupported format ${m.format} (this reader understands 1)")
        if (m.id.isBlank()) err("id", "manifest id is blank")
        if (m.title.isBlank()) err("title", "manifest title is blank")
        if (m.license.isBlank()) warn("license", "no license declared; directory will show 'license unknown'")
        if (!pkg.hasMapTile) warn("map", "no map.png tile; directory/picker will show a placeholder")

        when (m.kind) {
            WorldKind.CLASSIC -> validateClassic(pkg, ::err, ::warn)
            WorldKind.MANIFOLD -> validateManifold(pkg, ::err, ::warn)
        }

        // Asset reference integrity: every reference resolves in-package or
        // is declared external. Never silently dangling.
        val known = pkg.assetIds + m.externalAssets.toSet()
        val refs = mutableSetOf<String>()
        for (o in pkg.scene.objects) {
            refs += o.assetRefs
            if (o.sculptTexture.isNotEmpty() && o.sculptTexture != ZERO_UUID) refs += o.sculptTexture
            if (o.soundId.isNotEmpty() && o.soundId != ZERO_UUID) refs += o.soundId
            if (o.textureEntry.isNotBlank()) {
                when (val decoded = TextureEntryDecoder.extractTextureIds(o.textureEntry)) {
                    is TextureEntryResult.Ok -> refs += decoded.textureIds
                    is TextureEntryResult.Invalid -> err("texture-entry", "'${o.name}' has malformed TextureEntry: ${decoded.reason}")
                }
            }
        }
        m.classic?.environment?.takeIf { UUID_RE.matches(it) }?.let { refs += it }
        for (ref in refs.sorted()) {
            if (ref !in known) err("asset-ref", "asset $ref is referenced but neither in the package nor declared external")
        }

        val total = pkg.entrySizes.values.sum()
        if (total > MAX_PACKAGE_BYTES_WARNING) {
            warn("size", "package is ${total / (1024 * 1024)} MiB; over the ${MAX_PACKAGE_BYTES_WARNING / (1024 * 1024)} MiB listing budget")
        }
        return ValidationReport(issues)
    }

    private fun validateClassic(
        pkg: PackageContents,
        err: (String, String) -> Unit,
        warn: (String, String) -> Unit,
    ) {
        val m = pkg.manifest
        val c = m.classic ?: run { err("classic", "kind=classic but no classic block"); return }
        val (sx, sy) = c.regionSize
        if (sx <= 0 || sy <= 0) err("region-size", "regionSize must be positive, was ${c.regionSize}")
        if (sx % 16 != 0 || sy % 16 != 0) warn("region-size", "regionSize ${c.regionSize} is not a multiple of 16 m (terrain patch size)")
        if (c.waterHeight < -10.0 || c.waterHeight > 1000.0) {
            err("water", "waterHeight ${c.waterHeight} is outside the sane range [-10, 1000]")
        }
        val p = m.spawn.position
        if (p.size != 3 || p[0] !in 0.0..sx.toDouble() || p[1] !in 0.0..sy.toDouble()) {
            err("spawn", "spawn $p is outside the ${sx}x$sy region (classic worlds are Z-up meters)")
        } else if (p[2] < c.waterHeight) {
            warn("spawn", "spawn z=${p[2]} is below waterHeight ${c.waterHeight}")
        }
        if (c.remoteGrid.isEmpty() && pkg.scene.objects.isEmpty() && pkg.terrainSamples == null) {
            warn("empty", "classic world has no objects, no terrain and no remoteGrid pointer")
        }
        pkg.terrainSamples?.let { samples ->
            val expected = sx * sy
            if (samples != expected) {
                err("terrain", "heightmap has $samples samples, expected $expected for ${sx}x$sy (1 sample/m)")
            }
        }
        validateObjects(pkg, sx.toDouble(), sy.toDouble(), err, warn)
    }

    private fun validateManifold(
        pkg: PackageContents,
        err: (String, String) -> Unit,
        warn: (String, String) -> Unit,
    ) {
        val m = pkg.manifest
        val mf = m.manifold ?: run { err("manifold", "kind=manifold but no manifold block"); return }
        if (mf.radius <= 0.0) err("radius", "manifold radius must be positive, was ${mf.radius}")
        if (mf.seed.toULongOrNull() == null) err("seed", "manifold seed '${mf.seed}' is not an unsigned 64-bit integer")
        if (mf.genVersion < 1) err("gen-version", "genVersion must be >= 1, was ${mf.genVersion}")
        if (mf.ownerKey.isBlank()) warn("owner", "no ownerKey; world cannot prove ownership for hosting/editing")
        val p = m.spawn.position
        if (p.size == 3 && mf.radius > 0) {
            val d = sqrt(p[0] * p[0] + p[1] * p[1] + p[2] * p[2])
            if (d > mf.radius * 1.5) warn("spawn", "spawn is ${d.toInt()} m from center, well above the ${mf.radius} m surface")
        }
    }

    private fun validateObjects(
        pkg: PackageContents,
        sx: Double,
        sy: Double,
        err: (String, String) -> Unit,
        warn: (String, String) -> Unit,
    ) {
        val seen = mutableSetOf<String>()
        for (o in pkg.scene.objects) {
            if (o.id.isBlank()) err("object-id", "object '${o.name}' has a blank id")
            else if (!seen.add(o.id)) err("object-id", "duplicate object id ${o.id} ('${o.name}')")
            o.faces?.let { if (it > MAX_FACES_PER_OBJECT) err("faces", "'${o.name}' has $it faces, viewer cap is $MAX_FACES_PER_OBJECT") }
            o.materials?.let { if (it > ViewerLimits.MAX_MATERIALS_PER_PART) err("materials", "'${o.name}' has $it materials, cap is ${ViewerLimits.MAX_MATERIALS_PER_PART} per part") }
            o.maxVerticesPerFace?.let { if (it > ViewerLimits.MAX_VERTICES_PER_FACE) err("vertices", "'${o.name}' face has $it vertices, cap is ${ViewerLimits.MAX_VERTICES_PER_FACE}") }
            o.maxJointWeightsPerVertex?.let {
                if (it > ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX) {
                    err("joint-weights", "'${o.name}' has $it joint weights/vertex, cap is ${ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX}")
                }
            }
            if (o.scale.any { it <= 0.0 }) err("scale", "'${o.name}' has non-positive scale ${o.scale}")
            if (o.scale.any { it in 0.0..ViewerLimits.MIN_PART_SIZE }) warn("scale", "'${o.name}' scale ${o.scale} has a dimension at/below the ${ViewerLimits.MIN_PART_SIZE} m minimum part size")
            if (o.scale.any { it > ViewerLimits.MAX_MESH_EXTENT_OPENSIM }) err("scale", "'${o.name}' scale ${o.scale} exceeds even the ${ViewerLimits.MAX_MESH_EXTENT_OPENSIM} m OpenSim extent")
            else if (o.scale.any { it > MAX_PRIM_SCALE }) warn("scale", "'${o.name}' scale ${o.scale} exceeds the $MAX_PRIM_SCALE m SL extent (OpenSim allows ${ViewerLimits.MAX_MESH_EXTENT_OPENSIM} m)")
            if (o.rotation.size == 4) {
                val n = sqrt(o.rotation.sumOf { it * it })
                if (abs(n - 1.0) > 0.01) err("rotation", "'${o.name}' rotation quaternion is not normalized (|q|=$n)")
            }
            // Children are parent-relative; only roots are region-checked.
            if (o.parentId.isEmpty() && o.position.size == 3 &&
                (o.position[0] !in -64.0..(sx + 64.0) || o.position[1] !in -64.0..(sy + 64.0))
            ) {
                warn("position", "'${o.name}' at ${o.position} is outside the region")
            }
        }
        // Linkset size: root + children must stay under 256 parts.
        val childCounts = pkg.scene.objects.filter { it.parentId.isNotEmpty() }.groupingBy { it.parentId }.eachCount()
        for ((rootId, kids) in childCounts) {
            if (kids + 1 > ViewerLimits.MAX_LINKED_PARTS) {
                err("linkset", "linkset rooted at $rootId has ${kids + 1} parts, cap is ${ViewerLimits.MAX_LINKED_PARTS}")
            }
        }
        for ((path, size) in pkg.entrySizes) {
            if (path.startsWith("assets/") && size >= ViewerLimits.MAX_ASSET_BYTES) {
                err("asset-size", "$path is $size bytes, asset cap is < ${ViewerLimits.MAX_ASSET_BYTES}")
            }
        }
        for ((path, dims) in pkg.textureDimensions) {
            val (width, height) = dims
            if (width <= 0 || height <= 0) {
                err("texture-size", "$path has non-positive texture dimensions ${width}x$height")
            } else if (width > ViewerLimits.MAX_TEXTURE_DIMENSION || height > ViewerLimits.MAX_TEXTURE_DIMENSION) {
                err("texture-size", "$path is ${width}x$height px, texture cap is ${ViewerLimits.MAX_TEXTURE_DIMENSION} px")
            }
        }
        val ids = pkg.scene.objects.map { it.id }.toSet()
        for (o in pkg.scene.objects) {
            if (o.parentId.isNotEmpty() && o.parentId !in ids) {
                err("parent", "'${o.name}' parent ${o.parentId} is not in the scene")
            }
        }
    }

    const val ZERO_UUID = "00000000-0000-0000-0000-000000000000"
    /**
     * Built-in Second Life / OpenSim stock texture UUIDs that viewers resolve
     * natively without requiring an asset entry inside the package.
     */
    val BUILTIN_TEXTURE_UUIDS: Set<String> = setOf(
        "89556747-24cb-43ed-920b-47caed15465f", // default plywood
        "5748decc-f629-461c-9a36-a35a221fe21f", // blank (white)
        "8dcd4a48-2d37-4909-9f78-f7a9eb4ef903", // transparent
        "8b5fec65-8d8d-9dc5-cda8-8fdf2716e361", // media
        "c228d1cf-4b5d-4ba8-84f4-899a0796aa97", // default sculpt
        "38b86f85-2575-52a9-a531-23108d8da837", // default invisible
    )
    private val UUID_RE = Regex("[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
}

sealed class TextureEntryResult {
    data class Ok(val textureIds: List<String>) : TextureEntryResult()
    data class Invalid(val reason: String) : TextureEntryResult()
}

/**
 * Pure-Kotlin decoder for Second Life / OpenSim binary TextureEntry blobs
 * (base64-encoded). Reads the 16-byte default texture UUID followed by
 * per-face bitfield override UUIDs up to the 0x00 terminator byte.
 */
object TextureEntryDecoder {

    fun extractTextureIds(base64: String): TextureEntryResult {
        if (base64.isBlank()) return TextureEntryResult.Ok(emptyList())
        val bytes = decodeBase64(base64)
            ?: return TextureEntryResult.Invalid("invalid base64 encoding")
        if (bytes.size < 16) {
            return TextureEntryResult.Invalid("truncated default texture UUID (${bytes.size} bytes, need at least 16)")
        }

        val ids = LinkedHashSet<String>()
        fun addIfCustom(uuid: String) {
            if (uuid != WorldValidator.ZERO_UUID && uuid !in WorldValidator.BUILTIN_TEXTURE_UUIDS) {
                ids += uuid
            }
        }

        addIfCustom(formatUuid(bytes, 0))
        var pos = 16
        while (true) {
            if (pos >= bytes.size) {
                return TextureEntryResult.Invalid("truncated TextureEntry: missing 0x00 face-override terminator")
            }
            var faceBits = 0L
            var bitfieldBytes = 0
            while (true) {
                if (pos >= bytes.size) {
                    return TextureEntryResult.Invalid("truncated TextureEntry face bitfield at byte $pos")
                }
                val b = bytes[pos++].toInt() and 0xFF
                bitfieldBytes++
                if (bitfieldBytes > 8) {
                    return TextureEntryResult.Invalid("overlong TextureEntry face bitfield")
                }
                faceBits = (faceBits shl 7) or (b and 0x7F).toLong()
                if ((b and 0x80) == 0) break
            }
            if (faceBits == 0L) break
            if (pos + 16 > bytes.size) {
                return TextureEntryResult.Invalid("truncated override texture UUID at byte $pos")
            }
            addIfCustom(formatUuid(bytes, pos))
            pos += 16
        }
        return TextureEntryResult.Ok(ids.toList())
    }

    internal fun decodeBase64(input: String): ByteArray? {
        val clean = StringBuilder(input.length)
        for (ch in input) {
            if (ch != ' ' && ch != '\t' && ch != '\r' && ch != '\n') clean.append(ch)
        }
        val len = clean.length
        if (len == 0) return ByteArray(0)
        if (len % 4 != 0) return null

        val pad = when {
            clean[len - 1] == '=' && clean[len - 2] == '=' -> 2
            clean[len - 1] == '=' -> 1
            else -> 0
        }
        val out = ByteArray((len / 4) * 3 - pad)
        var outPos = 0
        var i = 0
        while (i < len) {
            val c0 = base64Value(clean[i])
            val c1 = base64Value(clean[i + 1])
            val isLast = i + 4 == len
            val ch2 = clean[i + 2]
            val ch3 = clean[i + 3]
            if (c0 < 0 || c1 < 0) return null

            val c2 = if (ch2 == '=') {
                if (!isLast || ch3 != '=') return null
                -1
            } else {
                base64Value(ch2).also { if (it < 0) return null }
            }
            val c3 = if (ch3 == '=') {
                if (!isLast) return null
                -1
            } else {
                base64Value(ch3).also { if (it < 0) return null }
            }

            out[outPos++] = ((c0 shl 2) or (c1 shr 4)).toByte()
            if (c2 >= 0) {
                out[outPos++] = (((c1 and 0x0F) shl 4) or (c2 shr 2)).toByte()
                if (c3 >= 0) {
                    out[outPos++] = (((c2 and 0x03) shl 6) or c3).toByte()
                }
            }
            i += 4
        }
        return out
    }

    private fun base64Value(c: Char): Int = when (c) {
        in 'A'..'Z' -> c.code - 'A'.code
        in 'a'..'z' -> c.code - 'a'.code + 26
        in '0'..'9' -> c.code - '0'.code + 52
        '+' -> 62
        '/' -> 63
        else -> -1
    }

    private val HEX = charArrayOf('0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f')

    private fun formatUuid(bytes: ByteArray, offset: Int): String {
        val chars = CharArray(36)
        var out = 0
        for (i in 0 until 16) {
            if (i == 4 || i == 6 || i == 8 || i == 10) chars[out++] = '-'
            val v = bytes[offset + i].toInt() and 0xFF
            chars[out++] = HEX[v ushr 4]
            chars[out++] = HEX[v and 0x0F]
        }
        return chars.concatToString()
    }
}

/**
 * Pure-Kotlin texture header reader for PNG, JPEG2000 (JP2 & J2C), and KTX2.
 * Returns null for non-image payloads (meshes, audio, unknown binary assets).
 */
object TextureHeaderReader {

    private val PNG_MAGIC = byteArrayOf(
        0x89.toByte(), 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A,
    )
    private val JP2_MAGIC = byteArrayOf(
        0x00, 0x00, 0x00, 0x0C, 0x6A, 0x50, 0x20, 0x20, 0x0D, 0x0A, 0x87.toByte(), 0x0A,
    )
    private val J2C_MAGIC = byteArrayOf(
        0xFF.toByte(), 0x4F, 0xFF.toByte(), 0x51,
    )
    private val KTX2_MAGIC = byteArrayOf(
        0xAB.toByte(), 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB.toByte(), 0x0D, 0x0A, 0x1A, 0x0A,
    )

    fun readDimensions(bytes: ByteArray): Pair<Int, Int>? = when {
        hasPrefix(bytes, PNG_MAGIC) -> readPng(bytes)
        hasPrefix(bytes, JP2_MAGIC) -> readJp2(bytes)
        hasPrefix(bytes, J2C_MAGIC) -> readJ2c(bytes, 0)
        hasPrefix(bytes, KTX2_MAGIC) -> readKtx2(bytes)
        else -> null
    }

    private fun readPng(bytes: ByteArray): Pair<Int, Int>? {
        if (bytes.size < 24) return null
        if (bytes[12] != 'I'.code.toByte() || bytes[13] != 'H'.code.toByte() ||
            bytes[14] != 'D'.code.toByte() || bytes[15] != 'R'.code.toByte()
        ) return null
        val w = clampDimension(u32Be(bytes, 16))
        val h = clampDimension(u32Be(bytes, 20))
        return w to h
    }

    private fun readJ2c(bytes: ByteArray, offset: Int): Pair<Int, Int>? {
        if (offset + 24 > bytes.size) return null
        if (bytes[offset] != 0xFF.toByte() || bytes[offset + 1] != 0x4F.toByte() ||
            bytes[offset + 2] != 0xFF.toByte() || bytes[offset + 3] != 0x51.toByte()
        ) return null
        val xSiz = u32Be(bytes, offset + 8)
        val ySiz = u32Be(bytes, offset + 12)
        val xOsiz = u32Be(bytes, offset + 16)
        val yOsiz = u32Be(bytes, offset + 20)
        val w = clampDimension(xSiz - xOsiz)
        val h = clampDimension(ySiz - yOsiz)
        return w to h
    }

    private fun readJp2(bytes: ByteArray): Pair<Int, Int>? {
        var pos = 0
        val end = bytes.size
        while (pos + 8 <= end) {
            val lBox = u32Be(bytes, pos)
            val headerSize: Int
            val boxEnd: Long
            when {
                lBox == 0L -> {
                    headerSize = 8
                    boxEnd = end.toLong()
                }
                lBox == 1L -> {
                    if (pos + 16 > end) return null
                    headerSize = 16
                    val xlBox = u64Be(bytes, pos + 8)
                    if (xlBox < 16L) return null
                    boxEnd = pos.toLong() + xlBox
                }
                lBox < 8L -> return null
                else -> {
                    headerSize = 8
                    boxEnd = pos.toLong() + lBox
                }
            }
            if (boxEnd > end.toLong() || boxEnd <= pos.toLong()) return null
            val payloadStart = pos + headerSize
            val payloadEnd = boxEnd.toInt()
            if (matchBoxType(bytes, pos + 4, 'j', 'p', '2', 'h')) {
                readJp2HeaderBox(bytes, payloadStart, payloadEnd)?.let { return it }
            } else if (matchBoxType(bytes, pos + 4, 'j', 'p', '2', 'c')) {
                readJ2c(bytes, payloadStart)?.let { return it }
            }
            pos = payloadEnd
        }
        return null
    }

    private fun readJp2HeaderBox(bytes: ByteArray, start: Int, end: Int): Pair<Int, Int>? {
        var pos = start
        while (pos + 8 <= end) {
            val lBox = u32Be(bytes, pos)
            val headerSize: Int
            val boxEnd: Long
            when {
                lBox == 0L -> {
                    headerSize = 8
                    boxEnd = end.toLong()
                }
                lBox == 1L -> {
                    if (pos + 16 > end) return null
                    headerSize = 16
                    val xlBox = u64Be(bytes, pos + 8)
                    if (xlBox < 16L) return null
                    boxEnd = pos.toLong() + xlBox
                }
                lBox < 8L -> return null
                else -> {
                    headerSize = 8
                    boxEnd = pos.toLong() + lBox
                }
            }
            if (boxEnd > end.toLong() || boxEnd <= pos.toLong()) return null
            val payloadStart = pos + headerSize
            val payloadEnd = boxEnd.toInt()
            if (matchBoxType(bytes, pos + 4, 'i', 'h', 'd', 'r')) {
                if (payloadStart + 8 > payloadEnd) return null
                // JP2 ihdr stores height first, then width (big-endian uint32).
                val h = clampDimension(u32Be(bytes, payloadStart))
                val w = clampDimension(u32Be(bytes, payloadStart + 4))
                return w to h
            }
            pos = payloadEnd
        }
        return null
    }

    private fun readKtx2(bytes: ByteArray): Pair<Int, Int>? {
        if (bytes.size < 28) return null
        val w = clampDimension(u32Le(bytes, 20))
        val h = clampDimension(u32Le(bytes, 24))
        return w to h
    }

    private fun hasPrefix(bytes: ByteArray, prefix: ByteArray): Boolean {
        if (bytes.size < prefix.size) return false
        for (i in prefix.indices) {
            if (bytes[i] != prefix[i]) return false
        }
        return true
    }

    private fun matchBoxType(bytes: ByteArray, offset: Int, c0: Char, c1: Char, c2: Char, c3: Char): Boolean =
        bytes[offset] == c0.code.toByte() &&
            bytes[offset + 1] == c1.code.toByte() &&
            bytes[offset + 2] == c2.code.toByte() &&
            bytes[offset + 3] == c3.code.toByte()

    private fun u32Be(bytes: ByteArray, offset: Int): Long =
        ((bytes[offset].toLong() and 0xFF) shl 24) or
            ((bytes[offset + 1].toLong() and 0xFF) shl 16) or
            ((bytes[offset + 2].toLong() and 0xFF) shl 8) or
            (bytes[offset + 3].toLong() and 0xFF)

    private fun u64Be(bytes: ByteArray, offset: Int): Long =
        (u32Be(bytes, offset) shl 32) or u32Be(bytes, offset + 4)

    private fun u32Le(bytes: ByteArray, offset: Int): Long =
        (bytes[offset].toLong() and 0xFF) or
            ((bytes[offset + 1].toLong() and 0xFF) shl 8) or
            ((bytes[offset + 2].toLong() and 0xFF) shl 16) or
            ((bytes[offset + 3].toLong() and 0xFF) shl 24)

    private fun clampDimension(raw: Long): Int = when {
        raw <= 0L -> 0
        raw > Int.MAX_VALUE.toLong() -> Int.MAX_VALUE
        else -> raw.toInt()
    }
}

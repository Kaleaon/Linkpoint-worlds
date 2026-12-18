package app.linkpoint.worlds.format

/**
 * Result of decoding a base64-encoded Second Life / OpenSim binary TextureEntry blob.
 */
sealed class TextureEntryDecodeResult {
    data class Decoded(
        val textureIds: Set<String>,
        val materialIds: Set<String> = emptySet(),
    ) : TextureEntryDecodeResult() {
        val allAssetIds: Set<String> get() = textureIds + materialIds
    }

    data class Malformed(
        val reason: String,
    ) : TextureEntryDecodeResult()
}

/**
 * Pure-Kotlin (KMP-ready, zero external dependencies) decoder for Second Life /
 * OpenSim binary TextureEntry blobs.
 *
 * Wire format (LLTextureEntry / OpenMetaverse Primitive.TextureEntry):
 *   1. TextureIDs: 16-byte default UUID + (varint faceBitfield, 16-byte UUID)* + 0x00
 *   2. RGBA:       4-byte default + (varint faceBitfield, 4-byte)* + 0x00
 *   3. RepeatU:    4-byte default + (varint faceBitfield, 4-byte)* + 0x00
 *   4. RepeatV:    4-byte default + (varint faceBitfield, 4-byte)* + 0x00
 *   5. OffsetU:    2-byte default + (varint faceBitfield, 2-byte)* + 0x00
 *   6. OffsetV:    2-byte default + (varint faceBitfield, 2-byte)* + 0x00
 *   7. Rotation:   2-byte default + (varint faceBitfield, 2-byte)* + 0x00
 *   8. Material:   1-byte default + (varint faceBitfield, 1-byte)* + 0x00
 *   9. Media:      1-byte default + (varint faceBitfield, 1-byte)* + 0x00
 *  10. Glow:       1-byte default + (varint faceBitfield, 1-byte)* + 0x00
 *  11. MaterialID: 16-byte default UUID + (varint faceBitfield, 16-byte UUID)* + 0x00 (optional)
 */
object TextureEntryDecoder {
    private val HEX = "0123456789abcdef".toCharArray()

    fun decode(base64: String): TextureEntryDecodeResult {
        val bytes =
            decodeBase64(base64)
                ?: return TextureEntryDecodeResult.Malformed("invalid base64 encoding")
        return decodeBytes(bytes)
    }

    fun decodeBytes(bytes: ByteArray): TextureEntryDecodeResult {
        if (bytes.size < 16) {
            return TextureEntryDecodeResult.Malformed(
                "blob too short (${bytes.size} bytes; need at least 16 bytes for default texture UUID)",
            )
        }
        val reader = Reader(bytes)
        val textureIds = LinkedHashSet<String>()
        val materialIds = LinkedHashSet<String>()

        // 1. Texture UUIDs
        val defaultTex =
            reader.readUuid()
                ?: return TextureEntryDecodeResult.Malformed("truncated default texture UUID")
        if (defaultTex != WorldValidator.ZERO_UUID && defaultTex !in WorldValidator.BUILTIN_TEXTURE_UUIDS) {
            textureIds += defaultTex
        }
        if (reader.atEnd()) {
            return TextureEntryDecodeResult.Malformed("truncated TextureEntry: missing 0x00 face-override terminator")
        }
        while (true) {
            val bits =
                reader.readFaceBitfield()
                    ?: return TextureEntryDecodeResult.Malformed("truncated texture face bitfield")
            if (bits == 0L) break
            val faceTex =
                reader.readUuid()
                    ?: return TextureEntryDecodeResult.Malformed("truncated per-face texture UUID")
            if (faceTex != WorldValidator.ZERO_UUID && faceTex !in WorldValidator.BUILTIN_TEXTURE_UUIDS) {
                textureIds += faceTex
            }
        }

        // 2..10. Skip fixed-size fields to reach optional MaterialID UUIDs (field 11).
        val fixedFieldSizes =
            intArrayOf(
                4, // RGBA
                4, // RepeatU
                4, // RepeatV
                2, // OffsetU
                2, // OffsetV
                2, // Rotation
                1, // Material (bump/shiny)
                1, // Media
                1, // Glow
            )
        for (size in fixedFieldSizes) {
            if (reader.atEnd()) return TextureEntryDecodeResult.Decoded(textureIds, materialIds)
            if (!reader.skipField(size)) {
                return TextureEntryDecodeResult.Malformed("truncated TextureEntry field (element size $size)")
            }
        }

        // 11. Optional MaterialID UUIDs (legacy Blinn-Phong / PBR material references).
        if (!reader.atEnd()) {
            if (reader.remaining() < 16) {
                return TextureEntryDecodeResult.Malformed("truncated default material UUID")
            }
            val defaultMat =
                reader.readUuid()
                    ?: return TextureEntryDecodeResult.Malformed("truncated default material UUID")
            if (defaultMat != WorldValidator.ZERO_UUID) materialIds += defaultMat
            if (!reader.atEnd()) {
                while (true) {
                    val bits =
                        reader.readFaceBitfield()
                            ?: return TextureEntryDecodeResult.Malformed("truncated material face bitfield")
                    if (bits == 0L) break
                    val faceMat =
                        reader.readUuid()
                            ?: return TextureEntryDecodeResult.Malformed("truncated per-face material UUID")
                    if (faceMat != WorldValidator.ZERO_UUID) materialIds += faceMat
                }
            }
        }

        return TextureEntryDecodeResult.Decoded(textureIds, materialIds)
    }

    private class Reader(
        private val data: ByteArray,
    ) {
        private var pos = 0

        fun atEnd(): Boolean = pos >= data.size

        fun remaining(): Int = data.size - pos

        fun readUuid(): String? {
            if (pos + 16 > data.size) return null
            val chars = CharArray(36)
            var ci = 0
            for (i in 0 until 16) {
                if (i == 4 || i == 6 || i == 8 || i == 10) chars[ci++] = '-'
                val b = data[pos + i].toInt() and 0xFF
                chars[ci++] = HEX[b ushr 4]
                chars[ci++] = HEX[b and 0x0F]
            }
            pos += 16
            return chars.concatToString()
        }

        fun readFaceBitfield(): Long? {
            var bits = 0L
            var shiftCount = 0
            while (true) {
                if (pos >= data.size) return null
                val b = data[pos++].toInt() and 0xFF
                bits = (bits shl 7) or (b and 0x7F).toLong()
                shiftCount += 7
                if ((b and 0x80) == 0) return bits
                if (shiftCount >= 64) return null
            }
        }

        fun skipField(valueSize: Int): Boolean {
            if (pos + valueSize > data.size) return false
            pos += valueSize
            if (atEnd()) return true
            while (true) {
                val bits = readFaceBitfield() ?: return false
                if (bits == 0L) return true
                if (pos + valueSize > data.size) return false
                pos += valueSize
            }
        }
    }

    /** Pure-Kotlin RFC 4648 standard Base64 decoder (ignores ASCII whitespace). */
    internal fun decodeBase64(input: String): ByteArray? {
        val cleaned =
            buildString(input.length) {
                for (c in input) {
                    if (c != ' ' && c != '\n' && c != '\r' && c != '\t') append(c)
                }
            }
        if (cleaned.isEmpty()) return ByteArray(0)
        if (cleaned.length % 4 != 0) return null

        val padding =
            when {
                cleaned.endsWith("==") -> 2
                cleaned.endsWith("=") -> 1
                else -> 0
            }
        val out = ByteArray((cleaned.length / 4) * 3 - padding)
        var outPos = 0
        var i = 0
        while (i < cleaned.length) {
            val c0 = base64Val(cleaned[i])
            val c1 = base64Val(cleaned[i + 1])
            val isLast = i + 4 == cleaned.length
            val c2 = if (isLast && padding == 2) 0 else base64Val(cleaned[i + 2])
            val c3 = if (isLast && padding >= 1) 0 else base64Val(cleaned[i + 3])
            if (c0 < 0 || c1 < 0 || c2 < 0 || c3 < 0) return null
            if (!isLast && (cleaned[i + 2] == '=' || cleaned[i + 3] == '=')) return null

            val triple = (c0 shl 18) or (c1 shl 12) or (c2 shl 6) or c3
            out[outPos++] = ((triple ushr 16) and 0xFF).toByte()
            if (outPos < out.size) out[outPos++] = ((triple ushr 8) and 0xFF).toByte()
            if (outPos < out.size) out[outPos++] = (triple and 0xFF).toByte()
            i += 4
        }
        return out
    }

    private fun base64Val(c: Char): Int =
        when (c) {
            in 'A'..'Z' -> c.code - 'A'.code
            in 'a'..'z' -> c.code - 'a'.code + 26
            in '0'..'9' -> c.code - '0'.code + 52
            '+' -> 62
            '/' -> 63
            else -> -1
        }
}

/**
 * Pure-Kotlin parametric primitive classification and face count estimation
 * matching Second Life / OpenSim ProfileCurve + PathCurve conventions.
 */
object PrimGeometry {
    private const val SCULPT_TYPE_MASK = 0x07
    private const val SCULPT_TYPE_MESH = 5

    /** True when the object represents a sculpt or LLMesh rather than a parametric prim. */
    fun isNonPrimitive(obj: WorldObject): Boolean =
        (obj.sculptType and SCULPT_TYPE_MASK) != 0 ||
            (obj.sculptTexture.isNotEmpty() && obj.sculptTexture != WorldValidator.ZERO_UUID)

    /**
     * Estimates the face count for a parametric prim or sculpt from its shape curves.
     * Returns `null` for LLMesh objects (whose face count lives in the binary mesh asset)
     * or unrecognized curve types.
     */
    fun estimateFaces(
        profileCurve: Int,
        pathCurve: Int,
        sculptType: Int = 0,
        sculptTexture: String = "",
        profileHollow: Int = 0,
        pathBegin: Int = 0,
        pathEnd: Int = 0,
        profileBegin: Int = 0,
        profileEnd: Int = 0,
    ): Int? {
        val baseSculptType = sculptType and SCULPT_TYPE_MASK
        if (baseSculptType == SCULPT_TYPE_MESH) return null
        if (baseSculptType in 1..4 || (sculptTexture.isNotEmpty() && sculptTexture != WorldValidator.ZERO_UUID)) {
            return 1
        }

        val profileSides =
            when (profileCurve and 0x0F) {
                0 -> 1

                // Circle
                1 -> 4

                // Square
                2, 3, 4 -> 3

                // Isometric / Equilateral / Right triangle
                5 -> 1

                // Half-circle (sphere)
                else -> return null
            }

        val isLinePath = pathCurve == 16
        val isRevolutionPath = pathCurve == 32 || pathCurve == 48
        if (!isLinePath && !isRevolutionPath) return null

        var faces = if (isLinePath) profileSides + 2 else profileSides
        if (profileHollow > 0) faces += 1
        val hasPathCut = pathBegin > 0 || (pathEnd in 1..49_999)
        if (hasPathCut && isRevolutionPath) faces += 2
        val hasProfileCut = profileBegin > 0 || (profileEnd in 1..49_999)
        if (hasProfileCut) faces += 2
        return faces
    }
}

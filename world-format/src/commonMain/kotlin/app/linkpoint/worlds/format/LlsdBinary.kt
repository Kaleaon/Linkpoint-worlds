package app.linkpoint.worlds.format

/**
 * Pure-Kotlin binary helpers, LLSD Binary codec (for SL LLMesh headers &
 * compressed LOD/skin/physics blocks), LLSD XML writer (for GltfMaterial
 * assets), Base64 codec, and deterministic UUIDv5 generator.
 *
 * Zero external dependencies and zero java.* imports for KMP portability.
 */
internal class ByteBuilder(
    initialCapacity: Int = 256,
) {
    private var buf = ByteArray(initialCapacity)
    var size: Int = 0
        private set

    private fun ensure(extra: Int) {
        val needed = size + extra
        if (needed <= buf.size) return
        var cap = buf.size.coerceAtLeast(64)
        while (cap < needed) cap *= 2
        buf = buf.copyOf(cap)
    }

    fun putU8(v: Int) {
        ensure(1)
        buf[size++] = (v and 0xFF).toByte()
    }

    fun putU16LE(v: Int) {
        ensure(2)
        buf[size++] = (v and 0xFF).toByte()
        buf[size++] = ((v ushr 8) and 0xFF).toByte()
    }

    fun putI32LE(v: Int) {
        ensure(4)
        buf[size++] = (v and 0xFF).toByte()
        buf[size++] = ((v ushr 8) and 0xFF).toByte()
        buf[size++] = ((v ushr 16) and 0xFF).toByte()
        buf[size++] = ((v ushr 24) and 0xFF).toByte()
    }

    fun putI32BE(v: Int) {
        ensure(4)
        buf[size++] = ((v ushr 24) and 0xFF).toByte()
        buf[size++] = ((v ushr 16) and 0xFF).toByte()
        buf[size++] = ((v ushr 8) and 0xFF).toByte()
        buf[size++] = (v and 0xFF).toByte()
    }

    fun putF32LE(v: Float) = putI32LE(v.toBits())

    fun putF64BE(v: Double) {
        val bits = v.toBits()
        ensure(8)
        for (shift in 56 downTo 0 step 8) {
            buf[size++] = ((bits ushr shift) and 0xFFL).toByte()
        }
    }

    fun putBytes(
        src: ByteArray,
        offset: Int = 0,
        length: Int = src.size - offset,
    ) {
        if (length <= 0) return
        ensure(length)
        src.copyInto(buf, size, offset, offset + length)
        size += length
    }

    fun toByteArray(): ByteArray = buf.copyOf(size)
}

internal class ByteReader(
    private val data: ByteArray,
    var pos: Int = 0,
) {
    val remaining: Int get() = data.size - pos

    private fun requireBytes(n: Int) {
        if (pos < 0 || pos + n > data.size) {
            throw IllegalArgumentException("unexpected end of binary stream at offset $pos (need $n bytes, size=${data.size})")
        }
    }

    fun u8(): Int {
        requireBytes(1)
        return data[pos++].toInt() and 0xFF
    }

    fun i8(): Int {
        requireBytes(1)
        return data[pos++].toInt()
    }

    fun u16LE(): Int {
        requireBytes(2)
        val b0 = data[pos++].toInt() and 0xFF
        val b1 = data[pos++].toInt() and 0xFF
        return b0 or (b1 shl 8)
    }

    fun i16LE(): Int = u16LE().toShort().toInt()

    fun i32LE(): Int {
        requireBytes(4)
        val b0 = data[pos++].toInt() and 0xFF
        val b1 = data[pos++].toInt() and 0xFF
        val b2 = data[pos++].toInt() and 0xFF
        val b3 = data[pos++].toInt() and 0xFF
        return b0 or (b1 shl 8) or (b2 shl 16) or (b3 shl 24)
    }

    fun u32LE(): Long = i32LE().toLong() and 0xFFFFFFFFL

    fun i32BE(): Int {
        requireBytes(4)
        val b0 = data[pos++].toInt() and 0xFF
        val b1 = data[pos++].toInt() and 0xFF
        val b2 = data[pos++].toInt() and 0xFF
        val b3 = data[pos++].toInt() and 0xFF
        return (b0 shl 24) or (b1 shl 16) or (b2 shl 8) or b3
    }

    fun f32LE(): Float = Float.fromBits(i32LE())

    fun f64BE(): Double {
        requireBytes(8)
        var bits = 0L
        for (i in 0 until 8) {
            bits = (bits shl 8) or (data[pos++].toLong() and 0xFFL)
        }
        return Double.fromBits(bits)
    }

    fun bytes(n: Int): ByteArray {
        require(n >= 0) { "negative byte length $n" }
        requireBytes(n)
        val out = data.copyOfRange(pos, pos + n)
        pos += n
        return out
    }
}

/** LLSD value tree for SL LLMesh binary headers and compressed blocks. */
sealed class LlsdValue {
    object Undef : LlsdValue()

    data class Bool(
        val value: Boolean,
    ) : LlsdValue()

    data class IntVal(
        val value: Int,
    ) : LlsdValue()

    data class Real(
        val value: Double,
    ) : LlsdValue()

    data class Str(
        val value: String,
    ) : LlsdValue()

    data class Uuid(
        val value: String,
    ) : LlsdValue()

    class Binary(
        val data: ByteArray,
    ) : LlsdValue() {
        override fun equals(other: Any?) = other is Binary && data.contentEquals(other.data)

        override fun hashCode() = data.contentHashCode()
    }

    data class Arr(
        val items: List<LlsdValue>,
    ) : LlsdValue()

    data class MapVal(
        val entries: LinkedHashMap<String, LlsdValue>,
    ) : LlsdValue() {
        operator fun get(key: String): LlsdValue? = entries[key]

        fun int(key: String): Int? = (entries[key] as? IntVal)?.value

        fun real(key: String): Double? = (entries[key] as? Real)?.value

        fun str(key: String): String? = (entries[key] as? Str)?.value

        fun bin(key: String): ByteArray? = (entries[key] as? Binary)?.data

        fun map(key: String): MapVal? = entries[key] as? MapVal

        fun arr(key: String): List<LlsdValue>? = (entries[key] as? Arr)?.items
    }
}

internal fun llsdMap(vararg pairs: Pair<String, LlsdValue?>): LlsdValue.MapVal {
    val map = LinkedHashMap<String, LlsdValue>()
    for ((k, v) in pairs) if (v != null) map[k] = v
    return LlsdValue.MapVal(map)
}

/** Binary LLSD codec per Second Life LLSD Binary specification. */
object LlsdBinary {
    fun encode(value: LlsdValue): ByteArray {
        val out = ByteBuilder()
        write(out, value)
        return out.toByteArray()
    }

    fun decode(
        bytes: ByteArray,
        offset: Int = 0,
    ): LlsdValue = decodeWithEnd(bytes, offset).first

    fun decodeWithEnd(
        bytes: ByteArray,
        offset: Int = 0,
    ): Pair<LlsdValue, Int> {
        val r = ByteReader(bytes, offset)
        val v = read(r)
        return v to r.pos
    }

    private fun write(
        out: ByteBuilder,
        v: LlsdValue,
    ) {
        when (v) {
            LlsdValue.Undef -> {
                out.putU8('!'.code)
            }

            is LlsdValue.Bool -> {
                out.putU8(if (v.value) '1'.code else '0'.code)
            }

            is LlsdValue.IntVal -> {
                out.putU8('i'.code)
                out.putI32BE(v.value)
            }

            is LlsdValue.Real -> {
                out.putU8('r'.code)
                out.putF64BE(v.value)
            }

            is LlsdValue.Str -> {
                val utf8 = v.value.encodeToByteArray()
                out.putU8('s'.code)
                out.putI32BE(utf8.size)
                out.putBytes(utf8)
            }

            is LlsdValue.Uuid -> {
                out.putU8('u'.code)
                out.putBytes(DeterministicUuid.toBytes(v.value))
            }

            is LlsdValue.Binary -> {
                out.putU8('b'.code)
                out.putI32BE(v.data.size)
                out.putBytes(v.data)
            }

            is LlsdValue.Arr -> {
                out.putU8('['.code)
                out.putI32BE(v.items.size)
                for (item in v.items) write(out, item)
                out.putU8(']'.code)
            }

            is LlsdValue.MapVal -> {
                out.putU8('{'.code)
                out.putI32BE(v.entries.size)
                for ((k, item) in v.entries) {
                    val keyBytes = k.encodeToByteArray()
                    out.putU8('k'.code)
                    out.putI32BE(keyBytes.size)
                    out.putBytes(keyBytes)
                    write(out, item)
                }
                out.putU8('}'.code)
            }
        }
    }

    private fun read(r: ByteReader): LlsdValue =
        when (val tag = r.u8().toChar()) {
            '!' -> {
                LlsdValue.Undef
            }

            '1' -> {
                LlsdValue.Bool(true)
            }

            '0' -> {
                LlsdValue.Bool(false)
            }

            'i' -> {
                LlsdValue.IntVal(r.i32BE())
            }

            'r' -> {
                LlsdValue.Real(r.f64BE())
            }

            's' -> {
                val len = r.i32BE()
                LlsdValue.Str(r.bytes(len).decodeToString())
            }

            'u' -> {
                LlsdValue.Uuid(DeterministicUuid.fromBytes(r.bytes(16)))
            }

            'b' -> {
                val len = r.i32BE()
                LlsdValue.Binary(r.bytes(len))
            }

            '[' -> {
                val count = r.i32BE()
                val items = ArrayList<LlsdValue>(count)
                for (i in 0 until count) items += read(r)
                val close = r.u8().toChar()
                require(close == ']') { "expected ']' closing LLSD array, got '$close'" }
                LlsdValue.Arr(items)
            }

            '{' -> {
                val count = r.i32BE()
                val map = LinkedHashMap<String, LlsdValue>(count)
                for (i in 0 until count) {
                    val kTag = r.u8().toChar()
                    require(kTag == 'k') { "expected 'k' for LLSD map key, got '$kTag'" }
                    val kLen = r.i32BE()
                    val key = r.bytes(kLen).decodeToString()
                    map[key] = read(r)
                }
                val close = r.u8().toChar()
                require(close == '}') { "expected '}' closing LLSD map, got '$close'" }
                LlsdValue.MapVal(map)
            }

            else -> {
                throw IllegalArgumentException("unsupported LLSD binary tag '$tag' (0x${tag.code.toString(16)})")
            }
        }
}

/** LLSD XML envelope writer for GltfMaterial assets per docs/WORLD-FORMAT.md §6.1. */
object LlsdXml {
    fun encodeGltfMaterial(gltfJson: String): ByteArray {
        val escaped =
            gltfJson
                .replace("&", "&amp;")
                .replace("<", "&lt;")
                .replace(">", "&gt;")
        return (
            "<llsd><map>" +
                "<key>version</key><string>1.1</string>" +
                "<key>type</key><string>GLTF 2.0</string>" +
                "<key>data</key><string>$escaped</string>" +
                "</map></llsd>"
        ).encodeToByteArray()
    }
}

/** Pure-Kotlin RFC 4648 Base64 codec (for ExtraParams in commonMain). */
object PureBase64 {
    private const val ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    private val DECODE =
        IntArray(128) { -1 }.apply {
            for (i in ALPHABET.indices) this[ALPHABET[i].code] = i
        }

    fun encode(data: ByteArray): String {
        if (data.isEmpty()) return ""
        val sb = StringBuilder(((data.size + 2) / 3) * 4)
        var i = 0
        while (i < data.size) {
            val b0 = data[i].toInt() and 0xFF
            val has1 = i + 1 < data.size
            val has2 = i + 2 < data.size
            val b1 = if (has1) data[i + 1].toInt() and 0xFF else 0
            val b2 = if (has2) data[i + 2].toInt() and 0xFF else 0
            val triple = (b0 shl 16) or (b1 shl 8) or b2
            sb.append(ALPHABET[(triple ushr 18) and 0x3F])
            sb.append(ALPHABET[(triple ushr 12) and 0x3F])
            sb.append(if (has1) ALPHABET[(triple ushr 6) and 0x3F] else '=')
            sb.append(if (has2) ALPHABET[triple and 0x3F] else '=')
            i += 3
        }
        return sb.toString()
    }

    fun decode(text: String): ByteArray {
        val clean = text.filter { !it.isWhitespace() }
        if (clean.isEmpty()) return ByteArray(0)
        require(clean.length % 4 == 0) { "invalid base64 length ${clean.length}" }
        val pad =
            when {
                clean.endsWith("==") -> 2
                clean.endsWith("=") -> 1
                else -> 0
            }
        val out = ByteArray((clean.length / 4) * 3 - pad)
        var outPos = 0
        var i = 0
        while (i < clean.length) {
            val c0 = decodeChar(clean[i])
            val c1 = decodeChar(clean[i + 1])
            val c2 = if (clean[i + 2] == '=') 0 else decodeChar(clean[i + 2])
            val c3 = if (clean[i + 3] == '=') 0 else decodeChar(clean[i + 3])
            val triple = (c0 shl 18) or (c1 shl 12) or (c2 shl 6) or c3
            if (outPos < out.size) out[outPos++] = ((triple ushr 16) and 0xFF).toByte()
            if (outPos < out.size) out[outPos++] = ((triple ushr 8) and 0xFF).toByte()
            if (outPos < out.size) out[outPos++] = (triple and 0xFF).toByte()
            i += 4
        }
        return out
    }

    private fun decodeChar(c: Char): Int {
        val v = if (c.code in DECODE.indices) DECODE[c.code] else -1
        require(v >= 0) { "invalid base64 character '$c'" }
        return v
    }
}

/**
 * Deterministic RFC 4122 UUIDv5 generator using pure-Kotlin SHA-1.
 * Uses a Linkpoint Worlds namespace so generated asset UUIDs are reproducible
 * and strictly isolated from Second Life asset handles.
 */
object DeterministicUuid {
    /** Linkpoint Worlds glTF import namespace UUID (isolated from SL). */
    const val NAMESPACE_LINKPOINT_GLTF = "7c9e6679-7425-40de-944b-e07fc1f90ae7"

    fun v5(
        namespaceUuid: String,
        name: ByteArray,
    ): String {
        val ns = toBytes(namespaceUuid)
        val input = ByteArray(ns.size + name.size)
        ns.copyInto(input, 0)
        name.copyInto(input, ns.size)
        val digest = sha1(input)
        val uuidBytes = digest.copyOf(16)
        uuidBytes[6] = ((uuidBytes[6].toInt() and 0x0F) or 0x50).toByte() // version 5
        uuidBytes[8] = ((uuidBytes[8].toInt() and 0x3F) or 0x80).toByte() // RFC 4122 variant
        return fromBytes(uuidBytes)
    }

    fun v5(
        namespaceUuid: String,
        name: String,
    ): String = v5(namespaceUuid, name.encodeToByteArray())

    fun toBytes(uuid: String): ByteArray {
        val hex = uuid.replace("-", "")
        require(hex.length == 32) { "invalid UUID '$uuid'" }
        val out = ByteArray(16)
        for (i in 0 until 16) {
            out[i] = hex.substring(i * 2, i * 2 + 2).toInt(16).toByte()
        }
        return out
    }

    fun fromBytes(b: ByteArray): String {
        require(b.size == 16) { "UUID must be 16 bytes, was ${b.size}" }
        val hex = "0123456789abcdef"
        val sb = StringBuilder(36)
        for (i in 0 until 16) {
            if (i == 4 || i == 6 || i == 8 || i == 10) sb.append('-')
            val v = b[i].toInt() and 0xFF
            sb.append(hex[v ushr 4]).append(hex[v and 0x0F])
        }
        return sb.toString()
    }

    /** Pure-Kotlin FIPS 180-4 SHA-1 for RFC 4122 UUIDv5 (not used for cryptographic signing). */
    internal fun sha1(message: ByteArray): ByteArray {
        val bitLen = message.size.toLong() * 8L
        val padLen = ((56 - (message.size + 1) % 64) + 64) % 64
        val padded = ByteArray(message.size + 1 + padLen + 8)
        message.copyInto(padded, 0)
        padded[message.size] = 0x80.toByte()
        for (i in 0 until 8) {
            padded[padded.size - 8 + i] = ((bitLen ushr (56 - i * 8)) and 0xFFL).toByte()
        }

        var h0 = 0x67452301
        var h1 = 0xEFCDAB89.toInt()
        var h2 = 0x98BADCFE.toInt()
        var h3 = 0x10325476
        var h4 = 0xC3D2E1F0.toInt()

        val w = IntArray(80)
        var off = 0
        while (off < padded.size) {
            for (i in 0 until 16) {
                val p = off + i * 4
                w[i] = ((padded[p].toInt() and 0xFF) shl 24) or
                    ((padded[p + 1].toInt() and 0xFF) shl 16) or
                    ((padded[p + 2].toInt() and 0xFF) shl 8) or
                    (padded[p + 3].toInt() and 0xFF)
            }
            for (i in 16 until 80) {
                w[i] = (w[i - 3] xor w[i - 8] xor w[i - 14] xor w[i - 16]).rotateLeft(1)
            }
            var a = h0
            var b = h1
            var c = h2
            var d = h3
            var e = h4
            for (i in 0 until 80) {
                val f: Int
                val k: Int
                when (i) {
                    in 0..19 -> {
                        f = (b and c) or (b.inv() and d)
                        k = 0x5A827999
                    }

                    in 20..39 -> {
                        f = b xor c xor d
                        k = 0x6ED9EBA1
                    }

                    in 40..59 -> {
                        f = (b and c) or (b and d) or (c and d)
                        k = 0x8F1BBCDC.toInt()
                    }

                    else -> {
                        f = b xor c xor d
                        k = 0xCA62C1D6.toInt()
                    }
                }
                val temp = a.rotateLeft(5) + f + e + k + w[i]
                e = d
                d = c
                c = b.rotateLeft(30)
                b = a
                a = temp
            }
            h0 += a
            h1 += b
            h2 += c
            h3 += d
            h4 += e
            off += 64
        }

        val out = ByteArray(20)
        val hs = intArrayOf(h0, h1, h2, h3, h4)
        for (i in 0 until 5) {
            out[i * 4] = ((hs[i] ushr 24) and 0xFF).toByte()
            out[i * 4 + 1] = ((hs[i] ushr 16) and 0xFF).toByte()
            out[i * 4 + 2] = ((hs[i] ushr 8) and 0xFF).toByte()
            out[i * 4 + 3] = (hs[i] and 0xFF).toByte()
        }
        return out
    }
}

package app.linkpoint.worlds.host

import app.linkpoint.worlds.format.WorldObject
import app.linkpoint.worlds.format.XmlEscape
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Base64
import java.util.UUID
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.roundToInt

/**
 * The Linden/OpenSim wire layer world-host speaks: packet framing, the
 * message numbers it uses, little-endian field codec, LayerData terrain
 * compression, ObjectUpdate encoding and LLSD-XML writing.
 *
 * This is a deliberate, minimal re-implementation of the shapes the
 * Linkpoint viewer's MockGrid fixture (core testFixtures) and core
 * net/scene/terrain packages use, because world-host must build with zero
 * dependencies in this repo and cannot import the Android core. The
 * duplication is contained in this file; if linkpoint-base ever publishes
 * its wire layer as a consumable artifact, this file is what gets deleted.
 * Message numbers are from the official message_template.msg (frequency is
 * part of the number: High 1 byte, Medium 0xFF+1, Low 0xFFFF+2,
 * Fixed 0xFFFFFF+1).
 */
object PacketFlags {
    const val ZEROCODE = 0x80
    const val RELIABLE = 0x40
    const val ACK = 0x10
}

object Msg {
    private fun high(n: Int) = n

    private fun medium(n: Int) = 0xFF00 or n

    private fun low(n: Int) = (0xFFFF0000L or n.toLong()).toInt()

    private fun fixed(n: Int) = (0xFFFFFF00L or n.toLong()).toInt()

    val PacketAck = fixed(0xFB)
    val StartPingCheck = high(1)
    val CompletePingCheck = high(2)
    val AgentUpdate = high(4)
    val AgentRequestSit = high(6)
    val AgentSit = high(7)
    val LayerData = high(11)
    val ObjectUpdate = high(12)
    val ImprovedTerseObjectUpdate = high(15)
    val KillObject = high(16)
    val AvatarSitResponse = high(21)
    val CoarseLocationUpdate = medium(6)
    val ObjectProperties = medium(9)
    val ObjectPropertiesFamily = medium(10)
    val RequestObjectPropertiesFamily = medium(5)
    val UseCircuitCode = low(3)
    val TeleportLocationRequest = low(63)
    val TeleportLocal = low(64)
    val TeleportLandmarkRequest = low(65)
    val ChatFromViewer = low(80)
    val AgentThrottle = low(81)
    val ObjectSelect = low(110)
    val ChatFromSimulator = low(139)
    val RegionHandshake = low(148)
    val RegionHandshakeReply = low(149)
    val CompleteAgentMovement = low(249)
    val AgentMovementComplete = low(250)
    val LogoutRequest = low(252)
    val LogoutReply = low(253)
    val UUIDNameRequest = low(235)
    val UUIDNameReply = low(236)
    val MoneyBalanceRequest = low(313)
    val MoneyBalanceReply = low(314)
    val OnlineNotification = low(322)
}

class Packet(
    val flags: Int,
    val sequence: Int,
    val messageId: Int,
    val body: ByteArray,
    val acks: List<Int>,
) {
    val reliable: Boolean get() = flags and PacketFlags.RELIABLE != 0
}

object PacketCodec {
    private const val HEADER = 6

    fun encode(
        sequence: Int,
        flags: Int,
        messageId: Int,
        body: ByteArray,
    ): ByteArray {
        val out = ByteArrayOutputStream(body.size + 16)
        out.write(flags and PacketFlags.ZEROCODE.inv() and PacketFlags.ACK.inv())
        out.write(sequence ushr 24)
        out.write(sequence ushr 16)
        out.write(sequence ushr 8)
        out.write(sequence)
        out.write(0)
        writeMessageNumber(out, messageId)
        out.write(body)
        return out.toByteArray()
    }

    fun decode(
        data: ByteArray,
        length: Int = data.size,
    ): Packet {
        require(length >= HEADER + 1) { "Packet too short" }
        val flags = data[0].toInt() and 0xFF
        val seq =
            ((data[1].toInt() and 0xFF) shl 24) or ((data[2].toInt() and 0xFF) shl 16) or
                ((data[3].toInt() and 0xFF) shl 8) or (data[4].toInt() and 0xFF)
        val extra = data[5].toInt() and 0xFF
        var end = length
        val acks = ArrayList<Int>()
        if (flags and PacketFlags.ACK != 0) {
            val count = data[end - 1].toInt() and 0xFF
            end -= 1
            require(end - count * 4 >= HEADER + extra) { "Bad appended ack count" }
            for (i in 0 until count) {
                val at = end - (count - i) * 4
                acks.add(
                    ((data[at].toInt() and 0xFF) shl 24) or ((data[at + 1].toInt() and 0xFF) shl 16) or
                        ((data[at + 2].toInt() and 0xFF) shl 8) or (data[at + 3].toInt() and 0xFF),
                )
            }
            end -= count * 4
        }
        val start = HEADER + extra
        require(start < end) { "Packet has no message" }
        val payload = if (flags and PacketFlags.ZEROCODE != 0) zeroDecode(data, start, end) else data.copyOfRange(start, end)
        val (id, used) = readMessageNumber(payload)
        return Packet(flags, seq, id, payload.copyOfRange(used, payload.size), acks)
    }

    private fun writeMessageNumber(
        out: ByteArrayOutputStream,
        id: Int,
    ) {
        when {
            (id ushr 8) == 0xFFFFFF -> {
                out.write(0xFF)
                out.write(0xFF)
                out.write(0xFF)
                out.write(id and 0xFF)
            }

            (id ushr 16) == 0xFFFF -> {
                out.write(0xFF)
                out.write(0xFF)
                out.write((id ushr 8) and 0xFF)
                out.write(id and 0xFF)
            }

            (id ushr 8) == 0xFF -> {
                out.write(0xFF)
                out.write(id and 0xFF)
            }

            else -> {
                out.write(id and 0xFF)
            }
        }
    }

    private fun readMessageNumber(p: ByteArray): Pair<Int, Int> {
        fun b(i: Int): Int {
            require(i < p.size) { "Truncated message number" }
            return p[i].toInt() and 0xFF
        }
        val b0 = b(0)
        if (b0 != 0xFF) return b0 to 1
        val b1 = b(1)
        if (b1 != 0xFF) return (0xFF00 or b1) to 2
        val b2 = b(2)
        val b3 = b(3)
        return if (b2 == 0xFF) {
            ((0xFFFFFF00L or b3.toLong()).toInt() to 4)
        } else {
            ((0xFFFF0000L or ((b2 shl 8) or b3).toLong()).toInt() to 4)
        }
    }

    fun zeroDecode(
        src: ByteArray,
        from: Int,
        to: Int,
    ): ByteArray {
        val out = ByteArrayOutputStream((to - from) * 2)
        var i = from
        while (i < to) {
            val b = src[i++]
            if (b.toInt() == 0) {
                val n = if (i < to) src[i++].toInt() and 0xFF else 1
                repeat(n) { out.write(0) }
            } else {
                out.write(b.toInt())
            }
        }
        return out.toByteArray()
    }
}

/** Little-endian field writer for message bodies (same shapes as core WireWriter). */
class WireWriter {
    private val out = ByteArrayOutputStream()

    fun u8(v: Int) = apply { out.write(v and 0xFF) }

    fun bool(v: Boolean) = u8(if (v) 1 else 0)

    fun u16(v: Int) =
        apply {
            out.write(v and 0xFF)
            out.write((v ushr 8) and 0xFF)
        }

    fun u32(v: Long) = apply { for (s in 0..24 step 8) out.write(((v ushr s) and 0xFF).toInt()) }

    fun s32(v: Int) = u32(v.toLong() and 0xFFFFFFFFL)

    fun u64(v: Long) = apply { for (s in 0..56 step 8) out.write(((v ushr s) and 0xFF).toInt()) }

    fun f32(v: Float) = s32(java.lang.Float.floatToIntBits(v))

    fun uuid(v: UUID) =
        apply {
            for (s in 56 downTo 0 step 8) out.write(((v.mostSignificantBits ushr s) and 0xFF).toInt())
            for (s in 56 downTo 0 step 8) out.write(((v.leastSignificantBits ushr s) and 0xFF).toInt())
        }

    fun vec3(
        x: Float,
        y: Float,
        z: Float,
    ) = apply {
        f32(x)
        f32(y)
        f32(z)
    }

    fun bytes(b: ByteArray) = apply { out.write(b) }

    fun str1(s: String) =
        apply {
            val b = truncateUtf8(s, 254)
            u8(b.size + 1)
            out.write(b)
            out.write(0)
        }

    fun str2(s: String) =
        apply {
            val b = truncateUtf8(s, 65534)
            u16(b.size + 1)
            out.write(b)
            out.write(0)
        }

    fun bin1(b: ByteArray) =
        apply {
            val len = b.size.coerceAtMost(255)
            u8(len)
            out.write(b, 0, len)
        }

    fun bin2(b: ByteArray) =
        apply {
            require(b.size <= 65535)
            u16(b.size)
            out.write(b)
        }

    fun toByteArray(): ByteArray = out.toByteArray()

    companion object {
        fun truncateUtf8(
            s: String,
            maxBytes: Int,
        ): ByteArray {
            val raw = s.toByteArray(Charsets.UTF_8)
            if (raw.size <= maxBytes) return raw
            var end = maxBytes
            while (end > 0 && (raw[end].toInt() and 0xC0) == 0x80) {
                end--
            }
            return raw.copyOf(end)
        }
    }
}

class WireReader(
    bytes: ByteArray,
) {
    private val buf = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
    val remaining: Int get() = buf.remaining()

    private inline fun <T> guard(
        n: Int,
        f: () -> T,
    ): T {
        require(buf.remaining() >= n) { "Truncated message" }
        return f()
    }

    fun u8() = guard(1) { buf.get().toInt() and 0xFF }

    fun u16() = guard(2) { buf.short.toInt() and 0xFFFF }

    fun u32() = guard(4) { buf.int.toLong() and 0xFFFFFFFFL }

    fun u64() = guard(8) { buf.long }

    fun f32() = guard(4) { buf.float }

    fun uuid(): UUID =
        guard(16) {
            var msb = 0L
            var lsb = 0L
            repeat(8) { msb = (msb shl 8) or (buf.get().toLong() and 0xFF) }
            repeat(8) { lsb = (lsb shl 8) or (buf.get().toLong() and 0xFF) }
            UUID(msb, lsb)
        }

    fun vec3(): FloatArray = floatArrayOf(f32(), f32(), f32())

    fun bytes(n: Int): ByteArray = guard(n) { ByteArray(n).also { buf.get(it) } }

    fun str1(): String = text(bytes(u8()))

    fun str2(): String = text(bytes(u16()))

    private fun text(b: ByteArray): String {
        var end = b.size
        while (end > 0 && b[end - 1].toInt() == 0) end--
        return String(b, 0, end, Charsets.UTF_8)
    }
}

/** Bit order of LayerData: MSB first per byte, wide values LSB-byte first. */
class BitWriter(
    capacity: Int = 4096,
) {
    private var data = ByteArray(capacity)
    private var bytePos = 0
    private var bitPos = 0

    private fun ensure() {
        if (bytePos >= data.size) data = data.copyOf(data.size * 2)
    }

    fun bits(
        value: Long,
        count: Int,
    ) {
        var left = count
        var byteIndex = 0
        while (left > 0) {
            val take = minOf(8, left)
            val chunk = ((value ushr (8 * byteIndex)) and 0xFF).toInt()
            for (i in take - 1 downTo 0) {
                ensure()
                val bit = (chunk shr i) and 1
                val mask = 0x80 shr bitPos
                data[bytePos] = if (bit != 0) (data[bytePos].toInt() or mask).toByte() else (data[bytePos].toInt() and mask.inv()).toByte()
                if (++bitPos >= 8) {
                    bitPos = 0
                    bytePos++
                }
            }
            byteIndex++
            left -= take
        }
    }

    fun bits(
        value: Int,
        count: Int,
    ) = bits(value.toLong() and 0xFFFFFFFFL, count)

    fun float(f: Float) =
        bits(
            java.lang.Float
                .floatToIntBits(f)
                .toLong() and 0xFFFFFFFFL,
            32,
        )

    fun toByteArray(): ByteArray = data.copyOf(bytePos + if (bitPos > 0) 1 else 0)
}

class BitReader(
    private val data: ByteArray,
) {
    private var bytePos = 0
    private var bitPos = 0

    private fun bit(): Int {
        require(bytePos < data.size) { "Ran out of terrain data" }
        val b = (data[bytePos].toInt() shr (7 - bitPos)) and 1
        if (++bitPos >= 8) {
            bitPos = 0
            bytePos++
        }
        return b
    }

    fun bits(count: Int): Long {
        var out = 0L
        var left = count
        var byteIndex = 0
        while (left > 0) {
            val take = minOf(8, left)
            var v = 0
            repeat(take) { v = (v shl 1) or bit() }
            out = out or (v.toLong() shl (8 * byteIndex))
            byteIndex++
            left -= take
        }
        return out
    }

    fun int(count: Int): Int = bits(count).toInt()

    fun float(): Float = java.lang.Float.intBitsToFloat(bits(32).toInt())
}

/**
 * LayerData terrain codec (DCT patch compression), encoder and decoder.
 * Mirrors the viewer's TerrainEncoder fixture / TerrainDecoder pair so a
 * hosted world's terrain decodes in the real viewer; the test harness
 * round-trips through [decode] to prove the shapes agree.
 */
object TerrainCodec {
    const val LAYER_LAND = 0x4C
    private const val OO_SQRT2 = 0.7071067811865475f
    private val quantize = FloatArray(256) { 1f / (1f + 2f * ((it % 16) + (it / 16))) }
    private val dequantize = FloatArray(256) { 1f + 2f * ((it % 16) + (it / 16)) }
    private val cosines =
        FloatArray(256).also { t ->
            val h = (PI.toFloat() * 0.5f / 16f)
            for (u in 0 until 16) for (n in 0 until 16) t[u * 16 + n] = cos((2f * n + 1f) * u * h)
        }
    val copyMatrix =
        IntArray(256).also { m ->
            var diag = false
            var right = true
            var i = 0
            var j = 0
            var count = 0
            while (i < 16 && j < 16) {
                m[j * 16 + i] = count++
                if (!diag) {
                    if (right) {
                        if (i < 15) i++ else j++
                        right = false
                        diag = true
                    } else {
                        if (j < 15) j++ else i++
                        right = true
                        diag = true
                    }
                } else {
                    if (right) {
                        i++
                        j--
                        if (i == 15 || j == 0) diag = false
                    } else {
                        i--
                        j++
                        if (j == 15 || i == 0) diag = false
                    }
                }
            }
        }

    /** LayerData payload (after the type byte) carrying patches (x, y, 16x16 heights). */
    fun encodeLayer(patches: List<Triple<Int, Int, FloatArray>>): ByteArray {
        val w = BitWriter()
        w.bits(264, 16)
        w.bits(16, 8)
        w.bits(LAYER_LAND, 8)
        for ((x, y, data) in patches) encodePatch(w, data, x, y)
        w.bits(97, 8)
        return w.toByteArray()
    }

    private fun encodePatch(
        w: BitWriter,
        data: FloatArray,
        x: Int,
        y: Int,
    ) {
        val zmin = data.min()
        val zmax = data.max()
        val range = ((zmax - zmin) + 1f).toInt()
        val prequant = 10
        val premult = (1f / range) * (1 shl prequant)
        val sub = (1 shl (prequant - 1)).toFloat() + zmin * premult
        val block = FloatArray(256) { data[it] * premult - sub }
        val ftemp = FloatArray(256)
        for (line in 0 until 16) {
            val ls = line * 16
            var total = 0f
            for (n in 0 until 16) total += block[ls + n]
            ftemp[ls] = OO_SQRT2 * total
            for (u in 1 until 16) {
                total = 0f
                for (n in 0 until 16) total += block[ls + n] * cosines[u * 16 + n]
                ftemp[ls + u] = total
            }
        }
        val itemp = IntArray(256)
        val oosob = 2f / 16f
        for (col in 0 until 16) {
            var total = 0f
            for (n in 0 until 16) total += ftemp[16 * n + col]
            itemp[copyMatrix[col]] = (OO_SQRT2 * total * oosob * quantize[col]).toInt()
            for (u in 1 until 16) {
                total = 0f
                for (n in 0 until 16) total += ftemp[16 * n + col] * cosines[u * 16 + n]
                itemp[copyMatrix[16 * u + col]] = (total * oosob * quantize[16 * u + col]).toInt()
            }
        }
        var wbits = 2
        for (v in itemp) {
            var t = abs(v)
            var b = 0
            while (t > 0) {
                b++
                t = t shr 1
            }
            if (b + 1 > wbits) wbits = b + 1
        }
        val quantWBits = (136 and 0xF0) or (wbits - 2)
        w.bits(quantWBits, 8)
        w.float(zmin)
        w.bits(range, 16)
        w.bits((y and 0x1F) + (x shl 5), 10)
        var lastNonZero = 255
        while (lastNonZero >= 0 && itemp[lastNonZero] == 0) lastNonZero--
        for (i in 0 until 256) {
            if (i > lastNonZero) {
                w.bits(2, 2)
                return
            }
            val t = itemp[i]
            if (t == 0) {
                w.bits(0, 1)
            } else {
                w.bits(if (t < 0) 7 else 6, 3)
                w.bits(abs(t), wbits)
            }
        }
    }

    class Patch(
        val x: Int,
        val y: Int,
        val heights: FloatArray,
    )

    /** Decode a LayerData payload (after the type byte). Test/verification use. */
    fun decodeLayer(data: ByteArray): List<Patch> {
        val r = BitReader(data)
        r.int(16)
        val patchSize = r.int(8)
        val type = r.int(8)
        require(patchSize == 16 && type == LAYER_LAND) { "Unsupported LayerData patchSize=$patchSize type=$type" }
        val patches = ArrayList<Patch>()
        val coeffs = IntArray(256)
        while (true) {
            val quantWBits = r.int(8)
            if (quantWBits == 97) break
            val dcOffset = r.float()
            val range = r.int(16)
            val patchIds = r.int(10)
            val wordBits = (quantWBits and 0x0F) + 2
            var n = 0
            while (n < 256) {
                if (r.int(1) == 0) {
                    coeffs[n++] = 0
                    continue
                }
                if (r.int(1) == 0) {
                    while (n < 256) coeffs[n++] = 0
                    break
                }
                val negative = r.int(1) != 0
                val v = r.int(wordBits)
                coeffs[n++] = if (negative) -v else v
            }
            patches += Patch(patchIds shr 5, patchIds and 0x1F, reconstruct(coeffs, quantWBits, range, dcOffset))
        }
        return patches
    }

    private fun reconstruct(
        coeffs: IntArray,
        quantWBits: Int,
        range: Int,
        dcOffset: Float,
    ): FloatArray {
        val prequant = (quantWBits shr 4) + 2
        val quantize = 1 shl prequant
        val mult = (1f / quantize) * range
        val addval = mult * (1 shl (prequant - 1)) + dcOffset
        val block = FloatArray(256) { coeffs[copyMatrix[it]] * dequantize[it] }
        val tmp = FloatArray(256)
        for (c in 0 until 16) {
            for (n in 0 until 16) {
                var total = OO_SQRT2 * block[c]
                for (u in 1 until 16) total += block[u * 16 + c] * cosines[u * 16 + n]
                tmp[16 * n + c] = total
            }
        }
        val oosob = 2f / 16f
        for (line in 0 until 16) {
            val ls = line * 16
            for (n in 0 until 16) {
                var total = OO_SQRT2 * tmp[ls]
                for (u in 1 until 16) total += tmp[ls + u] * cosines[u * 16 + n]
                block[ls + n] = total * oosob
            }
        }
        return FloatArray(256) { block[it] * mult + addval }
    }
}

/**
 * ObjectUpdate (full) encoding for scene objects and avatars. Prim shape
 * parameters beyond profile/path curve are not carried by .lpworld v1, so
 * defaults are sent (documented gap); TextureEntry/ExtraParams/
 * ParticleSystem blobs from the package are preserved verbatim.
 */
object ObjectUpdateEncoder {
    const val PCODE_PRIM = 9
    const val PCODE_AVATAR = 47
    const val DEFAULT_MAX_PACKET_BYTES = 1200
    const val MAX_OBJECTS_PER_PACKET = 255
    private const val OBJECT_UPDATE_HEADER_BYTES = 11

    // Default TextureEntry: null texture, white, repeat 1, no glow/fullbright.
    // Each section is default value + 0 terminator, as in the fixture encoder.
    val DEFAULT_TEXTURE_ENTRY: ByteArray =
        run {
            val out = ByteArrayOutputStream()
            out.write(ByteArray(16))
            out.write(0) // texture UUID (null)
            out.write(byteArrayOf(0, 0, 0, 0))
            out.write(0) // colour (inverted: white)

            fun f(v: Float) {
                out.write(
                    ByteBuffer
                        .allocate(4)
                        .order(ByteOrder.LITTLE_ENDIAN)
                        .putFloat(v)
                        .array(),
                )
                out.write(0)
            }
            f(1f)
            f(1f) // repeat U/V
            repeat(3) {
                out.write(byteArrayOf(0, 0))
                out.write(0)
            } // offset U/V, rotation
            repeat(3) {
                out.write(0)
                out.write(0)
            } // bump/fullbright, media, glow
            out.toByteArray()
        }

    private fun b64(s: String): ByteArray =
        if (s.isEmpty()) ByteArray(0) else runCatching { Base64.getDecoder().decode(s) }.getOrDefault(ByteArray(0))

    private fun extraParams(o: WorldObject): ByteArray {
        val preserved = b64(o.extraParams)
        if (preserved.isNotEmpty()) return preserved
        val sculpt = runCatching { UUID.fromString(o.sculptTexture) }.getOrNull()
        if (sculpt != null && sculpt != UUID(0, 0)) {
            val payload = WireWriter().uuid(sculpt).u8(o.sculptType).toByteArray()
            return WireWriter()
                .u8(1)
                .u16(0x30)
                .u32(payload.size.toLong())
                .bytes(payload)
                .toByteArray()
        }
        return byteArrayOf(0)
    }

    // Quantized prim-shape defaults (PrimParams defaults in the viewer core),
    // with the object's own profile/path curves substituted.
    private fun shapeQuant(): IntArray =
        intArrayOf(
            0,
            0, // path begin/end
            100,
            100, // path scale x/y (200 - 1.0/0.01)
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0, // shear, twist, twist begin, radius offset, taper, revolutions, skew
            0,
            0,
            0, // profile begin/end/hollow
        )

    private fun writeObjectData(
        w: WireWriter,
        localId: Long,
        fullId: UUID,
        parentLocalId: Long,
        pcode: Int,
        position: FloatArray,
        rotationXyzw: DoubleArray,
        scale: FloatArray,
        obj: WorldObject? = null,
        velocity: FloatArray = floatArrayOf(0f, 0f, 0f),
    ) {
        val motion = WireWriter()
        if (pcode == PCODE_AVATAR) {
            motion
                .f32(0f)
                .f32(0f)
                .f32(1f)
                .f32(0f) // collision plane
        }
        motion
            .vec3(position[0], position[1], position[2])
            .vec3(velocity[0], velocity[1], velocity[2])
            .vec3(0f, 0f, 0f)
        val sign = if (rotationXyzw[3] < 0) -1.0 else 1.0
        motion
            .vec3(
                (rotationXyzw[0] * sign).toFloat(),
                (rotationXyzw[1] * sign).toFloat(),
                (rotationXyzw[2] * sign).toFloat(),
            ).vec3(0f, 0f, 0f)
        val q = shapeQuant()
        w
            .u32(localId)
            .u8(0)
            .uuid(fullId)
            .u32(0)
            .u8(pcode)
            .u8(0)
            .u8(0)
            .vec3(scale[0], scale[1], scale[2])
            .bin1(motion.toByteArray())
        w.u32(parentLocalId).u32(0)
        w
            .u8(obj?.pathCurve ?: 0x10)
            .u8(obj?.profileCurve ?: 1)
            .u16(q[0])
            .u16(q[1])
            .u8(q[2])
            .u8(q[3])
        for (i in 4..12) w.u8(q[i] and 0xFF)
        w.u16(q[13]).u16(q[14]).u16(q[15])
        val te = obj?.let { b64(it.textureEntry) }?.takeIf { it.isNotEmpty() } ?: DEFAULT_TEXTURE_ENTRY
        w
            .bin2(te)
            .bin1(ByteArray(0))
            .bin2(ByteArray(0))
            .bin2(ByteArray(0))
        w
            .str1(obj?.text ?: "")
            .bytes(ByteArray(4))
            .str1("")
            .bin1(obj?.let { b64(it.particleSystem) } ?: ByteArray(0))
            .bin1(obj?.let { extraParams(it) } ?: byteArrayOf(0))
        val sound = obj?.soundId?.let { runCatching { UUID.fromString(it) }.getOrNull() } ?: UUID(0, 0)
        w
            .uuid(sound)
            .uuid(UUID(0, 0))
            .f32(if (sound == UUID(0, 0)) 0f else 1f)
            .u8(0)
            .f32(0f)
            .u8(0)
            .vec3(0f, 0f, 0f)
            .vec3(0f, 0f, 0f)
    }

    fun full(
        localId: Long,
        fullId: UUID,
        parentLocalId: Long,
        pcode: Int,
        position: FloatArray,
        rotationXyzw: DoubleArray,
        scale: FloatArray,
        obj: WorldObject? = null,
        velocity: FloatArray = floatArrayOf(0f, 0f, 0f),
    ): ByteArray {
        val w = WireWriter().u64(0).u16(0).u8(1)
        writeObjectData(w, localId, fullId, parentLocalId, pcode, position, rotationXyzw, scale, obj, velocity)
        return w.toByteArray()
    }

    /**
     * Canonical deterministic full UUID for a scene object ID.
     * Valid UUID strings are parsed directly; non-UUID starter/template IDs
     * are deterministically hashed with UUID v3 (MD5 name-based).
     */
    fun fullIdFor(objectId: String): UUID =
        runCatching { UUID.fromString(objectId) }
            .getOrElse { UUID.nameUUIDFromBytes(objectId.toByteArray(Charsets.UTF_8)) }

    fun objectDataFromWorldObject(
        o: WorldObject,
        localId: Long,
        parentLocalId: Long,
    ): ByteArray {
        val fullId = fullIdFor(o.id)
        val w = WireWriter()
        writeObjectData(
            w,
            localId,
            fullId,
            parentLocalId,
            PCODE_PRIM,
            floatArrayOf(o.position[0].toFloat(), o.position[1].toFloat(), o.position[2].toFloat()),
            doubleArrayOf(o.rotation[0], o.rotation[1], o.rotation[2], o.rotation[3]),
            floatArrayOf(o.scale[0].toFloat(), o.scale[1].toFloat(), o.scale[2].toFloat()),
            o,
        )
        return w.toByteArray()
    }

    fun fromWorldObject(
        o: WorldObject,
        localId: Long,
        parentLocalId: Long,
    ): ByteArray {
        val fullId = fullIdFor(o.id)
        return full(
            localId,
            fullId,
            parentLocalId,
            PCODE_PRIM,
            floatArrayOf(o.position[0].toFloat(), o.position[1].toFloat(), o.position[2].toFloat()),
            doubleArrayOf(o.rotation[0], o.rotation[1], o.rotation[2], o.rotation[3]),
            floatArrayOf(o.scale[0].toFloat(), o.scale[1].toFloat(), o.scale[2].toFloat()),
            o,
        )
    }

    /**
     * Pack scene objects into multi-object ObjectUpdate packet bodies up to
     * [MAX_OBJECTS_PER_PACKET] objects and [maxPacketBytes] bytes per packet.
     * Any single object whose record exceeds [maxPacketBytes] is emitted alone
     * in its own ObjectUpdate packet with count = 1.
     */
    fun batchFromWorldObjects(
        objects: List<WorldObject>,
        localIdByObjectId: Map<String, Long>,
        maxPacketBytes: Int = DEFAULT_MAX_PACKET_BYTES,
    ): List<ByteArray> {
        if (objects.isEmpty()) return emptyList()
        val packets = ArrayList<ByteArray>()
        val currentBatch = ArrayList<ByteArray>()
        var currentSize = OBJECT_UPDATE_HEADER_BYTES

        fun flush() {
            if (currentBatch.isEmpty()) return
            val w = WireWriter().u64(0).u16(0).u8(currentBatch.size)
            for (record in currentBatch) w.bytes(record)
            packets += w.toByteArray()
            currentBatch.clear()
            currentSize = OBJECT_UPDATE_HEADER_BYTES
        }

        for (obj in objects) {
            val localId = localIdByObjectId[obj.id] ?: continue
            val parentLocalId = if (obj.parentId.isEmpty()) 0L else (localIdByObjectId[obj.parentId] ?: 0L)
            val record = runCatching { objectDataFromWorldObject(obj, localId, parentLocalId) }.getOrNull() ?: continue
            if (currentBatch.isNotEmpty() &&
                (currentBatch.size >= MAX_OBJECTS_PER_PACKET || currentSize + record.size > maxPacketBytes)
            ) {
                flush()
            }
            currentBatch += record
            currentSize += record.size
            if (currentBatch.size >= MAX_OBJECTS_PER_PACKET || currentSize >= maxPacketBytes) {
                flush()
            }
        }
        flush()
        return packets
    }
}

/**
 * Compact ImprovedTerseObjectUpdate (High 15) encoder/decoder with quantized
 * velocity ([-128, 128]), acceleration ([-64, 64]), rotation ([-1, 1]), and
 * angular velocity ([-64, 64]) blocks matching the SL/OpenSim wire format.
 */
object TerseObjectUpdateCodec {
    const val VELOCITY_RANGE = 128f
    const val ACCEL_RANGE = 64f
    const val ROTATION_RANGE = 1f
    const val ANGVEL_RANGE = 64f

    /** Max avatar entries per UDP datagram to keep payloads well under MTU. */
    const val MAX_ENTRIES_PER_PACKET = 16

    data class Entry(
        val localId: Long,
        val isAvatar: Boolean,
        val position: Vec3,
        val velocity: Vec3,
        val rotation: Quat,
    )

    fun quantizeU16(
        value: Float,
        min: Float,
        max: Float,
    ): Int {
        val clamped = (if (value.isFinite()) value else 0f).coerceIn(min, max)
        val norm = (clamped - min) / (max - min)
        return (norm * 65535f).roundToInt().coerceIn(0, 65535)
    }

    fun dequantizeU16(
        q: Int,
        min: Float,
        max: Float,
    ): Float {
        val norm = (q and 0xFFFF) / 65535f
        return min + norm * (max - min)
    }

    fun encode(
        entries: List<Entry>,
        regionHandle: Long = (1000L * 256 shl 32) or (1001L * 256),
        timeDilation: Int = 65535,
    ): ByteArray {
        val count = entries.size.coerceAtMost(255)
        val w = WireWriter().u64(regionHandle).u16(timeDilation).u8(count)
        for (entry in entries.take(count)) {
            val data =
                WireWriter()
                    .u32(entry.localId)
                    .u8(0) // state
                    .u8(if (entry.isAvatar) 1 else 0)
            if (entry.isAvatar) {
                data
                    .f32(0f)
                    .f32(0f)
                    .f32(1f)
                    .f32(0f) // collision plane
            }
            data
                .vec3(entry.position.x, entry.position.y, entry.position.z)
                .u16(quantizeU16(entry.velocity.x, -VELOCITY_RANGE, VELOCITY_RANGE))
                .u16(quantizeU16(entry.velocity.y, -VELOCITY_RANGE, VELOCITY_RANGE))
                .u16(quantizeU16(entry.velocity.z, -VELOCITY_RANGE, VELOCITY_RANGE))
                .u16(quantizeU16(0f, -ACCEL_RANGE, ACCEL_RANGE))
                .u16(quantizeU16(0f, -ACCEL_RANGE, ACCEL_RANGE))
                .u16(quantizeU16(0f, -ACCEL_RANGE, ACCEL_RANGE))
                .u16(quantizeU16(entry.rotation.x, -ROTATION_RANGE, ROTATION_RANGE))
                .u16(quantizeU16(entry.rotation.y, -ROTATION_RANGE, ROTATION_RANGE))
                .u16(quantizeU16(entry.rotation.z, -ROTATION_RANGE, ROTATION_RANGE))
                .u16(quantizeU16(entry.rotation.w, -ROTATION_RANGE, ROTATION_RANGE))
                .u16(quantizeU16(0f, -ANGVEL_RANGE, ANGVEL_RANGE))
                .u16(quantizeU16(0f, -ANGVEL_RANGE, ANGVEL_RANGE))
                .u16(quantizeU16(0f, -ANGVEL_RANGE, ANGVEL_RANGE))
            w.bin1(data.toByteArray()).bin2(ByteArray(0))
        }
        return w.toByteArray()
    }

    fun decode(body: ByteArray): List<Entry> {
        val r = WireReader(body)
        r.u64() // regionHandle
        r.u16() // timeDilation
        val count = r.u8()
        val entries = ArrayList<Entry>(count)
        repeat(count) {
            val dataLen = r.u8()
            val dr = WireReader(r.bytes(dataLen))
            val localId = dr.u32()
            dr.u8() // state
            val isAvatar = dr.u8() != 0
            if (isAvatar) {
                dr.bytes(16) // collision plane
            }
            val px = dr.f32()
            val py = dr.f32()
            val pz = dr.f32()
            val vx = dequantizeU16(dr.u16(), -VELOCITY_RANGE, VELOCITY_RANGE)
            val vy = dequantizeU16(dr.u16(), -VELOCITY_RANGE, VELOCITY_RANGE)
            val vz = dequantizeU16(dr.u16(), -VELOCITY_RANGE, VELOCITY_RANGE)
            dr.u16()
            dr.u16()
            dr.u16() // accel
            val rx = dequantizeU16(dr.u16(), -ROTATION_RANGE, ROTATION_RANGE)
            val ry = dequantizeU16(dr.u16(), -ROTATION_RANGE, ROTATION_RANGE)
            val rz = dequantizeU16(dr.u16(), -ROTATION_RANGE, ROTATION_RANGE)
            val rw = dequantizeU16(dr.u16(), -ROTATION_RANGE, ROTATION_RANGE)
            dr.u16()
            dr.u16()
            dr.u16() // angvel
            val teLen = r.u16()
            if (teLen > 0) r.bytes(teLen)
            entries +=
                Entry(
                    localId = localId,
                    isAvatar = isAvatar,
                    position = Vec3(px, py, pz),
                    velocity = Vec3(vx, vy, vz),
                    rotation = Quat(rx, ry, rz, rw).normalized(),
                )
        }
        return entries
    }
}

/** Minimal LLSD-XML writer (map/array/string/integer/real/boolean/uuid). */
object LlsdXml {
    fun render(value: Any?): String =
        buildString {
            append("<llsd>")
            write(value)
            append("</llsd>")
        }

    private fun StringBuilder.write(v: Any?) {
        when (v) {
            null -> {
                append("<undef />")
            }

            is Map<*, *> -> {
                append("<map>")
                for ((k, value) in v) {
                    append("<key>").append(escape(k.toString())).append("</key>")
                    write(value)
                }
                append("</map>")
            }

            is List<*> -> {
                append("<array>")
                for (e in v) write(e)
                append("</array>")
            }

            is UUID -> {
                append("<uuid>").append(v).append("</uuid>")
            }

            is Boolean -> {
                append("<boolean>").append(if (v) "1" else "0").append("</boolean>")
            }

            is Int, is Long -> {
                append("<integer>").append(v).append("</integer>")
            }

            is Double, is Float -> {
                append("<real>").append(v).append("</real>")
            }

            else -> {
                append("<string>").append(escape(v.toString())).append("</string>")
            }
        }
    }

    fun escape(s: String): String = XmlEscape.escape(s)
}

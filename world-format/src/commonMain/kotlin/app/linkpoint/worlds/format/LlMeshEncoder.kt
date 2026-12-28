package app.linkpoint.worlds.format

import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import kotlin.math.sqrt

/** Platform zlib compression hook (implemented in jvmMain via java.util.zip.Deflater). */
fun interface ZlibDeflater {
    fun deflate(data: ByteArray): ByteArray
}

/** Platform zlib decompression hook (implemented in jvmMain via java.util.zip.Inflater). */
fun interface ZlibInflater {
    fun inflate(data: ByteArray): ByteArray
}

/** Right-handed Y-up (glTF 2.0) -> right-handed Z-up meters (classic .lpworld / SL) math. */
object GltfCoords {
    /** (x, y, z)_Y-up -> (x, -z, y)_Z-up. Determinant +1 (preserves right-handedness & winding). */
    fun yUpToZUp(
        x: Double,
        y: Double,
        z: Double,
    ): DoubleArray = doubleArrayOf(x, -z, y)

    fun yUpToZUp(
        x: Float,
        y: Float,
        z: Float,
    ): FloatArray = floatArrayOf(x, -z, y)

    /** Conjugate quaternion by +90 deg X rotation: (qx, qy, qz, qw) -> (qx, -qz, qy, qw). */
    fun yUpQuatToZUp(
        qx: Double,
        qy: Double,
        qz: Double,
        qw: Double,
    ): DoubleArray {
        val x = qx
        val y = -qz
        val z = qy
        val w = qw
        val len = sqrt(x * x + y * y + z * z + w * w)
        return if (len > 1e-12 && len.isFinite()) {
            doubleArrayOf(x / len, y / len, z / len, w / len)
        } else {
            doubleArrayOf(0.0, 0.0, 0.0, 1.0)
        }
    }

    /** Positive local scale extents under Y-up -> Z-up axis swap: (sx, sy, sz) -> (sx, sz, sy). */
    fun yUpScaleToZUp(
        sx: Double,
        sy: Double,
        sz: Double,
    ): DoubleArray = doubleArrayOf(sx, sz, sy)

    /** Conjugate a column-major 4x4 matrix M_zup = C * M_yup * C^-1. */
    fun yUpMatrixToZUp(m: DoubleArray): DoubleArray {
        require(m.size == 16) { "expected 4x4 matrix (16 elements), got ${m.size}" }
        // C maps (x, y, z, w) -> (x, -z, y, w); C^-1 maps (x, y, z, w) -> (x, z, -y, w)
        val c =
            doubleArrayOf(
                1.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                1.0,
                0.0,
                0.0,
                -1.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                1.0,
            )
        val cInv =
            doubleArrayOf(
                1.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                -1.0,
                0.0,
                0.0,
                1.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                1.0,
            )
        return mat4Mul(mat4Mul(c, m), cInv)
    }

    /** glTF V-axis (top-left origin) -> classic SL/LLMesh V-axis (bottom-left origin). */
    fun invertUvV(v: Float): Float = 1.0f - v

    fun mat4Identity(): DoubleArray =
        doubleArrayOf(
            1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
        )

    /** Column-major 4x4 matrix multiplication a * b. */
    fun mat4Mul(
        a: DoubleArray,
        b: DoubleArray,
    ): DoubleArray {
        val out = DoubleArray(16)
        for (col in 0 until 4) {
            for (row in 0 until 4) {
                var sum = 0.0
                for (k in 0 until 4) {
                    sum += a[k * 4 + row] * b[col * 4 + k]
                }
                out[col * 4 + row] = sum
            }
        }
        return out
    }

    /** Build column-major 4x4 TRS matrix from translation (3), quaternion xyzw (4), scale (3). */
    fun mat4FromTrs(
        t: DoubleArray,
        q: DoubleArray,
        s: DoubleArray,
    ): DoubleArray {
        val x = q[0]
        val y = q[1]
        val z = q[2]
        val w = q[3]
        val x2 = x + x
        val y2 = y + y
        val z2 = z + z
        val xx = x * x2
        val xy = x * y2
        val xz = x * z2
        val yy = y * y2
        val yz = y * z2
        val zz = z * z2
        val wx = w * x2
        val wy = w * y2
        val wz = w * z2
        return doubleArrayOf(
            (1.0 - (yy + zz)) * s[0],
            (xy + wz) * s[0],
            (xz - wy) * s[0],
            0.0,
            (xy - wz) * s[1],
            (1.0 - (xx + zz)) * s[1],
            (yz + wx) * s[1],
            0.0,
            (xz + wy) * s[2],
            (yz - wx) * s[2],
            (1.0 - (xx + yy)) * s[2],
            0.0,
            t[0],
            t[1],
            t[2],
            1.0,
        )
    }

    /** Decompose column-major 4x4 TRS matrix into (translation, rotation xyzw, scale). */
    fun decomposeMat4(m: DoubleArray): Triple<DoubleArray, DoubleArray, DoubleArray> {
        val tx = m[12]
        val ty = m[13]
        val tz = m[14]
        var sx = sqrt(m[0] * m[0] + m[1] * m[1] + m[2] * m[2])
        val sy = sqrt(m[4] * m[4] + m[5] * m[5] + m[6] * m[6])
        val sz = sqrt(m[8] * m[8] + m[9] * m[9] + m[10] * m[10])

        // Check determinant for reflection.
        val det =
            m[0] * (m[5] * m[10] - m[6] * m[9]) -
                m[4] * (m[1] * m[10] - m[2] * m[9]) +
                m[8] * (m[1] * m[6] - m[2] * m[5])
        if (det < 0.0) sx = -sx

        val r00 = if (abs(sx) > 1e-12) m[0] / sx else 1.0
        val r10 = if (abs(sx) > 1e-12) m[1] / sx else 0.0
        val r20 = if (abs(sx) > 1e-12) m[2] / sx else 0.0
        val r01 = if (abs(sy) > 1e-12) m[4] / sy else 0.0
        val r11 = if (abs(sy) > 1e-12) m[5] / sy else 1.0
        val r21 = if (abs(sy) > 1e-12) m[6] / sy else 0.0
        val r02 = if (abs(sz) > 1e-12) m[8] / sz else 0.0
        val r12 = if (abs(sz) > 1e-12) m[9] / sz else 0.0
        val r22 = if (abs(sz) > 1e-12) m[10] / sz else 1.0

        val q = rotMatToQuat(r00, r01, r02, r10, r11, r12, r20, r21, r22)
        return Triple(doubleArrayOf(tx, ty, tz), q, doubleArrayOf(sx, sy, sz))
    }

    fun rotateVec(
        q: DoubleArray,
        v: DoubleArray,
    ): DoubleArray {
        val qx = q[0]
        val qy = q[1]
        val qz = q[2]
        val qw = q[3]
        val vx = v[0]
        val vy = v[1]
        val vz = v[2]
        val tx = 2.0 * (qy * vz - qz * vy)
        val ty = 2.0 * (qz * vx - qx * vz)
        val tz = 2.0 * (qx * vy - qy * vx)
        return doubleArrayOf(
            vx + qw * tx + (qy * tz - qz * ty),
            vy + qw * ty + (qz * tx - qx * tz),
            vz + qw * tz + (qx * ty - qy * tx),
        )
    }

    fun quatConjugate(q: DoubleArray): DoubleArray = doubleArrayOf(-q[0], -q[1], -q[2], q[3])

    private fun rotMatToQuat(
        m00: Double,
        m01: Double,
        m02: Double,
        m10: Double,
        m11: Double,
        m12: Double,
        m20: Double,
        m21: Double,
        m22: Double,
    ): DoubleArray {
        val trace = m00 + m11 + m22
        val qx: Double
        val qy: Double
        val qz: Double
        val qw: Double
        if (trace > 0.0) {
            val s = 0.5 / sqrt(trace + 1.0)
            qw = 0.25 / s
            qx = (m21 - m12) * s
            qy = (m02 - m20) * s
            qz = (m10 - m01) * s
        } else if (m00 > m11 && m00 > m22) {
            val s = 2.0 * sqrt(max(1e-12, 1.0 + m00 - m11 - m22))
            qw = (m21 - m12) / s
            qx = 0.25 * s
            qy = (m01 + m10) / s
            qz = (m02 + m20) / s
        } else if (m11 > m22) {
            val s = 2.0 * sqrt(max(1e-12, 1.0 + m11 - m00 - m22))
            qw = (m02 - m20) / s
            qx = (m01 + m10) / s
            qy = 0.25 * s
            qz = (m12 + m21) / s
        } else {
            val s = 2.0 * sqrt(max(1e-12, 1.0 + m22 - m00 - m11))
            qw = (m10 - m01) / s
            qx = (m02 + m20) / s
            qy = (m12 + m21) / s
            qz = 0.25 * s
        }
        val len = sqrt(qx * qx + qy * qy + qz * qz + qw * qw)
        return if (len > 1e-12 && len.isFinite()) {
            doubleArrayOf(qx / len, qy / len, qz / len, qw / len)
        } else {
            doubleArrayOf(0.0, 0.0, 0.0, 1.0)
        }
    }
}

/** One vertex influence (joint index + normalized weight). */
data class JointWeight(
    val joint: Int,
    val weight: Float,
)

/** One submesh face in normalized Z-up local space [-0.5, 0.5], ready for LLMesh encoding. */
data class LlMeshFaceData(
    /** Normalized Z-up positions in [-0.5, 0.5], length = vertexCount * 3. */
    val positions: FloatArray,
    /** Unit Z-up normals in [-1.0, 1.0], length = vertexCount * 3. */
    val normals: FloatArray,
    /** UVs with V already inverted (v_sl = 1 - v_gltf), length = vertexCount * 2. */
    val texCoords: FloatArray,
    /** Triangle indices (length = triangleCount * 3), each in 0..65533. */
    val indices: IntArray,
    /** Optional per-vertex skin weights (at most 4 per vertex). */
    val weights: List<List<JointWeight>>? = null,
) {
    val vertexCount: Int get() = positions.size / 3
    val triangleCount: Int get() = indices.size / 3
}

/** Optional skeletal skin block for rigged LLMesh assets. */
data class LlMeshSkinData(
    val bindShapeMatrix: DoubleArray,
    val jointNames: List<String>,
    val inverseBindMatrices: List<DoubleArray>,
)

/** Decoded LLMesh representation for inspection and round-trip tests. */
data class DecodedLlMesh(
    val header: LlsdValue.MapVal,
    val highLod: List<DecodedLlMeshFace>,
    val mediumLod: List<DecodedLlMeshFace>,
    val lowLod: List<DecodedLlMeshFace>,
    val lowestLod: List<DecodedLlMeshFace>,
    val physicsShape: List<DecodedLlMeshFace>,
    val skin: LlsdValue.MapVal?,
)

data class DecodedLlMeshFace(
    val positions: FloatArray,
    val positionMin: FloatArray,
    val positionMax: FloatArray,
    val normals: FloatArray,
    val texCoords: FloatArray,
    val texCoordMin: FloatArray,
    val texCoordMax: FloatArray,
    val indices: IntArray,
    val weights: List<List<JointWeight>>?,
)

/**
 * Pure-Kotlin Second Life LLMesh binary encoder & decoder.
 * Header is an uncompressed LLSD Binary Map pointing to zlib-compressed
 * LLSD Binary LOD, physics_shape, and optional skin blocks.
 */
object LlMeshEncoder {
    fun quantizeU16(
        value: Float,
        minVal: Float,
        maxVal: Float,
    ): Int {
        val span = maxVal - minVal
        if (span <= 1e-12f || !value.isFinite()) return 0
        val norm = ((value - minVal) / span).coerceIn(0.0f, 1.0f)
        return (norm * 65535.0f).roundToInt().coerceIn(0, 65535)
    }

    fun dequantizeU16(
        q: Int,
        minVal: Float,
        maxVal: Float,
    ): Float {
        val norm = (q.coerceIn(0, 65535)) / 65535.0f
        return minVal + norm * (maxVal - minVal)
    }

    fun encode(
        highLodFaces: List<LlMeshFaceData>,
        skin: LlMeshSkinData? = null,
        deflater: ZlibDeflater,
    ): ByteArray {
        require(highLodFaces.isNotEmpty()) { "LLMesh requires at least one face" }
        val mediumFaces = highLodFaces.map { decimateFace(it, gridCells = 16) }
        val lowFaces = highLodFaces.map { decimateFace(it, gridCells = 8) }
        val lowestFaces = highLodFaces.map { decimateFace(it, gridCells = 4) }
        val physicsFaces = listOf(boundingBoxPhysicsFace())

        val blocks = LinkedHashMap<String, ByteArray>()
        blocks["high_lod"] = deflater.deflate(LlsdBinary.encode(encodeFaceArray(highLodFaces)))
        blocks["medium_lod"] = deflater.deflate(LlsdBinary.encode(encodeFaceArray(mediumFaces)))
        blocks["low_lod"] = deflater.deflate(LlsdBinary.encode(encodeFaceArray(lowFaces)))
        blocks["lowest_lod"] = deflater.deflate(LlsdBinary.encode(encodeFaceArray(lowestFaces)))
        blocks["physics_shape"] = deflater.deflate(LlsdBinary.encode(encodeFaceArray(physicsFaces, includeNormalsAndUvs = false)))
        if (skin != null) {
            blocks["skin"] = deflater.deflate(LlsdBinary.encode(encodeSkin(skin)))
        }

        val headerEntries = LinkedHashMap<String, LlsdValue>()
        headerEntries["version"] = LlsdValue.IntVal(1)
        var offset = 0
        for ((name, compressed) in blocks) {
            headerEntries[name] =
                llsdMap(
                    "offset" to LlsdValue.IntVal(offset),
                    "size" to LlsdValue.IntVal(compressed.size),
                )
            offset += compressed.size
        }
        val headerBytes = LlsdBinary.encode(LlsdValue.MapVal(headerEntries))

        val out = ByteBuilder(headerBytes.size + offset)
        out.putBytes(headerBytes)
        for ((_, compressed) in blocks) out.putBytes(compressed)
        return out.toByteArray()
    }

    fun decode(
        bytes: ByteArray,
        inflater: ZlibInflater,
    ): DecodedLlMesh {
        val (headerVal, dataStart) = LlsdBinary.decodeWithEnd(bytes, 0)
        val header =
            headerVal as? LlsdValue.MapVal
                ?: throw IllegalArgumentException("LLMesh header must be an LLSD map")

        fun readBlock(key: String): LlsdValue? {
            val entry = header.map(key) ?: return null
            val off = entry.int("offset") ?: return null
            val size = entry.int("size") ?: return null
            val slice = bytes.copyOfRange(dataStart + off, dataStart + off + size)
            return LlsdBinary.decode(inflater.inflate(slice))
        }

        fun decodeFaces(v: LlsdValue?): List<DecodedLlMeshFace> {
            val arr = (v as? LlsdValue.Arr)?.items ?: return emptyList()
            return arr.mapNotNull { (it as? LlsdValue.MapVal)?.let(::decodeFaceMap) }
        }

        return DecodedLlMesh(
            header = header,
            highLod = decodeFaces(readBlock("high_lod")),
            mediumLod = decodeFaces(readBlock("medium_lod")),
            lowLod = decodeFaces(readBlock("low_lod")),
            lowestLod = decodeFaces(readBlock("lowest_lod")),
            physicsShape = decodeFaces(readBlock("physics_shape")),
            skin = readBlock("skin") as? LlsdValue.MapVal,
        )
    }

    private fun encodeFaceArray(
        faces: List<LlMeshFaceData>,
        includeNormalsAndUvs: Boolean = true,
    ): LlsdValue.Arr = LlsdValue.Arr(faces.map { encodeFace(it, includeNormalsAndUvs) })

    private fun encodeFace(
        face: LlMeshFaceData,
        includeNormalsAndUvs: Boolean,
    ): LlsdValue.MapVal {
        val vCount = face.vertexCount
        val posMin = floatArrayOf(-0.5f, -0.5f, -0.5f)
        val posMax = floatArrayOf(0.5f, 0.5f, 0.5f)
        val posBuf = ByteBuilder(vCount * 6)
        for (i in 0 until vCount) {
            posBuf.putU16LE(quantizeU16(face.positions[i * 3], posMin[0], posMax[0]))
            posBuf.putU16LE(quantizeU16(face.positions[i * 3 + 1], posMin[1], posMax[1]))
            posBuf.putU16LE(quantizeU16(face.positions[i * 3 + 2], posMin[2], posMax[2]))
        }

        val idxBuf = ByteBuilder(face.indices.size * 2)
        for (idx in face.indices) idxBuf.putU16LE(idx)

        val map = LinkedHashMap<String, LlsdValue>()
        map["Position"] = LlsdValue.Binary(posBuf.toByteArray())
        map["PositionDomain"] =
            llsdMap(
                "Min" to LlsdValue.Arr(posMin.map { LlsdValue.Real(it.toDouble()) }),
                "Max" to LlsdValue.Arr(posMax.map { LlsdValue.Real(it.toDouble()) }),
            )
        map["TriangleList"] = LlsdValue.Binary(idxBuf.toByteArray())

        if (includeNormalsAndUvs) {
            val normBuf = ByteBuilder(vCount * 6)
            for (i in 0 until vCount) {
                normBuf.putU16LE(quantizeU16(face.normals[i * 3], -1.0f, 1.0f))
                normBuf.putU16LE(quantizeU16(face.normals[i * 3 + 1], -1.0f, 1.0f))
                normBuf.putU16LE(quantizeU16(face.normals[i * 3 + 2], -1.0f, 1.0f))
            }
            map["Normal"] = LlsdValue.Binary(normBuf.toByteArray())

            var uMin = Float.POSITIVE_INFINITY
            var vMin = Float.POSITIVE_INFINITY
            var uMax = Float.NEGATIVE_INFINITY
            var vMax = Float.NEGATIVE_INFINITY
            for (i in 0 until vCount) {
                val u = face.texCoords[i * 2]
                val v = face.texCoords[i * 2 + 1]
                if (u.isFinite()) {
                    uMin = min(uMin, u)
                    uMax = max(uMax, u)
                }
                if (v.isFinite()) {
                    vMin = min(vMin, v)
                    vMax = max(vMax, v)
                }
            }
            if (!uMin.isFinite()) {
                uMin = 0.0f
                uMax = 1.0f
            }
            if (!vMin.isFinite()) {
                vMin = 0.0f
                vMax = 1.0f
            }
            if (uMax - uMin < 1e-5f) uMax = uMin + 1.0f
            if (vMax - vMin < 1e-5f) vMax = vMin + 1.0f

            val uvBuf = ByteBuilder(vCount * 4)
            for (i in 0 until vCount) {
                uvBuf.putU16LE(quantizeU16(face.texCoords[i * 2], uMin, uMax))
                uvBuf.putU16LE(quantizeU16(face.texCoords[i * 2 + 1], vMin, vMax))
            }
            map["TexCoord0"] = LlsdValue.Binary(uvBuf.toByteArray())
            map["TexCoord0Domain"] =
                llsdMap(
                    "Min" to LlsdValue.Arr(listOf(LlsdValue.Real(uMin.toDouble()), LlsdValue.Real(vMin.toDouble()))),
                    "Max" to LlsdValue.Arr(listOf(LlsdValue.Real(uMax.toDouble()), LlsdValue.Real(vMax.toDouble()))),
                )
        }

        face.weights?.let { allWeights ->
            val wBuf = ByteBuilder(vCount * 12)
            for (v in 0 until vCount) {
                val vw = allWeights.getOrNull(v).orEmpty().take(ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX)
                for (jw in vw) {
                    wBuf.putU8(jw.joint.coerceIn(0, 254))
                    wBuf.putU16LE((jw.weight.coerceIn(0.0f, 1.0f) * 65535.0f).roundToInt().coerceIn(0, 65535))
                }
                if (vw.size < ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX) {
                    wBuf.putU8(0xFF)
                }
            }
            map["Weights"] = LlsdValue.Binary(wBuf.toByteArray())
        }

        return LlsdValue.MapVal(map)
    }

    private fun encodeSkin(skin: LlMeshSkinData): LlsdValue.MapVal =
        llsdMap(
            "bind_shape_matrix" to LlsdValue.Arr(skin.bindShapeMatrix.map { LlsdValue.Real(it) }),
            "joint_names" to LlsdValue.Arr(skin.jointNames.map { LlsdValue.Str(it) }),
            "inverse_bind_matrix" to
                LlsdValue.Arr(
                    skin.inverseBindMatrices.map { m -> LlsdValue.Arr(m.map { LlsdValue.Real(it) }) },
                ),
        )

    private fun decodeFaceMap(m: LlsdValue.MapVal): DecodedLlMeshFace {
        val posDomain = m.map("PositionDomain")
        val pMin = readRealVec(posDomain?.arr("Min"), floatArrayOf(-0.5f, -0.5f, -0.5f))
        val pMax = readRealVec(posDomain?.arr("Max"), floatArrayOf(0.5f, 0.5f, 0.5f))
        val posBin = m.bin("Position") ?: ByteArray(0)
        val vCount = posBin.size / 6
        val positions = FloatArray(vCount * 3)
        val pr = ByteReader(posBin)
        for (i in 0 until vCount) {
            positions[i * 3] = dequantizeU16(pr.u16LE(), pMin[0], pMax[0])
            positions[i * 3 + 1] = dequantizeU16(pr.u16LE(), pMin[1], pMax[1])
            positions[i * 3 + 2] = dequantizeU16(pr.u16LE(), pMin[2], pMax[2])
        }

        val normBin = m.bin("Normal")
        val normals =
            if (normBin != null && normBin.size >= vCount * 6) {
                val nr = ByteReader(normBin)
                FloatArray(vCount * 3) { dequantizeU16(nr.u16LE(), -1.0f, 1.0f) }
            } else {
                FloatArray(0)
            }

        val uvDomain = m.map("TexCoord0Domain")
        val uvMin = readRealVec(uvDomain?.arr("Min"), floatArrayOf(0.0f, 0.0f))
        val uvMax = readRealVec(uvDomain?.arr("Max"), floatArrayOf(1.0f, 1.0f))
        val uvBin = m.bin("TexCoord0")
        val uvs =
            if (uvBin != null && uvBin.size >= vCount * 4) {
                val ur = ByteReader(uvBin)
                FloatArray(vCount * 2) { idx ->
                    val c = idx % 2
                    dequantizeU16(ur.u16LE(), uvMin[c], uvMax[c])
                }
            } else {
                FloatArray(0)
            }

        val triBin = m.bin("TriangleList") ?: ByteArray(0)
        val tr = ByteReader(triBin)
        val indices = IntArray(triBin.size / 2) { tr.u16LE() }

        val wBin = m.bin("Weights")
        val weights =
            wBin?.let { wb ->
                val wr = ByteReader(wb)
                List(vCount) {
                    val list = mutableListOf<JointWeight>()
                    while (list.size < ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX && wr.remaining > 0) {
                        val j = wr.u8()
                        if (j == 0xFF) break
                        val w = wr.u16LE() / 65535.0f
                        list += JointWeight(j, w)
                    }
                    list
                }
            }

        return DecodedLlMeshFace(positions, pMin, pMax, normals, uvs, uvMin, uvMax, indices, weights)
    }

    private fun readRealVec(
        items: List<LlsdValue>?,
        fallback: FloatArray,
    ): FloatArray {
        if (items == null || items.size != fallback.size) return fallback
        return FloatArray(fallback.size) { i ->
            (items[i] as? LlsdValue.Real)?.value?.toFloat() ?: fallback[i]
        }
    }

    /**
     * Deterministic spatial-grid vertex clustering decimation for lower LOD levels.
     * Falls back to the original face when decimation would collapse all triangles.
     */
    private fun decimateFace(
        face: LlMeshFaceData,
        gridCells: Int,
    ): LlMeshFaceData {
        if (face.triangleCount <= 12) return face
        val cellToNewIdx = LinkedHashMap<Long, Int>()
        val oldToNew = IntArray(face.vertexCount)
        val newPos = mutableListOf<Float>()
        val newNorm = mutableListOf<Float>()
        val newUv = mutableListOf<Float>()
        val newWeights = if (face.weights != null) mutableListOf<List<JointWeight>>() else null

        for (v in 0 until face.vertexCount) {
            val x = face.positions[v * 3]
            val y = face.positions[v * 3 + 1]
            val z = face.positions[v * 3 + 2]
            val gx = ((x + 0.5f).coerceIn(0.0f, 1.0f) * gridCells).toInt().coerceIn(0, gridCells)
            val gy = ((y + 0.5f).coerceIn(0.0f, 1.0f) * gridCells).toInt().coerceIn(0, gridCells)
            val gz = ((z + 0.5f).coerceIn(0.0f, 1.0f) * gridCells).toInt().coerceIn(0, gridCells)
            val key = (gx.toLong() shl 40) or (gy.toLong() shl 20) or gz.toLong()
            val mapped = cellToNewIdx[key]
            if (mapped != null) {
                oldToNew[v] = mapped
            } else {
                val idx = cellToNewIdx.size
                cellToNewIdx[key] = idx
                oldToNew[v] = idx
                newPos += x
                newPos += y
                newPos += z
                newNorm += face.normals[v * 3]
                newNorm += face.normals[v * 3 + 1]
                newNorm += face.normals[v * 3 + 2]
                newUv += face.texCoords[v * 2]
                newUv += face.texCoords[v * 2 + 1]
                newWeights?.add(face.weights!![v])
            }
        }

        val newIndices = mutableListOf<Int>()
        for (t in 0 until face.triangleCount) {
            val a = oldToNew[face.indices[t * 3]]
            val b = oldToNew[face.indices[t * 3 + 1]]
            val c = oldToNew[face.indices[t * 3 + 2]]
            if (a != b && b != c && c != a) {
                newIndices += a
                newIndices += b
                newIndices += c
            }
        }
        if (newIndices.isEmpty()) return face
        return LlMeshFaceData(
            positions = newPos.toFloatArray(),
            normals = newNorm.toFloatArray(),
            texCoords = newUv.toFloatArray(),
            indices = newIndices.toIntArray(),
            weights = newWeights,
        )
    }

    /** Simplified unit bounding-box hull in [-0.5, 0.5] for physics_shape. */
    private fun boundingBoxPhysicsFace(): LlMeshFaceData {
        val p =
            floatArrayOf(
                -0.5f,
                -0.5f,
                -0.5f,
                0.5f,
                -0.5f,
                -0.5f,
                0.5f,
                0.5f,
                -0.5f,
                -0.5f,
                0.5f,
                -0.5f,
                -0.5f,
                -0.5f,
                0.5f,
                0.5f,
                -0.5f,
                0.5f,
                0.5f,
                0.5f,
                0.5f,
                -0.5f,
                0.5f,
                0.5f,
            )
        val idx =
            intArrayOf(
                0,
                2,
                1,
                0,
                3,
                2, // -Z
                4,
                5,
                6,
                4,
                6,
                7, // +Z
                0,
                1,
                5,
                0,
                5,
                4, // -Y
                2,
                3,
                7,
                2,
                7,
                6, // +Y
                0,
                4,
                7,
                0,
                7,
                3, // -X
                1,
                2,
                6,
                1,
                6,
                5, // +X
            )
        return LlMeshFaceData(
            positions = p,
            normals = FloatArray(24),
            texCoords = FloatArray(16),
            indices = idx,
            weights = null,
        )
    }
}

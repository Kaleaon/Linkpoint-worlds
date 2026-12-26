package app.linkpoint.worlds.format

/** Thrown when a .glb violates format rules, unsupported required extensions, or hard ViewerLimits. */
class GltfImportException(
    message: String,
) : IllegalArgumentException(message)

/** Parsed glTF 2.0 binary (.glb) document in pure common Kotlin. */
data class GlbDocument(
    val root: Json.Obj,
    val binChunk: ByteArray,
    val extensionsUsed: List<String>,
    val extensionsRequired: List<String>,
    val bufferViews: List<GltfBufferView>,
    val accessors: List<GltfAccessor>,
    val meshes: List<GltfMesh>,
    val nodes: List<GltfNode>,
    val sceneNodes: List<Int>,
    val skins: List<GltfSkin>,
    val materials: List<GltfMaterialDef>,
    val textures: List<GltfTexture>,
    val images: List<GltfImage>,
)

data class GltfBufferView(
    val buffer: Int,
    val byteOffset: Int,
    val byteLength: Int,
    val byteStride: Int?,
)

data class GltfAccessor(
    val bufferView: Int?,
    val byteOffset: Int,
    val componentType: Int,
    val normalized: Boolean,
    val count: Int,
    val type: String,
    val sparseCount: Int = 0,
    val sparseIndicesBufferView: Int? = null,
    val sparseIndicesByteOffset: Int = 0,
    val sparseIndicesComponentType: Int = 0,
    val sparseValuesBufferView: Int? = null,
    val sparseValuesByteOffset: Int = 0,
) {
    val componentsPerElement: Int
        get() =
            when (type) {
                "SCALAR" -> 1
                "VEC2" -> 2
                "VEC3" -> 3
                "VEC4", "MAT2" -> 4
                "MAT3" -> 9
                "MAT4" -> 16
                else -> throw GltfImportException("unsupported glTF accessor type '$type'")
            }

    val componentByteSize: Int
        get() =
            when (componentType) {
                5120, 5121 -> 1

                // BYTE, UNSIGNED_BYTE
                5122, 5123 -> 2

                // SHORT, UNSIGNED_SHORT
                5125, 5126 -> 4

                // UNSIGNED_INT, FLOAT
                else -> throw GltfImportException("unsupported glTF accessor componentType $componentType")
            }
}

data class GltfPrimitive(
    val attributes: Map<String, Int>,
    val indices: Int?,
    val material: Int?,
    val mode: Int,
    val targetCount: Int,
    val extensions: Set<String>,
)

data class GltfMesh(
    val name: String,
    val primitives: List<GltfPrimitive>,
)

data class GltfNode(
    val name: String,
    val mesh: Int?,
    val skin: Int?,
    val children: List<Int>,
    val translation: DoubleArray,
    val rotation: DoubleArray, // xyzw
    val scale: DoubleArray,
    val matrix: DoubleArray?, // column-major 16 doubles when specified
)

data class GltfSkin(
    val name: String,
    val inverseBindMatrices: Int?,
    val joints: List<Int>,
    val skeleton: Int?,
)

data class GltfTextureTransform(
    val offset: List<Double> = listOf(0.0, 0.0),
    val rotation: Double = 0.0,
    val scale: List<Double> = listOf(1.0, 1.0),
    val texCoord: Int? = null,
)

data class GltfTextureInfo(
    val index: Int,
    val texCoord: Int = 0,
    val scale: Double = 1.0,
    val strength: Double = 1.0,
    val transform: GltfTextureTransform? = null,
)

data class GltfMaterialDef(
    val name: String,
    val baseColorFactor: List<Double>,
    val baseColorTexture: GltfTextureInfo?,
    val metallicFactor: Double,
    val roughnessFactor: Double,
    val metallicRoughnessTexture: GltfTextureInfo?,
    val normalTexture: GltfTextureInfo?,
    val occlusionTexture: GltfTextureInfo?,
    val emissiveTexture: GltfTextureInfo?,
    val emissiveFactor: List<Double>,
    val alphaMode: String,
    val alphaCutoff: Double,
    val doubleSided: Boolean,
    val unsupportedExtensions: List<String>,
)

data class GltfTexture(
    val source: Int?,
    val sampler: Int?,
    val hasBasisuExtension: Boolean,
)

data class GltfImage(
    val name: String,
    val bufferView: Int?,
    val mimeType: String,
    val uri: String,
)

data class ImageDimensions(
    val width: Int,
    val height: Int,
    val format: String,
)

/**
 * Pure-Kotlin glTF 2.0 binary (.glb) parser using Json.kt.
 * Enforces unsupported extension rejection (Draco, KTX2/BasisU) and parses
 * buffer views, accessors, and embedded image dimensions without dependencies.
 */
object GlbParser {
    private const val GLB_MAGIC = 0x46546C67 // "glTF"
    private const val GLB_VERSION_2 = 2
    private const val CHUNK_JSON = 0x4E4F534A // "JSON"
    private const val CHUNK_BIN = 0x004E4942 // "BIN\0"

    const val EXT_DRACO = "KHR_draco_mesh_compression"
    const val EXT_BASISU = "KHR_texture_basisu"
    const val EXT_TEXTURE_TRANSFORM = "KHR_texture_transform"

    private val SUPPORTED_EXTENSIONS = setOf(EXT_TEXTURE_TRANSFORM)

    fun parse(glbBytes: ByteArray): GlbDocument {
        if (glbBytes.size < 12) {
            throw GltfImportException("GLB too small (${glbBytes.size} bytes, minimum 12-byte header)")
        }
        val r = ByteReader(glbBytes)
        val magic = r.i32LE()
        if (magic != GLB_MAGIC) {
            throw GltfImportException("invalid GLB magic 0x${magic.toUInt().toString(16)} (expected 'glTF')")
        }
        val version = r.i32LE()
        if (version != GLB_VERSION_2) {
            throw GltfImportException("unsupported GLB version $version (expected 2)")
        }
        val declaredLength = r.u32LE()
        if (declaredLength < 12L || declaredLength > glbBytes.size.toLong()) {
            throw GltfImportException("GLB declared length $declaredLength exceeds input size ${glbBytes.size}")
        }

        var jsonText: String? = null
        var binChunk = ByteArray(0)
        var chunkIndex = 0
        while (r.pos + 8 <= declaredLength.toInt()) {
            val chunkLength = r.u32LE().toInt()
            val chunkType = r.i32LE()
            if (chunkLength < 0 || r.pos + chunkLength > declaredLength.toInt()) {
                throw GltfImportException("GLB chunk $chunkIndex length $chunkLength exceeds container bounds")
            }
            val payload = r.bytes(chunkLength)
            when (chunkType) {
                CHUNK_JSON -> {
                    if (chunkIndex != 0) throw GltfImportException("GLB JSON chunk must be the first chunk")
                    jsonText = payload.decodeToString().trimEnd('\u0000', ' ')
                }

                CHUNK_BIN -> {
                    if (binChunk.isEmpty()) binChunk = payload
                }

                else -> { /* unknown chunk types ignored per glTF 2.0 spec */ }
            }
            chunkIndex++
        }

        val jsonStr = jsonText ?: throw GltfImportException("GLB is missing required JSON chunk")
        val root =
            try {
                Json.parse(jsonStr) as? Json.Obj
                    ?: throw GltfImportException("glTF JSON root must be an object")
            } catch (e: IllegalArgumentException) {
                if (e is GltfImportException) throw e
                throw GltfImportException("invalid glTF JSON chunk: ${e.message}")
            }

        val extensionsUsed = root.arr("extensionsUsed").mapNotNull { (it as? Json.Str)?.value }
        val extensionsRequired = root.arr("extensionsRequired").mapNotNull { (it as? Json.Str)?.value }

        // Hard-reject Draco and KTX2/BasisU whether listed in extensionsRequired or extensionsUsed.
        if (EXT_DRACO in extensionsRequired || EXT_DRACO in extensionsUsed) {
            throw GltfImportException("unsupported glTF extension '$EXT_DRACO': Draco mesh compression is not supported in v1")
        }
        if (EXT_BASISU in extensionsRequired || EXT_BASISU in extensionsUsed) {
            throw GltfImportException("unsupported glTF extension '$EXT_BASISU': KTX2/BasisU texture transcoding is not supported in v1")
        }
        for (reqExt in extensionsRequired) {
            if (reqExt !in SUPPORTED_EXTENSIONS) {
                throw GltfImportException("unsupported required glTF extension '$reqExt'")
            }
        }

        val bufferViews =
            root.arr("bufferViews").mapIndexed { idx, item ->
                val o = item as? Json.Obj ?: throw GltfImportException("bufferView[$idx] must be an object")
                GltfBufferView(
                    buffer = o.num("buffer")?.toInt() ?: 0,
                    byteOffset = o.num("byteOffset")?.toInt() ?: 0,
                    byteLength =
                        o.num("byteLength")?.toInt()
                            ?: throw GltfImportException("bufferView[$idx] missing byteLength"),
                    byteStride = o.num("byteStride")?.toInt(),
                )
            }

        val accessors =
            root.arr("accessors").mapIndexed { idx, item ->
                val o = item as? Json.Obj ?: throw GltfImportException("accessor[$idx] must be an object")
                val sparse = o.obj("sparse")
                val sparseIndices = sparse?.obj("indices")
                val sparseValues = sparse?.obj("values")
                GltfAccessor(
                    bufferView = o.num("bufferView")?.toInt(),
                    byteOffset = o.num("byteOffset")?.toInt() ?: 0,
                    componentType =
                        o.num("componentType")?.toInt()
                            ?: throw GltfImportException("accessor[$idx] missing componentType"),
                    normalized = (o["normalized"] as? Json.Bool)?.value ?: false,
                    count =
                        o.num("count")?.toInt()
                            ?: throw GltfImportException("accessor[$idx] missing count"),
                    type =
                        o.str("type")
                            ?: throw GltfImportException("accessor[$idx] missing type"),
                    sparseCount = sparse?.num("count")?.toInt() ?: 0,
                    sparseIndicesBufferView = sparseIndices?.num("bufferView")?.toInt(),
                    sparseIndicesByteOffset = sparseIndices?.num("byteOffset")?.toInt() ?: 0,
                    sparseIndicesComponentType = sparseIndices?.num("componentType")?.toInt() ?: 0,
                    sparseValuesBufferView = sparseValues?.num("bufferView")?.toInt(),
                    sparseValuesByteOffset = sparseValues?.num("byteOffset")?.toInt() ?: 0,
                )
            }

        val meshes =
            root.arr("meshes").mapIndexed { idx, item ->
                val o = item as? Json.Obj ?: throw GltfImportException("mesh[$idx] must be an object")
                val prims =
                    o.arr("primitives").mapIndexed { pIdx, pItem ->
                        val po = pItem as? Json.Obj ?: throw GltfImportException("mesh[$idx].primitives[$pIdx] must be an object")
                        val attrsObj = po.obj("attributes") ?: Json.Obj(LinkedHashMap())
                        val attrs = LinkedHashMap<String, Int>()
                        for ((k, v) in attrsObj.fields) {
                            val accIdx =
                                (v as? Json.Num)?.value?.toInt()
                                    ?: throw GltfImportException("mesh[$idx].primitives[$pIdx].attributes.$k must be an integer")
                            attrs[k] = accIdx
                        }
                        val primExtKeys =
                            po
                                .obj("extensions")
                                ?.fields
                                ?.keys
                                ?.toSet()
                                .orEmpty()
                        if (EXT_DRACO in primExtKeys) {
                            throw GltfImportException(
                                "mesh[$idx].primitives[$pIdx] uses '$EXT_DRACO': Draco mesh compression is not supported in v1",
                            )
                        }
                        GltfPrimitive(
                            attributes = attrs,
                            indices = po.num("indices")?.toInt(),
                            material = po.num("material")?.toInt(),
                            mode = po.num("mode")?.toInt() ?: 4, // 4 = TRIANGLES
                            targetCount = po.arr("targets").size,
                            extensions = primExtKeys,
                        )
                    }
                GltfMesh(name = o.str("name") ?: "Mesh_$idx", primitives = prims)
            }

        val nodes =
            root.arr("nodes").mapIndexed { idx, item ->
                val o = item as? Json.Obj ?: throw GltfImportException("node[$idx] must be an object")
                val matrixArr = o.arr("matrix").mapNotNull { (it as? Json.Num)?.value }
                val matrix = if (matrixArr.size == 16) matrixArr.toDoubleArray() else null
                val t = numVec(o, "translation", doubleArrayOf(0.0, 0.0, 0.0))
                val q = numVec(o, "rotation", doubleArrayOf(0.0, 0.0, 0.0, 1.0))
                val s = numVec(o, "scale", doubleArrayOf(1.0, 1.0, 1.0))
                GltfNode(
                    name = o.str("name") ?: "Node_$idx",
                    mesh = o.num("mesh")?.toInt(),
                    skin = o.num("skin")?.toInt(),
                    children = o.arr("children").mapNotNull { (it as? Json.Num)?.value?.toInt() },
                    translation = t,
                    rotation = q,
                    scale = s,
                    matrix = matrix,
                )
            }

        val scenesArr = root.arr("scenes")
        val defaultSceneIdx = root.num("scene")?.toInt() ?: 0
        val sceneNodes =
            if (scenesArr.isNotEmpty() && defaultSceneIdx in scenesArr.indices) {
                (scenesArr[defaultSceneIdx] as? Json.Obj)
                    ?.arr("nodes")
                    ?.mapNotNull { (it as? Json.Num)?.value?.toInt() }
                    .orEmpty()
            } else {
                val childSet = nodes.flatMap { it.children }.toSet()
                nodes.indices.filter { it !in childSet }
            }

        val skins =
            root.arr("skins").mapIndexed { idx, item ->
                val o = item as? Json.Obj ?: throw GltfImportException("skin[$idx] must be an object")
                GltfSkin(
                    name = o.str("name") ?: "Skin_$idx",
                    inverseBindMatrices = o.num("inverseBindMatrices")?.toInt(),
                    joints = o.arr("joints").mapNotNull { (it as? Json.Num)?.value?.toInt() },
                    skeleton = o.num("skeleton")?.toInt(),
                )
            }

        val materials =
            root.arr("materials").mapIndexed { idx, item ->
                val o = item as? Json.Obj ?: throw GltfImportException("material[$idx] must be an object")
                val pbr = o.obj("pbrMetallicRoughness")
                val matExts =
                    o
                        .obj("extensions")
                        ?.fields
                        ?.keys
                        ?.filter { it !in SUPPORTED_EXTENSIONS }
                        .orEmpty()
                GltfMaterialDef(
                    name = o.str("name") ?: "Material_$idx",
                    baseColorFactor = numList(pbr, "baseColorFactor", listOf(1.0, 1.0, 1.0, 1.0)),
                    baseColorTexture = parseTextureInfo(pbr?.obj("baseColorTexture")),
                    metallicFactor = pbr?.num("metallicFactor") ?: 1.0,
                    roughnessFactor = pbr?.num("roughnessFactor") ?: 1.0,
                    metallicRoughnessTexture = parseTextureInfo(pbr?.obj("metallicRoughnessTexture")),
                    normalTexture = parseTextureInfo(o.obj("normalTexture")),
                    occlusionTexture = parseTextureInfo(o.obj("occlusionTexture")),
                    emissiveTexture = parseTextureInfo(o.obj("emissiveTexture")),
                    emissiveFactor = numList(o, "emissiveFactor", listOf(0.0, 0.0, 0.0)),
                    alphaMode = o.str("alphaMode") ?: "OPAQUE",
                    alphaCutoff = o.num("alphaCutoff") ?: 0.5,
                    doubleSided = (o["doubleSided"] as? Json.Bool)?.value ?: false,
                    unsupportedExtensions = matExts,
                )
            }

        val textures =
            root.arr("textures").mapIndexed { idx, item ->
                val o = item as? Json.Obj ?: throw GltfImportException("texture[$idx] must be an object")
                val hasBasisu = o.obj("extensions")?.fields?.containsKey(EXT_BASISU) == true
                if (hasBasisu) {
                    throw GltfImportException("texture[$idx] uses '$EXT_BASISU': KTX2/BasisU texture transcoding is not supported in v1")
                }
                GltfTexture(
                    source = o.num("source")?.toInt(),
                    sampler = o.num("sampler")?.toInt(),
                    hasBasisuExtension = hasBasisu,
                )
            }

        val images =
            root.arr("images").mapIndexed { idx, item ->
                val o = item as? Json.Obj ?: throw GltfImportException("image[$idx] must be an object")
                val mime = o.str("mimeType") ?: ""
                if (mime.equals("image/ktx2", ignoreCase = true)) {
                    throw GltfImportException("image[$idx] has mimeType '$mime': KTX2 texture transcoding is not supported in v1")
                }
                GltfImage(
                    name = o.str("name") ?: "Image_$idx",
                    bufferView = o.num("bufferView")?.toInt(),
                    mimeType = mime,
                    uri = o.str("uri") ?: "",
                )
            }

        return GlbDocument(
            root = root,
            binChunk = binChunk,
            extensionsUsed = extensionsUsed,
            extensionsRequired = extensionsRequired,
            bufferViews = bufferViews,
            accessors = accessors,
            meshes = meshes,
            nodes = nodes,
            sceneNodes = sceneNodes,
            skins = skins,
            materials = materials,
            textures = textures,
            images = images,
        )
    }

    /** Extract raw bytes for a bufferView from the GLB BIN chunk. */
    fun sliceBufferView(
        doc: GlbDocument,
        bufferViewIndex: Int,
    ): ByteArray {
        val bv =
            doc.bufferViews.getOrNull(bufferViewIndex)
                ?: throw GltfImportException("bufferView index $bufferViewIndex out of bounds (${doc.bufferViews.size})")
        if (bv.buffer != 0) {
            throw GltfImportException(
                "bufferView $bufferViewIndex references external buffer ${bv.buffer} (only embedded GLB buffer 0 is supported)",
            )
        }
        val start = bv.byteOffset
        val end = start + bv.byteLength
        if (start < 0 || bv.byteLength < 0 || end > doc.binChunk.size) {
            throw GltfImportException("bufferView $bufferViewIndex range [$start..$end) exceeds BIN chunk size ${doc.binChunk.size}")
        }
        return doc.binChunk.copyOfRange(start, end)
    }

    /** Read all scalar/vector components of an accessor as FloatArray (applying normalization and sparse overrides). */
    fun readAccessorFloats(
        doc: GlbDocument,
        accessorIndex: Int,
    ): FloatArray {
        val acc =
            doc.accessors.getOrNull(accessorIndex)
                ?: throw GltfImportException("accessor index $accessorIndex out of bounds (${doc.accessors.size})")
        val comps = acc.componentsPerElement
        val out = FloatArray(acc.count * comps)

        if (acc.bufferView != null) {
            val bv =
                doc.bufferViews.getOrNull(acc.bufferView)
                    ?: throw GltfImportException("accessor $accessorIndex references invalid bufferView ${acc.bufferView}")
            val elemSize = comps * acc.componentByteSize
            val stride = bv.byteStride ?: elemSize
            val baseOffset = bv.byteOffset + acc.byteOffset
            val requiredEnd = if (acc.count == 0) baseOffset else baseOffset + (acc.count - 1) * stride + elemSize
            if (baseOffset < 0 || requiredEnd > doc.binChunk.size) {
                throw GltfImportException("accessor $accessorIndex exceeds BIN chunk bounds ($requiredEnd > ${doc.binChunk.size})")
            }
            for (i in 0 until acc.count) {
                val r = ByteReader(doc.binChunk, baseOffset + i * stride)
                for (c in 0 until comps) {
                    out[i * comps + c] = readComponentAsFloat(r, acc.componentType, acc.normalized)
                }
            }
        }

        if (acc.sparseCount > 0 && acc.sparseIndicesBufferView != null && acc.sparseValuesBufferView != null) {
            val idxBv =
                doc.bufferViews.getOrNull(acc.sparseIndicesBufferView)
                    ?: throw GltfImportException("accessor $accessorIndex sparse indices bufferView invalid")
            val valBv =
                doc.bufferViews.getOrNull(acc.sparseValuesBufferView)
                    ?: throw GltfImportException("accessor $accessorIndex sparse values bufferView invalid")
            val idxReader = ByteReader(doc.binChunk, idxBv.byteOffset + acc.sparseIndicesByteOffset)
            val valReader = ByteReader(doc.binChunk, valBv.byteOffset + acc.sparseValuesByteOffset)
            for (s in 0 until acc.sparseCount) {
                val targetIndex = readComponentAsInt(idxReader, acc.sparseIndicesComponentType)
                if (targetIndex !in 0 until acc.count) {
                    throw GltfImportException("accessor $accessorIndex sparse index $targetIndex out of bounds (${acc.count})")
                }
                for (c in 0 until comps) {
                    out[targetIndex * comps + c] = readComponentAsFloat(valReader, acc.componentType, acc.normalized)
                }
            }
        }
        return out
    }

    /** Read all scalar/vector components of an accessor as IntArray (for indices and JOINTS_n). */
    fun readAccessorInts(
        doc: GlbDocument,
        accessorIndex: Int,
    ): IntArray {
        val acc =
            doc.accessors.getOrNull(accessorIndex)
                ?: throw GltfImportException("accessor index $accessorIndex out of bounds (${doc.accessors.size})")
        val comps = acc.componentsPerElement
        val out = IntArray(acc.count * comps)
        if (acc.bufferView == null) return out
        val bv =
            doc.bufferViews.getOrNull(acc.bufferView)
                ?: throw GltfImportException("accessor $accessorIndex references invalid bufferView ${acc.bufferView}")
        val elemSize = comps * acc.componentByteSize
        val stride = bv.byteStride ?: elemSize
        val baseOffset = bv.byteOffset + acc.byteOffset
        val requiredEnd = if (acc.count == 0) baseOffset else baseOffset + (acc.count - 1) * stride + elemSize
        if (baseOffset < 0 || requiredEnd > doc.binChunk.size) {
            throw GltfImportException("accessor $accessorIndex exceeds BIN chunk bounds ($requiredEnd > ${doc.binChunk.size})")
        }
        for (i in 0 until acc.count) {
            val r = ByteReader(doc.binChunk, baseOffset + i * stride)
            for (c in 0 until comps) {
                out[i * comps + c] = readComponentAsInt(r, acc.componentType)
            }
        }
        return out
    }

    /**
     * Pure-Kotlin image dimension parser supporting PNG, JPEG, and WebP headers,
     * plus KTX2 magic detection so oversized or KTX2 images fail loudly without ImageIO.
     */
    fun parseImageDimensions(
        bytes: ByteArray,
        mimeType: String = "",
    ): ImageDimensions? {
        if (bytes.size >= 12 &&
            bytes[0] == 0xAB.toByte() && bytes[1] == 0x4B.toByte() &&
            bytes[2] == 0x54.toByte() && bytes[3] == 0x58.toByte() &&
            bytes[4] == 0x20.toByte() && bytes[5] == 0x32.toByte()
        ) {
            throw GltfImportException("KTX2 binary texture detected: KTX2/BasisU transcoding is not supported in v1")
        }
        // PNG: 8-byte signature + IHDR chunk (width at 16..19 BE, height at 20..23 BE).
        if (bytes.size >= 24 &&
            bytes[0] == 0x89.toByte() && bytes[1] == 0x50.toByte() &&
            bytes[2] == 0x4E.toByte() && bytes[3] == 0x47.toByte()
        ) {
            val r = ByteReader(bytes, 16)
            val w = r.i32BE()
            val h = r.i32BE()
            return ImageDimensions(w, h, "image/png")
        }
        // JPEG: SOI (FF D8), scan for SOF0/SOF1/SOF2 (FF C0 / C1 / C2).
        if (bytes.size >= 4 && bytes[0] == 0xFF.toByte() && bytes[1] == 0xD8.toByte()) {
            var pos = 2
            while (pos + 4 <= bytes.size) {
                if ((bytes[pos].toInt() and 0xFF) != 0xFF) {
                    pos++
                    continue
                }
                while (pos < bytes.size && (bytes[pos].toInt() and 0xFF) == 0xFF) pos++
                if (pos >= bytes.size) break
                val marker = bytes[pos++].toInt() and 0xFF
                if (marker == 0xD9 || marker == 0xDA) break // EOI or SOS
                if (pos + 2 > bytes.size) break
                val segLen = ((bytes[pos].toInt() and 0xFF) shl 8) or (bytes[pos + 1].toInt() and 0xFF)
                if (marker in listOf(0xC0, 0xC1, 0xC2, 0xC3) && pos + 7 <= bytes.size) {
                    val h = ((bytes[pos + 3].toInt() and 0xFF) shl 8) or (bytes[pos + 4].toInt() and 0xFF)
                    val w = ((bytes[pos + 5].toInt() and 0xFF) shl 8) or (bytes[pos + 6].toInt() and 0xFF)
                    return ImageDimensions(w, h, "image/jpeg")
                }
                if (segLen < 2) break
                pos += segLen
            }
        }
        // WebP: RIFF....WEBP
        if (bytes.size >= 30 &&
            bytes[0] == 'R'.code.toByte() && bytes[1] == 'I'.code.toByte() &&
            bytes[2] == 'F'.code.toByte() && bytes[3] == 'F'.code.toByte() &&
            bytes[8] == 'W'.code.toByte() && bytes[9] == 'E'.code.toByte() &&
            bytes[10] == 'B'.code.toByte() && bytes[11] == 'P'.code.toByte()
        ) {
            val chunk = bytes.copyOfRange(12, 16).decodeToString()
            when (chunk) {
                "VP8X" -> {
                    val w =
                        1 + ((bytes[24].toInt() and 0xFF) or ((bytes[25].toInt() and 0xFF) shl 8) or ((bytes[26].toInt() and 0xFF) shl 16))
                    val h =
                        1 + ((bytes[27].toInt() and 0xFF) or ((bytes[28].toInt() and 0xFF) shl 8) or ((bytes[29].toInt() and 0xFF) shl 16))
                    return ImageDimensions(w, h, "image/webp")
                }

                "VP8L" -> {
                    val b0 = bytes[21].toInt() and 0xFF
                    val b1 = bytes[22].toInt() and 0xFF
                    val b2 = bytes[23].toInt() and 0xFF
                    val b3 = bytes[24].toInt() and 0xFF
                    val bits = b0 or (b1 shl 8) or (b2 shl 16) or (b3 shl 24)
                    val w = (bits and 0x3FFF) + 1
                    val h = ((bits ushr 14) and 0x3FFF) + 1
                    return ImageDimensions(w, h, "image/webp")
                }

                "VP8 " -> {
                    val w = ((bytes[26].toInt() and 0xFF) or ((bytes[27].toInt() and 0xFF) shl 8)) and 0x3FFF
                    val h = ((bytes[28].toInt() and 0xFF) or ((bytes[29].toInt() and 0xFF) shl 8)) and 0x3FFF
                    return ImageDimensions(w, h, "image/webp")
                }
            }
        }
        return null
    }

    private fun readComponentAsFloat(
        r: ByteReader,
        componentType: Int,
        normalized: Boolean,
    ): Float =
        when (componentType) {
            5126 -> {
                r.f32LE()
            }

            5120 -> {
                val v = r.i8()
                if (normalized) (v / 127.0f).coerceIn(-1.0f, 1.0f) else v.toFloat()
            }

            5121 -> {
                val v = r.u8()
                if (normalized) v / 255.0f else v.toFloat()
            }

            5122 -> {
                val v = r.i16LE()
                if (normalized) (v / 32767.0f).coerceIn(-1.0f, 1.0f) else v.toFloat()
            }

            5123 -> {
                val v = r.u16LE()
                if (normalized) v / 65535.0f else v.toFloat()
            }

            5125 -> {
                r.u32LE().toFloat()
            }

            else -> {
                throw GltfImportException("unsupported accessor componentType $componentType")
            }
        }

    private fun readComponentAsInt(
        r: ByteReader,
        componentType: Int,
    ): Int =
        when (componentType) {
            5120 -> r.i8()
            5121 -> r.u8()
            5122 -> r.i16LE()
            5123 -> r.u16LE()
            5125 -> r.u32LE().toInt()
            5126 -> r.f32LE().toInt()
            else -> throw GltfImportException("unsupported integer accessor componentType $componentType")
        }

    private fun parseTextureInfo(o: Json.Obj?): GltfTextureInfo? {
        if (o == null) return null
        val index = o.num("index")?.toInt() ?: return null
        val transformObj = o.obj("extensions")?.obj(EXT_TEXTURE_TRANSFORM)
        val transform =
            transformObj?.let { t ->
                GltfTextureTransform(
                    offset = numList(t, "offset", listOf(0.0, 0.0)),
                    rotation = t.num("rotation") ?: 0.0,
                    scale = numList(t, "scale", listOf(1.0, 1.0)),
                    texCoord = t.num("texCoord")?.toInt(),
                )
            }
        return GltfTextureInfo(
            index = index,
            texCoord = o.num("texCoord")?.toInt() ?: 0,
            scale = o.num("scale") ?: 1.0,
            strength = o.num("strength") ?: 1.0,
            transform = transform,
        )
    }

    private fun numVec(
        o: Json.Obj,
        key: String,
        fallback: DoubleArray,
    ): DoubleArray {
        val nums = o.arr(key).mapNotNull { (it as? Json.Num)?.value }
        return if (nums.size == fallback.size) nums.toDoubleArray() else fallback
    }

    private fun numList(
        o: Json.Obj?,
        key: String,
        fallback: List<Double>,
    ): List<Double> {
        val nums = o?.arr(key)?.mapNotNull { (it as? Json.Num)?.value }.orEmpty()
        return if (nums.size == fallback.size) nums else fallback
    }
}

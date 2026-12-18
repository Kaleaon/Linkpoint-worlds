package app.linkpoint.worlds.format

import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min
import kotlin.math.sqrt

/** Configuration for glTF 2.0 (.glb) -> classic .lpworld transcoding. */
data class GltfImportOptions(
    /** Region placement origin in Z-up meters for imported root objects. */
    val placementPosition: List<Double> = listOf(128.0, 128.0, 25.0),
    val regionSize: List<Int> = listOf(256, 256),
    val waterHeight: Double = 20.0,
    /** Preserve OpenGL Y+ normal maps by default per Validator.kt / VIEWER-COMPATIBILITY.md. */
    val flipNormalMapY: Boolean = false,
    val author: Author = Author(),
    val license: String = "",
)

/** Result of transcoding a .glb into classic WorldObjects + UUID-addressed assets + explicit LossReport. */
data class GltfTranscodeResult(
    val objects: List<WorldObject>,
    /** Map of "assets/<uuid>" -> raw payload bytes (LLMesh, GltfMaterial, embedded textures). */
    val assets: Map<String, ByteArray>,
    val loss: LossReport,
)

/**
 * Pure-Kotlin glTF 2.0 (.glb) -> LLMesh + GltfMaterial transcoder.
 *
 * Implements docs/WORLD-FORMAT.md §6.2, docs/VIEWER-COMPATIBILITY.md §2 & §4,
 * and docs/DECISIONS.md D4 (Y-up -> Z-up at import boundary) with zero
 * external dependencies and explicit LossReport accounting.
 */
object GltfTranscoder {
    const val SCULPT_TYPE_MESH = 5
    const val EXTRA_PARAM_MESH = 0x0060
    const val EXTRA_PARAM_RENDER_MATERIAL = 0x0080

    fun transcode(
        glbBytes: ByteArray,
        deflater: ZlibDeflater,
        options: GltfImportOptions = GltfImportOptions(),
    ): GltfTranscodeResult {
        val doc = GlbParser.parse(glbBytes)
        val loss = mutableListOf<String>()
        val assets = LinkedHashMap<String, ByteArray>()

        // Report optional unsupported extensions used at document level.
        for (ext in doc.extensionsUsed) {
            if (ext != GlbParser.EXT_TEXTURE_TRANSFORM) {
                loss += "glTF extension '$ext' is not supported in classic LLMesh/GltfMaterial v1"
            }
        }
        if (doc.root.arr("animations").isNotEmpty()) {
            loss += "glTF animations (${doc.root.arr("animations").size}) are not carried into classic .lpworld v1"
        }
        if (doc.root.arr("cameras").isNotEmpty()) {
            loss += "glTF cameras (${doc.root.arr("cameras").size}) are not carried into classic .lpworld v1"
        }

        // 1. Validate & pack embedded images into UUID-addressed assets.
        val imageUuids = LinkedHashMap<Int, String>()
        for ((idx, img) in doc.images.withIndex()) {
            if (img.bufferView == null) {
                if (img.uri.isNotEmpty()) {
                    loss += "image[$idx] '${img.name}' uses external URI '${img.uri}'; only embedded GLB images are packed"
                }
                continue
            }
            val rawBytes = GlbParser.sliceBufferView(doc, img.bufferView)
            checkAssetByteBudget("image[$idx] '${img.name}'", rawBytes.size)
            val dims = GlbParser.parseImageDimensions(rawBytes, img.mimeType)
            if (dims != null && (dims.width > ViewerLimits.MAX_TEXTURE_DIMENSION || dims.height > ViewerLimits.MAX_TEXTURE_DIMENSION)) {
                throw GltfImportException(
                    "image[$idx] '${img.name}' is ${dims.width}x${dims.height} px, exceeding ViewerLimits.MAX_TEXTURE_DIMENSION (${ViewerLimits.MAX_TEXTURE_DIMENSION} px)",
                )
            }
            val uuid = DeterministicUuid.v5(DeterministicUuid.NAMESPACE_LINKPOINT_GLTF, rawBytes)
            imageUuids[idx] = uuid
            assets["assets/$uuid"] = rawBytes
        }

        // 2. Pack PBR materials into GltfMaterial LLSD XML assets (deduplicated by material index).
        val materialCache = LinkedHashMap<Int, PackedMaterial>()

        fun getPackedMaterial(matIdx: Int?): PackedMaterial {
            val key = matIdx ?: -1
            return materialCache.getOrPut(key) {
                val def = matIdx?.let { doc.materials.getOrNull(it) } ?: defaultMaterialDef()
                packMaterial(def, doc, imageUuids, options, loss, assets)
            }
        }

        // 3. Traverse scene graph and transcode each mesh node.
        val objects = mutableListOf<WorldObject>()
        val placement =
            doubleArrayOf(
                options.placementPosition.getOrElse(0) { 128.0 },
                options.placementPosition.getOrElse(1) { 128.0 },
                options.placementPosition.getOrElse(2) { 25.0 },
            )

        fun visitNode(
            nodeIdx: Int,
            parentWorldYUp: DoubleArray,
        ) {
            val node = doc.nodes.getOrNull(nodeIdx) ?: return
            val localYUp = node.matrix ?: GltfCoords.mat4FromTrs(node.translation, node.rotation, node.scale)
            val worldYUp = GltfCoords.mat4Mul(parentWorldYUp, localYUp)

            if (node.mesh != null) {
                val mesh =
                    doc.meshes.getOrNull(node.mesh)
                        ?: throw GltfImportException("node[$nodeIdx] references invalid mesh ${node.mesh}")
                objects +=
                    transcodeMeshNode(
                        nodeIdx = nodeIdx,
                        node = node,
                        mesh = mesh,
                        worldYUp = worldYUp,
                        doc = doc,
                        placement = placement,
                        deflater = deflater,
                        getPackedMaterial = ::getPackedMaterial,
                        assets = assets,
                        loss = loss,
                    )
            }
            for (childIdx in node.children) {
                visitNode(childIdx, worldYUp)
            }
        }

        val identity = GltfCoords.mat4Identity()
        for (rootIdx in doc.sceneNodes) {
            visitNode(rootIdx, identity)
        }

        return GltfTranscodeResult(objects = objects, assets = assets, loss = LossReport.fromDetails(loss))
    }

    /** Encode SL ExtraParams binary (0x60 Mesh + 0x80 PARAMS_RENDER_MATERIAL) as Base64. */
    fun encodeExtraParams(
        meshUuid: String,
        faceMaterials: List<Pair<Int, String>>,
    ): String {
        val out = ByteBuilder()
        val paramCount = if (faceMaterials.isNotEmpty()) 2 else 1
        out.putU8(paramCount)

        // 0x0060: PARAMS_MESH (16-byte UUID + 1-byte type=5)
        out.putU16LE(EXTRA_PARAM_MESH)
        out.putI32LE(17)
        out.putBytes(DeterministicUuid.toBytes(meshUuid))
        out.putU8(SCULPT_TYPE_MESH)

        // 0x0080: PARAMS_RENDER_MATERIAL (1-byte count + count * (1-byte face + 16-byte UUID))
        if (faceMaterials.isNotEmpty()) {
            out.putU16LE(EXTRA_PARAM_RENDER_MATERIAL)
            out.putI32LE(1 + faceMaterials.size * 17)
            out.putU8(faceMaterials.size)
            for ((faceIdx, matUuid) in faceMaterials) {
                out.putU8(faceIdx)
                out.putBytes(DeterministicUuid.toBytes(matUuid))
            }
        }
        return PureBase64.encode(out.toByteArray())
    }

    /** Decode 0x80 PARAMS_RENDER_MATERIAL bindings from a Base64 ExtraParams string (for verification). */
    fun decodeRenderMaterials0x80(extraParamsBase64: String): List<Pair<Int, String>> {
        if (extraParamsBase64.isEmpty()) return emptyList()
        val r = ByteReader(PureBase64.decode(extraParamsBase64))
        val paramCount = r.u8()
        val result = mutableListOf<Pair<Int, String>>()
        for (i in 0 until paramCount) {
            val type = r.u16LE()
            val size = r.i32LE()
            val payload = r.bytes(size)
            if (type == EXTRA_PARAM_RENDER_MATERIAL && payload.isNotEmpty()) {
                val pr = ByteReader(payload)
                val count = pr.u8()
                for (j in 0 until count) {
                    val face = pr.u8()
                    val uuid = DeterministicUuid.fromBytes(pr.bytes(16))
                    result += face to uuid
                }
            }
        }
        return result
    }

    /** Encode a 0x4175 GenericStreamingMessage per-face MaterialOverride LLSD binary payload. */
    fun encodeMaterialOverride4175(override: MaterialOverride): ByteArray =
        LlsdBinary.encode(
            llsdMap(
                "te" to LlsdValue.IntVal(override.face),
                "data" to LlsdValue.Str(override.gltfOverride.render()),
            ),
        )

    private data class PackedMaterial(
        val uuid: String,
        val textureUuids: Set<String>,
        val overrideJson: Json.Obj?,
    )

    private data class DecodedPrimitive(
        val positionsZUp: FloatArray,
        val normalsZUp: FloatArray,
        val texCoordsSL: FloatArray,
        val indices: IntArray,
        val weights: List<List<JointWeight>>?,
        val materialKey: Int,
        val material: PackedMaterial,
    )

    private fun transcodeMeshNode(
        nodeIdx: Int,
        node: GltfNode,
        mesh: GltfMesh,
        worldYUp: DoubleArray,
        doc: GlbDocument,
        placement: DoubleArray,
        deflater: ZlibDeflater,
        getPackedMaterial: (Int?) -> PackedMaterial,
        assets: MutableMap<String, ByteArray>,
        loss: MutableList<String>,
    ): List<WorldObject> {
        val worldZUp = GltfCoords.yUpMatrixToZUp(worldYUp)
        val (worldTransZUp, worldRotZUp, worldScaleZUp) = GltfCoords.decomposeMat4(worldZUp)
        val negativeDet = (worldScaleZUp[0] * worldScaleZUp[1] * worldScaleZUp[2]) < 0.0
        val sx = abs(worldScaleZUp[0])
        val sy = abs(worldScaleZUp[1])
        val sz = abs(worldScaleZUp[2])

        val decodedPrims = mutableListOf<DecodedPrimitive>()
        for ((pIdx, prim) in mesh.primitives.withIndex()) {
            val primLabel = "${mesh.name}[$pIdx]"
            if (prim.targetCount > 0) {
                loss += "$primLabel: ${prim.targetCount} morph target(s) not carried into LLMesh v1"
            }
            for (ext in prim.extensions) {
                if (ext != GlbParser.EXT_TEXTURE_TRANSFORM) {
                    loss += "$primLabel: primitive extension '$ext' not carried into LLMesh v1"
                }
            }
            for (attr in prim.attributes.keys) {
                if (attr.startsWith("TEXCOORD_") && attr != "TEXCOORD_0") {
                    loss += "$primLabel: extra UV set '$attr' not carried into LLMesh v1"
                } else if (attr.startsWith("COLOR_")) {
                    loss += "$primLabel: vertex color attribute '$attr' not carried into LLMesh v1"
                }
            }

            val posAccIdx = prim.attributes["POSITION"]
            if (posAccIdx == null) {
                loss += "$primLabel: missing POSITION attribute; primitive skipped"
                continue
            }
            val rawPositions = GlbParser.readAccessorFloats(doc, posAccIdx)
            val vertexCount = rawPositions.size / 3
            if (vertexCount == 0) continue
            if (vertexCount > ViewerLimits.MAX_VERTICES_PER_FACE) {
                throw GltfImportException(
                    "$primLabel has $vertexCount vertices, exceeding ViewerLimits.MAX_VERTICES_PER_FACE (${ViewerLimits.MAX_VERTICES_PER_FACE})",
                )
            }

            val rawIndices =
                if (prim.indices != null) {
                    GlbParser.readAccessorInts(doc, prim.indices)
                } else {
                    IntArray(vertexCount) { it }
                }
            val triIndices = triangulateMode(rawIndices, prim.mode, primLabel, loss) ?: continue
            if (triIndices.isEmpty()) continue
            if (negativeDet) flipTriangleWinding(triIndices)

            // Convert positions Y-up -> Z-up and bake node scale.
            val posZUp = FloatArray(vertexCount * 3)
            for (v in 0 until vertexCount) {
                val zup = GltfCoords.yUpToZUp(rawPositions[v * 3], rawPositions[v * 3 + 1], rawPositions[v * 3 + 2])
                posZUp[v * 3] = (zup[0] * sx).toFloat()
                posZUp[v * 3 + 1] = (zup[1] * sy).toFloat()
                posZUp[v * 3 + 2] = (zup[2] * sz).toFloat()
            }

            // Convert normals Y-up -> Z-up (or compute flat normals if absent).
            val normZUp =
                if (prim.attributes.containsKey("NORMAL")) {
                    val rawNorm = GlbParser.readAccessorFloats(doc, prim.attributes.getValue("NORMAL"))
                    var repairedNormals = 0
                    val out = FloatArray(vertexCount * 3)
                    for (v in 0 until vertexCount) {
                        val zup = GltfCoords.yUpToZUp(rawNorm[v * 3], rawNorm[v * 3 + 1], rawNorm[v * 3 + 2])
                        val nx = zup[0] / max(1e-6, sx)
                        val ny = zup[1] / max(1e-6, sy)
                        val nz = zup[2] / max(1e-6, sz)
                        val len = sqrt(nx * nx + ny * ny + nz * nz)
                        if (len > 1e-6 && len.isFinite()) {
                            out[v * 3] = (nx / len).toFloat()
                            out[v * 3 + 1] = (ny / len).toFloat()
                            out[v * 3 + 2] = (nz / len).toFloat()
                        } else {
                            repairedNormals++
                            out[v * 3] = 0.0f
                            out[v * 3 + 1] = 0.0f
                            out[v * 3 + 2] = 1.0f
                        }
                    }
                    if (repairedNormals > 0) {
                        loss += "$primLabel: repaired $repairedNormals degenerate/non-finite normal(s) to Z+ (0,0,1)"
                    }
                    out
                } else {
                    computeFlatNormals(posZUp, triIndices)
                }

            // Read TEXCOORD_0 and apply V-axis inversion (v_sl = 1.0 - v_gltf).
            val uvSL = FloatArray(vertexCount * 2)
            if (prim.attributes.containsKey("TEXCOORD_0")) {
                val rawUv = GlbParser.readAccessorFloats(doc, prim.attributes.getValue("TEXCOORD_0"))
                for (v in 0 until vertexCount) {
                    uvSL[v * 2] = rawUv[v * 2]
                    uvSL[v * 2 + 1] = GltfCoords.invertUvV(rawUv[v * 2 + 1])
                }
            }

            // Read optional skeletal skin weights, clamping to ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX (4).
            val weights = readSkinWeights(doc, prim, vertexCount, primLabel, loss)

            val mat = getPackedMaterial(prim.material)
            decodedPrims +=
                DecodedPrimitive(
                    positionsZUp = posZUp,
                    normalsZUp = normZUp,
                    texCoordsSL = uvSL,
                    indices = triIndices,
                    weights = weights,
                    materialKey = prim.material ?: -1,
                    material = mat,
                )
        }

        if (decodedPrims.isEmpty()) return emptyList()

        // Split primitives into parts respecting ViewerLimits.MAX_MATERIALS_PER_PART (8)
        // and WorldValidator.MAX_FACES_PER_OBJECT (45).
        val partChunks = splitIntoParts(decodedPrims)
        if (partChunks.size > ViewerLimits.MAX_LINKED_PARTS) {
            throw GltfImportException(
                "mesh '${mesh.name}' splits into ${partChunks.size} linked parts, exceeding ViewerLimits.MAX_LINKED_PARTS (${ViewerLimits.MAX_LINKED_PARTS})",
            )
        }
        if (partChunks.size > 1) {
            val totalDistinctMats = decodedPrims.map { it.materialKey }.toSet().size
            loss +=
                "mesh '${mesh.name}' has $totalDistinctMats distinct materials / ${decodedPrims.size} faces; split deterministically into ${partChunks.size} linked parts (cap ${ViewerLimits.MAX_MATERIALS_PER_PART} materials/part)"
        }

        val skinData = node.skin?.let { skinIdx -> buildSkinData(doc, skinIdx) }

        val emitted = mutableListOf<WorldObject>()
        var rootId = ""
        var rootWorldPos = doubleArrayOf(0.0, 0.0, 0.0)
        val invRootRot = GltfCoords.quatConjugate(worldRotZUp)

        for ((chunkIdx, chunk) in partChunks.withIndex()) {
            val partName = if (partChunks.size == 1) node.name else "${node.name}_part${chunkIdx + 1}"

            // Compute Z-up bounding box across all primitives in this part.
            var minX = Float.POSITIVE_INFINITY
            var minY = Float.POSITIVE_INFINITY
            var minZ = Float.POSITIVE_INFINITY
            var maxX = Float.NEGATIVE_INFINITY
            var maxY = Float.NEGATIVE_INFINITY
            var maxZ = Float.NEGATIVE_INFINITY
            for (p in chunk) {
                val vc = p.positionsZUp.size / 3
                for (v in 0 until vc) {
                    val x = p.positionsZUp[v * 3]
                    val y = p.positionsZUp[v * 3 + 1]
                    val z = p.positionsZUp[v * 3 + 2]
                    minX = min(minX, x)
                    minY = min(minY, y)
                    minZ = min(minZ, z)
                    maxX = max(maxX, x)
                    maxY = max(maxY, y)
                    maxZ = max(maxZ, z)
                }
            }
            val rawExtentX = (maxX - minX).toDouble()
            val rawExtentY = (maxY - minY).toDouble()
            val rawExtentZ = (maxZ - minZ).toDouble()

            if (rawExtentX > ViewerLimits.MAX_MESH_EXTENT_OPENSIM ||
                rawExtentY > ViewerLimits.MAX_MESH_EXTENT_OPENSIM ||
                rawExtentZ > ViewerLimits.MAX_MESH_EXTENT_OPENSIM
            ) {
                throw GltfImportException(
                    "part '$partName' extent ($rawExtentX, $rawExtentY, $rawExtentZ) m exceeds ViewerLimits.MAX_MESH_EXTENT_OPENSIM (${ViewerLimits.MAX_MESH_EXTENT_OPENSIM} m)",
                )
            }
            if (rawExtentX > ViewerLimits.MAX_MESH_EXTENT_SL ||
                rawExtentY > ViewerLimits.MAX_MESH_EXTENT_SL ||
                rawExtentZ > ViewerLimits.MAX_MESH_EXTENT_SL
            ) {
                loss +=
                    "part '$partName' extent ($rawExtentX, $rawExtentY, $rawExtentZ) m exceeds Second Life ${ViewerLimits.MAX_MESH_EXTENT_SL} m profile (within OpenSim ${ViewerLimits.MAX_MESH_EXTENT_OPENSIM} m)"
            }

            fun clampExtent(
                raw: Double,
                axis: String,
            ): Double {
                if (raw <= ViewerLimits.MIN_PART_SIZE) {
                    val clamped = ViewerLimits.MIN_PART_SIZE + 0.001 // > MIN_PART_SIZE to satisfy strict > 0.01 check
                    loss += "part '$partName' degenerate $axis extent ($raw m) clamped to $clamped m"
                    return clamped
                }
                return raw
            }
            val extX = clampExtent(rawExtentX, "X")
            val extY = clampExtent(rawExtentY, "Y")
            val extZ = clampExtent(rawExtentZ, "Z")
            val cx = ((minX + maxX) * 0.5f)
            val cy = ((minY + maxY) * 0.5f)
            val cz = ((minZ + maxZ) * 0.5f)

            val faces =
                chunk.map { p ->
                    val vc = p.positionsZUp.size / 3
                    val normPos = FloatArray(vc * 3)
                    for (v in 0 until vc) {
                        normPos[v * 3] = (((p.positionsZUp[v * 3] - cx) / extX).toFloat()).coerceIn(-0.5f, 0.5f)
                        normPos[v * 3 + 1] = (((p.positionsZUp[v * 3 + 1] - cy) / extY).toFloat()).coerceIn(-0.5f, 0.5f)
                        normPos[v * 3 + 2] = (((p.positionsZUp[v * 3 + 2] - cz) / extZ).toFloat()).coerceIn(-0.5f, 0.5f)
                    }
                    LlMeshFaceData(
                        positions = normPos,
                        normals = p.normalsZUp,
                        texCoords = p.texCoordsSL,
                        indices = p.indices,
                        weights = p.weights,
                    )
                }

            val llMeshBytes = LlMeshEncoder.encode(faces, skinData, deflater)
            checkAssetByteBudget("LLMesh '$partName'", llMeshBytes.size)
            val meshUuid = DeterministicUuid.v5(DeterministicUuid.NAMESPACE_LINKPOINT_GLTF, llMeshBytes)
            assets["assets/$meshUuid"] = llMeshBytes

            val faceMaterials = chunk.mapIndexed { faceIdx, p -> faceIdx to p.material.uuid }
            val extraParams = encodeExtraParams(meshUuid, faceMaterials)
            val overrides =
                chunk.mapIndexedNotNull { faceIdx, p ->
                    p.material.overrideJson?.let { MaterialOverride(face = faceIdx, gltfOverride = it) }
                }

            val refs = linkedSetOf(meshUuid)
            for (p in chunk) {
                refs += p.material.uuid
                refs += p.material.textureUuids
            }

            val rotatedCenter = GltfCoords.rotateVec(worldRotZUp, doubleArrayOf(cx.toDouble(), cy.toDouble(), cz.toDouble()))
            val partWorldPos =
                doubleArrayOf(
                    placement[0] + worldTransZUp[0] + rotatedCenter[0],
                    placement[1] + worldTransZUp[1] + rotatedCenter[1],
                    placement[2] + worldTransZUp[2] + rotatedCenter[2],
                )

            val objId =
                DeterministicUuid.v5(
                    DeterministicUuid.NAMESPACE_LINKPOINT_GLTF,
                    "object:$nodeIdx:$chunkIdx:$meshUuid",
                )

            val isRoot = chunkIdx == 0
            val position: List<Double>
            val rotation: List<Double>
            val parentId: String
            val linkNum: Int
            if (isRoot) {
                rootId = objId
                rootWorldPos = partWorldPos
                position = partWorldPos.toList()
                rotation = worldRotZUp.toList()
                parentId = ""
                linkNum = if (partChunks.size > 1) 1 else 0
            } else {
                val delta =
                    doubleArrayOf(
                        partWorldPos[0] - rootWorldPos[0],
                        partWorldPos[1] - rootWorldPos[1],
                        partWorldPos[2] - rootWorldPos[2],
                    )
                position = GltfCoords.rotateVec(invRootRot, delta).toList()
                rotation = listOf(0.0, 0.0, 0.0, 1.0)
                parentId = rootId
                linkNum = chunkIdx + 1
            }

            val distinctMats = chunk.map { it.materialKey }.toSet().size
            val maxVerts = faces.maxOf { it.vertexCount }

            emitted +=
                WorldObject(
                    id = objId,
                    name = partName,
                    position = position,
                    rotation = rotation,
                    scale = listOf(extX, extY, extZ),
                    linkNum = linkNum,
                    parentId = parentId,
                    faces = faces.size,
                    materials = distinctMats,
                    maxVerticesPerFace = maxVerts,
                    sculptTexture = meshUuid,
                    sculptType = SCULPT_TYPE_MESH,
                    extraParams = extraParams,
                    assetRefs = refs.sorted(),
                    materialOverrides = overrides,
                )
        }
        return emitted
    }

    private fun splitIntoParts(prims: List<DecodedPrimitive>): List<List<DecodedPrimitive>> {
        val parts = mutableListOf<List<DecodedPrimitive>>()
        var current = mutableListOf<DecodedPrimitive>()
        var currentMats = mutableSetOf<Int>()
        for (p in prims) {
            val wouldExceedMats = p.materialKey !in currentMats && currentMats.size >= ViewerLimits.MAX_MATERIALS_PER_PART
            val wouldExceedFaces = current.size >= WorldValidator.MAX_FACES_PER_OBJECT
            if (current.isNotEmpty() && (wouldExceedMats || wouldExceedFaces)) {
                parts += current
                current = mutableListOf()
                currentMats = mutableSetOf()
            }
            current += p
            currentMats += p.materialKey
        }
        if (current.isNotEmpty()) parts += current
        return parts
    }

    private fun packMaterial(
        def: GltfMaterialDef,
        doc: GlbDocument,
        imageUuids: Map<Int, String>,
        options: GltfImportOptions,
        loss: MutableList<String>,
        assets: MutableMap<String, ByteArray>,
    ): PackedMaterial {
        for (ext in def.unsupportedExtensions) {
            loss += "material '${def.name}': extension '$ext' not supported in GltfMaterial v1"
        }

        val textureUuids = LinkedHashSet<String>()
        val imagesJson = mutableListOf<Json>()
        val texturesJson = mutableListOf<Json>()
        val imageUuidToLocalIdx = LinkedHashMap<String, Int>()
        var usedTextureTransform = false

        fun bindSlot(info: GltfTextureInfo?): Json.Obj? {
            if (info == null) return null
            val tex = doc.textures.getOrNull(info.index) ?: return null
            val srcImg = tex.source ?: return null
            val uuid = imageUuids[srcImg] ?: return null
            textureUuids += uuid
            val localIdx =
                imageUuidToLocalIdx.getOrPut(uuid) {
                    val i = imagesJson.size
                    imagesJson += jsonObj("uri" to uuid.json())
                    texturesJson += jsonObj("source" to i.json())
                    i
                }
            val transformJson =
                info.transform?.let { tr ->
                    usedTextureTransform = true
                    jsonObj(
                        "offset" to tr.offset.jsonVec(),
                        "rotation" to tr.rotation.json(),
                        "scale" to tr.scale.jsonVec(),
                        "texCoord" to tr.texCoord?.json(),
                    )
                }
            return jsonObj(
                "index" to localIdx.json(),
                "texCoord" to info.texCoord.takeIf { it != 0 }?.json(),
                "extensions" to transformJson?.let { jsonObj(GlbParser.EXT_TEXTURE_TRANSFORM to it) },
            )
        }

        fun clampUnit(
            v: Double,
            label: String,
        ): Double {
            if (!v.isFinite()) {
                loss += "material '${def.name}': non-finite $label clamped"
                return 0.0
            }
            val c = v.coerceIn(0.0, 1.0)
            if (c != v) loss += "material '${def.name}': $label=$v clamped to [0, 1]"
            return c
        }

        // Keep baseColorFactor RGBA (linear alpha in [3]) and metallic/roughness in linear space.
        val baseColorFactor =
            listOf(
                clampUnit(def.baseColorFactor.getOrElse(0) { 1.0 }, "baseColorFactor.r"),
                clampUnit(def.baseColorFactor.getOrElse(1) { 1.0 }, "baseColorFactor.g"),
                clampUnit(def.baseColorFactor.getOrElse(2) { 1.0 }, "baseColorFactor.b"),
                clampUnit(def.baseColorFactor.getOrElse(3) { 1.0 }, "baseColorFactor.a"),
            )
        val metallic = clampUnit(def.metallicFactor, "metallicFactor")
        val roughness = clampUnit(def.roughnessFactor, "roughnessFactor")
        val emissive =
            listOf(
                clampUnit(def.emissiveFactor.getOrElse(0) { 0.0 }, "emissiveFactor.r"),
                clampUnit(def.emissiveFactor.getOrElse(1) { 0.0 }, "emissiveFactor.g"),
                clampUnit(def.emissiveFactor.getOrElse(2) { 0.0 }, "emissiveFactor.b"),
            )
        val alphaMode =
            when (def.alphaMode.uppercase()) {
                "OPAQUE", "MASK", "BLEND" -> {
                    def.alphaMode.uppercase()
                }

                else -> {
                    loss += "material '${def.name}': unknown alphaMode '${def.alphaMode}' defaulted to OPAQUE"
                    "OPAQUE"
                }
            }
        val alphaCutoff = clampUnit(def.alphaCutoff, "alphaCutoff")

        val pbrObj =
            jsonObj(
                "baseColorFactor" to baseColorFactor.jsonVec(),
                "baseColorTexture" to bindSlot(def.baseColorTexture),
                "metallicFactor" to metallic.json(),
                "roughnessFactor" to roughness.json(),
                "metallicRoughnessTexture" to bindSlot(def.metallicRoughnessTexture),
            )

        val normalSlot =
            bindSlot(def.normalTexture)?.let { slot ->
                val scale = def.normalTexture!!.scale
                val safeScale = if (scale.isFinite() && scale >= 0.0) scale else 1.0
                val signedScale = if (options.flipNormalMapY) -safeScale else safeScale
                val fields = LinkedHashMap(slot.fields)
                if (signedScale != 1.0) fields["scale"] = signedScale.json()
                Json.Obj(fields)
            }
        val occlusionSlot =
            bindSlot(def.occlusionTexture)?.let { slot ->
                val strength = clampUnit(def.occlusionTexture!!.strength, "occlusionTexture.strength")
                val fields = LinkedHashMap(slot.fields)
                if (strength != 1.0) fields["strength"] = strength.json()
                Json.Obj(fields)
            }
        val emissiveSlot = bindSlot(def.emissiveTexture)

        val matObj =
            jsonObj(
                "name" to def.name.takeIf { it.isNotEmpty() }.json(),
                "pbrMetallicRoughness" to pbrObj,
                "normalTexture" to normalSlot,
                "occlusionTexture" to occlusionSlot,
                "emissiveTexture" to emissiveSlot,
                "emissiveFactor" to emissive.takeIf { it.any { c -> c != 0.0 } }?.jsonVec(),
                "alphaMode" to alphaMode.takeIf { it != "OPAQUE" }.json(),
                "alphaCutoff" to alphaCutoff.takeIf { alphaMode == "MASK" }?.json(),
                "doubleSided" to def.doubleSided.takeIf { it }?.json(),
            )

        val gltfDoc =
            jsonObj(
                "asset" to jsonObj("version" to "2.0".json()),
                "extensionsUsed" to if (usedTextureTransform) listOf(GlbParser.EXT_TEXTURE_TRANSFORM).jsonArr() else null,
                "materials" to Json.Arr(listOf(matObj)),
                "textures" to texturesJson.takeIf { it.isNotEmpty() }?.let { Json.Arr(it) },
                "images" to imagesJson.takeIf { it.isNotEmpty() }?.let { Json.Arr(it) },
            )

        val llsdBytes = LlsdXml.encodeGltfMaterial(gltfDoc.render())
        checkAssetByteBudget("GltfMaterial '${def.name}'", llsdBytes.size)
        val matUuid = DeterministicUuid.v5(DeterministicUuid.NAMESPACE_LINKPOINT_GLTF, llsdBytes)
        assets["assets/$matUuid"] = llsdBytes

        // Emit 0x4175 runtime override metadata when KHR_texture_transform is present on any slot.
        val overrideJson = if (usedTextureTransform) gltfDoc else null
        return PackedMaterial(matUuid, textureUuids, overrideJson)
    }

    private fun readSkinWeights(
        doc: GlbDocument,
        prim: GltfPrimitive,
        vertexCount: Int,
        primLabel: String,
        loss: MutableList<String>,
    ): List<List<JointWeight>>? {
        val j0Acc = prim.attributes["JOINTS_0"] ?: return null
        val w0Acc = prim.attributes["WEIGHTS_0"] ?: return null
        val j0 = GlbParser.readAccessorInts(doc, j0Acc)
        val w0 = GlbParser.readAccessorFloats(doc, w0Acc)

        // Check for extra sets JOINTS_1/WEIGHTS_1, JOINTS_2/WEIGHTS_2, ...
        val extraSets = mutableListOf<Pair<IntArray, FloatArray>>()
        var setIdx = 1
        while (prim.attributes.containsKey("JOINTS_$setIdx") && prim.attributes.containsKey("WEIGHTS_$setIdx")) {
            extraSets += GlbParser.readAccessorInts(doc, prim.attributes.getValue("JOINTS_$setIdx")) to
                GlbParser.readAccessorFloats(doc, prim.attributes.getValue("WEIGHTS_$setIdx"))
            setIdx++
        }

        var clampedVertices = 0
        val out = ArrayList<List<JointWeight>>(vertexCount)
        for (v in 0 until vertexCount) {
            val all = mutableListOf<JointWeight>()
            for (c in 0 until 4) {
                val w = w0[v * 4 + c]
                if (w > 1e-6f && w.isFinite()) all += JointWeight(j0[v * 4 + c], w)
            }
            for ((ej, ew) in extraSets) {
                for (c in 0 until 4) {
                    val w = ew[v * 4 + c]
                    if (w > 1e-6f && w.isFinite()) all += JointWeight(ej[v * 4 + c], w)
                }
            }
            if (all.size > ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX) {
                clampedVertices++
            }
            val top = all.sortedByDescending { it.weight }.take(ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX)
            val sum = top.sumOf { it.weight.toDouble() }.toFloat()
            val normalized =
                if (sum > 1e-6f) {
                    top.map { JointWeight(it.joint, it.weight / sum) }
                } else {
                    listOf(JointWeight(0, 1.0f))
                }
            out += normalized
        }
        if (clampedVertices > 0) {
            loss +=
                "$primLabel: $clampedVertices vertex(es) exceeded ${ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX} joint weights; kept top ${ViewerLimits.MAX_JOINT_WEIGHTS_PER_VERTEX} and renormalized"
        }
        return out
    }

    private fun buildSkinData(
        doc: GlbDocument,
        skinIdx: Int,
    ): LlMeshSkinData? {
        val skin = doc.skins.getOrNull(skinIdx) ?: return null
        val jointNames =
            skin.joints.mapIndexed { i, nodeIdx ->
                doc.nodes
                    .getOrNull(nodeIdx)
                    ?.name
                    ?.takeIf { it.isNotEmpty() } ?: "Joint_$i"
            }
        val ibms =
            if (skin.inverseBindMatrices != null) {
                val raw = GlbParser.readAccessorFloats(doc, skin.inverseBindMatrices)
                List(skin.joints.size) { j ->
                    val m = DoubleArray(16) { k -> raw.getOrElse(j * 16 + k) { if (k % 5 == 0) 1.0f else 0.0f }.toDouble() }
                    GltfCoords.yUpMatrixToZUp(m)
                }
            } else {
                List(skin.joints.size) { GltfCoords.mat4Identity() }
            }
        return LlMeshSkinData(
            bindShapeMatrix = GltfCoords.mat4Identity(),
            jointNames = jointNames,
            inverseBindMatrices = ibms,
        )
    }

    private fun triangulateMode(
        raw: IntArray,
        mode: Int,
        primLabel: String,
        loss: MutableList<String>,
    ): IntArray? {
        return when (mode) {
            4 -> {
                raw
            }

            // TRIANGLES
            5 -> { // TRIANGLE_STRIP
                if (raw.size < 3) return IntArray(0)
                val out = IntArray((raw.size - 2) * 3)
                for (i in 0 until raw.size - 2) {
                    if (i % 2 == 0) {
                        out[i * 3] = raw[i]
                        out[i * 3 + 1] = raw[i + 1]
                        out[i * 3 + 2] = raw[i + 2]
                    } else {
                        out[i * 3] = raw[i]
                        out[i * 3 + 1] = raw[i + 2]
                        out[i * 3 + 2] = raw[i + 1]
                    }
                }
                out
            }

            6 -> { // TRIANGLE_FAN
                if (raw.size < 3) return IntArray(0)
                val out = IntArray((raw.size - 2) * 3)
                for (i in 0 until raw.size - 2) {
                    out[i * 3] = raw[0]
                    out[i * 3 + 1] = raw[i + 1]
                    out[i * 3 + 2] = raw[i + 2]
                }
                out
            }

            else -> {
                loss += "$primLabel: non-triangle primitive mode $mode skipped (only TRIANGLES/STRIP/FAN supported)"
                null
            }
        }
    }

    private fun flipTriangleWinding(indices: IntArray) {
        var i = 0
        while (i + 2 < indices.size) {
            val tmp = indices[i + 1]
            indices[i + 1] = indices[i + 2]
            indices[i + 2] = tmp
            i += 3
        }
    }

    private fun computeFlatNormals(
        pos: FloatArray,
        indices: IntArray,
    ): FloatArray {
        val out = FloatArray(pos.size)
        var i = 0
        while (i + 2 < indices.size) {
            val a = indices[i]
            val b = indices[i + 1]
            val c = indices[i + 2]
            val abx = pos[b * 3] - pos[a * 3]
            val aby = pos[b * 3 + 1] - pos[a * 3 + 1]
            val abz = pos[b * 3 + 2] - pos[a * 3 + 2]
            val acx = pos[c * 3] - pos[a * 3]
            val acy = pos[c * 3 + 1] - pos[a * 3 + 1]
            val acz = pos[c * 3 + 2] - pos[a * 3 + 2]
            val nx = aby * acz - abz * acy
            val ny = abz * acx - abx * acz
            val nz = abx * acy - aby * acx
            for (idx in intArrayOf(a, b, c)) {
                out[idx * 3] += nx
                out[idx * 3 + 1] += ny
                out[idx * 3 + 2] += nz
            }
            i += 3
        }
        val vc = pos.size / 3
        for (v in 0 until vc) {
            val nx = out[v * 3]
            val ny = out[v * 3 + 1]
            val nz = out[v * 3 + 2]
            val len = sqrt(nx * nx + ny * ny + nz * nz)
            if (len > 1e-6f) {
                out[v * 3] = nx / len
                out[v * 3 + 1] = ny / len
                out[v * 3 + 2] = nz / len
            } else {
                out[v * 3] = 0.0f
                out[v * 3 + 1] = 0.0f
                out[v * 3 + 2] = 1.0f
            }
        }
        return out
    }

    private fun defaultMaterialDef() =
        GltfMaterialDef(
            name = "DefaultMaterial",
            baseColorFactor = listOf(1.0, 1.0, 1.0, 1.0),
            baseColorTexture = null,
            metallicFactor = 1.0,
            roughnessFactor = 1.0,
            metallicRoughnessTexture = null,
            normalTexture = null,
            occlusionTexture = null,
            emissiveTexture = null,
            emissiveFactor = listOf(0.0, 0.0, 0.0),
            alphaMode = "OPAQUE",
            alphaCutoff = 0.5,
            doubleSided = false,
            unsupportedExtensions = emptyList(),
        )

    private fun checkAssetByteBudget(
        label: String,
        size: Int,
    ) {
        if (size.toLong() >= ViewerLimits.MAX_ASSET_BYTES) {
            throw GltfImportException(
                "$label is $size bytes, exceeding ViewerLimits.MAX_ASSET_BYTES (< ${ViewerLimits.MAX_ASSET_BYTES} bytes)",
            )
        }
    }
}

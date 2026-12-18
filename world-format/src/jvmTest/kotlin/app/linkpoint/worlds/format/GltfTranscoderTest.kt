package app.linkpoint.worlds.format

import kotlin.math.abs

/**
 * Dependency-free test suite for the pure-Kotlin GLB -> LLMesh + GltfMaterial
 * transcoder. Invoked from WorldFormatTest.main() via bash world-format/verify.sh.
 */
fun runGltfTranscoderTests(check: (String, Boolean, String) -> Unit) {
    // 1. Coordinate conversion math: Y-up -> Z-up, quaternion, V-axis UV inversion.
    val pZUp = GltfCoords.yUpToZUp(1.0, 2.0, 3.0)
    check(
        "gltf coords: Y-up (1,2,3) -> Z-up (1,-3,2)",
        abs(pZUp[0] - 1.0) < 1e-9 && abs(pZUp[1] - (-3.0)) < 1e-9 && abs(pZUp[2] - 2.0) < 1e-9,
        pZUp.contentToString(),
    )
    // +90 deg around +Y in Y-up -> +90 deg around +Z in Z-up.
    val s45 = kotlin.math.sin(kotlin.math.PI / 4.0)
    val c45 = kotlin.math.cos(kotlin.math.PI / 4.0)
    val qZUp = GltfCoords.yUpQuatToZUp(0.0, s45, 0.0, c45)
    check(
        "gltf coords: +90deg Y-rot -> +90deg Z-rot",
        abs(qZUp[0]) < 1e-9 && abs(qZUp[1]) < 1e-9 && abs(qZUp[2] - s45) < 1e-9 && abs(qZUp[3] - c45) < 1e-9,
        qZUp.contentToString(),
    )
    check("gltf uv: V-axis inversion (0.25 -> 0.75)", abs(GltfCoords.invertUvV(0.25f) - 0.75f) < 1e-6f, "")

    // 2. Multi-primitive PBR .glb -> LpWorldPackage -> WorldValidator.validate.
    val pbrGlb = buildPbrMultiPrimitiveGlb()
    val pbrRes =
        GltfImporter.importGlb(
            bytes = pbrGlb,
            title = "Synthetic PBR GLB",
            id = "glb-pbr-1",
            options = GltfImportOptions(license = "CC-BY-4.0"),
        )
    val pbrPkg = pbrRes.pkg
    val pbrReport = pbrPkg.validate()
    check("glb pbr import: validates with zero errors", pbrReport.ok, pbrReport.render())
    check("glb pbr import: 1 object created", pbrPkg.scene.objects.size == 1, "${pbrPkg.scene.objects.size}")
    val obj = pbrPkg.scene.objects.first()
    check("glb pbr import: faces == 2", obj.faces == 2, "faces=${obj.faces}")
    check("glb pbr import: materials == 2", obj.materials == 2, "materials=${obj.materials}")
    check("glb pbr import: maxVerticesPerFace == 4", obj.maxVerticesPerFace == 4, "maxV=${obj.maxVerticesPerFace}")
    check("glb pbr import: sculptType == 5 (mesh)", obj.sculptType == GltfTranscoder.SCULPT_TYPE_MESH, "type=${obj.sculptType}")
    check("glb pbr import: sculptTexture in assets/", pbrPkg.entries.containsKey("assets/${obj.sculptTexture}"), obj.sculptTexture)

    // Every assetRef (LLMesh, GltfMaterial, textures) must exist under assets/.
    val missingRefs = obj.assetRefs.filter { !pbrPkg.entries.containsKey("assets/$it") }
    check(
        "glb pbr import: all assetRefs exist under assets/",
        missingRefs.isEmpty() && obj.assetRefs.size >= 5,
        "refs=${obj.assetRefs.size}, missing=$missingRefs",
    )

    // Verify 0x80 ExtraParams material bindings and GltfMaterial LLSD envelope.
    val boundMats = GltfTranscoder.decodeRenderMaterials0x80(obj.extraParams)
    check(
        "glb pbr import: 0x80 ExtraParams binds 2 faces",
        boundMats.size == 2 && boundMats[0].first == 0 && boundMats[1].first == 1,
        "$boundMats",
    )
    val mat0Bytes = pbrPkg.entries["assets/${boundMats[0].second}"]
    val mat0Text = mat0Bytes?.decodeToString() ?: ""
    check(
        "glb pbr import: GltfMaterial LLSD envelope has version 1.1, GLTF 2.0, KHR_texture_transform, MASK, doubleSided",
        mat0Text.contains("<key>version</key><string>1.1</string>") &&
            mat0Text.contains("<key>type</key><string>GLTF 2.0</string>") &&
            mat0Text.contains("KHR_texture_transform") &&
            mat0Text.contains("MASK") &&
            mat0Text.contains("doubleSided"),
        mat0Text.take(300),
    )

    // Verify 0x4175 MaterialOverride emitted and encodes cleanly.
    check(
        "glb pbr import: 0x4175 materialOverride emitted for KHR_texture_transform",
        obj.materialOverrides.size == 1 && obj.materialOverrides[0].face == 0,
        "${obj.materialOverrides}",
    )
    val encoded4175 = GltfTranscoder.encodeMaterialOverride4175(obj.materialOverrides[0])
    val decoded4175 = LlsdBinary.decode(encoded4175) as LlsdValue.MapVal
    check(
        "glb pbr import: 0x4175 LLSD binary round-trips te=0 + data",
        decoded4175.int("te") == 0 && (decoded4175.str("data")?.contains("KHR_texture_transform") == true),
        "$decoded4175",
    )

    // Verify LpWorldPackage zip round-trip preserves GLB object + overrides + assets.
    val rereadPkg = LpWorldPackage.fromBytes(pbrPkg.toBytes())
    check("glb pbr import: LpWorldPackage zip round-trip preserves scene", rereadPkg.scene == pbrPkg.scene, "${rereadPkg.scene}")
    check("glb pbr import: LpWorldPackage zip round-trip validates", rereadPkg.validate().ok, rereadPkg.validate().render())

    // Decode generated LLMesh binary and check LODs, Z-up quantization, and V-axis UV inversion.
    val meshBytes = pbrPkg.entries.getValue("assets/${obj.sculptTexture}")
    val decodedMesh = LlMeshEncoder.decode(meshBytes, JvmZlibCodec.inflater)
    check(
        "glb llmesh: all 4 LOD blocks + physics_shape present",
        decodedMesh.highLod.size == 2 && decodedMesh.mediumLod.size == 2 &&
            decodedMesh.lowLod.size == 2 && decodedMesh.lowestLod.size == 2 &&
            decodedMesh.physicsShape.size == 1,
        "high=${decodedMesh.highLod.size}, phys=${decodedMesh.physicsShape.size}",
    )
    val face0 = decodedMesh.highLod[0]
    val allPosInBounds = face0.positions.all { it in -0.501f..0.501f }
    check("glb llmesh: quantized positions within [-0.5, 0.5]", allPosInBounds, face0.positions.contentToString())
    // Face 0 had glTF V = 0.0 on vertex 0 and V = 0.75 on vertex 2 -> inverted SL V = 1.0 and 0.25.
    val v0 = face0.texCoords[1]
    val v2 = face0.texCoords[5]
    check(
        "glb llmesh: V-axis UV inverted in binary (0.0->1.0, 0.75->0.25)",
        abs(v0 - 1.0f) < 1e-3f && abs(v2 - 0.25f) < 1e-3f,
        "v0=$v0, v2=$v2",
    )
    // Face 0 had glTF normal (0, 1, 0) (Y-up) -> Z-up (0, 0, 1).
    val n0x = face0.normals[0]
    val n0y = face0.normals[1]
    val n0z = face0.normals[2]
    check(
        "glb llmesh: normal Y-up (0,1,0) -> Z-up (0,0,1)",
        abs(n0x) < 1e-3f && abs(n0y) < 1e-3f && abs(n0z - 1.0f) < 1e-3f,
        "n=($n0x,$n0y,$n0z)",
    )

    // 3. Rigged mesh with > 4 joint weights per vertex (JOINTS_0/WEIGHTS_0 + JOINTS_1/WEIGHTS_1).
    val riggedGlb = buildRiggedGlbWithSixWeights()
    val riggedRes = GltfImporter.importGlb(riggedGlb, title = "Rigged", id = "glb-rig-1")
    check("glb rigged: validates clean", riggedRes.pkg.validate().ok, riggedRes.pkg.validate().render())
    check(
        "glb rigged: loss report notes clamped > 4 joint weights",
        riggedRes.loss.entries.any { it.contains("joint weights") && it.contains("4") },
        riggedRes.loss.render(),
    )
    val rigObj =
        riggedRes.pkg.scene.objects
            .single()
    val decodedRig = LlMeshEncoder.decode(riggedRes.pkg.entries.getValue("assets/${rigObj.sculptTexture}"), JvmZlibCodec.inflater)
    check("glb rigged: skin block present with joint_names", decodedRig.skin?.arr("joint_names")?.size == 6, "${decodedRig.skin}")
    val vert0Weights =
        decodedRig.highLod[0]
            .weights
            ?.get(0)
            .orEmpty()
    val wSum = vert0Weights.sumOf { it.weight.toDouble() }
    check(
        "glb rigged: per-vertex weights clamped to 4 and renormalized to 1.0",
        vert0Weights.size == 4 && abs(wSum - 1.0) < 1e-2,
        "count=${vert0Weights.size}, sum=$wSum",
    )

    // 4. Mesh exceeding 8 materials per part -> split into linked parts + explicit loss report.
    val tenMatGlb = buildManyMaterialsGlb(materialCount = 10)
    val splitRes = GltfImporter.importGlb(tenMatGlb, title = "Ten Materials", id = "glb-split-1")
    check("glb >8 materials: split into 2 linked parts", splitRes.pkg.scene.objects.size == 2, "${splitRes.pkg.scene.objects.size}")
    val rootPart = splitRes.pkg.scene.objects[0]
    val childPart = splitRes.pkg.scene.objects[1]
    check(
        "glb >8 materials: root has 8 mats, child has 2 mats & parentId=root.id",
        rootPart.materials == 8 && childPart.materials == 2 && childPart.parentId == rootPart.id,
        "root=${rootPart.materials}, child=${childPart.materials}, parent=${childPart.parentId}",
    )
    check(
        "glb >8 materials: explicit loss report entry",
        splitRes.loss.entries.any {
            it.contains("split deterministically")
        },
        splitRes.loss.render(),
    )
    check("glb >8 materials: resulting package passes WorldValidator", splitRes.pkg.validate().ok, splitRes.pkg.validate().render())

    // 5. Mesh exceeding 65,534 vertices in a single face -> rejected cleanly.
    val hugeFaceGlb = buildOversizedVertexFaceGlb(vertexCount = ViewerLimits.MAX_VERTICES_PER_FACE + 1)
    val hugeFaceErr = expectGltfError { GltfImporter.importGlb(hugeFaceGlb, title = "Too Many Verts") }
    check("glb >65534 verts/face: rejected with clear error", hugeFaceErr != null && hugeFaceErr.contains("65534"), "$hugeFaceErr")

    // 6. Texture exceeding 2048 px -> rejected cleanly (no silent downscale).
    val bigTexGlb = buildGlbWithPngDimensions(width = 4096, height = 64)
    val bigTexErr = expectGltfError { GltfImporter.importGlb(bigTexGlb, title = "Oversized Texture") }
    check(
        "glb >2048px texture: rejected with clear error",
        bigTexErr != null && bigTexErr.contains("4096x64") && bigTexErr.contains("2048"),
        "$bigTexErr",
    )

    // 7. Draco & KTX2/BasisU extensions -> rejected cleanly.
    val dracoGlb = buildMinimalGlbWithExtensions(extensionsRequired = listOf(GlbParser.EXT_DRACO))
    val dracoErr = expectGltfError { GltfImporter.importGlb(dracoGlb, title = "Draco") }
    check("glb Draco extension: rejected with clear error", dracoErr != null && dracoErr.contains(GlbParser.EXT_DRACO), "$dracoErr")

    val ktx2Glb = buildMinimalGlbWithExtensions(extensionsUsed = listOf(GlbParser.EXT_BASISU))
    val ktx2Err = expectGltfError { GltfImporter.importGlb(ktx2Glb, title = "KTX2") }
    check("glb KTX2/BasisU extension: rejected with clear error", ktx2Err != null && ktx2Err.contains(GlbParser.EXT_BASISU), "$ktx2Err")

    // 8. Morph targets + unsupported optional extension -> explicit LossReport entries.
    val morphGlb = buildMorphAndOptionalExtGlb()
    val morphRes = GltfImporter.importGlb(morphGlb, title = "Morphs", id = "glb-morph-1")
    check(
        "glb morph targets + optional ext: explicit loss report",
        morphRes.loss.entries.any { it.contains("morph target") } &&
            morphRes.loss.entries.any { it.contains("KHR_materials_clearcoat") },
        morphRes.loss.render(),
    )
    check("glb morph targets: still produces valid package", morphRes.pkg.validate().ok, morphRes.pkg.validate().render())

    // 9. Mesh extent > 256m (OpenSim cap) -> rejected cleanly.
    val giantGlb = buildScaledBoxGlb(extent = 300.0f)
    val giantErr = expectGltfError { GltfImporter.importGlb(giantGlb, title = "Giant") }
    check("glb >256m extent: rejected with clear error", giantErr != null && giantErr.contains("256"), "$giantErr")

    // 10. Higher-poly mesh (>12 tris) exercises LOD decimation across medium/low/lowest.
    val gridGlb = buildDenseGridGlb(cellsPerSide = 20)
    val gridRes = GltfImporter.importGlb(gridGlb, title = "Dense Grid", id = "glb-lod-1")
    val gridObj =
        gridRes.pkg.scene.objects
            .single()
    val decodedGrid = LlMeshEncoder.decode(gridRes.pkg.entries.getValue("assets/${gridObj.sculptTexture}"), JvmZlibCodec.inflater)
    val highTris = decodedGrid.highLod[0].indices.size / 3
    val lowestTris = decodedGrid.lowestLod[0].indices.size / 3
    check(
        "glb lod decimation: lowest_lod reduces triangle count while staying non-empty",
        highTris == 800 && lowestTris in 1 until highTris,
        "high=$highTris, lowest=$lowestTris",
    )
    check("glb lod decimation: validates clean", gridRes.pkg.validate().ok, gridRes.pkg.validate().render())
}

private fun expectGltfError(block: () -> Unit): String? =
    try {
        block()
        null
    } catch (e: GltfImportException) {
        e.message ?: e::class.simpleName
    }

// --- Synthetic GLB builders (pure Kotlin, zero external files) ---

private fun packGlb(
    json: String,
    bin: ByteArray,
): ByteArray {
    val jsonRaw = json.encodeToByteArray()
    val jsonPad = (4 - (jsonRaw.size % 4)) % 4
    val jsonChunkLen = jsonRaw.size + jsonPad
    val binPad = (4 - (bin.size % 4)) % 4
    val binChunkLen = bin.size + binPad
    val totalLen = 12 + 8 + jsonChunkLen + (if (bin.isNotEmpty()) 8 + binChunkLen else 0)

    val out = ByteBuilder(totalLen)
    out.putI32LE(0x46546C67) // "glTF"
    out.putI32LE(2)
    out.putI32LE(totalLen)

    out.putI32LE(jsonChunkLen)
    out.putI32LE(0x4E4F534A) // "JSON"
    out.putBytes(jsonRaw)
    repeat(jsonPad) { out.putU8(0x20) }

    if (bin.isNotEmpty()) {
        out.putI32LE(binChunkLen)
        out.putI32LE(0x004E4942) // "BIN\0"
        out.putBytes(bin)
        repeat(binPad) { out.putU8(0x00) }
    }
    return out.toByteArray()
}

/** Minimal valid PNG header with arbitrary IHDR dimensions (enough for header parsing & asset storage). */
private fun syntheticPng(
    width: Int,
    height: Int,
    tag: Int = 1,
): ByteArray {
    val out = ByteBuilder(40)
    // 8-byte PNG signature
    out.putBytes(byteArrayOf(0x89.toByte(), 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A))
    // IHDR chunk length (13) + type "IHDR"
    out.putI32BE(13)
    out.putBytes("IHDR".encodeToByteArray())
    out.putI32BE(width)
    out.putI32BE(height)
    out.putU8(8) // bit depth
    out.putU8(6) // RGBA
    out.putU8(0)
    out.putU8(0)
    out.putU8(0)
    out.putI32BE(tag) // dummy CRC distinguishing textures
    return out.toByteArray()
}

private fun appendFloats(
    buf: ByteBuilder,
    values: FloatArray,
): Pair<Int, Int> {
    while (buf.size % 4 != 0) buf.putU8(0)
    val off = buf.size
    for (v in values) buf.putF32LE(v)
    return off to (buf.size - off)
}

private fun appendU16s(
    buf: ByteBuilder,
    values: IntArray,
): Pair<Int, Int> {
    while (buf.size % 4 != 0) buf.putU8(0)
    val off = buf.size
    for (v in values) buf.putU16LE(v)
    return off to (buf.size - off)
}

private fun appendU8s(
    buf: ByteBuilder,
    values: IntArray,
): Pair<Int, Int> {
    while (buf.size % 4 != 0) buf.putU8(0)
    val off = buf.size
    for (v in values) buf.putU8(v)
    return off to (buf.size - off)
}

private fun appendBytes(
    buf: ByteBuilder,
    bytes: ByteArray,
): Pair<Int, Int> {
    while (buf.size % 4 != 0) buf.putU8(0)
    val off = buf.size
    buf.putBytes(bytes)
    return off to (buf.size - off)
}

private fun buildPbrMultiPrimitiveGlb(): ByteArray {
    val bin = ByteBuilder()
    // Primitive 0: top quad in Y-up (y = +1)
    val p0 =
        appendFloats(
            bin,
            floatArrayOf(
                -1f,
                1f,
                -1f,
                1f,
                1f,
                -1f,
                1f,
                1f,
                1f,
                -1f,
                1f,
                1f,
            ),
        )
    val n0 =
        appendFloats(
            bin,
            floatArrayOf(
                0f,
                1f,
                0f,
                0f,
                1f,
                0f,
                0f,
                1f,
                0f,
                0f,
                1f,
                0f,
            ),
        )
    val uv0 =
        appendFloats(
            bin,
            floatArrayOf(
                0f,
                0f,
                1f,
                0f,
                1f,
                0.75f,
                0f,
                0.75f,
            ),
        )
    val idx0 = appendU16s(bin, intArrayOf(0, 1, 2, 0, 2, 3))

    // Primitive 1: bottom quad in Y-up (y = -1)
    val p1 =
        appendFloats(
            bin,
            floatArrayOf(
                -1f,
                -1f,
                -1f,
                1f,
                -1f,
                -1f,
                1f,
                -1f,
                1f,
                -1f,
                -1f,
                1f,
            ),
        )
    val n1 =
        appendFloats(
            bin,
            floatArrayOf(
                0f,
                -1f,
                0f,
                0f,
                -1f,
                0f,
                0f,
                -1f,
                0f,
                0f,
                -1f,
                0f,
            ),
        )
    val uv1 =
        appendFloats(
            bin,
            floatArrayOf(
                0f,
                0f,
                1f,
                0f,
                1f,
                1f,
                0f,
                1f,
            ),
        )
    val idx1 = appendU16s(bin, intArrayOf(0, 2, 1, 0, 3, 2))

    val imgAlbedo = appendBytes(bin, syntheticPng(256, 256, tag = 101))
    val imgNormal = appendBytes(bin, syntheticPng(256, 256, tag = 102))
    val imgMr = appendBytes(bin, syntheticPng(256, 256, tag = 103))

    val binBytes = bin.toByteArray()
    val json =
        """
        {
          "asset": {"version": "2.0"},
          "extensionsUsed": ["KHR_texture_transform"],
          "scene": 0,
          "scenes": [{"nodes": [0]}],
          "nodes": [{"name": "PbrCrate", "mesh": 0, "translation": [2.0, 1.0, -3.0]}],
          "meshes": [{
            "name": "CrateMesh",
            "primitives": [
              {"attributes": {"POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2}, "indices": 3, "material": 0},
              {"attributes": {"POSITION": 4, "NORMAL": 5, "TEXCOORD_0": 6}, "indices": 7, "material": 1}
            ]
          }],
          "materials": [
            {
              "name": "PaintedWood",
              "pbrMetallicRoughness": {
                "baseColorFactor": [0.9, 0.8, 0.7, 0.85],
                "baseColorTexture": {
                  "index": 0,
                  "extensions": {"KHR_texture_transform": {"offset": [0.1, 0.2], "rotation": 0.5, "scale": [2.0, 2.0]}}
                },
                "metallicFactor": 0.1,
                "roughnessFactor": 0.6,
                "metallicRoughnessTexture": {"index": 2}
              },
              "normalTexture": {"index": 1, "scale": 1.0},
              "alphaMode": "MASK",
              "alphaCutoff": 0.4,
              "doubleSided": true
            },
            {
              "name": "MetalTrim",
              "pbrMetallicRoughness": {
                "baseColorFactor": [0.5, 0.5, 0.55, 1.0],
                "metallicFactor": 0.9,
                "roughnessFactor": 0.25
              }
            }
          ],
          "textures": [{"source": 0}, {"source": 1}, {"source": 2}],
          "images": [
            {"name": "albedo", "bufferView": 8, "mimeType": "image/png"},
            {"name": "normal", "bufferView": 9, "mimeType": "image/png"},
            {"name": "mr", "bufferView": 10, "mimeType": "image/png"}
          ],
          "bufferViews": [
            {"buffer": 0, "byteOffset": ${p0.first}, "byteLength": ${p0.second}},
            {"buffer": 0, "byteOffset": ${n0.first}, "byteLength": ${n0.second}},
            {"buffer": 0, "byteOffset": ${uv0.first}, "byteLength": ${uv0.second}},
            {"buffer": 0, "byteOffset": ${idx0.first}, "byteLength": ${idx0.second}},
            {"buffer": 0, "byteOffset": ${p1.first}, "byteLength": ${p1.second}},
            {"buffer": 0, "byteOffset": ${n1.first}, "byteLength": ${n1.second}},
            {"buffer": 0, "byteOffset": ${uv1.first}, "byteLength": ${uv1.second}},
            {"buffer": 0, "byteOffset": ${idx1.first}, "byteLength": ${idx1.second}},
            {"buffer": 0, "byteOffset": ${imgAlbedo.first}, "byteLength": ${imgAlbedo.second}},
            {"buffer": 0, "byteOffset": ${imgNormal.first}, "byteLength": ${imgNormal.second}},
            {"buffer": 0, "byteOffset": ${imgMr.first}, "byteLength": ${imgMr.second}}
          ],
          "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3"},
            {"bufferView": 1, "componentType": 5126, "count": 4, "type": "VEC3"},
            {"bufferView": 2, "componentType": 5126, "count": 4, "type": "VEC2"},
            {"bufferView": 3, "componentType": 5123, "count": 6, "type": "SCALAR"},
            {"bufferView": 4, "componentType": 5126, "count": 4, "type": "VEC3"},
            {"bufferView": 5, "componentType": 5126, "count": 4, "type": "VEC3"},
            {"bufferView": 6, "componentType": 5126, "count": 4, "type": "VEC2"},
            {"bufferView": 7, "componentType": 5123, "count": 6, "type": "SCALAR"}
          ],
          "buffers": [{"byteLength": ${binBytes.size}}]
        }
        """.trimIndent()
    return packGlb(json, binBytes)
}

private fun buildRiggedGlbWithSixWeights(): ByteArray {
    val bin = ByteBuilder()
    val pos = appendFloats(bin, floatArrayOf(0f, 0f, 0f, 1f, 0f, 0f, 0f, 1f, 0f, 0f, 0f, 1f))
    val idx = appendU16s(bin, intArrayOf(0, 1, 2, 0, 2, 3))
    val j0 =
        appendU8s(
            bin,
            intArrayOf(
                0,
                1,
                2,
                3,
                0,
                1,
                2,
                3,
                0,
                1,
                2,
                3,
                0,
                1,
                2,
                3,
            ),
        )
    val w0 =
        appendFloats(
            bin,
            floatArrayOf(
                0.30f,
                0.25f,
                0.20f,
                0.15f,
                0.30f,
                0.25f,
                0.20f,
                0.15f,
                0.30f,
                0.25f,
                0.20f,
                0.15f,
                0.30f,
                0.25f,
                0.20f,
                0.15f,
            ),
        )
    val j1 =
        appendU8s(
            bin,
            intArrayOf(
                4,
                5,
                0,
                0,
                4,
                5,
                0,
                0,
                4,
                5,
                0,
                0,
                4,
                5,
                0,
                0,
            ),
        )
    val w1 =
        appendFloats(
            bin,
            floatArrayOf(
                0.06f,
                0.04f,
                0f,
                0f,
                0.06f,
                0.04f,
                0f,
                0f,
                0.06f,
                0.04f,
                0f,
                0f,
                0.06f,
                0.04f,
                0f,
                0f,
            ),
        )
    val ibms = FloatArray(6 * 16) { k -> if ((k % 16) % 5 == 0) 1f else 0f }
    val ibmBv = appendFloats(bin, ibms)
    val binBytes = bin.toByteArray()

    val json =
        """
        {
          "asset": {"version": "2.0"},
          "scene": 0,
          "scenes": [{"nodes": [0]}],
          "nodes": [
            {"name": "RiggedChar", "mesh": 0, "skin": 0},
            {"name": "mPelvis"}, {"name": "mTorso"}, {"name": "mChest"},
            {"name": "mNeck"}, {"name": "mHead"}, {"name": "mShoulderLeft"}
          ],
          "skins": [{"joints": [1, 2, 3, 4, 5, 6], "inverseBindMatrices": 6}],
          "meshes": [{
            "name": "RigMesh",
            "primitives": [{
              "attributes": {"POSITION": 0, "JOINTS_0": 2, "WEIGHTS_0": 3, "JOINTS_1": 4, "WEIGHTS_1": 5},
              "indices": 1
            }]
          }],
          "bufferViews": [
            {"buffer": 0, "byteOffset": ${pos.first}, "byteLength": ${pos.second}},
            {"buffer": 0, "byteOffset": ${idx.first}, "byteLength": ${idx.second}},
            {"buffer": 0, "byteOffset": ${j0.first}, "byteLength": ${j0.second}},
            {"buffer": 0, "byteOffset": ${w0.first}, "byteLength": ${w0.second}},
            {"buffer": 0, "byteOffset": ${j1.first}, "byteLength": ${j1.second}},
            {"buffer": 0, "byteOffset": ${w1.first}, "byteLength": ${w1.second}},
            {"buffer": 0, "byteOffset": ${ibmBv.first}, "byteLength": ${ibmBv.second}}
          ],
          "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3"},
            {"bufferView": 1, "componentType": 5123, "count": 6, "type": "SCALAR"},
            {"bufferView": 2, "componentType": 5121, "count": 4, "type": "VEC4"},
            {"bufferView": 3, "componentType": 5126, "count": 4, "type": "VEC4"},
            {"bufferView": 4, "componentType": 5121, "count": 4, "type": "VEC4"},
            {"bufferView": 5, "componentType": 5126, "count": 4, "type": "VEC4"},
            {"bufferView": 6, "componentType": 5126, "count": 6, "type": "MAT4"}
          ],
          "buffers": [{"byteLength": ${binBytes.size}}]
        }
        """.trimIndent()
    return packGlb(json, binBytes)
}

private fun buildManyMaterialsGlb(materialCount: Int): ByteArray {
    val bin = ByteBuilder()
    val pos = appendFloats(bin, floatArrayOf(0f, 0f, 0f, 1f, 0f, 0f, 0f, 1f, 0f, 0f, 0f, 1f))
    val idx = appendU16s(bin, intArrayOf(0, 1, 2, 0, 2, 3))
    val binBytes = bin.toByteArray()

    val primsJson =
        (0 until materialCount).joinToString(",") { m ->
            """{"attributes": {"POSITION": 0}, "indices": 1, "material": $m}"""
        }
    val matsJson =
        (0 until materialCount).joinToString(",") { m ->
            val r = (m + 1) / (materialCount + 1.0)
            """{"name": "Mat_$m", "pbrMetallicRoughness": {"baseColorFactor": [$r, 0.5, 0.5, 1.0]}}"""
        }
    val json =
        """
        {
          "asset": {"version": "2.0"},
          "scene": 0,
          "scenes": [{"nodes": [0]}],
          "nodes": [{"name": "MultiMatMesh", "mesh": 0}],
          "meshes": [{"name": "MultiMat", "primitives": [$primsJson]}],
          "materials": [$matsJson],
          "bufferViews": [
            {"buffer": 0, "byteOffset": ${pos.first}, "byteLength": ${pos.second}},
            {"buffer": 0, "byteOffset": ${idx.first}, "byteLength": ${idx.second}}
          ],
          "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3"},
            {"bufferView": 1, "componentType": 5123, "count": 6, "type": "SCALAR"}
          ],
          "buffers": [{"byteLength": ${binBytes.size}}]
        }
        """.trimIndent()
    return packGlb(json, binBytes)
}

private fun buildOversizedVertexFaceGlb(vertexCount: Int): ByteArray {
    val bin = ByteBuilder(vertexCount * 12 + 16)
    val pos = appendFloats(bin, FloatArray(vertexCount * 3) { 0.1f })
    val idx = appendU16s(bin, intArrayOf(0, 1, 2))
    val binBytes = bin.toByteArray()
    val json =
        """
        {
          "asset": {"version": "2.0"},
          "scene": 0,
          "scenes": [{"nodes": [0]}],
          "nodes": [{"name": "Huge", "mesh": 0}],
          "meshes": [{"name": "HugeMesh", "primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
          "bufferViews": [
            {"buffer": 0, "byteOffset": ${pos.first}, "byteLength": ${pos.second}},
            {"buffer": 0, "byteOffset": ${idx.first}, "byteLength": ${idx.second}}
          ],
          "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": $vertexCount, "type": "VEC3"},
            {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"}
          ],
          "buffers": [{"byteLength": ${binBytes.size}}]
        }
        """.trimIndent()
    return packGlb(json, binBytes)
}

private fun buildGlbWithPngDimensions(
    width: Int,
    height: Int,
): ByteArray {
    val bin = ByteBuilder()
    val img = appendBytes(bin, syntheticPng(width, height, tag = 777))
    val binBytes = bin.toByteArray()
    val json =
        """
        {
          "asset": {"version": "2.0"},
          "images": [{"name": "HugeTex", "bufferView": 0, "mimeType": "image/png"}],
          "bufferViews": [{"buffer": 0, "byteOffset": ${img.first}, "byteLength": ${img.second}}],
          "buffers": [{"byteLength": ${binBytes.size}}]
        }
        """.trimIndent()
    return packGlb(json, binBytes)
}

private fun buildMinimalGlbWithExtensions(
    extensionsUsed: List<String> = emptyList(),
    extensionsRequired: List<String> = emptyList(),
): ByteArray {
    val used = extensionsUsed.joinToString(",") { "\"$it\"" }
    val req = extensionsRequired.joinToString(",") { "\"$it\"" }
    val json = """{"asset":{"version":"2.0"},"extensionsUsed":[$used],"extensionsRequired":[$req]}"""
    return packGlb(json, ByteArray(0))
}

private fun buildMorphAndOptionalExtGlb(): ByteArray {
    val bin = ByteBuilder()
    val pos = appendFloats(bin, floatArrayOf(0f, 0f, 0f, 1f, 0f, 0f, 0f, 1f, 0f, 0f, 0f, 1f))
    val idx = appendU16s(bin, intArrayOf(0, 1, 2, 0, 2, 3))
    val binBytes = bin.toByteArray()
    val json =
        """
        {
          "asset": {"version": "2.0"},
          "extensionsUsed": ["KHR_materials_clearcoat"],
          "scene": 0,
          "scenes": [{"nodes": [0]}],
          "nodes": [{"name": "MorphObj", "mesh": 0}],
          "meshes": [{
            "name": "MorphMesh",
            "primitives": [{
              "attributes": {"POSITION": 0},
              "indices": 1,
              "targets": [{"POSITION": 0}]
            }]
          }],
          "bufferViews": [
            {"buffer": 0, "byteOffset": ${pos.first}, "byteLength": ${pos.second}},
            {"buffer": 0, "byteOffset": ${idx.first}, "byteLength": ${idx.second}}
          ],
          "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3"},
            {"bufferView": 1, "componentType": 5123, "count": 6, "type": "SCALAR"}
          ],
          "buffers": [{"byteLength": ${binBytes.size}}]
        }
        """.trimIndent()
    return packGlb(json, binBytes)
}

private fun buildScaledBoxGlb(extent: Float): ByteArray {
    val bin = ByteBuilder()
    val pos = appendFloats(bin, floatArrayOf(0f, 0f, 0f, extent, 0f, 0f, 0f, extent, 0f, 0f, 0f, extent))
    val idx = appendU16s(bin, intArrayOf(0, 1, 2, 0, 2, 3))
    val binBytes = bin.toByteArray()
    val json =
        """
        {
          "asset": {"version": "2.0"},
          "scene": 0,
          "scenes": [{"nodes": [0]}],
          "nodes": [{"name": "GiantObj", "mesh": 0}],
          "meshes": [{"name": "GiantMesh", "primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
          "bufferViews": [
            {"buffer": 0, "byteOffset": ${pos.first}, "byteLength": ${pos.second}},
            {"buffer": 0, "byteOffset": ${idx.first}, "byteLength": ${idx.second}}
          ],
          "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3"},
            {"bufferView": 1, "componentType": 5123, "count": 6, "type": "SCALAR"}
          ],
          "buffers": [{"byteLength": ${binBytes.size}}]
        }
        """.trimIndent()
    return packGlb(json, binBytes)
}

private fun buildDenseGridGlb(cellsPerSide: Int): ByteArray {
    val vertsPerSide = cellsPerSide + 1
    val posArr = FloatArray(vertsPerSide * vertsPerSide * 3)
    var p = 0
    for (z in 0 until vertsPerSide) {
        for (x in 0 until vertsPerSide) {
            posArr[p++] = x.toFloat() * 0.5f
            val dx = (x - cellsPerSide / 2.0f) / cellsPerSide
            val dz = (z - cellsPerSide / 2.0f) / cellsPerSide
            posArr[p++] = (dx * dx + dz * dz) * 2.0f
            posArr[p++] = z.toFloat() * 0.5f
        }
    }
    val idxList = mutableListOf<Int>()
    for (z in 0 until cellsPerSide) {
        for (x in 0 until cellsPerSide) {
            val i0 = z * vertsPerSide + x
            val i1 = i0 + 1
            val i2 = i0 + vertsPerSide
            val i3 = i2 + 1
            idxList += i0
            idxList += i1
            idxList += i3
            idxList += i0
            idxList += i3
            idxList += i2
        }
    }
    val bin = ByteBuilder()
    val pos = appendFloats(bin, posArr)
    val idx = appendU16s(bin, idxList.toIntArray())
    val binBytes = bin.toByteArray()
    val json =
        """
        {
          "asset": {"version": "2.0"},
          "scene": 0,
          "scenes": [{"nodes": [0]}],
          "nodes": [{"name": "GridNode", "mesh": 0}],
          "meshes": [{"name": "GridMesh", "primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
          "bufferViews": [
            {"buffer": 0, "byteOffset": ${pos.first}, "byteLength": ${pos.second}},
            {"buffer": 0, "byteOffset": ${idx.first}, "byteLength": ${idx.second}}
          ],
          "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": ${vertsPerSide * vertsPerSide}, "type": "VEC3"},
            {"bufferView": 1, "componentType": 5123, "count": ${idxList.size}, "type": "SCALAR"}
          ],
          "buffers": [{"byteLength": ${binBytes.size}}]
        }
        """.trimIndent()
    return packGlb(json, binBytes)
}

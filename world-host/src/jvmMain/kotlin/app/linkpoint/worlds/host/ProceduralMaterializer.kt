package app.linkpoint.worlds.host

import app.linkpoint.worlds.format.Json
import app.linkpoint.worlds.format.LlMeshEncoder
import app.linkpoint.worlds.format.LlMeshFaceData
import app.linkpoint.worlds.format.ProceduralSpec
import app.linkpoint.worlds.format.WorldObject
import app.linkpoint.worlds.format.ZlibDeflater
import java.io.ByteArrayOutputStream
import java.io.File
import java.util.Base64
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger
import java.util.zip.Deflater
import kotlin.math.max
import kotlin.math.min
import kotlin.math.sqrt

/** Raw deterministic terrain heightfield produced by `worlds-core` via `linkpoint-uniffi`. */
data class GeneratedHeightfield(
    val width: Int,
    val height: Int,
    val cellSize: Float,
    /** Little-endian IEEE-754 float32 row-major bytes (`terrain/heightmap.r32` layout). */
    val heightmapR32: ByteArray,
)

/** Raw deterministic PBR surface material produced by `worlds-core` via `linkpoint-uniffi`. */
data class GeneratedMaterial(
    val slot: String,
    val width: Int,
    val height: Int,
    val albedoRgba8: ByteArray,
    val roughnessR8: ByteArray,
    val normalRgb8: ByteArray,
)

/** Raw deterministic indexed triangle mesh produced by `worlds-core` via `linkpoint-uniffi`. */
data class GeneratedMesh(
    val id: String,
    val positions: FloatArray,
    val normals: FloatArray,
    val uvs: FloatArray,
    val indices: IntArray,
    val materialSlot: String?,
    val instanceCount: Long,
)

/** Complete generated world returned from `crates/linkpoint-uniffi`. */
data class GeneratedProceduralWorld(
    val contentHashHex: String,
    val terrainHeightmap: GeneratedHeightfield?,
    val architectureMeshes: List<GeneratedMesh>,
    val materials: List<GeneratedMaterial>,
    val totalVertices: Long,
    val totalInstances: Long,
)

/**
 * In-memory materialized outputs ready for `WorldHost` and `Explorer`:
 * - `terrainR32` (`terrain/heightmap.r32` layout)
 * - `sceneObjects` (`WorldObject` entries for each synthesized architecture mesh)
 * - `assetBlobs` (`assets/<uuid>` LLMesh + PBR material channel blobs)
 */
data class MaterializedProceduralWorld(
    val contentHashHex: String,
    val terrainR32: ByteArray?,
    val sceneObjects: List<WorldObject>,
    val assetBlobs: Map<String, ByteArray>,
    val materialAssetIds: Map<String, String>,
    val totalVertices: Long,
    val totalInstances: Long,
)

/** Bridge invoking `ProceduralEngine::generate` via `crates/linkpoint-uniffi`. */
fun interface ProceduralWorldBridge {
    fun generate(specJson: String): GeneratedProceduralWorld
}

/**
 * Default `ProceduralWorldBridge` backed by `crates/linkpoint-uniffi`:
 * 1. If UniFFI-generated Kotlin bindings (`uniffi.linkpoint_uniffi.Linkpoint_uniffiKt`) are on the
 *    JVM classpath, invokes `generateProceduralWorldJson` directly.
 * 2. Otherwise invokes the `linkpoint-procedural` binary built from `crates/linkpoint-uniffi`,
 *    keeping `world-host` and `explorer` zero-dependency on JVM while preserving `DECISIONS D11`
 *    single-implementation determinism in Rust `worlds-core`.
 */
object UniFfiProceduralBridge : ProceduralWorldBridge {
    override fun generate(specJson: String): GeneratedProceduralWorld {
        tryUniFfiDirect(specJson)?.let { return it }
        return invokeLinkpointProceduralBinary(specJson)
    }

    private fun tryUniFfiDirect(specJson: String): GeneratedProceduralWorld? {
        val ktClass = runCatching {
            Class.forName("uniffi.linkpoint_uniffi.Linkpoint_uniffiKt")
        }.getOrNull() ?: return null
        val method = runCatching {
            ktClass.getMethod("generateProceduralWorldJson", String::class.java)
        }.getOrNull() ?: return null
        val ffiWorld = method.invoke(null, specJson) ?: return null
        return reflectFfiGeneratedWorld(ffiWorld)
    }

    private fun reflectFfiGeneratedWorld(obj: Any): GeneratedProceduralWorld {
        fun prop(target: Any, getter: String): Any? = target.javaClass.getMethod(getter).invoke(target)
        val contentHashHex = prop(obj, "getContentHashHex") as String
        val rawTerrain = prop(obj, "getTerrainHeightmap")
        val terrain = rawTerrain?.let { hf ->
            GeneratedHeightfield(
                width = (prop(hf, "getWidth") as Number).toInt(),
                height = (prop(hf, "getHeight") as Number).toInt(),
                cellSize = (prop(hf, "getCellSize") as Number).toFloat(),
                heightmapR32 = prop(hf, "getHeightmapR32") as ByteArray,
            )
        }
        @Suppress("UNCHECKED_CAST")
        val rawMeshes = prop(obj, "getArchitectureMeshes") as List<Any>
        val meshes = rawMeshes.map { m ->
            @Suppress("UNCHECKED_CAST")
            val pos = (prop(m, "getPositions") as List<Number>).map { it.toFloat() }.toFloatArray()
            @Suppress("UNCHECKED_CAST")
            val nrm = (prop(m, "getNormals") as List<Number>).map { it.toFloat() }.toFloatArray()
            @Suppress("UNCHECKED_CAST")
            val uvs = (prop(m, "getUvs") as List<Number>).map { it.toFloat() }.toFloatArray()
            @Suppress("UNCHECKED_CAST")
            val idx = (prop(m, "getIndices") as List<Number>).map { it.toInt() }.toIntArray()
            GeneratedMesh(
                id = prop(m, "getId") as String,
                positions = pos,
                normals = nrm,
                uvs = uvs,
                indices = idx,
                materialSlot = prop(m, "getMaterialSlot") as String?,
                instanceCount = (prop(m, "getInstanceCount") as Number).toLong(),
            )
        }
        @Suppress("UNCHECKED_CAST")
        val rawMats = prop(obj, "getMaterials") as List<Any>
        val materials = rawMats.map { mat ->
            GeneratedMaterial(
                slot = prop(mat, "getSlot") as String,
                width = (prop(mat, "getWidth") as Number).toInt(),
                height = (prop(mat, "getHeight") as Number).toInt(),
                albedoRgba8 = prop(mat, "getAlbedoRgba8") as ByteArray,
                roughnessR8 = prop(mat, "getRoughnessR8") as ByteArray,
                normalRgb8 = prop(mat, "getNormalRgb8") as ByteArray,
            )
        }
        return GeneratedProceduralWorld(
            contentHashHex = contentHashHex,
            terrainHeightmap = terrain,
            architectureMeshes = meshes,
            materials = materials,
            totalVertices = (prop(obj, "getTotalVertices") as Number).toLong(),
            totalInstances = (prop(obj, "getTotalInstances") as Number).toLong(),
        )
    }

    private fun invokeLinkpointProceduralBinary(specJson: String): GeneratedProceduralWorld {
        val command = resolveCommand()
        val process = ProcessBuilder(command).start()
        process.outputStream.use { os ->
            os.write(specJson.toByteArray(Charsets.UTF_8))
            os.flush()
        }
        val stdout = process.inputStream.use { it.readBytes().toString(Charsets.UTF_8) }
        val stderr = process.errorStream.use { it.readBytes().toString(Charsets.UTF_8) }
        val exitCode = process.waitFor()
        if (exitCode != 0) {
            throw IllegalArgumentException(
                "ProceduralEngine::generate failed (exit $exitCode): ${stderr.trim().ifEmpty { stdout.trim() }}",
            )
        }
        return parseCliOutput(stdout)
    }

    private fun resolveCommand(): List<String> {
        val explicit = System.getenv("LINKPOINT_PROCEDURAL_BIN")?.takeIf { it.isNotBlank() }
        if (explicit != null) {
            val file = File(explicit)
            require(file.isFile && file.canExecute()) {
                "LINKPOINT_PROCEDURAL_BIN='$explicit' is not an executable file"
            }
            return listOf(file.absolutePath)
        }
        val exeSuffix = if (System.getProperty("os.name").orEmpty().lowercase().contains("win")) ".exe" else ""
        val cwd = File(System.getProperty("user.dir")).canonicalFile
        val searchRoots = buildList {
            var cur: File? = cwd
            repeat(4) {
                val dir = cur ?: return@repeat
                add(dir)
                cur = dir.parentFile
            }
        }
        for (root in searchRoots) {
            for (profile in listOf("release", "debug")) {
                val candidate = File(root, "target/$profile/linkpoint-procedural$exeSuffix")
                if (candidate.isFile && candidate.canExecute()) {
                    return listOf(candidate.absolutePath)
                }
            }
        }
        return listOf("cargo", "run", "--quiet", "-p", "linkpoint-uniffi", "--bin", "linkpoint-procedural")
    }

    private fun parseCliOutput(jsonText: String): GeneratedProceduralWorld {
        val root = Json.parse(jsonText) as? Json.Obj
            ?: throw IllegalStateException("linkpoint-procedural returned non-object JSON")
        val b64 = Base64.getDecoder()
        val contentHashHex = root.str("contentHashHex")
            ?: throw IllegalStateException("linkpoint-procedural output missing contentHashHex")
        val terrain = root.obj("terrainHeightmap")?.let { hf ->
            GeneratedHeightfield(
                width = hf.num("width")?.toInt() ?: 0,
                height = hf.num("height")?.toInt() ?: 0,
                cellSize = hf.num("cellSize")?.toFloat() ?: 4.0f,
                heightmapR32 = b64.decode(hf.str("heightmapR32Base64") ?: ""),
            )
        }
        val meshes = root.arr("architectureMeshes").map { item ->
            val obj = item as Json.Obj
            GeneratedMesh(
                id = obj.str("id") ?: "",
                positions = obj.arr("positions").map { (it as Json.Num).value.toFloat() }.toFloatArray(),
                normals = obj.arr("normals").map { (it as Json.Num).value.toFloat() }.toFloatArray(),
                uvs = obj.arr("uvs").map { (it as Json.Num).value.toFloat() }.toFloatArray(),
                indices = obj.arr("indices").map { (it as Json.Num).value.toInt() }.toIntArray(),
                materialSlot = obj.str("materialSlot"),
                instanceCount = obj.num("instanceCount")?.toLong() ?: 0L,
            )
        }
        val materials = root.arr("materials").map { item ->
            val obj = item as Json.Obj
            GeneratedMaterial(
                slot = obj.str("slot") ?: "",
                width = obj.num("width")?.toInt() ?: 0,
                height = obj.num("height")?.toInt() ?: 0,
                albedoRgba8 = b64.decode(obj.str("albedoRgba8Base64") ?: ""),
                roughnessR8 = b64.decode(obj.str("roughnessR8Base64") ?: ""),
                normalRgb8 = b64.decode(obj.str("normalRgb8Base64") ?: ""),
            )
        }
        return GeneratedProceduralWorld(
            contentHashHex = contentHashHex,
            terrainHeightmap = terrain,
            architectureMeshes = meshes,
            materials = materials,
            totalVertices = root.num("totalVertices")?.toLong() ?: 0L,
            totalInstances = root.num("totalInstances")?.toLong() ?: 0L,
        )
    }
}

/**
 * Converts `GeneratedProceduralWorld` outputs into `WorldHost` terrain (`terrain/heightmap.r32`
 * layout), scene objects (`WorldObject` + LLMesh blobs), and PBR material asset blobs in memory,
 * cached by `GeneratedWorld::content_hash_hex`.
 */
object ProceduralMaterializer {
    private val cacheByContentHash = ConcurrentHashMap<String, MaterializedProceduralWorld>()
    private val hashBySpecJson = ConcurrentHashMap<String, String>()
    private val bridgeInvocations = AtomicInteger(0)

    private val jvmDeflater = ZlibDeflater { input ->
        val deflater = Deflater(Deflater.DEFAULT_COMPRESSION)
        try {
            deflater.setInput(input)
            deflater.finish()
            val out = ByteArrayOutputStream(input.size)
            val buf = ByteArray(4096)
            while (!deflater.finished()) {
                val n = deflater.deflate(buf)
                if (n > 0) out.write(buf, 0, n)
            }
            out.toByteArray()
        } finally {
            deflater.end()
        }
    }

    /** Total number of uncached `ProceduralWorldBridge.generate` calls (observable for tests). */
    fun generationCallCount(): Int = bridgeInvocations.get()

    /** Looks up a cached materialized world by its BLAKE3 `content_hash_hex`. */
    fun cachedByHash(contentHashHex: String): MaterializedProceduralWorld? =
        cacheByContentHash[contentHashHex]

    /** Clears in-memory procedural caches (intended for tests). */
    fun clearCache() {
        cacheByContentHash.clear()
        hashBySpecJson.clear()
        bridgeInvocations.set(0)
    }

    /**
     * Materializes [spec] via [bridge], reusing the BLAKE3-keyed cache on repeated loads.
     */
    fun materialize(
        spec: ProceduralSpec,
        bridge: ProceduralWorldBridge = UniFfiProceduralBridge,
    ): MaterializedProceduralWorld {
        val canonicalJson = spec.toJson().render()
        hashBySpecJson[canonicalJson]?.let { cachedHash ->
            cacheByContentHash[cachedHash]?.let { return it }
        }

        bridgeInvocations.incrementAndGet()
        val generated = bridge.generate(canonicalJson)
        cacheByContentHash[generated.contentHashHex]?.let { existing ->
            hashBySpecJson[canonicalJson] = generated.contentHashHex
            return existing
        }

        val materialized = buildMaterializedWorld(generated)
        cacheByContentHash[generated.contentHashHex] = materialized
        hashBySpecJson[canonicalJson] = generated.contentHashHex
        return materialized
    }

    private fun buildMaterializedWorld(generated: GeneratedProceduralWorld): MaterializedProceduralWorld {
        val hash = generated.contentHashHex
        val assetBlobs = LinkedHashMap<String, ByteArray>()
        val materialAssetIds = LinkedHashMap<String, String>()

        for (mat in generated.materials) {
            val albedoId = deterministicUuid("procedural:material:$hash:${mat.slot}:albedo")
            val roughnessId = deterministicUuid("procedural:material:$hash:${mat.slot}:roughness")
            val normalId = deterministicUuid("procedural:material:$hash:${mat.slot}:normal")
            assetBlobs["assets/$albedoId"] = mat.albedoRgba8
            assetBlobs["assets/$roughnessId"] = mat.roughnessR8
            assetBlobs["assets/$normalId"] = mat.normalRgb8
            materialAssetIds[mat.slot] = albedoId
        }

        val defaultTe = Base64.getEncoder().encodeToString(ObjectUpdateEncoder.DEFAULT_TEXTURE_ENTRY)
        val sceneObjects = ArrayList<WorldObject>(generated.architectureMeshes.size)

        for (mesh in generated.architectureMeshes) {
            if (mesh.positions.size < 9 || mesh.indices.size < 3) continue
            val vertexCount = mesh.positions.size / 3

            // Procedural architecture uses (x, y=up, z=groundY); map to classic Z-up (x, z, y).
            var minX = Float.POSITIVE_INFINITY
            var minY = Float.POSITIVE_INFINITY
            var minZ = Float.POSITIVE_INFINITY
            var maxX = Float.NEGATIVE_INFINITY
            var maxY = Float.NEGATIVE_INFINITY
            var maxZ = Float.NEGATIVE_INFINITY
            for (v in 0 until vertexCount) {
                val x = mesh.positions[v * 3]
                val y = mesh.positions[v * 3 + 2]
                val z = mesh.positions[v * 3 + 1]
                minX = min(minX, x); maxX = max(maxX, x)
                minY = min(minY, y); maxY = max(maxY, y)
                minZ = min(minZ, z); maxZ = max(maxZ, z)
            }

            val cx = (minX + maxX) * 0.5f
            val cy = (minY + maxY) * 0.5f
            val cz = (minZ + maxZ) * 0.5f
            val sx = max(0.01f, maxX - minX)
            val sy = max(0.01f, maxY - minY)
            val sz = max(0.01f, maxZ - minZ)

            val normPos = FloatArray(vertexCount * 3)
            val normNrm = FloatArray(vertexCount * 3)
            val normUv = FloatArray(vertexCount * 2)
            for (v in 0 until vertexCount) {
                val px = mesh.positions[v * 3]
                val py = mesh.positions[v * 3 + 2]
                val pz = mesh.positions[v * 3 + 1]
                normPos[v * 3] = ((px - cx) / sx).coerceIn(-0.5f, 0.5f)
                normPos[v * 3 + 1] = ((py - cy) / sy).coerceIn(-0.5f, 0.5f)
                normPos[v * 3 + 2] = ((pz - cz) / sz).coerceIn(-0.5f, 0.5f)

                val nx = if (v * 3 + 2 < mesh.normals.size) mesh.normals[v * 3] else 0f
                val ny = if (v * 3 + 2 < mesh.normals.size) mesh.normals[v * 3 + 2] else 0f
                val nz = if (v * 3 + 2 < mesh.normals.size) mesh.normals[v * 3 + 1] else 1f
                val nLen = sqrt(nx * nx + ny * ny + nz * nz)
                if (nLen > 1e-6f) {
                    normNrm[v * 3] = nx / nLen
                    normNrm[v * 3 + 1] = ny / nLen
                    normNrm[v * 3 + 2] = nz / nLen
                } else {
                    normNrm[v * 3 + 2] = 1f
                }

                if (v * 2 + 1 < mesh.uvs.size) {
                    normUv[v * 2] = mesh.uvs[v * 2]
                    normUv[v * 2 + 1] = 1.0f - mesh.uvs[v * 2 + 1]
                }
            }

            val face = LlMeshFaceData(
                positions = normPos,
                normals = normNrm,
                texCoords = normUv,
                indices = mesh.indices,
            )
            val llMeshBytes = LlMeshEncoder.encode(listOf(face), deflater = jvmDeflater)
            val meshAssetId = deterministicUuid("procedural:mesh:$hash:${mesh.id}")
            assetBlobs["assets/$meshAssetId"] = llMeshBytes

            val linkedMaterialId = mesh.materialSlot?.let { materialAssetIds[it] }
            val objectId = deterministicUuid("procedural:object:$hash:${mesh.id}")
            sceneObjects += WorldObject(
                id = objectId,
                name = mesh.id,
                position = listOf(cx.toDouble(), cy.toDouble(), cz.toDouble()),
                scale = listOf(sx.toDouble(), sy.toDouble(), sz.toDouble()),
                profileCurve = 0,
                sculptTexture = meshAssetId,
                sculptType = 5,
                textureEntry = defaultTe,
                assetRefs = listOfNotNull(meshAssetId, linkedMaterialId),
            )
        }

        return MaterializedProceduralWorld(
            contentHashHex = hash,
            terrainR32 = generated.terrainHeightmap?.heightmapR32,
            sceneObjects = sceneObjects,
            assetBlobs = assetBlobs,
            materialAssetIds = materialAssetIds,
            totalVertices = generated.totalVertices,
            totalInstances = generated.totalInstances,
        )
    }

    private fun deterministicUuid(key: String): String =
        UUID.nameUUIDFromBytes(key.toByteArray(Charsets.UTF_8)).toString()
}

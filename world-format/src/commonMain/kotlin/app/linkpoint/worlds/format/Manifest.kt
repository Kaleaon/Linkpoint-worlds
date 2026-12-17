package app.linkpoint.worlds.format

/** The two world kinds from docs/WORLD-FORMAT.md. */
enum class WorldKind { CLASSIC, MANIFOLD }

enum class ManifoldShape { SPHERE, RING, FLAT }

/**
 * Content maturity rating for worlds, matching Second Life / federated directory conventions.
 * Ordered from least restrictive (G) to most restrictive (A) so ceiling comparisons use ordinal.
 */
enum class MaturityRating(val label: String) {
    G("General"),
    M("Moderate"),
    A("Adult");

    companion object {
        fun parseOrNull(raw: String?): MaturityRating? = when (raw?.trim()?.uppercase()) {
            "G" -> G
            "M" -> M
            "A" -> A
            else -> null
        }
    }
}

data class Author(val name: String = "", val key: String = "")

data class Spawn(val position: List<Double>, val lookAt: List<Double>)

data class ClassicSpec(
    val regionSize: List<Int> = listOf(256, 256),
    val waterHeight: Double = 20.0,
    /** EEP preset name or asset id; empty = viewer default. */
    val environment: String = "",
    /** Live-grid pointer: a classic world may be only this. */
    val remoteGrid: String = "",
)

data class ManifoldSpec(
    val shape: ManifoldShape = ManifoldShape.SPHERE,
    /** u64 seed, stored as a decimal string so JSON doubles cannot round it. */
    val seed: String = "0",
    val genVersion: Int = 1,
    val radius: Double = 64.0,
    val ownerKey: String = "",
)

/**
 * Parses an optional JSON "maturity" field into (parsedRating, invalidRawValue).
 * Missing/null/blank -> (null, null); valid G/M/A -> (rating, null);
 * anything else -> (null, rawString) so WorldValidator can emit an error.
 */
internal fun parseMaturityField(value: Json?): Pair<MaturityRating?, String?> = when (value) {
    null, Json.Null -> null to null
    is Json.Str -> {
        val trimmed = value.value.trim()
        if (trimmed.isEmpty()) null to null
        else {
            val parsed = MaturityRating.parseOrNull(trimmed)
            if (parsed != null) parsed to null else null to trimmed
        }
    }
    else -> null to value.render()
}

/**
 * world.json. Unknown fields are ignored on read (forward compatibility);
 * `format` bumps only on breaking change.
 */
data class WorldManifest(
    val format: Int = 1,
    val id: String,
    val kind: WorldKind,
    val title: String,
    val description: String = "",
    val tags: List<String> = emptyList(),
    val author: Author = Author(),
    val license: String = "",
    val maturity: MaturityRating? = null,
    val contentWarnings: List<String> = emptyList(),
    /** Captures an unrecognized maturity value from JSON so WorldValidator can report an error. */
    val rawMaturity: String? = null,
    val spawn: Spawn = Spawn(listOf(128.0, 128.0, 25.0), listOf(129.0, 128.0, 25.0)),
    val classic: ClassicSpec? = null,
    val manifold: ManifoldSpec? = null,
    /** Asset ids intentionally not inside the package (resolved by host/grid). */
    val externalAssets: List<String> = emptyList(),
    /** Original OpenSim asset filename suffixes keyed by asset id (e.g. "texture.jp2"). */
    val assetTypes: Map<String, String> = emptyMap(),
) {
    fun toJson(): Json.Obj = jsonObj(
        "format" to format.json(),
        "id" to id.json(),
        "kind" to kind.name.lowercase().json(),
        "title" to title.json(),
        "description" to description.takeIf { it.isNotEmpty() }.json(),
        "tags" to tags.takeIf { it.isNotEmpty() }?.jsonArr(),
        "author" to jsonObj(
            "name" to author.name.takeIf { it.isNotEmpty() }.json(),
            "key" to author.key.takeIf { it.isNotEmpty() }.json(),
        ).takeIf { it.fields.isNotEmpty() },
        "license" to license.takeIf { it.isNotEmpty() }.json(),
        "maturity" to (maturity?.name ?: rawMaturity).json(),
        "contentWarnings" to contentWarnings.takeIf { it.isNotEmpty() }?.jsonArr(),
        "spawn" to jsonObj(
            "position" to spawn.position.jsonVec(),
            "lookAt" to spawn.lookAt.jsonVec(),
        ),
        "classic" to classic?.let {
            jsonObj(
                "regionSize" to Json.Arr(it.regionSize.map { n -> n.json() }),
                "waterHeight" to it.waterHeight.json(),
                "environment" to it.environment.takeIf { e -> e.isNotEmpty() }.json(),
                "remoteGrid" to it.remoteGrid.takeIf { e -> e.isNotEmpty() }.json(),
            )
        },
        "manifold" to manifold?.let {
            jsonObj(
                "shape" to it.shape.name.lowercase().json(),
                "seed" to it.seed.json(),
                "genVersion" to it.genVersion.json(),
                "radius" to it.radius.json(),
                "ownerKey" to it.ownerKey.takeIf { e -> e.isNotEmpty() }.json(),
            )
        },
        "externalAssets" to externalAssets.takeIf { it.isNotEmpty() }?.jsonArr(),
        "assetTypes" to assetTypes.takeIf { it.isNotEmpty() }?.let { map ->
            val sorted = LinkedHashMap<String, Json>()
            for (k in map.keys.sorted()) sorted[k] = Json.Str(map.getValue(k))
            Json.Obj(sorted)
        },
    )

    companion object {
        fun fromJson(root: Json): WorldManifest {
            val o = root as? Json.Obj ?: throw IllegalArgumentException("world.json root must be an object")
            val kind = when (o.str("kind")?.lowercase()) {
                "classic" -> WorldKind.CLASSIC
                "manifold" -> WorldKind.MANIFOLD
                else -> throw IllegalArgumentException("world.json kind must be classic|manifold, was '${o.str("kind")}'")
            }
            val spawnObj = when (val rawSpawn = o["spawn"]) {
                null -> null
                is Json.Obj -> rawSpawn
                else -> throw IllegalArgumentException("world.json spawn must be an object, was $rawSpawn")
            }
            val classicObj = o.obj("classic")
            val manifoldObj = o.obj("manifold")
            val (maturity, rawMaturity) = parseMaturityField(o["maturity"])
            return WorldManifest(
                format = o.num("format")?.toInt() ?: 1,
                id = o.str("id") ?: "",
                kind = kind,
                title = o.str("title") ?: "",
                description = o.str("description") ?: "",
                tags = o.strList("tags"),
                author = Author(o.obj("author")?.str("name") ?: "", o.obj("author")?.str("key") ?: ""),
                license = o.str("license") ?: "",
                maturity = maturity,
                contentWarnings = o.arr("contentWarnings").mapNotNull { (it as? Json.Str)?.value },
                rawMaturity = rawMaturity,
                spawn = Spawn(
                    spawnObj.strictVec("world.json spawn", "position", listOf(128.0, 128.0, 25.0)),
                    spawnObj.strictVec("world.json spawn", "lookAt", listOf(129.0, 128.0, 25.0)),
                ),
                classic = classicObj?.let {
                    val size = it.arr("regionSize").mapNotNull { n -> (n as? Json.Num)?.value?.toInt() }
                    ClassicSpec(
                        regionSize = if (size.size == 2) size else listOf(256, 256),
                        waterHeight = it.num("waterHeight") ?: 20.0,
                        environment = it.str("environment") ?: "",
                        remoteGrid = it.str("remoteGrid") ?: "",
                    )
                },
                manifold = manifoldObj?.let {
                    val shape = when (val rawShape = it["shape"]) {
                        null -> ManifoldShape.SPHERE
                        is Json.Str -> when (rawShape.value.lowercase()) {
                            "sphere" -> ManifoldShape.SPHERE
                            "ring" -> ManifoldShape.RING
                            "flat" -> ManifoldShape.FLAT
                            else -> throw IllegalArgumentException(
                                "world.json manifold.shape must be sphere|ring|flat, was '${rawShape.value}'"
                            )
                        }
                        else -> throw IllegalArgumentException(
                            "world.json manifold.shape must be sphere|ring|flat, was $rawShape"
                        )
                    }
                    ManifoldSpec(
                        shape = shape,
                        // Accept a numeric seed from hand-written manifests too.
                        seed = it.str("seed") ?: it.num("seed")?.toLong()?.toString() ?: "0",
                        genVersion = it.num("genVersion")?.toInt() ?: 1,
                        radius = it.num("radius") ?: 64.0,
                        ownerKey = it.str("ownerKey") ?: "",
                    )
                },
                externalAssets = o.strList("externalAssets"),
                assetTypes = o.obj("assetTypes")?.fields?.mapNotNull { (k, v) ->
                    (v as? Json.Str)?.value?.let { k to it }
                }?.toMap() ?: emptyMap(),
            )
        }
    }
}

/** Per-face 0x4175 runtime material override (KHR_texture_transform, factor, or texture override). */
data class MaterialOverride(
    val face: Int,
    val gltfOverride: Json.Obj,
) {
    fun toJson(): Json.Obj = jsonObj(
        "face" to face.json(),
        "gltfOverride" to gltfOverride,
    )

    companion object {
        fun fromJson(o: Json.Obj): MaterialOverride = MaterialOverride(
            face = o.num("face")?.toInt() ?: 0,
            gltfOverride = o.obj("gltfOverride") ?: Json.Obj(LinkedHashMap()),
        )
    }
}

/** One placed object/part in a classic scene graph (Z-up meters). */
data class WorldObject(
    val id: String,
    val name: String,
    val position: List<Double>,
    val rotation: List<Double> = listOf(0.0, 0.0, 0.0, 1.0), // xyzw
    val scale: List<Double> = listOf(1.0, 1.0, 1.0),
    val linkNum: Int = 0,
    val parentId: String = "",
    val profileCurve: Int = 1,
    val pathCurve: Int = 16,
    val pathBegin: Int = 0,
    val pathEnd: Int = 0,
    val pathScale: List<Int> = listOf(100, 100),
    val pathShear: List<Int> = listOf(0, 0),
    val pathTwist: Int = 0,
    val pathTwistBegin: Int = 0,
    val pathTaper: List<Int> = listOf(0, 0),
    val pathRevolutions: Int = 0,
    val pathRadiusOffset: Int = 0,
    val pathSkew: Int = 0,
    val profileBegin: Int = 0,
    val profileEnd: Int = 0,
    val profileHollow: Int = 0,
    val hollowShape: String = "Same",
    val pCode: Int = 9,
    val flags: String = "",
    /** Face count when known (validator enforces the viewer's 45-face cap). */
    val faces: Int? = null,
    /** Material count when known (glTF import); viewer cap is 8 per part. */
    val materials: Int? = null,
    /** Largest vertex count of any face when known; cap 65,534. */
    val maxVerticesPerFace: Int? = null,
    /** Largest skeletal joint-weight count on any vertex when known; cap 4. */
    val maxJointWeightsPerVertex: Int? = null,
    val sculptTexture: String = "",
    val sculptType: Int = 0,
    /** Base64 TextureEntry / ExtraParams / ParticleSystem, preserved verbatim. */
    val textureEntry: String = "",
    val extraParams: String = "",
    val particleSystem: String = "",
    val text: String = "",
    val soundId: String = "",
    val assetRefs: List<String> = emptyList(),
    /** Optional 0x4175 per-face glTF material overrides (e.g. KHR_texture_transform). */
    val materialOverrides: List<MaterialOverride> = emptyList(),
) {
    fun toJson(): Json.Obj = jsonObj(
        "id" to id.json(),
        "name" to name.json(),
        "position" to position.jsonVec(),
        "rotation" to rotation.jsonVec(),
        "scale" to scale.jsonVec(),
        "linkNum" to linkNum.json(),
        "parentId" to parentId.takeIf { it.isNotEmpty() }.json(),
        "profileCurve" to profileCurve.json(),
        "pathCurve" to pathCurve.json(),
        "pathBegin" to pathBegin.takeIf { it != 0 }?.json(),
        "pathEnd" to pathEnd.takeIf { it != 0 }?.json(),
        "pathScale" to pathScale.takeIf { it != listOf(100, 100) }?.let { Json.Arr(it.map { n -> n.json() }) },
        "pathShear" to pathShear.takeIf { it != listOf(0, 0) }?.let { Json.Arr(it.map { n -> n.json() }) },
        "pathTwist" to pathTwist.takeIf { it != 0 }?.json(),
        "pathTwistBegin" to pathTwistBegin.takeIf { it != 0 }?.json(),
        "pathTaper" to pathTaper.takeIf { it != listOf(0, 0) }?.let { Json.Arr(it.map { n -> n.json() }) },
        "pathRevolutions" to pathRevolutions.takeIf { it != 0 }?.json(),
        "pathRadiusOffset" to pathRadiusOffset.takeIf { it != 0 }?.json(),
        "pathSkew" to pathSkew.takeIf { it != 0 }?.json(),
        "profileBegin" to profileBegin.takeIf { it != 0 }?.json(),
        "profileEnd" to profileEnd.takeIf { it != 0 }?.json(),
        "profileHollow" to profileHollow.takeIf { it != 0 }?.json(),
        "hollowShape" to hollowShape.takeIf { it.isNotEmpty() && it != "Same" }.json(),
        "pCode" to pCode.takeIf { it != 9 }?.json(),
        "flags" to flags.takeIf { it.isNotEmpty() }.json(),
        "faces" to faces?.json(),
        "materials" to materials?.json(),
        "maxVerticesPerFace" to maxVerticesPerFace?.json(),
        "maxJointWeightsPerVertex" to maxJointWeightsPerVertex?.json(),
        "sculptTexture" to sculptTexture.takeIf { it.isNotEmpty() }.json(),
        "sculptType" to sculptType.takeIf { it != 0 }?.json(),
        "textureEntry" to textureEntry.takeIf { it.isNotEmpty() }.json(),
        "extraParams" to extraParams.takeIf { it.isNotEmpty() }.json(),
        "particleSystem" to particleSystem.takeIf { it.isNotEmpty() }.json(),
        "text" to text.takeIf { it.isNotEmpty() }.json(),
        "soundId" to soundId.takeIf { it.isNotEmpty() }.json(),
        "assetRefs" to assetRefs.takeIf { it.isNotEmpty() }?.jsonArr(),
        "materialOverrides" to materialOverrides.takeIf { it.isNotEmpty() }?.let { Json.Arr(it.map { mo -> mo.toJson() }) },
    )

    companion object {
        internal fun extractFieldAssetRefs(sculptTexture: String, soundId: String): List<String> =
            listOf(sculptTexture, soundId).filter { it.isNotEmpty() && it != WorldValidator.ZERO_UUID }

        fun fromJson(o: Json.Obj): WorldObject {
            return WorldObject(
                id = o.str("id") ?: "",
                name = o.str("name") ?: "",
                position = o.vec("position", listOf(0.0, 0.0, 0.0)),
                rotation = o.vec("rotation", listOf(0.0, 0.0, 0.0, 1.0)),
                scale = o.vec("scale", listOf(1.0, 1.0, 1.0)),
                linkNum = o.num("linkNum")?.toInt() ?: 0,
                parentId = o.str("parentId") ?: "",
                profileCurve = o.num("profileCurve")?.toInt() ?: 1,
                pathCurve = o.num("pathCurve")?.toInt() ?: 16,
                pathBegin = o.num("pathBegin")?.toInt() ?: 0,
                pathEnd = o.num("pathEnd")?.toInt() ?: 0,
                pathScale = o.intVec("pathScale", listOf(100, 100)),
                pathShear = o.intVec("pathShear", listOf(0, 0)),
                pathTwist = o.num("pathTwist")?.toInt() ?: 0,
                pathTwistBegin = o.num("pathTwistBegin")?.toInt() ?: 0,
                pathTaper = o.intVec("pathTaper", listOf(0, 0)),
                pathRevolutions = o.num("pathRevolutions")?.toInt() ?: 0,
                pathRadiusOffset = o.num("pathRadiusOffset")?.toInt() ?: 0,
                pathSkew = o.num("pathSkew")?.toInt() ?: 0,
                profileBegin = o.num("profileBegin")?.toInt() ?: 0,
                profileEnd = o.num("profileEnd")?.toInt() ?: 0,
                profileHollow = o.num("profileHollow")?.toInt() ?: 0,
                hollowShape = o.str("hollowShape")?.ifEmpty { "Same" } ?: "Same",
                pCode = o.num("pCode")?.toInt() ?: 9,
                flags = o.str("flags") ?: "",
                faces = o.num("faces")?.toInt(),
                materials = o.num("materials")?.toInt(),
                maxVerticesPerFace = o.num("maxVerticesPerFace")?.toInt(),
                maxJointWeightsPerVertex = o.num("maxJointWeightsPerVertex")?.toInt(),
                sculptTexture = o.str("sculptTexture") ?: "",
                sculptType = o.num("sculptType")?.toInt() ?: 0,
                textureEntry = o.str("textureEntry") ?: "",
                extraParams = o.str("extraParams") ?: "",
                particleSystem = o.str("particleSystem") ?: "",
                text = o.str("text") ?: "",
                soundId = o.str("soundId") ?: "",
                assetRefs = o.strList("assetRefs"),
                materialOverrides = o.arr("materialOverrides").mapNotNull { (it as? Json.Obj)?.let(MaterialOverride::fromJson) },
            )
        }
    }
}

/** scene.json: classic object graph, or manifold CRDT snapshot reference. */
data class WorldScene(
    val objects: List<WorldObject> = emptyList(),
    val parcels: List<Parcel> = emptyList(),
) {
    fun toJson(): Json.Obj = jsonObj(
        "objects" to Json.Arr(objects.map { it.toJson() }),
        "parcels" to parcels.takeIf { it.isNotEmpty() }?.let { Json.Arr(it.map { p -> p.toJson() }) },
    )

    companion object {
        fun fromJson(root: Json): WorldScene {
            val o = root as? Json.Obj ?: return WorldScene()
            return WorldScene(
                objects = o.arr("objects").mapNotNull { (it as? Json.Obj)?.let(WorldObject::fromJson) },
                parcels = o.arr("parcels").mapNotNull { (it as? Json.Obj)?.let(Parcel::fromJson) },
            )
        }
    }
}

data class Parcel(val id: String, val name: String, val description: String = "") {
    fun toJson(): Json.Obj = jsonObj(
        "id" to id.json(), "name" to name.json(),
        "description" to description.takeIf { it.isNotEmpty() }.json(),
    )
    companion object {
        fun fromJson(o: Json.Obj) = Parcel(o.str("id") ?: "", o.str("name") ?: "", o.str("description") ?: "")
    }
}

private fun Json.Obj?.strictVec(fieldPrefix: String, key: String, fallback: List<Double>): List<Double> {
    if (this == null) return fallback
    val raw = this[key] ?: return fallback
    val arr = raw as? Json.Arr
        ?: throw IllegalArgumentException("$fieldPrefix.$key must be a ${fallback.size}-number array, was $raw")
    if (arr.items.size != fallback.size || arr.items.any { it !is Json.Num || !it.value.isFinite() }) {
        throw IllegalArgumentException("$fieldPrefix.$key must be a ${fallback.size}-number array, was $raw")
    }
    return arr.items.map { (it as Json.Num).value }
}

private fun Json.Obj.vec(key: String, fallback: List<Double>): List<Double> {
    val nums = arr(key).mapNotNull { (it as? Json.Num)?.value }
    return if (nums.size == fallback.size) nums else fallback
}

private fun Json.Obj.intVec(key: String, fallback: List<Int>): List<Int> {
    val nums = arr(key).mapNotNull { (it as? Json.Num)?.value?.toInt() }
    return if (nums.size == fallback.size) nums else fallback
}

private fun Json.Obj.strList(key: String): List<String> =
    arr(key).mapNotNull { (it as? Json.Str)?.value }

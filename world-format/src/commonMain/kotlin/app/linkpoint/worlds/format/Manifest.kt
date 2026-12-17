package app.linkpoint.worlds.format

/** The two world kinds from docs/WORLD-FORMAT.md. */
enum class WorldKind { CLASSIC, MANIFOLD }

enum class ManifoldShape { SPHERE, RING, FLAT }

data class Author(val name: String = "", val key: String = "")

data class Spawn(val position: List<Double>, val lookAt: List<Double>)

data class TerrainTextures(
    /** Up to 4 terrain detail texture UUIDs (OpenSim Texture1..Texture4). */
    val textures: List<String> = emptyList(),
    /** Low elevation thresholds for SW, NW, SE, NE corners. */
    val elevationLow: List<Double> = emptyList(),
    /** High elevation thresholds for SW, NW, SE, NE corners. */
    val elevationHigh: List<Double> = emptyList(),
) {
    fun toJson(): Json.Obj = jsonObj(
        "textures" to textures.takeIf { it.isNotEmpty() }?.jsonArr(),
        "elevationLow" to elevationLow.takeIf { it.isNotEmpty() }?.jsonVec(),
        "elevationHigh" to elevationHigh.takeIf { it.isNotEmpty() }?.jsonVec(),
    )

    companion object {
        fun fromJson(o: Json.Obj): TerrainTextures = TerrainTextures(
            textures = o.arr("textures").mapNotNull { (it as? Json.Str)?.value },
            elevationLow = o.arr("elevationLow").mapNotNull { (it as? Json.Num)?.value },
            elevationHigh = o.arr("elevationHigh").mapNotNull { (it as? Json.Num)?.value },
        )
    }
}

data class RegionSettings(
    val allowDamage: Boolean = false,
    val allowLandResell: Boolean = true,
    val allowLandJoinDivide: Boolean = true,
    val blockFly: Boolean = false,
    val blockLandShowInSearch: Boolean = false,
    val blockTerraform: Boolean = false,
    val disableCollisions: Boolean = false,
    val disablePhysics: Boolean = false,
    val disableScripts: Boolean = false,
    val maturityRating: Int = 0,
    val restrictPushing: Boolean = false,
    val agentLimit: Int = 100,
    val objectBonus: Double = 1.0,
    val terrainRaiseLimit: Double = 100.0,
    val terrainLowerLimit: Double = -100.0,
    val useEstateSun: Boolean = true,
    val fixedSun: Boolean = false,
    val sunPosition: Double = 0.0,
) {
    fun toJson(): Json.Obj = jsonObj(
        "allowDamage" to allowDamage.json(),
        "allowLandResell" to allowLandResell.json(),
        "allowLandJoinDivide" to allowLandJoinDivide.json(),
        "blockFly" to blockFly.json(),
        "blockLandShowInSearch" to blockLandShowInSearch.json(),
        "blockTerraform" to blockTerraform.json(),
        "disableCollisions" to disableCollisions.json(),
        "disablePhysics" to disablePhysics.json(),
        "disableScripts" to disableScripts.json(),
        "maturityRating" to maturityRating.json(),
        "restrictPushing" to restrictPushing.json(),
        "agentLimit" to agentLimit.json(),
        "objectBonus" to objectBonus.json(),
        "terrainRaiseLimit" to terrainRaiseLimit.json(),
        "terrainLowerLimit" to terrainLowerLimit.json(),
        "useEstateSun" to useEstateSun.json(),
        "fixedSun" to fixedSun.json(),
        "sunPosition" to sunPosition.json(),
    )

    companion object {
        fun fromJson(o: Json.Obj): RegionSettings = RegionSettings(
            allowDamage = o.bool("allowDamage") ?: false,
            allowLandResell = o.bool("allowLandResell") ?: true,
            allowLandJoinDivide = o.bool("allowLandJoinDivide") ?: true,
            blockFly = o.bool("blockFly") ?: false,
            blockLandShowInSearch = o.bool("blockLandShowInSearch") ?: false,
            blockTerraform = o.bool("blockTerraform") ?: false,
            disableCollisions = o.bool("disableCollisions") ?: false,
            disablePhysics = o.bool("disablePhysics") ?: false,
            disableScripts = o.bool("disableScripts") ?: false,
            maturityRating = o.num("maturityRating")?.toInt() ?: 0,
            restrictPushing = o.bool("restrictPushing") ?: false,
            agentLimit = o.num("agentLimit")?.toInt() ?: 100,
            objectBonus = o.num("objectBonus") ?: 1.0,
            terrainRaiseLimit = o.num("terrainRaiseLimit") ?: 100.0,
            terrainLowerLimit = o.num("terrainLowerLimit") ?: -100.0,
            useEstateSun = o.bool("useEstateSun") ?: true,
            fixedSun = o.bool("fixedSun") ?: false,
            sunPosition = o.num("sunPosition") ?: 0.0,
        )
    }
}

data class EstateSettings(
    val estateName: String = "",
    val estateOwner: String = "",
    val parentEstateId: Int = 1,
    val publicAccess: Boolean = true,
    val allowVoice: Boolean = true,
    val allowDirectTeleport: Boolean = true,
    val allowLandmark: Boolean = true,
    val allowParcelChanges: Boolean = true,
    val allowSetHome: Boolean = true,
    val allowEnvironmentOverride: Boolean = true,
    val blockDwell: Boolean = false,
    val denyAnonymous: Boolean = false,
    val denyIdentified: Boolean = false,
    val denyTransacted: Boolean = false,
    val denyMinors: Boolean = false,
    val fixedSun: Boolean = false,
    val sunPosition: Double = 0.0,
    val taxFree: Boolean = false,
    val abuseEmailToEstateOwner: Boolean = false,
    val estateSkipScripts: Boolean = false,
    val resetHomeOnTeleport: Boolean = false,
    val estateManagers: List<String> = emptyList(),
) {
    fun toJson(): Json.Obj = jsonObj(
        "estateName" to estateName.takeIf { it.isNotEmpty() }.json(),
        "estateOwner" to estateOwner.takeIf { it.isNotEmpty() }.json(),
        "parentEstateId" to parentEstateId.json(),
        "publicAccess" to publicAccess.json(),
        "allowVoice" to allowVoice.json(),
        "allowDirectTeleport" to allowDirectTeleport.json(),
        "allowLandmark" to allowLandmark.json(),
        "allowParcelChanges" to allowParcelChanges.json(),
        "allowSetHome" to allowSetHome.json(),
        "allowEnvironmentOverride" to allowEnvironmentOverride.json(),
        "blockDwell" to blockDwell.json(),
        "denyAnonymous" to denyAnonymous.json(),
        "denyIdentified" to denyIdentified.json(),
        "denyTransacted" to denyTransacted.json(),
        "denyMinors" to denyMinors.json(),
        "fixedSun" to fixedSun.json(),
        "sunPosition" to sunPosition.json(),
        "taxFree" to taxFree.json(),
        "abuseEmailToEstateOwner" to abuseEmailToEstateOwner.json(),
        "estateSkipScripts" to estateSkipScripts.json(),
        "resetHomeOnTeleport" to resetHomeOnTeleport.json(),
        "estateManagers" to estateManagers.takeIf { it.isNotEmpty() }?.jsonArr(),
    )

    companion object {
        fun fromJson(o: Json.Obj): EstateSettings = EstateSettings(
            estateName = o.str("estateName") ?: "",
            estateOwner = o.str("estateOwner") ?: "",
            parentEstateId = o.num("parentEstateId")?.toInt() ?: 1,
            publicAccess = o.bool("publicAccess") ?: true,
            allowVoice = o.bool("allowVoice") ?: true,
            allowDirectTeleport = o.bool("allowDirectTeleport") ?: true,
            allowLandmark = o.bool("allowLandmark") ?: true,
            allowParcelChanges = o.bool("allowParcelChanges") ?: true,
            allowSetHome = o.bool("allowSetHome") ?: true,
            allowEnvironmentOverride = o.bool("allowEnvironmentOverride") ?: true,
            blockDwell = o.bool("blockDwell") ?: false,
            denyAnonymous = o.bool("denyAnonymous") ?: false,
            denyIdentified = o.bool("denyIdentified") ?: false,
            denyTransacted = o.bool("denyTransacted") ?: false,
            denyMinors = o.bool("denyMinors") ?: false,
            fixedSun = o.bool("fixedSun") ?: false,
            sunPosition = o.num("sunPosition") ?: 0.0,
            taxFree = o.bool("taxFree") ?: false,
            abuseEmailToEstateOwner = o.bool("abuseEmailToEstateOwner") ?: false,
            estateSkipScripts = o.bool("estateSkipScripts") ?: false,
            resetHomeOnTeleport = o.bool("resetHomeOnTeleport") ?: false,
            estateManagers = o.arr("estateManagers").mapNotNull { (it as? Json.Str)?.value },
        )
    }
}

data class ClassicSpec(
    val regionSize: List<Int> = listOf(256, 256),
    val waterHeight: Double = 20.0,
    /** EEP preset name or asset id; empty = viewer default. */
    val environment: String = "",
    /** Live-grid pointer: a classic world may be only this. */
    val remoteGrid: String = "",
    /** Terrain detail textures and elevation bands from OpenSim GroundTextures. */
    val terrainTextures: TerrainTextures? = null,
    /** Region flags and limits from OpenSim settings XML. */
    val regionSettings: RegionSettings? = null,
    /** Estate access/rules from OpenSim estates XML. */
    val estateSettings: EstateSettings? = null,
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
    val spawn: Spawn = Spawn(listOf(128.0, 128.0, 25.0), listOf(129.0, 128.0, 25.0)),
    val classic: ClassicSpec? = null,
    val manifold: ManifoldSpec? = null,
    /** Asset ids intentionally not inside the package (resolved by host/grid). */
    val externalAssets: List<String> = emptyList(),
    /** Optional OpenSim asset filename suffixes by asset UUID (e.g. "_texture.jp2"). */
    val assetSuffixes: Map<String, String> = emptyMap(),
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
                "terrainTextures" to it.terrainTextures?.toJson()?.takeIf { obj -> obj.fields.isNotEmpty() },
                "regionSettings" to it.regionSettings?.toJson(),
                "estateSettings" to it.estateSettings?.toJson(),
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
        "assetSuffixes" to assetSuffixes.takeIf { it.isNotEmpty() }?.let { suffixes ->
            val map = LinkedHashMap<String, Json>()
            for (k in suffixes.keys.sorted()) {
                val v = suffixes[k]
                if (!v.isNullOrEmpty()) map[k] = Json.Str(v)
            }
            Json.Obj(map).takeIf { it.fields.isNotEmpty() }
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
            return WorldManifest(
                format = o.num("format")?.toInt() ?: 1,
                id = o.str("id") ?: "",
                kind = kind,
                title = o.str("title") ?: "",
                description = o.str("description") ?: "",
                tags = o.strList("tags"),
                author = Author(o.obj("author")?.str("name") ?: "", o.obj("author")?.str("key") ?: ""),
                license = o.str("license") ?: "",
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
                        terrainTextures = it.obj("terrainTextures")?.let(TerrainTextures::fromJson),
                        regionSettings = it.obj("regionSettings")?.let(RegionSettings::fromJson),
                        estateSettings = it.obj("estateSettings")?.let(EstateSettings::fromJson),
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
                assetSuffixes = o.obj("assetSuffixes")?.fields
                    ?.mapNotNull { (k, v) -> (v as? Json.Str)?.value?.let { s -> k to s } }
                    ?.toMap()
                    .orEmpty(),
            )
        }
    }
}

/** One inventory item (script, notecard, texture, etc.) inside an object's TaskInventory. */
data class TaskInventoryItem(
    val itemId: String,
    val assetId: String,
    val name: String,
    val description: String = "",
    val type: Int = 10,
    val invType: Int = 10,
    val creatorId: String = "",
    val ownerId: String = "",
    val basePermissions: Long = 0L,
    val currentPermissions: Long = 0L,
    val everyonePermissions: Long = 0L,
    val groupPermissions: Long = 0L,
    val nextPermissions: Long = 0L,
    val flags: Int = 0,
    val creationDate: Long = 0L,
) {
    fun toJson(): Json.Obj = jsonObj(
        "itemId" to itemId.json(),
        "assetId" to assetId.json(),
        "name" to name.json(),
        "description" to description.takeIf { it.isNotEmpty() }.json(),
        "type" to type.json(),
        "invType" to invType.json(),
        "creatorId" to creatorId.takeIf { it.isNotEmpty() }.json(),
        "ownerId" to ownerId.takeIf { it.isNotEmpty() }.json(),
        "basePermissions" to basePermissions.takeIf { it != 0L }?.json(),
        "currentPermissions" to currentPermissions.takeIf { it != 0L }?.json(),
        "everyonePermissions" to everyonePermissions.takeIf { it != 0L }?.json(),
        "groupPermissions" to groupPermissions.takeIf { it != 0L }?.json(),
        "nextPermissions" to nextPermissions.takeIf { it != 0L }?.json(),
        "flags" to flags.takeIf { it != 0 }?.json(),
        "creationDate" to creationDate.takeIf { it != 0L }?.json(),
    )

    companion object {
        fun fromJson(o: Json.Obj): TaskInventoryItem = TaskInventoryItem(
            itemId = o.str("itemId") ?: "",
            assetId = o.str("assetId") ?: "",
            name = o.str("name") ?: "",
            description = o.str("description") ?: "",
            type = o.num("type")?.toInt() ?: 10,
            invType = o.num("invType")?.toInt() ?: 10,
            creatorId = o.str("creatorId") ?: "",
            ownerId = o.str("ownerId") ?: "",
            basePermissions = o.num("basePermissions")?.toLong() ?: 0L,
            currentPermissions = o.num("currentPermissions")?.toLong() ?: 0L,
            everyonePermissions = o.num("everyonePermissions")?.toLong() ?: 0L,
            groupPermissions = o.num("groupPermissions")?.toLong() ?: 0L,
            nextPermissions = o.num("nextPermissions")?.toLong() ?: 0L,
            flags = o.num("flags")?.toInt() ?: 0,
            creationDate = o.num("creationDate")?.toLong() ?: 0L,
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
    val taskInventory: List<TaskInventoryItem> = emptyList(),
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
        "taskInventory" to taskInventory.takeIf { it.isNotEmpty() }?.let { Json.Arr(it.map { ti -> ti.toJson() }) },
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
                taskInventory = o.arr("taskInventory").mapNotNull { (it as? Json.Obj)?.let(TaskInventoryItem::fromJson) },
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

data class Parcel(
    val id: String,
    val name: String,
    val description: String = "",
    val ownerId: String = "",
    val mediaUrl: String = "",
    val musicUrl: String = "",
    val bitmap: String = "",
) {
    fun toJson(): Json.Obj = jsonObj(
        "id" to id.json(),
        "name" to name.json(),
        "description" to description.takeIf { it.isNotEmpty() }.json(),
        "ownerId" to ownerId.takeIf { it.isNotEmpty() }.json(),
        "mediaUrl" to mediaUrl.takeIf { it.isNotEmpty() }.json(),
        "musicUrl" to musicUrl.takeIf { it.isNotEmpty() }.json(),
        "bitmap" to bitmap.takeIf { it.isNotEmpty() }.json(),
    )
    companion object {
        fun fromJson(o: Json.Obj) = Parcel(
            id = o.str("id") ?: "",
            name = o.str("name") ?: "",
            description = o.str("description") ?: "",
            ownerId = o.str("ownerId") ?: "",
            mediaUrl = o.str("mediaUrl") ?: "",
            musicUrl = o.str("musicUrl") ?: "",
            bitmap = o.str("bitmap") ?: "",
        )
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

private fun Json.Obj.strList(key: String): List<String> =
    arr(key).mapNotNull { (it as? Json.Str)?.value }

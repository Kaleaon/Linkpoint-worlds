package app.linkpoint.worlds.format

/**
 * Hard safety and determinism limits for the optional `.kkrieger`-inspired
 * `procedural` generator block in `world.json` (docs/WORLD-FORMAT.md Section 11).
 */
object ProceduralLimits {
    const val CURRENT_VERSION: Int = 1
    const val MAX_OPERATORS: Int = 256
    const val DEFAULT_MAX_OPERATORS: Int = 128
    const val MAX_INPUTS_PER_OPERATOR: Int = 16
    const val MAX_PARAMS_PER_OPERATOR: Int = 64
    const val MAX_VEC_LENGTH: Int = 16
    const val MAX_STRING_PARAM_LENGTH: Int = 256
    const val MAX_ID_LENGTH: Int = 64
    const val MAX_VERTICES: Int = 2_000_000
    const val DEFAULT_MAX_VERTICES: Int = 250_000
    const val MAX_TEXTURE_RESOLUTION: Int = ViewerLimits.MAX_TEXTURE_DIMENSION
    const val DEFAULT_MAX_TEXTURE_RESOLUTION: Int = 256
    const val MAX_INSTANCES: Int = 65_536
    const val DEFAULT_MAX_INSTANCES: Int = 4_096
    const val MAX_OUTPUT_MESHES: Int = 256
    const val MAX_OUTPUT_MATERIALS: Int = 256
    const val MIN_TERRAIN_RESOLUTION: Int = 2
    const val MAX_TERRAIN_RESOLUTION: Int = 512
    const val MAX_EROSION_ITERATIONS: Int = 100_000
}

/** Category of a procedural generator operator node. */
enum class ProceduralOperatorKind {
    TERRAIN,
    ARCHITECTURE,
    MATERIAL,
    ;

    fun jsonName(): String = name.lowercase()

    companion object {
        fun parseOrNull(raw: String?): ProceduralOperatorKind? =
            when (raw?.trim()?.lowercase()) {
                "terrain" -> TERRAIN
                "architecture" -> ARCHITECTURE
                "material" -> MATERIAL
                else -> null
            }
    }
}

/** Canonical metadata for one implemented procedural operator (docs/procedural-operator-registry.json). */
data class ProceduralOperatorSpec(
    val op: String,
    val kind: ProceduralOperatorKind,
    val requiredInputKinds: List<ProceduralOperatorKind> = emptyList(),
    val optionalInputKinds: List<ProceduralOperatorKind> = emptyList(),
)

/**
 * Canonical registry of the 9 procedural operators implemented in `worlds-core/src/procedural.rs`
 * and mirrored in `docs/procedural-operator-registry.json`.
 */
object ProceduralOperatorRegistry {
    val all: List<ProceduralOperatorSpec> = listOf(
        ProceduralOperatorSpec(
            op = "fbm_heightfield",
            kind = ProceduralOperatorKind.TERRAIN,
        ),
        ProceduralOperatorSpec(
            op = "ridged_multifractal",
            kind = ProceduralOperatorKind.TERRAIN,
            optionalInputKinds = listOf(ProceduralOperatorKind.TERRAIN),
        ),
        ProceduralOperatorSpec(
            op = "hydraulic_erosion",
            kind = ProceduralOperatorKind.TERRAIN,
            requiredInputKinds = listOf(ProceduralOperatorKind.TERRAIN),
            optionalInputKinds = listOf(ProceduralOperatorKind.TERRAIN),
        ),
        ProceduralOperatorSpec(
            op = "terrace_clamp",
            kind = ProceduralOperatorKind.TERRAIN,
            requiredInputKinds = listOf(ProceduralOperatorKind.TERRAIN),
            optionalInputKinds = listOf(ProceduralOperatorKind.TERRAIN),
        ),
        ProceduralOperatorSpec(
            op = "cellular_stone",
            kind = ProceduralOperatorKind.MATERIAL,
        ),
        ProceduralOperatorSpec(
            op = "weathered_timber",
            kind = ProceduralOperatorKind.MATERIAL,
        ),
        ProceduralOperatorSpec(
            op = "brushed_metal",
            kind = ProceduralOperatorKind.MATERIAL,
        ),
        ProceduralOperatorSpec(
            op = "modular_bastion",
            kind = ProceduralOperatorKind.ARCHITECTURE,
            optionalInputKinds = listOf(ProceduralOperatorKind.TERRAIN, ProceduralOperatorKind.MATERIAL),
        ),
        ProceduralOperatorSpec(
            op = "column_arcade",
            kind = ProceduralOperatorKind.ARCHITECTURE,
            optionalInputKinds = listOf(ProceduralOperatorKind.TERRAIN, ProceduralOperatorKind.MATERIAL),
        ),
    )

    val byOp: Map<String, ProceduralOperatorSpec> = all.associateBy { it.op }

    fun find(kind: ProceduralOperatorKind, op: String): ProceduralOperatorSpec? =
        byOp[op]?.takeIf { it.kind == kind }

    fun findByOp(op: String): ProceduralOperatorSpec? = byOp[op]

    fun opsForKind(kind: ProceduralOperatorKind): List<String> =
        all.filter { it.kind == kind }.map { it.op }
}

/**
 * Language-neutral typed parameter value for procedural operators.
 *
 * Serializes as untagged JSON scalars or finite numeric arrays so both Kotlin
 * (`world-format`) and Rust (`worlds-core`) share the exact same JSON wire schema.
 */
sealed class ProceduralParam {
    data class Num(
        val value: Double,
    ) : ProceduralParam()

    data class Str(
        val value: String,
    ) : ProceduralParam()

    data class Bool(
        val value: Boolean,
    ) : ProceduralParam()

    data class Vec(
        val values: List<Double>,
    ) : ProceduralParam()

    fun toJson(): Json =
        when (this) {
            is Num -> value.json()
            is Str -> Json.Str(value)
            is Bool -> value.json()
            is Vec -> values.jsonVec()
        }

    companion object {
        fun fromJson(
            key: String,
            raw: Json,
        ): ProceduralParam =
            when (raw) {
                is Json.Num -> {
                    Num(raw.value)
                }

                is Json.Str -> {
                    Str(raw.value)
                }

                is Json.Bool -> {
                    Bool(raw.value)
                }

                is Json.Arr -> {
                    val nums =
                        raw.items.map { item ->
                            (item as? Json.Num)?.value
                                ?: throw IllegalArgumentException(
                                    "procedural param '$key' array must contain only numbers, found $item",
                                )
                        }
                    Vec(nums)
                }

                else -> {
                    throw IllegalArgumentException(
                        "procedural param '$key' must be a number, string, boolean, or number array, was $raw",
                    )
                }
            }
    }
}

/**
 * Optional explicit resource limits declared by a world's procedural recipe.
 * Each specified bound must be positive and within [ProceduralLimits].
 */
data class ProceduralBudgets(
    val maxVertices: Int? = null,
    val maxTextureResolution: Int? = null,
    val maxInstances: Int? = null,
    val maxOperators: Int? = null,
) {
    fun toJson(): Json.Obj =
        jsonObj(
            "maxVertices" to maxVertices?.json(),
            "maxTextureResolution" to maxTextureResolution?.json(),
            "maxInstances" to maxInstances?.json(),
            "maxOperators" to maxOperators?.json(),
        )

    companion object {
        fun fromJson(o: Json.Obj): ProceduralBudgets =
            ProceduralBudgets(
                maxVertices = o.strictOptionalInt("procedural.budgets", "maxVertices"),
                maxTextureResolution = o.strictOptionalInt("procedural.budgets", "maxTextureResolution"),
                maxInstances = o.strictOptionalInt("procedural.budgets", "maxInstances"),
                maxOperators = o.strictOptionalInt("procedural.budgets", "maxOperators"),
            )
    }
}

/**
 * One typed node in a deterministic procedural generation DAG.
 */
data class ProceduralOperator(
    val id: String,
    val kind: ProceduralOperatorKind,
    val op: String,
    val inputs: List<String> = emptyList(),
    val params: Map<String, ProceduralParam> = emptyMap(),
) {
    fun toJson(): Json.Obj =
        jsonObj(
            "id" to id.json(),
            "kind" to kind.jsonName().json(),
            "op" to op.json(),
            "inputs" to Json.Arr(inputs.map { Json.Str(it) }),
            "params" to
                params.takeIf { it.isNotEmpty() }?.let { p ->
                    val sorted = LinkedHashMap<String, Json>()
                    for (k in p.keys.sorted()) sorted[k] = p.getValue(k).toJson()
                    Json.Obj(sorted)
                },
        )

    companion object {
        fun fromJson(o: Json.Obj): ProceduralOperator {
            val rawKind = o["kind"]
            val kindStr = (rawKind as? Json.Str)?.value
            val kind =
                ProceduralOperatorKind.parseOrNull(kindStr)
                    ?: throw IllegalArgumentException(
                        "procedural operator kind must be terrain|architecture|material, was $rawKind",
                    )
            val inputs =
                when (val rawInputs = o["inputs"]) {
                    null, Json.Null -> {
                        emptyList()
                    }

                    is Json.Arr -> {
                        rawInputs.items.map { item ->
                            (item as? Json.Str)?.value
                                ?: throw IllegalArgumentException(
                                    "procedural operator inputs must contain only strings, found $item",
                                )
                        }
                    }

                    else -> {
                        throw IllegalArgumentException(
                            "procedural operator inputs must be an array of strings, was $rawInputs",
                        )
                    }
                }
            val params =
                when (val rawParams = o["params"]) {
                    null, Json.Null -> {
                        emptyMap()
                    }

                    is Json.Obj -> {
                        val out = LinkedHashMap<String, ProceduralParam>()
                        for ((k, v) in rawParams.fields) {
                            out[k] = ProceduralParam.fromJson(k, v)
                        }
                        out
                    }

                    else -> {
                        throw IllegalArgumentException(
                            "procedural operator params must be an object, was $rawParams",
                        )
                    }
                }
            return ProceduralOperator(
                id = o.str("id") ?: "",
                kind = kind,
                op = o.str("op") ?: "",
                inputs = inputs,
                params = params,
            )
        }
    }
}

/**
 * Output slot bindings mapping procedural DAG node IDs to terrain heightmap,
 * architecture/scene meshes, and surface material slots.
 */
data class ProceduralOutputs(
    val terrainHeightmap: String? = null,
    val architectureMeshes: List<String> = emptyList(),
    val materials: Map<String, String> = emptyMap(),
) {
    fun hasAny(): Boolean = terrainHeightmap != null || architectureMeshes.isNotEmpty() || materials.isNotEmpty()

    fun toJson(): Json.Obj =
        jsonObj(
            "terrainHeightmap" to terrainHeightmap?.json(),
            "architectureMeshes" to architectureMeshes.takeIf { it.isNotEmpty() }?.jsonArr(),
            "materials" to
                materials.takeIf { it.isNotEmpty() }?.let { mats ->
                    val sorted = LinkedHashMap<String, Json>()
                    for (k in mats.keys.sorted()) sorted[k] = Json.Str(mats.getValue(k))
                    Json.Obj(sorted)
                },
        )

    companion object {
        fun fromJson(o: Json.Obj): ProceduralOutputs {
            val terrainHeightmap =
                when (val raw = o["terrainHeightmap"]) {
                    null, Json.Null -> null

                    is Json.Str -> raw.value

                    else -> throw IllegalArgumentException(
                        "procedural.outputs.terrainHeightmap must be a string, was $raw",
                    )
                }
            val architectureMeshes =
                when (val raw = o["architectureMeshes"]) {
                    null, Json.Null -> {
                        emptyList()
                    }

                    is Json.Arr -> {
                        raw.items.map { item ->
                            (item as? Json.Str)?.value
                                ?: throw IllegalArgumentException(
                                    "procedural.outputs.architectureMeshes must contain only strings, found $item",
                                )
                        }
                    }

                    else -> {
                        throw IllegalArgumentException(
                            "procedural.outputs.architectureMeshes must be an array of strings, was $raw",
                        )
                    }
                }
            val materials =
                when (val raw = o["materials"]) {
                    null, Json.Null -> {
                        emptyMap()
                    }

                    is Json.Obj -> {
                        val out = LinkedHashMap<String, String>()
                        for ((k, v) in raw.fields) {
                            val nodeId =
                                (v as? Json.Str)?.value
                                    ?: throw IllegalArgumentException(
                                        "procedural.outputs.materials['$k'] must be a string node ID, was $v",
                                    )
                            out[k] = nodeId
                        }
                        out
                    }

                    else -> {
                        throw IllegalArgumentException(
                            "procedural.outputs.materials must be an object, was $raw",
                        )
                    }
                }
            return ProceduralOutputs(
                terrainHeightmap = terrainHeightmap,
                architectureMeshes = architectureMeshes,
                materials = materials,
            )
        }
    }
}

/**
 * Optional deterministic procedural generation recipe attached to `world.json`.
 */
data class ProceduralSpec(
    val version: Int = ProceduralLimits.CURRENT_VERSION,
    /** Canonical unsigned 64-bit decimal seed string (`0`..`18446744073709551615`). */
    val seed: String = "0",
    val budgets: ProceduralBudgets? = null,
    val operators: List<ProceduralOperator> = emptyList(),
    val outputs: ProceduralOutputs = ProceduralOutputs(),
) {
    fun toJson(): Json.Obj =
        jsonObj(
            "version" to version.json(),
            "seed" to seed.json(),
            "budgets" to budgets?.toJson()?.takeIf { it.fields.isNotEmpty() },
            "operators" to Json.Arr(operators.map { it.toJson() }),
            "outputs" to outputs.toJson().takeIf { it.fields.isNotEmpty() },
        )

    companion object {
        private const val MAX_SAFE_JSON_INT = 9_007_199_254_740_991.0

        fun fromJson(o: Json.Obj): ProceduralSpec {
            val version = o.strictOptionalInt("procedural", "version") ?: ProceduralLimits.CURRENT_VERSION
            val seed =
                when (val rawSeed = o["seed"]) {
                    null, Json.Null -> {
                        "0"
                    }

                    is Json.Str -> {
                        rawSeed.value
                    }

                    is Json.Num -> {
                        val v = rawSeed.value
                        if (v.isFinite() && v >= 0.0 && v <= MAX_SAFE_JSON_INT && v == v.toLong().toDouble()) {
                            v.toLong().toString()
                        } else {
                            v.toString()
                        }
                    }

                    else -> {
                        throw IllegalArgumentException(
                            "procedural.seed must be a u64 decimal string or integer, was $rawSeed",
                        )
                    }
                }
            val budgets =
                when (val rawBudgets = o["budgets"]) {
                    null, Json.Null -> null
                    is Json.Obj -> ProceduralBudgets.fromJson(rawBudgets)
                    else -> throw IllegalArgumentException("procedural.budgets must be an object, was $rawBudgets")
                }
            val operators =
                when (val rawOps = o["operators"]) {
                    null, Json.Null -> {
                        emptyList()
                    }

                    is Json.Arr -> {
                        rawOps.items.map { item ->
                            val obj =
                                item as? Json.Obj
                                    ?: throw IllegalArgumentException("procedural.operators items must be objects, found $item")
                            ProceduralOperator.fromJson(obj)
                        }
                    }

                    else -> {
                        throw IllegalArgumentException("procedural.operators must be an array, was $rawOps")
                    }
                }
            val outputs =
                when (val rawOutputs = o["outputs"]) {
                    null, Json.Null -> ProceduralOutputs()
                    is Json.Obj -> ProceduralOutputs.fromJson(rawOutputs)
                    else -> throw IllegalArgumentException("procedural.outputs must be an object, was $rawOutputs")
                }
            return ProceduralSpec(
                version = version,
                seed = seed,
                budgets = budgets,
                operators = operators,
                outputs = outputs,
            )
        }
    }
}

private fun Json.Obj.strictOptionalInt(
    prefix: String,
    key: String,
): Int? {
    val raw = this[key] ?: return null
    if (raw === Json.Null) return null
    val num =
        raw as? Json.Num
            ?: throw IllegalArgumentException("$prefix.$key must be an integer, was $raw")
    val v = num.value
    if (!v.isFinite() || v != v.toLong().toDouble() || v < Int.MIN_VALUE.toDouble() || v > Int.MAX_VALUE.toDouble()) {
        throw IllegalArgumentException("$prefix.$key must be a 32-bit integer, was $v")
    }
    return v.toInt()
}

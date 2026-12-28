package app.linkpoint.worlds.host

import kotlin.math.abs
import kotlin.math.atan2
import kotlin.math.cos
import kotlin.math.max
import kotlin.math.sin
import kotlin.math.sqrt

/**
 * Standard Second Life / OpenSim AgentUpdate.ControlFlags bitmask constants.
 */
object AgentControlFlags {
    const val AT_POS = 0x00000001
    const val AT_NEG = 0x00000002
    const val LEFT_POS = 0x00000004
    const val LEFT_NEG = 0x00000008
    const val UP_POS = 0x00000010
    const val UP_NEG = 0x00000020
    const val PITCH_POS = 0x00000040
    const val PITCH_NEG = 0x00000080
    const val YAW_POS = 0x00000100
    const val YAW_NEG = 0x00000200
    const val FAST_AT = 0x00000400
    const val FAST_LEFT = 0x00000800
    const val FAST_UP = 0x00001000
    const val FLY = 0x00002000
    const val STOP = 0x00004000
    const val FINISH_ANIM = 0x00008000
    const val STAND_UP = 0x00010000
    const val SIT_ON_GROUND = 0x00020000
    const val NUDGE_AT_POS = 0x00080000
    const val NUDGE_AT_NEG = 0x00100000
    const val NUDGE_LEFT_POS = 0x00200000
    const val NUDGE_LEFT_NEG = 0x00400000
    const val NUDGE_UP_POS = 0x00800000
    const val NUDGE_UP_NEG = 0x01000000
    const val TURN_LEFT = 0x02000000
    const val TURN_RIGHT = 0x04000000
}

/** 3D vector in Z-up region coordinates (meters). */
data class Vec3(
    val x: Float,
    val y: Float,
    val z: Float,
) {
    fun toFloatArray(): FloatArray = floatArrayOf(x, y, z)

    companion object {
        val ZERO = Vec3(0f, 0f, 0f)
    }
}

/** Unit quaternion (x, y, z, w) in Z-up right-handed region coordinates. */
data class Quat(
    val x: Float,
    val y: Float,
    val z: Float,
    val w: Float,
) {
    fun normalized(): Quat {
        val mag = sqrt((x * x + y * y + z * z + w * w).toDouble()).toFloat()
        if (mag < 1e-6f) return IDENTITY
        val inv = 1f / mag
        return Quat(x * inv, y * inv, z * inv, w * inv)
    }

    /** Rotate around world +Z (up) by [deltaYawRad] radians. */
    fun rotateYaw(deltaYawRad: Float): Quat {
        val dq = fromYaw(deltaYawRad)
        // Hamilton product: dq * this
        return Quat(
            x = dq.w * x + dq.x * w + dq.y * z - dq.z * y,
            y = dq.w * y - dq.x * z + dq.y * w + dq.z * x,
            z = dq.w * z + dq.x * y - dq.y * x + dq.z * w,
            w = dq.w * w - dq.x * x - dq.y * y - dq.z * z,
        ).normalized()
    }

    /** Forward (+X rotated by this quaternion) projected onto the XY plane. */
    fun forwardXy(): Pair<Float, Float> {
        val fx = 1f - 2f * (y * y + z * z)
        val fy = 2f * (x * y + w * z)
        val len = sqrt((fx * fx + fy * fy).toDouble()).toFloat()
        return if (len > 1e-5f) (fx / len) to (fy / len) else 1f to 0f
    }

    /** Left (+Y rotated by this quaternion) projected onto the XY plane. */
    fun leftXy(): Pair<Float, Float> {
        val lx = 2f * (x * y - w * z)
        val ly = 1f - 2f * (x * x + z * z)
        val len = sqrt((lx * lx + ly * ly).toDouble()).toFloat()
        return if (len > 1e-5f) (lx / len) to (ly / len) else 0f to 1f
    }

    fun toDoubleArray(): DoubleArray = doubleArrayOf(x.toDouble(), y.toDouble(), z.toDouble(), w.toDouble())

    companion object {
        val IDENTITY = Quat(0f, 0f, 0f, 1f)

        /** Reconstruct a unit quaternion from SL wire XYZ (non-negative W). */
        fun fromWireXyz(
            x: Float,
            y: Float,
            z: Float,
        ): Quat {
            if (!x.isFinite() || !y.isFinite() || !z.isFinite()) return IDENTITY
            val sumSq = x * x + y * y + z * z
            if (sumSq >= 1f) {
                val inv = 1f / sqrt(sumSq.toDouble()).toFloat()
                return Quat(x * inv, y * inv, z * inv, 0f)
            }
            val w = sqrt((1f - sumSq).toDouble()).toFloat()
            return Quat(x, y, z, w)
        }

        fun fromYaw(yawRad: Float): Quat {
            val half = yawRad * 0.5f
            return Quat(0f, 0f, sin(half.toDouble()).toFloat(), cos(half.toDouble()).toFloat())
        }

        fun fromLookAt(
            dx: Float,
            dy: Float,
        ): Quat {
            if (abs(dx) < 1e-5f && abs(dy) < 1e-5f) return IDENTITY
            return fromYaw(atan2(dy.toDouble(), dx.toDouble()).toFloat())
        }
    }
}

/** Kinematic simulation constants aligned with HostTerrain.SIZE = 256. */
object KinematicConfig {
    const val TICK_RATE_HZ: Int = 20
    const val TICK_DT_SEC: Float = 1f / TICK_RATE_HZ

    /** Half of avatar height (avatar scale Z = 1.9 m). */
    const val AVATAR_HALF_HEIGHT: Float = 0.95f
    const val WALK_SPEED: Float = 3.2f
    const val RUN_SPEED: Float = 5.13f
    const val FLY_SPEED: Float = 16.0f
    const val FLY_VERTICAL_SPEED: Float = 6.0f
    const val JUMP_SPEED: Float = 5.0f
    const val GRAVITY: Float = 9.8f
    const val TURN_SPEED_RAD: Float = 2.0f
    const val MIN_REGION_COORD: Float = 0f
    const val MAX_REGION_COORD: Float = (HostTerrain.SIZE - 1).toFloat()
}

/**
 * Authoritative per-avatar simulation state.
 *
 * When [parentLocalId] is 0, [position] is in region world coordinates.
 * When [parentLocalId] is non-zero (seated on a scene object), [position] is
 * the local sit offset relative to the parent object, and [sitWorldPosition]
 * records the corresponding region world coordinates for chat, coarse
 * location, and stand-up restoration.
 */
class AvatarState(
    val localId: Long,
    var position: Vec3,
    var rotation: Quat = Quat.IDENTITY,
    var velocity: Vec3 = Vec3.ZERO,
    var controlFlags: Int = 0,
    var parentLocalId: Long = 0L,
    var sitWorldPosition: Vec3? = null,
    var lastUpdateTimeMs: Long = 0L,
    internal var airborne: Boolean = false,
    internal var rotationDirty: Boolean = false,
) {
    val isSeated: Boolean get() = parentLocalId != 0L

    fun worldPosition(): Vec3 = if (isSeated) (sitWorldPosition ?: position) else position
}

/** Result of stepping one avatar by a single simulation tick. */
data class StepResult(
    val moved: Boolean,
    val stoodUp: Boolean,
)

/**
 * Pure deterministic kinematic simulator for classic 256x256 m regions.
 * No IO or JVM-only dependencies so unit tests can step ticks directly.
 */
class AvatarSimulation(
    val terrain: HostTerrain,
) {
    fun spawnPosition(spawn: FloatArray): Vec3 {
        val x = spawn.getOrElse(0) { 128f }
        val y = spawn.getOrElse(1) { 128f }
        val z = spawn.getOrElse(2) { 25f }
        return clampPosition(x, y, z)
    }

    fun clampPosition(
        x: Float,
        y: Float,
        z: Float,
    ): Vec3 {
        val cx =
            (if (x.isFinite()) x else 128f)
                .coerceIn(KinematicConfig.MIN_REGION_COORD, KinematicConfig.MAX_REGION_COORD)
        val cy =
            (if (y.isFinite()) y else 128f)
                .coerceIn(KinematicConfig.MIN_REGION_COORD, KinematicConfig.MAX_REGION_COORD)
        val minZ = terrain.heightAt(cx, cy) + KinematicConfig.AVATAR_HALF_HEIGHT
        val cz = max(if (z.isFinite()) z else minZ, minZ)
        return Vec3(cx, cy, cz)
    }

    private fun rotationDiffers(a: Quat, b: Quat): Boolean =
        abs(a.x - b.x) > 1e-4f ||
            abs(a.y - b.y) > 1e-4f ||
            abs(a.z - b.z) > 1e-4f ||
            abs(a.w - b.w) > 1e-4f

    fun applyAgentUpdate(
        state: AvatarState,
        bodyRotation: Quat,
        controlFlags: Int,
        nowMs: Long,
    ) {
        val wasFlying = (state.controlFlags and AgentControlFlags.FLY) != 0
        val nowFlying = (controlFlags and AgentControlFlags.FLY) != 0
        if (wasFlying && !nowFlying && !state.isSeated) {
            val groundZ = terrain.heightAt(state.position.x, state.position.y) + KinematicConfig.AVATAR_HALF_HEIGHT
            if (state.position.z > groundZ + 0.05f) {
                state.airborne = true
            }
        }
        if (nowFlying) {
            state.airborne = false
        }
        val normalizedRot = bodyRotation.normalized()
        if (rotationDiffers(normalizedRot, state.rotation)) {
            state.rotationDirty = true
        }
        state.rotation = normalizedRot
        state.controlFlags = controlFlags
        state.lastUpdateTimeMs = nowMs
    }

    fun sitOnObject(
        state: AvatarState,
        targetLocalId: Long,
        objectWorldPos: Vec3,
        offset: Vec3,
        nowMs: Long,
    ) {
        val cleanOffset =
            Vec3(
                if (offset.x.isFinite()) offset.x else 0f,
                if (offset.y.isFinite()) offset.y else 0f,
                if (offset.z.isFinite()) offset.z else 0f,
            )
        state.parentLocalId = targetLocalId
        state.position = cleanOffset
        state.velocity = Vec3.ZERO
        state.controlFlags = state.controlFlags and AgentControlFlags.STAND_UP.inv()
        state.airborne = false
        state.rotationDirty = false
        state.sitWorldPosition =
            clampPosition(
                objectWorldPos.x + cleanOffset.x,
                objectWorldPos.y + cleanOffset.y,
                objectWorldPos.z + cleanOffset.z,
            )
        state.lastUpdateTimeMs = nowMs
    }

    fun standUp(
        state: AvatarState,
        nowMs: Long,
    ): Boolean {
        if (!state.isSeated) return false
        val worldPos = state.sitWorldPosition ?: state.position
        state.parentLocalId = 0L
        state.sitWorldPosition = null
        state.position = clampPosition(worldPos.x, worldPos.y, worldPos.z)
        state.velocity = Vec3.ZERO
        state.controlFlags = state.controlFlags and AgentControlFlags.STAND_UP.inv()
        state.airborne = false
        state.rotationDirty = false
        state.lastUpdateTimeMs = nowMs
        return true
    }

    fun teleport(
        state: AvatarState,
        destX: Float,
        destY: Float,
        destZ: Float,
        lookAtX: Float,
        lookAtY: Float,
        nowMs: Long,
    ): Vec3 {
        val clamped = clampPosition(destX, destY, destZ)
        state.parentLocalId = 0L
        state.sitWorldPosition = null
        state.position = clamped
        state.velocity = Vec3.ZERO
        state.airborne = false
        state.rotationDirty = false
        if (lookAtX.isFinite() && lookAtY.isFinite() && (abs(lookAtX) > 1e-4f || abs(lookAtY) > 1e-4f)) {
            state.rotation = Quat.fromLookAt(lookAtX, lookAtY)
        }
        state.lastUpdateTimeMs = nowMs
        return clamped
    }

    fun stepAvatar(
        state: AvatarState,
        dtSec: Float,
    ): StepResult {
        if (dtSec <= 0f) return StepResult(moved = false, stoodUp = false)

        if (state.isSeated) {
            if ((state.controlFlags and AgentControlFlags.STAND_UP) != 0) {
                standUp(state, state.lastUpdateTimeMs)
                return StepResult(moved = true, stoodUp = true)
            }
            if (state.velocity != Vec3.ZERO) {
                state.velocity = Vec3.ZERO
            }
            state.rotationDirty = false
            return StepResult(moved = false, stoodUp = false)
        }

        val flags = state.controlFlags
        val oldPos = state.position
        val oldRot = state.rotation
        val oldVel = state.velocity

        val turnDir =
            (if ((flags and (AgentControlFlags.YAW_POS or AgentControlFlags.TURN_LEFT)) != 0) 1f else 0f) -
                (if ((flags and (AgentControlFlags.YAW_NEG or AgentControlFlags.TURN_RIGHT)) != 0) 1f else 0f)
        val newRot =
            if (turnDir != 0f) {
                oldRot.rotateYaw(turnDir * KinematicConfig.TURN_SPEED_RAD * dtSec)
            } else {
                oldRot
            }

        val fwd =
            (if ((flags and (AgentControlFlags.AT_POS or AgentControlFlags.NUDGE_AT_POS)) != 0) 1f else 0f) -
                (if ((flags and (AgentControlFlags.AT_NEG or AgentControlFlags.NUDGE_AT_NEG)) != 0) 1f else 0f)
        val left =
            (if ((flags and (AgentControlFlags.LEFT_POS or AgentControlFlags.NUDGE_LEFT_POS)) != 0) 1f else 0f) -
                (if ((flags and (AgentControlFlags.LEFT_NEG or AgentControlFlags.NUDGE_LEFT_NEG)) != 0) 1f else 0f)
        val up =
            (if ((flags and (AgentControlFlags.UP_POS or AgentControlFlags.NUDGE_UP_POS)) != 0) 1f else 0f) -
                (if ((flags and (AgentControlFlags.UP_NEG or AgentControlFlags.NUDGE_UP_NEG)) != 0) 1f else 0f)

        val flying = (flags and AgentControlFlags.FLY) != 0
        val running = (flags and (AgentControlFlags.FAST_AT or AgentControlFlags.FAST_LEFT)) != 0
        val hasHorizontalInput = fwd != 0f || left != 0f

        val rotationDirty = state.rotationDirty

        // Stationary idle avatar: do not trigger spurious gravity/terse ticks.
        if (!hasHorizontalInput && turnDir == 0f && !flying && up <= 0f && !state.airborne && oldVel == Vec3.ZERO && !rotationDirty) {
            return StepResult(moved = false, stoodUp = false)
        }

        val speed =
            when {
                flying -> KinematicConfig.FLY_SPEED
                running -> KinematicConfig.RUN_SPEED
                else -> KinematicConfig.WALK_SPEED
            }

        val (fx, fy) = newRot.forwardXy()
        val (lx, ly) = newRot.leftXy()
        var dirX = fx * fwd + lx * left
        var dirY = fy * fwd + ly * left
        val dirLen = sqrt((dirX * dirX + dirY * dirY).toDouble()).toFloat()
        if (dirLen > 1f) {
            dirX /= dirLen
            dirY /= dirLen
        }

        val desiredVx = dirX * speed
        val desiredVy = dirY * speed
        val unclampedX = oldPos.x + desiredVx * dtSec
        val unclampedY = oldPos.y + desiredVy * dtSec
        val newX = unclampedX.coerceIn(KinematicConfig.MIN_REGION_COORD, KinematicConfig.MAX_REGION_COORD)
        val newY = unclampedY.coerceIn(KinematicConfig.MIN_REGION_COORD, KinematicConfig.MAX_REGION_COORD)
        val actualVx = if (abs(newX - unclampedX) > 1e-4f) 0f else desiredVx
        val actualVy = if (abs(newY - unclampedY) > 1e-4f) 0f else desiredVy

        val groundZ = terrain.heightAt(newX, newY) + KinematicConfig.AVATAR_HALF_HEIGHT
        val newZ: Float
        val actualVz: Float
        if (flying) {
            val vz = up * KinematicConfig.FLY_VERTICAL_SPEED
            val candidateZ = oldPos.z + vz * dtSec
            if (candidateZ <= groundZ) {
                newZ = groundZ
                actualVz = 0f
            } else {
                newZ = candidateZ
                actualVz = vz
            }
            state.airborne = false
        } else {
            val vz =
                when {
                    up > 0f && !state.airborne && oldPos.z <= groundZ + 0.05f -> {
                        state.airborne = true
                        KinematicConfig.JUMP_SPEED
                    }

                    state.airborne -> {
                        oldVel.z - KinematicConfig.GRAVITY * dtSec
                    }

                    else -> {
                        0f
                    }
                }
            if (state.airborne) {
                val candidateZ = oldPos.z + vz * dtSec
                if (candidateZ <= groundZ) {
                    newZ = groundZ
                    actualVz = 0f
                    state.airborne = false
                } else {
                    newZ = candidateZ
                    actualVz = vz
                }
            } else {
                newZ = groundZ
                actualVz = 0f
            }
        }

        val newPos = Vec3(newX, newY, newZ)
        val newVel = Vec3(actualVx, actualVy, actualVz)

        val posChanged =
            abs(newPos.x - oldPos.x) > 1e-4f ||
                abs(newPos.y - oldPos.y) > 1e-4f ||
                abs(newPos.z - oldPos.z) > 1e-4f
        val rotChanged = rotationDirty || rotationDiffers(newRot, oldRot)
        val velStopped = (oldVel != Vec3.ZERO) && (newVel == Vec3.ZERO)

        state.position = newPos
        state.rotation = newRot
        state.velocity = newVel
        state.rotationDirty = false

        return StepResult(moved = posChanged || rotChanged || velStopped, stoodUp = false)
    }
}

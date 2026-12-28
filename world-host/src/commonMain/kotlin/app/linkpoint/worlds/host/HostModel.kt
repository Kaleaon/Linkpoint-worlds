package app.linkpoint.worlds.host

/**
 * Pure host configuration and terrain model (no IO), shared by the JVM
 * server today and an embedded shell host later.
 *
 * TPV isolation: a world-host never sees or forwards Second Life
 * credentials. Its only credential is its own invite code, checked against
 * the password field a viewer sends to *this* host's login URI — a
 * different secret, for a different service, labeled as such in the login
 * response and welcome page.
 */
data class HostConfig(
    /** Fixed family port for Track A. HTTP and UDP both bind it (different protocols). */
    val port: Int = 18805,
    /** Address advertised to clients in login/seed responses. */
    val advertisedHost: String = "127.0.0.1",
    /** Bind address; loopback by default, 0.0.0.0 only when the owner opts into LAN. */
    val bindAddress: String = "127.0.0.1",
    /**
     * Invite code, or null for open local mode (any name, password ignored).
     * Viewers send the password as `$1$` + MD5 hex; the host compares
     * against MD5(invite) and also accepts the raw code for simple clients.
     */
    val inviteCode: String? = null,
    /** Event-queue long-poll timeout; tests shorten it. */
    val eventQueueTimeoutMs: Long = 25_000,
    /**
     * When true, capture inbound/outbound UDP packets and chat messages into
     * bounded in-memory diagnostic buffers. Disabled by default in production.
     */
    val captureDiagnostics: Boolean = false,
    /** Fixed kinematic simulation tick rate in Hz (default 20 Hz). */
    val tickRateHz: Int = 20,
    /** Minimum interval between periodic CoarseLocationUpdate broadcasts in ms. */
    val coarseLocationIntervalMs: Long = 1_000L,
    /** Inactivity timeout before evicting a silent client with KillObject, in ms. */
    val clientTimeoutMs: Long = 60_000L,
    /** Handshake timeout before evicting an unbound HTTP login (no UDP UseCircuitCode), in ms. */
    val unboundLoginTimeoutMs: Long = 30_000L,
    /** Optional display/region name override (e.g. from a renamed catalog entry). */
    val regionNameOverride: String? = null,
) {
    val authModeLabel: String
        get() =
            if (inviteCode == null) {
                "open local mode (any name; password ignored)"
            } else {
                "invite code required (enter it as the password)"
            }

    fun loginUrl(): String = "http://$advertisedHost:$port/login"

    fun baseUrl(): String = "http://$advertisedHost:$port"
}

/**
 * Region heightfield sampled from the package heightmap (or flat).
 * LayerData always describes a 256x256 m region in 16x16 patches; a
 * varregion package larger than that is served cropped to its first
 * 256x256 m in v1 (documented gap), a smaller one is edge-clamped.
 */
class HostTerrain(
    private val heights: FloatArray,
    val waterHeight: Float,
) {
    init {
        require(heights.size == SIZE * SIZE)
    }

    fun heightAt(
        x: Float,
        y: Float,
    ): Float {
        val ix = x.toInt().coerceIn(0, SIZE - 1)
        val iy = y.toInt().coerceIn(0, SIZE - 1)
        return heights[iy * SIZE + ix]
    }

    /** All 256 patches, three to a LayerData packet as MockGrid streams them. */
    fun patchChunks(): List<List<Triple<Int, Int, FloatArray>>> {
        val patches = ArrayList<Triple<Int, Int, FloatArray>>()
        for (py in 0 until 16) {
            for (px in 0 until 16) {
                patches += Triple(px, py, FloatArray(256) { i -> heights[(py * 16 + i / 16) * SIZE + (px * 16 + i % 16)] })
            }
        }
        return patches.chunked(3)
    }

    companion object {
        const val SIZE = 256

        fun flat(
            height: Float,
            waterHeight: Float,
        ): HostTerrain = HostTerrain(FloatArray(SIZE * SIZE) { height }, waterHeight)

        /**
         * From package `terrain/heightmap.r32` bytes (little-endian float32,
         * row-major, square). Crops heightmaps larger than 256x256 to
         * `[0, 256) x [0, 256)` and edge-clamps smaller ones.
         * Returns null when the entry is absent or malformed.
         */
        fun fromR32(
            bytes: ByteArray?,
            waterHeight: Float,
        ): HostTerrain? {
            if (bytes == null || bytes.size < 4 || bytes.size % 4 != 0) return null
            val samples = bytes.size / 4
            val side = kotlin.math.sqrt(samples.toDouble()).toInt()
            if (side * side != samples || side == 0) return null

            fun sample(
                x: Int,
                y: Int,
            ): Float {
                val sx = x.coerceIn(0, side - 1)
                val sy = y.coerceIn(0, side - 1)
                val off = (sy * side + sx) * 4
                val bits =
                    (bytes[off].toInt() and 0xFF) or ((bytes[off + 1].toInt() and 0xFF) shl 8) or
                        ((bytes[off + 2].toInt() and 0xFF) shl 16) or ((bytes[off + 3].toInt() and 0xFF) shl 24)
                return Float.fromBits(bits)
            }
            return HostTerrain(FloatArray(SIZE * SIZE) { i -> sample(i % SIZE, i / SIZE) }, waterHeight)
        }
    }
}

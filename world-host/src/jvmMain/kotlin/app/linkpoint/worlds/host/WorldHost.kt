package app.linkpoint.worlds.host

import app.linkpoint.worlds.format.Json
import app.linkpoint.worlds.format.LpWorldPackage
import app.linkpoint.worlds.format.PlatformTierBadge
import app.linkpoint.worlds.format.ValidationReport
import app.linkpoint.worlds.format.WorldKind
import app.linkpoint.worlds.format.WorldObject
import app.linkpoint.worlds.format.XmlEscape
import app.linkpoint.worlds.format.json
import app.linkpoint.worlds.format.jsonArr
import app.linkpoint.worlds.format.jsonObj
import app.linkpoint.worlds.format.jsonVec
import com.sun.net.httpserver.HttpExchange
import com.sun.net.httpserver.HttpServer
import java.io.File
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetSocketAddress
import java.net.SocketAddress
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ConcurrentLinkedDeque
import java.util.concurrent.CountDownLatch
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

/**
 * Serves one classic .lpworld over the Linden/OpenSim contract, promoting
 * the Linkpoint viewer's MockGrid fixture wire behavior into production
 * code: XML-RPC login, /get_grid_info, seed capability (EventQueueGet,
 * GetTexture, GetMesh2, ViewerAsset, ExtEnvironment,
 * FetchInventoryDescendents2), and a UDP simulator (RegionHandshake,
 * LayerData terrain from the package heightmap, ObjectUpdate from the
 * scene graph, chat, name lookup, logout).
 *
 * Deliberate v1 limits, stated rather than hidden: interest list is the
 * whole region (no culling — which also satisfies the blueprint rule to
 * defer culling until the first post-spawn AgentUpdate), no economy
 * (balance is honestly 0), no
 * inventory contents, no scripting, no physics/movement authority (the
 * viewer's own avatar object is echoed at spawn; other agents are shown
 * at their spawn), varregions cropped to 256x256 m for LayerData.
 *
 * TPV isolation: this host's only credential is its own invite code. It
 * never receives, stores or forwards Second Life credentials, and its
 * login/welcome text says so.
 */
class WorldHost(
    val pkg: LpWorldPackage,
    val config: HostConfig = HostConfig(),
    val validationReport: ValidationReport = pkg.validate(),
    proceduralBridge: ProceduralWorldBridge = UniFfiProceduralBridge,
) : AutoCloseable {
    init {
        require(pkg.manifest.kind == WorldKind.CLASSIC) {
            "world-host serves classic worlds; '${pkg.manifest.title}' is ${pkg.manifest.kind} (Track B)"
        }
    }

    val regionName: String =
        config.regionNameOverride?.trim()?.takeIf { it.isNotEmpty() }
            ?: pkg.manifest.title.ifBlank { "Linkpoint World" }
    private val classic = pkg.manifest.classic
    val waterHeight: Float = (classic?.waterHeight ?: 20.0).toFloat()
    /**
     * When the package declares `procedural.outputs`, materialize terrain, architecture
     * meshes, and PBR materials once via `worlds-core` UniFFI and reuse the
     * BLAKE3-keyed cache across repeated loads.
     */
    val materializedProcedural: MaterializedProceduralWorld? =
        pkg.manifest.procedural
            ?.takeIf { it.outputs.hasAny() }
            ?.let { ProceduralMaterializer.materialize(it, proceduralBridge) }

    /** Hex BLAKE3 content hash of materialized procedural outputs, or null for static worlds. */
    val proceduralContentHash: String? = materializedProcedural?.contentHashHex

    val terrain: HostTerrain =
        HostTerrain.fromR32(
            pkg.entries["terrain/heightmap.r32"] ?: materializedProcedural?.terrainR32,
            waterHeight,
        ) ?: HostTerrain.flat(waterHeight + 2f, waterHeight)
    val spawn: FloatArray =
        floatArrayOf(
            pkg.manifest.spawn.position
                .getOrElse(0) { 128.0 }
                .toFloat(),
            pkg.manifest.spawn.position
                .getOrElse(1) { 128.0 }
                .toFloat(),
            pkg.manifest.spawn.position
                .getOrElse(2) { 25.0 }
                .toFloat(),
        )

    /** Effective scene objects: static `scene.json` objects plus synthesized procedural meshes. */
    val sceneObjects: List<WorldObject> = if (materializedProcedural == null) {
        pkg.scene.objects
    } else {
        pkg.scene.objects + materializedProcedural.sceneObjects
    }

    private val assetEntries: Map<String, ByteArray> = if (materializedProcedural == null) {
        pkg.entries
    } else {
        LinkedHashMap(pkg.entries).apply { putAll(materializedProcedural.assetBlobs) }
    }

    /** Returns raw bytes for a static or procedurally synthesized asset by UUID. */
    fun getAssetBytes(id: String): ByteArray? = assetEntries["assets/$id"]

    // Scene local ids: objects 1..n in scene order, avatars from 1_000_000.
    private val localIdByObjectId: Map<String, Long> =
        sceneObjects
            .mapIndexed { i, o -> o.id to (i + 1L) }
            .toMap()
    private val objectByLocalId: Map<Long, WorldObject> =
        sceneObjects
            .mapIndexed { i, o -> (i + 1L) to o }
            .toMap()
    private val objectById: Map<String, WorldObject> =
        sceneObjects.associateBy { it.id }
    private val objectByFullId: Map<UUID, WorldObject> =
        sceneObjects.associateBy { o -> ObjectUpdateEncoder.fullIdFor(o.id) }
    val simulation: AvatarSimulation = AvatarSimulation(terrain)

    private val preEncodedTerrainPackets: List<ByteArray> by lazy {
        terrain.patchChunks().map { chunk ->
            WireWriter()
                .u8(TerrainCodec.LAYER_LAND)
                .bin2(TerrainCodec.encodeLayer(chunk))
                .toByteArray()
        }
    }

    private val preEncodedSceneObjectPackets: List<ByteArray> by lazy {
        ObjectUpdateEncoder.batchFromWorldObjects(sceneObjects, localIdByObjectId)
    }

    class Client(
        val agentId: UUID,
        val sessionId: UUID,
        val circuitCode: Int,
        val firstName: String,
        val lastName: String,
        val avatarLocalId: Long,
        val avatar: AvatarState,
        val capToken: String,
    ) {
        @Volatile var address: SocketAddress? = null

        @Volatile var scenarioSent: Boolean = false

        @Volatile var lastActivityMs: Long = System.currentTimeMillis()
        private val eqPollCounter = AtomicInteger(0)
        val eqPolls: Int get() = eqPollCounter.get()

        fun nextEqPoll(): Int = eqPollCounter.incrementAndGet()

        val name: String get() = "$firstName $lastName"
    }

    data class SentPacket(
        val recipientAgentId: UUID,
        val messageId: Int,
        val body: ByteArray,
    )

    private val clientsByCircuit = ConcurrentHashMap<Int, Client>()
    private val clientsByAgent = ConcurrentHashMap<UUID, Client>()
    private val clientsByCapToken = ConcurrentHashMap<String, Client>()
    private val seq = AtomicInteger(0)
    private val random = SecureRandom()
    private val shutdownLatch = CountDownLatch(1)

    @Volatile private var running = true

    @Volatile private var coarseLocationDirty = false

    @Volatile private var lastCoarseBroadcastMs = 0L

    private lateinit var http: HttpServer
    private var httpExecutor: ExecutorService? = null
    private lateinit var udp: DatagramSocket
    private lateinit var simScheduler: ScheduledExecutorService
    val httpPort: Int get() = http.address.port
    val udpPort: Int get() = udp.localPort
    val loginUrl: String get() = config.loginUrl()

    /**
     * Observable for tests/diagnostics: packets received, by message id.
     * Populated only when [HostConfig.captureDiagnostics] is true; bounded to [MAX_DIAGNOSTIC_CAPTURE].
     */
    val packetsReceived = ConcurrentLinkedDeque<Int>()

    /**
     * Observable for tests/diagnostics: chat messages received.
     * Populated only when [HostConfig.captureDiagnostics] is true; bounded to [MAX_DIAGNOSTIC_CAPTURE].
     */
    val chatReceived = ConcurrentLinkedDeque<String>()

    /**
     * Every packet the host tried to send (message id to body), bounded to [MAX_DIAGNOSTIC_CAPTURE].
     * Populated only when [HostConfig.captureDiagnostics] is true.
     * Also the test seam on machines where UDP loopback egress is blocked:
     * drive [handlePacketBytes] in-process and assert on this capture.
     */
    val sentPackets = ConcurrentLinkedDeque<Pair<Int, ByteArray>>()

    /**
     * Per-recipient capture mirroring [sentPackets], bounded to [MAX_DIAGNOSTIC_CAPTURE],
     * for multi-client tests. Populated only when [HostConfig.captureDiagnostics] is true.
     */
    val sentPacketsByRecipient = ConcurrentLinkedDeque<SentPacket>()

    /**
     * Per-recipient capture (agentId, messageId, body), bounded to [MAX_DIAGNOSTIC_CAPTURE],
     * for multi-client tests. Populated only when [HostConfig.captureDiagnostics] is true.
     */
    val sentPacketsTo = ConcurrentLinkedDeque<Triple<UUID, Int, ByteArray>>()
    private val packetsReceivedCount = AtomicInteger(0)
    private val chatReceivedCount = AtomicInteger(0)
    private val sentPacketsCount = AtomicInteger(0)
    private val sentPacketsByRecipientCount = AtomicInteger(0)
    private val sentPacketsToCount = AtomicInteger(0)

    private fun <T> recordDiagnostic(
        buffer: ConcurrentLinkedDeque<T>,
        counter: AtomicInteger,
        value: T,
    ) {
        if (counter.get() >= MAX_DIAGNOSTIC_CAPTURE) return
        if (counter.incrementAndGet() <= MAX_DIAGNOSTIC_CAPTURE) {
            buffer.addLast(value)
        } else {
            counter.decrementAndGet()
        }
    }

    fun start(): WorldHost {
        val bind = java.net.InetAddress.getByName(config.bindAddress)
        http = HttpServer.create(InetSocketAddress(bind, config.port), 0)
        val executor = Executors.newCachedThreadPool { r -> Thread(r, "world-host-http").apply { isDaemon = true } }
        httpExecutor = executor
        http.executor = executor
        http.createContext("/login") { ex -> handleLogin(ex) }
        // A4 LAN directory (ARCHITECTURE §4.1): announce + invite join on
        // the same fixed port. The entry shape is the world-directory
        // schema (WORLD-FORMAT §8); world-host emits it directly rather
        // than depending on world-directory, and the directory/explorer
        // harnesses parse this output to prove the contract.
        http.createContext("/directory.json") { ex ->
            reply(ex, 200, "application/json", directoryDocumentJson().render().toByteArray())
        }
        http.createContext("/directory/join") { ex -> handleDirectoryJoin(ex) }
        http.createContext("/get_grid_info") { ex -> reply(ex, 200, "application/xml", gridInfoXml().toByteArray()) }
        http.createContext("/seed") { ex ->
            val client = authenticateCap(ex, "/seed") ?: return@createContext
            ex.requestBody.readBytes()
            val base = config.baseUrl()
            val token = client.capToken
            val caps =
                linkedMapOf(
                    "EventQueueGet" to "$base/eq/$token",
                    "GetTexture" to "$base/tex/$token",
                    "GetMesh2" to "$base/mesh/$token",
                    "ViewerAsset" to "$base/asset/$token",
                    "ExtEnvironment" to "$base/env/$token",
                    "FetchInventoryDescendents2" to "$base/inv/$token",
                )
            reply(ex, 200, "application/llsd+xml", LlsdXml.render(caps).toByteArray())
        }
        http.createContext("/eq") { ex ->
            val client = authenticateCap(ex, "/eq") ?: return@createContext
            handleEventQueue(ex, client)
        }
        http.createContext("/env") { ex ->
            authenticateCap(ex, "/env") ?: return@createContext
            reply(ex, 200, "application/llsd+xml", LlsdXml.render(environmentBody()).toByteArray())
        }
        http.createContext("/inv") { ex ->
            authenticateCap(ex, "/inv") ?: return@createContext
            ex.requestBody.readBytes()
            reply(ex, 200, "application/llsd+xml", LlsdXml.render(mapOf("folders" to emptyList<Any>())).toByteArray())
        }
        http.createContext("/tex") { ex ->
            authenticateCap(ex, "/tex") ?: return@createContext
            serveAsset(ex, queryParam(ex, "texture_id"), "image/x-j2c")
        }
        http.createContext("/mesh") { ex ->
            authenticateCap(ex, "/mesh") ?: return@createContext
            serveAsset(ex, queryParam(ex, "mesh_id"), "application/vnd.ll.mesh")
        }
        http.createContext("/asset") { ex ->
            authenticateCap(ex, "/asset") ?: return@createContext
            val id =
                queryParam(ex, "sound_id") ?: queryParam(ex, "notecard_id")
                    ?: queryParam(ex, "texture_id") ?: queryParam(ex, "mesh_id")
            serveAsset(ex, id, "application/octet-stream")
        }
        http.createContext("/") { ex ->
            if (ex.requestURI.path == "/" || ex.requestURI.path == "/welcome") {
                reply(ex, 200, "text/html; charset=utf-8", welcomeHtml().toByteArray(Charsets.UTF_8))
            } else {
                reply(ex, 404, "text/plain", "not found".toByteArray())
            }
        }
        http.start()

        udp = DatagramSocket(config.port, bind).apply { soTimeout = 200 }
        Thread(::udpLoop, "world-host-udp").apply {
            isDaemon = true
            start()
        }

        val tickMs = (1000L / config.tickRateHz.coerceAtLeast(1)).coerceAtLeast(1L)
        simScheduler =
            Executors.newSingleThreadScheduledExecutor { r ->
                Thread(r, "world-host-sim").apply { isDaemon = true }
            }
        simScheduler.scheduleAtFixedRate(
            { if (running) runCatching { stepSimulation() } },
            tickMs,
            tickMs,
            TimeUnit.MILLISECONDS,
        )
        return this
    }

    // ---- HTTP: login / grid info / caps ------------------------------------

    private fun handleLogin(ex: HttpExchange) {
        val body = ex.requestBody.readBytes().decodeToString()
        val first = xmlMember(body, "first")?.trim().orEmpty().ifBlank { "Resident" }
        val last = xmlMember(body, "last")?.trim().orEmpty().ifBlank { "Resident" }
        val passwd = xmlMember(body, "passwd").orEmpty()
        if (!inviteAccepted(passwd)) {
            reply(
                ex,
                200,
                "text/xml",
                loginFailureXml(
                    "This world requires an invite code. Enter it as the password. " +
                        "(World-host invite codes are not Second Life credentials.)",
                ).toByteArray(),
            )
            return
        }
        val agentId = UUID.nameUUIDFromBytes("linkpoint-worlds-agent:$first $last".toByteArray())
        val avatarLocalId = 1_000_000L + (agentId.leastSignificantBits and 0xFFFFF)
        val nowMs = System.currentTimeMillis()
        val client =
            Client(
                agentId = agentId,
                sessionId = UUID.randomUUID(),
                circuitCode = (random.nextInt() and 0x7FFFFFFF).coerceAtLeast(1),
                firstName = first,
                lastName = last,
                avatarLocalId = avatarLocalId,
                avatar =
                    AvatarState(
                        localId = avatarLocalId,
                        position = simulation.spawnPosition(spawn),
                        lastUpdateTimeMs = nowMs,
                    ),
                capToken = mintCapToken(),
            )
        clientsByAgent.compute(agentId) { _, prior ->
            if (prior != null) {
                clientsByCircuit.remove(prior.circuitCode, prior)
                clientsByCapToken.remove(prior.capToken, prior)
            }
            clientsByCircuit[client.circuitCode] = client
            clientsByCapToken[client.capToken] = client
            client
        }
        reply(ex, 200, "text/xml", loginSuccessXml(client).toByteArray())
    }

    private fun mintCapToken(): String {
        val buf = ByteArray(24)
        random.nextBytes(buf)
        return buf.joinToString("") { "%02x".format(it) }
    }

    private fun authenticateCap(
        ex: HttpExchange,
        prefix: String,
    ): Client? {
        val path = ex.requestURI.path ?: ""
        val expectedPrefix = "$prefix/"
        val token = if (path.startsWith(expectedPrefix)) path.removePrefix(expectedPrefix) else ""
        val client = if (token.isNotEmpty() && '/' !in token) clientsByCapToken[token] else null
        if (client == null) {
            runCatching { ex.requestBody.readBytes() }
            reply(ex, 403, "text/plain", "forbidden".toByteArray())
            return null
        }
        return client
    }

    private fun inviteAccepted(passwd: String): Boolean {
        val invite = config.inviteCode ?: return true
        if (passwd == invite) return true
        // Viewers send "$1$" + MD5 hex of the typed password.
        return passwd.equals("\$1\$" + md5Hex(invite), ignoreCase = true)
    }

    // ---- HTTP: LAN directory announce / join (A4) --------------------------

    /** This hosted world as a world-directory entry (WORLD-FORMAT §8). */
    fun directoryEntryJson(): Json.Obj {
        val m = pkg.manifest
        val nick =
            regionName
                .lowercase()
                .replace(Regex("[^a-z0-9]+"), "-")
                .trim('-')
                .ifBlank { "linkpoint-world" }
        val validationStatus =
            when {
                validationReport.ok && validationReport.issues.isEmpty() -> "ok"
                validationReport.ok -> "warnings"
                else -> "errors"
            }
        val tierBadge =
            if (!validationReport.ok) {
                PlatformTierBadge.NEEDS_FIXES
            } else {
                validationReport.tierSummary.badge
            }
        val platformTiers = validationReport.tierSummary.tiers
        return jsonObj(
            "entryId" to "lan:${m.id}".json(),
            "entryKind" to "lan_invite".json(),
            "title" to regionName.json(),
            "description" to m.description.takeIf { it.isNotEmpty() }.json(),
            "owner" to
                m.author.name
                    .takeIf { it.isNotEmpty() }
                    .json(),
            "license" to m.license.takeIf { it.isNotEmpty() }.json(),
            "maturity" to (m.maturity?.name ?: m.rawMaturity).json(),
            "contentWarnings" to m.contentWarnings.takeIf { it.isNotEmpty() }?.jsonArr(),
            "tags" to m.tags.takeIf { it.isNotEmpty() }?.jsonArr(),
            "inviteRequired" to (config.inviteCode != null).takeIf { it }?.json(),
            "version" to 1.json(),
            "grid" to
                jsonObj(
                    "gridKey" to nick.json(),
                    "gridName" to "$regionName (Linkpoint World)".json(),
                    "loginUri" to loginUrl.json(),
                    "gridInfoUri" to (config.baseUrl() + "/get_grid_info").json(),
                    "regionName" to regionName.json(),
                    "spawn" to m.spawn.position.jsonVec(),
                ),
            "package" to
                jsonObj(
                    "worldId" to m.id.json(),
                    "kind" to "classic".json(),
                    "hasMapTile" to
                        pkg.entries
                            .containsKey("map.png")
                            .takeIf { it }
                            ?.json(),
                ),
            "verification" to
                jsonObj(
                    "signed" to false.json(),
                    "authorKey" to m.author.key.json(),
                    "validationStatus" to validationStatus.json(),
                    "validationSummary" to validationReport.toSummary().toJson(),
                ),
            "platformSupport" to
                jsonObj(
                    "classicViewer" to true.json(),
                    "manifoldViewer" to false.json(),
                    "textClient" to true.json(),
                    "tierBadge" to
                        tierBadge
                            .takeIf { it != PlatformTierBadge.UNKNOWN }
                            ?.name
                            ?.lowercase()
                            ?.json(),
                    "platformTiers" to
                        platformTiers.takeIf { it.isNotEmpty() }?.let { tiers ->
                            Json.Arr(
                                tiers.map { t ->
                                    jsonObj(
                                        "tier" to t.tier.name.lowercase().json(),
                                        "status" to t.status.name.lowercase().json(),
                                        "budgetBytes" to t.budgetBytes.json(),
                                        "packageBytes" to t.packageBytes.json(),
                                        "summary" to t.summary.takeIf { it.isNotEmpty() }.json(),
                                    )
                                },
                            )
                        },
                ),
        )
    }

    fun directoryDocumentJson(): Json.Obj =
        jsonObj(
            "schemaVersion" to 1.json(),
            "entries" to Json.Arr(listOf(directoryEntryJson())),
        )

    /**
     * Invite-code join check for the explorer/directory client: same code
     * as `/login` (raw form; the MD5 viewer form is also accepted). The
     * code is checked here and never echoed back or stored.
     */
    private fun handleDirectoryJoin(ex: HttpExchange) {
        val body = ex.requestBody.readBytes().decodeToString()
        val code = runCatching { (Json.parse(body) as? Json.Obj)?.str("code") }.getOrNull() ?: ""
        if (!inviteAccepted(code)) {
            reply(
                ex,
                403,
                "application/json",
                jsonObj(
                    "error" to
                        (
                            "invite code refused — this world requires the host's invite code " +
                                "(not a Second Life credential)"
                        ).json(),
                ).render().toByteArray(),
            )
            return
        }
        reply(
            ex,
            200,
            "application/json",
            jsonObj(
                "entry" to directoryEntryJson(),
                "loginUri" to loginUrl.json(),
                "gridName" to "$regionName (Linkpoint World)".json(),
            ).render().toByteArray(),
        )
    }

    private fun loginSuccessXml(c: Client): String {
        val invRoot = UUID.nameUUIDFromBytes("linkpoint-worlds-inventory:${c.agentId}".toByteArray())

        fun member(
            name: String,
            value: String,
        ) = "<member><name>$name</name><value><string>${LlsdXml.escape(value)}</string></value></member>"

        fun memberInt(
            name: String,
            value: Int,
        ) = "<member><name>$name</name><value><i4>$value</i4></value></member>"
        return """<?xml version="1.0"?><methodResponse><params><param><value><struct>
            ${member("login", "true")}
            ${member("agent_id", c.agentId.toString())}
            ${member("session_id", c.sessionId.toString())}
            ${member("secure_session_id", UUID.randomUUID().toString())}
            ${memberInt("circuit_code", c.circuitCode)}
            ${member("sim_ip", config.advertisedHost)}
            ${memberInt("sim_port", udpPort)}
            ${member("seed_capability", "${config.baseUrl()}/seed/${c.capToken}")}
            ${member("first_name", "\"${c.firstName}\"")}
            ${member("last_name", c.lastName)}
            ${memberInt("region_x", 256000)}
            ${memberInt("region_y", 256256)}
            ${member("message", "Welcome to $regionName — a Linkpoint World (${config.authModeLabel}).")}
            <member><name>inventory-root</name><value><array><data><value><struct>
              <member><name>folder_id</name><value><string>$invRoot</string></value></member></struct></value></data></array></value></member>
            <member><name>inventory-skeleton</name><value><array><data>
              <value><struct>
                <member><name>folder_id</name><value><string>$invRoot</string></value></member>
                <member><name>parent_id</name><value><string>${UUID(0, 0)}</string></value></member>
                <member><name>name</name><value><string>My Inventory</string></value></member>
                <member><name>type_default</name><value><i4>8</i4></value></member>
                <member><name>version</name><value><i4>1</i4></value></member>
              </struct></value>
            </data></array></value></member>
            <member><name>buddy-list</name><value><array><data></data></array></value></member>
            </struct></value></param></params></methodResponse>"""
    }

    private fun loginFailureXml(message: String): String =
        """<?xml version="1.0"?><methodResponse><params><param><value><struct>
            <member><name>login</name><value><string>false</string></value></member>
            <member><name>reason</name><value><string>key</string></value></member>
            <member><name>message</name><value><string>${LlsdXml.escape(message)}</string></value></member>
            </struct></value></param></params></methodResponse>"""

    private fun gridInfoXml(): String {
        val nick =
            regionName
                .lowercase()
                .replace(Regex("[^a-z0-9]+"), "-")
                .trim('-')
                .ifBlank { "linkpoint-world" }
        return """<?xml version="1.0"?><gridinfo>
            <gridnick>${LlsdXml.escape(nick)}</gridnick>
            <gridname>${LlsdXml.escape(regionName)} (Linkpoint World)</gridname>
            <login>${LlsdXml.escape(loginUrl)}</login>
            <welcome>${LlsdXml.escape(config.baseUrl() + "/welcome")}</welcome>
            <economy></economy><about>${LlsdXml.escape(pkg.manifest.description)}</about>
            </gridinfo>"""
    }

    private fun welcomeHtml(): String {
        val description =
            pkg.manifest.description
                .takeIf { it.isNotBlank() }
                ?.let { "<p>${LlsdXml.escape(it)}</p>" }
                .orEmpty()
        return "<!doctype html><html lang=\"en\"><head>" +
            "<meta charset=\"utf-8\">" +
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">" +
            "<title>${LlsdXml.escape(regionName)}</title>" +
            "<style>code { overflow-wrap: break-word; overflow-wrap: anywhere; }</style>" +
            "</head><body><main>" +
            "<h1>${LlsdXml.escape(regionName)}</h1>" +
            description +
            "<p>A Linkpoint World served by world-host. Login URI: <code>${LlsdXml.escape(loginUrl)}</code></p>" +
            "<p>Access: ${LlsdXml.escape(config.authModeLabel)}. " +
            "This host never asks for or forwards Second Life credentials.</p>" +
            "</main></body></html>"
    }

    private fun handleEventQueue(
        ex: HttpExchange,
        client: Client,
    ) {
        ex.requestBody.readBytes()
        val pollNum = client.nextEqPoll()
        if (pollNum == 1) {
            val parcel = pkg.scene.parcels.firstOrNull()
            val events =
                listOf(
                    mapOf(
                        "message" to "ParcelProperties",
                        "body" to
                            mapOf(
                                "ParcelData" to
                                    listOf(
                                        mapOf(
                                            "LocalID" to 1,
                                            "Name" to (parcel?.name ?: regionName),
                                            "Desc" to (parcel?.description ?: pkg.manifest.description),
                                            "Area" to 65536,
                                            "OwnerID" to UUID(0, 0),
                                            "MaxPrims" to 15000,
                                            "TotalPrims" to sceneObjects.size,
                                        ),
                                    ),
                            ),
                    ),
                )
            reply(ex, 200, "application/llsd+xml", LlsdXml.render(mapOf("id" to pollNum, "events" to events)).toByteArray())
        } else {
            try {
                shutdownLatch.await(config.eventQueueTimeoutMs, TimeUnit.MILLISECONDS)
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
            }
            if (!running) {
                runCatching { ex.close() }
                return
            }
            reply(
                ex,
                200,
                "application/llsd+xml",
                LlsdXml.render(mapOf("id" to pollNum, "events" to emptyList<Any>())).toByteArray(),
            )
        }
    }

    private fun environmentBody(): Map<String, Any> =
        mapOf(
            "environment" to
                mapOf(
                    "day_length" to 14400,
                    "day_offset" to 0,
                    "day_cycle" to
                        mapOf(
                            "tracks" to
                                listOf(
                                    listOf(mapOf("key_keyframe" to 0.0, "key_name" to "w")),
                                    listOf(mapOf("key_keyframe" to 0.0, "key_name" to "s")),
                                ),
                            "frames" to
                                mapOf(
                                    "w" to
                                        mapOf(
                                            "type" to "water",
                                            "water_fog_color" to listOf(0.05, 0.2, 0.3),
                                            "water_fog_density" to 2.0,
                                        ),
                                    "s" to
                                        mapOf(
                                            "type" to "sky",
                                            "sunlight_color" to listOf(0.73, 0.78, 0.9),
                                            "sun_rotation" to listOf(0.0, -0.5, 0.0, 0.8660254),
                                            "legacy_haze" to
                                                mapOf(
                                                    "ambient_color" to listOf(0.25, 0.25, 0.25),
                                                    "blue_horizon" to listOf(0.5, 0.5, 0.64),
                                                    "blue_density" to listOf(0.24, 0.45, 0.76),
                                                    "haze_density" to 0.7,
                                                    "haze_horizon" to 0.19,
                                                    "density_multiplier" to 0.0001,
                                                ),
                                        ),
                                ),
                        ),
                ),
        )

    private fun serveAsset(
        ex: HttpExchange,
        id: String?,
        contentType: String,
    ) {
        val data = id?.let { assetEntries["assets/$it"] }
        if (data == null) {
            reply(ex, 404, "text/plain", ByteArray(0))
        } else {
            reply(ex, 200, contentType, data)
        }
    }

    private fun queryParam(
        ex: HttpExchange,
        name: String,
    ): String? =
        ex.requestURI.query
            ?.split('&')
            ?.firstOrNull { it.startsWith("$name=") }
            ?.substringAfter('=')
            ?.takeIf { it.isNotEmpty() }

    private fun reply(
        ex: HttpExchange,
        status: Int,
        type: String,
        body: ByteArray,
    ) {
        try {
            ex.responseHeaders.add("Content-Type", type)
            ex.sendResponseHeaders(status, if (body.isEmpty()) -1 else body.size.toLong())
            if (body.isNotEmpty()) ex.responseBody.use { it.write(body) }
            ex.close()
        } catch (_: java.io.IOException) {
            // client went away
        }
    }

    // ---- UDP simulator ------------------------------------------------------

    private fun send(
        client: Client,
        messageId: Int,
        body: ByteArray,
        reliable: Boolean = false,
    ) {
        if (config.captureDiagnostics) {
            recordDiagnostic(sentPackets, sentPacketsCount, messageId to body)
            recordDiagnostic(
                sentPacketsByRecipient,
                sentPacketsByRecipientCount,
                SentPacket(client.agentId, messageId, body),
            )
            recordDiagnostic(sentPacketsTo, sentPacketsToCount, Triple(client.agentId, messageId, body))
        }
        val addr = client.address ?: return
        val bytes =
            PacketCodec.encode(
                seq.incrementAndGet(),
                if (reliable) PacketFlags.RELIABLE else 0,
                messageId,
                body,
            )
        try {
            udp.send(DatagramPacket(bytes, bytes.size, addr))
        } catch (_: java.io.IOException) {
        }
    }

    private fun udpLoop() {
        val buf = ByteArray(4096)
        while (running) {
            val dp = DatagramPacket(buf, buf.size)
            try {
                udp.receive(dp)
            } catch (_: java.net.SocketTimeoutException) {
                continue
            } catch (_: java.io.IOException) {
                if (!running) return else continue
            }
            handlePacketBytes(buf.copyOf(dp.length), dp.socketAddress)
        }
    }

    /**
     * One inbound UDP datagram, decoded and dispatched. The socket loop
     * calls this; tests may call it directly where UDP egress is blocked.
     */
    fun handlePacketBytes(
        bytes: ByteArray,
        from: SocketAddress,
    ) {
        val packet = runCatching { PacketCodec.decode(bytes, bytes.size) }.getOrNull() ?: return
        if (config.captureDiagnostics) {
            recordDiagnostic(packetsReceived, packetsReceivedCount, packet.messageId)
        }
        val client = identify(packet, from) ?: return
        client.lastActivityMs = System.currentTimeMillis()
        if (packet.reliable) {
            val ack = WireWriter().u8(1).u32(packet.sequence.toLong() and 0xFFFFFFFFL).toByteArray()
            send(client, Msg.PacketAck, ack)
        }
        runCatching { handleUdp(client, packet) }
    }

    /**
     * Identify a logged-in client for an inbound UDP packet.
     *
     * Handshake messages (UseCircuitCode, CompleteAgentMovement) must present
     * matching circuitCode, sessionId, and agentId, and may only bind a client
     * whose address is unbound or already matches [from]. All other messages
     * require an already-bound source address.
     */
    private fun identify(
        packet: Packet,
        from: SocketAddress,
    ): Client? {
        val r = WireReader(packet.body)
        return when (packet.messageId) {
            Msg.UseCircuitCode -> {
                val code = runCatching { r.u32().toInt() }.getOrNull() ?: return null
                val session = runCatching { r.uuid() }.getOrNull() ?: return null
                val agent = runCatching { r.uuid() }.getOrNull() ?: return null
                val client = clientsByCircuit[code] ?: return null
                if (client.sessionId != session || client.agentId != agent) return null
                bindHandshake(client, from)
            }

            Msg.CompleteAgentMovement -> {
                val agent = runCatching { r.uuid() }.getOrNull() ?: return null
                val session = runCatching { r.uuid() }.getOrNull() ?: return null
                val code = runCatching { r.u32().toInt() }.getOrNull() ?: return null
                val client = clientsByCircuit[code] ?: return null
                if (client.agentId != agent || client.sessionId != session || client.circuitCode != code) return null
                bindHandshake(client, from)
            }

            else -> {
                clientsByCircuit.values.firstOrNull { it.address == from }
            }
        }
    }

    private fun bindHandshake(
        client: Client,
        from: SocketAddress,
    ): Client? {
        if (clientsByCircuit.values.any { it !== client && it.address == from }) return null
        synchronized(client) {
            val current = client.address
            if (current != null && current != from) return null
            client.address = from
        }
        return client
    }

    private fun matchesAgentData(
        r: WireReader,
        client: Client,
    ): Boolean {
        val agent = runCatching { r.uuid() }.getOrNull() ?: return false
        val session = runCatching { r.uuid() }.getOrNull() ?: return false
        return agent == client.agentId && session == client.sessionId
    }

    private fun handleUdp(
        client: Client,
        packet: Packet,
    ) {
        when (packet.messageId) {
            Msg.UseCircuitCode -> {
                Unit
            }

            // circuit accepted; movement completes next
            Msg.CompleteAgentMovement -> {
                if (!client.scenarioSent) {
                    client.scenarioSent = true
                    Thread({ sendScenario(client) }, "world-host-scenario").apply {
                        isDaemon = true
                        start()
                    }
                }
            }

            Msg.RegionHandshakeReply -> {
                Unit
            }

            Msg.AgentThrottle -> {
                Unit
            }

            Msg.AgentUpdate -> {
                val r = WireReader(packet.body)
                if (!matchesAgentData(r, client)) return
                // Preserve post-spawn AgentUpdate guard: ignore movement input
                // until scenarioSent is true so pre-spawn zero coordinates never
                // move the avatar.
                if (!client.scenarioSent) return
                val bx = r.f32()
                val by = r.f32()
                val bz = r.f32()
                val bodyRot = Quat.fromWireXyz(bx, by, bz)
                r.bytes(12) // HeadRotation (3 f32)
                r.u8() // State
                r.bytes(48) // CameraCenter, At, Left, Up (4 * vec3)
                r.f32() // Far
                val controlFlags = r.u32().toInt()
                synchronized(client) {
                    simulation.applyAgentUpdate(client.avatar, bodyRot, controlFlags, System.currentTimeMillis())
                }
            }

            Msg.AgentRequestSit -> {
                val r = WireReader(packet.body)
                if (!matchesAgentData(r, client)) return
                val targetId = r.uuid()
                val offsetArr = r.vec3()
                val obj = objectByFullId[targetId]
                val targetLocalId = obj?.let { localIdByObjectId[it.id] }
                if (obj == null || targetLocalId == null) {
                    send(
                        client,
                        Msg.AvatarSitResponse,
                        WireWriter()
                            .uuid(UUID(0, 0))
                            .bool(false)
                            .vec3(0f, 0f, 0f)
                            .vec3(0f, 0f, 0f)
                            .vec3(0f, 0f, 0f)
                            .vec3(0f, 0f, 0f)
                            .bool(false)
                            .toByteArray(),
                        reliable = true,
                    )
                    return
                }
                val offset = Vec3(offsetArr[0], offsetArr[1], offsetArr[2])
                val objWorldPos = objectWorldPosition(obj)
                synchronized(client) {
                    simulation.sitOnObject(client.avatar, targetLocalId, objWorldPos, offset, System.currentTimeMillis())
                }
                send(
                    client,
                    Msg.AvatarSitResponse,
                    WireWriter()
                        .uuid(targetId)
                        .bool(false)
                        .vec3(offset.x, offset.y, offset.z)
                        .vec3(0f, 0f, 0f)
                        .vec3(0f, 0f, 0f)
                        .vec3(0f, 0f, 0f)
                        .bool(false)
                        .toByteArray(),
                    reliable = true,
                )
                broadcastAvatarFull(client)
                coarseLocationDirty = true
            }

            Msg.AgentSit -> {
                val r = WireReader(packet.body)
                if (!matchesAgentData(r, client)) return
                val isSeated = synchronized(client) { client.avatar.isSeated }
                if (isSeated) {
                    broadcastAvatarFull(client)
                }
            }

            Msg.TeleportLocationRequest -> {
                val r = WireReader(packet.body)
                if (!matchesAgentData(r, client)) return
                r.u64() // regionHandle (in-region teleports only)
                val posArr = r.vec3()
                val lookArr = r.vec3()
                performLocalTeleport(client, posArr[0], posArr[1], posArr[2], lookArr[0], lookArr[1], lookArr[2])
            }

            Msg.TeleportLandmarkRequest -> {
                val r = WireReader(packet.body)
                if (!matchesAgentData(r, client)) return
                val landmarkId = r.uuid()
                val targetObj = objectByFullId[landmarkId]
                val dest = if (targetObj != null) objectWorldPosition(targetObj) else simulation.spawnPosition(spawn)
                performLocalTeleport(client, dest.x, dest.y, dest.z, 1f, 0f, 0f)
            }

            Msg.ChatFromViewer -> {
                val r = WireReader(packet.body)
                if (!matchesAgentData(r, client)) return
                val text = r.str2()
                if (config.captureDiagnostics) {
                    recordDiagnostic(chatReceived, chatReceivedCount, text)
                }
                val pos = synchronized(client) { client.avatar.worldPosition() }
                val body =
                    WireWriter()
                        .str1(client.name)
                        .uuid(client.agentId)
                        .uuid(client.agentId)
                        .u8(1)
                        .u8(1)
                        .u8(1)
                        .vec3(pos.x, pos.y, pos.z)
                        .str2(text)
                        .toByteArray()
                for (other in clientsByCircuit.values) send(other, Msg.ChatFromSimulator, body)
            }

            Msg.UUIDNameRequest -> {
                val r = WireReader(packet.body)
                val n = r.u8()
                val ids = List(n) { r.uuid() }
                val w = WireWriter().u8(n)
                for (id in ids) {
                    val known = clientsByAgent[id]
                    if (known != null) {
                        w.uuid(id).str1(known.firstName).str1(known.lastName)
                    } else {
                        w.uuid(id).str1("Unknown").str1("Resident")
                    }
                }
                send(client, Msg.UUIDNameReply, w.toByteArray())
            }

            Msg.MoneyBalanceRequest -> {
                send(
                    client,
                    Msg.MoneyBalanceReply,
                    WireWriter()
                        .uuid(client.agentId)
                        .uuid(UUID(0, 0))
                        .bool(true)
                        .s32(0)
                        .s32(0)
                        .s32(0)
                        .str1("")
                        .s32(0)
                        .uuid(UUID(0, 0))
                        .bool(false)
                        .uuid(UUID(0, 0))
                        .bool(false)
                        .s32(0)
                        .str1("")
                        .toByteArray(),
                )
            }

            Msg.ObjectSelect -> {
                val r = WireReader(packet.body)
                if (!matchesAgentData(r, client)) return
                val n = r.u8()
                val localIds = List(n) { r.u32() }
                sendObjectProperties(client, localIds)
            }

            Msg.RequestObjectPropertiesFamily -> {
                val r = WireReader(packet.body)
                if (!matchesAgentData(r, client)) return
                val flags = r.u32()
                val objectId = r.uuid()
                val obj = objectByFullId[objectId]
                val w =
                    WireWriter()
                        .u32(flags)
                        .uuid(objectId)
                        .uuid(UUID(0, 0))
                        .uuid(UUID(0, 0))
                repeat(5) { w.u32(0x7FFFFFFFL) }
                w
                    .s32(0)
                    .u8(0)
                    .s32(0)
                    .u32(0)
                    .uuid(UUID(0, 0))
                    .str1(obj?.name ?: "")
                    .str1(obj?.text ?: "")
                send(client, Msg.ObjectPropertiesFamily, w.toByteArray())
            }

            Msg.StartPingCheck -> {
                val pingId = if (packet.body.isNotEmpty()) packet.body[0].toInt() and 0xFF else 0
                send(client, Msg.CompletePingCheck, WireWriter().u8(pingId).toByteArray())
            }

            Msg.LogoutRequest -> {
                val r = WireReader(packet.body)
                if (!matchesAgentData(r, client)) return
                send(
                    client,
                    Msg.LogoutReply,
                    WireWriter()
                        .uuid(client.agentId)
                        .uuid(client.sessionId)
                        .u8(1)
                        .uuid(UUID(0, 0))
                        .toByteArray(),
                )
                removeClientAndBroadcastKill(client)
            }
        }
    }

    private fun objectWorldPosition(obj: WorldObject): Vec3 {
        var x = obj.position.getOrElse(0) { 0.0 }.toFloat()
        var y = obj.position.getOrElse(1) { 0.0 }.toFloat()
        var z = obj.position.getOrElse(2) { 0.0 }.toFloat()
        var parentId = obj.parentId
        var depth = 0
        while (parentId.isNotEmpty() && depth < 16) {
            val parent = objectById[parentId] ?: break
            x += parent.position.getOrElse(0) { 0.0 }.toFloat()
            y += parent.position.getOrElse(1) { 0.0 }.toFloat()
            z += parent.position.getOrElse(2) { 0.0 }.toFloat()
            parentId = parent.parentId
            depth++
        }
        return Vec3(x, y, z)
    }

    private fun performLocalTeleport(
        client: Client,
        destX: Float,
        destY: Float,
        destZ: Float,
        lookAtX: Float,
        lookAtY: Float,
        lookAtZ: Float,
    ) {
        val clamped =
            synchronized(client) {
                simulation.teleport(client.avatar, destX, destY, destZ, lookAtX, lookAtY, System.currentTimeMillis())
            }
        val lx = if (lookAtX.isFinite()) lookAtX else 1f
        val ly = if (lookAtY.isFinite()) lookAtY else 0f
        val lz = if (lookAtZ.isFinite()) lookAtZ else 0f
        send(
            client,
            Msg.TeleportLocal,
            WireWriter()
                .uuid(client.agentId)
                .u32(0L)
                .vec3(clamped.x, clamped.y, clamped.z)
                .vec3(lx, ly, lz)
                .u32(0L)
                .toByteArray(),
            reliable = true,
        )
        broadcastAvatarFull(client)
        coarseLocationDirty = true
    }

    private fun removeClientAndBroadcastKill(client: Client) {
        val wasBound = synchronized(client) { client.address != null }
        val removedCircuit = clientsByCircuit.remove(client.circuitCode, client)
        clientsByAgent.remove(client.agentId, client)
        clientsByCapToken.remove(client.capToken, client)
        if (!removedCircuit || !wasBound) return
        val remaining = clientsByCircuit.values.filter { it !== client && it.address != null }
        if (remaining.isNotEmpty()) {
            val killBody = WireWriter().u8(1).u32(client.avatarLocalId).toByteArray()
            for (other in remaining) {
                send(other, Msg.KillObject, killBody, reliable = true)
                sendCoarseLocationUpdate(other, remaining)
            }
        }
        coarseLocationDirty = true
    }

    /**
     * Advance the fixed-tick simulation by [dtSec] seconds at wall-clock [nowMs].
     * Called automatically by the 20 Hz scheduler and directly callable by tests.
     */
    fun stepSimulation(
        dtSec: Float = 1f / config.tickRateHz.coerceAtLeast(1),
        nowMs: Long = System.currentTimeMillis(),
    ) {
        // Evict inactive bound clients (with KillObject) and timed-out unbound HTTP logins (silently).
        val timedOut =
            clientsByCircuit.values.filter { client ->
                val timeoutMs = if (client.address != null) config.clientTimeoutMs else config.unboundLoginTimeoutMs
                nowMs - client.lastActivityMs > timeoutMs
            }
        for (stale in timedOut) {
            removeClientAndBroadcastKill(stale)
        }

        val activeClients = clientsByCircuit.values.filter { it.address != null && it.scenarioSent }
        if (activeClients.isEmpty()) return

        val terseEntries = ArrayList<TerseObjectUpdateCodec.Entry>()
        val stoodUpClients = ArrayList<Client>()

        for (client in activeClients) {
            val result: StepResult
            val entry: TerseObjectUpdateCodec.Entry?
            synchronized(client) {
                result = simulation.stepAvatar(client.avatar, dtSec)
                entry =
                    if (result.moved && !result.stoodUp && !client.avatar.isSeated) {
                        TerseObjectUpdateCodec.Entry(
                            localId = client.avatar.localId,
                            isAvatar = true,
                            position = client.avatar.position,
                            velocity = client.avatar.velocity,
                            rotation = client.avatar.rotation,
                        )
                    } else {
                        null
                    }
            }
            if (result.stoodUp) {
                stoodUpClients += client
            } else if (entry != null) {
                terseEntries += entry
            }
        }

        for (client in stoodUpClients) {
            broadcastAvatarFull(client)
            coarseLocationDirty = true
        }

        if (terseEntries.isNotEmpty()) {
            for (chunk in terseEntries.chunked(TerseObjectUpdateCodec.MAX_ENTRIES_PER_PACKET)) {
                val body = TerseObjectUpdateCodec.encode(chunk)
                for (recipient in activeClients) {
                    send(recipient, Msg.ImprovedTerseObjectUpdate, body)
                }
            }
            coarseLocationDirty = true
        }

        if (coarseLocationDirty && nowMs - lastCoarseBroadcastMs >= config.coarseLocationIntervalMs) {
            lastCoarseBroadcastMs = nowMs
            coarseLocationDirty = false
            for (recipient in activeClients) {
                sendCoarseLocationUpdate(recipient, activeClients)
            }
        }
    }

    /** Snapshot an avatar's current authoritative state for diagnostics/tests. */
    fun avatarPosition(agentId: UUID): Vec3? {
        val client = clientsByAgent[agentId] ?: return null
        return synchronized(client) { client.avatar.worldPosition() }
    }

    private fun sendScenario(client: Client) {
        val spawnPos = synchronized(client) { client.avatar.position }
        send(
            client,
            Msg.AgentMovementComplete,
            WireWriter()
                .uuid(client.agentId)
                .uuid(client.sessionId)
                .vec3(spawnPos.x, spawnPos.y, spawnPos.z)
                .vec3(1f, 0f, 0f)
                .u64((1000L * 256 shl 32) or (1001L * 256))
                .u32(0)
                .u16(0)
                .toByteArray(),
            reliable = true,
        )
        // RegionHandshake: flags, sim access, name, sim owner, is estate
        // manager, water height, billable factor, cache id, terrain texture
        // ids (4 base + 4 detail), terrain start heights, height ranges.
        val w =
            WireWriter()
                .u32(0)
                .u8(13)
                .str1(regionName)
                .uuid(UUID(0, 0))
                .bool(false)
                .f32(waterHeight)
                .f32(1f)
                .uuid(UUID.nameUUIDFromBytes("world-host-cache:${pkg.manifest.id}".toByteArray()))
        repeat(4) { w.uuid(UUID(0, 0)) }
        repeat(4) { w.uuid(UUID(0, 0)) } // detail textures: none in package v1
        listOf(16f, 16f, 18f, 18f).forEach { w.f32(it) }
        listOf(24f, 24f, 24f, 24f).forEach { w.f32(it) }
        send(client, Msg.RegionHandshake, w.toByteArray(), reliable = true)
        send(client, Msg.OnlineNotification, WireWriter().u8(0).toByteArray())
        sleep(30)
        if (!running) return

        var burstCount = 0
        for (body in preEncodedTerrainPackets) {
            if (!running) return
            send(client, Msg.LayerData, body)
            if (++burstCount % SCENARIO_BURST_SIZE == 0) sleep(SCENARIO_BURST_PAUSE_MS)
        }
        for (body in preEncodedSceneObjectPackets) {
            if (!running) return
            send(client, Msg.ObjectUpdate, body)
            if (++burstCount % SCENARIO_BURST_SIZE == 0) sleep(SCENARIO_BURST_PAUSE_MS)
        }
        if (!running) return
        // Own avatar, existing clients at their live positions -> newcomer,
        // and newcomer -> all already-connected clients.
        sendAvatar(client, client)
        val existingPeers = clientsByCircuit.values.filter { it !== client && it.address != null }
        for (other in existingPeers) {
            sendAvatar(client, other)
            sendAvatar(other, client)
        }
        val agents = clientsByCircuit.values.filter { it.address != null }
        sendCoarseLocationUpdate(client, agents)
        for (other in existingPeers) {
            sendCoarseLocationUpdate(other, agents)
        }
        send(
            client,
            Msg.ChatFromSimulator,
            WireWriter()
                .str1(regionName)
                .uuid(UUID(0, 0))
                .uuid(UUID(0, 0))
                .u8(1)
                .u8(1)
                .u8(1)
                .vec3(spawnPos.x, spawnPos.y, spawnPos.z)
                .str2("Welcome to $regionName (${sceneObjects.size} objects).")
                .toByteArray(),
        )
    }

    private fun sendCoarseLocationUpdate(
        to: Client,
        agents: List<Client>,
    ) {
        val list = agents.take(255)
        val coarse = WireWriter().u8(list.size)
        var youIndex = 0xFFFF
        for ((index, a) in list.withIndex()) {
            if (a === to) youIndex = index
            val pos = synchronized(a) { a.avatar.worldPosition() }
            coarse
                .u8(pos.x.toInt().coerceIn(0, 255))
                .u8(pos.y.toInt().coerceIn(0, 255))
                .u8((pos.z / 4f).toInt().coerceIn(0, 255))
        }
        coarse.u16(youIndex).u16(0xFFFF).u8(list.size)
        for (a in list) coarse.uuid(a.agentId)
        send(to, Msg.CoarseLocationUpdate, coarse.toByteArray())
    }

    private fun broadcastAvatarFull(who: Client) {
        val body = encodeAvatarFull(who)
        for (recipient in clientsByCircuit.values) {
            if (recipient.address != null && recipient.scenarioSent) {
                send(recipient, Msg.ObjectUpdate, body, reliable = true)
            }
        }
    }

    private fun sendAvatar(
        to: Client,
        who: Client,
    ) {
        send(to, Msg.ObjectUpdate, encodeAvatarFull(who))
    }

    private fun encodeAvatarFull(who: Client): ByteArray {
        val pos: Vec3
        val rot: Quat
        val vel: Vec3
        val parentLocalId: Long
        synchronized(who) {
            pos = who.avatar.position
            rot = who.avatar.rotation
            vel = who.avatar.velocity
            parentLocalId = who.avatar.parentLocalId
        }
        return ObjectUpdateEncoder.full(
            localId = who.avatarLocalId,
            fullId = who.agentId,
            parentLocalId = parentLocalId,
            pcode = ObjectUpdateEncoder.PCODE_AVATAR,
            position = pos.toFloatArray(),
            rotationXyzw = rot.toDoubleArray(),
            scale = floatArrayOf(0.45f, 0.6f, 1.9f),
            velocity = vel.toFloatArray(),
        )
    }

    private fun sendObjectProperties(
        client: Client,
        localIds: List<Long>,
    ) {
        if (localIds.isEmpty()) return
        val w = WireWriter().u8(localIds.size.coerceAtMost(255))
        for (localId in localIds.take(255)) {
            val obj = objectByLocalId[localId]
            val objectId = obj?.let { ObjectUpdateEncoder.fullIdFor(it.id) } ?: UUID(0, localId)
            w
                .uuid(objectId)
                .uuid(UUID(0, 0))
                .uuid(UUID(0, 0))
                .uuid(UUID(0, 0))
                .u64(1_700_000_000_000_000L)
                .u32(0x7FFFFFFFL)
                .u32(0x7FFFFFFFL)
                .u32(0L)
                .u32(0L)
                .u32(0x0008E000L)
                .s32(0)
                .u8(0)
                .s32(0)
                .u8(0)
                .u8(0)
                .u8(0)
                .u32(0L)
                .u16(0)
                .uuid(UUID(0, 0))
                .uuid(UUID(0, 0))
                .uuid(UUID(0, 0))
                .uuid(UUID(0, 0))
                .str1(obj?.name ?: "")
                .str1(obj?.text ?: "")
                .str1("Touch")
                .str1("Sit")
                .bin1(ByteArray(0))
        }
        send(client, Msg.ObjectProperties, w.toByteArray())
    }

    private fun sleep(ms: Long) {
        try {
            Thread.sleep(ms)
        } catch (_: InterruptedException) {
        }
    }

    override fun close() {
        running = false
        if (::simScheduler.isInitialized) {
            simScheduler.shutdownNow()
            runCatching { simScheduler.awaitTermination(2, TimeUnit.SECONDS) }
        }
        shutdownLatch.countDown()
        clientsByCapToken.clear()
        clientsByCircuit.clear()
        clientsByAgent.clear()
        runCatching { udp.close() }
        runCatching { http.stop(0) }
        httpExecutor?.let { exec ->
            exec.shutdownNow()
            runCatching { exec.awaitTermination(1, TimeUnit.SECONDS) }
        }
        httpExecutor = null
    }

    companion object {
        const val MAX_DIAGNOSTIC_CAPTURE: Int = 10_000
        private const val SCENARIO_BURST_SIZE = 16
        private const val SCENARIO_BURST_PAUSE_MS = 1L

        fun md5Hex(s: String): String =
            MessageDigest
                .getInstance("MD5")
                .digest(s.toByteArray())
                .joinToString("") { "%02x".format(it) }

        /** Extract an XML-RPC struct member's string value (machine-generated input). */
        fun xmlMember(
            xml: String,
            name: String,
        ): String? {
            val m =
                Regex(
                    "<name>${Regex.escape(name)}</name>\\s*<value>\\s*(?:<string>)?(.*?)(?:</string>)?\\s*</value>",
                    RegexOption.DOT_MATCHES_ALL,
                ).find(xml) ?: return null
            return XmlEscape
                .unescape(
                    m.groupValues[1].replace(Regex("<[^>]+>"), ""),
                ).trim()
        }
    }
}

/**
 * CLI: `world-host <file.lpworld> [--port 18805] [--host 127.0.0.1]
 * [--bind 127.0.0.1] [--invite CODE]`
 * Prints the login URI to add as a grid destination in Linkpoint.
 */
fun main(args: Array<String>) {
    val file =
        args.firstOrNull { !it.startsWith("--") }
            ?: run {
                System.err.println("usage: world-host <file.lpworld> [--port N] [--host ADDR] [--bind ADDR] [--invite CODE]")
                return
            }

    fun opt(name: String): String? {
        val i = args.indexOf(name)
        return if (i >= 0 && i + 1 < args.size) args[i + 1] else null
    }
    val pkg = LpWorldPackage.fromBytes(File(file).readBytes())
    val report = pkg.validate()
    if (!report.ok) {
        System.err.println("warning: package validation problems:")
        System.err.println(report.render())
    }
    val config =
        HostConfig(
            port = opt("--port")?.toIntOrNull() ?: 18805,
            advertisedHost = opt("--host") ?: "127.0.0.1",
            bindAddress = opt("--bind") ?: "127.0.0.1",
            inviteCode = opt("--invite"),
        )
    val host = WorldHost(pkg, config, report).start()
    println("Serving '${host.regionName}' (${host.sceneObjects.size} objects)")
    host.proceduralContentHash?.let { hash ->
        println("  procedural: $hash")
    }
    println("  login URI : ${host.loginUrl}")
    println("  access    : ${config.authModeLabel}")
    println("Add the login URI as a custom grid in Linkpoint and log in with any name.")
    Runtime.getRuntime().addShutdownHook(Thread { host.close() })
    Thread.currentThread().join()
}

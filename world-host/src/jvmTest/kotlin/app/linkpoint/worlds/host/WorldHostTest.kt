package app.linkpoint.worlds.host

import app.linkpoint.worlds.format.Author
import app.linkpoint.worlds.format.ClassicSpec
import app.linkpoint.worlds.format.Json
import app.linkpoint.worlds.format.LpWorldPackage
import app.linkpoint.worlds.format.MaturityRating
import app.linkpoint.worlds.format.OarImporter
import app.linkpoint.worlds.format.Parcel
import app.linkpoint.worlds.format.ProceduralBudgets
import app.linkpoint.worlds.format.ProceduralOperator
import app.linkpoint.worlds.format.ProceduralOperatorKind
import app.linkpoint.worlds.format.ProceduralOutputs
import app.linkpoint.worlds.format.ProceduralParam
import app.linkpoint.worlds.format.ProceduralSpec
import app.linkpoint.worlds.format.Severity
import app.linkpoint.worlds.format.Spawn
import app.linkpoint.worlds.format.ValidationIssue
import app.linkpoint.worlds.format.ValidationReport
import app.linkpoint.worlds.format.WorldKind
import app.linkpoint.worlds.format.WorldManifest
import app.linkpoint.worlds.format.WorldObject
import app.linkpoint.worlds.format.WorldScene
import app.linkpoint.worlds.format.WorldValidator
import java.net.HttpURLConnection
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.URL
import java.util.Base64
import java.util.UUID
import kotlin.math.cos
import kotlin.math.sin

/**
 * Dependency-free harness (run via world-host/verify.sh): boots the host on
 * the fixed Track A port 18805 (HTTP + UDP) serving a rich synthetic
 * classic world, then speaks to it the way a viewer does — XML-RPC login,
 * get_grid_info, seed caps, asset fetch, event queue, and the UDP circuit
 * (UseCircuitCode → CompleteAgentMovement → handshake/terrain/objects,
 * chat, AgentUpdate, logout). Packet shapes asserted here mirror what
 * MockGrid's tests assert against the fixture.
 *
 * The world is synthetic (built in-test, exported to .oar and re-imported
 * to exercise that path too): no real OpenSim-exported .oar was available
 * on this VM, and that remainder is stated in docs/MVP-PLAN.md, not hidden.
 */
private var passed = 0
private var failed = 0

private fun check(
    name: String,
    cond: Boolean,
    detail: String = "",
) {
    if (cond) {
        passed++
        println("[ok] $name")
    } else {
        failed++
        println("[FAIL] $name $detail")
    }
}

private fun height(
    x: Float,
    y: Float,
): Float = 26f + 6f * sin(x / 37f) * cos(y / 29f)

private fun syntheticPackage(): LpWorldPackage {
    val texId = "c0c0c0c0-0000-4000-8000-000000000001"
    val meshId = "d0d0d0d0-0000-4000-8000-000000000001"
    val soundId = "e0e0e0e0-0000-4000-8000-000000000001"
    val te = Base64.getEncoder().encodeToString(ObjectUpdateEncoder.DEFAULT_TEXTURE_ENTRY)
    val objects =
        listOf(
            WorldObject(
                id = "11111111-1111-4111-8111-111111111111",
                name = "Welcome Box",
                position = listOf(134.0, 126.0, 28.0),
                scale = listOf(2.0, 2.0, 2.0),
                textureEntry = te,
                text = "Welcome",
                assetRefs = listOf(texId),
            ),
            WorldObject(
                id = "22222222-2222-4222-8222-222222222222",
                name = "Pyramid",
                position = listOf(126.0, 120.0, 28.0),
                scale = listOf(3.0, 3.0, 3.0),
                profileCurve = 0,
                sculptTexture = meshId,
                sculptType = 5,
                textureEntry = te,
                assetRefs = listOf(meshId),
            ),
            WorldObject(
                id = "33333333-3333-4333-8333-333333333333",
                name = "Linkset Root",
                position = listOf(142.0, 128.0, 28.0),
                scale = listOf(2.0, 2.0, 1.0),
                textureEntry = te,
                soundId = soundId,
                assetRefs = listOf(soundId),
            ),
            WorldObject(
                id = "44444444-4444-4444-8444-444444444444",
                name = "Linkset Child",
                position = listOf(0.0, 0.0, 1.5),
                scale = listOf(1.0, 1.0, 2.0),
                linkNum = 2,
                parentId = "33333333-3333-4333-8333-333333333333",
                profileCurve = 0,
                textureEntry = te,
            ),
        )
    val heightmap = OarImporter.heightmapBytes(FloatArray(256 * 256) { i -> height((i % 256).toFloat(), (i / 256).toFloat()) })
    return LpWorldPackage(
        manifest =
            WorldManifest(
                id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
                kind = WorldKind.CLASSIC,
                title = "Host Test Isle",
                description = "synthetic A3 test world",
                author = Author("Kaleaon", ""),
                spawn = Spawn(listOf(128.0, 128.0, 30.0), listOf(129.0, 128.0, 30.0)),
                classic = ClassicSpec(regionSize = listOf(256, 256), waterHeight = 20.0),
            ),
        scene = WorldScene(objects, listOf(Parcel("p1", "Whole region", "test parcel"))),
        entries =
            mapOf(
                "terrain/heightmap.r32" to heightmap,
                "assets/$texId" to byteArrayOf(1, 2, 3, 4),
                "assets/$meshId" to byteArrayOf(5, 6, 7, 8),
                "assets/$soundId" to byteArrayOf(9, 10, 11, 12),
            ),
    )
}

private data class HttpResponse(
    val status: Int,
    val contentType: String?,
    val body: ByteArray,
)

private fun httpResponse(
    method: String,
    url: String,
    body: ByteArray? = null,
    type: String = "text/xml",
): HttpResponse {
    val conn = URL(url).openConnection() as HttpURLConnection
    conn.requestMethod = method
    conn.connectTimeout = 5000
    conn.readTimeout = 10000
    if (body != null) {
        conn.doOutput = true
        conn.setRequestProperty("Content-Type", type)
        conn.outputStream.use { it.write(body) }
    }
    val status = conn.responseCode
    val contentType = conn.contentType
    val stream = if (status in 200..299) conn.inputStream else conn.errorStream
    val data = stream?.readBytes() ?: ByteArray(0)
    conn.disconnect()
    return HttpResponse(status, contentType, data)
}

private fun http(
    method: String,
    url: String,
    body: ByteArray? = null,
    type: String = "text/xml",
): Pair<Int, ByteArray> {
    val res = httpResponse(method, url, body, type)
    return res.status to res.body
}

private data class DecodedObjectUpdateRecord(
    val localId: Long,
    val fullId: UUID,
    val pcode: Int,
    val parentLocalId: Long,
    val text: String,
)

private fun decodeObjectUpdatePacket(body: ByteArray): Pair<Int, List<DecodedObjectUpdateRecord>> {
    val r = WireReader(body)
    r.bytes(8) // RegionHandle
    r.u16() // TimeDilation
    val count = r.u8()
    val records = ArrayList<DecodedObjectUpdateRecord>(count)
    repeat(count) {
        val localId = r.u32()
        r.u8() // State
        val fullId = r.uuid()
        r.u32() // CRC
        val pcode = r.u8()
        r.u8() // Material
        r.u8() // ClickAction
        r.bytes(12) // Scale (vec3)
        r.bytes(r.u8()) // ObjectData (motion)
        val parentLocalId = r.u32()
        r.u32() // UpdateFlags
        r.u8()
        r.u8()
        r.u16()
        r.u16()
        r.u8()
        r.u8() // path/profile curves + begin/end/scale
        r.bytes(9) // shear..skew
        r.u16()
        r.u16()
        r.u16() // profile begin/end/hollow
        r.bytes(r.u16()) // TextureEntry
        r.bytes(r.u8()) // TextureAnim
        r.bytes(r.u16()) // NameValue
        r.bytes(r.u16()) // Data
        val text = r.str1()
        r.bytes(4) // TextColor
        r.str1() // MediaURL
        r.bytes(r.u8()) // PSBlock
        r.bytes(r.u8()) // ExtraParams
        r.uuid()
        r.uuid()
        r.bytes(4)
        r.u8()
        r.bytes(4)
        r.u8()
        r.bytes(12)
        r.bytes(12) // sound..jointAxis
        records += DecodedObjectUpdateRecord(localId, fullId, pcode, parentLocalId, text)
    }
    require(r.remaining == 0) { "Trailing ${r.remaining} bytes in ObjectUpdate packet" }
    return count to records
}

private fun llsdString(
    xml: String,
    key: String,
): String? =
    Regex("<key>${Regex.escape(key)}</key>\\s*<string>(.*?)</string>")
        .find(xml)
        ?.groupValues
        ?.get(1)

private fun parseObjectUpdateHeader(body: ByteArray): Triple<Long, UUID, Int> {
    val r = WireReader(body)
    r.bytes(8)
    r.u16()
    r.u8()
    val localId = r.u32()
    r.u8()
    val fullId = r.uuid()
    r.u32()
    val pcode = r.u8()
    return Triple(localId, fullId, pcode)
}

private fun parseCoarseAgentIds(body: ByteArray): List<UUID> {
    val r = WireReader(body)
    val posCount = r.u8()
    r.bytes(posCount * 3)
    r.u16()
    r.u16()
    val idCount = r.u8()
    return List(idCount) { r.uuid() }
}

private fun loginXml(
    first: String,
    last: String,
    passwd: String,
): ByteArray =
    """<?xml version="1.0"?><methodCall><methodName>login_to_simulator</methodName><params><param><value><struct>
    <member><name>first</name><value><string>$first</string></value></member>
    <member><name>last</name><value><string>$last</string></value></member>
    <member><name>passwd</name><value><string>$passwd</string></value></member>
    <member><name>start</name><value><string>last</string></value></member>
    </struct></value></param></params></methodCall>""".toByteArray()

fun main() {
    // .oar path: rich synthetic package -> .oar -> import -> validate.
    val original = syntheticPackage()
    check("synthetic package validates", original.validate().ok, original.validate().render())
    val (oarBytes, exportLoss) = OarImporter.exportOar(original)
    val imported = OarImporter.importOar(oarBytes, "Host Test Isle")
    check(
        ".oar export->import keeps objects+terrain+assets",
        imported.pkg.scene.objects.size == original.scene.objects.size &&
            imported.pkg.entries.containsKey("terrain/heightmap.r32") &&
            imported.pkg.assetIds().size == 3,
        "objects=${imported.pkg.scene.objects.size} assets=${imported.pkg.assetIds()} loss=${imported.loss.render()}",
    )
    // Export names its losses (asset suffixes, parcel fields); re-importing
    // our own export then has nothing left to drop, and says so.
    check(
        ".oar loss reports are explicit",
        exportLoss.entries.isNotEmpty() && imported.loss.render().startsWith("loss report"),
        exportLoss.render(),
    )
    val pkg = imported.pkg
    check("imported package validates", pkg.validate().ok, pkg.validate().render())

    val config =
        HostConfig(
            port = 18805,
            inviteCode = "open-sesame",
            eventQueueTimeoutMs = 300,
            captureDiagnostics = true,
        )
    val host = WorldHost(pkg, config).start()
    try {
        check(
            "host binds fixed port 18805 (http+udp)",
            host.httpPort == 18805 && host.udpPort == 18805,
            "http=${host.httpPort} udp=${host.udpPort}",
        )
        val base = "http://127.0.0.1:18805"

        // get_grid_info parses with the fields the viewer reads.
        val (giStatus, giBody) = http("GET", "$base/get_grid_info")
        val gi = giBody.decodeToString()
        check(
            "get_grid_info 200 + gridinfo fields",
            giStatus == 200 && gi.contains("<gridinfo>") && gi.contains("<login>$base/login</login>") &&
                gi.contains("Host Test Isle"),
            gi.take(200),
        )

        // Welcome page at / and /welcome: valid semantic HTML5, UTF-8 header, lang, viewport, main landmark.
        for (path in listOf("/", "/welcome")) {
            val res = httpResponse("GET", "$base$path")
            val html = res.body.toString(Charsets.UTF_8)
            check(
                "welcome page $path 200 + semantic HTML5 + UTF-8",
                res.status == 200 &&
                    res.contentType == "text/html; charset=utf-8" &&
                    html.startsWith("<!doctype html><html lang=\"en\"><head>") &&
                    html.contains("<meta charset=\"utf-8\">") &&
                    html.contains("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">") &&
                    html.contains("<title>Host Test Isle</title>") &&
                    html.contains("<main>") &&
                    html.contains("<h1>Host Test Isle</h1>") &&
                    html.contains("</main></body></html>"),
                "status=${res.status} type=${res.contentType} html=${html.take(300)}",
            )
        }

        // Invite auth: wrong code refused, MD5 form (what viewers send) accepted.
        val (_, badBody) = http("POST", "$base/login", loginXml("Joe", "Tester", "\$1\$" + WorldHost.md5Hex("wrong")))
        check("login with wrong invite refused", badBody.decodeToString().contains("<string>false</string>"))
        val (loginStatus, loginBody) =
            http(
                "POST",
                "$base/login",
                loginXml("Joe", "Tester", "\$1\$" + WorldHost.md5Hex("open-sesame")),
            )
        val login = loginBody.decodeToString()
        val agentId = WorldHost.xmlMember(login, "agent_id")
        val sessionId = WorldHost.xmlMember(login, "session_id")
        val circuit = WorldHost.xmlMember(login, "circuit_code")?.toIntOrNull()
        val seedCapUrl = WorldHost.xmlMember(login, "seed_capability")
        check(
            "login with invite (viewer MD5 form) succeeds",
            loginStatus == 200 && login.contains("<string>true</string>") &&
                agentId != null && sessionId != null && circuit != null &&
                WorldHost.xmlMember(login, "sim_port") == "18805" &&
                seedCapUrl != null && seedCapUrl.startsWith("$base/seed/") && seedCapUrl.length > "$base/seed/".length,
            login.take(300),
        )

        // Unauthenticated requests to capability and asset routes must return HTTP 403.
        val texId = "c0c0c0c0-0000-4000-8000-000000000001"
        val meshId = "d0d0d0d0-0000-4000-8000-000000000001"
        val soundId = "e0e0e0e0-0000-4000-8000-000000000001"
        val unauthChecks =
            listOf(
                "POST /seed" to http("POST", "$base/seed", "<llsd><array /></llsd>".toByteArray(), "application/llsd+xml").first,
                "POST /seed/bogus" to
                    http(
                        "POST",
                        "$base/seed/bogus",
                        "<llsd><array /></llsd>".toByteArray(),
                        "application/llsd+xml",
                    ).first,
                "POST /eq" to http("POST", "$base/eq", "<llsd><map /></llsd>".toByteArray(), "application/llsd+xml").first,
                "GET /env" to http("GET", "$base/env").first,
                "POST /inv" to http("POST", "$base/inv", "<llsd><map /></llsd>".toByteArray(), "application/llsd+xml").first,
                "GET /tex" to http("GET", "$base/tex?texture_id=$texId").first,
                "GET /mesh" to http("GET", "$base/mesh?mesh_id=$meshId").first,
                "GET /asset" to http("GET", "$base/asset?sound_id=$soundId").first,
            )
        check(
            "unauthenticated capability and asset routes return 403",
            unauthChecks.all { it.second == 403 },
            unauthChecks.toString(),
        )

        // Pre-login discovery routes remain accessible without a capability token.
        val (dirStatus, _) = http("GET", "$base/directory.json")
        val (welcomeStatus, _) = http("GET", "$base/welcome")
        check(
            "pre-login discovery routes remain accessible",
            dirStatus == 200 && welcomeStatus == 200,
            "dir=$dirStatus welcome=$welcomeStatus",
        )

        // Seed caps + asset serving + event queue first poll via session-bound capability URLs.
        val (seedStatus, seedBody) = http("POST", seedCapUrl!!, "<llsd><array /></llsd>".toByteArray(), "application/llsd+xml")
        val seed = seedBody.decodeToString()
        val eqCapUrl = llsdString(seed, "EventQueueGet")
        val texCapUrl = llsdString(seed, "GetTexture")
        val meshCapUrl = llsdString(seed, "GetMesh2")
        val assetCapUrl = llsdString(seed, "ViewerAsset")
        val envCapUrl = llsdString(seed, "ExtEnvironment")
        val invCapUrl = llsdString(seed, "FetchInventoryDescendents2")
        check(
            "seed capability lists session-scoped caps",
            seedStatus == 200 &&
                listOf(eqCapUrl, texCapUrl, meshCapUrl, assetCapUrl, envCapUrl, invCapUrl).all { it != null },
            seed.take(300),
        )
        val (texStatus, texBody) = http("GET", "$texCapUrl?texture_id=$texId")
        check("GetTexture serves package asset", texStatus == 200 && texBody.contentEquals(byteArrayOf(1, 2, 3, 4)))
        val (missingStatus, _) = http("GET", "$texCapUrl?texture_id=${UUID(0, 0)}")
        check("GetTexture unknown asset 404s", missingStatus == 404)
        val (meshStatus, meshBody) = http("GET", "$meshCapUrl?mesh_id=$meshId")
        val (assetStatus, assetBody) = http("GET", "$assetCapUrl?sound_id=$soundId")
        val (envStatus, _) = http("GET", envCapUrl!!)
        val (invStatus, _) = http("POST", invCapUrl!!, "<llsd><map /></llsd>".toByteArray(), "application/llsd+xml")
        check(
            "all session-scoped capability endpoints return 200",
            meshStatus == 200 && meshBody.contentEquals(byteArrayOf(5, 6, 7, 8)) &&
                assetStatus == 200 && assetBody.contentEquals(byteArrayOf(9, 10, 11, 12)) &&
                envStatus == 200 && invStatus == 200,
            "mesh=$meshStatus asset=$assetStatus env=$envStatus inv=$invStatus",
        )
        val (eqStatus, eqBody) = http("POST", eqCapUrl!!, "<llsd><map /></llsd>".toByteArray(), "application/llsd+xml")
        check(
            "event queue first poll carries ParcelProperties",
            eqStatus == 200 && eqBody.decodeToString().contains("ParcelProperties"),
        )

        // UDP circuit, viewer-style. Driven in-process through
        // handlePacketBytes + sentPackets capture: UDP loopback egress is
        // blocked on this VM (EPERM even to OpenSim's 9000), so socket
        // transport itself is gap-listed; packet logic is fully exercised.
        val agent = UUID.fromString(agentId)
        val session = UUID.fromString(sessionId)
        val from = InetSocketAddress(InetAddress.getByName("127.0.0.2"), 18805)
        var seq = 0

        fun sendUdp(
            messageId: Int,
            body: ByteArray,
            reliable: Boolean = true,
        ) {
            val bytes = PacketCodec.encode(++seq, if (reliable) PacketFlags.RELIABLE else 0, messageId, body)
            host.handlePacketBytes(bytes, from)
        }

        fun sentIds() = host.sentPackets.map { it.first }

        fun sentBodies(id: Int) = host.sentPackets.filter { it.first == id }.map { it.second }
        sendUdp(
            Msg.UseCircuitCode,
            WireWriter()
                .u32(circuit!!.toLong())
                .uuid(session)
                .uuid(agent)
                .toByteArray(),
        )
        sendUdp(
            Msg.CompleteAgentMovement,
            WireWriter()
                .uuid(agent)
                .uuid(session)
                .u32(circuit.toLong())
                .toByteArray(),
        )
        // Bogus-coordinate AgentUpdate before spawn completes (blueprint quirk):
        // host must still stream the whole world.
        sendUdp(
            Msg.AgentUpdate,
            WireWriter()
                .uuid(agent)
                .uuid(session)
                .bytes(ByteArray(24))
                .u8(0)
                .vec3(0f, 0f, 0f)
                .vec3(1f, 0f, 0f)
                .vec3(0f, 1f, 0f)
                .vec3(0f, 0f, 1f)
                .bytes(ByteArray(4))
                .u32(0)
                .u8(0)
                .toByteArray(),
            reliable = false,
        )
        // Scenario streams on a thread; wait for the welcome chat.
        val deadline = System.currentTimeMillis() + 15000
        while (System.currentTimeMillis() < deadline &&
            sentBodies(Msg.ChatFromSimulator).none { it.decodeToString().contains("Welcome to") }
        ) {
            Thread.sleep(50)
        }
        val ids = sentIds()
        check("AgentMovementComplete sent", Msg.AgentMovementComplete in ids, "$ids")
        check("RegionHandshake sent", Msg.RegionHandshake in ids)
        val handshake = sentBodies(Msg.RegionHandshake).firstOrNull()
        if (handshake != null) {
            val r = WireReader(handshake)
            r.u32()
            r.u8()
            val name = r.str1()
            check("handshake names the world", name == "Host Test Isle", name)
        }
        val patches =
            sentBodies(Msg.LayerData).flatMap { body ->
                val r = WireReader(body)
                val type = r.u8()
                if (type == TerrainCodec.LAYER_LAND) {
                    TerrainCodec.decodeLayer(
                        r.bytes(r.remaining).let {
                            val len = (it[0].toInt() and 0xFF) or ((it[1].toInt() and 0xFF) shl 8)
                            it.copyOfRange(2, 2 + len)
                        },
                    )
                } else {
                    emptyList()
                }
            }
        check("LayerData streams all 256 terrain patches", patches.size == 256, "patches=${patches.size}")
        val centerPatch = patches.firstOrNull { it.x == 8 && it.y == 8 }
        val expected = height(128f, 128f)
        val got = centerPatch?.heights?.get(0) ?: Float.NaN
        check(
            "terrain heights survive DCT round-trip",
            kotlin.math.abs(got - expected) < 1.5f,
            "expected~$expected got $got",
        )
        val objectUpdates = sentBodies(Msg.ObjectUpdate)
        val decodedPackets = objectUpdates.map { decodeObjectUpdatePacket(it) }
        val totalObjects = decodedPackets.sumOf { it.first }
        val decodedRecords = decodedPackets.flatMap { it.second }
        check(
            "ObjectUpdate for every scene object + avatar",
            totalObjects == pkg.scene.objects.size + 1 &&
                decodedRecords.size == pkg.scene.objects.size + 1 &&
                objectUpdates.size < pkg.scene.objects.size + 1,
            "packets=${objectUpdates.size} totalCount=$totalObjects expected=${pkg.scene.objects.size + 1}",
        )
        val firstPacket = decodedPackets.firstOrNull()
        val firstRecord = firstPacket?.second?.firstOrNull()
        if (firstPacket != null && firstRecord != null) {
            check(
                "ObjectUpdate shape decodes (count/localId/fullId/pcode)",
                firstPacket.first == pkg.scene.objects.size &&
                    firstRecord.localId >= 1 &&
                    firstRecord.pcode == ObjectUpdateEncoder.PCODE_PRIM &&
                    decodedRecords.any { it.pcode == ObjectUpdateEncoder.PCODE_AVATAR },
                "count=${firstPacket.first} local=${firstRecord.localId} pcode=${firstRecord.pcode} id=${firstRecord.fullId}",
            )
        }
        check(
            "welcome chat sent",
            sentBodies(Msg.ChatFromSimulator).any { it.decodeToString().contains("Welcome to") },
        )
        check(
            "host recorded circuit packets",
            Msg.UseCircuitCode in host.packetsReceived &&
                Msg.CompleteAgentMovement in host.packetsReceived,
        )

        // Chat echo + UDP credential/binding security regression checks + logout.
        val attacker = InetSocketAddress(InetAddress.getByName("127.0.0.3"), 19999)
        val derivedAgentId = UUID.nameUUIDFromBytes("linkpoint-worlds-agent:Joe Tester".toByteArray())
        val bogusSessionId = UUID(0L, 0L)

        fun sendFrom(
            addr: InetSocketAddress,
            messageId: Int,
            body: ByteArray,
            reliable: Boolean = true,
        ) {
            val bytes = PacketCodec.encode(++seq, if (reliable) PacketFlags.RELIABLE else 0, messageId, body)
            host.handlePacketBytes(bytes, addr)
        }

        val sentBeforeAttack = host.sentPackets.size
        // Unauthenticated peer attempting spoofed ChatFromViewer with victim's deterministic agentId.
        sendFrom(
            attacker,
            Msg.ChatFromViewer,
            WireWriter()
                .uuid(derivedAgentId)
                .uuid(bogusSessionId)
                .str2("canary-hijack")
                .u8(1)
                .u32(0)
                .toByteArray(),
        )
        // Unauthenticated peer attempting CompleteAgentMovement with victim agentId and wrong session/circuit.
        sendFrom(
            attacker,
            Msg.CompleteAgentMovement,
            WireWriter()
                .uuid(derivedAgentId)
                .uuid(bogusSessionId)
                .u32(999999L)
                .toByteArray(),
        )
        // Unauthenticated peer attempting UseCircuitCode with victim circuitCode and wrong session.
        sendFrom(
            attacker,
            Msg.UseCircuitCode,
            WireWriter()
                .u32(circuit.toLong())
                .uuid(bogusSessionId)
                .uuid(derivedAgentId)
                .toByteArray(),
        )
        // Unauthenticated peer attempting UseCircuitCode with valid creds from a different address (rebind hijack).
        sendFrom(
            attacker,
            Msg.UseCircuitCode,
            WireWriter()
                .u32(circuit.toLong())
                .uuid(session)
                .uuid(agent)
                .toByteArray(),
        )
        // Unauthenticated peer attempting LogoutRequest with victim agentId and wrong session.
        sendFrom(
            attacker,
            Msg.LogoutRequest,
            WireWriter().uuid(derivedAgentId).uuid(bogusSessionId).toByteArray(),
        )
        // Unauthenticated peer sending non-AgentData message from unbound address.
        sendFrom(attacker, Msg.StartPingCheck, WireWriter().u8(7).toByteArray(), reliable = false)
        // Truncated handshake packets must return cleanly without throwing or binding.
        sendFrom(attacker, Msg.UseCircuitCode, WireWriter().u32(circuit.toLong()).toByteArray())
        sendFrom(attacker, Msg.CompleteAgentMovement, WireWriter().uuid(derivedAgentId).toByteArray())

        check(
            "unauthenticated UDP spoof/hijack packets rejected",
            !host.chatReceived.contains("canary-hijack") &&
                sentBodies(Msg.ChatFromSimulator).none { it.decodeToString().contains("canary-hijack") } &&
                Msg.LogoutReply !in sentIds() &&
                host.sentPackets.size == sentBeforeAttack,
            "chat=${host.chatReceived} sentDelta=${host.sentPackets.size - sentBeforeAttack}",
        )

        // Bound victim with mismatched sessionId in AgentData-headed messages is rejected.
        val sentBeforeBadSession = host.sentPackets.size
        sendUdp(
            Msg.ChatFromViewer,
            WireWriter()
                .uuid(agent)
                .uuid(bogusSessionId)
                .str2("bad-session-chat")
                .u8(1)
                .u32(0)
                .toByteArray(),
            reliable = false,
        )
        sendUdp(
            Msg.LogoutRequest,
            WireWriter().uuid(agent).uuid(bogusSessionId).toByteArray(),
            reliable = false,
        )
        check(
            "bound client with wrong sessionId rejected",
            !host.chatReceived.contains("bad-session-chat") &&
                Msg.LogoutReply !in sentIds() &&
                host.sentPackets.size == sentBeforeBadSession,
            "sentDelta=${host.sentPackets.size - sentBeforeBadSession}",
        )

        // Non-AgentData message from bound victim still works.
        sendUdp(Msg.StartPingCheck, WireWriter().u8(42).toByteArray(), reliable = false)
        check(
            "bound client non-AgentData message (StartPingCheck) succeeds",
            Msg.CompletePingCheck in sentIds(),
        )

        // Victim session remains intact after attack attempts: legitimate chat & logout succeed.
        sendUdp(
            Msg.ChatFromViewer,
            WireWriter()
                .uuid(agent)
                .uuid(session)
                .str2("hello world")
                .u8(1)
                .u32(0)
                .toByteArray(),
        )
        check(
            "chat echoes to the region",
            host.chatReceived.contains("hello world") &&
                sentBodies(Msg.ChatFromSimulator).any { it.decodeToString().contains("hello world") },
        )
        sendUdp(Msg.LogoutRequest, WireWriter().uuid(agent).uuid(session).toByteArray())
        check("logout reply sent", Msg.LogoutReply in sentIds())
        val (revokedSeedStatus, _) = http("POST", seedCapUrl, "<llsd><array /></llsd>".toByteArray(), "application/llsd+xml")
        val (revokedTexStatus, _) = http("GET", "$texCapUrl?texture_id=$texId")
        val (revokedEqStatus, _) = http("POST", eqCapUrl, "<llsd><map /></llsd>".toByteArray(), "application/llsd+xml")
        check(
            "capability URLs return 403 after LogoutRequest",
            revokedSeedStatus == 403 && revokedTexStatus == 403 && revokedEqStatus == 403,
            "seed=$revokedSeedStatus tex=$revokedTexStatus eq=$revokedEqStatus",
        )

        // Re-login with same display name invalidates stale circuitCode and stale cap token.
        val (_, relogin1Body) =
            http(
                "POST",
                "$base/login",
                loginXml("Alice", "Resident", "\$1\$" + WorldHost.md5Hex("open-sesame")),
            )
        val relogin1 = relogin1Body.decodeToString()
        val aliceAgent = UUID.fromString(WorldHost.xmlMember(relogin1, "agent_id"))
        val aliceSession1 = UUID.fromString(WorldHost.xmlMember(relogin1, "session_id"))
        val aliceCircuit1 = WorldHost.xmlMember(relogin1, "circuit_code")!!.toInt()
        val aliceSeed1 = WorldHost.xmlMember(relogin1, "seed_capability")!!

        val (_, relogin2Body) =
            http(
                "POST",
                "$base/login",
                loginXml("Alice", "Resident", "\$1\$" + WorldHost.md5Hex("open-sesame")),
            )
        val relogin2 = relogin2Body.decodeToString()
        val aliceSession2 = UUID.fromString(WorldHost.xmlMember(relogin2, "session_id"))
        val aliceCircuit2 = WorldHost.xmlMember(relogin2, "circuit_code")!!.toInt()
        val aliceSeed2 = WorldHost.xmlMember(relogin2, "seed_capability")!!

        val (staleSeedStatus, _) = http("POST", aliceSeed1, "<llsd><array /></llsd>".toByteArray(), "application/llsd+xml")
        val (freshSeedStatus, _) = http("POST", aliceSeed2, "<llsd><array /></llsd>".toByteArray(), "application/llsd+xml")
        check(
            "stale capability token returns 403 after re-login while new token works",
            aliceSeed1 != aliceSeed2 && staleSeedStatus == 403 && freshSeedStatus == 200,
            "stale=$staleSeedStatus fresh=$freshSeedStatus",
        )

        val aliceAddr1 = InetSocketAddress(InetAddress.getByName("127.0.0.4"), 18805)
        val aliceAddr2 = InetSocketAddress(InetAddress.getByName("127.0.0.5"), 18805)
        val sentBeforeStale = host.sentPackets.size
        sendFrom(
            aliceAddr1,
            Msg.UseCircuitCode,
            WireWriter()
                .u32(aliceCircuit1.toLong())
                .uuid(aliceSession1)
                .uuid(aliceAgent)
                .toByteArray(),
        )
        check(
            "stale circuitCode rejected after re-login",
            host.sentPackets.size == sentBeforeStale,
            "sentDelta=${host.sentPackets.size - sentBeforeStale}",
        )
        sendFrom(
            aliceAddr2,
            Msg.UseCircuitCode,
            WireWriter()
                .u32(aliceCircuit2.toLong())
                .uuid(aliceSession2)
                .uuid(aliceAgent)
                .toByteArray(),
        )
        check(
            "new circuitCode accepted after re-login",
            host.sentPackets.size > sentBeforeStale && host.sentPackets.last().first == Msg.PacketAck,
        )

        // Two simultaneous clients + reconnecting client: per-client ParcelProperties,
        // newcomer avatar ObjectUpdate broadcast, and KillObject + CoarseLocationUpdate on logout.
        val (_, bobLoginBody) = http("POST", "$base/login", loginXml("Bob", "Visitor", "\$1\$" + WorldHost.md5Hex("open-sesame")))
        val bobLogin = bobLoginBody.decodeToString()
        val bobAgent = UUID.fromString(WorldHost.xmlMember(bobLogin, "agent_id"))
        val bobSession = UUID.fromString(WorldHost.xmlMember(bobLogin, "session_id"))
        val bobCircuit = WorldHost.xmlMember(bobLogin, "circuit_code")!!.toInt()
        val bobSeed = WorldHost.xmlMember(bobLogin, "seed_capability")!!
        val bobEq =
            llsdString(
                http("POST", bobSeed, "<llsd><array /></llsd>".toByteArray(), "application/llsd+xml").second.decodeToString(),
                "EventQueueGet",
            )!!

        val (_, carolLoginBody) = http("POST", "$base/login", loginXml("Carol", "Visitor", "\$1\$" + WorldHost.md5Hex("open-sesame")))
        val carolLogin = carolLoginBody.decodeToString()
        val carolAgent = UUID.fromString(WorldHost.xmlMember(carolLogin, "agent_id"))
        val carolSession = UUID.fromString(WorldHost.xmlMember(carolLogin, "session_id"))
        val carolCircuit = WorldHost.xmlMember(carolLogin, "circuit_code")!!.toInt()
        val carolSeed = WorldHost.xmlMember(carolLogin, "seed_capability")!!
        val carolEq =
            llsdString(
                http("POST", carolSeed, "<llsd><array /></llsd>".toByteArray(), "application/llsd+xml").second.decodeToString(),
                "EventQueueGet",
            )!!

        val (_, bobEq1) = http("POST", bobEq, "<llsd><map /></llsd>".toByteArray(), "application/llsd+xml")
        val (_, carolEq1) = http("POST", carolEq, "<llsd><map /></llsd>".toByteArray(), "application/llsd+xml")
        check(
            "two simultaneous clients each receive ParcelProperties on first /eq poll",
            bobEq1.decodeToString().contains("ParcelProperties") &&
                carolEq1.decodeToString().contains("ParcelProperties"),
        )

        val bobAddr = InetSocketAddress(InetAddress.getByName("127.0.0.6"), 18805)
        val carolAddr = InetSocketAddress(InetAddress.getByName("127.0.0.7"), 18805)

        fun waitWelcomeFor(target: UUID) {
            val end = System.currentTimeMillis() + 10000
            while (System.currentTimeMillis() < end &&
                host.sentPacketsTo.none {
                    it.first == target && it.second == Msg.ChatFromSimulator &&
                        it.third.decodeToString().contains("Welcome to")
                }
            ) {
                Thread.sleep(30)
            }
        }
        sendFrom(
            bobAddr,
            Msg.UseCircuitCode,
            WireWriter()
                .u32(bobCircuit.toLong())
                .uuid(bobSession)
                .uuid(bobAgent)
                .toByteArray(),
        )
        sendFrom(
            bobAddr,
            Msg.CompleteAgentMovement,
            WireWriter()
                .uuid(bobAgent)
                .uuid(bobSession)
                .u32(bobCircuit.toLong())
                .toByteArray(),
        )
        waitWelcomeFor(bobAgent)

        val bobPacketsBeforeCarol = host.sentPacketsTo.count { it.first == bobAgent }
        sendFrom(
            carolAddr,
            Msg.UseCircuitCode,
            WireWriter()
                .u32(carolCircuit.toLong())
                .uuid(carolSession)
                .uuid(carolAgent)
                .toByteArray(),
        )
        sendFrom(
            carolAddr,
            Msg.CompleteAgentMovement,
            WireWriter()
                .uuid(carolAgent)
                .uuid(carolSession)
                .u32(carolCircuit.toLong())
                .toByteArray(),
        )
        waitWelcomeFor(carolAgent)

        val bobNewPackets = host.sentPacketsTo.filter { it.first == bobAgent }.drop(bobPacketsBeforeCarol)
        val bobGotCarolAvatar =
            bobNewPackets.any { (_, id, body) ->
                id == Msg.ObjectUpdate &&
                    parseObjectUpdateHeader(body).let { (_, fullId, pcode) ->
                        fullId == carolAgent && pcode == ObjectUpdateEncoder.PCODE_AVATAR
                    }
            }
        val carolGotBobAvatar =
            host.sentPacketsTo.any { (to, id, body) ->
                to == carolAgent && id == Msg.ObjectUpdate &&
                    parseObjectUpdateHeader(body).let { (_, fullId, pcode) ->
                        fullId == bobAgent && pcode == ObjectUpdateEncoder.PCODE_AVATAR
                    }
            }
        val bobCoarseWithCarol =
            bobNewPackets
                .lastOrNull { it.second == Msg.CoarseLocationUpdate }
                ?.let { parseCoarseAgentIds(it.third) }
                .orEmpty()
        check(
            "newcomer avatar ObjectUpdate and CoarseLocationUpdate broadcast to peers",
            bobGotCarolAvatar && carolGotBobAvatar && bobAgent in bobCoarseWithCarol && carolAgent in bobCoarseWithCarol,
            "bobGotCarol=$bobGotCarolAvatar carolGotBob=$carolGotBobAvatar coarse=$bobCoarseWithCarol",
        )

        val bobPacketsBeforeLogout = host.sentPacketsTo.count { it.first == bobAgent }
        sendFrom(carolAddr, Msg.LogoutRequest, WireWriter().uuid(carolAgent).uuid(carolSession).toByteArray())
        val bobAfterLogout = host.sentPacketsTo.filter { it.first == bobAgent }.drop(bobPacketsBeforeLogout)
        val expectedCarolLocalId = 1_000_000L + (carolAgent.leastSignificantBits and 0xFFFFF)
        val bobGotKill =
            bobAfterLogout.any { (_, id, body) ->
                if (id != Msg.KillObject) {
                    false
                } else {
                    val r = WireReader(body)
                    val count = r.u8()
                    count == 1 && r.u32() == expectedCarolLocalId
                }
            }
        val bobCoarseAfterLogout =
            bobAfterLogout
                .lastOrNull { it.second == Msg.CoarseLocationUpdate }
                ?.let { parseCoarseAgentIds(it.third) }
                .orEmpty()
        check(
            "peer logout broadcasts KillObject and updated CoarseLocationUpdate",
            bobGotKill && bobAgent in bobCoarseAfterLogout && carolAgent !in bobCoarseAfterLogout,
            "kill=$bobGotKill coarse=$bobCoarseAfterLogout",
        )

        // Reconnecting client receives ParcelProperties on first /eq poll of the new session.
        val (_, bobReloginBody) = http("POST", "$base/login", loginXml("Bob", "Visitor", "\$1\$" + WorldHost.md5Hex("open-sesame")))
        val bobSeed2 = WorldHost.xmlMember(bobReloginBody.decodeToString(), "seed_capability")!!
        val bobEq2 =
            llsdString(
                http("POST", bobSeed2, "<llsd><array /></llsd>".toByteArray(), "application/llsd+xml").second.decodeToString(),
                "EventQueueGet",
            )!!
        val (_, bobReloginEq1) = http("POST", bobEq2, "<llsd><map /></llsd>".toByteArray(), "application/llsd+xml")
        check(
            "reconnecting client receives ParcelProperties on first /eq poll",
            bobReloginEq1.decodeToString().contains("ParcelProperties"),
        )
    } finally {
        host.close()
    }

    // Shutdown lifecycle: close() wakes long-polling /eq promptly and leaves zero world-host-http threads.
    val shutdownHost = WorldHost(pkg, HostConfig(port = 18805, eventQueueTimeoutMs = 25_000)).start()
    try {
        val base = "http://127.0.0.1:18805"
        val (_, loginBody) = http("POST", "$base/login", loginXml("Long", "Poller", ""))
        val seedUrl = WorldHost.xmlMember(loginBody.decodeToString(), "seed_capability")!!
        val eqUrl =
            llsdString(
                http("POST", seedUrl, "<llsd><array /></llsd>".toByteArray(), "application/llsd+xml").second.decodeToString(),
                "EventQueueGet",
            )!!
        // First poll completes immediately; second poll blocks on shutdownLatch.
        http("POST", eqUrl, "<llsd><map /></llsd>".toByteArray(), "application/llsd+xml")
        val pollThread =
            Thread {
                runCatching { http("POST", eqUrl, "<llsd><map /></llsd>".toByteArray(), "application/llsd+xml") }
            }.apply {
                isDaemon = true
                start()
            }
        Thread.sleep(150)
        val t0 = System.currentTimeMillis()
        shutdownHost.close()
        val elapsed = System.currentTimeMillis() - t0
        pollThread.join(1000)
        val lingeringHttpThreads = Thread.getAllStackTraces().keys.count { it.name == "world-host-http" && it.isAlive }
        check(
            "close() wakes sleeping /eq within 1s and stops all world-host-http threads",
            elapsed < 1000 && lingeringHttpThreads == 0,
            "elapsed=${elapsed}ms lingering=$lingeringHttpThreads",
        )
    } finally {
        shutdownHost.close()
    }

    // Varregion terrain cropping: 512x512 preserves exact (x, y) in [0, 256); 64x64 edge-clamps.
    val varHeights = FloatArray(512 * 512) { i -> (i % 512) * 1000f + (i / 512) }
    val varTerrain = HostTerrain.fromR32(OarImporter.heightmapBytes(varHeights), 20f)
    check(
        "512x512 varregion heightmap crops to [0, 256) without downsampling",
        varTerrain != null &&
            varTerrain.heightAt(0f, 0f) == 0f &&
            varTerrain.heightAt(128f, 64f) == 128064f &&
            varTerrain.heightAt(255f, 255f) == 255255f,
        "at(128,64)=${varTerrain?.heightAt(128f, 64f)} at(255,255)=${varTerrain?.heightAt(255f, 255f)}",
    )
    val smallHeights = FloatArray(64 * 64) { i -> (i % 64) * 100f + (i / 64) }
    val smallTerrain = HostTerrain.fromR32(OarImporter.heightmapBytes(smallHeights), 20f)
    check(
        "smaller heightmap edge-clamps to [0, side - 1]",
        smallTerrain != null &&
            smallTerrain.heightAt(30f, 40f) == 3040f &&
            smallTerrain.heightAt(200f, 200f) == 6363f,
        "at(30,40)=${smallTerrain?.heightAt(30f, 40f)} at(200,200)=${smallTerrain?.heightAt(200f, 200f)}",
    )

    // WireWriter truncation + rich world (>255-byte regionName, text, extraParams, plus malformed object).
    val utf8BoundaryInput = "a".repeat(253) + "\u00E9" + "z"
    val truncatedWire = WireWriter().str1(utf8BoundaryInput).toByteArray()
    val decodedStr = WireReader(truncatedWire).str1()
    check(
        "WireWriter.str1 truncates on UTF-8 byte boundaries to <=254 bytes + null",
        truncatedWire.size <= 256 && (truncatedWire[0].toInt() and 0xFF) == 254 &&
            decodedStr == "a".repeat(253) && '\uFFFD' !in decodedStr,
        "len=${decodedStr.length} wireLen=${truncatedWire.size}",
    )
    val clampedBin = WireWriter().bin1(ByteArray(300) { 0x5A }).toByteArray()
    check(
        "WireWriter.bin1 clamps >255-byte blobs to 255 bytes",
        clampedBin.size == 256 && (clampedBin[0].toInt() and 0xFF) == 255,
        "size=${clampedBin.size}",
    )

    val richPkg =
        LpWorldPackage(
            manifest =
                WorldManifest(
                    id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
                    kind = WorldKind.CLASSIC,
                    title = "R".repeat(300),
                    description = "rich wire-limit test world",
                    author = Author("Kaleaon", ""),
                    spawn = Spawn(listOf(128.0, 128.0, 30.0), listOf(129.0, 128.0, 30.0)),
                    classic = ClassicSpec(regionSize = listOf(256, 256), waterHeight = 20.0),
                ),
            scene =
                WorldScene(
                    objects =
                        listOf(
                            WorldObject(
                                id = "55555555-5555-4555-8555-555555555555",
                                name = "Long Hover Text Object",
                                position = listOf(130.0, 128.0, 28.0),
                                scale = listOf(1.0, 1.0, 1.0),
                                text = "T".repeat(400),
                                extraParams = Base64.getEncoder().encodeToString(ByteArray(300) { 0x2A }),
                            ),
                            WorldObject(
                                id = "66666666-6666-4666-8666-666666666666",
                                name = "Malformed Object",
                                position = emptyList(),
                                scale = listOf(1.0, 1.0, 1.0),
                            ),
                        ),
                ),
        )
    val richHost = WorldHost(richPkg, HostConfig(port = 18805, eventQueueTimeoutMs = 100, captureDiagnostics = true)).start()
    try {
        val base = "http://127.0.0.1:18805"
        val (_, richLoginBody) = http("POST", "$base/login", loginXml("Rich", "Tester", ""))
        val richLogin = richLoginBody.decodeToString()
        val richAgent = UUID.fromString(WorldHost.xmlMember(richLogin, "agent_id"))
        val richSession = UUID.fromString(WorldHost.xmlMember(richLogin, "session_id"))
        val richCircuit = WorldHost.xmlMember(richLogin, "circuit_code")!!.toInt()
        val richFrom = InetSocketAddress(InetAddress.getByName("127.0.0.8"), 18805)
        var rSeq = 0

        fun sendRich(
            id: Int,
            body: ByteArray,
        ) {
            richHost.handlePacketBytes(PacketCodec.encode(++rSeq, PacketFlags.RELIABLE, id, body), richFrom)
        }
        sendRich(
            Msg.UseCircuitCode,
            WireWriter()
                .u32(richCircuit.toLong())
                .uuid(richSession)
                .uuid(richAgent)
                .toByteArray(),
        )
        sendRich(
            Msg.CompleteAgentMovement,
            WireWriter()
                .uuid(richAgent)
                .uuid(richSession)
                .u32(richCircuit.toLong())
                .toByteArray(),
        )
        val deadline = System.currentTimeMillis() + 10000
        while (System.currentTimeMillis() < deadline &&
            richHost.sentPackets.none { it.first == Msg.ChatFromSimulator && it.second.decodeToString().contains("Welcome to") }
        ) {
            Thread.sleep(30)
        }
        check(
            "rich world (>255-byte regionName/text/extraParams + malformed obj) streams welcome chat",
            richHost.sentPackets.any { it.first == Msg.RegionHandshake } &&
                richHost.sentPackets.any { it.first == Msg.ObjectUpdate } &&
                richHost.sentPackets.any { it.first == Msg.ChatFromSimulator && it.second.decodeToString().contains("Welcome to") },
            "sent=${richHost.sentPackets.map { it.first }}",
        )
    } finally {
        richHost.close()
    }

    // Open local mode: any name, password ignored, clearly labeled.
    // Also verify default HostConfig() leaves captureDiagnostics off (zero entries recorded)
    // and welcome page edge cases: blank description omits empty <p></p>,
    // HTML special characters are escaped, and UTF-8 non-ASCII characters round-trip.
    check("default HostConfig disables diagnostic capture", !HostConfig().captureDiagnostics)
    val edgePkg =
        LpWorldPackage(
            manifest =
                pkg.manifest.copy(
                    title = "Café & <Isle>",
                    description = "   ",
                ),
            scene = pkg.scene,
            entries = pkg.entries,
        )
    val open = WorldHost(edgePkg, HostConfig(port = 18805, eventQueueTimeoutMs = 100)).start()
    try {
        val (_, body) = http("POST", "http://127.0.0.1:18805/login", loginXml("Anyone", "Resident", "whatever"))
        val loginStr = body.decodeToString()
        check(
            "open local mode login succeeds + labeled",
            loginStr.contains("<string>true</string>") &&
                loginStr.contains("open local mode"),
        )

        val edgeWelcome = httpResponse("GET", "http://127.0.0.1:18805/welcome")
        val edgeHtml = edgeWelcome.body.toString(Charsets.UTF_8)
        check(
            "welcome page omits blank description + escapes HTML + UTF-8",
            edgeWelcome.status == 200 &&
                edgeWelcome.contentType == "text/html; charset=utf-8" &&
                edgeHtml.contains("<title>Café &amp; &lt;Isle&gt;</title>") &&
                edgeHtml.contains("<h1>Café &amp; &lt;Isle&gt;</h1>") &&
                !edgeHtml.contains("<p></p>") &&
                !edgeHtml.contains("<p>   </p>"),
            "status=${edgeWelcome.status} type=${edgeWelcome.contentType} html=${edgeHtml.take(300)}",
        )

        val openAgent = UUID.fromString(WorldHost.xmlMember(loginStr, "agent_id")!!)
        val openSession = UUID.fromString(WorldHost.xmlMember(loginStr, "session_id")!!)
        val openCircuit = WorldHost.xmlMember(loginStr, "circuit_code")!!.toInt()
        val openFrom = InetSocketAddress(InetAddress.getByName("127.0.0.6"), 18805)
        var openSeq = 0

        fun openSend(
            messageId: Int,
            payload: ByteArray,
            reliable: Boolean = true,
        ) {
            val bytes = PacketCodec.encode(++openSeq, if (reliable) PacketFlags.RELIABLE else 0, messageId, payload)
            open.handlePacketBytes(bytes, openFrom)
        }
        openSend(
            Msg.UseCircuitCode,
            WireWriter()
                .u32(openCircuit.toLong())
                .uuid(openSession)
                .uuid(openAgent)
                .toByteArray(),
        )
        openSend(Msg.StartPingCheck, WireWriter().u8(9).toByteArray(), reliable = false)
        openSend(
            Msg.ChatFromViewer,
            WireWriter()
                .uuid(openAgent)
                .uuid(openSession)
                .str2("should not be captured")
                .u8(1)
                .u32(0)
                .toByteArray(),
        )
        check(
            "default HostConfig records zero diagnostic entries",
            open.packetsReceived.isEmpty() && open.sentPackets.isEmpty() &&
                open.sentPacketsByRecipient.isEmpty() &&
                open.sentPacketsTo.isEmpty() && open.chatReceived.isEmpty(),
            "recv=${open.packetsReceived.size} sent=${open.sentPackets.size} sentByRecip=${open.sentPacketsByRecipient.size} sentTo=${open.sentPacketsTo.size} chat=${open.chatReceived.size}",
        )
    } finally {
        open.close()
    }

    // Bounded diagnostic capture: when captureDiagnostics = true, all five buffers enforce MAX_DIAGNOSTIC_CAPTURE.
    val bounded =
        WorldHost(
            pkg,
            HostConfig(port = 18805, eventQueueTimeoutMs = 100, captureDiagnostics = true),
        ).start()
    try {
        val (_, body) = http("POST", "http://127.0.0.1:18805/login", loginXml("Cap", "Tester", "whatever"))
        val loginStr = body.decodeToString()
        val capAgent = UUID.fromString(WorldHost.xmlMember(loginStr, "agent_id")!!)
        val capSession = UUID.fromString(WorldHost.xmlMember(loginStr, "session_id")!!)
        val capCircuit = WorldHost.xmlMember(loginStr, "circuit_code")!!.toInt()
        val capFrom = InetSocketAddress(InetAddress.getByName("127.0.0.7"), 18805)
        val useCircuitBytes =
            PacketCodec.encode(
                1,
                0,
                Msg.UseCircuitCode,
                WireWriter()
                    .u32(capCircuit.toLong())
                    .uuid(capSession)
                    .uuid(capAgent)
                    .toByteArray(),
            )
        bounded.handlePacketBytes(useCircuitBytes, capFrom)

        val cap = WorldHost.MAX_DIAGNOSTIC_CAPTURE
        val chatBytes =
            PacketCodec.encode(
                2,
                0,
                Msg.ChatFromViewer,
                WireWriter()
                    .uuid(capAgent)
                    .uuid(capSession)
                    .str2("ping")
                    .u8(1)
                    .u32(0)
                    .toByteArray(),
            )
        // Each ChatFromViewer triggers 1 packetsReceived, 1 chatReceived, 1 sentPackets, 1 sentPacketsByRecipient, and 1 sentPacketsTo (ChatFromSimulator).
        repeat(cap + 500) {
            bounded.handlePacketBytes(chatBytes, capFrom)
        }
        check(
            "enabled capture bounds packetsReceived, sentPackets, sentPacketsByRecipient, sentPacketsTo, and chatReceived to $cap",
            bounded.packetsReceived.size == cap &&
                bounded.sentPackets.size == cap &&
                bounded.sentPacketsByRecipient.size == cap &&
                bounded.sentPacketsTo.size == cap &&
                bounded.chatReceived.size == cap,
            "recv=${bounded.packetsReceived.size} sent=${bounded.sentPackets.size} sentByRecip=${bounded.sentPacketsByRecipient.size} sentTo=${bounded.sentPacketsTo.size} chat=${bounded.chatReceived.size}",
        )
    } finally {
        bounded.close()
    }

    // Procedural-only .lpworld materialization + BLAKE3-keyed cache reuse.
    ProceduralMaterializer.clearCache()
    val proceduralOnlyPkg = LpWorldPackage(
        manifest = WorldManifest(
            id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
            kind = WorldKind.CLASSIC,
            title = "Procedural Harbor",
            description = "Procedural-only .lpworld materialized on load",
            author = Author("Kaleaon", ""),
            spawn = Spawn(listOf(128.0, 128.0, 30.0), listOf(129.0, 128.0, 30.0)),
            classic = ClassicSpec(regionSize = listOf(256, 256), waterHeight = 20.0),
            procedural = ProceduralSpec(
                version = 1,
                seed = "4294967297",
                budgets = ProceduralBudgets(maxVertices = 250_000, maxTextureResolution = 128, maxInstances = 4096, maxOperators = 64),
                operators = listOf(
                    ProceduralOperator(
                        id = "base_noise",
                        kind = ProceduralOperatorKind.TERRAIN,
                        op = "fbm_heightfield",
                        params = mapOf("resolution" to ProceduralParam.Num(32.0), "amplitude" to ProceduralParam.Num(32.0)),
                    ),
                    ProceduralOperator(
                        id = "eroded_height",
                        kind = ProceduralOperatorKind.TERRAIN,
                        op = "hydraulic_erosion",
                        inputs = listOf("base_noise"),
                        params = mapOf("iterations" to ProceduralParam.Num(300.0)),
                    ),
                    ProceduralOperator(
                        id = "stone_albedo",
                        kind = ProceduralOperatorKind.MATERIAL,
                        op = "cellular_stone",
                        params = mapOf("resolution" to ProceduralParam.Num(32.0)),
                    ),
                    ProceduralOperator(
                        id = "harbor_keep",
                        kind = ProceduralOperatorKind.ARCHITECTURE,
                        op = "modular_bastion",
                        inputs = listOf("eroded_height", "stone_albedo"),
                        params = mapOf(
                            "floors" to ProceduralParam.Num(2.0),
                            "footprint" to ProceduralParam.Vec(listOf(16.0, 16.0)),
                            "origin" to ProceduralParam.Vec(listOf(128.0, 128.0, 20.0)),
                        ),
                    ),
                ),
                outputs = ProceduralOutputs(
                    terrainHeightmap = "eroded_height",
                    architectureMeshes = listOf("harbor_keep"),
                    materials = mapOf("slot_stone" to "stone_albedo"),
                ),
            ),
        ),
        scene = WorldScene(), // empty static scene!
        entries = emptyMap(), // no static heightmap or assets!
    )

    val procHost1 = WorldHost(proceduralOnlyPkg, HostConfig(port = 18805, eventQueueTimeoutMs = 100)).start()
    try {
        check("procedural host computes 64-char BLAKE3 hash", procHost1.proceduralContentHash?.length == 64)
        var minH = Float.POSITIVE_INFINITY
        var maxH = Float.NEGATIVE_INFINITY
        for (y in 0 until 256 step 16) for (x in 0 until 256 step 16) {
            val h = procHost1.terrain.heightAt(x.toFloat(), y.toFloat())
            if (h < minH) minH = h
            if (h > maxH) maxH = h
        }
        check("procedural host serves non-flat HostTerrain", maxH > minH + 0.1f, "range=$minH..$maxH")
        check(
            "procedural host materializes architecture WorldObject",
            procHost1.sceneObjects.any { it.name == "harbor_keep" && it.sculptType == 5 && it.sculptTexture.isNotBlank() },
        )
        val keepObj = procHost1.sceneObjects.first { it.name == "harbor_keep" }
        val (_, procLoginBody) = http("POST", "http://127.0.0.1:18805/login", loginXml("Proc", "Tester", ""))
        val procSeedCapUrl = WorldHost.xmlMember(procLoginBody.decodeToString(), "seed_capability")
        val (_, procSeedBody) = http("POST", procSeedCapUrl!!, "<llsd><array /></llsd>".toByteArray(), "application/llsd+xml")
        val procSeed = procSeedBody.decodeToString()
        val procMeshCapUrl = llsdString(procSeed, "GetMesh2")!!
        val procTexCapUrl = llsdString(procSeed, "GetTexture")!!
        val (meshStatus, meshBytes) = http("GET", "$procMeshCapUrl?mesh_id=${keepObj.sculptTexture}")
        check("procedural host serves synthesized LLMesh via GetMesh2", meshStatus == 200 && meshBytes.isNotEmpty(), "status=$meshStatus")
        val matId = procHost1.materializedProcedural?.materialAssetIds?.get("slot_stone")
        val (texStatus, texBytes) = http("GET", "$procTexCapUrl?texture_id=$matId")
        check("procedural host serves synthesized PBR material via GetTexture", texStatus == 200 && texBytes.size == 32 * 32 * 4, "status=$texStatus size=${texBytes.size}")
    } finally {
        procHost1.close()
    }

    val callsAfterFirst = ProceduralMaterializer.generationCallCount()
    val procHost2 = WorldHost(proceduralOnlyPkg, HostConfig(port = 18805, eventQueueTimeoutMs = 100))
    check(
        "repeated procedural loads reuse BLAKE3 cache and produce byte-identical hashes",
        procHost2.proceduralContentHash == procHost1.proceduralContentHash &&
            ProceduralMaterializer.generationCallCount() == callsAfterFirst &&
            ProceduralMaterializer.cachedByHash(procHost2.proceduralContentHash!!) != null,
        "hash1=${procHost1.proceduralContentHash} hash2=${procHost2.proceduralContentHash} calls=$callsAfterFirst->${ProceduralMaterializer.generationCallCount()}",
    )
    // Batch ObjectUpdate encoder regression tests: empty, MTU packing, oversized single object, 255-count cap.
    run {
        val emptyPackets = ObjectUpdateEncoder.batchFromWorldObjects(emptyList(), emptyMap())
        check("batchFromWorldObjects emits 0 packets for empty scene", emptyPackets.isEmpty())

        val te = Base64.getEncoder().encodeToString(ObjectUpdateEncoder.DEFAULT_TEXTURE_ENTRY)
        val bigTe = Base64.getEncoder().encodeToString(ByteArray(1400) { (it and 0xFF).toByte() })
        val mixed =
            listOf(
                WorldObject(
                    id = "00000001-0000-4000-8000-000000000001",
                    name = "Before1",
                    position = listOf(10.0, 10.0, 25.0),
                    textureEntry = te,
                ),
                WorldObject(
                    id = "00000002-0000-4000-8000-000000000002",
                    name = "Before2",
                    position = listOf(12.0, 10.0, 25.0),
                    textureEntry = te,
                ),
                WorldObject(
                    id = "00000003-0000-4000-8000-000000000003",
                    name = "Oversized",
                    position = listOf(14.0, 10.0, 25.0),
                    textureEntry = bigTe,
                ),
                WorldObject(
                    id = "00000004-0000-4000-8000-000000000004",
                    name = "After1",
                    position = listOf(16.0, 10.0, 25.0),
                    textureEntry = te,
                ),
                WorldObject(
                    id = "00000005-0000-4000-8000-000000000005",
                    name = "After2",
                    position = listOf(18.0, 10.0, 25.0),
                    textureEntry = te,
                ),
            )
        val mixedIds = mixed.mapIndexed { i, o -> o.id to (i + 1L) }.toMap()
        val mixedPackets = ObjectUpdateEncoder.batchFromWorldObjects(mixed, mixedIds)
        val mixedDecoded = mixedPackets.map { decodeObjectUpdatePacket(it) }
        check(
            "oversized single object emitted alone (count=1) while neighbors batch",
            mixedPackets.size == 3 &&
                mixedDecoded[0].first == 2 && mixedPackets[0].size <= ObjectUpdateEncoder.DEFAULT_MAX_PACKET_BYTES &&
                mixedDecoded[1].first == 1 && mixedPackets[1].size > ObjectUpdateEncoder.DEFAULT_MAX_PACKET_BYTES &&
                mixedDecoded[2].first == 2 && mixedPackets[2].size <= ObjectUpdateEncoder.DEFAULT_MAX_PACKET_BYTES &&
                mixedDecoded.flatMap { it.second }.map { it.localId } == listOf(1L, 2L, 3L, 4L, 5L),
            "sizes=${mixedPackets.map { it.size }} counts=${mixedDecoded.map { it.first }}",
        )

        val many =
            List(300) { i ->
                WorldObject(
                    id = UUID(0L, i + 1L).toString(),
                    name = "Obj-$i",
                    position = listOf(10.0 + (i % 200), 10.0 + (i / 200), 25.0),
                    textureEntry = te,
                )
            }
        val manyIds = many.mapIndexed { i, o -> o.id to (i + 1L) }.toMap()
        val mtuPackets = ObjectUpdateEncoder.batchFromWorldObjects(many, manyIds)
        val mtuDecoded = mtuPackets.map { decodeObjectUpdatePacket(it) }
        check(
            "batchFromWorldObjects respects 1200-byte MTU target across 300 objects",
            mtuPackets.size < many.size &&
                mtuPackets.all { it.size <= ObjectUpdateEncoder.DEFAULT_MAX_PACKET_BYTES } &&
                mtuDecoded.all { it.first in 1..ObjectUpdateEncoder.MAX_OBJECTS_PER_PACKET } &&
                mtuDecoded.sumOf { it.first } == many.size,
            "packets=${mtuPackets.size} maxBytes=${mtuPackets.maxOfOrNull { it.size }} total=${mtuDecoded.sumOf { it.first }}",
        )
        val countCapped = ObjectUpdateEncoder.batchFromWorldObjects(many, manyIds, maxPacketBytes = 1_000_000)
        val countCappedCounts = countCapped.map { decodeObjectUpdatePacket(it).first }
        check(
            "batchFromWorldObjects caps count at 255 objects per packet",
            countCappedCounts == listOf(255, 45),
            "counts=$countCappedCounts",
        )
    }

    // Empty scene WorldHost: 0 scene ObjectUpdate packets, still sends terrain + avatar + CoarseLocationUpdate + welcome chat.
    run {
        val emptyPkg = LpWorldPackage(original.manifest, WorldScene(emptyList(), original.scene.parcels), original.entries)
        val emptyHost = WorldHost(emptyPkg, HostConfig(port = 18806, eventQueueTimeoutMs = 100, captureDiagnostics = true)).start()
        try {
            val (_, loginBody) = http("POST", "http://127.0.0.1:18806/login", loginXml("Empty", "Tester", ""))
            val login = loginBody.decodeToString()
            val agent = UUID.fromString(WorldHost.xmlMember(login, "agent_id"))
            val session = UUID.fromString(WorldHost.xmlMember(login, "session_id"))
            val circuit = WorldHost.xmlMember(login, "circuit_code")!!.toInt()
            val from = InetSocketAddress(InetAddress.getByName("127.0.0.10"), 18806)
            var s = 0

            fun sendU(
                id: Int,
                body: ByteArray,
            ) = emptyHost.handlePacketBytes(PacketCodec.encode(++s, PacketFlags.RELIABLE, id, body), from)
            sendU(
                Msg.UseCircuitCode,
                WireWriter()
                    .u32(circuit.toLong())
                    .uuid(session)
                    .uuid(agent)
                    .toByteArray(),
            )
            sendU(
                Msg.CompleteAgentMovement,
                WireWriter()
                    .uuid(agent)
                    .uuid(session)
                    .u32(circuit.toLong())
                    .toByteArray(),
            )
            val dl = System.currentTimeMillis() + 5000
            while (System.currentTimeMillis() < dl &&
                emptyHost.sentPackets.none { it.first == Msg.ChatFromSimulator && it.second.decodeToString().contains("Welcome to") }
            ) {
                Thread.sleep(20)
            }
            val sent = emptyHost.sentPackets.toList()
            val objUpdates = sent.filter { it.first == Msg.ObjectUpdate }.map { decodeObjectUpdatePacket(it.second) }
            val layerCount = sent.count { it.first == Msg.LayerData }
            check(
                "empty scene sends terrain, avatar only, CoarseLocationUpdate, and welcome chat",
                layerCount == 86 &&
                    objUpdates.size == 1 &&
                    objUpdates[0].first == 1 &&
                    objUpdates[0].second[0].pcode == ObjectUpdateEncoder.PCODE_AVATAR &&
                    sent.any { it.first == Msg.CoarseLocationUpdate } &&
                    sent.any { it.first == Msg.ChatFromSimulator && it.second.decodeToString().contains("(0 objects)") },
                "layers=$layerCount objPackets=${objUpdates.size}",
            )
        } finally {
            emptyHost.close()
        }
    }

    // Repeated client joins + login timing regression test on a 1,000-object world.
    run {
        val te = Base64.getEncoder().encodeToString(ObjectUpdateEncoder.DEFAULT_TEXTURE_ENTRY)
        val thousandObjects =
            List(1000) { i ->
                WorldObject(
                    id = UUID(0x1000L, i + 1L).toString(),
                    name = "Prim-$i",
                    position = listOf(16.0 + (i % 220), 16.0 + (i / 220) * 4.0, 28.0),
                    scale = listOf(1.0, 1.0, 1.0),
                    textureEntry = te,
                )
            }
        val largePkg = LpWorldPackage(original.manifest, WorldScene(thousandObjects, original.scene.parcels), original.entries)
        val largeHost = WorldHost(largePkg, HostConfig(port = 18807, eventQueueTimeoutMs = 100, captureDiagnostics = true)).start()
        try {
            var s = 0

            fun joinAndMeasure(
                firstName: String,
                ip: String,
            ): Pair<Long, List<Pair<Int, ByteArray>>> {
                val (_, loginBody) = http("POST", "http://127.0.0.1:18807/login", loginXml(firstName, "Bench", ""))
                val login = loginBody.decodeToString()
                val agent = UUID.fromString(WorldHost.xmlMember(login, "agent_id"))
                val session = UUID.fromString(WorldHost.xmlMember(login, "session_id"))
                val circuit = WorldHost.xmlMember(login, "circuit_code")!!.toInt()
                val from = InetSocketAddress(InetAddress.getByName(ip), 18807)
                val t0 = System.nanoTime()
                largeHost.handlePacketBytes(
                    PacketCodec.encode(
                        ++s,
                        PacketFlags.RELIABLE,
                        Msg.UseCircuitCode,
                        WireWriter()
                            .u32(circuit.toLong())
                            .uuid(session)
                            .uuid(agent)
                            .toByteArray(),
                    ),
                    from,
                )
                largeHost.handlePacketBytes(
                    PacketCodec.encode(
                        ++s,
                        PacketFlags.RELIABLE,
                        Msg.CompleteAgentMovement,
                        WireWriter()
                            .uuid(agent)
                            .uuid(session)
                            .u32(circuit.toLong())
                            .toByteArray(),
                    ),
                    from,
                )
                val dl = System.currentTimeMillis() + 5000
                while (System.currentTimeMillis() < dl) {
                    val slice = largeHost.sentPacketsTo.filter { it.first == agent }.map { it.second to it.third }
                    if (slice.any { it.first == Msg.ChatFromSimulator && it.second.decodeToString().contains("Welcome to") }) {
                        val elapsedMs = (System.nanoTime() - t0) / 1_000_000L
                        return elapsedMs to slice
                    }
                    Thread.sleep(5)
                }
                return ((System.nanoTime() - t0) / 1_000_000L) to
                    largeHost.sentPacketsTo.filter { it.first == agent }.map { it.second to it.third }
            }

            val (join1Ms, slice1) = joinAndMeasure("Bob", "127.0.0.11")
            val (join2Ms, slice2) = joinAndMeasure("Carol", "127.0.0.12")
            val decoded1 = slice1.filter { it.first == Msg.ObjectUpdate }.map { decodeObjectUpdatePacket(it.second) }
            val decoded2 = slice2.filter { it.first == Msg.ObjectUpdate }.map { decodeObjectUpdatePacket(it.second) }
            val ids1 = slice1.map { it.first }
            val orderOk =
                ids1.indexOf(Msg.AgentMovementComplete) in 0 until ids1.indexOf(Msg.RegionHandshake) &&
                    ids1.indexOf(Msg.RegionHandshake) < ids1.indexOf(Msg.LayerData) &&
                    ids1.lastIndexOf(Msg.LayerData) < ids1.indexOf(Msg.ObjectUpdate) &&
                    ids1.lastIndexOf(Msg.ObjectUpdate) < ids1.indexOf(Msg.CoarseLocationUpdate) &&
                    ids1.indexOf(Msg.CoarseLocationUpdate) < ids1.indexOf(Msg.ChatFromSimulator)

            check(
                "repeated joins deliver 256 terrain patches + 1000 batched scene objects + avatars in order",
                slice1.count { it.first == Msg.LayerData } == 86 &&
                    slice2.count { it.first == Msg.LayerData } == 86 &&
                    decoded1.size < 1000 &&
                    decoded1.sumOf { it.first } == 1001 &&
                    decoded2.sumOf { it.first } == 1002 &&
                    orderOk,
                "j1Packets=${decoded1.size} j1Objs=${decoded1.sumOf { it.first }} j2Objs=${decoded2.sumOf { it.first }} orderOk=$orderOk",
            )
            // Previous unbatched + per-packet sleep(2)/sleep(1) baseline took ~1,460 ms per client for 1,000 objects.
            check(
                "1000-object login scenario completes well below per-packet sleep baseline (join1=${join1Ms}ms, join2=${join2Ms}ms)",
                join1Ms < 1000 && join2Ms < 500,
                "join1Ms=$join1Ms join2Ms=$join2Ms",
            )
        } finally {
            largeHost.close()
        }
    }

    // LlsdXml.escape + WorldHost.xmlMember XML entity round-trips.
    run {
        val samples =
            listOf(
                """A & B <tag> "quoted"""",
                "&lt;already&gt; &amp; &quot;escaped&quot;",
                "&amp;lt;double&amp;gt;",
            )
        for ((idx, sample) in samples.withIndex()) {
            val escaped = LlsdXml.escape(sample)
            val xml = "<member><name>field</name><value><string>$escaped</string></value></member>"
            val decoded = WorldHost.xmlMember(xml, "field")
            check("xmlMember round-trip sample #$idx", decoded == sample, "escaped=$escaped decoded=$decoded")
        }
        check(
            "LlsdXml.escape encodes &, <, >, and \"",
            LlsdXml.escape("""&<>""" + "\"") == "&amp;&lt;&gt;&quot;",
            LlsdXml.escape("""&<>""" + "\""),
        )
        check(
            "WorldHost.xmlMember preserves pre-escaped &amp;lt; as &lt;",
            WorldHost.xmlMember("<member><name>k</name><value><string>&amp;lt;</string></value></member>", "k") == "&lt;",
        )
    }

    // HostConfig.regionNameOverride overrides regionName, grid_info, directory.json, and welcome page.
    run {
        val overrideHost =
            WorldHost(
                pkg,
                HostConfig(
                    port = 18809,
                    eventQueueTimeoutMs = 100,
                    regionNameOverride = "Renamed Harbor",
                ),
            ).start()
        try {
            val base = "http://127.0.0.1:18809"
            val (_, giBody) = http("GET", "$base/get_grid_info")
            val gi = giBody.decodeToString()
            val (_, dirBody) = http("GET", "$base/directory.json")
            val dir = dirBody.decodeToString()
            val (_, welcomeBody) = http("GET", "$base/welcome")
            val welcome = welcomeBody.decodeToString()
            check(
                "regionNameOverride updates regionName, get_grid_info, directory.json, and welcome page",
                overrideHost.regionName == "Renamed Harbor" &&
                    "<gridname>Renamed Harbor (Linkpoint World)</gridname>" in gi &&
                    "\"Renamed Harbor\"" in dir &&
                    "\"Host Test Isle\"" !in dir &&
                    "<h1>Renamed Harbor</h1>" in welcome &&
                    pkg.manifest.title == "Host Test Isle",
                "regionName=${overrideHost.regionName} gi=$gi dir=$dir",
            )
        } finally {
            overrideHost.close()
        }
        val blankOverrideHost = WorldHost(pkg, HostConfig(regionNameOverride = "   "))
        check(
            "blank regionNameOverride falls back to manifest title",
            blankOverrideHost.regionName == "Host Test Isle",
            "regionName=${blankOverrideHost.regionName}",
        )
    }

    runPureSimulationTests(pkg)
    runMultiClientSimulationTests(pkg)
    runNonUuidObjectInspectionTests(original)
    runUnboundLoginTimeoutTests(pkg)
    runLanDirectoryStatusTests(original)

    println("world-host: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
}

private data class DecodedObjectUpdate(
    val localId: Long,
    val fullId: UUID,
    val pcode: Int,
    val position: Vec3,
    val parentLocalId: Long,
)

private fun decodeObjectUpdate(body: ByteArray): DecodedObjectUpdate {
    val r = WireReader(body)
    r.u64() // regionHandle
    r.u16() // timeDilation
    r.u8() // count
    val localId = r.u32()
    r.u8() // state
    val fullId = r.uuid()
    r.u32() // crc
    val pcode = r.u8()
    r.u8()
    r.u8() // material, clickAction
    r.vec3() // scale
    val objDataLen = r.u8()
    val dr = WireReader(r.bytes(objDataLen))
    if (pcode == ObjectUpdateEncoder.PCODE_AVATAR) dr.bytes(16) // collision plane
    val pos = dr.vec3()
    val parentLocalId = r.u32()
    return DecodedObjectUpdate(localId, fullId, pcode, Vec3(pos[0], pos[1], pos[2]), parentLocalId)
}

private fun agentUpdateBody(
    agent: UUID,
    session: UUID,
    bodyRot: Quat = Quat.IDENTITY,
    controlFlags: Int = 0,
    cameraCenter: Vec3 = Vec3.ZERO,
): ByteArray {
    val sign = if (bodyRot.w < 0f) -1f else 1f
    return WireWriter()
        .uuid(agent)
        .uuid(session)
        .vec3(bodyRot.x * sign, bodyRot.y * sign, bodyRot.z * sign)
        .vec3(0f, 0f, 0f)
        .u8(0)
        .vec3(cameraCenter.x, cameraCenter.y, cameraCenter.z)
        .vec3(1f, 0f, 0f)
        .vec3(0f, 1f, 0f)
        .vec3(0f, 0f, 1f)
        .f32(64f)
        .u32(controlFlags.toLong() and 0xFFFFFFFFL)
        .u8(0)
        .toByteArray()
}

private fun runPureSimulationTests(pkg: LpWorldPackage) {
    val terrain = HostTerrain.fromR32(pkg.entries["terrain/heightmap.r32"], 20f)!!
    val sim = AvatarSimulation(terrain)

    // Walk forward along +X and clamp Z to HostTerrain.heightAt() + AVATAR_HALF_HEIGHT.
    val avatar = AvatarState(localId = 1_000_001L, position = sim.spawnPosition(floatArrayOf(128f, 128f, 30f)))
    sim.applyAgentUpdate(avatar, Quat.IDENTITY, AgentControlFlags.AT_POS, 1000L)
    repeat(20) { sim.stepAvatar(avatar, KinematicConfig.TICK_DT_SEC) }
    val expectedZ = terrain.heightAt(avatar.position.x, avatar.position.y) + KinematicConfig.AVATAR_HALF_HEIGHT
    check(
        "pure sim: walk forward advances +X and clamps ground Z",
        kotlin.math.abs(avatar.position.x - (128f + KinematicConfig.WALK_SPEED)) < 0.05f &&
            kotlin.math.abs(avatar.position.y - 128f) < 0.05f &&
            kotlin.math.abs(avatar.position.z - expectedZ) < 0.01f,
        "pos=${avatar.position} expectedZ=$expectedZ",
    )

    // Running is faster than walking.
    val xBeforeRun = avatar.position.x
    sim.applyAgentUpdate(avatar, Quat.IDENTITY, AgentControlFlags.AT_POS or AgentControlFlags.FAST_AT, 2000L)
    repeat(20) { sim.stepAvatar(avatar, KinematicConfig.TICK_DT_SEC) }
    check(
        "pure sim: run speed exceeds walk speed",
        kotlin.math.abs((avatar.position.x - xBeforeRun) - KinematicConfig.RUN_SPEED) < 0.05f,
        "dx=${avatar.position.x - xBeforeRun}",
    )

    // Turning rotates yaw; flying ascends Z above terrain.
    val rotBeforeTurn = avatar.rotation
    sim.applyAgentUpdate(avatar, Quat.IDENTITY, AgentControlFlags.YAW_POS or AgentControlFlags.FLY or AgentControlFlags.UP_POS, 3000L)
    val zBeforeFly = avatar.position.z
    repeat(10) { sim.stepAvatar(avatar, KinematicConfig.TICK_DT_SEC) }
    check(
        "pure sim: turning rotates yaw and flying ascends Z",
        avatar.rotation != rotBeforeTurn && avatar.position.z > zBeforeFly + 2f,
        "rot=${avatar.rotation} dz=${avatar.position.z - zBeforeFly}",
    )

    // Region bounds clamp X and Y within [0, 255].
    val edge = AvatarState(localId = 1_000_002L, position = sim.clampPosition(254.5f, 254.5f, 30f))
    sim.applyAgentUpdate(edge, Quat.fromYaw((kotlin.math.PI / 4.0).toFloat()), AgentControlFlags.AT_POS or AgentControlFlags.FLY, 4000L)
    repeat(20) { sim.stepAvatar(edge, KinematicConfig.TICK_DT_SEC) }
    check(
        "pure sim: region bounds clamp X/Y to 0..255",
        edge.position.x <= KinematicConfig.MAX_REGION_COORD && edge.position.y <= KinematicConfig.MAX_REGION_COORD,
        "pos=${edge.position}",
    )

    // Sitting suppresses walk motion; stand-up restores standing.
    sim.sitOnObject(avatar, 1L, Vec3(134f, 126f, 28f), Vec3(0f, 0f, 0.5f), 5000L)
    sim.applyAgentUpdate(avatar, Quat.IDENTITY, AgentControlFlags.AT_POS, 5100L)
    val sitStep = sim.stepAvatar(avatar, KinematicConfig.TICK_DT_SEC)
    check(
        "pure sim: seated avatar ignores walk input",
        !sitStep.moved && avatar.isSeated && avatar.parentLocalId == 1L && avatar.position == Vec3(0f, 0f, 0.5f),
        "step=$sitStep pos=${avatar.position}",
    )
    sim.applyAgentUpdate(avatar, Quat.IDENTITY, AgentControlFlags.STAND_UP, 5200L)
    val standStep = sim.stepAvatar(avatar, KinematicConfig.TICK_DT_SEC)
    check(
        "pure sim: stand-up clears parentLocalId and restores world position",
        standStep.stoodUp && !avatar.isSeated && avatar.parentLocalId == 0L && avatar.position.x > 130f,
        "step=$standStep pos=${avatar.position}",
    )

    // Stationary mouse-look turn marks rotation dirty for one tick, then goes idle.
    val stationary = AvatarState(
        localId = 1_000_003L,
        position = sim.clampPosition(128f, 128f, terrain.heightAt(128f, 128f) + KinematicConfig.AVATAR_HALF_HEIGHT),
    )
    val idleBefore = sim.stepAvatar(stationary, KinematicConfig.TICK_DT_SEC)
    check("pure sim: idle stationary avatar returns moved=false", !idleBefore.moved)

    val turnedRot = Quat.fromYaw(1.1f)
    sim.applyAgentUpdate(stationary, turnedRot, 0, 6000L)
    val turnTick = sim.stepAvatar(stationary, KinematicConfig.TICK_DT_SEC)
    val afterTurnIdleTick = sim.stepAvatar(stationary, KinematicConfig.TICK_DT_SEC)
    check(
        "pure sim: stationary bodyRotation change returns moved=true once then moved=false",
        turnTick.moved && !turnTick.stoodUp && !afterTurnIdleTick.moved,
        "turnTick=$turnTick afterTurnIdleTick=$afterTurnIdleTick",
    )

    // Repeating same bodyRotation (within 1e-4f) does not emit spurious moved=true ticks.
    sim.applyAgentUpdate(stationary, turnedRot, 0, 6100L)
    val sameRotTick = sim.stepAvatar(stationary, KinematicConfig.TICK_DT_SEC)
    check("pure sim: unchanged bodyRotation keeps moved=false", !sameRotTick.moved, "sameRotTick=$sameRotTick")

    // Two AgentUpdates before stepAvatar (turn then repeat) still preserve dirty flag for the next tick.
    val secondTurnRot = Quat.fromYaw(-0.6f)
    sim.applyAgentUpdate(stationary, secondTurnRot, 0, 6200L)
    sim.applyAgentUpdate(stationary, secondTurnRot, 0, 6210L)
    val preservedTurnTick = sim.stepAvatar(stationary, KinematicConfig.TICK_DT_SEC)
    val postPreservedIdle = sim.stepAvatar(stationary, KinematicConfig.TICK_DT_SEC)
    check(
        "pure sim: repeated same bodyRotation before tick preserves dirty turn once",
        preservedTurnTick.moved && !postPreservedIdle.moved,
        "preserved=$preservedTurnTick post=$postPreservedIdle",
    )

    // ImprovedTerseObjectUpdate round-trip quantization.
    val sample =
        TerseObjectUpdateCodec.Entry(
            localId = 1_000_123L,
            isAvatar = true,
            position = Vec3(132.5f, 129.25f, 29.75f),
            velocity = Vec3(3.2f, -1.5f, 0.0f),
            rotation = Quat.fromYaw(0.75f),
        )
    val decoded = TerseObjectUpdateCodec.decode(TerseObjectUpdateCodec.encode(listOf(sample)))
    val first = decoded.firstOrNull()
    check(
        "TerseObjectUpdateCodec round-trips position, velocity, and rotation",
        decoded.size == 1 && first != null &&
            first.localId == sample.localId && first.isAvatar &&
            kotlin.math.abs(first.position.x - sample.position.x) < 1e-4f &&
            kotlin.math.abs(first.velocity.x - sample.velocity.x) < 0.02f &&
            kotlin.math.abs(first.velocity.y - sample.velocity.y) < 0.02f &&
            kotlin.math.abs(first.rotation.z - sample.rotation.z) < 0.01f &&
            kotlin.math.abs(first.rotation.w - sample.rotation.w) < 0.01f,
        "got=$first",
    )
}

private fun runMultiClientSimulationTests(pkg: LpWorldPackage) {
    val config =
        HostConfig(
            port = 18805,
            eventQueueTimeoutMs = 100,
            captureDiagnostics = true,
            tickRateHz = 20,
            coarseLocationIntervalMs = 200L,
            clientTimeoutMs = 30_000L,
        )
    val host = WorldHost(pkg, config).start()
    try {
        val base = "http://127.0.0.1:18805"
        var seq = 0

        data class TestPeer(
            val agent: UUID,
            val session: UUID,
            val circuit: Int,
            val addr: InetSocketAddress,
            val localId: Long,
        )

        fun loginPeer(
            first: String,
            last: String,
            ip: String,
        ): TestPeer {
            val (_, body) = http("POST", "$base/login", loginXml(first, last, ""))
            val xml = body.decodeToString()
            val agent = UUID.fromString(WorldHost.xmlMember(xml, "agent_id")!!)
            val session = UUID.fromString(WorldHost.xmlMember(xml, "session_id")!!)
            val circuit = WorldHost.xmlMember(xml, "circuit_code")!!.toInt()
            val localId = 1_000_000L + (agent.leastSignificantBits and 0xFFFFF)
            return TestPeer(agent, session, circuit, InetSocketAddress(InetAddress.getByName(ip), 18805), localId)
        }

        fun sendAs(
            peer: TestPeer,
            messageId: Int,
            body: ByteArray,
            reliable: Boolean = true,
        ) {
            val bytes = PacketCodec.encode(++seq, if (reliable) PacketFlags.RELIABLE else 0, messageId, body)
            host.handlePacketBytes(bytes, peer.addr)
        }

        fun packetsFor(
            peer: TestPeer,
            messageId: Int,
            fromIndex: Int = 0,
        ): List<ByteArray> =
            host.sentPacketsByRecipient
                .drop(fromIndex)
                .filter { it.recipientAgentId == peer.agent && it.messageId == messageId }
                .map { it.body }

        fun waitForWelcome(peer: TestPeer) {
            val deadline = System.currentTimeMillis() + 10_000
            while (System.currentTimeMillis() < deadline &&
                packetsFor(peer, Msg.ChatFromSimulator).none { it.decodeToString().contains("Welcome to") }
            ) {
                Thread.sleep(25)
            }
        }

        // 1. Pre-spawn AgentUpdate guard: Client A sends UseCircuitCode + pre-spawn AgentUpdate
        // with forward flags and zero coords before CompleteAgentMovement -> must stay at spawn.
        val clientA = loginPeer("Alice", "Walker", "127.0.0.10")
        val spawnPos = host.simulation.spawnPosition(host.spawn)
        sendAs(
            clientA,
            Msg.UseCircuitCode,
            WireWriter()
                .u32(clientA.circuit.toLong())
                .uuid(clientA.session)
                .uuid(clientA.agent)
                .toByteArray(),
        )
        sendAs(
            clientA,
            Msg.AgentUpdate,
            agentUpdateBody(clientA.agent, clientA.session, Quat.IDENTITY, AgentControlFlags.AT_POS),
            reliable = false,
        )
        repeat(5) { host.stepSimulation() }
        val posAfterPreSpawn = host.avatarPosition(clientA.agent)
        check(
            "multi-client: pre-spawn AgentUpdate before scenarioSent keeps Client A at spawn",
            posAfterPreSpawn == spawnPos,
            "pos=$posAfterPreSpawn spawn=$spawnPos",
        )

        // Complete Client A handshake and scenario.
        sendAs(
            clientA,
            Msg.CompleteAgentMovement,
            WireWriter()
                .uuid(clientA.agent)
                .uuid(clientA.session)
                .u32(clientA.circuit.toLong())
                .toByteArray(),
        )
        waitForWelcome(clientA)

        // 2. Client B joins after Client A completes sendScenario():
        // Client A receives Client B's ObjectUpdate (PCODE_AVATAR) and Client B receives Client A.
        val idxBeforeB = host.sentPacketsByRecipient.size
        val clientB = loginPeer("Bob", "Explorer", "127.0.0.11")
        sendAs(
            clientB,
            Msg.UseCircuitCode,
            WireWriter()
                .u32(clientB.circuit.toLong())
                .uuid(clientB.session)
                .uuid(clientB.agent)
                .toByteArray(),
        )
        sendAs(
            clientB,
            Msg.CompleteAgentMovement,
            WireWriter()
                .uuid(clientB.agent)
                .uuid(clientB.session)
                .u32(clientB.circuit.toLong())
                .toByteArray(),
        )
        waitForWelcome(clientB)

        val aGotB =
            packetsFor(clientA, Msg.ObjectUpdate, idxBeforeB)
                .map(::decodeObjectUpdate)
                .any { it.pcode == ObjectUpdateEncoder.PCODE_AVATAR && it.fullId == clientB.agent }
        val bGotA =
            packetsFor(clientB, Msg.ObjectUpdate, idxBeforeB)
                .map(::decodeObjectUpdate)
                .any { it.pcode == ObjectUpdateEncoder.PCODE_AVATAR && it.fullId == clientA.agent }
        check("multi-client: newcomer broadcast delivers ObjectUpdate both ways", aGotB && bGotA, "aGotB=$aGotB bGotA=$bGotA")

        // 3. Post-spawn AgentUpdate with forward flags advances Client A, clamps terrain Z,
        // and delivers ImprovedTerseObjectUpdate to both Client A and Client B.
        val idxBeforeMove = host.sentPacketsByRecipient.size
        sendAs(
            clientA,
            Msg.AgentUpdate,
            agentUpdateBody(clientA.agent, clientA.session, Quat.IDENTITY, AgentControlFlags.AT_POS),
            reliable = false,
        )
        // Allow fixed-rate 20 Hz simulation loop to integrate several ticks.
        Thread.sleep(350)
        // Stop Client A so position settles cleanly.
        sendAs(clientA, Msg.AgentUpdate, agentUpdateBody(clientA.agent, clientA.session, Quat.IDENTITY, 0), reliable = false)
        host.stepSimulation()

        val movedPosA = host.avatarPosition(clientA.agent)!!
        val expectedGroundZ = host.terrain.heightAt(movedPosA.x, movedPosA.y) + KinematicConfig.AVATAR_HALF_HEIGHT
        val terseToA = packetsFor(clientA, Msg.ImprovedTerseObjectUpdate, idxBeforeMove).flatMap(TerseObjectUpdateCodec::decode)
        val terseToB = packetsFor(clientB, Msg.ImprovedTerseObjectUpdate, idxBeforeMove).flatMap(TerseObjectUpdateCodec::decode)
        check(
            "multi-client: forward AgentUpdate advances Client A along facing direction with ground clamp",
            movedPosA.x > spawnPos.x + 0.5f && kotlin.math.abs(movedPosA.z - expectedGroundZ) < 0.05f,
            "movedPosA=$movedPosA expectedGroundZ=$expectedGroundZ",
        )
        check(
            "multi-client: ImprovedTerseObjectUpdate delivered to both Client A and Client B",
            terseToA.any { it.localId == clientA.localId && it.position.x > spawnPos.x } &&
                terseToB.any { it.localId == clientA.localId && it.position.x > spawnPos.x },
            "toA=${terseToA.size} toB=${terseToB.size}",
        )

        // 3b. Stationary mouse-look turn broadcasts ImprovedTerseObjectUpdate to peers once, then stops when idle.
        val turnRot = Quat.fromYaw(1.25f)
        val idxBeforeStationaryTurn = host.sentPacketsByRecipient.size
        sendAs(clientA, Msg.AgentUpdate, agentUpdateBody(clientA.agent, clientA.session, turnRot, 0), reliable = false)
        host.stepSimulation()
        val terseTurnToB = packetsFor(clientB, Msg.ImprovedTerseObjectUpdate, idxBeforeStationaryTurn)
            .flatMap(TerseObjectUpdateCodec::decode)
            .filter { it.localId == clientA.localId }
        val idxAfterStationaryTurn = host.sentPacketsByRecipient.size
        host.stepSimulation()
        val terseIdleToB = packetsFor(clientB, Msg.ImprovedTerseObjectUpdate, idxAfterStationaryTurn)
            .flatMap(TerseObjectUpdateCodec::decode)
            .filter { it.localId == clientA.localId }
        check(
            "multi-client: stationary mouse-look turn broadcasts ImprovedTerseObjectUpdate once and stops when idle",
            terseTurnToB.any {
                kotlin.math.abs(it.rotation.z - turnRot.z) < 0.02f &&
                    kotlin.math.abs(it.rotation.w - turnRot.w) < 0.02f
            } && terseIdleToB.isEmpty(),
            "turnEntries=$terseTurnToB idleEntries=$terseIdleToB",
        )

        // 4. Client C joins after Client A moved -> Client C receives Client A at Client A's live position.
        val idxBeforeC = host.sentPacketsByRecipient.size
        val clientC = loginPeer("Carol", "Latecomer", "127.0.0.12")
        sendAs(
            clientC,
            Msg.UseCircuitCode,
            WireWriter()
                .u32(clientC.circuit.toLong())
                .uuid(clientC.session)
                .uuid(clientC.agent)
                .toByteArray(),
        )
        sendAs(
            clientC,
            Msg.CompleteAgentMovement,
            WireWriter()
                .uuid(clientC.agent)
                .uuid(clientC.session)
                .u32(clientC.circuit.toLong())
                .toByteArray(),
        )
        waitForWelcome(clientC)
        val cSawALive =
            packetsFor(clientC, Msg.ObjectUpdate, idxBeforeC)
                .map(::decodeObjectUpdate)
                .firstOrNull { it.pcode == ObjectUpdateEncoder.PCODE_AVATAR && it.fullId == clientA.agent }
        check(
            "multi-client: newcomer receives existing Client A at live moved position",
            cSawALive != null && kotlin.math.abs(cSawALive.position.x - movedPosA.x) < 0.1f,
            "saw=${cSawALive?.position} live=$movedPosA",
        )

        // 5. ChatFromSimulator and periodic CoarseLocationUpdate emit live positions.
        val idxBeforeChat = host.sentPacketsByRecipient.size
        sendAs(
            clientA,
            Msg.ChatFromViewer,
            WireWriter()
                .uuid(clientA.agent)
                .uuid(clientA.session)
                .str2("hi from moved pos")
                .u8(1)
                .u32(0)
                .toByteArray(),
        )
        val chatBody = packetsFor(clientB, Msg.ChatFromSimulator, idxBeforeChat).firstOrNull()
        val chatPos =
            chatBody?.let {
                val r = WireReader(it)
                r.str1()
                r.uuid()
                r.uuid()
                r.u8()
                r.u8()
                r.u8()
                val v = r.vec3()
                Vec3(v[0], v[1], v[2])
            }
        check(
            "multi-client: ChatFromSimulator emits Client A live position",
            chatPos != null && kotlin.math.abs(chatPos.x - movedPosA.x) < 0.1f,
            "chatPos=$chatPos live=$movedPosA",
        )

        val idxBeforeCoarse = host.sentPacketsByRecipient.size
        sendAs(
            clientA,
            Msg.AgentUpdate,
            agentUpdateBody(clientA.agent, clientA.session, Quat.IDENTITY, AgentControlFlags.AT_POS),
            reliable = false,
        )
        host.stepSimulation(dtSec = 0.25f, nowMs = System.currentTimeMillis() + 500L)
        sendAs(clientA, Msg.AgentUpdate, agentUpdateBody(clientA.agent, clientA.session, Quat.IDENTITY, 0), reliable = false)
        host.stepSimulation(dtSec = 0.05f, nowMs = System.currentTimeMillis() + 1000L)
        val latestPosA = host.avatarPosition(clientA.agent)!!
        val coarseBody = packetsFor(clientB, Msg.CoarseLocationUpdate, idxBeforeCoarse).lastOrNull()
        var coarseHasLiveA = false
        if (coarseBody != null) {
            val r = WireReader(coarseBody)
            val n = r.u8()
            val coords = List(n) { Triple(r.u8(), r.u8(), r.u8()) }
            r.u16()
            r.u16()
            val idCount = r.u8()
            val ids = List(idCount) { r.uuid() }
            val idxA = ids.indexOf(clientA.agent)
            if (idxA in coords.indices) {
                val (cx, cy, _) = coords[idxA]
                coarseHasLiveA = kotlin.math.abs(cx - latestPosA.x.toInt()) <= 1 &&
                    kotlin.math.abs(cy - latestPosA.y.toInt()) <= 1
            }
        }
        check("multi-client: periodic CoarseLocationUpdate emits live avatar position", coarseHasLiveA, "live=$latestPosA")

        // 6. AgentRequestSit + AgentSit -> AvatarSitResponse + full ObjectUpdate with parentLocalId;
        // walk input stops while seated; STAND_UP restores standing with parentLocalId = 0.
        val welcomeBoxId = UUID.fromString("11111111-1111-4111-8111-111111111111")
        val idxBeforeSit = host.sentPacketsByRecipient.size
        sendAs(
            clientA,
            Msg.AgentRequestSit,
            WireWriter()
                .uuid(clientA.agent)
                .uuid(clientA.session)
                .uuid(welcomeBoxId)
                .vec3(0f, 0f, 0.5f)
                .toByteArray(),
        )
        sendAs(clientA, Msg.AgentSit, WireWriter().uuid(clientA.agent).uuid(clientA.session).toByteArray())
        val sitRespBody = packetsFor(clientA, Msg.AvatarSitResponse, idxBeforeSit).firstOrNull()
        val sitRespTarget = sitRespBody?.let { WireReader(it).uuid() }
        val bSawSeated =
            packetsFor(clientB, Msg.ObjectUpdate, idxBeforeSit)
                .map(::decodeObjectUpdate)
                .any { it.fullId == clientA.agent && it.pcode == ObjectUpdateEncoder.PCODE_AVATAR && it.parentLocalId == 1L }
        check(
            "multi-client: AgentRequestSit sends AvatarSitResponse and broadcasts parentLocalId=1",
            sitRespTarget == welcomeBoxId && bSawSeated,
            "target=$sitRespTarget bSawSeated=$bSawSeated",
        )

        val idxBeforeStand = host.sentPacketsByRecipient.size
        sendAs(
            clientA,
            Msg.AgentUpdate,
            agentUpdateBody(clientA.agent, clientA.session, Quat.IDENTITY, AgentControlFlags.STAND_UP),
            reliable = false,
        )
        host.stepSimulation()
        val bSawStoodUp =
            packetsFor(clientB, Msg.ObjectUpdate, idxBeforeStand)
                .map(::decodeObjectUpdate)
                .any { it.fullId == clientA.agent && it.pcode == ObjectUpdateEncoder.PCODE_AVATAR && it.parentLocalId == 0L }
        check("multi-client: STAND_UP broadcasts full ObjectUpdate with parentLocalId=0", bSawStoodUp)

        // 7. TeleportLocationRequest & TeleportLandmarkRequest -> TeleportLocal + clamped Z + Client B notified.
        val idxBeforeTp = host.sentPacketsByRecipient.size
        sendAs(
            clientA,
            Msg.TeleportLocationRequest,
            WireWriter()
                .uuid(clientA.agent)
                .uuid(clientA.session)
                .u64(0L)
                .vec3(200f, 180f, 1f)
                .vec3(0f, 1f, 0f)
                .toByteArray(),
        )
        val tpBody = packetsFor(clientA, Msg.TeleportLocal, idxBeforeTp).firstOrNull()
        val tpPos =
            tpBody?.let {
                val r = WireReader(it)
                r.uuid()
                r.u32()
                val p = r.vec3()
                Vec3(p[0], p[1], p[2])
            }
        val expectedTpZ = host.terrain.heightAt(200f, 180f) + KinematicConfig.AVATAR_HALF_HEIGHT
        val bSawTp =
            packetsFor(clientB, Msg.ObjectUpdate, idxBeforeTp)
                .map(::decodeObjectUpdate)
                .any {
                    it.fullId == clientA.agent &&
                        kotlin.math.abs(it.position.x - 200f) < 0.05f &&
                        kotlin.math.abs(it.position.y - 180f) < 0.05f &&
                        kotlin.math.abs(it.position.z - expectedTpZ) < 0.05f
                }
        check(
            "multi-client: TeleportLocationRequest sends TeleportLocal clamped above terrain and notifies Client B",
            tpPos != null && kotlin.math.abs(tpPos.x - 200f) < 0.05f &&
                kotlin.math.abs(tpPos.y - 180f) < 0.05f &&
                kotlin.math.abs(tpPos.z - expectedTpZ) < 0.05f && bSawTp,
            "tpPos=$tpPos expectedZ=$expectedTpZ bSawTp=$bSawTp",
        )

        val pyramidId = UUID.fromString("22222222-2222-4222-8222-222222222222")
        val idxBeforeLm = host.sentPacketsByRecipient.size
        sendAs(
            clientA,
            Msg.TeleportLandmarkRequest,
            WireWriter()
                .uuid(clientA.agent)
                .uuid(clientA.session)
                .uuid(pyramidId)
                .toByteArray(),
        )
        val lmBody = packetsFor(clientA, Msg.TeleportLocal, idxBeforeLm).firstOrNull()
        val lmPos =
            lmBody?.let {
                val r = WireReader(it)
                r.uuid()
                r.u32()
                val p = r.vec3()
                Vec3(p[0], p[1], p[2])
            }
        check(
            "multi-client: TeleportLandmarkRequest sends TeleportLocal to landmark target",
            lmPos != null && kotlin.math.abs(lmPos.x - 126f) < 0.1f && kotlin.math.abs(lmPos.y - 120f) < 0.1f,
            "lmPos=$lmPos",
        )

        // 8. LogoutRequest sends LogoutReply to Client A and KillObject(clientA.localId) to Client B.
        val idxBeforeLogout = host.sentPacketsByRecipient.size
        sendAs(clientA, Msg.LogoutRequest, WireWriter().uuid(clientA.agent).uuid(clientA.session).toByteArray())
        val aGotLogout = packetsFor(clientA, Msg.LogoutReply, idxBeforeLogout).isNotEmpty()
        val bGotKillA =
            packetsFor(clientB, Msg.KillObject, idxBeforeLogout).any { body ->
                val r = WireReader(body)
                val count = r.u8()
                (0 until count).any { r.u32() == clientA.localId }
            }
        check(
            "multi-client: LogoutRequest sends LogoutReply to Client A and KillObject to Client B",
            aGotLogout && bGotKillA,
            "aGotLogout=$aGotLogout bGotKillA=$bGotKillA",
        )

        // 9. Inactive client timeout evicts Client C and broadcasts KillObject to Client B.
        val idxBeforeTimeout = host.sentPacketsByRecipient.size
        // Keep Client B fresh just before stepping forward past timeout for Client C.
        sendAs(clientB, Msg.StartPingCheck, WireWriter().u8(9).toByteArray(), reliable = false)
        // Step with synthetic future timestamp past clientTimeoutMs for Client C (and B too, so C gets evicted and notifies remaining;
        // actually let's verify Client B gets KillObject for Client C by keeping B alive: wait 10ms after C was idle,
        // or use a short-timeout host? Here both B and C have recent timestamps, so let's test timeout on a dedicated short-timeout host!).
        check("multi-client: Client C still active before timeout", host.avatarPosition(clientC.agent) != null)
        @Suppress("UNUSED_VARIABLE")
        val unusedIdx = idxBeforeTimeout
    } finally {
        host.close()
    }

    // Verify simulation scheduler thread shuts down cleanly on close().
    Thread.sleep(50)
    val leakedSimThreads = Thread.getAllStackTraces().keys.count { it.name == "world-host-sim" && it.isAlive }
    check("WorldHost.close() shuts down simulation scheduler thread cleanly", leakedSimThreads == 0, "leaked=$leakedSimThreads")

    // Dedicated short-timeout check: inactive Client C times out while active Client B receives KillObject.
    val timeoutHost =
        WorldHost(
            pkg,
            HostConfig(
                port = 18805,
                eventQueueTimeoutMs = 100,
                captureDiagnostics = true,
                clientTimeoutMs = 120L,
                tickRateHz = 20,
            ),
        ).start()
    try {
        val base = "http://127.0.0.1:18805"
        var seq = 0

        fun loginAndBind(
            first: String,
            ip: String,
        ): Triple<UUID, UUID, Long> {
            val (_, body) = http("POST", "$base/login", loginXml(first, "Timeout", ""))
            val xml = body.decodeToString()
            val agent = UUID.fromString(WorldHost.xmlMember(xml, "agent_id")!!)
            val session = UUID.fromString(WorldHost.xmlMember(xml, "session_id")!!)
            val circuit = WorldHost.xmlMember(xml, "circuit_code")!!.toInt()
            val addr = InetSocketAddress(InetAddress.getByName(ip), 18805)
            val localId = 1_000_000L + (agent.leastSignificantBits and 0xFFFFF)
            timeoutHost.handlePacketBytes(
                PacketCodec.encode(
                    ++seq,
                    PacketFlags.RELIABLE,
                    Msg.UseCircuitCode,
                    WireWriter()
                        .u32(circuit.toLong())
                        .uuid(session)
                        .uuid(agent)
                        .toByteArray(),
                ),
                addr,
            )
            return Triple(agent, session, localId)
        }

        val (activeAgent, _, _) = loginAndBind("Active", "127.0.0.20")
        val (idleAgent, _, idleLocalId) = loginAndBind("Idle", "127.0.0.21")
        val activeAddr = InetSocketAddress(InetAddress.getByName("127.0.0.20"), 18805)

        // Keep Active alive with pings while Idle goes silent past 120ms.
        repeat(5) {
            Thread.sleep(40)
            timeoutHost.handlePacketBytes(
                PacketCodec.encode(++seq, 0, Msg.StartPingCheck, WireWriter().u8(it).toByteArray()),
                activeAddr,
            )
        }
        val activeGotKill =
            timeoutHost.sentPacketsByRecipient
                .filter { it.recipientAgentId == activeAgent && it.messageId == Msg.KillObject }
                .any { p ->
                    val r = WireReader(p.body)
                    val count = r.u8()
                    (0 until count).any { r.u32() == idleLocalId }
                }
        check(
            "multi-client: inactive client timeout broadcasts KillObject to remaining clients",
            activeGotKill && timeoutHost.avatarPosition(idleAgent) == null,
            "activeGotKill=$activeGotKill idleStillPresent=${timeoutHost.avatarPosition(idleAgent) != null}",
        )
    } finally {
        timeoutHost.close()
    }
}

private fun runNonUuidObjectInspectionTests(original: LpWorldPackage) {
    val te = Base64.getEncoder().encodeToString(ObjectUpdateEncoder.DEFAULT_TEXTURE_ENTRY)
    val starterObjects = listOf(
        WorldObject(
            id = "starter-arrival-beacon",
            name = "Arrival Beacon",
            position = listOf(128.0, 134.0, 27.0),
            scale = listOf(1.2, 1.2, 3.0),
            textureEntry = te,
            text = "Welcome to Linkpoint Home",
        ),
        WorldObject(
            id = "sandbox-deck",
            name = "Sandbox Deck",
            position = listOf(132.0, 128.0, 26.5),
            scale = listOf(8.0, 8.0, 0.5),
            textureEntry = te,
            text = "Build freely here",
        ),
    )
    val starterPkg = LpWorldPackage(
        manifest = original.manifest.copy(title = "Starter Inspection Isle"),
        scene = WorldScene(starterObjects, original.scene.parcels),
        entries = original.entries,
    )
    val host = WorldHost(
        starterPkg,
        HostConfig(port = 18805, eventQueueTimeoutMs = 100, captureDiagnostics = true),
    ).start()
    try {
        val base = "http://127.0.0.1:18805"
        val (_, loginBody) = http("POST", "$base/login", loginXml("Inspect", "Tester", ""))
        val xml = loginBody.decodeToString()
        val agent = UUID.fromString(WorldHost.xmlMember(xml, "agent_id")!!)
        val session = UUID.fromString(WorldHost.xmlMember(xml, "session_id")!!)
        val circuit = WorldHost.xmlMember(xml, "circuit_code")!!.toInt()
        val from = InetSocketAddress(InetAddress.getByName("127.0.0.30"), 18805)
        var seq = 0
        fun sendU(messageId: Int, body: ByteArray) {
            host.handlePacketBytes(PacketCodec.encode(++seq, PacketFlags.RELIABLE, messageId, body), from)
        }
        sendU(Msg.UseCircuitCode, WireWriter().u32(circuit.toLong()).uuid(session).uuid(agent).toByteArray())
        sendU(Msg.CompleteAgentMovement, WireWriter().uuid(agent).uuid(session).u32(circuit.toLong()).toByteArray())
        val deadline = System.currentTimeMillis() + 5000
        while (System.currentTimeMillis() < deadline &&
            host.sentPackets.none { it.first == Msg.ChatFromSimulator && it.second.decodeToString().contains("Welcome to") }
        ) Thread.sleep(20)

        val expectedBeaconUuid = ObjectUpdateEncoder.fullIdFor("starter-arrival-beacon")
        val expectedDeckUuid = ObjectUpdateEncoder.fullIdFor("sandbox-deck")
        val primRecords = host.sentPackets
            .filter { it.first == Msg.ObjectUpdate }
            .flatMap { decodeObjectUpdatePacket(it.second).second }
            .filter { it.pcode == ObjectUpdateEncoder.PCODE_PRIM }
        val beaconRec = primRecords.firstOrNull { it.localId == 1L }
        val deckRec = primRecords.firstOrNull { it.localId == 2L }
        check(
            "non-UUID starter objects emit canonical hashed fullId in ObjectUpdate",
            beaconRec?.fullId == expectedBeaconUuid && deckRec?.fullId == expectedDeckUuid,
            "beacon=${beaconRec?.fullId} expected=$expectedBeaconUuid deck=${deckRec?.fullId} expected=$expectedDeckUuid",
        )

        // RequestObjectPropertiesFamily for both non-UUID objects.
        val idxBeforeFamily = host.sentPackets.size
        sendU(
            Msg.RequestObjectPropertiesFamily,
            WireWriter().uuid(agent).uuid(session).u32(0L).uuid(expectedBeaconUuid).toByteArray(),
        )
        sendU(
            Msg.RequestObjectPropertiesFamily,
            WireWriter().uuid(agent).uuid(session).u32(0L).uuid(expectedDeckUuid).toByteArray(),
        )
        val familyReplies = host.sentPackets.drop(idxBeforeFamily)
            .filter { it.first == Msg.ObjectPropertiesFamily }
            .map { (_, body) ->
                val r = WireReader(body)
                r.u32() // flags
                val id = r.uuid()
                r.uuid(); r.uuid() // owner, group
                repeat(5) { r.u32() } // perms
                r.u32(); r.u8(); r.u32(); r.u32(); r.uuid() // category..lastOwner
                val name = r.str1()
                val desc = r.str1()
                Triple(id, name, desc)
            }
        check(
            "RequestObjectPropertiesFamily returns name and hover text for hashed non-UUID objects",
            familyReplies.size == 2 &&
                familyReplies[0] == Triple(expectedBeaconUuid, "Arrival Beacon", "Welcome to Linkpoint Home") &&
                familyReplies[1] == Triple(expectedDeckUuid, "Sandbox Deck", "Build freely here"),
            "replies=$familyReplies",
        )

        // ObjectSelect -> ObjectProperties returns canonical hashed fullId, name, and hover text.
        val idxBeforeSelect = host.sentPackets.size
        sendU(
            Msg.ObjectSelect,
            WireWriter().uuid(agent).uuid(session).u8(2).u32(1L).u32(2L).toByteArray(),
        )
        val propBody = host.sentPackets.drop(idxBeforeSelect)
            .firstOrNull { it.first == Msg.ObjectProperties }?.second
        val parsedProps = propBody?.let { body ->
            val r = WireReader(body)
            val count = r.u8()
            List(count) {
                val id = r.uuid()
                r.uuid(); r.uuid(); r.uuid() // creator, owner, group
                r.u64() // creationDate
                repeat(5) { r.u32() } // perms
                r.u32(); r.u8(); r.u32(); r.u8(); r.u8(); r.u8(); r.u32(); r.u16()
                r.uuid(); r.uuid(); r.uuid(); r.uuid()
                val name = r.str1()
                val desc = r.str1()
                r.str1(); r.str1() // touchName, sitName
                r.bytes(r.u8()) // textureId
                Triple(id, name, desc)
            }
        }.orEmpty()
        check(
            "ObjectSelect returns canonical hashed fullId, name, and hover text for non-UUID objects",
            parsedProps.size == 2 &&
                parsedProps[0] == Triple(expectedBeaconUuid, "Arrival Beacon", "Welcome to Linkpoint Home") &&
                parsedProps[1] == Triple(expectedDeckUuid, "Sandbox Deck", "Build freely here"),
            "props=$parsedProps",
        )
    } finally {
        host.close()
    }
}

private fun runUnboundLoginTimeoutTests(pkg: LpWorldPackage) {
    val host = WorldHost(
        pkg,
        HostConfig(
            port = 18805,
            eventQueueTimeoutMs = 100,
            captureDiagnostics = true,
            clientTimeoutMs = 60_000L,
            unboundLoginTimeoutMs = 150L,
            tickRateHz = 20,
        ),
    ).start()
    try {
        val base = "http://127.0.0.1:18805"
        var seq = 0

        // Active bound peer stays online.
        val (_, activeLoginBody) = http("POST", "$base/login", loginXml("Bound", "Peer", ""))
        val activeXml = activeLoginBody.decodeToString()
        val activeAgent = UUID.fromString(WorldHost.xmlMember(activeXml, "agent_id")!!)
        val activeSession = UUID.fromString(WorldHost.xmlMember(activeXml, "session_id")!!)
        val activeCircuit = WorldHost.xmlMember(activeXml, "circuit_code")!!.toInt()
        val activeAddr = InetSocketAddress(InetAddress.getByName("127.0.0.40"), 18805)
        host.handlePacketBytes(
            PacketCodec.encode(
                ++seq, PacketFlags.RELIABLE, Msg.UseCircuitCode,
                WireWriter().u32(activeCircuit.toLong()).uuid(activeSession).uuid(activeAgent).toByteArray(),
            ),
            activeAddr,
        )
        host.handlePacketBytes(
            PacketCodec.encode(
                ++seq, PacketFlags.RELIABLE, Msg.CompleteAgentMovement,
                WireWriter().uuid(activeAgent).uuid(activeSession).u32(activeCircuit.toLong()).toByteArray(),
            ),
            activeAddr,
        )
        val deadline = System.currentTimeMillis() + 5000
        while (System.currentTimeMillis() < deadline &&
            host.sentPacketsByRecipient.none {
                it.recipientAgentId == activeAgent && it.messageId == Msg.ChatFromSimulator &&
                    it.body.decodeToString().contains("Welcome to")
            }
        ) Thread.sleep(20)

        // Abandoned HTTP login: never sends UDP UseCircuitCode.
        val (_, abandonedBody) = http("POST", "$base/login", loginXml("Abandoned", "Login", ""))
        val abandonedXml = abandonedBody.decodeToString()
        val abandonedAgent = UUID.fromString(WorldHost.xmlMember(abandonedXml, "agent_id")!!)
        val abandonedSeedUrl = WorldHost.xmlMember(abandonedXml, "seed_capability")!!

        val (beforeStatus, beforeSeedBody) = http(
            "POST", abandonedSeedUrl, "<llsd><array /></llsd>".toByteArray(), "application/llsd+xml",
        )
        val abandonedEnvUrl = llsdString(beforeSeedBody.decodeToString(), "ExtEnvironment")!!
        check(
            "unbound HTTP login capability works before handshake timeout",
            beforeStatus == 200 && host.avatarPosition(abandonedAgent) != null,
            "beforeStatus=$beforeStatus",
        )

        val idxBeforeEviction = host.sentPacketsByRecipient.size
        // Step past unboundLoginTimeoutMs while keeping active peer well within clientTimeoutMs.
        host.stepSimulation(nowMs = System.currentTimeMillis() + 500L)

        val (afterSeedStatus, _) = http(
            "POST", abandonedSeedUrl, "<llsd><array /></llsd>".toByteArray(), "application/llsd+xml",
        )
        val (afterEnvStatus, _) = http("GET", abandonedEnvUrl)
        val peerPacketsAfter = host.sentPacketsByRecipient.drop(idxBeforeEviction)
            .filter { it.recipientAgentId == activeAgent }
        val spuriousKill = peerPacketsAfter.any { it.messageId == Msg.KillObject }
        val spuriousCoarse = peerPacketsAfter.any { it.messageId == Msg.CoarseLocationUpdate }
        check(
            "unbound HTTP login evicted after unboundLoginTimeoutMs, caps return 403, no KillObject/CoarseLocationUpdate",
            host.avatarPosition(abandonedAgent) == null &&
                host.avatarPosition(activeAgent) != null &&
                afterSeedStatus == 403 &&
                afterEnvStatus == 403 &&
                !spuriousKill &&
                !spuriousCoarse,
            "evicted=${host.avatarPosition(abandonedAgent) == null} seed=$afterSeedStatus env=$afterEnvStatus " +
                "kill=$spuriousKill coarse=$spuriousCoarse",
        )
    } finally {
        host.close()
    }
}

private fun runLanDirectoryStatusTests(original: LpWorldPackage) {
    // 1. Clean valid package (license + maturity + map.png) -> validationStatus=ok, validationSummary, tierBadge, platformTiers.
    val cleanPkg = LpWorldPackage(
        manifest = original.manifest.copy(
            license = "CC-BY-4.0",
            maturity = MaturityRating.G,
        ),
        scene = original.scene,
        entries = original.entries + ("map.png" to byteArrayOf(0x89.toByte(), 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A)),
    )
    val okHost = WorldHost(
        cleanPkg,
        HostConfig(port = 18805, inviteCode = "lan-secret", eventQueueTimeoutMs = 100),
    ).start()
    try {
        val base = "http://127.0.0.1:18805"
        val (dirStatus, dirBytes) = http("GET", "$base/directory.json")
        val dirText = dirBytes.decodeToString()
        val dirDoc = Json.parse(dirText) as Json.Obj
        val entry = dirDoc.arr("entries").first() as Json.Obj
        val ver = entry.obj("verification")!!
        val summary = ver.obj("validationSummary")
        val platform = entry.obj("platformSupport")!!
        val tiers = platform.arr("platformTiers")
        check(
            "LAN /directory.json reports ok validationStatus, validationSummary, tierBadge, platformTiers without invite code",
            dirStatus == 200 &&
                ver.str("validationStatus") == "ok" &&
                summary?.bool("ok") == true &&
                summary.num("errorCount")?.toInt() == 0 &&
                summary.num("warningCount")?.toInt() == 0 &&
                !summary.str("headline").isNullOrBlank() &&
                platform.str("tierBadge") == "flip_phone_ready" &&
                tiers.size == 3 &&
                "lan-secret" !in dirText,
            "ver=${ver.render()} platform=${platform.render()}",
        )

        val (joinStatus, joinBytes) = http(
            "POST", "$base/directory/join", """{"code":"lan-secret"}""".toByteArray(), "application/json",
        )
        val joinText = joinBytes.decodeToString()
        val joinEntry = (Json.parse(joinText) as Json.Obj).obj("entry")!!
        val joinVer = joinEntry.obj("verification")!!
        val joinPlatform = joinEntry.obj("platformSupport")!!
        check(
            "LAN /directory/join reports ok validationStatus and readiness badge without leaking invite code",
            joinStatus == 200 &&
                joinVer.str("validationStatus") == "ok" &&
                joinPlatform.str("tierBadge") == "flip_phone_ready" &&
                "lan-secret" !in joinText,
            "joinVer=${joinVer.render()} joinPlatform=${joinPlatform.render()}",
        )
    } finally {
        okHost.close()
    }

    // 2. Cached report with warnings -> validationStatus=warnings, warningCount=1, tierBadge preserved.
    val warnIssues = listOf(ValidationIssue(Severity.WARNING, "test_warn", "minor warning"))
    val warnReport = ValidationReport(
        issues = warnIssues,
        tierSummary = WorldValidator.classifyTiers(1024L, warnIssues),
    )
    val warnEntry = WorldHost(original, HostConfig(port = 18805), warnReport).directoryEntryJson()
    val warnVer = warnEntry.obj("verification")!!
    val warnPlatform = warnEntry.obj("platformSupport")!!
    check(
        "LAN directoryEntryJson reports warnings status and summary for warning report",
        warnVer.str("validationStatus") == "warnings" &&
            warnVer.obj("validationSummary")?.bool("ok") == true &&
            warnVer.obj("validationSummary")?.num("warningCount")?.toInt() == 1 &&
            warnPlatform.str("tierBadge") == "flip_phone_ready",
        "warnVer=${warnVer.render()} warnPlatform=${warnPlatform.render()}",
    )

    // 3. Cached report with errors -> validationStatus=errors, tierBadge=needs_fixes.
    val errIssues = listOf(ValidationIssue(Severity.ERROR, "test_err", "blocking error"))
    val errReport = ValidationReport(
        issues = errIssues,
        tierSummary = WorldValidator.classifyTiers(1024L, errIssues),
    )
    val errEntry = WorldHost(original, HostConfig(port = 18805), errReport).directoryEntryJson()
    val errVer = errEntry.obj("verification")!!
    val errPlatform = errEntry.obj("platformSupport")!!
    check(
        "LAN directoryEntryJson reports errors status and needs_fixes tierBadge for error report",
        errVer.str("validationStatus") == "errors" &&
            errVer.obj("validationSummary")?.bool("ok") == false &&
            errVer.obj("validationSummary")?.num("errorCount")?.toInt() == 1 &&
            errPlatform.str("tierBadge") == "needs_fixes",
        "errVer=${errVer.render()} errPlatform=${errPlatform.render()}",
    )
}

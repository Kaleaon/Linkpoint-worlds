package app.linkpoint.worlds.host

import app.linkpoint.worlds.format.Author
import app.linkpoint.worlds.format.ClassicSpec
import app.linkpoint.worlds.format.LpWorldPackage
import app.linkpoint.worlds.format.OarImporter
import app.linkpoint.worlds.format.Parcel
import app.linkpoint.worlds.format.Spawn
import app.linkpoint.worlds.format.WorldKind
import app.linkpoint.worlds.format.WorldManifest
import app.linkpoint.worlds.format.WorldObject
import app.linkpoint.worlds.format.WorldScene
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

private fun check(name: String, cond: Boolean, detail: String = "") {
    if (cond) { passed++; println("[ok] $name") }
    else { failed++; println("[FAIL] $name $detail") }
}

private fun height(x: Float, y: Float): Float = 26f + 6f * sin(x / 37f) * cos(y / 29f)

private fun syntheticPackage(): LpWorldPackage {
    val texId = "c0c0c0c0-0000-4000-8000-000000000001"
    val meshId = "d0d0d0d0-0000-4000-8000-000000000001"
    val soundId = "e0e0e0e0-0000-4000-8000-000000000001"
    val te = Base64.getEncoder().encodeToString(ObjectUpdateEncoder.DEFAULT_TEXTURE_ENTRY)
    val objects = listOf(
        WorldObject(
            id = "11111111-1111-4111-8111-111111111111", name = "Welcome Box",
            position = listOf(134.0, 126.0, 28.0), scale = listOf(2.0, 2.0, 2.0),
            textureEntry = te, text = "Welcome", assetRefs = listOf(texId),
        ),
        WorldObject(
            id = "22222222-2222-4222-8222-222222222222", name = "Pyramid",
            position = listOf(126.0, 120.0, 28.0), scale = listOf(3.0, 3.0, 3.0),
            profileCurve = 0, sculptTexture = meshId, sculptType = 5,
            textureEntry = te, assetRefs = listOf(meshId),
        ),
        WorldObject(
            id = "33333333-3333-4333-8333-333333333333", name = "Linkset Root",
            position = listOf(142.0, 128.0, 28.0), scale = listOf(2.0, 2.0, 1.0),
            textureEntry = te, soundId = soundId, assetRefs = listOf(soundId),
        ),
        WorldObject(
            id = "44444444-4444-4444-8444-444444444444", name = "Linkset Child",
            position = listOf(0.0, 0.0, 1.5), scale = listOf(1.0, 1.0, 2.0),
            linkNum = 2, parentId = "33333333-3333-4333-8333-333333333333",
            profileCurve = 0, textureEntry = te,
        ),
    )
    val heightmap = OarImporter.heightmapBytes(FloatArray(256 * 256) { i -> height((i % 256).toFloat(), (i / 256).toFloat()) })
    return LpWorldPackage(
        manifest = WorldManifest(
            id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            kind = WorldKind.CLASSIC,
            title = "Host Test Isle",
            description = "synthetic A3 test world",
            author = Author("Kaleaon", ""),
            spawn = Spawn(listOf(128.0, 128.0, 30.0), listOf(129.0, 128.0, 30.0)),
            classic = ClassicSpec(regionSize = listOf(256, 256), waterHeight = 20.0),
        ),
        scene = WorldScene(objects, listOf(Parcel("p1", "Whole region", "test parcel"))),
        entries = mapOf(
            "terrain/heightmap.r32" to heightmap,
            "assets/$texId" to byteArrayOf(1, 2, 3, 4),
            "assets/$meshId" to byteArrayOf(5, 6, 7, 8),
            "assets/$soundId" to byteArrayOf(9, 10, 11, 12),
        ),
    )
}

private data class HttpResponse(val status: Int, val contentType: String?, val body: ByteArray)

private fun httpResponse(
    method: String, url: String, body: ByteArray? = null, type: String = "text/xml",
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
    method: String, url: String, body: ByteArray? = null, type: String = "text/xml",
): Pair<Int, ByteArray> {
    val res = httpResponse(method, url, body, type)
    return res.status to res.body
}

private data class DecodedObjectUpdate(
    val localId: Long,
    val fullId: UUID,
    val pcode: Int,
    val parentLocalId: Long,
    val text: String,
)

private fun decodeObjectUpdatePacket(body: ByteArray): Pair<Int, List<DecodedObjectUpdate>> {
    val r = WireReader(body)
    r.bytes(8) // RegionHandle
    r.u16() // TimeDilation
    val count = r.u8()
    val records = ArrayList<DecodedObjectUpdate>(count)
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
        r.u8(); r.u8(); r.u16(); r.u16(); r.u8(); r.u8() // path/profile curves + begin/end/scale
        r.bytes(9) // shear..skew
        r.u16(); r.u16(); r.u16() // profile begin/end/hollow
        r.bytes(r.u16()) // TextureEntry
        r.bytes(r.u8()) // TextureAnim
        r.bytes(r.u16()) // NameValue
        r.bytes(r.u16()) // Data
        val text = r.str1()
        r.bytes(4) // TextColor
        r.str1() // MediaURL
        r.bytes(r.u8()) // PSBlock
        r.bytes(r.u8()) // ExtraParams
        r.uuid(); r.uuid(); r.bytes(4); r.u8(); r.bytes(4); r.u8(); r.bytes(12); r.bytes(12) // sound..jointAxis
        records += DecodedObjectUpdate(localId, fullId, pcode, parentLocalId, text)
    }
    require(r.remaining == 0) { "Trailing ${r.remaining} bytes in ObjectUpdate packet" }
    return count to records
}

private fun loginXml(first: String, last: String, passwd: String): ByteArray =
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
    check(".oar loss reports are explicit",
        exportLoss.entries.isNotEmpty() && imported.loss.render().startsWith("loss report"),
        exportLoss.render())
    val pkg = imported.pkg
    check("imported package validates", pkg.validate().ok, pkg.validate().render())

    val config = HostConfig(port = 18805, inviteCode = "open-sesame", eventQueueTimeoutMs = 300)
    val host = WorldHost(pkg, config).start()
    try {
        check("host binds fixed port 18805 (http+udp)", host.httpPort == 18805 && host.udpPort == 18805,
            "http=${host.httpPort} udp=${host.udpPort}")
        val base = "http://127.0.0.1:18805"

        // get_grid_info parses with the fields the viewer reads.
        val (giStatus, giBody) = http("GET", "$base/get_grid_info")
        val gi = giBody.decodeToString()
        check("get_grid_info 200 + gridinfo fields",
            giStatus == 200 && gi.contains("<gridinfo>") && gi.contains("<login>$base/login</login>") &&
                gi.contains("Host Test Isle"), gi.take(200))

        // Welcome page at / and /welcome: valid semantic HTML5, UTF-8 header, lang, viewport, main landmark.
        for (path in listOf("/", "/welcome")) {
            val res = httpResponse("GET", "$base$path")
            val html = res.body.toString(Charsets.UTF_8)
            check("welcome page $path 200 + semantic HTML5 + UTF-8",
                res.status == 200 &&
                    res.contentType == "text/html; charset=utf-8" &&
                    html.startsWith("<!doctype html><html lang=\"en\"><head>") &&
                    html.contains("<meta charset=\"utf-8\">") &&
                    html.contains("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">") &&
                    html.contains("<title>Host Test Isle</title>") &&
                    html.contains("<main>") &&
                    html.contains("<h1>Host Test Isle</h1>") &&
                    html.contains("</main></body></html>"),
                "status=${res.status} type=${res.contentType} html=${html.take(300)}")
        }

        // Invite auth: wrong code refused, MD5 form (what viewers send) accepted.
        val (_, badBody) = http("POST", "$base/login", loginXml("Joe", "Tester", "\$1\$" + WorldHost.md5Hex("wrong")))
        check("login with wrong invite refused", badBody.decodeToString().contains("<string>false</string>"))
        val (loginStatus, loginBody) = http(
            "POST", "$base/login",
            loginXml("Joe", "Tester", "\$1\$" + WorldHost.md5Hex("open-sesame")),
        )
        val login = loginBody.decodeToString()
        val agentId = WorldHost.xmlMember(login, "agent_id")
        val sessionId = WorldHost.xmlMember(login, "session_id")
        val circuit = WorldHost.xmlMember(login, "circuit_code")?.toIntOrNull()
        check("login with invite (viewer MD5 form) succeeds",
            loginStatus == 200 && login.contains("<string>true</string>") &&
                agentId != null && sessionId != null && circuit != null &&
                WorldHost.xmlMember(login, "sim_port") == "18805" &&
                WorldHost.xmlMember(login, "seed_capability") == "$base/seed",
            login.take(300))

        // Seed caps + asset serving + event queue first poll.
        val (_, seedBody) = http("POST", "$base/seed", "<llsd><array /></llsd>".toByteArray(), "application/llsd+xml")
        val seed = seedBody.decodeToString()
        check("seed capability lists caps",
            listOf("EventQueueGet", "GetTexture", "GetMesh2", "ViewerAsset", "ExtEnvironment")
                .all { seed.contains(it) }, seed.take(200))
        val texId = "c0c0c0c0-0000-4000-8000-000000000001"
        val (texStatus, texBody) = http("GET", "$base/tex?texture_id=$texId")
        check("GetTexture serves package asset", texStatus == 200 && texBody.contentEquals(byteArrayOf(1, 2, 3, 4)))
        val (missingStatus, _) = http("GET", "$base/tex?texture_id=${UUID(0, 0)}")
        check("GetTexture unknown asset 404s", missingStatus == 404)
        val (_, eqBody) = http("POST", "$base/eq", "<llsd><map /></llsd>".toByteArray(), "application/llsd+xml")
        check("event queue first poll carries ParcelProperties",
            eqBody.decodeToString().contains("ParcelProperties"))

        // UDP circuit, viewer-style. Driven in-process through
        // handlePacketBytes + sentPackets capture: UDP loopback egress is
        // blocked on this VM (EPERM even to OpenSim's 9000), so socket
        // transport itself is gap-listed; packet logic is fully exercised.
        val agent = UUID.fromString(agentId)
        val session = UUID.fromString(sessionId)
        val from = InetSocketAddress(InetAddress.getByName("127.0.0.2"), 18805)
        var seq = 0
        fun sendUdp(messageId: Int, body: ByteArray, reliable: Boolean = true) {
            val bytes = PacketCodec.encode(++seq, if (reliable) PacketFlags.RELIABLE else 0, messageId, body)
            host.handlePacketBytes(bytes, from)
        }
        fun sentIds() = host.sentPackets.map { it.first }
        fun sentBodies(id: Int) = host.sentPackets.filter { it.first == id }.map { it.second }
        sendUdp(Msg.UseCircuitCode, WireWriter().u32(circuit!!.toLong()).uuid(session).uuid(agent).toByteArray())
        sendUdp(
            Msg.CompleteAgentMovement,
            WireWriter().uuid(agent).uuid(session).u32(circuit.toLong()).toByteArray(),
        )
        // Bogus-coordinate AgentUpdate before spawn completes (blueprint quirk):
        // host must still stream the whole world.
        sendUdp(
            Msg.AgentUpdate,
            WireWriter().uuid(agent).uuid(session).bytes(ByteArray(24)).u8(0)
                .vec3(0f, 0f, 0f).vec3(1f, 0f, 0f).vec3(0f, 1f, 0f).vec3(0f, 0f, 1f)
                .bytes(ByteArray(4)).u32(0).u8(0).toByteArray(),
            reliable = false,
        )
        // Scenario streams on a thread; wait for the welcome chat.
        val deadline = System.currentTimeMillis() + 15000
        while (System.currentTimeMillis() < deadline &&
            sentBodies(Msg.ChatFromSimulator).none { it.decodeToString().contains("Welcome to") }
        ) Thread.sleep(50)
        val ids = sentIds()
        check("AgentMovementComplete sent", Msg.AgentMovementComplete in ids, "$ids")
        check("RegionHandshake sent", Msg.RegionHandshake in ids)
        val handshake = sentBodies(Msg.RegionHandshake).firstOrNull()
        if (handshake != null) {
            val r = WireReader(handshake)
            r.u32(); r.u8()
            val name = r.str1()
            check("handshake names the world", name == "Host Test Isle", name)
        }
        val patches = sentBodies(Msg.LayerData).flatMap { body ->
            val r = WireReader(body)
            val type = r.u8()
            if (type == TerrainCodec.LAYER_LAND) TerrainCodec.decodeLayer(r.bytes(r.remaining).let {
                val len = (it[0].toInt() and 0xFF) or ((it[1].toInt() and 0xFF) shl 8)
                it.copyOfRange(2, 2 + len)
            }) else emptyList()
        }
        check("LayerData streams all 256 terrain patches", patches.size == 256, "patches=${patches.size}")
        val centerPatch = patches.firstOrNull { it.x == 8 && it.y == 8 }
        val expected = height(128f, 128f)
        val got = centerPatch?.heights?.get(0) ?: Float.NaN
        check("terrain heights survive DCT round-trip", kotlin.math.abs(got - expected) < 1.5f,
            "expected~$expected got $got")
        val objectUpdates = sentBodies(Msg.ObjectUpdate)
        val decodedPackets = objectUpdates.map { decodeObjectUpdatePacket(it) }
        val totalObjects = decodedPackets.sumOf { it.first }
        val decodedRecords = decodedPackets.flatMap { it.second }
        check("ObjectUpdate for every scene object + avatar",
            totalObjects == pkg.scene.objects.size + 1 &&
                decodedRecords.size == pkg.scene.objects.size + 1 &&
                objectUpdates.size < pkg.scene.objects.size + 1,
            "packets=${objectUpdates.size} totalCount=$totalObjects expected=${pkg.scene.objects.size + 1}")
        val firstPacket = decodedPackets.firstOrNull()
        val firstRecord = firstPacket?.second?.firstOrNull()
        if (firstPacket != null && firstRecord != null) {
            check("ObjectUpdate shape decodes (count/localId/fullId/pcode)",
                firstPacket.first == pkg.scene.objects.size &&
                    firstRecord.localId >= 1 &&
                    firstRecord.pcode == ObjectUpdateEncoder.PCODE_PRIM &&
                    decodedRecords.any { it.pcode == ObjectUpdateEncoder.PCODE_AVATAR },
                "count=${firstPacket.first} local=${firstRecord.localId} pcode=${firstRecord.pcode} id=${firstRecord.fullId}")
        }
        check("welcome chat sent",
            sentBodies(Msg.ChatFromSimulator).any { it.decodeToString().contains("Welcome to") })
        check("host recorded circuit packets", Msg.UseCircuitCode in host.packetsReceived &&
            Msg.CompleteAgentMovement in host.packetsReceived)

        // Chat echo + UDP credential/binding security regression checks + logout.
        val attacker = InetSocketAddress(InetAddress.getByName("127.0.0.3"), 19999)
        val derivedAgentId = UUID.nameUUIDFromBytes("linkpoint-worlds-agent:Joe Tester".toByteArray())
        val bogusSessionId = UUID(0L, 0L)
        fun sendFrom(addr: InetSocketAddress, messageId: Int, body: ByteArray, reliable: Boolean = true) {
            val bytes = PacketCodec.encode(++seq, if (reliable) PacketFlags.RELIABLE else 0, messageId, body)
            host.handlePacketBytes(bytes, addr)
        }

        val sentBeforeAttack = host.sentPackets.size
        // Unauthenticated peer attempting spoofed ChatFromViewer with victim's deterministic agentId.
        sendFrom(
            attacker, Msg.ChatFromViewer,
            WireWriter().uuid(derivedAgentId).uuid(bogusSessionId).str2("canary-hijack").u8(1).u32(0).toByteArray(),
        )
        // Unauthenticated peer attempting CompleteAgentMovement with victim agentId and wrong session/circuit.
        sendFrom(
            attacker, Msg.CompleteAgentMovement,
            WireWriter().uuid(derivedAgentId).uuid(bogusSessionId).u32(999999L).toByteArray(),
        )
        // Unauthenticated peer attempting UseCircuitCode with victim circuitCode and wrong session.
        sendFrom(
            attacker, Msg.UseCircuitCode,
            WireWriter().u32(circuit.toLong()).uuid(bogusSessionId).uuid(derivedAgentId).toByteArray(),
        )
        // Unauthenticated peer attempting UseCircuitCode with valid creds from a different address (rebind hijack).
        sendFrom(
            attacker, Msg.UseCircuitCode,
            WireWriter().u32(circuit.toLong()).uuid(session).uuid(agent).toByteArray(),
        )
        // Unauthenticated peer attempting LogoutRequest with victim agentId and wrong session.
        sendFrom(
            attacker, Msg.LogoutRequest,
            WireWriter().uuid(derivedAgentId).uuid(bogusSessionId).toByteArray(),
        )
        // Unauthenticated peer sending non-AgentData message from unbound address.
        sendFrom(attacker, Msg.StartPingCheck, WireWriter().u8(7).toByteArray(), reliable = false)
        // Truncated handshake packets must return cleanly without throwing or binding.
        sendFrom(attacker, Msg.UseCircuitCode, WireWriter().u32(circuit.toLong()).toByteArray())
        sendFrom(attacker, Msg.CompleteAgentMovement, WireWriter().uuid(derivedAgentId).toByteArray())

        check("unauthenticated UDP spoof/hijack packets rejected",
            !host.chatReceived.contains("canary-hijack") &&
                sentBodies(Msg.ChatFromSimulator).none { it.decodeToString().contains("canary-hijack") } &&
                Msg.LogoutReply !in sentIds() &&
                host.sentPackets.size == sentBeforeAttack,
            "chat=${host.chatReceived} sentDelta=${host.sentPackets.size - sentBeforeAttack}")

        // Bound victim with mismatched sessionId in AgentData-headed messages is rejected.
        val sentBeforeBadSession = host.sentPackets.size
        sendUdp(
            Msg.ChatFromViewer,
            WireWriter().uuid(agent).uuid(bogusSessionId).str2("bad-session-chat").u8(1).u32(0).toByteArray(),
            reliable = false,
        )
        sendUdp(
            Msg.LogoutRequest,
            WireWriter().uuid(agent).uuid(bogusSessionId).toByteArray(),
            reliable = false,
        )
        check("bound client with wrong sessionId rejected",
            !host.chatReceived.contains("bad-session-chat") &&
                Msg.LogoutReply !in sentIds() &&
                host.sentPackets.size == sentBeforeBadSession,
            "sentDelta=${host.sentPackets.size - sentBeforeBadSession}")

        // Non-AgentData message from bound victim still works.
        sendUdp(Msg.StartPingCheck, WireWriter().u8(42).toByteArray(), reliable = false)
        check("bound client non-AgentData message (StartPingCheck) succeeds",
            Msg.CompletePingCheck in sentIds())

        // Victim session remains intact after attack attempts: legitimate chat & logout succeed.
        sendUdp(
            Msg.ChatFromViewer,
            WireWriter().uuid(agent).uuid(session).str2("hello world").u8(1).u32(0).toByteArray(),
        )
        check("chat echoes to the region",
            host.chatReceived.contains("hello world") &&
                sentBodies(Msg.ChatFromSimulator).any { it.decodeToString().contains("hello world") })
        sendUdp(Msg.LogoutRequest, WireWriter().uuid(agent).uuid(session).toByteArray())
        check("logout reply sent", Msg.LogoutReply in sentIds())

        // Re-login with same display name invalidates stale circuitCode.
        val (_, relogin1Body) = http(
            "POST", "$base/login",
            loginXml("Alice", "Resident", "\$1\$" + WorldHost.md5Hex("open-sesame")),
        )
        val relogin1 = relogin1Body.decodeToString()
        val aliceAgent = UUID.fromString(WorldHost.xmlMember(relogin1, "agent_id"))
        val aliceSession1 = UUID.fromString(WorldHost.xmlMember(relogin1, "session_id"))
        val aliceCircuit1 = WorldHost.xmlMember(relogin1, "circuit_code")!!.toInt()

        val (_, relogin2Body) = http(
            "POST", "$base/login",
            loginXml("Alice", "Resident", "\$1\$" + WorldHost.md5Hex("open-sesame")),
        )
        val relogin2 = relogin2Body.decodeToString()
        val aliceSession2 = UUID.fromString(WorldHost.xmlMember(relogin2, "session_id"))
        val aliceCircuit2 = WorldHost.xmlMember(relogin2, "circuit_code")!!.toInt()

        val aliceAddr1 = InetSocketAddress(InetAddress.getByName("127.0.0.4"), 18805)
        val aliceAddr2 = InetSocketAddress(InetAddress.getByName("127.0.0.5"), 18805)
        val sentBeforeStale = host.sentPackets.size
        sendFrom(
            aliceAddr1, Msg.UseCircuitCode,
            WireWriter().u32(aliceCircuit1.toLong()).uuid(aliceSession1).uuid(aliceAgent).toByteArray(),
        )
        check("stale circuitCode rejected after re-login",
            host.sentPackets.size == sentBeforeStale,
            "sentDelta=${host.sentPackets.size - sentBeforeStale}")
        sendFrom(
            aliceAddr2, Msg.UseCircuitCode,
            WireWriter().u32(aliceCircuit2.toLong()).uuid(aliceSession2).uuid(aliceAgent).toByteArray(),
        )
        check("new circuitCode accepted after re-login",
            host.sentPackets.size > sentBeforeStale && host.sentPackets.last().first == Msg.PacketAck)
    } finally {
        host.close()
    }

    // Open local mode: any name, password ignored, clearly labeled.
    // Also verify welcome page edge cases: blank description omits empty <p></p>,
    // HTML special characters are escaped, and UTF-8 non-ASCII characters round-trip.
    val edgePkg = LpWorldPackage(
        manifest = pkg.manifest.copy(
            title = "Café & <Isle>",
            description = "   ",
        ),
        scene = pkg.scene,
        entries = pkg.entries,
    )
    val open = WorldHost(edgePkg, HostConfig(port = 18805, eventQueueTimeoutMs = 100)).start()
    try {
        val (_, body) = http("POST", "http://127.0.0.1:18805/login", loginXml("Anyone", "Resident", "whatever"))
        check("open local mode login succeeds + labeled",
            body.decodeToString().contains("<string>true</string>") &&
                body.decodeToString().contains("open local mode"))

        val edgeWelcome = httpResponse("GET", "http://127.0.0.1:18805/welcome")
        val edgeHtml = edgeWelcome.body.toString(Charsets.UTF_8)
        check("welcome page omits blank description + escapes HTML + UTF-8",
            edgeWelcome.status == 200 &&
                edgeWelcome.contentType == "text/html; charset=utf-8" &&
                edgeHtml.contains("<title>Café &amp; &lt;Isle&gt;</title>") &&
                edgeHtml.contains("<h1>Café &amp; &lt;Isle&gt;</h1>") &&
                !edgeHtml.contains("<p></p>") &&
                !edgeHtml.contains("<p>   </p>"),
            "status=${edgeWelcome.status} type=${edgeWelcome.contentType} html=${edgeHtml.take(300)}")
    } finally {
        open.close()
    }

    // Batch ObjectUpdate encoder regression tests: empty, MTU packing, oversized single object, 255-count cap.
    run {
        val emptyPackets = ObjectUpdateEncoder.batchFromWorldObjects(emptyList(), emptyMap())
        check("batchFromWorldObjects emits 0 packets for empty scene", emptyPackets.isEmpty())

        val te = Base64.getEncoder().encodeToString(ObjectUpdateEncoder.DEFAULT_TEXTURE_ENTRY)
        val bigTe = Base64.getEncoder().encodeToString(ByteArray(1400) { (it and 0xFF).toByte() })
        val mixed = listOf(
            WorldObject(id = "00000001-0000-4000-8000-000000000001", name = "Before1", position = listOf(10.0, 10.0, 25.0), textureEntry = te),
            WorldObject(id = "00000002-0000-4000-8000-000000000002", name = "Before2", position = listOf(12.0, 10.0, 25.0), textureEntry = te),
            WorldObject(id = "00000003-0000-4000-8000-000000000003", name = "Oversized", position = listOf(14.0, 10.0, 25.0), textureEntry = bigTe),
            WorldObject(id = "00000004-0000-4000-8000-000000000004", name = "After1", position = listOf(16.0, 10.0, 25.0), textureEntry = te),
            WorldObject(id = "00000005-0000-4000-8000-000000000005", name = "After2", position = listOf(18.0, 10.0, 25.0), textureEntry = te),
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

        val many = List(300) { i ->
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
        val emptyHost = WorldHost(emptyPkg, HostConfig(port = 18806, eventQueueTimeoutMs = 100)).start()
        try {
            val (_, loginBody) = http("POST", "http://127.0.0.1:18806/login", loginXml("Empty", "Tester", ""))
            val login = loginBody.decodeToString()
            val agent = UUID.fromString(WorldHost.xmlMember(login, "agent_id"))
            val session = UUID.fromString(WorldHost.xmlMember(login, "session_id"))
            val circuit = WorldHost.xmlMember(login, "circuit_code")!!.toInt()
            val from = InetSocketAddress(InetAddress.getByName("127.0.0.10"), 18806)
            var s = 0
            fun sendU(id: Int, body: ByteArray) =
                emptyHost.handlePacketBytes(PacketCodec.encode(++s, PacketFlags.RELIABLE, id, body), from)
            sendU(Msg.UseCircuitCode, WireWriter().u32(circuit.toLong()).uuid(session).uuid(agent).toByteArray())
            sendU(Msg.CompleteAgentMovement, WireWriter().uuid(agent).uuid(session).u32(circuit.toLong()).toByteArray())
            val dl = System.currentTimeMillis() + 5000
            while (System.currentTimeMillis() < dl &&
                emptyHost.sentPackets.none { it.first == Msg.ChatFromSimulator && it.second.decodeToString().contains("Welcome to") }
            ) Thread.sleep(20)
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
        val thousandObjects = List(1000) { i ->
            WorldObject(
                id = UUID(0x1000L, i + 1L).toString(),
                name = "Prim-$i",
                position = listOf(16.0 + (i % 220), 16.0 + (i / 220) * 4.0, 28.0),
                scale = listOf(1.0, 1.0, 1.0),
                textureEntry = te,
            )
        }
        val largePkg = LpWorldPackage(original.manifest, WorldScene(thousandObjects, original.scene.parcels), original.entries)
        val largeHost = WorldHost(largePkg, HostConfig(port = 18807, eventQueueTimeoutMs = 100)).start()
        try {
            var s = 0
            fun joinAndMeasure(firstName: String, ip: String): Pair<Long, List<Pair<Int, ByteArray>>> {
                val (_, loginBody) = http("POST", "http://127.0.0.1:18807/login", loginXml(firstName, "Bench", ""))
                val login = loginBody.decodeToString()
                val agent = UUID.fromString(WorldHost.xmlMember(login, "agent_id"))
                val session = UUID.fromString(WorldHost.xmlMember(login, "session_id"))
                val circuit = WorldHost.xmlMember(login, "circuit_code")!!.toInt()
                val from = InetSocketAddress(InetAddress.getByName(ip), 18807)
                val startIdx = largeHost.sentPackets.size
                val t0 = System.nanoTime()
                largeHost.handlePacketBytes(
                    PacketCodec.encode(++s, PacketFlags.RELIABLE, Msg.UseCircuitCode,
                        WireWriter().u32(circuit.toLong()).uuid(session).uuid(agent).toByteArray()),
                    from,
                )
                largeHost.handlePacketBytes(
                    PacketCodec.encode(++s, PacketFlags.RELIABLE, Msg.CompleteAgentMovement,
                        WireWriter().uuid(agent).uuid(session).u32(circuit.toLong()).toByteArray()),
                    from,
                )
                val dl = System.currentTimeMillis() + 5000
                while (System.currentTimeMillis() < dl) {
                    val slice = largeHost.sentPackets.drop(startIdx)
                    if (slice.any { it.first == Msg.ChatFromSimulator && it.second.decodeToString().contains("Welcome to") }) {
                        val elapsedMs = (System.nanoTime() - t0) / 1_000_000L
                        return elapsedMs to slice
                    }
                    Thread.sleep(5)
                }
                return ((System.nanoTime() - t0) / 1_000_000L) to largeHost.sentPackets.drop(startIdx)
            }

            val (join1Ms, slice1) = joinAndMeasure("Bob", "127.0.0.11")
            val (join2Ms, slice2) = joinAndMeasure("Carol", "127.0.0.12")
            val decoded1 = slice1.filter { it.first == Msg.ObjectUpdate }.map { decodeObjectUpdatePacket(it.second) }
            val decoded2 = slice2.filter { it.first == Msg.ObjectUpdate }.map { decodeObjectUpdatePacket(it.second) }
            val ids1 = slice1.map { it.first }
            val orderOk = ids1.indexOf(Msg.AgentMovementComplete) in 0 until ids1.indexOf(Msg.RegionHandshake) &&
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
        val samples = listOf(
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

    println("world-host: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
}

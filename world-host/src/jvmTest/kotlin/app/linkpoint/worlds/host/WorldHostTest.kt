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

    val config = HostConfig(
        port = 18805,
        inviteCode = "open-sesame",
        eventQueueTimeoutMs = 300,
        captureDiagnostics = true,
    )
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
        check("ObjectUpdate for every scene object + avatar",
            objectUpdates.size >= pkg.scene.objects.size + 1, "updates=${objectUpdates.size}")
        val firstObj = objectUpdates.firstOrNull()
        if (firstObj != null) {
            val r = WireReader(firstObj)
            r.bytes(8); r.u16()
            val count = r.u8()
            val localId = r.u32(); r.u8(); val fullId = r.uuid(); r.u32(); val pcode = r.u8()
            check("ObjectUpdate shape decodes (count/localId/fullId/pcode)",
                count == 1 && localId >= 1 && pcode == 9, "count=$count local=$localId pcode=$pcode id=$fullId")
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
    // Also verify default HostConfig() leaves captureDiagnostics off (zero entries recorded)
    // and welcome page edge cases: blank description omits empty <p></p>,
    // HTML special characters are escaped, and UTF-8 non-ASCII characters round-trip.
    check("default HostConfig disables diagnostic capture", !HostConfig().captureDiagnostics)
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
        val loginStr = body.decodeToString()
        check("open local mode login succeeds + labeled",
            loginStr.contains("<string>true</string>") &&
                loginStr.contains("open local mode"))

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

        val openAgent = UUID.fromString(WorldHost.xmlMember(loginStr, "agent_id")!!)
        val openSession = UUID.fromString(WorldHost.xmlMember(loginStr, "session_id")!!)
        val openCircuit = WorldHost.xmlMember(loginStr, "circuit_code")!!.toInt()
        val openFrom = InetSocketAddress(InetAddress.getByName("127.0.0.6"), 18805)
        var openSeq = 0
        fun openSend(messageId: Int, payload: ByteArray, reliable: Boolean = true) {
            val bytes = PacketCodec.encode(++openSeq, if (reliable) PacketFlags.RELIABLE else 0, messageId, payload)
            open.handlePacketBytes(bytes, openFrom)
        }
        openSend(
            Msg.UseCircuitCode,
            WireWriter().u32(openCircuit.toLong()).uuid(openSession).uuid(openAgent).toByteArray(),
        )
        openSend(Msg.StartPingCheck, WireWriter().u8(9).toByteArray(), reliable = false)
        openSend(
            Msg.ChatFromViewer,
            WireWriter().uuid(openAgent).uuid(openSession).str2("should not be captured").u8(1).u32(0).toByteArray(),
        )
        check(
            "default HostConfig records zero diagnostic entries",
            open.packetsReceived.isEmpty() && open.sentPackets.isEmpty() && open.chatReceived.isEmpty(),
            "recv=${open.packetsReceived.size} sent=${open.sentPackets.size} chat=${open.chatReceived.size}",
        )
    } finally {
        open.close()
    }

    // Bounded diagnostic capture: when captureDiagnostics = true, all three buffers enforce MAX_DIAGNOSTIC_CAPTURE.
    val bounded = WorldHost(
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
        val useCircuitBytes = PacketCodec.encode(
            1, 0, Msg.UseCircuitCode,
            WireWriter().u32(capCircuit.toLong()).uuid(capSession).uuid(capAgent).toByteArray(),
        )
        bounded.handlePacketBytes(useCircuitBytes, capFrom)

        val cap = WorldHost.MAX_DIAGNOSTIC_CAPTURE
        val chatBytes = PacketCodec.encode(
            2, 0, Msg.ChatFromViewer,
            WireWriter().uuid(capAgent).uuid(capSession).str2("ping").u8(1).u32(0).toByteArray(),
        )
        // Each ChatFromViewer triggers 1 packetsReceived, 1 chatReceived, and 1 sentPackets (ChatFromSimulator).
        repeat(cap + 500) {
            bounded.handlePacketBytes(chatBytes, capFrom)
        }
        check(
            "enabled capture bounds packetsReceived, sentPackets, and chatReceived to $cap",
            bounded.packetsReceived.size == cap &&
                bounded.sentPackets.size == cap &&
                bounded.chatReceived.size == cap,
            "recv=${bounded.packetsReceived.size} sent=${bounded.sentPackets.size} chat=${bounded.chatReceived.size}",
        )
    } finally {
        bounded.close()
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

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

    runPureSimulationTests(pkg)
    runMultiClientSimulationTests(pkg)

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
    r.u8()  // count
    val localId = r.u32()
    r.u8() // state
    val fullId = r.uuid()
    r.u32() // crc
    val pcode = r.u8()
    r.u8(); r.u8() // material, clickAction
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
        .uuid(agent).uuid(session)
        .vec3(bodyRot.x * sign, bodyRot.y * sign, bodyRot.z * sign)
        .vec3(0f, 0f, 0f)
        .u8(0)
        .vec3(cameraCenter.x, cameraCenter.y, cameraCenter.z)
        .vec3(1f, 0f, 0f).vec3(0f, 1f, 0f).vec3(0f, 0f, 1f)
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

    // ImprovedTerseObjectUpdate round-trip quantization.
    val sample = TerseObjectUpdateCodec.Entry(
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
    val config = HostConfig(
        port = 18805,
        eventQueueTimeoutMs = 100,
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

        fun loginPeer(first: String, last: String, ip: String): TestPeer {
            val (_, body) = http("POST", "$base/login", loginXml(first, last, ""))
            val xml = body.decodeToString()
            val agent = UUID.fromString(WorldHost.xmlMember(xml, "agent_id")!!)
            val session = UUID.fromString(WorldHost.xmlMember(xml, "session_id")!!)
            val circuit = WorldHost.xmlMember(xml, "circuit_code")!!.toInt()
            val localId = 1_000_000L + (agent.leastSignificantBits and 0xFFFFF)
            return TestPeer(agent, session, circuit, InetSocketAddress(InetAddress.getByName(ip), 18805), localId)
        }

        fun sendAs(peer: TestPeer, messageId: Int, body: ByteArray, reliable: Boolean = true) {
            val bytes = PacketCodec.encode(++seq, if (reliable) PacketFlags.RELIABLE else 0, messageId, body)
            host.handlePacketBytes(bytes, peer.addr)
        }

        fun packetsFor(peer: TestPeer, messageId: Int, fromIndex: Int = 0): List<ByteArray> =
            host.sentPacketsByRecipient.drop(fromIndex)
                .filter { it.recipientAgentId == peer.agent && it.messageId == messageId }
                .map { it.body }

        fun waitForWelcome(peer: TestPeer) {
            val deadline = System.currentTimeMillis() + 10_000
            while (System.currentTimeMillis() < deadline &&
                packetsFor(peer, Msg.ChatFromSimulator).none { it.decodeToString().contains("Welcome to") }
            ) Thread.sleep(25)
        }

        // 1. Pre-spawn AgentUpdate guard: Client A sends UseCircuitCode + pre-spawn AgentUpdate
        // with forward flags and zero coords before CompleteAgentMovement -> must stay at spawn.
        val clientA = loginPeer("Alice", "Walker", "127.0.0.10")
        val spawnPos = host.simulation.spawnPosition(host.spawn)
        sendAs(clientA, Msg.UseCircuitCode, WireWriter().u32(clientA.circuit.toLong()).uuid(clientA.session).uuid(clientA.agent).toByteArray())
        sendAs(clientA, Msg.AgentUpdate, agentUpdateBody(clientA.agent, clientA.session, Quat.IDENTITY, AgentControlFlags.AT_POS), reliable = false)
        repeat(5) { host.stepSimulation() }
        val posAfterPreSpawn = host.avatarPosition(clientA.agent)
        check(
            "multi-client: pre-spawn AgentUpdate before scenarioSent keeps Client A at spawn",
            posAfterPreSpawn == spawnPos,
            "pos=$posAfterPreSpawn spawn=$spawnPos",
        )

        // Complete Client A handshake and scenario.
        sendAs(clientA, Msg.CompleteAgentMovement, WireWriter().uuid(clientA.agent).uuid(clientA.session).u32(clientA.circuit.toLong()).toByteArray())
        waitForWelcome(clientA)

        // 2. Client B joins after Client A completes sendScenario():
        // Client A receives Client B's ObjectUpdate (PCODE_AVATAR) and Client B receives Client A.
        val idxBeforeB = host.sentPacketsByRecipient.size
        val clientB = loginPeer("Bob", "Explorer", "127.0.0.11")
        sendAs(clientB, Msg.UseCircuitCode, WireWriter().u32(clientB.circuit.toLong()).uuid(clientB.session).uuid(clientB.agent).toByteArray())
        sendAs(clientB, Msg.CompleteAgentMovement, WireWriter().uuid(clientB.agent).uuid(clientB.session).u32(clientB.circuit.toLong()).toByteArray())
        waitForWelcome(clientB)

        val aGotB = packetsFor(clientA, Msg.ObjectUpdate, idxBeforeB)
            .map(::decodeObjectUpdate)
            .any { it.pcode == ObjectUpdateEncoder.PCODE_AVATAR && it.fullId == clientB.agent }
        val bGotA = packetsFor(clientB, Msg.ObjectUpdate, idxBeforeB)
            .map(::decodeObjectUpdate)
            .any { it.pcode == ObjectUpdateEncoder.PCODE_AVATAR && it.fullId == clientA.agent }
        check("multi-client: newcomer broadcast delivers ObjectUpdate both ways", aGotB && bGotA, "aGotB=$aGotB bGotA=$bGotA")

        // 3. Post-spawn AgentUpdate with forward flags advances Client A, clamps terrain Z,
        // and delivers ImprovedTerseObjectUpdate to both Client A and Client B.
        val idxBeforeMove = host.sentPacketsByRecipient.size
        sendAs(clientA, Msg.AgentUpdate, agentUpdateBody(clientA.agent, clientA.session, Quat.IDENTITY, AgentControlFlags.AT_POS), reliable = false)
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

        // 4. Client C joins after Client A moved -> Client C receives Client A at Client A's live position.
        val idxBeforeC = host.sentPacketsByRecipient.size
        val clientC = loginPeer("Carol", "Latecomer", "127.0.0.12")
        sendAs(clientC, Msg.UseCircuitCode, WireWriter().u32(clientC.circuit.toLong()).uuid(clientC.session).uuid(clientC.agent).toByteArray())
        sendAs(clientC, Msg.CompleteAgentMovement, WireWriter().uuid(clientC.agent).uuid(clientC.session).u32(clientC.circuit.toLong()).toByteArray())
        waitForWelcome(clientC)
        val cSawALive = packetsFor(clientC, Msg.ObjectUpdate, idxBeforeC)
            .map(::decodeObjectUpdate)
            .firstOrNull { it.pcode == ObjectUpdateEncoder.PCODE_AVATAR && it.fullId == clientA.agent }
        check(
            "multi-client: newcomer receives existing Client A at live moved position",
            cSawALive != null && kotlin.math.abs(cSawALive.position.x - movedPosA.x) < 0.1f,
            "saw=${cSawALive?.position} live=$movedPosA",
        )

        // 5. ChatFromSimulator and periodic CoarseLocationUpdate emit live positions.
        val idxBeforeChat = host.sentPacketsByRecipient.size
        sendAs(clientA, Msg.ChatFromViewer, WireWriter().uuid(clientA.agent).uuid(clientA.session).str2("hi from moved pos").u8(1).u32(0).toByteArray())
        val chatBody = packetsFor(clientB, Msg.ChatFromSimulator, idxBeforeChat).firstOrNull()
        val chatPos = chatBody?.let {
            val r = WireReader(it)
            r.str1(); r.uuid(); r.uuid(); r.u8(); r.u8(); r.u8()
            val v = r.vec3()
            Vec3(v[0], v[1], v[2])
        }
        check(
            "multi-client: ChatFromSimulator emits Client A live position",
            chatPos != null && kotlin.math.abs(chatPos.x - movedPosA.x) < 0.1f,
            "chatPos=$chatPos live=$movedPosA",
        )

        val idxBeforeCoarse = host.sentPacketsByRecipient.size
        sendAs(clientA, Msg.AgentUpdate, agentUpdateBody(clientA.agent, clientA.session, Quat.IDENTITY, AgentControlFlags.AT_POS), reliable = false)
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
            r.u16(); r.u16()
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
            clientA, Msg.AgentRequestSit,
            WireWriter().uuid(clientA.agent).uuid(clientA.session).uuid(welcomeBoxId).vec3(0f, 0f, 0.5f).toByteArray(),
        )
        sendAs(clientA, Msg.AgentSit, WireWriter().uuid(clientA.agent).uuid(clientA.session).toByteArray())
        val sitRespBody = packetsFor(clientA, Msg.AvatarSitResponse, idxBeforeSit).firstOrNull()
        val sitRespTarget = sitRespBody?.let { WireReader(it).uuid() }
        val bSawSeated = packetsFor(clientB, Msg.ObjectUpdate, idxBeforeSit)
            .map(::decodeObjectUpdate)
            .any { it.fullId == clientA.agent && it.pcode == ObjectUpdateEncoder.PCODE_AVATAR && it.parentLocalId == 1L }
        check(
            "multi-client: AgentRequestSit sends AvatarSitResponse and broadcasts parentLocalId=1",
            sitRespTarget == welcomeBoxId && bSawSeated,
            "target=$sitRespTarget bSawSeated=$bSawSeated",
        )

        val idxBeforeStand = host.sentPacketsByRecipient.size
        sendAs(clientA, Msg.AgentUpdate, agentUpdateBody(clientA.agent, clientA.session, Quat.IDENTITY, AgentControlFlags.STAND_UP), reliable = false)
        host.stepSimulation()
        val bSawStoodUp = packetsFor(clientB, Msg.ObjectUpdate, idxBeforeStand)
            .map(::decodeObjectUpdate)
            .any { it.fullId == clientA.agent && it.pcode == ObjectUpdateEncoder.PCODE_AVATAR && it.parentLocalId == 0L }
        check("multi-client: STAND_UP broadcasts full ObjectUpdate with parentLocalId=0", bSawStoodUp)

        // 7. TeleportLocationRequest & TeleportLandmarkRequest -> TeleportLocal + clamped Z + Client B notified.
        val idxBeforeTp = host.sentPacketsByRecipient.size
        sendAs(
            clientA, Msg.TeleportLocationRequest,
            WireWriter().uuid(clientA.agent).uuid(clientA.session)
                .u64(0L).vec3(200f, 180f, 1f).vec3(0f, 1f, 0f).toByteArray(),
        )
        val tpBody = packetsFor(clientA, Msg.TeleportLocal, idxBeforeTp).firstOrNull()
        val tpPos = tpBody?.let {
            val r = WireReader(it)
            r.uuid(); r.u32()
            val p = r.vec3()
            Vec3(p[0], p[1], p[2])
        }
        val expectedTpZ = host.terrain.heightAt(200f, 180f) + KinematicConfig.AVATAR_HALF_HEIGHT
        val bSawTp = packetsFor(clientB, Msg.ObjectUpdate, idxBeforeTp)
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
            clientA, Msg.TeleportLandmarkRequest,
            WireWriter().uuid(clientA.agent).uuid(clientA.session).uuid(pyramidId).toByteArray(),
        )
        val lmBody = packetsFor(clientA, Msg.TeleportLocal, idxBeforeLm).firstOrNull()
        val lmPos = lmBody?.let {
            val r = WireReader(it)
            r.uuid(); r.u32()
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
        val bGotKillA = packetsFor(clientB, Msg.KillObject, idxBeforeLogout).any { body ->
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
        @Suppress("UNUSED_VARIABLE") val unusedIdx = idxBeforeTimeout
    } finally {
        host.close()
    }

    // Verify simulation scheduler thread shuts down cleanly on close().
    Thread.sleep(50)
    val leakedSimThreads = Thread.getAllStackTraces().keys.count { it.name == "world-host-sim" && it.isAlive }
    check("WorldHost.close() shuts down simulation scheduler thread cleanly", leakedSimThreads == 0, "leaked=$leakedSimThreads")

    // Dedicated short-timeout check: inactive Client C times out while active Client B receives KillObject.
    val timeoutHost = WorldHost(
        pkg,
        HostConfig(port = 18805, eventQueueTimeoutMs = 100, clientTimeoutMs = 120L, tickRateHz = 20),
    ).start()
    try {
        val base = "http://127.0.0.1:18805"
        var seq = 0
        fun loginAndBind(first: String, ip: String): Triple<UUID, UUID, Long> {
            val (_, body) = http("POST", "$base/login", loginXml(first, "Timeout", ""))
            val xml = body.decodeToString()
            val agent = UUID.fromString(WorldHost.xmlMember(xml, "agent_id")!!)
            val session = UUID.fromString(WorldHost.xmlMember(xml, "session_id")!!)
            val circuit = WorldHost.xmlMember(xml, "circuit_code")!!.toInt()
            val addr = InetSocketAddress(InetAddress.getByName(ip), 18805)
            val localId = 1_000_000L + (agent.leastSignificantBits and 0xFFFFF)
            timeoutHost.handlePacketBytes(
                PacketCodec.encode(++seq, PacketFlags.RELIABLE, Msg.UseCircuitCode, WireWriter().u32(circuit.toLong()).uuid(session).uuid(agent).toByteArray()),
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
        val activeGotKill = timeoutHost.sentPacketsByRecipient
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

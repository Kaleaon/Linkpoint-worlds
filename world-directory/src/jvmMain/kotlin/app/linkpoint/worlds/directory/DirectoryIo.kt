package app.linkpoint.worlds.directory

import app.linkpoint.worlds.format.Json
import app.linkpoint.worlds.format.json
import app.linkpoint.worlds.format.jsonObj
import java.io.File
import java.net.HttpURLConnection
import java.net.Proxy
import java.net.URI

/**
 * Local directory file (the explorer's catalog). Writes are atomic
 * (temp file + rename) so a crash mid-save cannot truncate the catalog.
 */
class DirectoryStore(
    val file: File,
) {
    fun load(): DirectoryDocument {
        if (!file.isFile) return DirectoryDocument()
        return DirectoryDocument.parse(file.readText())
    }

    fun save(doc: DirectoryDocument) {
        file.parentFile?.mkdirs()
        val tmp = File(file.parentFile, file.name + ".tmp")
        tmp.writeText(doc.render() + "\n")
        if (!tmp.renameTo(file)) {
            file.writeText(doc.render() + "\n")
            tmp.delete()
        }
    }
}

/** Result of a join attempt against a world-host directory endpoint. */
sealed class JoinResult {
    data class Accepted(
        val entry: DirectoryEntry,
        val loginUri: String,
        val gridName: String,
    ) : JoinResult()

    data class Refused(
        val reason: String,
    ) : JoinResult()
}

/**
 * HTTP announce/discover client for LAN hosting (ARCHITECTURE §4.1).
 *
 * Transport actually implemented and tested: plain HTTP against the
 * world-host's own port — `GET /directory.json` (the announce document)
 * and `POST /directory/join` (invite-code check). mDNS/DNS-SD
 * (`_linkpoint-world._tcp`) is the designed zero-config layer on top of
 * the same endpoints, but it is NOT implemented here: this VM blocks
 * localhost UDP sends, so it could not be honestly verified. Discovery
 * today is by invite link or explicit host address.
 *
 * Connections bypass any configured proxy: LAN/loopback hosts are direct
 * by definition, and a proxy must never see an invite code.
 */
object DirectoryClient {
    private const val TIMEOUT_MS = 5_000

    fun fetchDirectory(baseUri: String): DirectoryDocument {
        val (status, body) = request("GET", baseUri.trimEnd('/') + "/directory.json", null)
        require(status == 200) { "GET /directory.json -> HTTP $status" }
        return DirectoryDocument.parse(body)
    }

    fun fetchFromInvite(link: InviteLink): DirectoryDocument = fetchDirectory("http://${link.host}:${link.port}")

    /**
     * Ask the host whether [code] joins. The host checks the same invite
     * code as its `/login`; an open-local host accepts any (or no) code
     * and says so in the entry (`inviteRequired=false`).
     */
    fun join(
        baseUri: String,
        code: String,
    ): JoinResult {
        val payload = jsonObj("code" to code.json()).render()
        val (status, body) = request("POST", baseUri.trimEnd('/') + "/directory/join", payload)
        val root = runCatching { Json.parse(body) as? Json.Obj }.getOrNull()
        return when (status) {
            200 -> {
                val entryObj =
                    root?.obj("entry")
                        ?: return JoinResult.Refused("host accepted but sent no directory entry")
                JoinResult.Accepted(
                    entry = DirectoryEntry.fromJson(entryObj),
                    loginUri = root.str("loginUri") ?: "",
                    gridName = root.str("gridName") ?: "",
                )
            }

            403 -> {
                JoinResult.Refused(root?.str("error") ?: "invite code refused")
            }

            else -> {
                JoinResult.Refused("host answered HTTP $status")
            }
        }
    }

    fun join(link: InviteLink): JoinResult = join("http://${link.host}:${link.port}", link.code)

    private fun request(
        method: String,
        url: String,
        body: String?,
    ): Pair<Int, String> {
        val conn = URI(url).toURL().openConnection(Proxy.NO_PROXY) as HttpURLConnection
        conn.requestMethod = method
        conn.connectTimeout = TIMEOUT_MS
        conn.readTimeout = TIMEOUT_MS
        conn.setRequestProperty("Accept", "application/json")
        if (body != null) {
            conn.doOutput = true
            conn.setRequestProperty("Content-Type", "application/json")
            conn.outputStream.use { it.write(body.toByteArray(Charsets.UTF_8)) }
        }
        val status = conn.responseCode
        val stream = if (status in 200..299) conn.inputStream else conn.errorStream
        val text = stream?.readBytes()?.decodeToString() ?: ""
        conn.disconnect()
        return status to text
    }
}

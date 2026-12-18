package app.linkpoint.worlds.explorer

import app.linkpoint.worlds.directory.DirectoryClient
import app.linkpoint.worlds.directory.DirectoryDocument
import app.linkpoint.worlds.directory.DirectoryEntry
import app.linkpoint.worlds.directory.DirectoryStore
import app.linkpoint.worlds.directory.EntryKind
import app.linkpoint.worlds.directory.GridRef
import app.linkpoint.worlds.directory.InviteLink
import app.linkpoint.worlds.directory.JoinResult
import app.linkpoint.worlds.directory.Verification
import app.linkpoint.worlds.format.DirectoryCatalog
import app.linkpoint.worlds.format.DirectoryListing
import app.linkpoint.worlds.format.Ed25519ReportSigner
import app.linkpoint.worlds.format.LpWorldPackage
import app.linkpoint.worlds.format.MaturityPreferences
import app.linkpoint.worlds.format.MaturityRating
import app.linkpoint.worlds.format.OarImporter
import app.linkpoint.worlds.format.ReportCategory
import app.linkpoint.worlds.format.ReportTargetType
import app.linkpoint.worlds.format.SignedAbuseReport
import app.linkpoint.worlds.format.WorldKind
import app.linkpoint.worlds.host.HostConfig
import app.linkpoint.worlds.host.WorldHost
import java.io.File
import java.net.HttpURLConnection
import java.net.Proxy
import java.net.URI
import java.security.KeyPair
import javax.net.ssl.HttpsURLConnection

/**
 * Standalone explorer v1 (Track A4): the local world library + LAN
 * directory client as a CLI, seeding the standalone app. It proves the
 * directory + host + invite flow end to end; the GUI (linkpoint-design
 * Ktheme, map tiles, Filament preview) and the viewer "Open in
 * Linkpoint" handoff are later slices — `join` prints the exact grid
 * destination a viewer picker would use.
 *
 * Home layout (default ~/.linkpoint-worlds, override --home):
 *   directory.json   local catalog (world-directory schema)
 *   worlds/          imported .lpworld packages
 *
 * TPV isolation: the catalog and this tool never store or forward
 * Second Life credentials. Invite codes are passed through to the
 * world-host that issued them and are not persisted.
 */
class ExplorerHome(val root: File) {
    val store = DirectoryStore(File(root, "directory.json"))
    val worldsDir: File get() = File(root, "worlds")

    fun load(): DirectoryDocument = store.load()

    fun save(doc: DirectoryDocument) = store.save(doc)

    /**
     * Import a `.lpworld` (copied in) or `.oar` (converted via
     * world-format, loss report returned) into the library and catalog.
     */
    fun add(file: File): Pair<DirectoryEntry, String> {
        require(file.isFile) { "no such file: ${file.path}" }
        val (pkg, note) = when {
            file.name.endsWith(".lpworld", ignoreCase = true) ->
                LpWorldPackage.fromBytes(file.readBytes()) to "imported .lpworld package"
            file.name.endsWith(".oar", ignoreCase = true) -> {
                val title = file.name.removeSuffix(".oar").replace('_', ' ').trim()
                    .ifBlank { "Imported World" }
                val result = OarImporter.importOar(file.readBytes(), title)
                result.pkg to "converted .oar\n" + result.loss.render()
            }
            else -> throw IllegalArgumentException("expected a .lpworld or .oar file: ${file.name}")
        }
        val report = pkg.validate()
        worldsDir.mkdirs()
        val safeId = pkg.manifest.id.replace(Regex("[^A-Za-z0-9._-]"), "-").ifBlank { "world" }
        val dest = File(worldsDir, "$safeId.lpworld")
        dest.writeBytes(pkg.toBytes())
        val status = when {
            report.ok && report.issues.isEmpty() -> "ok"
            report.ok -> "warnings"
            else -> "errors"
        }
        val entry = DirectoryEntry.forPackage(
            pkg.manifest, "worlds/${dest.name}", pkg.entries.containsKey("map.png"), status,
        )
        save(load().upsert(entry))
        val validation = if (report.issues.isEmpty()) "" else "\n" + report.render()
        return entry to note + validation
    }

    /** Bookmark a live SL/OpenSim grid beside local worlds (no credentials). */
    fun addGrid(name: String, loginUri: String, region: String = ""): DirectoryEntry {
        require(loginUri.startsWith("http://") || loginUri.startsWith("https://")) {
            "login URI must be http(s): $loginUri"
        }
        val key = name.lowercase().replace(Regex("[^a-z0-9]+"), "-").trim('-').ifBlank { "grid" }
        val entry = DirectoryEntry(
            entryId = "grid:$key",
            entryKind = EntryKind.LIVE_GRID,
            title = name,
            grid = GridRef(
                gridKey = key,
                gridName = name,
                loginUri = loginUri,
                gridInfoUri = loginUri.trimEnd('/').removeSuffix("/login") + "/get_grid_info",
                regionName = region,
            ),
            verification = Verification(validationStatus = "not_applicable"),
        )
        save(load().upsert(entry))
        return entry
    }

    fun rename(entryIdOrTitle: String, newTitle: String): DirectoryEntry {
        val doc = load()
        val entry = doc.find(entryIdOrTitle)
            ?: throw IllegalArgumentException("no catalog entry '$entryIdOrTitle'")
        val renamed = entry.copy(title = newTitle, version = entry.version + 1)
        save(doc.upsert(renamed))
        return renamed
    }

    /** Remove from catalog; local package files are deleted too. */
    fun remove(entryIdOrTitle: String): DirectoryEntry {
        val doc = load()
        val entry = doc.find(entryIdOrTitle)
            ?: throw IllegalArgumentException("no catalog entry '$entryIdOrTitle'")
        entry.pkg?.path?.let { path ->
            runCatching { resolvePackageFile(path) }.getOrNull()?.delete()
        }
        save(doc.remove(entry.entryId))
        return entry
    }

    fun packageFile(entry: DirectoryEntry): File {
        val path = entry.pkg?.path ?: throw IllegalArgumentException("'${entry.title}' has no local package")
        return resolvePackageFile(path)
    }

    private fun resolvePackageFile(relativePath: String): File {
        require(relativePath.isNotBlank()) { "package path must not be blank" }
        require('\u0000' !in relativePath) { "package path must not contain null bytes" }
        require('\\' !in relativePath) { "package path must not contain backslashes: '$relativePath'" }
        require(!relativePath.startsWith("/") && !File(relativePath).isAbsolute) {
            "package path must be relative: '$relativePath'"
        }
        require(relativePath.split('/').none { it == ".." }) {
            "package path must not contain '..' segments: '$relativePath'"
        }
        val worldsCanonical = worldsDir.canonicalFile.toPath()
        val candidate = File(root, relativePath).canonicalFile
        val candidatePath = candidate.toPath()
        require(candidatePath.startsWith(worldsCanonical) && candidatePath != worldsCanonical) {
            "package path escapes worlds directory: '$relativePath'"
        }
        return candidate
    }

    /**
     * Host a catalog classic world on the LAN (or loopback). Returns the
     * running host and the invite link to hand guests. Caller closes.
     */
    fun host(
        entryIdOrTitle: String,
        inviteCode: String?,
        bindAddress: String = "127.0.0.1",
        advertisedHost: String = "127.0.0.1",
        port: Int = 18805,
    ): Pair<WorldHost, InviteLink> {
        val entry = load().find(entryIdOrTitle)
            ?: throw IllegalArgumentException("no catalog entry '$entryIdOrTitle'")
        require(entry.pkg?.kind != WorldKind.MANIFOLD) {
            "'${entry.title}' is a manifold world — host it with worlds-core (Track B), not world-host"
        }
        val pkg = LpWorldPackage.fromBytes(packageFile(entry).readBytes())
        val host = WorldHost(
            pkg,
            HostConfig(
                port = port,
                advertisedHost = advertisedHost,
                bindAddress = bindAddress,
                inviteCode = inviteCode,
            ),
        ).start()
        return host to InviteLink(advertisedHost, port, inviteCode ?: "", entry.title)
    }

    /**
     * Filter catalog or discovered directory entries using [DirectoryCatalog.filter]
     * against [preferences] (defaults to General `G` only and hides unrated worlds).
     */
    fun filterEntries(
        entries: List<DirectoryEntry>,
        preferences: MaturityPreferences = MaturityPreferences(),
    ): List<DirectoryEntry> {
        val permittedIds = DirectoryCatalog.filter(
            entries.map { it.toDirectoryListing() },
            preferences,
        ).map { it.id }.toSet()
        return entries.filter { it.entryId in permittedIds }
    }

    /**
     * Format a pre-join / listing text summary including maturity rating, author,
     * license, and content warnings via [DirectoryCatalog.formatSummary].
     */
    fun formatSummary(entry: DirectoryEntry): String =
        DirectoryCatalog.formatSummary(entry.toDirectoryListing())

    /**
     * Sign a [SignedAbuseReport] with an Ed25519 keypair and deliver it via HTTPS POST
     * (with TLS certificate and hostname verification). Plaintext `http://` is rejected
     * for non-loopback hosts.
     */
    fun submitAbuseReport(
        endpointUrl: String,
        targetType: ReportTargetType,
        targetId: String,
        category: ReportCategory,
        notes: String = "",
        timestampMs: Long = System.currentTimeMillis(),
        keyPair: KeyPair = Ed25519ReportSigner.generateKeyPair(),
    ): Pair<SignedAbuseReport, Int> {
        val uri = URI(endpointUrl)
        val scheme = uri.scheme?.lowercase()
            ?: throw IllegalArgumentException("report endpoint URL must include scheme (https://): '$endpointUrl'")
        val host = uri.host?.lowercase()
            ?: throw IllegalArgumentException("report endpoint URL must include a host: '$endpointUrl'")
        val isLoopback = host == "localhost" || host == "127.0.0.1" || host == "::1" || host == "[::1]"
        when (scheme) {
            "https" -> Unit
            "http" -> require(isLoopback) {
                "refusing plaintext HTTP abuse report to non-loopback host '$host'; use https://"
            }
            else -> throw IllegalArgumentException("unsupported report endpoint scheme '$scheme' (expected https)")
        }

        val report = Ed25519ReportSigner.sign(
            privateKey = keyPair.private,
            publicKey = keyPair.public,
            targetType = targetType,
            targetId = targetId,
            category = category,
            notes = notes,
            timestampMs = timestampMs,
        )
        val errors = report.payload.validate()
        require(errors.isEmpty()) { "invalid abuse report: ${errors.joinToString("; ")}" }

        val body = report.toJson().render().toByteArray(Charsets.UTF_8)
        val conn = uri.toURL().openConnection(Proxy.NO_PROXY) as HttpURLConnection
        if (scheme == "https") {
            require(conn is HttpsURLConnection) { "expected HTTPS connection for '$endpointUrl'" }
        }
        conn.requestMethod = "POST"
        conn.connectTimeout = 5_000
        conn.readTimeout = 5_000
        conn.doOutput = true
        conn.setRequestProperty("Content-Type", "application/json")
        conn.setRequestProperty("Accept", "application/json")
        conn.outputStream.use { it.write(body) }
        val status = conn.responseCode
        conn.disconnect()
        require(status in 200..299) { "report endpoint returned HTTP $status" }
        return report to status
    }

    /**
     * Join a hosted world by invite link: fetch its directory announce,
     * check the invite code, and record the entry in the local catalog
     * (without the code). Returns the viewer destination.
     */
    fun join(link: InviteLink): JoinResult {
        val result = DirectoryClient.join(link)
        if (result is JoinResult.Accepted) {
            if (result.entry.entryKind != EntryKind.LAN_INVITE) {
                return JoinResult.Refused(
                    "remote host returned unexpected entryKind '${result.entry.entryKind.wire}'",
                )
            }
            val sanitized = result.entry.copy(pkg = null)
            save(load().upsert(sanitized))
            return result.copy(entry = sanitized)
        }
        return result
    }
}

private fun usage(): String = """
    explorer — Linkpoint Worlds local library + LAN directory (A4 CLI seed)

    usage: explorer [--home DIR] [--max-maturity G|M|A] [--allow-unrated] <command> [args]

      list [query]                 list catalog entries filtered by maturity preferences
      add <file.lpworld|.oar>      import a world into the library
      add-grid <name> <loginUri> [region]
                                   bookmark a live SL/OpenSim grid
      rename <entry> <new title>   rename a catalog entry
      remove <entry>               remove entry (and local package)
      host <entry> [--invite CODE] [--bind ADDR] [--host ADDR] [--seconds N]
                                   host a classic world; prints invite link
      join <invite-link> [--yes]   show pre-join rating/warnings and join a hosted world
      discover <host[:port]>       fetch a host's directory announce (maturity-filtered)
      report <https-url> --target-type <world|peer> --target <id>
             --category <harassment|misrated_content|malicious_asset|spam|other>
             [--notes <text>]      sign and submit an Ed25519 abuse report over HTTPS

    Entries are addressed by entryId or exact title. Invite codes are
    never stored. Second Life credentials are never asked for.
""".trimIndent()

fun main(args: Array<String>) {
    val argv = args.toMutableList()
    fun takeFlag(name: String): Boolean {
        val i = argv.indexOf(name)
        if (i >= 0) {
            argv.removeAt(i)
            return true
        }
        return false
    }
    fun takeOpt(name: String): String? {
        val i = argv.indexOf(name)
        if (i >= 0) {
            require(i + 1 < argv.size) { "option $name requires a value" }
            val v = argv[i + 1]
            argv.removeAt(i + 1)
            argv.removeAt(i)
            return v
        }
        return null
    }

    val home = File(takeOpt("--home") ?: File(System.getProperty("user.home"), ".linkpoint-worlds").path)
    val maxMaturityRaw = takeOpt("--max-maturity")
    val allowUnrated = takeFlag("--allow-unrated")
    val autoConfirm = takeFlag("--yes") || takeFlag("-y")
    val explorer = ExplorerHome(home)
    try {
        val maxMaturity = if (maxMaturityRaw != null) {
            MaturityRating.parseOrNull(maxMaturityRaw)
                ?: throw IllegalArgumentException("invalid --max-maturity '$maxMaturityRaw' (expected G, M, or A)")
        } else {
            MaturityRating.G
        }
        val preferences = MaturityPreferences(
            maxMaturity = maxMaturity,
            allowUnrated = allowUnrated,
        )

        when (val cmd = argv.firstOrNull()) {
            null, "help", "--help" -> println(usage())
            "list" -> {
                val matched = explorer.load().search(argv.getOrElse(1) { "" })
                val entries = explorer.filterEntries(matched, preferences)
                if (entries.isEmpty()) {
                    if (matched.isEmpty()) {
                        println("catalog is empty — add a .lpworld/.oar or add-grid a bookmark")
                    } else {
                        println(
                            "all ${matched.size} world(s) hidden by maturity filter " +
                                "(max=${preferences.maxMaturity.name}, allowUnrated=${preferences.allowUnrated}); " +
                                "pass --max-maturity M|A or --allow-unrated to show them",
                        )
                    }
                }
                for (e in entries) {
                    println("${e.entryId}  [${e.entryKind.wire}]  ${explorer.formatSummary(e)}")
                    println("    ${e.destinationLine()}")
                    if (e.description.isNotEmpty()) println("    ${e.description}")
                    println("    validation: ${e.verification.validationStatus}")
                }
            }
            "add" -> {
                val file = argv.getOrNull(1) ?: throw IllegalArgumentException("add needs a file")
                val (entry, note) = explorer.add(File(file))
                println("added ${entry.entryId}  ${explorer.formatSummary(entry)}")
                println(note)
            }
            "add-grid" -> {
                val name = argv.getOrNull(1) ?: throw IllegalArgumentException("add-grid needs a name")
                val uri = argv.getOrNull(2) ?: throw IllegalArgumentException("add-grid needs a login URI")
                val entry = explorer.addGrid(name, uri, argv.getOrElse(3) { "" })
                println("bookmarked ${entry.entryId}  ${entry.destinationLine()}")
            }
            "rename" -> {
                val entry = argv.getOrNull(1) ?: throw IllegalArgumentException("rename needs an entry")
                val title = argv.drop(2).joinToString(" ").ifBlank {
                    throw IllegalArgumentException("rename needs a new title")
                }
                val renamed = explorer.rename(entry, title)
                println("renamed ${renamed.entryId} -> ${renamed.title}")
            }
            "remove" -> {
                val entry = argv.getOrNull(1) ?: throw IllegalArgumentException("remove needs an entry")
                val removed = explorer.remove(entry)
                println("removed ${removed.entryId}  ${removed.title}")
            }
            "host" -> {
                val entry = argv.getOrNull(1) ?: throw IllegalArgumentException("host needs an entry")
                val (host, link) = explorer.host(
                    entry,
                    inviteCode = takeOpt("--invite"),
                    bindAddress = takeOpt("--bind") ?: "127.0.0.1",
                    advertisedHost = takeOpt("--host") ?: "127.0.0.1",
                )
                println("hosting '${host.regionName}'")
                println("  login URI : ${host.loginUrl}")
                println("  access    : ${host.config.authModeLabel}")
                println("  invite    : ${link.render()}")
                println("Guests: explorer join <invite link>, or add the login URI as a custom grid in Linkpoint.")
                val seconds = takeOpt("--seconds")?.toLongOrNull()
                if (seconds != null) {
                    Thread.sleep(seconds * 1000)
                    host.close()
                } else {
                    Runtime.getRuntime().addShutdownHook(Thread { host.close() })
                    Thread.currentThread().join()
                }
            }
            "join" -> {
                val text = argv.getOrNull(1) ?: throw IllegalArgumentException("join needs an invite link")
                val link = InviteLink.parse(text)
                val preview = runCatching { DirectoryClient.fetchFromInvite(link).entries.firstOrNull() }.getOrNull()
                if (preview != null) {
                    val listing: DirectoryListing = preview.toDirectoryListing()
                    println("pre-join disclosure: ${DirectoryCatalog.formatSummary(listing)}")
                    if (listing.contentWarnings.isNotEmpty()) {
                        println("  content warnings: ${listing.contentWarnings.joinToString(", ")}")
                    }
                    if (!preferences.permits(listing.maturity, listing.rawMaturity)) {
                        System.err.println(
                            "join aborted: world rating '${listing.maturityDisplayLabel}' exceeds " +
                                "maturity preferences (max=${preferences.maxMaturity.name}, " +
                                "allowUnrated=${preferences.allowUnrated}); pass --max-maturity or --allow-unrated",
                        )
                        kotlin.system.exitProcess(2)
                    }
                    if (!autoConfirm && System.console() != null) {
                        print("Continue joining '${listing.title}'? [y/N]: ")
                        val answer = readlnOrNull()?.trim()?.lowercase()
                        if (answer != "y" && answer != "yes") {
                            println("join cancelled by user")
                            return
                        }
                    }
                }
                when (val result = explorer.join(link)) {
                    is JoinResult.Accepted -> {
                        println("joined '${result.entry.title}'")
                        println("  disclosure      : ${explorer.formatSummary(result.entry)}")
                        println("  grid destination: ${result.gridName}")
                        println("  login URI       : ${result.loginUri}")
                        println("Add that login URI as a custom grid in Linkpoint and log in with any name" +
                            if (result.entry.inviteRequired) " (invite code as the password)." else ".")
                    }
                    is JoinResult.Refused -> {
                        System.err.println("join refused: ${result.reason}")
                        kotlin.system.exitProcess(2)
                    }
                }
            }
            "discover" -> {
                val authority = argv.getOrNull(1) ?: throw IllegalArgumentException("discover needs host[:port]")
                val host = authority.substringBefore(':')
                val port = authority.substringAfter(':', "18805")
                val doc = DirectoryClient.fetchDirectory("http://$host:$port")
                val visible = explorer.filterEntries(doc.entries, preferences)
                for (e in visible) {
                    println("${e.entryId}  [${e.entryKind.wire}]  ${explorer.formatSummary(e)}")
                    println("    ${e.destinationLine()}")
                }
                if (doc.entries.isEmpty()) {
                    println("host announced no worlds")
                } else if (visible.isEmpty()) {
                    println(
                        "all ${doc.entries.size} announced world(s) hidden by maturity filter " +
                            "(max=${preferences.maxMaturity.name}, allowUnrated=${preferences.allowUnrated})",
                    )
                }
            }
            "report" -> {
                val endpoint = argv.getOrNull(1)
                    ?: throw IllegalArgumentException("report needs an HTTPS endpoint URL")
                val targetType = ReportTargetType.parse(takeOpt("--target-type"))
                val targetId = takeOpt("--target")
                    ?: throw IllegalArgumentException("report needs --target <id>")
                val category = ReportCategory.parse(takeOpt("--category"))
                val notes = takeOpt("--notes") ?: ""
                val (report, status) = explorer.submitAbuseReport(
                    endpointUrl = endpoint,
                    targetType = targetType,
                    targetId = targetId,
                    category = category,
                    notes = notes,
                )
                println("abuse report submitted (HTTP $status)")
                println("  reporter : ${report.payload.reporterKey}")
                println("  target   : ${report.payload.targetType.wireName}:${report.payload.targetId}")
                println("  category : ${report.payload.category.wireName}")
            }
            else -> {
                System.err.println("unknown command: $cmd\n")
                System.err.println(usage())
                kotlin.system.exitProcess(2)
            }
        }
    } catch (e: IllegalArgumentException) {
        System.err.println("error: ${e.message}")
        kotlin.system.exitProcess(2)
    }
}

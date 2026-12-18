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
import app.linkpoint.worlds.format.LpWorldPackage
import app.linkpoint.worlds.format.OarImporter
import app.linkpoint.worlds.format.PlatformTierBadge
import app.linkpoint.worlds.format.WorldKind
import app.linkpoint.worlds.host.HostConfig
import app.linkpoint.worlds.host.WorldHost
import java.io.File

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
     *
     * Packages with validation errors are refused unless [allowErrors] is true.
     */
    fun add(file: File, allowErrors: Boolean = false): Pair<DirectoryEntry, String> {
        require(file.isFile) { "no such file: ${file.path}" }
        val pkg: LpWorldPackage
        val importNote: String
        val importLossSummaries: List<String>
        when {
            file.name.endsWith(".lpworld", ignoreCase = true) -> {
                pkg = LpWorldPackage.fromBytes(file.readBytes())
                importNote = "Imported .lpworld package."
                importLossSummaries = emptyList()
            }
            file.name.endsWith(".oar", ignoreCase = true) -> {
                val title = file.name.removeSuffix(".oar").replace('_', ' ').trim()
                    .ifBlank { "Imported World" }
                val result = OarImporter.importOar(file.readBytes(), title)
                pkg = result.pkg
                importNote = "Converted .oar archive.\n" + result.loss.renderUserFacing()
                importLossSummaries = result.loss.userSummaries()
            }
            else -> throw IllegalArgumentException("expected a .lpworld or .oar file: ${file.name}")
        }
        val report = pkg.validate()
        val renderedReport = report.renderUserFacing()
        if (!report.ok && !allowErrors) {
            throw IllegalArgumentException(
                buildString {
                    append("Cannot import '${file.name}' because validation found ${report.errors.size} error(s).\n")
                    append(renderedReport)
                    append("\nFix the issues above and try again, or re-run with --allow-errors to save it for inspection.")
                },
            )
        }
        worldsDir.mkdirs()
        val safeId = pkg.manifest.id.replace(Regex("[^A-Za-z0-9._-]"), "-").ifBlank { "world" }
        val dest = File(worldsDir, "$safeId.lpworld")
        dest.writeBytes(pkg.toBytes())
        val entry = DirectoryEntry.forPackage(
            manifest = pkg.manifest,
            path = "worlds/${dest.name}",
            hasMapTile = pkg.entries.containsKey("map.png"),
            report = report,
            importLossSummaries = importLossSummaries,
        )
        save(load().upsert(entry))
        val output = buildString {
            if (!report.ok) {
                append("WARNING: Saved with validation errors (--allow-errors). ")
                append("Fix the issues below before hosting or sharing this world.\n")
            }
            append(importNote)
            append("\n")
            append(renderedReport)
        }
        return entry to output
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
        require(entry.entryKind != EntryKind.MANIFOLD_TICKET && entry.pkg?.kind != WorldKind.MANIFOLD) {
            "'${entry.title}' is a Manifold world and requires a Manifold host rather than a Classic LAN host."
        }
        require(!entry.verification.hasErrors) {
            "'${entry.title}' cannot be hosted because it still has validation errors " +
                "(${entry.verification.summaryHeadline()}). Fix the package issues and re-import it before hosting."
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

internal fun usage(): String = """
    explorer — Linkpoint Worlds local library + LAN directory

    usage: explorer [--home DIR] <command> [args]

      list [query]                 list catalog entries (optional search)
      add <file.lpworld|.oar> [--allow-errors]
                                   import a world into the library
      add-grid <name> <loginUri> [region]
                                   bookmark a live SL/OpenSim grid
      rename <entry> <new title>   rename a catalog entry
      remove <entry>               remove entry (and local package)
      host <entry> [--invite CODE] [--bind ADDR] [--host ADDR] [--seconds N]
                                   host a classic world; prints invite link
      join <invite-link>           join a hosted world; prints viewer destination
      discover <host[:port]>       fetch a host's directory announce

    Entries are addressed by entryId or exact title. Invite codes are
    never stored. Second Life credentials are never asked for.
""".trimIndent()

internal fun formatCatalogEntry(e: DirectoryEntry): String = buildString {
    append("${e.entryId}  [${e.entryKind.label}]  ${e.title}")
    append("\n    ${e.destinationLine()}")
    if (e.description.isNotEmpty()) append("\n    ${e.description}")
    if (e.platformSupport.tierBadge != PlatformTierBadge.UNKNOWN) {
        append("\n    readiness : ${e.platformSupport.tierBadge.label}")
    }
    append("\n    status    : ${e.verification.summaryHeadline()}")
}

fun main(args: Array<String>) {
    val argv = args.toMutableList()
    var home = File(System.getProperty("user.home"), ".linkpoint-worlds")
    val homeIdx = argv.indexOf("--home")
    if (homeIdx >= 0 && homeIdx + 1 < argv.size) {
        home = File(argv[homeIdx + 1])
        argv.removeAt(homeIdx + 1)
        argv.removeAt(homeIdx)
    }
    fun opt(name: String): String? {
        val i = argv.indexOf(name)
        return if (i >= 0 && i + 1 < argv.size) argv[i + 1] else null
    }
    val explorer = ExplorerHome(home)
    try {
        when (val cmd = argv.firstOrNull()) {
            null, "help", "--help" -> println(usage())
            "list" -> {
                val entries = explorer.load().search(argv.getOrElse(1) { "" })
                if (entries.isEmpty()) {
                    println("catalog is empty — add a .lpworld/.oar or add-grid a bookmark")
                }
                for (e in entries) {
                    println(formatCatalogEntry(e))
                }
            }
            "add" -> {
                val addArgs = argv.drop(1)
                val allowErrors = "--allow-errors" in addArgs
                val file = addArgs.firstOrNull { it != "--allow-errors" }
                    ?: throw IllegalArgumentException("add needs a file")
                val (entry, note) = explorer.add(File(file), allowErrors = allowErrors)
                println("added ${entry.entryId}  ${entry.title}")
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
                    inviteCode = opt("--invite"),
                    bindAddress = opt("--bind") ?: "127.0.0.1",
                    advertisedHost = opt("--host") ?: "127.0.0.1",
                )
                println("hosting '${host.regionName}'")
                println("  login URI : ${host.loginUrl}")
                println("  access    : ${host.config.authModeLabel}")
                println("  invite    : ${link.render()}")
                println("Guests: explorer join <invite link>, or add the login URI as a custom grid in Linkpoint.")
                val seconds = opt("--seconds")?.toLongOrNull()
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
                when (val result = explorer.join(InviteLink.parse(text))) {
                    is JoinResult.Accepted -> {
                        println("joined '${result.entry.title}'")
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
                for (e in doc.entries) {
                    println(formatCatalogEntry(e))
                }
                if (doc.entries.isEmpty()) println("host announced no worlds")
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

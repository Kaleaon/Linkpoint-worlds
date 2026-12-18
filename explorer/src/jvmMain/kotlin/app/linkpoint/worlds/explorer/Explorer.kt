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
import app.linkpoint.worlds.format.WorldKind
import app.linkpoint.worlds.host.HostConfig
import app.linkpoint.worlds.host.MaterializedProceduralWorld
import app.linkpoint.worlds.host.ProceduralMaterializer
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
     * Loads a cataloged `.lpworld` package and materializes any `procedural.outputs`
     * via `crates/linkpoint-uniffi` (cached by BLAKE3 `content_hash_hex`).
     */
    fun loadMaterialized(entryIdOrTitle: String): Pair<LpWorldPackage, MaterializedProceduralWorld?> {
        val entry = load().find(entryIdOrTitle)
            ?: throw IllegalArgumentException("no catalog entry '$entryIdOrTitle'")
        val pkg = LpWorldPackage.fromBytes(packageFile(entry).readBytes())
        val materialized = pkg.manifest.procedural
            ?.takeIf { it.outputs.hasAny() }
            ?.let { ProceduralMaterializer.materialize(it) }
        return pkg to materialized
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

    usage: explorer [--home DIR] <command> [args]

      list [query]                 list catalog entries (optional search)
      add <file.lpworld|.oar>      import a world into the library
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
                    println("${e.entryId}  [${e.entryKind.wire}]  ${e.title}")
                    println("    ${e.destinationLine()}")
                    if (e.description.isNotEmpty()) println("    ${e.description}")
                    println("    validation: ${e.verification.validationStatus}")
                }
            }
            "add" -> {
                val file = argv.getOrNull(1) ?: throw IllegalArgumentException("add needs a file")
                val (entry, note) = explorer.add(File(file))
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
                println("hosting '${host.regionName}' (${host.sceneObjects.size} objects)")
                host.proceduralContentHash?.let { hash ->
                    println("  procedural: $hash")
                }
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
                    println("${e.entryId}  [${e.entryKind.wire}]  ${e.title}")
                    println("    ${e.destinationLine()}")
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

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
import app.linkpoint.worlds.format.ValidationReport
import app.linkpoint.worlds.format.WorldKind
import app.linkpoint.worlds.host.HostConfig
import app.linkpoint.worlds.host.WorldHost
import java.io.File
import java.io.PrintStream

/*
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

/** Result of seeding starter worlds and preset grid bookmarks into an [ExplorerHome]. */
data class SeedResult(
    val addedEntries: List<DirectoryEntry>,
    val skippedEntryIds: List<String>,
)

class ExplorerHome(
    val root: File,
) {
    val store = DirectoryStore(File(root, "directory.json"))
    val worldsDir: File get() = File(root, "worlds")

    fun load(): DirectoryDocument = store.load()

    fun save(doc: DirectoryDocument) = store.save(doc)

    private fun validationStatus(report: ValidationReport): String {
        val actionableWarnings = report.warnings.count { it.code != "unverified" }
        return when {
            !report.ok -> "errors"
            actionableWarnings == 0 -> "ok"
            else -> "warnings"
        }
    }

    /**
     * Seed a fresh explorer home automatically when `directory.json` does not
     * exist yet. Leaves an already-initialized catalog untouched.
     */
    fun ensureSeeded(): SeedResult {
        if (store.file.isFile) return SeedResult(emptyList(), emptyList())
        return init()
    }

    /**
     * Idempotently seed or restore the default Classic starter world and the
     * four preset live-grid bookmarks (Agni, Aditi, OSgrid, Kitely) without
     * overwriting or duplicating existing catalog entries.
     */
    fun init(): SeedResult {
        var doc = load()
        val added = mutableListOf<DirectoryEntry>()
        val skipped = mutableListOf<String>()

        if (doc.entries.none { it.entryId == StarterWorldGenerator.DEFAULT_STARTER_ENTRY_ID }) {
            val pkg = StarterWorldGenerator.generateDefaultStarter()
            val report = pkg.validate()
            require(report.ok) { "starter world failed validation:\n${report.render()}" }
            worldsDir.mkdirs()
            val dest = File(worldsDir, "${StarterWorldGenerator.DEFAULT_STARTER_WORLD_ID}.lpworld")
            dest.writeBytes(pkg.toBytes())
            val baseEntry =
                DirectoryEntry.forPackage(
                    manifest = pkg.manifest,
                    path = "worlds/${dest.name}",
                    hasMapTile = pkg.entries.containsKey("map.png"),
                    report = report,
                )
            val entry =
                baseEntry.copy(
                    verification =
                        baseEntry.verification.copy(
                            validationStatus = validationStatus(report),
                        ),
                )
            doc = doc.upsert(entry)
            added += entry
        } else {
            skipped += StarterWorldGenerator.DEFAULT_STARTER_ENTRY_ID
        }

        for (preset in StarterWorldGenerator.presetGridBookmarks()) {
            if (doc.entries.none { it.entryId == preset.entryId }) {
                doc = doc.upsert(preset)
                added += preset
            } else {
                skipped += preset.entryId
            }
        }

        if (added.isNotEmpty() || !store.file.isFile) {
            save(doc)
        }
        return SeedResult(added, skipped)
    }

    /**
     * Generate a deterministic local `.lpworld` package from a built-in
     * starter template, validate it, save it under `worlds/`, and catalog it.
     */
    fun create(
        title: String,
        templateName: String? = null,
        kind: WorldKind? = null,
    ): Pair<DirectoryEntry, ValidationReport> {
        val cleanTitle =
            title.trim().ifBlank {
                throw IllegalArgumentException("create needs a title")
            }
        val template = StarterTemplate.resolve(templateName, kind)
        val doc = load()
        val baseId = StarterWorldGenerator.slugify(cleanTitle).ifBlank { template.id }
        var candidateId = baseId
        var suffix = 2
        while (
            doc.entries.any { it.entryId == "world:$candidateId" } ||
            File(worldsDir, "$candidateId.lpworld").exists()
        ) {
            candidateId = "$baseId-$suffix"
            suffix++
        }
        val pkg = StarterWorldGenerator.generate(template, cleanTitle, candidateId)
        val report = pkg.validate()
        require(report.ok) { "generated world failed validation:\n${report.render()}" }
        worldsDir.mkdirs()
        val dest = File(worldsDir, "$candidateId.lpworld")
        dest.writeBytes(pkg.toBytes())
        val baseEntry =
            DirectoryEntry.forPackage(
                manifest = pkg.manifest,
                path = "worlds/${dest.name}",
                hasMapTile = pkg.entries.containsKey("map.png"),
                report = report,
            )
        val entry =
            baseEntry.copy(
                verification =
                    baseEntry.verification.copy(
                        validationStatus = validationStatus(report),
                    ),
            )
        save(doc.upsert(entry))
        return entry to report
    }

    /**
     * Import a `.lpworld` (copied in) or `.oar` (converted via
     * world-format, loss report returned) into the library and catalog.
     *
     * Packages with validation errors are refused unless [allowErrors] is true.
     */
    fun add(
        file: File,
        allowErrors: Boolean = false,
    ): Pair<DirectoryEntry, String> {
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
                val title =
                    file.name
                        .removeSuffix(".oar")
                        .replace('_', ' ')
                        .trim()
                        .ifBlank { "Imported World" }
                val result = OarImporter.importOar(file.readBytes(), title)
                pkg = result.pkg
                importNote = "Converted .oar archive.\n" + result.loss.renderUserFacing()
                importLossSummaries = result.loss.userSummaries()
            }

            else -> {
                throw IllegalArgumentException("expected a .lpworld or .oar file: ${file.name}")
            }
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
        val safeId =
            pkg.manifest.id
                .replace(Regex("[^A-Za-z0-9._-]"), "-")
                .ifBlank { "world" }
        val dest = File(worldsDir, "$safeId.lpworld")
        dest.writeBytes(pkg.toBytes())
        val entry =
            DirectoryEntry.forPackage(
                manifest = pkg.manifest,
                path = "worlds/${dest.name}",
                hasMapTile = pkg.entries.containsKey("map.png"),
                report = report,
                importLossSummaries = importLossSummaries,
            )
        save(load().upsert(entry))
        val output =
            buildString {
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
    fun addGrid(
        name: String,
        loginUri: String,
        region: String = "",
    ): DirectoryEntry {
        require(loginUri.startsWith("http://") || loginUri.startsWith("https://")) {
            "login URI must be http(s): $loginUri"
        }
        val key =
            name
                .lowercase()
                .replace(Regex("[^a-z0-9]+"), "-")
                .trim('-')
                .ifBlank { "grid" }
        val entry =
            DirectoryEntry(
                entryId = "grid:$key",
                entryKind = EntryKind.LIVE_GRID,
                title = name,
                grid =
                    GridRef(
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

    fun rename(
        entryIdOrTitle: String,
        newTitle: String,
    ): DirectoryEntry {
        val doc = load()
        val entry =
            doc.find(entryIdOrTitle)
                ?: throw IllegalArgumentException("no catalog entry '$entryIdOrTitle'")
        val renamed = entry.copy(title = newTitle, version = entry.version + 1)
        save(doc.upsert(renamed))
        return renamed
    }

    /** Remove from catalog; local package files are deleted too. */
    fun remove(entryIdOrTitle: String): DirectoryEntry {
        val doc = load()
        val entry =
            doc.find(entryIdOrTitle)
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
        val entry =
            load().find(entryIdOrTitle)
                ?: throw IllegalArgumentException("no catalog entry '$entryIdOrTitle'")
        require(entry.entryKind != EntryKind.MANIFOLD_TICKET && entry.pkg?.kind != WorldKind.MANIFOLD) {
            "'${entry.title}' is a Manifold world and requires a Manifold host rather than a Classic LAN host."
        }
        require(!entry.verification.hasErrors) {
            "'${entry.title}' cannot be hosted because it still has validation errors " +
                "(${entry.verification.summaryHeadline()}). Fix the package issues and re-import it before hosting."
        }
        val pkg = LpWorldPackage.fromBytes(packageFile(entry).readBytes())
        val host =
            WorldHost(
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

internal fun usage(): String =
    """
    explorer — Linkpoint Worlds local library + LAN directory

    usage: explorer [--home DIR] [--no-seed] <command> [args]

      list [query]                 list catalog entries (optional search)
      init                         seed or restore starter world and preset grids
      create <title> [--template NAME] [--kind classic|manifold]
                                   generate, validate, and catalog a local world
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

    On first run (when directory.json is absent), explorer automatically seeds a
    validated Classic starter world ("Linkpoint Home") and four preset grid
    bookmarks (Agni, Aditi, OSgrid, Kitely). Pass --no-seed to keep a fresh home
    directory empty. Built-in templates: classic-home, classic-sandbox, my-world.

    Entries are addressed by entryId or exact title. Invite codes are
    never stored. Second Life credentials are never asked for.
    """.trimIndent()

internal fun formatCatalogEntry(e: DirectoryEntry): String =
    buildString {
        append("${e.entryId}  [${e.entryKind.label}]  ${e.title}")
        append("\n    ${e.destinationLine()}")
        if (e.description.isNotEmpty()) append("\n    ${e.description}")
        if (e.platformSupport.tierBadge != PlatformTierBadge.UNKNOWN) {
            append("\n    readiness : ${e.platformSupport.tierBadge.label}")
        }
        append("\n    status    : ${e.verification.summaryHeadline()}")
    }

fun runCli(
    args: Array<String>,
    out: PrintStream = System.out,
    err: PrintStream = System.err,
): Int {
    val argv = args.toMutableList()
    var home = File(System.getProperty("user.home"), ".linkpoint-worlds")
    var noSeed = false
    try {
        val homeIdx = argv.indexOf("--home")
        if (homeIdx >= 0) {
            if (homeIdx + 1 >= argv.size) {
                throw IllegalArgumentException("--home requires a directory")
            }
            home = File(argv[homeIdx + 1])
            argv.removeAt(homeIdx + 1)
            argv.removeAt(homeIdx)
        }
        while (argv.remove("--no-seed")) {
            noSeed = true
        }

        fun opt(name: String): String? {
            val i = argv.indexOf(name)
            return if (i >= 0 && i + 1 < argv.size) argv[i + 1] else null
        }

        val explorer = ExplorerHome(home)
        val cmd = argv.firstOrNull()
        val autoSeedCommands = setOf("list", "add", "add-grid", "create", "rename", "remove", "host", "join")
        if (!noSeed && cmd in autoSeedCommands) {
            explorer.ensureSeeded()
        }

        when (cmd) {
            null, "help", "--help" -> {
                out.println(usage())
            }

            "list" -> {
                val doc = explorer.load()
                val query = argv.getOrElse(1) { "" }
                val entries = doc.search(query)
                if (doc.entries.isEmpty()) {
                    out.println(
                        "catalog is empty — run 'explorer init' to seed starters, " +
                            "'explorer create <title>' to generate a world, " +
                            "'explorer add <file>' to import a .lpworld/.oar, " +
                            "or 'explorer add-grid' to bookmark a grid",
                    )
                } else if (entries.isEmpty()) {
                    out.println("no catalog entries matching '$query'")
                }
                for (e in entries) {
                    out.println(formatCatalogEntry(e))
                }
            }

            "init" -> {
                val result = explorer.init()
                if (result.addedEntries.isEmpty()) {
                    out.println("starter catalog already initialized (${result.skippedEntryIds.size} entries present)")
                } else {
                    out.println("seeded ${result.addedEntries.size} starter catalog entries:")
                    for (e in result.addedEntries) {
                        out.println("  + ${e.entryId}  [${e.entryKind.wire}]  ${e.title}")
                    }
                    if (result.skippedEntryIds.isNotEmpty()) {
                        out.println("preserved ${result.skippedEntryIds.size} existing starter entries")
                    }
                }
            }

            "create" -> {
                var templateName: String? = null
                var kind: WorldKind? = null
                val titleParts = mutableListOf<String>()
                var i = 1
                while (i < argv.size) {
                    when (val token = argv[i]) {
                        "--template" -> {
                            if (i + 1 >= argv.size) {
                                throw IllegalArgumentException("--template requires a template name")
                            }
                            templateName = argv[i + 1]
                            i += 2
                        }

                        "--kind" -> {
                            if (i + 1 >= argv.size) {
                                throw IllegalArgumentException("--kind requires 'classic' or 'manifold'")
                            }
                            kind =
                                when (val raw = argv[i + 1].trim().lowercase()) {
                                    "classic" -> WorldKind.CLASSIC

                                    "manifold" -> WorldKind.MANIFOLD

                                    else -> throw IllegalArgumentException(
                                        "kind must be classic or manifold, was '$raw'",
                                    )
                                }
                            i += 2
                        }

                        else -> {
                            if (token.startsWith("--")) {
                                throw IllegalArgumentException("unknown create option: $token")
                            }
                            titleParts += token
                            i += 1
                        }
                    }
                }
                val title = titleParts.joinToString(" ").trim()
                if (title.isEmpty()) throw IllegalArgumentException("create needs a title")
                val (entry, _) = explorer.create(title, templateName = templateName, kind = kind)
                out.println("created ${entry.entryId}  [${entry.entryKind.wire}]  ${entry.title}")
                out.println("  ${entry.destinationLine()}")
                out.println("  validation: ${entry.verification.validationStatus}")
            }

            "add" -> {
                val addArgs = argv.drop(1)
                val allowErrors = "--allow-errors" in addArgs
                val file =
                    addArgs.firstOrNull { it != "--allow-errors" }
                        ?: throw IllegalArgumentException("add needs a file")
                val (entry, note) = explorer.add(File(file), allowErrors = allowErrors)
                out.println("added ${entry.entryId}  ${entry.title}")
                out.println(note)
            }

            "add-grid" -> {
                val name = argv.getOrNull(1) ?: throw IllegalArgumentException("add-grid needs a name")
                val uri = argv.getOrNull(2) ?: throw IllegalArgumentException("add-grid needs a login URI")
                val entry = explorer.addGrid(name, uri, argv.getOrElse(3) { "" })
                out.println("bookmarked ${entry.entryId}  ${entry.destinationLine()}")
            }

            "rename" -> {
                val entry = argv.getOrNull(1) ?: throw IllegalArgumentException("rename needs an entry")
                val title =
                    argv.drop(2).joinToString(" ").ifBlank {
                        throw IllegalArgumentException("rename needs a new title")
                    }
                val renamed = explorer.rename(entry, title)
                out.println("renamed ${renamed.entryId} -> ${renamed.title}")
            }

            "remove" -> {
                val entry = argv.getOrNull(1) ?: throw IllegalArgumentException("remove needs an entry")
                val removed = explorer.remove(entry)
                out.println("removed ${removed.entryId}  ${removed.title}")
            }

            "host" -> {
                val entry = argv.getOrNull(1) ?: throw IllegalArgumentException("host needs an entry")
                val (host, link) =
                    explorer.host(
                        entry,
                        inviteCode = opt("--invite"),
                        bindAddress = opt("--bind") ?: "127.0.0.1",
                        advertisedHost = opt("--host") ?: "127.0.0.1",
                    )
                out.println("hosting '${host.regionName}'")
                out.println("  login URI : ${host.loginUrl}")
                out.println("  access    : ${host.config.authModeLabel}")
                out.println("  invite    : ${link.render()}")
                out.println("Guests: explorer join <invite link>, or add the login URI as a custom grid in Linkpoint.")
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
                        out.println("joined '${result.entry.title}'")
                        out.println("  grid destination: ${result.gridName}")
                        out.println("  login URI       : ${result.loginUri}")
                        out.println(
                            "Add that login URI as a custom grid in Linkpoint and log in with any name" +
                                if (result.entry.inviteRequired) " (invite code as the password)." else ".",
                        )
                    }

                    is JoinResult.Refused -> {
                        err.println("join refused: ${result.reason}")
                        return 2
                    }
                }
            }

            "discover" -> {
                val authority = argv.getOrNull(1) ?: throw IllegalArgumentException("discover needs host[:port]")
                val host = authority.substringBefore(':')
                val port = authority.substringAfter(':', "18805")
                val doc = DirectoryClient.fetchDirectory("http://$host:$port")
                for (e in doc.entries) {
                    out.println(formatCatalogEntry(e))
                }
                if (doc.entries.isEmpty()) out.println("host announced no worlds")
            }

            else -> {
                err.println("unknown command: $cmd\n")
                err.println(usage())
                return 2
            }
        }
        return 0
    } catch (e: IllegalArgumentException) {
        err.println("error: ${e.message}")
        return 2
    }
}

fun main(args: Array<String>) {
    val code = runCli(args)
    if (code != 0) kotlin.system.exitProcess(code)
}

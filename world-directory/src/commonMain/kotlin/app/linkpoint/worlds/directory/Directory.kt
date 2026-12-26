package app.linkpoint.worlds.directory

import app.linkpoint.worlds.format.Author
import app.linkpoint.worlds.format.ClassicSourceFormat
import app.linkpoint.worlds.format.Destination
import app.linkpoint.worlds.format.DirectoryListing
import app.linkpoint.worlds.format.Json
import app.linkpoint.worlds.format.ManifoldShape
import app.linkpoint.worlds.format.MaturityRating
import app.linkpoint.worlds.format.PlatformTier
import app.linkpoint.worlds.format.PlatformTierBadge
import app.linkpoint.worlds.format.PlatformTierStatus
import app.linkpoint.worlds.format.TierStatus
import app.linkpoint.worlds.format.ValidationReport
import app.linkpoint.worlds.format.ValidationSummary
import app.linkpoint.worlds.format.WorldKind
import app.linkpoint.worlds.format.WorldManifest
import app.linkpoint.worlds.format.WorldSeeds
import app.linkpoint.worlds.format.json
import app.linkpoint.worlds.format.jsonArr
import app.linkpoint.worlds.format.jsonObj
import app.linkpoint.worlds.format.jsonVec
import app.linkpoint.worlds.format.parseMaturityField

/**
 * Directory catalog model (docs/WORLD-FORMAT.md §8, docs/ARCHITECTURE.md
 * §4): one entry shape for local `.lpworld` packages, LAN invite sessions,
 * live SL/OpenSim grid bookmarks, and Track B manifold tickets, so the
 * picker lists them side by side.
 *
 * TPV isolation: an entry never carries credentials. `inviteRequired`
 * says a world-host invite code is needed; the code itself travels only in
 * an [InviteLink] the owner hands out, never in a published directory.
 * Second Life credentials are not representable here at all.
 */
enum class EntryKind(
    val wire: String,
    val label: String,
) {
    LIVE_GRID("live_grid", "Live Grid"),
    LPWORLD_PACKAGE("lpworld_package", "Local World"),
    LAN_INVITE("lan_invite", "Hosted World (LAN)"),
    MANIFOLD_TICKET("manifold_ticket", "Manifold World"),
    ;

    companion object {
        fun fromWire(wire: String?): EntryKind? = entries.firstOrNull { it.wire == wire?.lowercase() }
    }
}

data class GridRef(
    val gridKey: String = "",
    val gridName: String = "",
    val loginUri: String = "",
    val gridInfoUri: String = "",
    val regionName: String = "",
    val spawn: List<Double> = emptyList(),
    val slurl: String = "",
) {
    fun toJson(): Json.Obj =
        jsonObj(
            "gridKey" to gridKey.takeIf { it.isNotEmpty() }.json(),
            "gridName" to gridName.takeIf { it.isNotEmpty() }.json(),
            "loginUri" to loginUri.takeIf { it.isNotEmpty() }.json(),
            "gridInfoUri" to gridInfoUri.takeIf { it.isNotEmpty() }.json(),
            "regionName" to regionName.takeIf { it.isNotEmpty() }.json(),
            "spawn" to spawn.takeIf { it.size == 3 }?.jsonVec(),
            "slurl" to slurl.takeIf { it.isNotEmpty() }.json(),
        )

    companion object {
        fun fromJson(o: Json.Obj?): GridRef? {
            if (o == null) return null
            val spawn = o.arr("spawn").mapNotNull { (it as? Json.Num)?.value }
            return GridRef(
                gridKey = o.str("gridKey") ?: "",
                gridName = o.str("gridName") ?: "",
                loginUri = o.str("loginUri") ?: "",
                gridInfoUri = o.str("gridInfoUri") ?: "",
                regionName = o.str("regionName") ?: "",
                spawn = if (spawn.size == 3) spawn else emptyList(),
                slurl = o.str("slurl") ?: "",
            )
        }
    }
}

data class PackageRef(
    /** Path relative to the explorer home, or a download URL in a feed. */
    val path: String = "",
    val worldId: String = "",
    val kind: WorldKind = WorldKind.CLASSIC,
    val hasMapTile: Boolean = false,
    val importLossSummaries: List<String> = emptyList(),
) {
    fun toJson(): Json.Obj =
        jsonObj(
            "path" to path.takeIf { it.isNotEmpty() }.json(),
            "worldId" to worldId.takeIf { it.isNotEmpty() }.json(),
            "kind" to kind.name.lowercase().json(),
            "hasMapTile" to hasMapTile.takeIf { it }?.json(),
            "importLossSummaries" to importLossSummaries.takeIf { it.isNotEmpty() }?.jsonArr(),
        )

    companion object {
        fun fromJson(o: Json.Obj?): PackageRef? {
            if (o == null) return null
            return PackageRef(
                path = o.str("path") ?: "",
                worldId = o.str("worldId") ?: "",
                kind = if (o.str("kind")?.lowercase() == "manifold") WorldKind.MANIFOLD else WorldKind.CLASSIC,
                hasMapTile = (o["hasMapTile"] as? Json.Bool)?.value ?: false,
                importLossSummaries = o.arr("importLossSummaries").mapNotNull { (it as? Json.Str)?.value },
            )
        }
    }
}

data class ManifoldRef(
    /** iroh endpoint ticket (Track B); empty for a local-only planet. */
    val ticket: String = "",
    val shape: String = "sphere",
    /** u64 seed as decimal string, same rule as the manifest. */
    val seed: String = "0",
    val radius: Double = 64.0,
    val ownerKey: String = "",
) {
    fun toJson(): Json.Obj =
        jsonObj(
            "ticket" to ticket.takeIf { it.isNotEmpty() }.json(),
            "shape" to shape.json(),
            "seed" to seed.json(),
            "radius" to radius.json(),
            "ownerKey" to ownerKey.takeIf { it.isNotEmpty() }.json(),
        )

    companion object {
        fun fromJson(o: Json.Obj?): ManifoldRef? {
            if (o == null) return null
            return ManifoldRef(
                ticket = o.str("ticket") ?: "",
                shape = o.str("shape") ?: "sphere",
                seed = o.str("seed") ?: o.num("seed")?.toLong()?.toString() ?: "0",
                radius = o.num("radius") ?: 64.0,
                ownerKey = o.str("ownerKey") ?: "",
            )
        }
    }
}

/** Listing honesty (WORLD-FORMAT §8): shown, never silently stripped. */
data class Verification(
    val signed: Boolean = false,
    val authorKey: String = "",
    /** ok | warnings | errors | not_applicable | unchecked */
    val validationStatus: String = "unchecked",
    val validationSummary: ValidationSummary? = null,
) {
    val hasErrors: Boolean
        get() =
            validationSummary?.let { !it.ok || it.errorCount > 0 }
                ?: validationStatus.equals("errors", ignoreCase = true)

    fun summaryHeadline(): String {
        validationSummary?.headline?.takeIf { it.isNotBlank() }?.let { return it }
        return when (validationStatus.lowercase()) {
            "ok" -> "Valid"
            "warnings" -> "Ready with warnings"
            "errors" -> "Needs fixes (validation errors)"
            "not_applicable" -> "Not applicable"
            "unchecked", "" -> "Unchecked"
            else -> validationStatus
        }
    }

    fun toJson(): Json.Obj =
        jsonObj(
            "signed" to signed.json(),
            "authorKey" to authorKey.json(),
            "validationStatus" to validationStatus.json(),
            "validationSummary" to validationSummary?.toJson(),
        )

    companion object {
        fun fromJson(o: Json.Obj?): Verification =
            Verification(
                signed = (o?.get("signed") as? Json.Bool)?.value ?: false,
                authorKey = o?.str("authorKey") ?: "",
                validationStatus = o?.str("validationStatus") ?: "unchecked",
                validationSummary = o?.obj("validationSummary")?.let(ValidationSummary::fromJson),
            )
    }
}

data class PlatformSupport(
    val classicViewer: Boolean = true,
    val manifoldViewer: Boolean = false,
    val textClient: Boolean = true,
    val tierBadge: PlatformTierBadge = PlatformTierBadge.UNKNOWN,
    val platformTiers: List<PlatformTierStatus> = emptyList(),
) {
    fun toJson(): Json.Obj =
        jsonObj(
            "classicViewer" to classicViewer.json(),
            "manifoldViewer" to manifoldViewer.json(),
            "textClient" to textClient.json(),
            "tierBadge" to
                tierBadge
                    .takeIf { it != PlatformTierBadge.UNKNOWN }
                    ?.name
                    ?.lowercase()
                    ?.json(),
            "platformTiers" to
                platformTiers.takeIf { it.isNotEmpty() }?.let { tiers ->
                    Json.Arr(tiers.map(::tierStatusToJson))
                },
        )

    companion object {
        fun fromJson(o: Json.Obj?): PlatformSupport =
            PlatformSupport(
                classicViewer = (o?.get("classicViewer") as? Json.Bool)?.value ?: true,
                manifoldViewer = (o?.get("manifoldViewer") as? Json.Bool)?.value ?: false,
                textClient = (o?.get("textClient") as? Json.Bool)?.value ?: true,
                tierBadge = parseTierBadge(o?.str("tierBadge")),
                platformTiers =
                    o
                        ?.arr("platformTiers")
                        ?.mapNotNull { (it as? Json.Obj)?.let(::tierStatusFromJson) }
                        ?: emptyList(),
            )

        private fun parseTierBadge(raw: String?): PlatformTierBadge =
            PlatformTierBadge.entries.firstOrNull { it.name.equals(raw, ignoreCase = true) }
                ?: PlatformTierBadge.UNKNOWN

        private fun tierStatusToJson(t: PlatformTierStatus): Json.Obj =
            jsonObj(
                "tier" to
                    t.tier.name
                        .lowercase()
                        .json(),
                "status" to
                    t.status.name
                        .lowercase()
                        .json(),
                "budgetBytes" to t.budgetBytes.json(),
                "packageBytes" to t.packageBytes.json(),
                "summary" to t.summary.takeIf { it.isNotEmpty() }.json(),
            )

        private fun tierStatusFromJson(o: Json.Obj): PlatformTierStatus? {
            val tier =
                PlatformTier.entries.firstOrNull { it.name.equals(o.str("tier"), ignoreCase = true) }
                    ?: return null
            val status =
                TierStatus.entries.firstOrNull { it.name.equals(o.str("status"), ignoreCase = true) }
                    ?: return null
            return PlatformTierStatus(
                tier = tier,
                status = status,
                budgetBytes = o.num("budgetBytes")?.toLong() ?: tier.maxPackageBytes,
                packageBytes = o.num("packageBytes")?.toLong() ?: 0L,
                summary = o.str("summary") ?: "",
            )
        }
    }
}

data class DirectoryEntry(
    val entryId: String,
    val entryKind: EntryKind,
    val title: String,
    val description: String = "",
    val owner: String = "",
    val license: String = "",
    val maturity: MaturityRating? = null,
    val rawMaturity: String? = null,
    val contentWarnings: List<String> = emptyList(),
    val tags: List<String> = emptyList(),
    val mapTileUrl: String = "",
    /** A world-host invite code is required to join (code itself not stored). */
    val inviteRequired: Boolean = false,
    /** Entry revision; bumped by whoever publishes the entry. */
    val version: Int = 1,
    val grid: GridRef? = null,
    val pkg: PackageRef? = null,
    val manifold: ManifoldRef? = null,
    val verification: Verification = Verification(),
    val platformSupport: PlatformSupport = PlatformSupport(),
) {
    /** Convert this catalog entry to a text-first [DirectoryListing] for filtering and pre-join display. */
    fun toDirectoryListing(): DirectoryListing =
        DirectoryListing(
            id = entryId,
            kind = pkg?.kind ?: if (entryKind == EntryKind.MANIFOLD_TICKET) WorldKind.MANIFOLD else WorldKind.CLASSIC,
            title = title,
            description = description,
            author = Author(name = owner, key = verification.authorKey),
            license = license,
            maturity = maturity,
            rawMaturity = rawMaturity,
            contentWarnings = contentWarnings,
            tags = tags,
        )

    /** The destination a viewer picker would use, in one line. */
    fun destinationLine(): String {
        val base =
            when (entryKind) {
                EntryKind.LIVE_GRID, EntryKind.LAN_INVITE -> {
                    "grid '${grid?.gridName?.ifBlank { title } ?: title}' login ${grid?.loginUri ?: "(none)"}" +
                        if (inviteRequired) " (invite code required)" else ""
                }

                EntryKind.LPWORLD_PACKAGE -> {
                    "local package ${pkg?.path ?: "(none)"}"
                }

                EntryKind.MANIFOLD_TICKET -> {
                    val ticket = manifold?.ticket.orEmpty()
                    "manifold ${manifold?.shape ?: "sphere"} seed ${manifold?.seed ?: "0"}" +
                        if (ticket.isEmpty()) " (local)" else " ticket ${ticket.take(24)}…"
                }
            }
        val badge = platformSupport.tierBadge.takeIf { it != PlatformTierBadge.UNKNOWN }
        val headline = verification.validationSummary?.headline?.takeIf { it.isNotBlank() }
        return buildString {
            append(base)
            if (badge != null) append(" [${badge.label}]")
            if (headline != null) append(" — $headline")
        }
    }

    /** Map this catalog entry to the canonical unified picker [Destination]. */
    fun toDestination(): Destination =
        when (entryKind) {
            EntryKind.LIVE_GRID, EntryKind.LAN_INVITE -> {
                Destination.LindenGrid(
                    key = grid?.gridKey?.ifBlank { entryId } ?: entryId,
                    label = title.ifBlank { grid?.gridName ?: entryId },
                    loginUrl = grid?.loginUri ?: "",
                    gridInfoUrl = grid?.gridInfoUri ?: "",
                    regionName = grid?.regionName ?: "",
                    slurl = grid?.slurl ?: "",
                    mapTileUri = mapTileUrl,
                    description = description,
                )
            }

            EntryKind.LPWORLD_PACKAGE -> {
                Destination.ClassicPackage(
                    key = entryId,
                    label = title.ifBlank { pkg?.path ?: entryId },
                    packageUri = pkg?.path ?: "",
                    sourceFormat =
                        if (pkg?.path?.endsWith(".oar", ignoreCase = true) == true) {
                            ClassicSourceFormat.OAR
                        } else {
                            ClassicSourceFormat.LPWORLD
                        },
                    mapTileUri = mapTileUrl,
                    description = description,
                    tierBadge = platformSupport.tierBadge,
                    validationSummary = verification.validationSummary,
                    importLossSummaries = pkg?.importLossSummaries ?: emptyList(),
                )
            }

            EntryKind.MANIFOLD_TICKET -> {
                Destination.ManifoldWorld(
                    key = entryId,
                    label = title.ifBlank { entryId },
                    seed = manifold?.seed?.takeIf { WorldSeeds.isValid(it) } ?: WorldSeeds.MIN_SEED,
                    ticket = manifold?.ticket ?: "",
                    shape =
                        when (manifold?.shape?.lowercase()) {
                            "ring" -> ManifoldShape.RING
                            "flat" -> ManifoldShape.FLAT
                            else -> ManifoldShape.SPHERE
                        },
                    radius = manifold?.radius ?: 64.0,
                    ownerKey = manifold?.ownerKey ?: "",
                    mapTileUri = mapTileUrl,
                    description = description,
                )
            }
        }

    fun toJson(): Json.Obj =
        jsonObj(
            "entryId" to entryId.json(),
            "entryKind" to entryKind.wire.json(),
            "title" to title.json(),
            "description" to description.takeIf { it.isNotEmpty() }.json(),
            "owner" to owner.takeIf { it.isNotEmpty() }.json(),
            "license" to license.takeIf { it.isNotEmpty() }.json(),
            "maturity" to (maturity?.name ?: rawMaturity).json(),
            "contentWarnings" to contentWarnings.takeIf { it.isNotEmpty() }?.jsonArr(),
            "tags" to tags.takeIf { it.isNotEmpty() }?.jsonArr(),
            "mapTileUrl" to mapTileUrl.takeIf { it.isNotEmpty() }.json(),
            "inviteRequired" to inviteRequired.takeIf { it }?.json(),
            "version" to version.json(),
            "grid" to grid?.toJson(),
            "package" to pkg?.toJson(),
            "manifold" to manifold?.toJson(),
            "verification" to verification.toJson(),
            "platformSupport" to platformSupport.toJson(),
        )

    companion object {
        /** Unknown fields ignored; unknown entryKind is a hard error (never guess). */
        fun fromJson(o: Json.Obj): DirectoryEntry {
            val kind =
                EntryKind.fromWire(o.str("entryKind"))
                    ?: throw IllegalArgumentException(
                        "directory entryKind must be live_grid|lpworld_package|lan_invite|manifold_ticket, " +
                            "was '${o.str("entryKind")}'",
                    )
            val (maturity, rawMaturity) = parseMaturityField(o["maturity"])
            return DirectoryEntry(
                entryId = o.str("entryId") ?: "",
                entryKind = kind,
                title = o.str("title") ?: "",
                description = o.str("description") ?: "",
                owner = o.str("owner") ?: "",
                license = o.str("license") ?: "",
                maturity = maturity,
                rawMaturity = rawMaturity,
                contentWarnings = o.arr("contentWarnings").mapNotNull { (it as? Json.Str)?.value },
                tags = o.arr("tags").mapNotNull { (it as? Json.Str)?.value },
                mapTileUrl = o.str("mapTileUrl") ?: "",
                inviteRequired = (o["inviteRequired"] as? Json.Bool)?.value ?: false,
                version = o.num("version")?.toInt() ?: 1,
                grid = GridRef.fromJson(o.obj("grid")),
                pkg = PackageRef.fromJson(o.obj("package")),
                manifold = ManifoldRef.fromJson(o.obj("manifold")),
                verification = Verification.fromJson(o.obj("verification")),
                platformSupport = PlatformSupport.fromJson(o.obj("platformSupport")),
            )
        }

        /** Entry for a local package, from its manifest and full validation report. */
        fun forPackage(
            manifest: WorldManifest,
            path: String,
            hasMapTile: Boolean,
            report: ValidationReport,
            importLossSummaries: List<String> = emptyList(),
        ): DirectoryEntry {
            val status =
                when {
                    report.ok && report.issues.isEmpty() -> "ok"
                    report.ok -> "warnings"
                    else -> "errors"
                }
            val badge = if (!report.ok) PlatformTierBadge.NEEDS_FIXES else report.tierSummary.badge
            return buildPackageEntry(
                manifest = manifest,
                path = path,
                hasMapTile = hasMapTile,
                validationStatus = status,
                validationSummary = report.toSummary(),
                tierBadge = badge,
                platformTiers = report.tierSummary.tiers,
                importLossSummaries = importLossSummaries,
            )
        }

        /** Backwards-compatible overload for callers with only a validationStatus string. */
        fun forPackage(
            manifest: WorldManifest,
            path: String,
            hasMapTile: Boolean,
            validationStatus: String,
        ): DirectoryEntry =
            buildPackageEntry(
                manifest = manifest,
                path = path,
                hasMapTile = hasMapTile,
                validationStatus = validationStatus,
                validationSummary = null,
                tierBadge = PlatformTierBadge.UNKNOWN,
                platformTiers = emptyList(),
                importLossSummaries = emptyList(),
            )

        private fun buildPackageEntry(
            manifest: WorldManifest,
            path: String,
            hasMapTile: Boolean,
            validationStatus: String,
            validationSummary: ValidationSummary?,
            tierBadge: PlatformTierBadge,
            platformTiers: List<PlatformTierStatus>,
            importLossSummaries: List<String>,
        ): DirectoryEntry {
            val manifold = manifest.manifold
            return DirectoryEntry(
                entryId = "world:${manifest.id}",
                entryKind =
                    if (manifest.kind == WorldKind.MANIFOLD) {
                        EntryKind.MANIFOLD_TICKET
                    } else {
                        EntryKind.LPWORLD_PACKAGE
                    },
                title = manifest.title,
                description = manifest.description,
                owner = manifest.author.name,
                license = manifest.license,
                maturity = manifest.maturity,
                rawMaturity = manifest.rawMaturity,
                contentWarnings = manifest.contentWarnings,
                tags = manifest.tags,
                pkg = PackageRef(path, manifest.id, manifest.kind, hasMapTile, importLossSummaries),
                manifold =
                    manifold?.let {
                        ManifoldRef(
                            shape = it.shape.name.lowercase(),
                            seed = it.seed,
                            radius = it.radius,
                            ownerKey = it.ownerKey,
                        )
                    },
                verification =
                    Verification(
                        signed = false,
                        authorKey = manifest.author.key,
                        validationStatus = validationStatus,
                        validationSummary = validationSummary,
                    ),
                platformSupport =
                    PlatformSupport(
                        classicViewer = manifest.kind == WorldKind.CLASSIC,
                        manifoldViewer = manifest.kind == WorldKind.MANIFOLD,
                        textClient = true,
                        tierBadge = tierBadge,
                        platformTiers = platformTiers,
                    ),
            )
        }
    }
}

/**
 * A whole directory document: the local catalog file and the HTTP announce
 * payload share this shape. Schema-versioned; unknown fields ignored.
 */
data class DirectoryDocument(
    val schemaVersion: Int = CURRENT_SCHEMA,
    val entries: List<DirectoryEntry> = emptyList(),
) {
    fun toJson(): Json.Obj =
        jsonObj(
            "schemaVersion" to schemaVersion.json(),
            "entries" to Json.Arr(entries.map { it.toJson() }),
        )

    fun render(): String = toJson().render()

    fun upsert(entry: DirectoryEntry): DirectoryDocument {
        val rest = entries.filterNot { it.entryId == entry.entryId }
        return copy(entries = (rest + entry).sortedBy { it.title.lowercase() })
    }

    fun remove(entryId: String): DirectoryDocument = copy(entries = entries.filterNot { it.entryId == entryId })

    fun find(entryIdOrTitle: String): DirectoryEntry? =
        entries.firstOrNull { it.entryId == entryIdOrTitle }
            ?: entries.firstOrNull { it.title.equals(entryIdOrTitle, ignoreCase = true) }

    /** Case-insensitive substring over title/description/owner/tags. */
    fun search(query: String): List<DirectoryEntry> {
        val q = query.trim().lowercase()
        if (q.isEmpty()) return entries
        return entries.filter { e ->
            q in e.title.lowercase() || q in e.description.lowercase() ||
                q in e.owner.lowercase() || e.tags.any { q in it.lowercase() }
        }
    }

    companion object {
        const val CURRENT_SCHEMA = 1

        fun parse(text: String): DirectoryDocument {
            val root =
                Json.parse(text) as? Json.Obj
                    ?: throw IllegalArgumentException("directory document root must be an object")
            val schema = root.num("schemaVersion")?.toInt() ?: CURRENT_SCHEMA
            require(schema <= CURRENT_SCHEMA) {
                "directory schemaVersion $schema is newer than supported $CURRENT_SCHEMA"
            }
            return DirectoryDocument(
                schemaVersion = schema,
                entries = root.arr("entries").mapNotNull { (it as? Json.Obj)?.let(DirectoryEntry::fromJson) },
            )
        }
    }
}

/**
 * What a host hands a guest: where the world is plus the invite code,
 * as one copyable line (QR-able later). The code lives here and in the
 * host's config — never in a published directory entry.
 */
data class InviteLink(
    val host: String,
    val port: Int = 18805,
    val code: String = "",
    val worldName: String = "",
) {
    fun loginUri(): String = "http://$host:$port/login"

    fun directoryUri(): String = "http://$host:$port/directory.json"

    fun render(): String {
        val params = mutableListOf<String>()
        if (code.isNotEmpty()) params += "code=${percentEncode(code)}"
        if (worldName.isNotEmpty()) params += "name=${percentEncode(worldName)}"
        val query = if (params.isEmpty()) "" else "?" + params.joinToString("&")
        return "linkpoint-world://join/$host:$port$query"
    }

    companion object {
        fun parse(text: String): InviteLink {
            val trimmed = text.trim()
            require(trimmed.startsWith("linkpoint-world://join/")) {
                "not a linkpoint-world invite link: $trimmed"
            }
            val rest = trimmed.removePrefix("linkpoint-world://join/")
            val authority = rest.substringBefore('?')
            val query = rest.substringAfter('?', "")
            val host = authority.substringBefore(':')
            val port =
                authority.substringAfter(':', "18805").toIntOrNull()
                    ?: throw IllegalArgumentException("invite link port is not a number: $authority")
            require(host.isNotEmpty() && host.none { it.isWhitespace() || it == '/' }) {
                "invite link host is invalid: '$host'"
            }
            require(port in 1..65535) { "invite link port out of range: $port" }
            val params =
                query.split('&').filter { it.isNotEmpty() }.associate {
                    it.substringBefore('=') to percentDecode(it.substringAfter('=', ""))
                }
            return InviteLink(host, port, params["code"] ?: "", params["name"] ?: "")
        }

        private fun percentEncode(s: String): String =
            buildString {
                for (b in s.encodeToByteArray()) {
                    val c = b.toInt().toChar()
                    if (c.isLetterOrDigit() || c in "-._~") {
                        append(c)
                    } else {
                        append('%').append(
                            b
                                .toInt()
                                .and(0xFF)
                                .toString(16)
                                .uppercase()
                                .padStart(2, '0'),
                        )
                    }
                }
            }

        private fun percentDecode(s: String): String {
            val bytes = mutableListOf<Byte>()
            var i = 0
            while (i < s.length) {
                if (s[i] == '%' && i + 2 < s.length) {
                    val hex = s.substring(i + 1, i + 3).toIntOrNull(16)
                    if (hex != null) {
                        bytes += hex.toByte()
                        i += 3
                        continue
                    }
                }
                bytes += s[i].code.toByte()
                i++
            }
            return bytes.toByteArray().decodeToString()
        }
    }
}

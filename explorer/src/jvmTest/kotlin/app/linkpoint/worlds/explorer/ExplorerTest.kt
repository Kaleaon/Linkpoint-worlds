package app.linkpoint.worlds.explorer

import app.linkpoint.worlds.directory.EntryKind
import app.linkpoint.worlds.directory.InviteLink
import app.linkpoint.worlds.directory.JoinResult
import app.linkpoint.worlds.format.Author
import app.linkpoint.worlds.format.ClassicSpec
import app.linkpoint.worlds.format.LpWorldPackage
import app.linkpoint.worlds.format.OarImporter
import app.linkpoint.worlds.format.Spawn
import app.linkpoint.worlds.format.WorldKind
import app.linkpoint.worlds.format.WorldManifest
import app.linkpoint.worlds.format.WorldObject
import app.linkpoint.worlds.format.WorldScene
import java.io.File
import java.nio.file.Files

private var passed = 0
private var failed = 0

private fun check(name: String, cond: Boolean, detail: String = "") {
    if (cond) {
        passed++
        println("  [ok] $name")
    } else {
        failed++
        println("  [FAIL] $name $detail")
    }
}

private fun syntheticWorld(): LpWorldPackage = LpWorldPackage(
    manifest = WorldManifest(
        id = "explorer-test-world",
        kind = WorldKind.CLASSIC,
        title = "Explorer Test World",
        description = "Synthetic world for the A4 explorer harness",
        tags = listOf("test"),
        author = Author(name = "Tester"),
        spawn = Spawn(listOf(128.0, 128.0, 25.0), listOf(129.0, 128.0, 25.0)),
        classic = ClassicSpec(),
    ),
    scene = WorldScene(
        objects = listOf(
            WorldObject(id = "obj-1", name = "Cube", position = listOf(128.0, 128.0, 24.0)),
        ),
    ),
)

fun main() {
    println("explorer harness")
    val tmp = Files.createTempDirectory("explorer-test").toFile()
    try {
        val homeA = ExplorerHome(File(tmp, "a"))
        val homeB = ExplorerHome(File(tmp, "b"))

        // -- add .lpworld ------------------------------------------------------
        val lpFile = File(tmp, "world.lpworld").apply { writeBytes(syntheticWorld().toBytes()) }
        val (added, _) = homeA.add(lpFile)
        check("add .lpworld catalogs it", added.entryKind == EntryKind.LPWORLD_PACKAGE)
        check("package copied into library", homeA.packageFile(added).isFile)
        check("catalog lists it", homeA.load().entries.size == 1)
        check("search finds it", homeA.load().search("explorer").size == 1)

        // -- add .oar (synthetic export; real OpenSim .oar still owed) ---------
        val (oarBytes, _) = OarImporter.exportOar(syntheticWorld())
        val oarFile = File(tmp, "imported_world.oar").apply { writeBytes(oarBytes) }
        val (oarEntry, oarNote) = homeA.add(oarFile)
        check("add .oar converts and catalogs", oarEntry.entryKind == EntryKind.LPWORLD_PACKAGE)
        check(".oar import reports losses explicitly", "loss report" in oarNote)
        check("bad extension refused",
            runCatching { homeA.add(File(tmp, "nope.txt").apply { writeText("x") }) }.isFailure)

        // -- grid bookmark beside local worlds ---------------------------------
        val grid = homeA.addGrid("OSgrid", "http://login.osgrid.org/", "Wright Plaza")
        check("grid bookmark cataloged", grid.entryKind == EntryKind.LIVE_GRID)
        check("catalog mixes packages and bookmarks", homeA.load().entries.size == 3)

        // -- rename / remove -----------------------------------------------------
        val renamed = homeA.rename(oarEntry.entryId, "Imported Renamed")
        check("rename sticks", homeA.load().find(oarEntry.entryId)?.title == "Imported Renamed")
        check("rename bumps version", renamed.version == oarEntry.version + 1)
        homeA.remove(oarEntry.entryId)
        check("remove drops entry and package file",
            homeA.load().find(oarEntry.entryId) == null && !homeA.packageFile(oarEntry).exists())

        // -- host on A, join from B by invite link (the A4 done-when, loopback) --
        val (host, link) = homeA.host(added.entryId, inviteCode = "guest-code")
        try {
            check("invite link carries host/port/code",
                link.host == "127.0.0.1" && link.port == 18805 && link.code == "guest-code")
            val wrong = homeB.join(InviteLink.parse(link.copy(code = "nope").render()))
            check("join with wrong code refused", wrong is JoinResult.Refused, "got $wrong")
            check("refused join catalogs nothing", homeB.load().entries.isEmpty())

            val joined = homeB.join(InviteLink.parse(link.render()))
            check("join with invite link accepted", joined is JoinResult.Accepted, "got $joined")
            if (joined is JoinResult.Accepted) {
                check("join yields viewer grid destination",
                    joined.loginUri == "http://127.0.0.1:18805/login" && joined.gridName.isNotEmpty())
                check("joined world recorded in guest catalog",
                    homeB.load().find(joined.entry.entryId)?.entryKind == EntryKind.LAN_INVITE)
            }
            val catalogText = File(homeB.root, "directory.json").readText()
            check("invite code never persisted in catalog", "guest-code" !in catalogText)
        } finally {
            host.close()
        }
    } finally {
        tmp.deleteRecursively()
    }

    println("explorer: $passed passed, $failed failed")
    if (failed > 0) kotlin.system.exitProcess(1)
}

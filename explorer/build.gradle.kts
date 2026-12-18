// explorer: standalone app seed (Track A4). Kotlin/JVM CLI today over
// world-format + world-host + world-directory sources; the GUI shell
// (linkpoint-design Ktheme, map tiles, preview) comes later. The
// dependency-free gate is verify.sh (kotlinc + harness on fixed
// port 18805).
plugins {
    kotlin("jvm")
    application
}

dependencies {
    implementation(project(":world-format"))
    implementation(project(":world-host"))
    implementation(project(":world-directory"))
}

application {
    mainClass.set("app.linkpoint.worlds.explorer.ExplorerKt")
}

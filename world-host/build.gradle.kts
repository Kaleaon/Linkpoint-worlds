// world-host: Kotlin/JVM today, KMP-shaped sources (same pattern as
// world-format). commonMain holds pure config/terrain model; jvmMain holds
// the wire layer + HTTP/UDP server + CLI. The dependency-free gate is
// verify.sh (kotlinc + test harness on fixed port 18805).
plugins {
    kotlin("jvm")
    application
}

dependencies {
    implementation(project(":world-format"))
}

application {
    mainClass.set("app.linkpoint.worlds.host.WorldHostKt")
}

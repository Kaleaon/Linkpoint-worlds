// world-directory: Kotlin/JVM today, KMP-shaped sources (same pattern as
// world-format/world-host). commonMain holds the catalog model + invite
// link; jvmMain holds the local file store + HTTP announce/join client.
// The dependency-free gate is verify.sh (kotlinc + harness on fixed
// port 18805).
plugins {
    kotlin("jvm")
}

dependencies {
    implementation(project(":world-format"))
    testImplementation(project(":world-host"))
}

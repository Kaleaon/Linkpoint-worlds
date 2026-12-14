// world-directory: Kotlin/JVM today, KMP-shaped sources (same pattern as
// world-format/world-host). commonMain holds the catalog model + invite
// link; jvmMain holds the local file store + HTTP announce/join client.
// The dependency-free gate is verify.sh (kotlinc + harness on fixed
// port 18805).
plugins {
    kotlin("jvm") version "2.4.0"
}

kotlin {
    jvmToolchain(21)
    sourceSets {
        main {
            kotlin.srcDirs(
                "src/commonMain/kotlin",
                "src/jvmMain/kotlin",
                "../world-format/src/commonMain/kotlin",
                "../world-format/src/jvmMain/kotlin",
            )
        }
        test {
            kotlin.srcDirs("src/jvmTest/kotlin")
        }
    }
}

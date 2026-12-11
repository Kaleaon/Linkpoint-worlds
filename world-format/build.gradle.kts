// world-format: Kotlin/JVM today, KMP-shaped sources.
//
// The code is split commonMain (pure Kotlin, zero dependencies: manifest,
// scene, JSON, validator) / jvmMain (zip + tar.gz IO) / jvmTest so the KMP
// step is a plugin swap, not a rewrite: replace kotlin("jvm") with
// kotlin("multiplatform"), declare jvm()/androidTarget()/iosArm64() etc.,
// and the source sets already line up. Until a shell actually consumes a
// non-JVM target, JVM-only keeps the build honest and download-light.
// The dependency-free gate is verify.sh (kotlinc + test harness).
plugins {
    kotlin("jvm") version "2.4.0"
}

kotlin {
    jvmToolchain(21)
    sourceSets {
        main {
            kotlin.srcDirs("src/commonMain/kotlin", "src/jvmMain/kotlin")
        }
        test {
            kotlin.srcDirs("src/jvmTest/kotlin")
        }
    }
}

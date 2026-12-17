// world-format: Kotlin/JVM today, KMP-shaped sources.
//
// The code is split commonMain (pure Kotlin, zero dependencies: manifest,
// scene, JSON, validator) / jvmMain (zip + tar.gz IO) / jvmTest so the KMP
// step is a plugin swap, not a rewrite: replace kotlin("jvm") with
// kotlin("multiplatform"), declare jvm()/androidTarget()/iosArm64() etc.,
// and the source sets already line up. Until a shell actually consumes a
// non-JVM target, JVM-only keeps the build honest and download-light.
// The dependency-free gate is verify.sh (kotlinc + test harness).
import org.gradle.language.base.plugins.LifecycleBasePlugin

plugins {
    kotlin("jvm") version "2.4.21"
}

repositories {
    mavenCentral()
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

val verifyFormat by tasks.registering(JavaExec::class) {
    group = LifecycleBasePlugin.VERIFICATION_GROUP
    description = "Runs the dependency-free WorldFormatTest harness."
    classpath = sourceSets["test"].runtimeClasspath
    mainClass.set("app.linkpoint.worlds.format.WorldFormatTestKt")
}

tasks.named("check") {
    dependsOn(verifyFormat)
}

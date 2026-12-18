// world-host: Kotlin/JVM today, KMP-shaped sources (same pattern as
// world-format). commonMain holds pure config/terrain model; jvmMain holds
// the wire layer + HTTP/UDP server + CLI. The dependency-free gate is
// verify.sh (kotlinc + test harness on fixed port 18805).
import org.gradle.language.base.plugins.LifecycleBasePlugin

plugins {
    kotlin("jvm") version "2.4.21"
    application
}

repositories {
    mavenCentral()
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

application {
    mainClass.set("app.linkpoint.worlds.host.WorldHostKt")
}

val verifyHost by tasks.registering(JavaExec::class) {
    group = LifecycleBasePlugin.VERIFICATION_GROUP
    description = "Runs the dependency-free WorldHostTest harness."
    classpath = sourceSets["test"].runtimeClasspath
    mainClass.set("app.linkpoint.worlds.host.WorldHostTestKt")
    jvmArgs("-Djava.net.preferIPv4Stack=true")
}

tasks.named("check") {
    dependsOn(verifyHost)
}

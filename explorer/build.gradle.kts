// explorer: standalone app seed (Track A4). Kotlin/JVM CLI today over
// world-format + world-host + world-directory sources; the GUI shell
// (linkpoint-design Ktheme, map tiles, preview) comes later. The
// dependency-free gate is verify.sh (kotlinc + harness on fixed
// port 18805).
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
                "src/jvmMain/kotlin",
                "../world-format/src/commonMain/kotlin",
                "../world-format/src/jvmMain/kotlin",
                "../world-host/src/commonMain/kotlin",
                "../world-host/src/jvmMain/kotlin",
                "../world-directory/src/commonMain/kotlin",
                "../world-directory/src/jvmMain/kotlin",
            )
        }
        test {
            kotlin.srcDirs("src/jvmTest/kotlin")
        }
    }
}

application {
    mainClass.set("app.linkpoint.worlds.explorer.ExplorerKt")
}

val verifyExplorer by tasks.registering(JavaExec::class) {
    group = LifecycleBasePlugin.VERIFICATION_GROUP
    description = "Runs the dependency-free ExplorerTest harness."
    classpath = sourceSets["test"].runtimeClasspath
    mainClass.set("app.linkpoint.worlds.explorer.ExplorerTestKt")
    jvmArgs("-Djava.net.preferIPv4Stack=true")
}

tasks.named("check") {
    dependsOn(verifyExplorer)
}

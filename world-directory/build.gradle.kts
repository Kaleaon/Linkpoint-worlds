// world-directory: Kotlin/JVM today, KMP-shaped sources (same pattern as
// world-format/world-host). commonMain holds the catalog model + invite
// link; jvmMain holds the local file store + HTTP announce/join client.
// The dependency-free gate is verify.sh (kotlinc + harness on fixed
// port 18805).
import org.gradle.language.base.plugins.LifecycleBasePlugin

plugins {
    kotlin("jvm")
}

dependencies {
    implementation(project(":world-format"))
    testImplementation(project(":world-host"))
}

val verifyDirectory by tasks.registering(JavaExec::class) {
    group = LifecycleBasePlugin.VERIFICATION_GROUP
    description = "Runs the dependency-free DirectoryTest harness."
    classpath = sourceSets["test"].runtimeClasspath
    mainClass.set("app.linkpoint.worlds.directory.DirectoryTestKt")
    jvmArgs("-Djava.net.preferIPv4Stack=true")
}

tasks.named("check") {
    dependsOn(verifyDirectory)
}

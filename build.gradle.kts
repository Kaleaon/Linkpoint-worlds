import org.jetbrains.kotlin.gradle.dsl.KotlinJvmProjectExtension

plugins {
    kotlin("jvm") version "2.4.21" apply false
}

subprojects {
    pluginManager.withPlugin("org.jetbrains.kotlin.jvm") {
        repositories {
            mavenCentral()
        }

        extensions.configure<KotlinJvmProjectExtension> {
            jvmToolchain(21)
            sourceSets {
                named("main") {
                    val mainDirs =
                        listOf("src/commonMain/kotlin", "src/jvmMain/kotlin")
                            .filter { project.file(it).isDirectory }
                    if (mainDirs.isNotEmpty()) {
                        kotlin.srcDirs(mainDirs)
                    }
                }
                named("test") {
                    val testDirs =
                        listOf("src/jvmTest/kotlin")
                            .filter { project.file(it).isDirectory }
                    if (testDirs.isNotEmpty()) {
                        kotlin.srcDirs(testDirs)
                    }
                }
            }
        }
    }
}

pluginManagement {
    repositories {
        gradlePluginPortal()
        mavenCentral()
    }
}

rootProject.name = "linkpoint-worlds"

include(
    ":world-format",
    ":world-host",
    ":world-directory",
    ":explorer",
)

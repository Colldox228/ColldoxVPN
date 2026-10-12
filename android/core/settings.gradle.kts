// Standalone build: pure Kotlin/JVM logic shared by the Android app.
// Builds without the Android SDK: `gradle test` (or ../gradlew -p core test).
pluginManagement {
    repositories {
        gradlePluginPortal()
        mavenCentral()
    }
}
dependencyResolutionManagement {
    repositories { mavenCentral() }
}
rootProject.name = "core"

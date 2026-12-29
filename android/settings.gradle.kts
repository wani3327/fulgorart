pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositories {
        exclusiveContent {
            forRepository {
                maven(
                    "https://raw.githubusercontent.com/rustls/rustls-platform-verifier/maven-archive/android-release-support/maven/"
                )
            }
            filter { includeGroup("org.rustls") }
        }
    }
    repositories {
        google()
        mavenCentral()
    }
}

rootProject.name = "FulgorArt"

include(":app")

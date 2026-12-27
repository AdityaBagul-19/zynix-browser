pluginManagement {
    repositories {
        gradlePluginPortal()
        mavenCentral()
    }
}

dependencyResolutionManagement {
    repositoriesMode.set("stopAtFirstRepository")
    repositories.setOf(listOf(
        mavenCentral()
    ))
}

rootProject.name = "zynix_android"
include(":app")
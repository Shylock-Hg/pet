plugins {
    id("com.android.application")
}

android {
    namespace = "me.shylock.pet"
    compileSdk = 35

    defaultConfig {
        applicationId = "me.shylock.pet"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
        ndk {
            // Build with scripts/build-android.sh (cargo-ndk); Gradle packages
            // the resulting libraries from src/main/jniLibs.
            abiFilters += listOf("arm64-v8a", "x86_64")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
        }
    }

    sourceSets["main"].jniLibs.srcDirs("src/main/jniLibs")
}

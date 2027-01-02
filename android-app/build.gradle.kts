plugins {
    id("com.android.application") version "9.5.3"
    id("org.jetbrains.kotlin.plugin.compose") version "2.4.21"
}

buildscript {
    dependencies {
        // The Kotlin that comes with the Android plugin must match the Compose compiler.
        classpath("org.jetbrains.kotlin:kotlin-gradle-plugin:2.4.21")
    }
}

android {
    namespace = "sh.workers.clipsync"
    compileSdk {
        version = release(37) { minorApiLevel = 1 }
    }

    defaultConfig {
        applicationId = "sh.workers.clipsync"
        minSdk = 29
        targetSdk = 36
        versionName = providers.gradleProperty("clipsync.version").getOrElse("0.0.0")
        versionCode = providers.gradleProperty("clipsync.versionCode").getOrElse("1").toInt()
    }

    // Every build needs the same signature, or Android refuses the update. The key is public on
    // purpose: the agent trusts only the app that ctl.sh compared with the one in the module.
    signingConfigs.create("shared") {
        storeFile = file("clipsync.p12")
        storePassword = "clipsync"
        keyAlias = "clipsync"
        keyPassword = "clipsync"
    }

    buildTypes.named("release") {
        isMinifyEnabled = true
        isShrinkResources = true
        signingConfig = signingConfigs["shared"]
        proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"))
    }

    buildFeatures.compose = true
    dependenciesInfo.includeInApk = false
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2026.12.00"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.activity:activity-compose:1.13.1")
    implementation("androidx.camera:camera-camera2:1.7.0")
    implementation("androidx.camera:camera-lifecycle:1.7.0")
    implementation("androidx.camera:camera-view:1.7.0")
    implementation("com.google.zxing:core:3.5.3")
}

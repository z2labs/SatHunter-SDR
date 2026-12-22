import java.time.Instant
import java.time.temporal.ChronoUnit

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

val gitRev: String = providers.exec { commandLine("git", "rev-parse", "--short=7", "HEAD"); isIgnoreExitValue = true }
    .standardOutput.asText.getOrElse("unknown").trim().ifEmpty { "unknown" }

android {
    namespace = "io.z2labs.sathunter"
    compileSdk = 36
    // CI passes the NDK the Rust core was built with (strip + native symbol tables for Play)
    System.getenv("ANDROID_NDK_VERSION")?.takeIf { it.isNotBlank() }?.let { ndkVersion = it }
    defaultConfig {
        applicationId = "io.z2labs.sathunter"
        minSdk = 26
        targetSdk = 36
        // CI: versionCode grows with every build (so a newer APK always installs over an older
        // one, which the in-app updater needs), versionName is the release tag without the "v"
        versionCode = System.getenv("VERSION_CODE")?.toIntOrNull() ?: 10
        versionName = System.getenv("VERSION_NAME")?.takeIf { it.isNotBlank() } ?: "0.2.0-dev"
        buildConfigField("String", "GIT_REV", "\"$gitRev\"")
        val buildTime = Instant.now().truncatedTo(ChronoUnit.SECONDS).toString()
        buildConfigField("String", "BUILD_TIME", "\"$buildTime\"")
        ndk { abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64") }
    }
    // Two builds from one source: "github" (the APK on the GitHub releases, updates itself from
    // there; the lab uses it) and "play" (Google Play: no self-update, which Play forbids, and a
    // random lab link PIN)
    flavorDimensions += "store"
    productFlavors {
        create("github") {
            dimension = "store"
            buildConfigField("boolean", "SELF_UPDATE", "true")
        }
        create("play") {
            dimension = "store"
            buildConfigField("boolean", "SELF_UPDATE", "false")
        }
    }
    buildFeatures {
        compose = true
        buildConfig = true
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
    // Release key from CI secrets (ANDROID_KEYSTORE_B64 / ANDROID_KEYSTORE_PASSWORD): every APK
    // gets the same signature, so a new build installs over the old one. Without it (forks,
    // local builds) the debug key is used.
    val releaseKs = System.getenv("ANDROID_KEYSTORE_FILE")?.let { file(it) }?.takeIf { it.exists() }
    signingConfigs {
        if (releaseKs != null) create("release") {
            storeFile = releaseKs
            storePassword = System.getenv("ANDROID_KEYSTORE_PASSWORD")
            keyAlias = System.getenv("ANDROID_KEY_ALIAS") ?: "sathunter"
            keyPassword = System.getenv("ANDROID_KEYSTORE_PASSWORD")
        }
    }
    buildTypes {
        release {
            // R8: shrink and obfuscate the Kotlin/Java side (Play's DEX optimization check). The DSP
            // is the Rust library and is not touched; the JNI entry points stay (proguard-rules.pro).
            // The bundle carries the R8 mapping and the native symbol tables, so Play can
            // deobfuscate and symbolicate crash reports.
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            ndk { debugSymbolLevel = "SYMBOL_TABLE" }
            signingConfig = signingConfigs.getByName(if (releaseKs != null) "release" else "debug")
        }
    }
    packaging { jniLibs { useLegacyPackaging = false } }
}

dependencies {
    val bom = platform("androidx.compose:compose-bom:2024.12.01")
    implementation(bom)
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.8.7")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.8.7")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")
}

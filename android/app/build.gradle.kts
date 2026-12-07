plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
    id("org.jetbrains.kotlin.plugin.serialization")
}

android {
    namespace = "dev.orbit.companion"
    compileSdk = 34

    defaultConfig {
        applicationId = "dev.orbit.companion"
        // 26 keeps adaptive icons pure-XML. The target device is API 33.
        minSdk = 26
        targetSdk = 34
        versionCode = 1
        versionName = "0.1.0"
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = signingConfigs.getByName("debug")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
    buildFeatures { compose = true }
}

dependencies {
    implementation("androidx.core:core-ktx:1.13.1")
    implementation("androidx.activity:activity-compose:1.9.2")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.6")
    implementation("androidx.lifecycle:lifecycle-service:2.8.6")
    implementation(platform("androidx.compose:compose-bom:2024.09.02"))
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("org.jetbrains.kotlinx:kotlinx-serialization-json:1.7.3")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")
    // The fingerprint gate for unlocking the laptop. `androidx.biometric` rather than the framework
    // `BiometricPrompt` because only the AndroidX one exposes the CryptoObject flow uniformly across
    // versions — and a signature made *inside* the biometric transaction is the whole security
    // property here, not the "did it succeed" boolean.
    implementation("androidx.biometric:biometric:1.1.0")

    // ── Tests ────────────────────────────────────────────────────────────────
    //
    // The first JVM tests in this module, added 2026-08-27 after a slider bug that was invisible in the
    // code and unmistakable on the device: the width was read before layout, so every touch mapped to
    // 100%. The arithmetic that produced that is a pure function, and a pure function is exactly the
    // half that can be pinned down without a phone in the loop.
    //
    // Deliberately plain JUnit and no Robolectric or Compose test rule. What is worth testing here is
    // the mapping, not the framework; pulling in an Android-shaped test runtime to check a division
    // would cost minutes per run and buy nothing.
    testImplementation("junit:junit:4.13.2")
    debugImplementation("androidx.compose.ui:ui-tooling")
}

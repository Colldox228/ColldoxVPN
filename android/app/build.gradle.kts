plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
    id("org.jetbrains.kotlin.plugin.serialization")
}

val appName = providers.gradleProperty("nyqorix.appName").getOrElse("Nyqorix VPN")
val telegramHandle = providers.gradleProperty("nyqorix.telegramHandle").getOrElse("Nyqorix_vpn")
val telegramName = providers.gradleProperty("nyqorix.telegramName").getOrElse("Nyqorix Network")
// Account links: checked here so that a typo fails the build instead of producing a broken link
// (the values also go into Java string literals in BuildConfig).
val botUsername = providers.gradleProperty("nyqorix.botUsername").getOrElse("Nyqorix_vpn").trim().removePrefix("@")
require(Regex("^[A-Za-z][A-Za-z0-9_]{3,31}$").matches(botUsername)) {
    "nyqorix.botUsername must be a Telegram username (letters, digits, _), got '$botUsername'"
}
val portalUrl = providers.gradleProperty("nyqorix.portalUrl").getOrElse("").trim()
require(portalUrl.isEmpty() || Regex("^https://[A-Za-z0-9.-]+(:[0-9]{1,5})?(/[A-Za-z0-9._~%/-]*)?$").matches(portalUrl)) {
    "nyqorix.portalUrl must be empty or an https:// URL without query, got '$portalUrl'"
}

android {
    namespace = "com.nyqorix.app"
    compileSdk = 35

    defaultConfig {
        applicationId = providers.gradleProperty("nyqorix.applicationId").getOrElse("com.nyqorix.vpn")
        minSdk = 26
        targetSdk = 35
        versionCode = providers.gradleProperty("nyqorix.versionCode").getOrElse("1").toInt()
        versionName = providers.gradleProperty("nyqorix.versionName").getOrElse("0.1.0")
        resValue("string", "app_name", appName)
        buildConfigField("String", "PRODUCT_NAME", "\"$appName\"")
        buildConfigField("String", "TELEGRAM_HANDLE", "\"$telegramHandle\"")
        buildConfigField("String", "TELEGRAM_NAME", "\"$telegramName\"")
        buildConfigField("String", "BOT_USERNAME", "\"$botUsername\"")
        buildConfigField("String", "PORTAL_URL", "\"$portalUrl\"")
        buildConfigField("int", "NQX_REVISION", "1")
        buildConfigField("int", "PROFILE_VERSION", "1")
    }

    // Release signing from environment variables (CI secrets); unsigned otherwise.
    val ksPath = System.getenv("NYQORIX_KEYSTORE")
    if (ksPath != null) {
        signingConfigs {
            create("release") {
                storeFile = file(ksPath)
                storePassword = System.getenv("NYQORIX_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("NYQORIX_KEY_ALIAS")
                keyPassword = System.getenv("NYQORIX_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            if (ksPath != null) signingConfig = signingConfigs.getByName("release")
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

    packaging {
        // wireguard-go and the optional NQX library are loaded with System.loadLibrary.
        jniLibs { useLegacyPackaging = true }
    }

    testOptions { unitTests.isReturnDefaultValues = true }
}

kotlin {
    compilerOptions { jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17) }
}

dependencies {
    implementation("com.nyqorix:core:0.1.0")

    val composeBom = platform("androidx.compose:compose-bom:2024.12.01")
    implementation(composeBom)
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-core")
    implementation("androidx.compose.ui:ui-tooling-preview")
    debugImplementation("androidx.compose.ui:ui-tooling")

    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.8.7")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.8.7")
    implementation("androidx.navigation:navigation-compose:2.8.5")

    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")
    implementation("org.jetbrains.kotlinx:kotlinx-serialization-json:1.8.1")

    // Stable transport: the official WireGuard tunnel library (wireguard-go).
    implementation("com.wireguard.android:tunnel:1.0.20250531")
    // QR code scanning for profile import.
    implementation("com.journeyapps:zxing-android-embedded:4.3.0")

    testImplementation("junit:junit:4.13.2")
}

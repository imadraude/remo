import org.jetbrains.kotlin.gradle.dsl.JvmTarget
import java.io.File
import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

val signingProps = Properties().apply {
    val file = rootProject.file("signing.properties")
    if (file.exists()) {
        file.inputStream().use { load(it) }
    }
}

android {
    namespace = "dev.remo"
    compileSdk = 35
    ndkVersion = "28.2.13676358"

    defaultConfig {
        applicationId = "dev.remo.app"
        minSdk = 29
        targetSdk = 35
        versionCode = 2
        versionName = "0.1.1"

        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    signingConfigs {
        create("release") {
            val envKs = System.getenv("REMO_KEYSTORE_PATH")
            val propKs = signingProps.getProperty("storeFile")
            val ksPath = envKs ?: propKs
            if (!ksPath.isNullOrBlank()) {
                val ksFile = if (File(ksPath).isAbsolute) File(ksPath) else rootProject.file(ksPath)
                if (!ksFile.exists()) {
                    if (!envKs.isNullOrBlank()) {
                        error("REMO_KEYSTORE_PATH points to missing file: $ksPath")
                    }
                    logger.warn("signing.properties storeFile does not exist: $ksPath")
                } else {
                    val sPass = System.getenv("REMO_KEYSTORE_PASSWORD")
                        ?: signingProps.getProperty("storePassword")
                    val kAlias = System.getenv("REMO_KEY_ALIAS")
                        ?: signingProps.getProperty("keyAlias")
                    val kPass = System.getenv("REMO_KEY_PASSWORD")
                        ?: signingProps.getProperty("keyPassword")
                    if (sPass.isNullOrBlank() || kAlias.isNullOrBlank() || kPass.isNullOrBlank()) {
                        error("Release keystore configured, but password/alias env vars or signing.properties values are missing.")
                    }
                    storeFile = ksFile
                    storePassword = sPass
                    keyAlias = kAlias
                    keyPassword = kPass
                }
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
            val rel = signingConfigs.getByName("release")
            val requireSigning = System.getenv("REQUIRE_RELEASE_SIGNING") == "true"
            signingConfig = if (rel.storeFile != null) {
                rel
            } else if (requireSigning) {
                error("REQUIRE_RELEASE_SIGNING=true, but no release keystore is configured.")
            } else {
                logger.warn("WARNING: Release APK is falling back to the DEBUG keystore.")
                signingConfigs.getByName("debug")
            }
        }
        debug {
            applicationIdSuffix = ".debug"
        }
    }

    buildFeatures {
        compose = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    packaging {
        jniLibs {
            useLegacyPackaging = false
        }
        resources {
            excludes += "/META-INF/{AL2.0,LGPL2.1}"
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget.set(JvmTarget.JVM_17)
    }
}

dependencies {
    val composeBom = platform("androidx.compose:compose-bom:2024.06.00")
    implementation(composeBom)
    implementation("androidx.core:core-ktx:1.13.1")
    implementation("androidx.activity:activity-compose:1.9.1")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.4")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-graphics")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.8.1")
}

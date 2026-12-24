plugins {
    // Kotlin comes with the Android plugin.
    id("com.android.application")
}

android {
    namespace = "io.github.irori_org.app"
    compileSdk = 37

    defaultConfig {
        // Permanent once an APK is public: Android treats another id as another app.
        applicationId = "io.github.irori_org.app"
        minSdk = 29
        // At 37, Android asks the person before an app may use the home's network. Going there
        // needs that question on the setup screen first.
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    lint {
        warningsAsErrors = true
        // A newer library or Android version coming out must not fail an unchanged build.
        disable += setOf("GradleDependency", "NewerVersionAvailable", "AndroidGradlePluginVersion", "OldTargetApi")
    }
}

dependencies {
    implementation("androidx.activity:activity-ktx:1.13.1")
    implementation("androidx.core:core-ktx:1.20.0")
    testImplementation("junit:junit:4.13.2")
}

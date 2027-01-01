plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.droidwin.arm64"
    compileSdk = 36

    defaultConfig {
        applicationId = "com.droidwin.arm64"
        minSdk = 26
        targetSdk = 36
        versionCode = 3
        versionName = "1.0.1"
        ndk { abiFilters += listOf("arm64-v8a") }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }

    packaging { jniLibs.useLegacyPackaging = false }
}

// 编译前构建 Rust/JNI so，确保 APK 内含 arm64-v8a 原生引擎。
tasks.register<Exec>("buildRustNative") {
    workingDir(rootProject.projectDir)
    val isWindows = System.getProperty("os.name").lowercase().contains("windows")
    if (isWindows) {
        commandLine("cmd", "/c", "scripts\\build_native.bat")
    } else {
        commandLine("bash", "scripts/build_native.sh")
    }
}
tasks.named("preBuild").configure { dependsOn("buildRustNative") }

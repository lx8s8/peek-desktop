plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

val appVersionName = providers.gradleProperty("peekVersionName").orElse("0.6.0")
val appVersionCode = providers.gradleProperty("peekVersionCode").map { it.toInt() }.orElse(600)

android {
    namespace = "dev.peek.companion.vpn"
    compileSdk = 35

    defaultConfig {
        applicationId = "dev.peek.companion.vpn"
        minSdk = 24
        targetSdk = 35
        versionCode = appVersionCode.get()
        versionName = appVersionName.get()

        ndk {
            abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64")
        }
    }

    buildTypes {
        release {
            // 使用 Android 标准测试密钥签名，保证下载 APK 后可直接安装调试（与桌面端无证书分发策略一致）。
            signingConfig = signingConfigs.getByName("debug")
            isMinifyEnabled = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    packaging {
        jniLibs {
            useLegacyPackaging = true
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
    }
}

dependencies {
    // 零冗余 UI 依赖，保持极小 APK 体积与最快构建速度
}

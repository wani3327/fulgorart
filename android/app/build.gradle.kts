plugins {
    id("com.android.application") version "8.9.2"
    id("org.jetbrains.kotlin.android") version "2.1.20"
    id("org.jetbrains.kotlin.plugin.compose") version "2.1.20"
}

android {
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    namespace = "art.fulgor.app"
    compileSdk = 35
    defaultConfig {
        applicationId = "art.fulgor.app"
        minSdk = 28
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        targetSdk = 35
        ndk { abiFilters += providers.gradleProperty("abi").orElse("arm64-v8a").get() }
        versionCode = 1
        versionName = "0.1.0"
    }
    packaging { jniLibs { pickFirsts += "**/libc++_shared.so" } }
    buildFeatures { compose = true }
    sourceSets["main"].jniLibs.srcDir("build/native")
}

dependencies {
    implementation("org.rustls:rustls-platform-verifier:0.2.0")
    if (providers.gradleProperty("abi").orNull == "x86_64") {
        implementation("com.moizhassan.ffmpeg:ffmpeg-kit-16kb:6.1.1")
    } else {
        implementation("io.github.maitrungduc1410:ffmpeg-kit-min:9.0.2")
    }
    androidTestImplementation("androidx.test:runner:1.6.2")
    androidTestImplementation("androidx.test.ext:junit:1.2.1")
    implementation(platform("androidx.compose:compose-bom:2025.04.01"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.activity:activity-compose:1.10.1")
    implementation("androidx.work:work-runtime-ktx:2.10.1")
    implementation("androidx.documentfile:documentfile:1.0.1")
    implementation("io.coil-kt:coil-compose:2.7.0")
    implementation("com.microsoft.onnxruntime:onnxruntime-android:1.24.3")
}

kotlin { compilerOptions { jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17) } }

val abi = providers.gradleProperty("abi").orElse("arm64-v8a")
val rustProfile = providers.gradleProperty("rustProfile").orElse("release")
val rustBuild by
    tasks.registering(Exec::class) {
        workingDir(rootProject.projectDir)
        commandLine("bash", "build-rust.sh", abi.get(), rustProfile.get())
    }

tasks.named("preBuild") { dependsOn(rustBuild) }

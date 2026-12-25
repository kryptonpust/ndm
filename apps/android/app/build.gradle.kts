import javax.inject.Inject
import org.gradle.process.ExecOperations

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
}

val repoRoot: File = rootDir.parentFile.parentFile
val wantedAbis = providers.gradleProperty("ndm.abis").orElse("arm64-v8a,armeabi-v7a,x86_64")

/** `-Pndm.some.name=...`, or else the environment's `NDM_SOME_NAME`. */
fun setting(name: String, default: String): String =
    providers.gradleProperty(name)
        .orElse(providers.environmentVariable(name.replace('.', '_').uppercase()))
        .orNull?.ifBlank { null } ?: default

// -Pndm.ads=false leaves out the ad and everything of Google's that comes with it.
val ads = when (val value = setting("ndm.ads", "true")) {
    "true" -> true
    "false" -> false
    else -> throw GradleException("ndm.ads must be true or false, not \"$value\"")
}

/** `version = "..."` of a package in the workspace's Cargo.lock. */
fun lockedVersion(crate: String): String {
    val lines = File(repoRoot, "Cargo.lock").readLines()
    val at = lines.indexOf("name = \"$crate\"")
    check(at >= 0) { "$crate is not in Cargo.lock" }
    return lines[at + 1].substringAfter('"').substringBefore('"')
}

android {
    namespace = "dev.ndm.android"
    compileSdk {
        version = release(36) { minorApiLevel = 1 }
    }
    buildToolsVersion = "36.1.0"
    ndkVersion = "29.0.14033849"

    defaultConfig {
        applicationId = "io.github.kryptonpust.ndm"
        // MediaStore.Downloads, which needs no storage permission, came with Android 10.
        minSdk = 29
        targetSdk = 36
        versionCode = 1
        versionName = "0.0.1"
        // JNA comes with every ABI there ever was.
        ndk { abiFilters += wantedAbis.get().split(',').map { it.trim() } }
        if (ads) {
            // Google's public test ads, which earn nothing. The real ones come from
            // NDM_ADMOB_APP, NDM_ADMOB_UNIT (the bar) and NDM_ADMOB_CARD (the details page).
            manifestPlaceholders["admobApp"] = setting("ndm.admob.app", "ca-app-pub-3940256099942544~3347511713")
            val unit = setting("ndm.admob.unit", "ca-app-pub-3940256099942544/2247696110")
            buildConfigField("String", "AD_UNIT", "\"$unit\"")
            val card = setting("ndm.admob.card", "ca-app-pub-3940256099942544/1044960115")
            buildConfigField("String", "AD_UNIT_CARD", "\"$card\"")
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
    buildTypes {
        debug {
            // The Rust code is always built with the workspace's `dist` profile.
            isJniDebuggable = false
        }
        release {
            isMinifyEnabled = false
        }
    }
    sourceSets {
        // ui/Ad.kt: the ad, or nothing under the same names.
        getByName("main") { kotlin.directories += if (ads) "src/ads/java" else "src/noads/java" }
        // What the ad library is told in the manifest. The build types have no other.
        if (ads) {
            for (type in listOf("debug", "release")) {
                getByName(type) { manifest.srcFile("src/ads/AndroidManifest.xml") }
            }
        }
    }
    lint {
        warningsAsErrors = false
        abortOnError = true
        // Newer library versions need a newer compile SDK than this build uses.
        disable += setOf("GradleDependency", "NewerVersionAvailable", "AndroidGradlePluginVersion", "OldTargetApi")
        // Matters of taste.
        disable += setOf("UseKtx", "ModifierParameter")
    }
    packaging {
        resources.excludes += "/META-INF/{AL2.0,LGPL2.1}"
    }
}

/** The engine for every ABI, built with cargo-ndk. Cargo itself knows what is up to date. */
abstract class CargoNdk @Inject constructor(private val exec: ExecOperations) : DefaultTask() {
    @get:Internal abstract val workspace: DirectoryProperty
    @get:Internal abstract val ndk: Property<String>
    @get:Input abstract val abis: Property<String>
    @get:OutputDirectory abstract val out: DirectoryProperty

    @TaskAction
    fun build() {
        out.get().asFile.apply { deleteRecursively(); mkdirs() }
        exec.exec {
            workingDir(workspace)
            environment("ANDROID_NDK_HOME", ndk.get())
            val targets = abis.get().split(',').flatMap { listOf("-t", it.trim()) }
            commandLine(
                listOf("cargo", "ndk") + targets +
                    listOf("-P", "29", "-o", out.get().asFile.path, "build", "-p", "ndm-ffi", "--profile", "dist"),
            )
        }
    }
}

/** The Kotlin side of `crates/ndm-ffi`, written from a build for this machine. */
abstract class UniffiKotlin @Inject constructor(private val exec: ExecOperations) : DefaultTask() {
    @get:Internal abstract val workspace: DirectoryProperty
    @get:OutputDirectory abstract val out: DirectoryProperty

    @TaskAction
    fun generate() {
        out.get().asFile.apply { deleteRecursively(); mkdirs() }
        val name = System.mapLibraryName("ndm_ffi")
        exec.exec {
            workingDir(workspace)
            commandLine("cargo", "build", "-p", "ndm-ffi")
        }
        exec.exec {
            workingDir(workspace)
            commandLine(
                "cargo", "run", "-p", "ndm-ffi", "--features", "bindgen", "--bin", "uniffi-bindgen", "--",
                "generate", "--library", "target/debug/$name", "--language", "kotlin", "--no-format",
                "--out-dir", out.get().asFile.path,
            )
        }
    }
}

val cargoNdk = tasks.register<CargoNdk>("cargoNdk") {
    workspace.set(repoRoot)
    abis.set(wantedAbis)
    ndk.set(androidComponents.sdkComponents.ndkDirectory.map { it.asFile.path })
    outputs.upToDateWhen { false }
}
val uniffiKotlin = tasks.register<UniffiKotlin>("uniffiKotlin") {
    workspace.set(repoRoot)
    outputs.upToDateWhen { false }
}

androidComponents {
    onVariants { variant ->
        variant.sources.jniLibs?.addGeneratedSourceDirectory(cargoNdk, CargoNdk::out)
        variant.sources.kotlin?.addGeneratedSourceDirectory(uniffiKotlin, UniffiKotlin::out)
    }
}

dependencies {
    implementation(platform(libs.compose.bom))
    implementation(libs.compose.ui)
    implementation(libs.compose.foundation)
    implementation(libs.compose.material3)
    implementation(libs.activity.compose)
    implementation(libs.lifecycle.runtime.compose)
    implementation(libs.core.ktx)
    implementation(libs.work.runtime)
    // The browser's own storage in the web view.
    implementation(libs.webkit)
    implementation(libs.coroutines.android)
    // Reading a pairing code: the camera, and the decoder on the phone itself.
    implementation(libs.camera.camera2)
    implementation(libs.camera.lifecycle)
    implementation(libs.camera.view)
    implementation(libs.zxing.core)
    // One ad below a download's details, and the consent for it.
    if (ads) {
        implementation(libs.play.services.ads)
        implementation(libs.user.messaging)
    }
    constraints {
        // The ad library asks for one so old that permission questions fail with it.
        implementation(libs.fragment)
    }
    implementation(libs.jna) { artifact { type = "aar" } }
    implementation(libs.rustls.platform.verifier) {
        version { strictly(lockedVersion("rustls-platform-verifier-android")) }
    }
    debugImplementation(libs.compose.ui.tooling)
    implementation(libs.compose.ui.tooling.preview)
    testImplementation(libs.junit)
}

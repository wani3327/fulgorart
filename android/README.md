# FulgorArt for Android

The app runs the workspace Rust engine in process through JNI. Android 9 or
later is required. The phone build targets ARM64.

## Use the app

- Open **Gallery** or **Import** to start a private SQLite library. Long-press
  an image in another app, choose **Share**, then **FulgorArt**. The sender
  needs to share the file itself. Text links alone are unsupported.
- Keep the share activity open while it copies the content. After queuing,
  WorkManager runs in the background. **Tasks** shows recent jobs, retry
  controls and a shortcut to the most recently added artwork. Shared files
  remain unchanged. Folder staging needs temporary space for an extra copy.
- Import saves original bytes and thumbnails. Images enter the tagging queue.
  In **Settings**, download WD14 SwinV2 or choose a matching ONNX and CSV
  pair. The downloader runs a test prediction before installing the pair.
  Choose **Run tagging queue** in **Tasks**. Explicit predictions accept files,
  URLs or R2 keys and support JSON Lines export. Videos use manual tags.
- Select **gallery-dl** to import an existing folder and its JSON sidecars or
  a selected dump. Source removal is opt-in and includes duplicates. The app
  checks the source against its staged copy before removing it.
- For **X likes**, configure a native X OAuth client with the callback
  `art.fulgor.app://oauth/callback`. Save the client ID in Settings. Sign in
  from Import. API charges may apply even to dry runs.

## Storage

**Local** keeps both media and SQLite in private app storage. **R2** uses a
separate on-device database with an HTTPS bucket endpoint and keys. **Remote**
runs worker commands against the configured HTTPS FulgorArt server with a
worker token. The server owns the database in that mode. Use a server with
R2 for signed media transfers. The remote worker API has no gallery.

Switching modes does not synchronize metadata. Sharing a bucket alone does
not share a database. Uninstalling deletes the phone databases, local files,
staging, credentials and models. R2 objects by themselves cannot restore a
library. Keep independent backups. Job descriptions and saved credentials
use Android Keystore. X token handling temporarily uses the Rust adapter's
private file while a login or likes job runs.

## Build on Linux x86-64

Install JDK 17, Rust stable, Android SDK platform 35, build tools 35.0.0 and
NDK 27.2.12479018. Set `ANDROID_HOME` to the Android SDK. From this directory run

```sh
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/27.2.12479018"
rustup target add aarch64-linux-android
./gradlew assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

Gradle invokes Cargo with NDK Clang, then packages the native library,
ONNX Runtime and FFmpegKit. Use `-PrustProfile=dev` for a quicker development
build. The APK uses a development signing key. For an update in place, keep
the same signing key. Desktop Cargo builds do not need an Android SDK.

For a running x86-64 emulator use

```sh
rustup target add x86_64-linux-android
./gradlew -Pabi=x86_64 -PrustProfile=dev connectedDebugAndroidTest
```

The emulator build uses an alternate FFmpegKit distribution with x86-64
libraries. The host bridge test runs with `cargo test -p fulgorart-android`.
The PC storage smoke test runs from the repository root with
`python3 tests/local_storage.py target/debug` after `cargo build --workspace`.

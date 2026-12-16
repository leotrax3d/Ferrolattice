# Ferrolattice for Android

The NativeActivity entry point runs the same Slint screens, Rust event bridge, Tokio backend and Matrix SDK as the desktop app. The Android backend uses Skia. The desktop backend retains software rendering. The first target is arm64-v8a, API 26 and later. This is a development port. Test with disposable accounts before trusting it with a real session.

## Build on Linux x86_64

Use Rust 1.96.0, JDK 21 (including javac), zip, a host C/C++ toolchain and Android SDK packages `platforms;android-35`, `build-tools;35.0.0` and `ndk;27.3.13750724`. Set JAVA_HOME and ANDROID_HOME. From the repository root run

```sh
export ANDROID_NDK_ROOT="$ANDROID_HOME/ndk/27.3.13750724"
rustup target add aarch64-linux-android
bash packaging/android/build.sh --debug
```

Omit `--debug` for the optimized release profile. The script emits `target/android/ferrolattice-unsigned.apk`. Both variants require signing. The default rust-skia build can fetch a binary cache. For F-Droid see [the source build checklist](../fdroid/README.md).

## Install the isolated test app

Download the `ferrolattice-android-arm64-test` artifact from a trusted CI run and extract it. Check the checksum with `sha256sum -c ferrolattice-test.apk.sha256` in the extracted folder. Install with `adb install ferrolattice-test.apk` or open the APK on the device.

**Ferrolattice Test** uses the separate package ID `io.github.leotrax3d.ferrolattice.test`. It can coexist with the regular app. Each build uses a fresh temporary signing key. To try another build, protect any keys you need, then uninstall the previous **test app** first. This clears its private storage. Use a disposable Matrix account.

To generate and validate this package locally after the unsigned build, run

```sh
bash packaging/android/verify.sh target/android/ferrolattice-unsigned.apk
bash packaging/android/test-apk.sh
bash packaging/android/verify.sh --test-id --signed target/android/ferrolattice-test.apk
```

These checks use OpenSSL and the zip and unzip utilities. They verify the manifest, permission list, ARM64 library, native entry points, 16 KiB alignment and test signature. Run `node --test tools/relay.test.cjs` to test the browser relay with synthetic messages.

## Local installation with a persistent key

Keep the test key private and outside the checkout. Create it once. These commands prompt for passwords.

```sh
keytool -genkeypair -keystore "$HOME/ferrolattice-test.p12" -alias local -keyalg RSA -keysize 3072 -validity 3650
tools="$ANDROID_HOME/build-tools/35.0.0"
"$tools/apksigner" sign --ks "$HOME/ferrolattice-test.p12" --out target/android/local.apk target/android/ferrolattice-unsigned.apk
"$tools/apksigner" verify --verbose target/android/local.apk
adb install -r target/android/local.apk
```

## Device checks

- Complete setup in English and German at 360 dp width. Check keyboard, rotation, dark mode and Back in a thread, room and dialog. Long-press a room and check the menu follows the selected room.
- Use two synthetic Matrix accounts over HTTPS. Verify sign-in, device verification, encrypted messages, reactions, image viewing, Spaces and threads. Check that backgrounding the activity stops read receipts.
- Kill and reopen the process. Verify session restoration and logout. Data lives in private app storage, with secrets protected using Android Keystore. Backup is disabled. The Android HTTP client uses Mozilla roots bundled via webpki-root-certs. Update them with releases. User-installed CAs are not included.
- Verify browser return with a test OAuth server before relying on SSO. There is no push service, background delivery guarantee or system notification integration. File picking, external file opening, copying from the message menu and recording voice messages are unavailable. The app requests only Internet access. The browser requests microphone and camera permissions for calls.
- With a MatrixRTC homeserver, start an audio call from Android and answer on desktop. Confirm the iframe has no camera permission for audio. Test a video call in the other direction, decline a fresh ring, join an active room call, and check that ending the call disconnects the widget. Also test a blocked widget, denied device permissions and logout during a call.

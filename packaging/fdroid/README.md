# F-Droid submission checklist

This is a draft for [fdroiddata](https://gitlab.com/fdroid/fdroiddata). No submission or release has been made. Confirm the permanent application ID before the first release. F-Droid builds the unsigned APK from source and signs it with its own key. Users switching from a differently signed build must protect their Matrix recovery keys before uninstalling.

## Release gates

1. **Resolve licensing first.** The draft assumes distribution of the combined app under GPL-3.0-only, one of Slint’s license options. The project currently cites Slint’s royalty-free terms in README.md and about.toml. Have maintainers confirm the GPL option for the Android distribution, check all linked code for compatibility, ship the GPL text and corresponding source, and regenerate notices for the actual Android dependency graph. Keep the MIT OR Apache-2.0 terms on Ferrolattice’s own sources and include the Inter, Twemoji and Unicode notices. The draft itself changes no licenses.
2. Audit the locked Cargo graph, build scripts and final APK for proprietary libraries, prebuilt native code, JARs and AARs. The recipe sets `FORCE_SKIA_BUILD=1` to skip rust-skia’s binary cache. Review Skia’s own fetched dependencies and build tools as well. Build runtime components from reviewed source. Check whether any F-Droid anti-features apply. Document findings in the submission. Do not bypass scanner results.
3. In a clean Linux build environment provide SDK platform 35, build-tools 35.0.0, NDK r27d, JDK 21 and Rust 1.96.0 with aarch64-linux-android. Run the recipe’s build script and inspect the unsigned APK with aapt dump badging. Verify package ID, version, API level, permissions and arm64-v8a. Test a separately signed copy on Android with a synthetic account, including sign-in, encrypted chat, rotation, process restart, logout and accessibility.
4. Review the English and German Fastlane listings against the tested build. Add real phone screenshots with synthetic data under each locale’s images/phoneScreenshots directory. Confirm the source and issue links. Update versionName, versionCode and CurrentVersion fields together with the Android manifest. Replace the example commit with the full hash of a reviewed release tag containing the Android port and store assets.

## Validate in a fresh fdroiddata checkout

Set APP_ROOT to the absolute path of this checkout. Install [fdroidserver](https://f-droid.org/docs/Installing_the_Server_and_Repo_Tools/) and configure the build environment before running:

```sh
id=io.github.leotrax3d.ferrolattice
cp "$APP_ROOT/packaging/fdroid/$id.yml" metadata/
fdroid rewritemeta "$id"
fdroid lint "$id"
fdroid scanner "$id"
fdroid build --verbose "$id:1"
```

Adjust the last version code for subsequent releases. Check the build log and compare two clean unsigned builds. Resolve discrepancies before claiming reproducibility. Follow the [inclusion policy](https://f-droid.org/docs/Inclusion_Policy/) and [submission guide](https://f-droid.org/docs/Submitting_to_F-Droid/) for the merge request. Update checks are manual until the release workflow and version mapping are verified.

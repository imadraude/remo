# Handoff
Repo: https://github.com/imadraude/remo (main). Rust workspace `crates/` + Android `android/`.
Build: `cargo test --workspace --exclude remo-host`; `./packaging/windows/build_installer.sh`; `./packaging/android/build_apk.sh --bundle`.
Tools: cargo-xwin, cargo-ndk, NDK 28.2.13676358, nsis, Gradle 8.14.9 (CI) / AGP 8.13.2 / Kotlin 2.2.21, JDK 17/21.
Keys: Google Drive folder `Remo-release-keys` (remo-release.jks, signing.env); GitHub Secrets REMO_KEYSTORE_BASE64/PASSWORD, REMO_KEY_ALIAS/PASSWORD (+ optional WINDOWS_CERT_PFX_BASE64/PASSWORD).
Done: `v0.1.0` published; merged EN/UK docs, Monogram R icon (adaptive + monochrome + multi-size `remo.ico`), Windows GitHub Releases auto-updater (`check_updates=true/false`), pre-NSIS Authenticode signing pipeline + `AUTHENTICODE.md`; bumped version to `0.1.1`.
TODO: test on real Windows 10/11 + Android 10+; configure trusted Authenticode cert (SignPath.io / Azure / `.pfx`); optional UAC service, Opus.

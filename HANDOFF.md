# Handoff
Repo: https://github.com/imadraude/remo (main). Rust workspace `crates/` + Android `android/`.
Build: `cargo test --workspace --exclude remo-host`; `./packaging/windows/build_installer.sh`; `./packaging/android/build_apk.sh --bundle`.
Tools: cargo-xwin, cargo-ndk, NDK 28.2.13676358, nsis, Gradle 8.14.9 (CI) / AGP 8.13.2 / Kotlin 2.2.21, JDK 17/21.
Keys: Google Drive folder `Remo-release-keys` (remo-release.jks, signing.env); GitHub Secrets REMO_KEYSTORE_BASE64/PASSWORD, REMO_KEY_ALIAS/PASSWORD. Copy to ~/.remo-release/.
Done: CI green on `efb215d` (signed APK/AAB + NSIS); fixed `release` job checkout, secret `env:`, `ANDROID_NDK_HOME`, JNI local-frame leak, streaming SHA-256, DXGI resize, MFT output drop, dead-code/clippy cleanup, README typo, `NotificationForwarderService` hookup, Share filename preservation, `PointerCapture` buttons/scroll, AGP 8.13.2 / Kotlin 2.2.21 / Gradle 8.14.9.
TODO: merge PR after CI green, then tag `v0.1.0` (ask user); test on real Windows 10/11 + Android 10+; Authenticode cert; optional UAC service, Opus.

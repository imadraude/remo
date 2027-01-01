# Handoff
Repo: https://github.com/imadraude/remo (main). Rust workspace `crates/` + Android `android/`.
Build: `cargo test --workspace --exclude remo-host`; `./packaging/windows/build_installer.sh`; `./packaging/android/build_apk.sh --bundle`.
Tools: cargo-xwin, cargo-ndk, NDK 28.2.13676358, nsis, gradle 8.8, JDK 17/21.
Keys: Google Drive folder `Remo-release-keys` (remo-release.jks, signing.env); GitHub Secrets REMO_KEYSTORE_BASE64/PASSWORD, REMO_KEY_ALIAS/PASSWORD. Copy to ~/.remo-release/.
TODO: test on real Windows 10/11 + Android 10+; Authenticode cert; verify CI green then tag v0.1.0 (ask user); optional UAC service, Opus, AGP update, dead-code cleanup.

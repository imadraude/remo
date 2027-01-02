use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/remo.rc");
    println!("cargo:rerun-if-changed=assets/remo.manifest");
    println!("cargo:rerun-if-changed=../../packaging/windows/remo.ico");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let is_gnu = target_env == "gnu";
    let profile = std::env::var("PROFILE").unwrap_or_default();
    let ci = std::env::var("CI").is_ok();

    let out_dir = match std::env::var("OUT_DIR") {
        Ok(v) => PathBuf::from(v),
        Err(_) => return,
    };
    let manifest_dir = match std::env::var("CARGO_MANIFEST_DIR") {
        Ok(v) => PathBuf::from(v),
        Err(_) => return,
    };
    let rc_dir = manifest_dir.join("assets");
    let rc_file = rc_dir.join("remo.rc");
    if !rc_file.exists() {
        return;
    }
    let out_file = out_dir.join(if is_gnu { "remo.o" } else { "remo.res" });

    let compiled = if is_gnu {
        try_windres(&rc_dir, &rc_file, &out_file, "coff")
    } else {
        try_llvm_rc(&rc_dir, &rc_file, &out_file)
            || try_msvc_rc(&rc_dir, &rc_file, &out_file)
            || try_windres(&rc_dir, &rc_file, &out_file, "res")
    };

    if compiled && out_file.exists() {
        println!("cargo:rustc-link-arg-bins={}", out_file.display());
    } else if profile == "release" || ci {
        panic!("Failed to compile Windows resources (assets/remo.rc); ensure llvm-rc, rc.exe, or windres is installed");
    } else {
        println!(
            "cargo:warning=No Windows resource compiler succeeded for {}; embedding skipped",
            rc_file.display()
        );
    }
}

fn run_rc(tool: &str, args: &[String], cwd: &Path) -> bool {
    match Command::new(tool).args(args).current_dir(cwd).output() {
        Ok(out) if out.status.success() => true,
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !stderr.trim().is_empty() {
                println!("cargo:warning={tool} failed: {}", stderr.trim());
            }
            false
        }
        Err(_) => false,
    }
}

fn try_llvm_rc(rc_dir: &Path, rc_file: &Path, out_file: &Path) -> bool {
    let args = vec![
        "/I".into(),
        rc_dir.to_string_lossy().into_owned(),
        "/FO".into(),
        out_file.to_string_lossy().into_owned(),
        rc_file.to_string_lossy().into_owned(),
    ];
    run_rc("llvm-rc", &args, rc_dir)
}

fn try_msvc_rc(rc_dir: &Path, rc_file: &Path, out_file: &Path) -> bool {
    let args = vec![
        "/nologo".into(),
        format!("/i{}", rc_dir.display()),
        format!("/fo{}", out_file.display()),
        rc_file.to_string_lossy().into_owned(),
    ];
    run_rc("rc.exe", &args, rc_dir)
}

fn try_windres(rc_dir: &Path, rc_file: &Path, out_file: &Path, format: &str) -> bool {
    for bin in ["windres", "x86_64-w64-mingw32-windres"] {
        let args = vec![
            "-O".into(),
            format.into(),
            "-I".into(),
            rc_dir.to_string_lossy().into_owned(),
            "-i".into(),
            rc_file.to_string_lossy().into_owned(),
            "-o".into(),
            out_file.to_string_lossy().into_owned(),
        ];
        if run_rc(bin, &args, rc_dir) {
            return true;
        }
    }
    false
}

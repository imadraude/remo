fn main() {
    // На Windows додаємо декларацію Win32 resources (VERSIONINFO, icon, DPI-aware PerMonitorV2 manifest)
    // через rc-файл, якщо доступний resource compiler. Це гарантує коректну роботу без розмиття шрифтів і
    // правильні метадані у Task Manager та Properties.
    println!("cargo:rerun-if-changed=assets/remo.rc");
    println!("cargo:rerun-if-changed=assets/remo.manifest");
}

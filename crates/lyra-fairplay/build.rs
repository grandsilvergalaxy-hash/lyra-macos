fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if !matches!(target_os.as_str(), "linux" | "android") {
        return;
    }
    println!("cargo::rerun-if-changed=src/android/guard.c");
    println!("cargo::rerun-if-changed=src/android/sret_aarch64.S");
    let mut build = cc::Build::new();
    build
        .file("src/android/guard.c")
        .warnings(true)
        .extra_warnings(true);
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64") {
        build.file("src/android/sret_aarch64.S");
    }
    build.compile("lyra_fairplay_guard");
}

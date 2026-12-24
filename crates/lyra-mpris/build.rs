use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "macos" {
        return;
    }

    println!("cargo::rerun-if-changed=swift/LyraMediaControls.swift");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let lib_path = out_dir.join("liblyra_mpris_swift.a");

    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let swift_arch = match target_arch.as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => other,
    };
    let swift_target = format!("{swift_arch}-apple-macosx14.0");

    let status = Command::new("swiftc")
        .args([
            "-target",
            &swift_target,
            "-O",
            "-parse-as-library",
            "-emit-library",
            "-static",
            "-module-name",
            "LyraMediaControls",
            "-framework",
            "MediaPlayer",
            "-framework",
            "AppKit",
            "-framework",
            "Foundation",
            "swift/LyraMediaControls.swift",
            "-o",
        ])
        .arg(&lib_path)
        .status()
        .expect("failed to invoke swiftc (install Xcode Command Line Tools)");

    if !status.success() {
        panic!("swiftc failed building LyraMediaControls.swift (exit {status})");
    }

    println!("cargo::rustc-link-search=native={}", out_dir.display());
    println!("cargo::rustc-link-lib=static=lyra_mpris_swift");
    println!("cargo::rustc-link-lib=framework=MediaPlayer");
    println!("cargo::rustc-link-lib=framework=AppKit");
    println!("cargo::rustc-link-lib=framework=Foundation");

    // Link Swift runtime libraries reported by swiftc so this works under both
    // Command Line Tools and full Xcode.app.
    if let Ok(output) = Command::new("swiftc")
        .args(["-target", &swift_target, "-print-target-info"])
        .output()
        && output.status.success()
        && let Ok(info) = String::from_utf8(output.stdout)
    {
        for line in info.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('"')
                && trimmed.contains("/swift")
                && let Some(path) = trimmed
                    .trim_end_matches(',')
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
            {
                println!("cargo::rustc-link-search=native={path}");
            }
        }
    }
    println!("cargo::rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
}

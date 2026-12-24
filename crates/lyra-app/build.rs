fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // Required so Swift concurrency runtime (@rpath/libswift_Concurrency.dylib)
        // resolves cleanly at launch for the MusicKit bridge.
        println!("cargo::rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
}

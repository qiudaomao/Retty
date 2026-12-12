use std::env;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let native_dir = manifest_dir.join("native");
    let include_dir = native_dir.join("include");

    println!("cargo:rerun-if-changed=native/retty_vt.c");
    println!("cargo:rerun-if-changed=native/GHOSTTY_COMMIT");

    let mut build = cc::Build::new();
    build.file(native_dir.join("retty_vt.c")).include(&include_dir);
    if cfg!(target_env = "msvc") {
        build.flag("/std:c11");
    } else {
        build.flag("-std=c11").flag("-O2");
    }
    build.compile("retty_vt");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    let lib_dir = if let Ok(custom) = env::var("RETTY_GHOSTTY_LIB_DIR") {
        PathBuf::from(custom)
    } else {
        match (target_os.as_str(), target_arch.as_str()) {
            ("macos", "aarch64") => native_dir.join("macos-arm64"),
            ("macos", "x86_64") => native_dir.join("macos-x86_64"),
            ("windows", "x86_64") => native_dir.join("windows-x86_64"),
            ("windows", "aarch64") => native_dir.join("windows-arm64"),
            _ => native_dir.join(format!("{target_os}-{target_arch}")),
        }
    };

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=dylib=ghostty_vt");

    if target_os == "macos" {
        // Embed rpaths so both `cargo run` and a packaged `.app` bundle find libghostty_vt.dylib.
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib_dir.display());
        println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path/../Frameworks");
        println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path");
    }
}

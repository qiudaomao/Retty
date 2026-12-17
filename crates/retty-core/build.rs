use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    // Workspace root is two levels up: `Retty/crates/retty-core` -> `Retty`
    let workspace_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(&manifest_dir)
        .to_path_buf();
    let native_dir = workspace_root.join("native");
    let include_dir = native_dir.join("include");

    println!("cargo:rerun-if-changed={}", native_dir.join("retty_vt.c").display());
    println!("cargo:rerun-if-changed={}", native_dir.join("GHOSTTY_COMMIT").display());
    println!("cargo:rerun-if-env-changed=RETTY_GHOSTTY_LIB_DIR");

    let mut build = cc::Build::new();
    build
        .file(native_dir.join("retty_vt.c"))
        .include(&include_dir);
    if cfg!(target_env = "msvc") {
        build.flag("/std:c11");
    } else {
        build.flag("-std=c11").flag("-O2");
    }
    build.compile("retty_vt");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_abi = env::var("CARGO_CFG_TARGET_ABI").unwrap_or_default();

    let lib_dir = if let Ok(custom) = env::var("RETTY_GHOSTTY_LIB_DIR") {
        PathBuf::from(custom)
    } else {
        match (target_os.as_str(), target_arch.as_str(), target_abi.as_str()) {
            ("macos", "aarch64", _) => native_dir.join("macos-arm64"),
            ("macos", "x86_64", _) => native_dir.join("macos-x86_64"),
            ("windows", "x86_64", _) => native_dir.join("windows-x86_64"),
            ("windows", "aarch64", _) => native_dir.join("windows-arm64"),
            ("linux", "x86_64", _) => native_dir.join("linux-x86_64"),
            ("linux", "aarch64", _) => native_dir.join("linux-arm64"),
            ("android", "aarch64", _) => native_dir.join("android-arm64-v8a"),
            ("android", "x86_64", _) => native_dir.join("android-x86_64"),
            ("ios", "aarch64", "sim") => native_dir.join("ios-sim-arm64"),
            ("ios", "x86_64", _) => native_dir.join("ios-sim-x86_64"),
            ("ios", "aarch64", _) => native_dir.join("ios-arm64"),
            _ => native_dir.join(format!("{target_os}-{target_arch}")),
        }
    };

    println!("cargo:rustc-link-search=native={}", lib_dir.display());

    if target_os == "windows" {
        let lib_name = if lib_dir.join("ghostty-vt.lib").exists() {
            "ghostty-vt"
        } else {
            "ghostty_vt"
        };
        let dll_name = if lib_dir.join("ghostty-vt.dll").exists() {
            Some("ghostty-vt.dll")
        } else if lib_dir.join("ghostty_vt.dll").exists() {
            Some("ghostty_vt.dll")
        } else {
            None
        };
        if let Some(dll) = dll_name {
            println!("cargo:rustc-link-lib=dylib={lib_name}");
            copy_shared_lib_to_profile(&lib_dir, dll);
        } else {
            println!("cargo:rustc-link-lib=static={lib_name}");
        }
    } else if target_os == "linux" {
        if lib_dir.join("libghostty_vt.so").exists() {
            println!("cargo:rustc-link-lib=dylib=ghostty_vt");
            copy_shared_lib_to_profile(&lib_dir, "libghostty_vt.so");
        } else if lib_dir.join("libghostty-vt.a").exists() {
            println!("cargo:rustc-link-lib=static=ghostty-vt");
        } else {
            println!("cargo:rustc-link-lib=static=ghostty_vt");
        }
    } else if target_os == "android" || target_os == "ios" {
        if lib_dir.join("libghostty-vt.a").exists() {
            println!("cargo:rustc-link-lib=static=ghostty-vt");
        } else {
            println!("cargo:rustc-link-lib=static=ghostty_vt");
        }
    } else {
        println!("cargo:rustc-link-lib=dylib=ghostty_vt");
        if target_os == "macos" {
            println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib_dir.display());
        }
    }
}

fn copy_shared_lib_to_profile(lib_dir: &PathBuf, filename: &str) {
    if let Ok(out_dir) = env::var("OUT_DIR") {
        let out_path = PathBuf::from(out_dir);
        let profile_dir = out_path
            .ancestors()
            .find(|p| p.file_name().and_then(|n| n.to_str()) == Some("build"))
            .and_then(|b| b.parent());
        if let Some(profile_dir) = profile_dir {
            let src = lib_dir.join(filename);
            let _ = fs::copy(&src, profile_dir.join(filename));
            let deps_dir = profile_dir.join("deps");
            if deps_dir.exists() {
                let _ = fs::copy(&src, deps_dir.join(filename));
            }
        }
    }
}

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let native_dir = manifest_dir.join("native");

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
            ("linux", "x86_64") => native_dir.join("linux-x86_64"),
            ("linux", "aarch64") => native_dir.join("linux-arm64"),
            _ => native_dir.join(format!("{target_os}-{target_arch}")),
        }
    };

    if target_os == "windows" {
        let ico_path = manifest_dir.join("assets").join("Retty.ico");
        println!("cargo:rerun-if-changed=assets/Retty.ico");
        if ico_path.exists() {
            if let Ok(out_dir) = env::var("OUT_DIR") {
                let target_triple = env::var("TARGET").unwrap_or_default();
                if let Some(rc_tool) = cc::windows_registry::find_tool(&target_triple, "rc.exe") {
                    let out_path = PathBuf::from(&out_dir);
                    let rc_file = out_path.join("retty_icon.rc");
                    let res_file = out_path.join("retty_icon.res");
                    let ico_escaped = ico_path.to_string_lossy().replace('\\', "\\\\");
                    let rc_contents = format!("1 ICON \"{ico_escaped}\"\n");
                    if fs::write(&rc_file, rc_contents).is_ok() {
                        let status = rc_tool
                            .to_command()
                            .arg("/nologo")
                            .arg("/fo")
                            .arg(&res_file)
                            .arg(&rc_file)
                            .status();
                        if matches!(status, Ok(s) if s.success()) {
                            println!("cargo:rustc-link-arg={}", res_file.display());
                        }
                    }
                }
            }
        }
    } else if target_os == "linux" {
        if lib_dir.join("libghostty_vt.so").exists() {
            println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib_dir.display());
            println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN");
            println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN/../lib");
        }
    } else if target_os == "macos" {
        println!("cargo:rerun-if-changed=native/macos_app.m");
        cc::Build::new()
            .file(native_dir.join("macos_app.m"))
            .flag("-fobjc-arc")
            .compile("retty_macos_app");
        println!("cargo:rustc-link-lib=framework=Cocoa");

        // Embed rpaths so both `cargo run` and a packaged `.app` bundle find libghostty_vt.dylib.
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib_dir.display());
        println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path/../Frameworks");
        println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path");
    }
}

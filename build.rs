use std::env;
use std::fs;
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
            ("linux", "x86_64") => native_dir.join("linux-x86_64"),
            ("linux", "aarch64") => native_dir.join("linux-arm64"),
            _ => native_dir.join(format!("{target_os}-{target_arch}")),
        }
    };

    println!("cargo:rustc-link-search=native={}", lib_dir.display());

    if target_os == "windows" {
        // Embed assets/Retty.ico into Retty.exe when MSVC's rc.exe is available.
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

        // Zig builds `ghostty-vt.dll` + `ghostty-vt.lib` (or static `ghostty-vt.lib`).
        // Keep the exact PE DLL name so Windows' loader finds it at runtime!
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
            // Copy DLL next to compiled binaries (`target/<profile>/` and `target/<profile>/deps/`)
            // so `cargo run` and `Retty.exe` work out of the box on Windows (both stable & nightly Cargo).
            if let Ok(out_dir) = env::var("OUT_DIR") {
                let out_path = PathBuf::from(out_dir);
                let profile_dir = out_path
                    .ancestors()
                    .find(|p| p.file_name().and_then(|n| n.to_str()) == Some("build"))
                    .and_then(|b| b.parent());
                if let Some(profile_dir) = profile_dir {
                    let src = lib_dir.join(dll);
                    let _ = fs::copy(&src, profile_dir.join(dll));
                    let deps_dir = profile_dir.join("deps");
                    if deps_dir.exists() {
                        let _ = fs::copy(&src, deps_dir.join(dll));
                    }
                }
            }
        } else {
            println!("cargo:rustc-link-lib=static={lib_name}");
        }
    } else if target_os == "linux" {
        if lib_dir.join("libghostty_vt.so").exists() {
            println!("cargo:rustc-link-lib=dylib=ghostty_vt");
            println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib_dir.display());
            println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN");
            println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN/../lib");
            if let Ok(out_dir) = env::var("OUT_DIR") {
                let out_path = PathBuf::from(out_dir);
                let profile_dir = out_path
                    .ancestors()
                    .find(|p| p.file_name().and_then(|n| n.to_str()) == Some("build"))
                    .and_then(|b| b.parent());
                if let Some(profile_dir) = profile_dir {
                    let src = lib_dir.join("libghostty_vt.so");
                    let _ = fs::copy(&src, profile_dir.join("libghostty_vt.so"));
                    let deps_dir = profile_dir.join("deps");
                    if deps_dir.exists() {
                        let _ = fs::copy(&src, deps_dir.join("libghostty_vt.so"));
                    }
                }
            }
        } else if lib_dir.join("libghostty-vt.a").exists() {
            println!("cargo:rustc-link-lib=static=ghostty-vt");
        } else {
            println!("cargo:rustc-link-lib=static=ghostty_vt");
        }
    } else {
        println!("cargo:rustc-link-lib=dylib=ghostty_vt");
    }

    if target_os == "macos" {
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

use crate::config::AppIconStyle;

pub const ICON_CLASSIC_PNG: &[u8] = include_bytes!("../assets/icon-512.png");
pub const ICON_DINO_PNG: &[u8] = include_bytes!("../assets/icon-dino.png");
pub const ICON_DINO_DARK_PNG: &[u8] = include_bytes!("../assets/icon-dino-dark.png");
pub const ICON_DINO_LIGHT_PNG: &[u8] = include_bytes!("../assets/icon-dino-light.png");

#[cfg(target_os = "macos")]
extern "C" {
    fn retty_macos_set_app_icon(png_bytes: *const u8, len: usize);
    fn retty_macos_set_bundle_icon(png_bytes: *const u8, len: usize);
    pub fn retty_macos_install_activation_hooks();
}

pub fn icon_png_bytes(style: AppIconStyle) -> &'static [u8] {
    match style {
        AppIconStyle::Classic => ICON_CLASSIC_PNG,
        AppIconStyle::Triceratops => ICON_DINO_PNG,
        AppIconStyle::TriceratopsDark => ICON_DINO_DARK_PNG,
        AppIconStyle::TriceratopsLight => ICON_DINO_LIGHT_PNG,
    }
}

/// Returns true when the current desktop environment supports changing the OS app icon.
pub fn is_supported_on_current_platform() -> bool {
    #[cfg(target_os = "linux")]
    {
        // Flatpak sandboxes export static icons from the read-only app bundle.
        std::env::var_os("FLATPAK_ID").is_none()
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

/// Apply the chosen application icon to the running process and (when `persist_os_icon` is true)
/// best-effort persist it for the OS launcher / pinned Dock tile.
pub fn apply_app_icon(style: AppIconStyle, persist_os_icon: bool) {
    let bytes = icon_png_bytes(style);

    #[cfg(target_os = "macos")]
    unsafe {
        retty_macos_set_app_icon(bytes.as_ptr(), bytes.len());
        if persist_os_icon {
            if style == AppIconStyle::Classic {
                retty_macos_set_bundle_icon(std::ptr::null(), 0);
            } else {
                retty_macos_set_bundle_icon(bytes.as_ptr(), bytes.len());
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if persist_os_icon && is_supported_on_current_platform() {
            std::thread::spawn(move || {
                apply_linux_hicolor_icon(bytes);
            });
        }
    }

    #[cfg(target_os = "windows")]
    {
        let _ = persist_os_icon;
        apply_windows_window_icon(bytes);
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (bytes, persist_os_icon);
    }
}

#[cfg(target_os = "linux")]
fn apply_linux_hicolor_icon(png_bytes: &[u8]) {
    use image::imageops::FilterType;
    use std::path::PathBuf;
    use std::process::Command;

    let Ok(decoded) = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png) else {
        return;
    };

    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/share")));
    let Some(data_home) = data_home else {
        return;
    };

    let hicolor = data_home.join("icons/hicolor");
    for (dim, dir_name) in [(512u32, "512x512"), (256, "256x256"), (128, "128x128")] {
        let dir = hicolor.join(dir_name).join("apps");
        if std::fs::create_dir_all(&dir).is_err() {
            continue;
        }
        let target = dir.join("com.retty.app.png");
        if dim == 512 && decoded.width() == 512 && decoded.height() == 512 {
            let _ = std::fs::write(&target, png_bytes);
        } else {
            let resized = decoded.resize_exact(dim, dim, FilterType::Lanczos3);
            let _ = resized.save_with_format(&target, image::ImageFormat::Png);
        }
    }

    let index_theme = hicolor.join("index.theme");
    if !index_theme.exists() {
        let sys_index = PathBuf::from("/usr/share/icons/hicolor/index.theme");
        if sys_index.exists() {
            let _ = std::fs::copy(&sys_index, &index_theme);
        }
    }

    for cmd in [
        "gtk-update-icon-cache",
        "gtk-update-icon-cache-3.0",
        "gtk4-update-icon-cache",
    ] {
        if let Ok(status) = Command::new(cmd)
            .arg("-f")
            .arg("-t")
            .arg(&hicolor)
            .status()
        {
            if status.success() {
                break;
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn apply_windows_window_icon(png_bytes: &[u8]) {
    use image::imageops::FilterType;
    use std::io::Cursor;
    use std::sync::Mutex;

    type HWND = isize;
    type HICON = isize;
    type BOOL = i32;
    type LPARAM = isize;
    type WPARAM = usize;
    type LRESULT = isize;

    const WM_SETICON: u32 = 0x0080;
    const ICON_SMALL: WPARAM = 0;
    const ICON_BIG: WPARAM = 1;
    const LR_DEFAULTCOLOR: u32 = 0x0000;

    #[link(name = "user32")]
    extern "system" {
        fn CreateIconFromResourceEx(
            presbits: *const u8,
            dwResSize: u32,
            fIcon: BOOL,
            dwVer: u32,
            cxDesired: i32,
            cyDesired: i32,
            Flags: u32,
        ) -> HICON;
        fn DestroyIcon(hIcon: HICON) -> BOOL;
        fn EnumWindows(lpEnumFunc: extern "system" fn(HWND, LPARAM) -> BOOL, lParam: LPARAM) -> BOOL;
        fn GetWindowThreadProcessId(hWnd: HWND, lpdwProcessId: *mut u32) -> u32;
        fn SendMessageW(hWnd: HWND, Msg: u32, wParam: WPARAM, lParam: LPARAM) -> LRESULT;
    }

    static ACTIVE_ICONS: Mutex<(HICON, HICON)> = Mutex::new((0, 0));

    fn encode_png_sized(img: &image::DynamicImage, dim: u32) -> Option<Vec<u8>> {
        let resized = img.resize_exact(dim, dim, FilterType::Lanczos3);
        let mut buf = Vec::new();
        resized
            .write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
            .ok()?;
        Some(buf)
    }

    let Ok(decoded) = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png) else {
        return;
    };
    let Some(big_png) = encode_png_sized(&decoded, 256) else {
        return;
    };
    let Some(small_png) = encode_png_sized(&decoded, 32) else {
        return;
    };

    unsafe {
        let h_big = CreateIconFromResourceEx(
            big_png.as_ptr(),
            big_png.len() as u32,
            1,
            0x00030000,
            256,
            256,
            LR_DEFAULTCOLOR,
        );
        let h_small = CreateIconFromResourceEx(
            small_png.as_ptr(),
            small_png.len() as u32,
            1,
            0x00030000,
            32,
            32,
            LR_DEFAULTCOLOR,
        );
        if h_big == 0 && h_small == 0 {
            return;
        }

        struct EnumCtx {
            pid: u32,
            h_big: HICON,
            h_small: HICON,
        }

        extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            unsafe {
                let ctx = &*(lparam as *const EnumCtx);
                let mut win_pid: u32 = 0;
                GetWindowThreadProcessId(hwnd, &mut win_pid);
                if win_pid == ctx.pid {
                    if ctx.h_big != 0 {
                        SendMessageW(hwnd, WM_SETICON, ICON_BIG, ctx.h_big);
                    }
                    if ctx.h_small != 0 {
                        SendMessageW(hwnd, WM_SETICON, ICON_SMALL, ctx.h_small);
                    }
                }
            }
            1
        }

        let ctx = EnumCtx {
            pid: std::process::id(),
            h_big,
            h_small,
        };
        EnumWindows(enum_proc, (&ctx as *const EnumCtx) as LPARAM);

        if let Ok(mut prev) = ACTIVE_ICONS.lock() {
            if prev.0 != 0 {
                DestroyIcon(prev.0);
            }
            if prev.1 != 0 {
                DestroyIcon(prev.1);
            }
            *prev = (h_big, h_small);
        }
    }
}

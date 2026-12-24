#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]

pub(crate) use retty_core::{
    config, discovery, git, herdr, image_preview, rex, shells, ssh, state, vt,
};

mod app_icon;
mod menu;
mod notify;
mod onboarding;
mod ui;
mod updater;
mod window_state;

use crate::config::AppConfig;
use crate::state::host::Backend;
use crate::ui::i18n::Lang;
use crate::ui::theme::Theme;
use crate::ui::workspace::WorkspaceView;
use gpui::{
    point, px, App, TitlebarOptions, WindowBackgroundAppearance,
    WindowDecorations, WindowOptions, prelude::*,
};

#[cfg(target_os = "macos")]
extern "C" {
    fn retty_macos_supports_blur_radius() -> std::ffi::c_int;
    fn retty_macos_set_window_blur_radius(radius: i32);
}

pub(crate) fn supports_custom_blur_radius() -> bool {
    #[cfg(target_os = "macos")]
    {
        unsafe { retty_macos_supports_blur_radius() != 0 }
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

pub(crate) fn desired_window_background(opacity: f32, blur: u32) -> WindowBackgroundAppearance {
    let clamped_opacity = config::clamp_window_opacity(opacity);
    let clamped_blur = config::clamp_window_blur(blur);
    // Keep a transparent surface on Linux CSD so client-side rounded corners stay clean;
    // alpha 0xFF on `retty-root` already paints the interior 100% solid.
    if clamped_opacity >= 0.995 && !cfg!(target_os = "linux") {
        WindowBackgroundAppearance::Opaque
    } else if clamped_blur == 0 {
        WindowBackgroundAppearance::Transparent
    } else if cfg!(target_os = "macos") {
        // When CGS per-window Gaussian blur radius is available, use `Transparent` so GPUI
        // does not stack a fixed-radius NSVisualEffectView on top of our chosen blur radius.
        if supports_custom_blur_radius() {
            WindowBackgroundAppearance::Transparent
        } else {
            WindowBackgroundAppearance::Blurred
        }
    } else if cfg!(target_os = "windows") {
        if clamped_blur <= 25 {
            WindowBackgroundAppearance::MicaBackdrop
        } else {
            WindowBackgroundAppearance::Blurred
        }
    } else {
        WindowBackgroundAppearance::Blurred
    }
}

pub(crate) fn apply_native_window_blur(opacity: f32, blur: u32) {
    #[cfg(target_os = "macos")]
    {
        if supports_custom_blur_radius() {
            let clamped_opacity = config::clamp_window_opacity(opacity);
            let effective_radius = if clamped_opacity >= 0.995 {
                0
            } else {
                config::clamp_window_blur(blur) as i32
            };
            unsafe {
                retty_macos_set_window_blur_radius(effective_radius);
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (opacity, blur);
    }
}

fn main() {
    if ssh::maybe_run_askpass_helper() {
        return;
    }
    vt::init_kitty_graphics();
    let config = AppConfig::load_with_local_discovery();
    let initial_theme = Theme::resolve(&config.appearance, &config.light_theme, &config.dark_theme, true);
    let lang = Lang::resolve(&config.language);
    let backend = Backend::start(config.clone(), initial_theme.terminal_spec());

    let app = gpui_platform::application().with_quit_mode(gpui::QuitMode::LastWindowClosed);
    app.on_reopen(|cx| {
        cx.activate(true);
        if let Some(win) = cx.windows().into_iter().next() {
            let _ = win.update(cx, |_, window, _| {
                window.activate_window();
            });
        }
    });
    let initial_app_icon = config.app_icon;
    app.run(move |cx: &mut App| {
            app_icon::apply_app_icon(
                initial_app_icon,
                cfg!(target_os = "linux") && initial_app_icon != crate::config::AppIconStyle::Classic,
            );
            #[cfg(target_os = "macos")]
            unsafe {
                app_icon::retty_macos_install_activation_hooks();
            }

            menu::init_app_menu_handlers(cx);
            menu::apply_menus(lang, cx);
            cx.on_app_quit(|_cx| {
                crate::ssh::cleanup_ssh_on_exit();
                async {}
            })
            .detach();

            let (initial_bounds, initial_display) = window_state::initial_window_bounds(cx);
            let options = WindowOptions {
                window_bounds: Some(initial_bounds),
                display_id: initial_display,
                window_background: desired_window_background(
                    config.window_opacity,
                    config.window_blur,
                ),
                window_decorations: if cfg!(target_os = "linux") {
                    Some(WindowDecorations::Client)
                } else {
                    None
                },
                titlebar: Some(TitlebarOptions {
                    title: Some("Retty".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(14.0), px(14.0))),
                }),
                app_id: Some("com.retty.app".into()),
                ..Default::default()
            };
            let backend = backend.clone();
            let config = config.clone();
            let opening = cx.open_window(options, move |window, cx| {
                cx.new(|cx| WorkspaceView::new(backend, config, window, cx))
            });
            cx.spawn(async move |_cx| {
                if let Err(err) = opening.await {
                    eprintln!("Retty failed to open window: {err:#}");
                } else {
                    #[cfg(target_os = "windows")]
                    if initial_app_icon != crate::config::AppIconStyle::Classic {
                        app_icon::apply_app_icon(initial_app_icon, false);
                    }
                }
            })
            .detach();
            cx.activate(true);
        });
}

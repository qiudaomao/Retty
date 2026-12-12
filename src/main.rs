mod config;
mod herdr;
mod menu;
mod rex;
mod state;
mod ui;
mod vt;

use crate::config::AppConfig;
use crate::state::host::Backend;
use crate::ui::i18n::Lang;
use crate::ui::theme::Theme;
use crate::ui::workspace::WorkspaceView;
use gpui::{
    point, px, size, App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*,
};

fn main() {
    vt::init_kitty_graphics();
    let config = AppConfig::load();
    let theme = Theme::by_name(&config.theme);
    let lang = Lang::resolve(&config.language);
    let backend = Backend::start(config.clone(), (theme.term_fg, theme.term_bg, theme.term_cursor));

    gpui_platform::application()
        .with_quit_mode(gpui::QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            menu::init_app_menu_handlers(cx);
            menu::apply_menus(lang, cx);

            let bounds = Bounds::centered(None, size(px(1240.0), px(820.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Retty".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(14.0), px(14.0))),
                }),
                ..Default::default()
            };
            let backend = backend.clone();
            let config = config.clone();
            let opening = cx.open_window(options, move |_window, cx| {
                cx.new(|cx| WorkspaceView::new(backend, config, cx))
            });
            cx.spawn(async move |_cx| {
                if let Err(err) = opening.await {
                    eprintln!("Retty failed to open window: {err:#}");
                }
            })
            .detach();
            cx.activate(true);
        });
}

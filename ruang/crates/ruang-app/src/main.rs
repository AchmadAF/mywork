//! Ruang: terminal, files, editor, browser and AI agents in one window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// The macros of GPUI name it `gpui`.
extern crate gpui_kit as gpui;

mod browser;
mod chat;
mod compare;
mod config;
mod dialogs;
mod explorer;
mod file_tab;
mod hosts;
mod new_agent;
mod paths;
mod review;
mod session_tab;
mod status;
mod terminal;
mod workspace;

use std::{path::PathBuf, time::Duration};

use gpui_kit::{
    component::{Theme, ThemeMode, TitleBar, input::CursorBlink},
    *,
};

use config::Config;
use workspace::Workspace;

/// Where the daemons that come with the app are: beside it.
fn assets() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(PathBuf::from))
        .unwrap_or_default()
}

fn main() {
    // Pages are windows of their own, which DirectComposition would hide.
    // SAFETY: no other thread runs yet.
    unsafe { std::env::set_var("GPUI_DISABLE_DIRECT_COMPOSITION", "true") };

    let path = Config::path();
    let config = Config::load(&path);
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        // Windows shows notifications only of programs it can name.
        cx.set_app_identity("AchmadAF.Ruang", "Ruang");
        let mode = if config.dark { ThemeMode::Dark } else { ThemeMode::Light };
        Theme::change(mode, None, cx);
        let theme = Theme::global_mut(cx);
        // The browser is on the right and would cover them there.
        theme.notification.placement = Anchor::BottomLeft;
        // Blinking redraws the window, so it ends when nobody types.
        let blink = Duration::from_millis(500);
        theme.cursor_blink = CursorBlink::blinking(blink).with_idle_timeout(Duration::from_secs(5));
        theme.mono_font_size = px(config.font_size);
        terminal::init(cx);
        explorer::init(cx);
        file_tab::init(cx);
        workspace::init(cx);

        let bounds = config.window.map(|saved| {
            let bounds = Bounds::new(
                point(px(saved.x), px(saved.y)),
                size(px(saved.width), px(saved.height)),
            );
            if saved.maximized {
                WindowBounds::Maximized(bounds)
            } else {
                WindowBounds::Windowed(bounds)
            }
        });
        let options = WindowOptions {
            window_bounds: bounds
                .or_else(|| Some(WindowBounds::centered(None, size(px(1280.), px(800.)), cx))),
            window_min_size: Some(size(px(720.), px(420.))),
            ..TitleBar::window_options()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            window.set_window_title("Ruang");
            cx.new(|cx| Workspace::new(config, path, assets(), window, cx))
        })
        .detach_and_log_err(cx);
    });
}

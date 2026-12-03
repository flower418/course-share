#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod auth;
mod blackboard;
mod cli;
mod config;
mod cookies;
mod download;
mod download_manager;
mod ffmpeg;
mod haoxue;
mod http;
mod media;
mod onlineroomse;
mod plaza_refresh;
mod preview;
mod replay_table;
mod share;
mod smooth_scroll;
mod theme;
mod ui;
mod ui_courses;
mod ui_plaza;
mod ui_scroll;
mod ui_settings;
mod update;
mod web;

use gpui_kit::prelude::*;
use gpui_kit::{point, px, size, Bounds, WindowBounds, WindowDecorations, WindowOptions};

fn main() {
    if web::is_web() {
        if let Err(error) = web::run() {
            eprintln!("\n错误：{error:#}");
            std::process::exit(1);
        }
        return;
    }
    if cli::is_probe() {
        if let Err(error) = cli::run() {
            eprintln!("\n错误：{error:#}");
            std::process::exit(1);
        }
        return;
    }
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(&crate::config::AppConfig::load().theme, cx);
            #[cfg(feature = "devtools")]
            gpui_devtools::init(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(120.0), px(70.0)),
                    size(px(1400.0), px(900.0)),
                ))),
                app_id: Some("course-share".to_string()),
                window_decorations: Some(WindowDecorations::Client),
                ..gpui_component::TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                let view = cx.new(|cx| app::AppState::new(window, cx));
                view.update(cx, |this, cx| this.bootstrap(window, cx));
                view
            })
            .expect("failed to open window");
        });
}

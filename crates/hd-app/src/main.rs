#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod panels;
mod state;
mod workbench;

use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowOptions, px, size};
use std::path::PathBuf;
use std::time::Instant;
use workbench::WorkbenchView;

fn main() {
    let boot_started = Instant::now();

    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    let initial_root = std::env::args().nth(1).map(PathBuf::from);

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            actions::bind_default_keys(cx);

            let bounds = Bounds::centered(None, size(px(1400.0), px(880.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };

            if let Err(err) = gpui_kit::open_window(options, cx, move |window, cx| {
                window.set_window_title("HandsDown");
                cx.new(|cx| WorkbenchView::new(initial_root, boot_started, window, cx))
            }) {
                tracing::error!("failed to open HandsDown window: {err}");
            }
        });
}

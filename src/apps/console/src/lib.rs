//! Canaveral Console: the native desktop application for Canaveral.
//!
//! The Console reaches the API only through the Rust SDK.

pub mod api;
pub mod bridge;
pub mod canvas;
pub mod desktop;
pub mod kit;
pub mod model;
pub mod project_canvas;
pub mod screens;
pub mod service_panel;
pub mod shell;
pub mod update;

use std::process;

use gpui_kit::{px, size, App, TitlebarOptions, WindowOptions};

use model::text::{self, APP_NAME};
use shell::Shell;

/// Opens the platform, shows the window and runs until the application quits.
pub fn run() {
    let started = desktop::explain_failed_start();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            started();
            if !desktop::has_desktop(cx) {
                eprintln!("{}", text::NO_DESKTOP);
                process::exit(1);
            }
            cx.set_app_identity(desktop::APP_ID, APP_NAME);
            init(api::Connection::from_environment(), cx);
            // The application is its one window.
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let options = WindowOptions {
                window_bounds: desktop::window_bounds(cx),
                ..window_options()
            };
            let window = gpui_kit::open_window(options, cx, Shell::build);
            cx.spawn(async move |cx| match window.await {
                // An update waits for this before it gives up the older version.
                Ok(_) => update::install::confirm(std::env::args_os().skip(1)),
                // Without its window the application has nothing to show and no
                // way to be closed.
                Err(error) => desktop::give_up(&format!("{error:#}"), cx).await,
            })
            .detach();
            cx.activate(true);
        });
}

/// Only shows a notification, and ends.
pub fn notify(body: String) {
    gpui_kit::application().run(|cx| {
        cx.set_app_identity(desktop::APP_ID, APP_NAME);
        cx.spawn(async move |cx| {
            desktop::notify(body, cx).await;
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
}

/// Prepares the application and starts its session. Call it once, before
/// opening a window.
pub fn init(connection: api::Connection, cx: &mut App) {
    kit::init(cx);
    api::init(connection, cx);
    update::init(cx);
    shell::init(cx);
}

/// How the application's window opens.
pub fn window_options() -> WindowOptions {
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some(APP_NAME.into()),
            ..Default::default()
        }),
        app_id: Some(desktop::APP_ID.into()),
        window_min_size: Some(size(px(720.), px(480.))),
        ..Default::default()
    }
}

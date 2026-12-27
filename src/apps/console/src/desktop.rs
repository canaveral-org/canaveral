//! How the application meets the desktop it runs on: its name there, and what
//! a person learns when it cannot show a window.

use std::{io::IsTerminal as _, panic, process, time::Duration};

use gpui_kit::{App, AsyncApp, SystemNotification};

use crate::model::text;

/// The name of the desktop entry that a Linux desktop takes the icon and the
/// title from, and the identifier of the app bundle on macOS.
pub const APP_ID: &str = "com.canaveral.console";

/// How long a notification stays. Some desktops take it away with the program
/// that sent it.
const NOTICE: Duration = Duration::from_secs(20);

/// Until the application runs, GPUI panics when it cannot reach the desktop,
/// such as when `DISPLAY` names no server. This says so plainly instead. Call
/// the answer once it runs, for the usual report of a panic.
pub(crate) fn explain_failed_start() -> impl FnOnce() {
    let usual = panic::take_hook();
    panic::set_hook(Box::new(|panic| {
        let cause = panic.payload_as_str().unwrap_or_default();
        eprintln!("{}\n{cause}", text::NO_DESKTOP);
        process::exit(1);
    }));
    move || panic::set_hook(usual)
}

/// Whether there is a desktop to open a window on. Without one, GPUI runs on
/// Linux with no window and nothing to say.
pub(crate) fn has_desktop(cx: &App) -> bool {
    !cfg!(target_os = "linux") || cx.graphical_environment().is_some()
}

/// Says why there is no window, and ends the application. It was perhaps
/// started from the list of applications, where nobody sees the terminal's
/// text, so then the desktop shows it.
pub(crate) async fn give_up(error: &str, cx: &mut AsyncApp) -> ! {
    let advice = text::no_window(error);
    eprintln!("{advice}\n{error}");
    if !std::io::stderr().is_terminal() {
        cx.update(|cx| {
            cx.show_system_notification(SystemNotification {
                tag: "no-window".into(),
                title: text::APP_NAME.into(),
                body: advice.into(),
                actions: Vec::new(),
            });
        });
        cx.background_executor().timer(NOTICE).await;
    }
    process::exit(1);
}

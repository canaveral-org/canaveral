//! How the application meets the desktop it runs on: its name there, and what
//! a person learns when it cannot show a window.

use std::{
    env,
    io::IsTerminal as _,
    panic,
    process::{self, Command},
    time::Duration,
};

use gpui_kit::{px, size, App, AsyncApp, Bounds, Pixels, Size, SystemNotification, WindowBounds};

use crate::model::text;

/// The name of the desktop entry that a Linux desktop takes the icon and the
/// title from, and the identifier of the app bundle on macOS.
pub const APP_ID: &str = "com.canaveral.console";

/// How long a notification stays. Some desktops take it away with the program
/// that sent it.
const NOTICE: Duration = Duration::from_secs(20);

/// Until the application runs, GPUI panics on Linux when it cannot reach the
/// desktop, such as when `DISPLAY` names no server. This says so plainly
/// instead. Call the answer once it runs, for the usual report of a panic.
pub(crate) fn explain_failed_start() -> impl FnOnce() {
    let usual = cfg!(target_os = "linux").then(|| {
        let usual = panic::take_hook();
        panic::set_hook(Box::new(|panic| {
            eprintln!("{}\n{panic}", text::NO_DESKTOP);
            process::exit(1);
        }));
        usual
    });
    move || usual.into_iter().for_each(panic::set_hook)
}

/// Whether there is a desktop to open a window on. Without one, GPUI runs on
/// Linux with no window and nothing to say.
pub(crate) fn has_desktop(cx: &App) -> bool {
    !cfg!(target_os = "linux") || cx.graphical_environment().is_some()
}

/// Where the window opens on Linux: Wayland tells GPUI no main display, so its
/// own choice is a size that is larger than many screens.
pub(crate) fn window_bounds(cx: &App) -> Option<WindowBounds> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let screens = cx.displays().into_iter();
    let screens = screens.map(|display| display.bounds().size);
    Some(WindowBounds::Windowed(Bounds::centered(
        None,
        window_size(screens),
        cx,
    )))
}

/// A size that fits every screen, with room for the desktop's own bars.
fn window_size(screens: impl Iterator<Item = Size<Pixels>>) -> Size<Pixels> {
    screens.fold(size(px(1280.), px(800.)), |fitting, screen| {
        fitting.min(&screen.map(|side| side * 0.85))
    })
}

/// The argument that starts the application only to show the notification that
/// follows it.
pub const NOTIFY: &str = "--notify";

/// Says why there is no window, and ends the application. It was perhaps
/// started from the list of applications, where nobody sees the terminal's
/// text, so then the desktop shows it.
pub(crate) async fn give_up(error: &str, cx: &mut AsyncApp) -> ! {
    let advice = text::no_window(error);
    eprintln!("{advice}\n{error}");
    if !std::io::stderr().is_terminal() {
        // GPUI leaves a window without a name behind on Wayland. GNOME would
        // take the notification for that one's, from "Unknown", so a process
        // without a window shows it.
        let shown = cfg!(target_os = "linux")
            && env::current_exe()
                .and_then(|program| Command::new(program).args([NOTIFY, advice]).spawn())
                .is_ok();
        if !shown {
            notify(advice.into(), cx).await;
        }
    }
    process::exit(1);
}

/// Shows a notification for as long as it may take to read.
pub(crate) async fn notify(body: String, cx: &mut AsyncApp) {
    cx.update(|cx| {
        cx.show_system_notification(SystemNotification {
            tag: "no-window".into(),
            title: text::APP_NAME.into(),
            body: body.into(),
            actions: Vec::new(),
        });
    });
    cx.background_executor().timer(NOTICE).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_fits_the_smallest_screen() {
        let laptop = size(px(1366.), px(768.));
        let monitor = size(px(3840.), px(2160.));
        assert_eq!(
            window_size([monitor].into_iter()),
            size(px(1280.), px(800.))
        );
        let fitting = window_size([monitor, laptop].into_iter());
        assert!(fitting.width < laptop.width && fitting.height < laptop.height);
        assert_eq!(window_size([].into_iter()), size(px(1280.), px(800.)));
    }
}

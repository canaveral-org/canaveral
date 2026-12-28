//! What a person has asked of the whole computer: more contrast and less
//! motion. There is no switch of our own for either.

use gpui_kit::{base::apply_system_reduce_motion, App, Global};

use super::theme;
use crate::model::palette::Contrast;

#[derive(Default)]
struct System {
    contrast: Contrast,
    following: bool,
}

impl Global for System {}

/// The contrast in use.
pub fn contrast(cx: &App) -> Contrast {
    cx.try_global::<System>()
        .map_or(Contrast::Usual, |system| system.contrast)
}

/// Shows every window with this contrast.
pub fn set_contrast(contrast: Contrast, cx: &mut App) {
    if self::contrast(cx) != contrast {
        cx.default_global::<System>().contrast = contrast;
        theme::refresh(cx);
    }
}

/// Whether what usually stands apart by its tone alone needs a line around it.
pub fn is_lined(cx: &App) -> bool {
    contrast(cx) == Contrast::More
}

/// How strong the pale band of what is reserved is, on the empty part of a
/// meter or a ring.
pub(super) fn reserved(usual: f32, cx: &App) -> f32 {
    if is_lined(cx) {
        0.7
    } else {
        usual
    }
}

/// How strongly something steps back that is old, gone or not meant now. With
/// more contrast it still does, but its words stay easy to read.
pub fn faded(share: f32, cx: &App) -> f32 {
    match contrast(cx) {
        Contrast::Usual => share,
        Contrast::More => share.max(0.8),
    }
}

/// Reads the wishes again. macOS is asked each time the window becomes the
/// active one, which it does when a person comes back from the settings. A
/// Linux desktop is asked once and then tells of every change.
pub(super) fn read(cx: &mut App) {
    // The platform answers from its own thread, which a test has to do without.
    let scheduler = cx.background_executor().scheduler_executor();
    if scheduler.scheduler().as_test().is_some() {
        return;
    }
    apply_system_reduce_motion(cx);
    if let Some(contrast) = platform::contrast() {
        set_contrast(contrast, cx);
    }
    let system = cx.default_global::<System>();
    if !std::mem::replace(&mut system.following, true) {
        platform::follow(cx);
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use gpui_kit::App;
    use objc2_app_kit::NSWorkspace;

    use crate::model::palette::Contrast;

    pub(super) fn contrast() -> Option<Contrast> {
        let more = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldIncreaseContrast();
        Some(if more {
            Contrast::More
        } else {
            Contrast::Usual
        })
    }

    pub(super) fn follow(_: &mut App) {}
}

#[cfg(target_os = "linux")]
mod platform {
    use ashpd::desktop::settings::{Contrast as Asked, Settings};
    use futures_util::StreamExt as _;
    use gpui_kit::App;

    use crate::model::palette::Contrast;

    pub(super) fn contrast() -> Option<Contrast> {
        None
    }

    pub(super) fn follow(cx: &mut App) {
        cx.spawn(async move |cx| {
            let settings = Settings::new().await.ok()?;
            // Listens before it asks, so that no change falls in between. A
            // desktop can lack the setting and still tell of it later.
            let mut changes = settings.receive_contrast_changed().await.ok()?;
            if let Ok(asked) = settings.contrast().await {
                cx.update(|cx| super::set_contrast(meant(asked), cx));
            }
            while let Some(asked) = changes.next().await {
                cx.update(|cx| super::set_contrast(meant(asked), cx));
            }
            Some(())
        })
        .detach();
    }

    fn meant(asked: Asked) -> Contrast {
        match asked {
            Asked::High => Contrast::More,
            Asked::NoPreference => Contrast::Usual,
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod platform {
    use gpui_kit::App;

    use crate::model::palette::Contrast;

    pub(super) fn contrast() -> Option<Contrast> {
        None
    }

    pub(super) fn follow(_: &mut App) {}
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    use super::*;

    #[gpui_kit::test]
    fn what_steps_back_stays_easy_to_read_with_more_contrast(cx: &mut TestAppContext) {
        cx.update(|cx| {
            super::super::init(cx);
            assert_eq!(faded(0.5, cx), 0.5);
            set_contrast(Contrast::More, cx);
            assert_eq!(faded(0.5, cx), 0.8);
            assert_eq!(faded(1., cx), 1.);
        });
    }
}

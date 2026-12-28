//! The colours that a drawing outside the kit needs, by their job.

use gpui_kit::{component::ActiveTheme as _, App, Hsla};

pub struct Colors {
    pub ink: Hsla,
    /// Supporting text.
    pub quiet: Hsla,
    /// A line or a bar that has to be seen without a hue.
    pub strong: Hsla,
    pub focus: Hsla,
}

pub fn colors(cx: &App) -> Colors {
    let theme = cx.theme();
    Colors {
        ink: theme.foreground,
        quiet: theme.muted_foreground,
        strong: theme.input,
        focus: theme.ring,
    }
}

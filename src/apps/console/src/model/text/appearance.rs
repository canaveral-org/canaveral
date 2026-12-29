//! What Appearance and its dialogs say.

use crate::model::{
    palette::Appearance,
    themes::{Mode, Recovery, ThemeError},
};

pub const TITLE: &str = "Appearance";
pub const LIGHT_AND_DARK: &str = "Light and dark";
pub const LIGHT: &str = "Light";
pub const DARK: &str = "Dark";
pub const AS_SYSTEM: &str = "As the system";
pub const LIGHT_THEME: &str = "Light theme";
pub const DARK_THEME: &str = "Dark theme";
pub const NEUTRAL_LIGHT: &str = "Neutral light";
pub const NEUTRAL_DARK: &str = "Neutral dark";
pub const CLAY: &str = "Clay";
pub const HARBOUR: &str = "Harbour";
pub const MOSS: &str = "Moss";
pub const OWN: &str = "Your own";
pub const INTRO: &str = "Choose a background and text colour, and an accent if you want one.";
pub const ADD: &str = "Make a theme";
pub const IMPORT: &str = "Add from text";
pub const COPY: &str = "Copy shown theme";
pub const COPY_ONE: &str = "Copy";
pub const EDIT: &str = "Change";
pub const DELETE: &str = "Delete";
pub const EDIT_TITLE: &str = "Change theme";
pub const DELETE_TITLE: &str = "Delete theme";
pub const SAVE: &str = "Save";
pub const NAME: &str = "Name";
pub const BACKGROUND: &str = "Background (#rrggbb)";
pub const TEXT: &str = "Text (#rrggbb)";
pub const ACCENT: &str = "Accent (#rrggbb, optional)";
pub const THEME_TEXT: &str = "Theme text";
pub const PASTE: &str = "Paste the text of a theme to preview and save it.";
pub const PREVIEW: &str = "Preview";
pub const SAMPLE_ACTION: &str = "Deploy";
/// The blocks of the preview: a name and how it does.
pub const SAMPLE_WELL: (&str, &str) = ("web", "Healthy");
pub const SAMPLE_TROUBLE: (&str, &str) = ("mailer", "Keeps stopping");
pub const SAMPLE_WAITING: (&str, &str) = ("api", "Not applied yet");
/// What a screen reader says for it.
pub const SAMPLE: &str =
    "Three blocks and a button in these colours: one healthy, one in trouble and one that waits.";
pub const MOVED: &str = "Some colours were changed to stay readable.";
pub const DAMAGED: &str = "Some saved appearance choices could not be read.";
pub const WRITE_FAILED: &str = "This change lasts until you quit. It could not be saved.";
pub const NEWER: &str = "A newer Console wrote these appearance choices.";
pub const DISMISS: &str = "Dismiss";
pub const ORANGE: &str = "Orange marks what is changed and not applied yet. Choose another colour.";
pub const EDIT_CHANGED: &str =
    "The original theme changed or was removed. Your edit was saved as a new theme.";
pub const ALREADY_GONE: &str = "That theme changed or was already removed.";
pub const COPIED: &str = "Theme copied.";
pub const SAVED: &str = "Theme saved.";
pub const DELETED: &str = "Theme deleted.";
pub const SECRET: &str = "Secret";

pub fn recovery(reason: Recovery, path: &std::path::Path) -> String {
    let what = match reason {
        Recovery::Damaged => DAMAGED,
        Recovery::Newer => NEWER,
    };
    format!("{what} The original is kept at {}.", path.display())
}

pub fn write_failed(detail: Option<String>) -> String {
    detail.map_or_else(
        || WRITE_FAILED.into(),
        |detail| {
            if detail.ends_with(WRITE_FAILED) {
                detail
            } else {
                format!("{detail} {WRITE_FAILED}")
            }
        },
    )
}

pub fn mode(mode: Mode) -> &'static str {
    match mode {
        Mode::System => AS_SYSTEM,
        Mode::Light => LIGHT,
        Mode::Dark => DARK,
    }
}

pub fn theme_heading(appearance: Appearance) -> &'static str {
    match appearance {
        Appearance::Light => LIGHT_THEME,
        Appearance::Dark => DARK_THEME,
    }
}

pub fn chosen(name: &str) -> String {
    format!("{name}, selected")
}

pub fn delete(name: &str) -> String {
    format!("Delete the theme “{name}”?")
}

pub fn for_theme(action: &str, name: &str) -> String {
    format!("{action} “{name}”")
}

pub fn error(error: ThemeError) -> &'static str {
    match error {
        ThemeError::TooLong => "Use theme text of 4 KB or less.",
        ThemeError::Object => "Paste a JSON object with a name, background and text colour.",
        ThemeError::Name => "Enter a name of 1 to 40 characters on one line.",
        ThemeError::Background => "Enter a background colour like #131314.",
        ThemeError::Text => "Enter a text colour like #ededee.",
        ThemeError::OrangeText | ThemeError::OrangeAccent => ORANGE,
        ThemeError::Accent => "Enter an accent colour like #3fa7b5, or leave it out.",
    }
}

//! Gives the component library the Console's palette.

use std::rc::Rc;

use gpui_kit::{
    component::{ActiveTheme as _, Theme, ThemeConfig, ThemeConfigColors, ThemeMode},
    App, Context, SharedString, Subscription, Window, WindowAppearance,
};

use super::{system, text_size};
use crate::model::palette::{Appearance, Contrast, Palette, Rgb};

pub(super) fn init(cx: &mut App) {
    configure(cx);
    Theme::update(cx, |theme| {
        // The outer ring is cut off on navigation rows, which clip their
        // content. This draws a line inside the edge of every control instead.
        theme.focus_ring = false;
    });
    apply(appearance(cx.window_appearance()), cx);
}

fn configure(cx: &mut App) {
    let (scale, contrast) = (text_size::scale(cx), system::contrast(cx));
    Theme::update(cx, |theme| {
        theme.light_theme = Rc::new(config(Appearance::Light, contrast, scale));
        theme.dark_theme = Rc::new(config(Appearance::Dark, contrast, scale));
    });
}

/// Shows every window with the size of text and the contrast in use.
pub(super) fn refresh(cx: &mut App) {
    configure(cx);
    apply(shown(cx), cx);
}

/// Keeps the theme in the appearance the system has for this window, with the
/// contrast and the motion a person has asked for. There is no switch of our
/// own: they have already chosen for the whole machine.
pub fn follow_system<T: 'static>(window: &mut Window, cx: &mut Context<T>) -> Subscription {
    system::read(cx);
    apply(appearance(window.appearance()), cx);
    let look = window.observe_window_appearance(|window, cx| {
        system::read(cx);
        apply(appearance(window.appearance()), cx);
    });
    let wishes = cx.observe_window_activation(window, |_, window, cx| {
        if window.is_window_active() {
            system::read(cx);
        }
    });
    Subscription::join(look, wishes)
}

/// Shows every window in this appearance.
pub fn apply(appearance: Appearance, cx: &mut App) {
    Theme::change(mode(appearance), None, cx);
}

/// The appearance in use.
pub fn shown(cx: &App) -> Appearance {
    if cx.theme().is_dark() {
        Appearance::Dark
    } else {
        Appearance::Light
    }
}

/// The font for what programs write.
pub fn mono(cx: &App) -> SharedString {
    cx.theme().mono_font_family.clone()
}

fn appearance(system: WindowAppearance) -> Appearance {
    match system {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => Appearance::Dark,
        WindowAppearance::Light | WindowAppearance::VibrantLight => Appearance::Light,
    }
}

fn mode(appearance: Appearance) -> ThemeMode {
    match appearance {
        Appearance::Light => ThemeMode::Light,
        Appearance::Dark => ThemeMode::Dark,
    }
}

fn config(appearance: Appearance, contrast: Contrast, scale: f32) -> ThemeConfig {
    let mut config = ThemeConfig::default();
    config.name = match appearance {
        Appearance::Light => "Canaveral light",
        Appearance::Dark => "Canaveral dark",
    }
    .into();
    config.mode = mode(appearance);
    // The library measures nearly everything by the text.
    config.font_size = Some(text_size::TEXT * scale);
    config.mono_font_size = Some(text_size::MONO * scale);
    config.radius = Some(6);
    // Dialogs and sheets have soft, large corners.
    config.radius_lg = Some(20);
    // On a dark canvas a lighter surface carries the depth, not a shadow.
    config.shadow = Some(appearance == Appearance::Light);
    config.colors = colors(Palette::of(appearance, contrast));
    config
}

/// The roles the library cannot derive from another one, or derives in a way
/// the palette does not want. The rest follows from these.
fn colors(palette: &Palette) -> ThemeConfigColors {
    let hex = |Rgb(value)| -> Option<SharedString> { Some(format!("#{value:06x}").into()) };
    let mut colors = ThemeConfigColors::default();

    colors.background = hex(palette.canvas);
    colors.foreground = hex(palette.ink);
    colors.muted = hex(palette.grouped);
    colors.muted_foreground = hex(palette.quiet);
    colors.border = hex(palette.edge);
    colors.input = hex(palette.control_edge);
    colors.ring = hex(palette.focus);
    colors.popover = hex(palette.raised);
    colors.group_box = hex(palette.grouped);
    colors.accent = hex(palette.hover);

    colors.primary = hex(palette.action);
    colors.primary_foreground = hex(palette.action_ink);
    colors.secondary = hex(palette.hover);

    colors.sidebar = hex(palette.grouped);
    colors.sidebar_accent = hex(palette.selected);

    // Success and information are said in words and symbols, not in a hue.
    colors.success = hex(palette.ink);
    colors.info = hex(palette.ink);
    colors.warning = hex(palette.warning);
    colors.warning_foreground = hex(palette.alert_ink);
    colors.danger = hex(palette.danger);
    colors.danger_foreground = hex(palette.alert_ink);
    colors.list_highlight_foreground = hex(palette.ink);

    // The accent marks one series. The others are steps of grey.
    colors.chart_1 = hex(palette.accent);
    colors.chart_2 = hex(palette.ink);
    colors.chart_3 = hex(palette.quiet);
    colors.chart_4 = hex(palette.control_edge);
    colors.chart_5 = hex(palette.edge);
    colors
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Hsla, TestAppContext};

    use super::*;

    fn hsla(Rgb(value): Rgb) -> Hsla {
        gpui_kit::rgb(value).into()
    }

    #[gpui_kit::test]
    fn each_appearance_shows_its_own_palette(cx: &mut TestAppContext) {
        cx.update(|cx| {
            super::super::init(cx);
            // There and back: nothing of one appearance stays in the other.
            let (light, dark) = (Appearance::Light, Appearance::Dark);
            for (appearance, contrast) in [
                (light, Contrast::Usual),
                (dark, Contrast::Usual),
                (dark, Contrast::More),
                (light, Contrast::More),
                (light, Contrast::Usual),
            ] {
                system::set_contrast(contrast, cx);
                apply(appearance, cx);
                let palette = Palette::of(appearance, contrast);
                assert_eq!(super::super::palette(cx), palette);
                let theme = cx.theme();
                assert_eq!(theme.is_dark(), appearance == Appearance::Dark);
                assert_eq!(theme.shadow, appearance == Appearance::Light);
                for (token, role) in [
                    (theme.background, palette.canvas),
                    (theme.foreground, palette.ink),
                    (theme.muted_foreground, palette.quiet),
                    (theme.popover, palette.raised),
                    (theme.sidebar, palette.grouped),
                    (theme.sidebar_accent, palette.selected),
                    (theme.primary, palette.action),
                    (theme.primary_foreground, palette.action_ink),
                    (theme.danger, palette.danger),
                    (theme.warning, palette.warning),
                    (theme.success, palette.ink),
                    (theme.ring, palette.focus),
                    (theme.border, palette.edge),
                    (theme.input, palette.control_edge),
                    (theme.chart_1, palette.accent),
                ] {
                    assert_eq!(token, hsla(role), "{appearance:?} {role:06x?}");
                }
                // Painted surfaces come from a second copy of the colours.
                assert_eq!(theme.tokens.sidebar.color, hsla(palette.grouped));
            }
        });
    }

    #[gpui_kit::test]
    fn the_size_of_the_text_stays_when_the_appearance_changes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            super::super::init(cx);
            text_size::set(150, cx);
            for appearance in [Appearance::Dark, Appearance::Light] {
                apply(appearance, cx);
                assert_eq!(f32::from(cx.theme().font_size), 24.);
                assert_eq!(f32::from(cx.theme().mono_font_size), 19.5);
            }
            text_size::set(100, cx);
            assert_eq!(f32::from(cx.theme().font_size), 16.);
        });
    }

    #[test]
    fn every_system_appearance_has_a_palette() {
        use WindowAppearance::*;
        assert_eq!(
            [Light, VibrantLight].map(appearance),
            [Appearance::Light; 2]
        );
        assert_eq!([Dark, VibrantDark].map(appearance), [Appearance::Dark; 2]);
    }
}

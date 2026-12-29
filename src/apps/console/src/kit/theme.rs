//! Gives the component library the Console's palette.

use std::{path::PathBuf, rc::Rc};

use gpui_kit::{
    component::{ActiveTheme as _, Theme, ThemeConfig, ThemeConfigColors, ThemeMode},
    App, Context, Global, SharedString, Subscription, Window, WindowAppearance,
};

use super::{system, text_size, theme_store::Store};
use crate::model::{
    palette::{Appearance, Palette, Rgb},
    themes::Themes,
};

struct Choices {
    themes: Themes,
    store: Option<Store>,
    notice: Option<&'static str>,
}

impl Global for Choices {}

struct Palettes {
    light: Palette,
    dark: Palette,
}

impl Global for Palettes {}

struct SystemAppearance(Appearance);

impl Global for SystemAppearance {}

pub fn kept_in(path: Option<PathBuf>, cx: &mut App) {
    use crate::model::text::appearance::DAMAGED;

    let store = path.map(Store);
    let mut notice = None;
    let themes = store.as_ref().and_then(|store| match store.read() {
        Ok(None) => None,
        Ok(Some(text)) => Themes::from_text(&text).or_else(|| {
            notice = Some(DAMAGED);
            None
        }),
        Err(_) => {
            notice = Some(DAMAGED);
            None
        }
    });
    cx.set_global(Choices {
        themes: themes.unwrap_or_default(),
        store,
        notice,
    });
    refresh(cx);
}

pub fn choices(cx: &App) -> &Themes {
    &cx.global::<Choices>().themes
}

pub fn notice(cx: &App) -> Option<&'static str> {
    cx.global::<Choices>().notice
}

pub fn change(cx: &mut App, edit: impl FnOnce(&mut Themes)) {
    let state = cx.global_mut::<Choices>();
    edit(&mut state.themes);
    state.notice = state
        .store
        .as_ref()
        .and_then(|store| store.write(&state.themes.to_text()).err())
        .map(|_| crate::model::text::appearance::WRITE_FAILED);
    refresh(cx);
}

pub fn palette_for(appearance: Appearance, cx: &App) -> &Palette {
    let palettes = cx.global::<Palettes>();
    match appearance {
        Appearance::Light => &palettes.light,
        Appearance::Dark => &palettes.dark,
    }
}

pub(super) fn init(cx: &mut App) {
    cx.set_global(SystemAppearance(appearance(cx.window_appearance())));
    kept_in(None, cx);
    Theme::update(cx, |theme| {
        // The outer ring is cut off on navigation rows, which clip their
        // content. This draws a line inside the edge of every control instead.
        theme.focus_ring = false;
    });
}

fn configure(cx: &mut App) {
    let (scale, contrast) = (text_size::scale(cx), system::contrast(cx));
    let [light, dark] = [Appearance::Light, Appearance::Dark]
        .map(|appearance| Palette::derive(&choices(cx).chosen(appearance), contrast).palette);
    cx.set_global(Palettes { light, dark });
    Theme::update(cx, |theme| {
        theme.light_theme = Rc::new(config(Appearance::Light, &light, scale));
        theme.dark_theme = Rc::new(config(Appearance::Dark, &dark, scale));
    });
}

/// Shows every window with the size of text and the contrast in use.
pub(super) fn refresh(cx: &mut App) {
    configure(cx);
    show(cx);
}

/// Keeps the theme in the appearance the system has for this window, with the
/// contrast and the motion a person has asked for.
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

/// Applies a system appearance change to the person's choice.
pub fn apply(appearance: Appearance, cx: &mut App) {
    cx.set_global(SystemAppearance(appearance));
    show(cx);
}

fn show(cx: &mut App) {
    let appearance = choices(cx)
        .mode
        .appearance(cx.global::<SystemAppearance>().0);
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

fn config(appearance: Appearance, palette: &Palette, scale: f32) -> ThemeConfig {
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
    config.colors = colors(palette);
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
    colors.primary_hover = hex(palette.action_hover);
    colors.primary_active = hex(palette.action_pressed);
    colors.secondary = hex(palette.raised);
    colors.secondary_hover = hex(palette.hover);
    colors.secondary_active = hex(palette.selected);
    colors.button = hex(palette.raised);
    colors.button_hover = hex(palette.hover);
    colors.button_active = hex(palette.selected);

    colors.sidebar = hex(palette.chrome);
    colors.sidebar_accent = hex(palette.selected);
    colors.selection = hex(palette.selected);
    colors.caret = hex(palette.ink);
    colors.list_active = hex(palette.selected);
    colors.list_active_border = hex(palette.focus);
    colors.list_hover = hex(palette.hover);
    colors.link = hex(palette.ink);
    colors.link_hover = hex(palette.ink);
    colors.link_active = hex(palette.ink);

    // Success and information are said in words and symbols, not in a hue.
    colors.success = hex(palette.ink);
    colors.info = hex(palette.ink);
    colors.warning = hex(palette.warning);
    colors.warning_foreground = hex(palette.alert_ink);
    colors.danger = hex(palette.danger);
    colors.danger_foreground = hex(palette.alert_ink);
    colors.button_warning = hex(palette.warning_tint);
    colors.button_warning_hover = hex(palette.hover);
    colors.button_warning_active = hex(palette.selected);
    colors.button_danger = hex(palette.danger_tint);
    colors.button_danger_hover = hex(palette.hover);
    colors.button_danger_active = hex(palette.selected);
    colors.list_highlight_foreground = hex(palette.ink);

    colors.chart_1 = hex(palette.ink);
    colors.chart_2 = hex(palette.service);
    colors.chart_3 = hex(palette.quiet);
    colors.chart_4 = hex(palette.volume);
    colors.chart_5 = hex(palette.vm);
    colors
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Hsla, TestAppContext};

    use super::*;
    use crate::model::palette::Contrast;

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
                    (theme.sidebar, palette.chrome),
                    (theme.sidebar_accent, palette.selected),
                    (theme.primary, palette.action),
                    (theme.primary_foreground, palette.action_ink),
                    (theme.danger, palette.danger),
                    (theme.warning, palette.warning),
                    (theme.success, palette.ink),
                    (theme.ring, palette.focus),
                    (theme.border, palette.edge),
                    (theme.input, palette.control_edge),
                    (theme.chart_1, palette.ink),
                ] {
                    assert_eq!(token, hsla(role), "{appearance:?} {role:06x?}");
                }
                // Painted surfaces come from a second copy of the colours.
                assert_eq!(theme.tokens.sidebar.color, hsla(palette.chrome));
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

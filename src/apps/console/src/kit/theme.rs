//! Gives the component library the Console's palette.

use std::{collections::VecDeque, path::PathBuf, rc::Rc, sync::Arc};

use gpui_kit::{
    App, Context, Global, SharedString, Subscription, Window, WindowAppearance,
    component::{ActiveTheme as _, Theme, ThemeConfig, ThemeConfigColors, ThemeMode},
};

use super::{system, text_size, theme_store::Store};
use crate::model::{
    palette::{Appearance, Contrast, Derived, Palette, Rgb},
    text::appearance as words,
    themes::{Mode, Recovery, Theme as UserTheme, Themes},
};

/// What a change did, for whoever made it.
pub enum Said {
    /// The page itself shows it. Only a screen reader needs the words.
    Heard(String),
    /// Nobody would see it from the page alone.
    Shown(&'static str),
}

/// It can run again: a change that could not be saved goes along with the next.
pub(super) type Edit = Arc<dyn Fn(&mut Themes) -> Said + Send + Sync>;

struct Choices {
    themes: Themes,
    store: Option<Store>,
    notice: Option<String>,
    outcome: Option<&'static str>,
    seen: Option<Recovery>,
    pending: VecDeque<Edit>,
    writing: bool,
    /// The changes that `themes` has and the file has not, in their order.
    unsaved: Vec<Edit>,
}

impl Global for Choices {}

struct Palettes {
    light: Palette,
    dark: Palette,
}

impl Global for Palettes {}

struct SystemAppearance {
    known: Appearance,
    override_mode: Mode,
}

impl Global for SystemAppearance {}

pub fn kept_in(path: Option<PathBuf>, cx: &mut App) {
    let store = path.map(Store);
    let (themes, seen) = store.as_ref().map_or_default(Store::load);
    let notice = store
        .as_ref()
        .and_then(|store| seen.map(|reason| words::recovery(reason, &store.0)));
    cx.set_global(Choices {
        themes,
        store,
        notice,
        outcome: None,
        seen,
        pending: VecDeque::new(),
        writing: false,
        unsaved: Vec::new(),
    });
    refresh(cx);
}

pub fn choices(cx: &App) -> &Themes {
    &cx.global::<Choices>().themes
}

pub fn notice(cx: &App) -> Option<String> {
    let state = cx.global::<Choices>();
    let parts = [state.outcome, state.notice.as_deref()];
    let shown = parts.into_iter().flatten().collect::<Vec<_>>();
    (!shown.is_empty()).then(|| shown.join(" "))
}

pub fn dismiss_notice(cx: &mut App) {
    if notice(cx).is_some() {
        let state = cx.global_mut::<Choices>();
        (state.notice, state.outcome) = (None, None);
    }
}

/// Whether some changes last only until the person quits.
pub fn unsaved(cx: &App) -> bool {
    !cx.global::<Choices>().unsaved.is_empty()
}

pub fn save_again(cx: &mut App) {
    change(cx, |_| Said::Heard(words::KEPT.into()));
}

pub fn change(cx: &mut App, edit: impl Fn(&mut Themes) -> Said + Send + Sync + 'static) {
    let state = cx.global_mut::<Choices>();
    if state.store.is_none() {
        let said = edit(&mut state.themes);
        tell(said, true, cx);
        refresh(cx);
        return;
    }
    state.pending.push_back(Arc::new(edit));
    write_next(cx);
}

fn tell(said: Said, kept: bool, cx: &mut App) {
    let (outcome, mut aloud) = match said {
        Said::Heard(text) => (None, kept.then_some(text)),
        Said::Shown(text) => (Some(text), Some(text.to_owned())),
    };
    if !kept {
        aloud = Some(aloud.map_or_else(
            || words::WRITE_FAILED.into(),
            |text| format!("{text} {}", words::WRITE_FAILED),
        ));
    }
    cx.global_mut::<Choices>().outcome = outcome;
    if let Some(aloud) = aloud {
        super::announce(&aloud, cx);
    }
}

fn write_next(cx: &mut App) {
    let state = cx.global_mut::<Choices>();
    if state.writing {
        return;
    }
    let Some(edit) = state.pending.pop_front() else {
        return;
    };
    let store = state.store.clone().expect("edits are queued for a store");
    let (shown, unsaved, next) = (state.themes.clone(), state.unsaved.clone(), edit.clone());
    state.writing = true;
    let write = crate::bridge::run_blocking(cx, move || store.change(shown, &unsaved, &*next));
    cx.spawn(async move |cx| {
        let changed = write.await;
        cx.update(|cx| {
            let state = cx.global_mut::<Choices>();
            state.themes = changed.themes;
            state.writing = false;
            if let Some((reason, path)) = changed.recovery {
                state.notice = Some(words::recovery(reason, &path));
            }
            if changed.kept {
                state.seen = None;
                state.unsaved.clear();
            } else {
                state.unsaved.push(edit);
            }
            tell(changed.said, changed.kept, cx);
            refresh(cx);
            write_next(cx);
        });
    })
    .detach();
}

pub fn reload(cx: &mut App) {
    let state = cx.global_mut::<Choices>();
    if state.writing || !state.unsaved.is_empty() {
        return;
    }
    let Some(store) = &state.store else {
        return;
    };
    let (themes, recovered) = store.load();
    let notice_changed = recovered != state.seen;
    if notice_changed {
        if let Some(reason) = recovered {
            state.notice = Some(words::recovery(reason, &store.0));
        }
        state.seen = recovered;
    }
    if themes != state.themes || notice_changed {
        state.themes = themes;
        refresh(cx);
    }
}

pub fn palette_for(appearance: Appearance, cx: &App) -> &Palette {
    let palettes = cx.global::<Palettes>();
    match appearance {
        Appearance::Light => &palettes.light,
        Appearance::Dark => &palettes.dark,
    }
}

pub(super) fn init(cx: &mut App) {
    cx.set_global(SystemAppearance {
        known: appearance(cx.window_appearance()),
        override_mode: Mode::System,
    });
    kept_in(None, cx);
    Theme::update(cx, |theme| {
        // The outer ring is cut off on navigation rows, which clip their
        // content. This draws a line inside the edge of every control instead.
        theme.focus_ring = false;
    });
}

// The component library composites this share of the field edge over the
// surface behind the input and the normal outline button.
const DARK_FIELD_SHARE: f32 = 0.30;

pub fn derive(theme: &UserTheme, contrast: Contrast) -> Derived {
    Palette::with_field(theme, contrast, |ground, edge| match theme.appearance() {
        Appearance::Light => ground,
        Appearance::Dark => ground.towards(edge, DARK_FIELD_SHARE),
    })
}

fn configure(cx: &mut App) {
    let (scale, contrast) = (text_size::scale(cx), system::contrast(cx));
    let [light, dark] = [Appearance::Light, Appearance::Dark]
        .map(|appearance| derive(&choices(cx).chosen(appearance), contrast).palette);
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
        if choices(cx).mode == Mode::System {
            apply(appearance(window.appearance()), cx);
        }
    });
    let wishes = cx.observe_window_activation(window, |_, window, cx| {
        if window.is_window_active() {
            reload(cx);
            system::read(cx);
        }
    });
    Subscription::join(look, wishes)
}

/// Applies a system appearance change to the person's choice.
pub fn apply(appearance: Appearance, cx: &mut App) {
    cx.global_mut::<SystemAppearance>().known = appearance;
    show(cx);
}

fn show(cx: &mut App) {
    let choice = choices(cx).mode;
    if cx.global::<SystemAppearance>().override_mode != choice {
        cx.global_mut::<SystemAppearance>().override_mode = choice;
        cx.set_window_appearance(chrome_appearance(choice));
        // The app may have stopped receiving system changes while it forced
        // an appearance. Once released, ask for the current system value.
        #[cfg(target_os = "macos")]
        if choice == Mode::System {
            cx.global_mut::<SystemAppearance>().known = appearance(cx.window_appearance());
        }
    }
    let appearance = choice.appearance(cx.global::<SystemAppearance>().known);
    Theme::change(mode(appearance), None, cx);
}

fn chrome_appearance(choice: Mode) -> Option<WindowAppearance> {
    match choice {
        Mode::System => None,
        Mode::Light => Some(WindowAppearance::Light),
        Mode::Dark => Some(WindowAppearance::Dark),
    }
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
    // The page brings its fonts. Everywhere else the system has them.
    #[cfg(target_arch = "wasm32")]
    {
        config.mono_font_family = Some("IBM Plex Mono".into());
    }
    config.radius = Some(super::measure::CONTROL_RADIUS);
    // Dialogs and sheets have soft, large corners.
    config.radius_lg = Some(super::measure::DIALOG_RADIUS);
    config.shadow = Some(false);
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
                let derived = derive(
                    &crate::model::themes::BuiltIn::neutral(appearance).theme(),
                    contrast,
                );
                let palette = &derived.palette;
                assert_eq!(super::super::palette(cx), palette);
                let theme = cx.theme();
                assert_eq!(theme.is_dark(), appearance == Appearance::Dark);
                assert!(!theme.shadow);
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
                assert_eq!(f32::from(cx.theme().mono_font_size), 18.75);
            }
            text_size::set(100, cx);
            assert_eq!(f32::from(cx.theme().font_size), 16.);
        });
    }

    #[gpui_kit::test]
    fn dark_fields_and_outline_buttons_keep_text_and_hints_readable(cx: &mut TestAppContext) {
        use crate::model::themes::BuiltIn;
        use gpui_kit::{Rgba, rgb};

        cx.update(|cx| {
            super::super::init(cx);
            for built_in in [BuiltIn::NeutralDark, BuiltIn::Harbour, BuiltIn::Moss] {
                for (contrast, minimum) in [(Contrast::Usual, 4.5), (Contrast::More, 7.)] {
                    let p = derive(&built_in.theme(), contrast).palette;
                    let mut theme = cx.theme().clone();
                    theme.mode = ThemeMode::Dark;
                    theme.apply_config(&Rc::new(config(Appearance::Dark, &p, 1.)));
                    let fill = Rgba::from(theme.input_background());
                    assert!((fill.a - DARK_FIELD_SHARE).abs() < 0.001);
                    let border = rgb(p.control_edge.0);
                    assert!(
                        (fill.r - border.r).abs() < 0.003
                            && (fill.g - border.g).abs() < 0.003
                            && (fill.b - border.b).abs() < 0.003
                    );
                    assert_eq!(theme.button, theme.input_background());
                    for ground in [p.canvas, p.raised, p.grouped, p.selected] {
                        let pixel = rgb(ground.0).blend(fill);
                        let [r, g, b] =
                            [pixel.r, pixel.g, pixel.b].map(|c| (c * 255.).round() as u32);
                        let actual = Rgb(r << 16 | g << 8 | b);
                        let expected = ground.towards(p.control_edge, DARK_FIELD_SHARE);
                        assert!(
                            actual
                                .0
                                .to_be_bytes()
                                .into_iter()
                                .zip(expected.0.to_be_bytes())
                                .all(|(a, b)| a.abs_diff(b) <= 1)
                        );
                        assert!(
                            p.ink.contrast(actual) >= minimum,
                            "ink {built_in:?} {contrast:?}"
                        );
                        assert!(
                            p.quiet.contrast(actual) >= minimum,
                            "hint {built_in:?} {contrast:?}"
                        );
                    }
                }
            }
        });
    }

    #[test]
    fn native_chrome_is_forced_only_for_an_explicit_mode() {
        assert_eq!(chrome_appearance(Mode::System), None);
        assert_eq!(
            chrome_appearance(Mode::Light),
            Some(WindowAppearance::Light)
        );
        assert_eq!(chrome_appearance(Mode::Dark), Some(WindowAppearance::Dark));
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

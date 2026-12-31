//! The colours of the interface, named by their job.

use std::sync::OnceLock;

use super::themes::{BuiltIn, Theme, ThemeError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Appearance {
    Light,
    Dark,
}

/// How strongly things stand out from what they are on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Contrast {
    #[default]
    Usual,
    /// What a person asks the whole system for: text far from its ground, and
    /// a clear line around everything that has one.
    More,
}

impl Contrast {
    /// How strong a line is that is paler than its colour.
    pub fn line(self, usual: f32) -> f32 {
        match self {
            Self::Usual => usual,
            Self::More => usual.max(0.7),
        }
    }

    /// How strong the ink is on the part of a ring or a meter that is not
    /// filled.
    pub fn track(self) -> f32 {
        match self {
            Self::Usual => 0.09,
            Self::More => 0.3,
        }
    }

    /// How strong a pale band is that ends in a mark. With more contrast only
    /// the mark is left: a firmer band would look like what is over it.
    pub fn band(self, usual: f32) -> f32 {
        match self {
            Self::Usual => usual,
            Self::More => 0.,
        }
    }
}

/// A colour as `0xRRGGBB`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    /// The background of the content.
    pub canvas: Rgb,
    /// The background of the bars around the content.
    pub chrome: Rgb,
    /// The navigation and groups of related content.
    pub grouped: Rgb,
    /// Dialogs, menus and other surfaces above the content.
    pub raised: Rgb,
    /// A row or control under the pointer.
    pub hover: Rgb,
    /// The selected row, always beside a mark.
    pub selected: Rgb,
    pub ink: Rgb,
    /// Supporting text.
    pub quiet: Rgb,
    /// The fill of the main action, and the text on it.
    pub action: Rgb,
    pub action_ink: Rgb,
    pub action_hover: Rgb,
    pub action_pressed: Rgb,
    /// A separation that space alone leaves unclear.
    pub edge: Rgb,
    /// The boundary of a field.
    pub control_edge: Rgb,
    /// Keyboard focus.
    pub focus: Rgb,
    pub warning: Rgb,
    pub danger: Rgb,
    pub warning_tint: Rgb,
    pub danger_tint: Rgb,
    /// The text on a warning or danger fill.
    pub alert_ink: Rgb,
    /// Something that does what it should, always beside a word.
    pub good: Rgb,
    /// A mark, edge or line for a change waiting to be applied.
    pub change: Rgb,
    /// What lies on a card: the ground of an icon, and the empty part of a
    /// meter.
    pub tile: Rgb,
    /// The kinds of things people run. See [`super::look::Kind`].
    pub service: Rgb,
    pub database: Rgb,
    pub volume: Rgb,
    pub vm: Rgb,
    pub address: Rgb,
    pub secret: Rgb,
}

/// The colours in use and whether the person's choices needed adjustment.
pub struct Derived {
    pub palette: Palette,
    pub adjusted: bool,
    pub orange: Option<ThemeError>,
}

const BLACK: Rgb = Rgb(0);
const WHITE: Rgb = Rgb(0x00ff_ffff);
const CHANGE: Rgb = Rgb(0x00ea_4b0b);
// How far every other colour that a person can press or choose stays from it,
// in OKLab. Closer than this, the eye takes both for the same orange.
const APART: f64 = 0.12;

impl Palette {
    pub fn of(appearance: Appearance, contrast: Contrast) -> &'static Self {
        static NEUTRALS: OnceLock<[Palette; 4]> = OnceLock::new();
        let palettes = NEUTRALS.get_or_init(|| {
            [
                (Appearance::Light, Contrast::Usual),
                (Appearance::Dark, Contrast::Usual),
                (Appearance::Light, Contrast::More),
                (Appearance::Dark, Contrast::More),
            ]
            .map(|(appearance, contrast)| {
                Self::derive(&BuiltIn::neutral(appearance).theme(), contrast).palette
            })
        });
        &palettes[usize::from(appearance == Appearance::Dark)
            + 2 * usize::from(contrast == Contrast::More)]
    }

    pub fn derive(theme: &Theme, contrast: Contrast) -> Derived {
        Self::with_field(theme, contrast, |ground, _| ground)
    }

    pub(crate) fn with_field(
        theme: &Theme,
        contrast: Contrast,
        field: impl Fn(Rgb, Rgb) -> Rgb,
    ) -> Derived {
        let mut seed = theme.clone();
        let end = if theme.appearance() == Appearance::Dark {
            WHITE
        } else {
            BLACK
        };
        let orange = |p: &Self| {
            [
                p.ink,
                p.action,
                p.action_hover,
                p.action_pressed,
                p.focus,
                p.selected,
            ]
            .into_iter()
            .any(|colour| colour.is_change_orange() || colour.distance(p.change) < APART)
        };
        // What ships with the Console is never refused, also not a copy with
        // another name. Its colours move away instead.
        let colours = |theme: &Theme| (theme.background, theme.text, theme.accent);
        let built_in = BuiltIn::ALL
            .into_iter()
            .any(|built_in| colours(&built_in.theme()) == colours(theme));
        let fit = |seed: &Theme| {
            let (mut p, ground) = Self::fit_field(seed, contrast, &field);
            if built_in {
                let change = p.change;
                for colour in [
                    &mut p.focus,
                    &mut p.action,
                    &mut p.action_hover,
                    &mut p.action_pressed,
                    &mut p.service,
                    &mut p.database,
                    &mut p.volume,
                    &mut p.vm,
                    &mut p.secret,
                    &mut p.address,
                ] {
                    *colour = (0..=50)
                        .map(|step| colour.towards(end, step as f32 / 50.))
                        .find(|candidate| candidate.distance(change) >= APART)
                        .unwrap_or(end);
                }
            }
            (p, ground)
        };
        let mut refused = None;
        if seed.text.is_change_orange() {
            seed.text = end;
            refused = Some(ThemeError::OrangeText);
        }
        if seed.accent.is_some_and(Rgb::is_change_orange) {
            seed.accent = None;
            refused = Some(ThemeError::OrangeAccent);
        }
        let (mut palette, mut ground) = fit(&seed);
        if orange(&palette) && seed.accent.take().is_some() {
            refused = Some(ThemeError::OrangeAccent);
            (palette, ground) = fit(&seed);
        }
        if orange(&palette) {
            refused = Some(ThemeError::OrangeText);
            seed.text = end;
            (palette, ground) = fit(&seed);
        }
        // A chosen orange ground can tint a neutral selection towards the
        // reserved colour. Use the plain neutral ground if that still happens.
        if orange(&palette) {
            seed.background = if end == WHITE { BLACK } else { WHITE };
            (palette, ground) = fit(&seed);
        }
        Derived {
            adjusted: ground != theme.background
                || (refused != Some(ThemeError::OrangeText) && palette.ink != theme.text)
                || (refused.is_none()
                    && theme
                        .accent
                        .is_some_and(|accent| accent != palette.focus || accent != palette.action)),
            palette,
            orange: refused,
        }
    }

    /// A dark field mixes a light edge into its surface. If even white cannot
    /// be read on that mix, move the dark background a little further out.
    fn fit_field(
        theme: &Theme,
        contrast: Contrast,
        field: &impl Fn(Rgb, Rgb) -> Rgb,
    ) -> (Self, Rgb) {
        let mut seed = theme.clone();
        let minimum = contrast.levels().0;
        for step in 0..50 {
            seed.background = theme.background.towards(BLACK, step as f32 / 50.);
            let (palette, ground) = Self::derive_colours(&seed, contrast, field);
            if theme.appearance() == Appearance::Light
                || palette.grounds().iter().all(|ground| {
                    let surface = field(*ground, palette.control_edge);
                    palette.quiet.contrast(surface) >= minimum
                        && palette.ink.contrast(surface) >= minimum
                })
            {
                return (palette, ground);
            }
        }
        seed.background = BLACK;
        Self::derive_colours(&seed, contrast, field)
    }

    fn grounds(&self) -> [Rgb; 7] {
        [
            self.chrome,
            self.canvas,
            self.grouped,
            self.raised,
            self.hover,
            self.selected,
            self.tile,
        ]
    }

    /// The colours, and the background that the surfaces were built from.
    fn derive_colours(
        theme: &Theme,
        contrast: Contrast,
        field: &impl Fn(Rgb, Rgb) -> Rgb,
    ) -> (Self, Rgb) {
        let dark = theme.appearance() == Appearance::Dark;
        let (end, outside) = if dark { (WHITE, BLACK) } else { (BLACK, WHITE) };
        let (text_level, edge_level) = contrast.levels();
        let (chosen, text, accent) = (theme.background, theme.text, theme.accent);
        let ground = (0..=50)
            .map(|step| chosen.towards(outside, step as f32 / 50.))
            .find(|background| background.contrast(end) >= 14.)
            .unwrap_or(outside);
        let ink = text.readable(&[ground, ground.towards(text, 0.12)], end, 7.);
        let up = |share| {
            if dark {
                ground.towards(ink, share)
            } else {
                ground.towards(WHITE, 0.75)
            }
        };
        let canvas = if dark {
            ground.towards(BLACK, 0.12)
        } else {
            ground.towards(ink, 0.012)
        };
        let grouped = up(0.028);
        let chrome = grouped;
        let raised = up(0.06);
        let hover = chrome.towards(ink, 0.075);
        let selected_share = if dark { 0.115 } else { 0.085 };
        // Build the selected surface with the focus colour, then check the
        // marks and the text on it too.
        let focus = accent.unwrap_or(ink);
        let focus = focus.readable(
            &[
                chrome,
                canvas,
                grouped,
                raised,
                hover,
                chrome.towards(ink, selected_share),
            ],
            end,
            edge_level,
        );
        let selected = chrome.towards(focus, selected_share);
        let tile = selected;
        let grounds = [chrome, canvas, grouped, raised, hover, selected, tile];
        let control_edge = chrome.towards(ink, 0.3).readable(&grounds, end, edge_level);
        let text_grounds = grounds
            .into_iter()
            .chain(grounds.map(|ground| field(ground, control_edge)))
            .collect::<Vec<_>>();
        let ink = ink.readable(&text_grounds, end, text_level);
        let focus = if accent.is_some() {
            focus.readable(&grounds, end, edge_level)
        } else {
            ink
        };
        let quiet = ink
            .towards(chrome, 0.42)
            .readable(&text_grounds, end, text_level);
        let edge = if contrast == Contrast::More {
            control_edge
        } else {
            chrome.towards(ink, if dark { 0.15 } else { 0.13 })
        };

        let chosen_action = accent.unwrap_or(ink);
        let mut action = chosen_action.readable(&grounds, end, edge_level);
        let action_ink = if action.contrast(WHITE) >= action.contrast(BLACK) {
            WHITE
        } else {
            BLACK
        };
        let action_ink = if action.contrast(action_ink) >= text_level {
            action_ink
        } else {
            // Moving away from the grounds leaves the button's edge visible.
            action = action.readable(&[outside], end, text_level);
            outside
        };

        let action_state = |share| {
            let shade = action.towards(action_ink.opposite(), share);
            if shade.contrast(action_ink) >= text_level
                && grounds
                    .iter()
                    .all(|ground| shade.contrast(*ground) >= edge_level)
            {
                shade
            } else {
                action
            }
        };

        let [good, warning, danger, service, database, volume, vm, secret] = if dark {
            [
                0x004c_c38a,
                0x00e0_b13d,
                0x00f2_756a,
                0x007f_b0f5,
                0x00cf_a58f,
                0x00b7_9af0,
                0x005c_c7c4,
                0x00e8_90d0,
            ]
        } else {
            [
                0x001f_7a4a,
                0x007d_6200,
                0x00bf_2f26,
                0x002b_5fb0,
                0x007d_5341,
                0x0074_47b8,
                0x000b_6b6b,
                0x0097_307f,
            ]
        }
        .map(|colour| Rgb(colour).readable(&grounds, end, text_level));
        let tint = |colour| grouped.towards(colour, if dark { 0.09 } else { 0.07 });
        let status = |colour: Rgb| {
            // Status can also be the foreground of a tinted surface. The
            // filled action uses the opposite ink on the same status hue.
            colour.readable(
                &[tint(colour), grouped.towards(colour, 0.2), outside],
                end,
                text_level,
            )
        };

        let palette = Self {
            chrome,
            canvas,
            grouped,
            raised,
            hover,
            selected,
            ink,
            quiet,
            action,
            action_ink,
            action_hover: action_state(0.08),
            action_pressed: action_state(0.16),
            edge,
            control_edge,
            focus,
            warning: status(warning),
            danger: status(danger),
            warning_tint: tint(warning),
            danger_tint: tint(danger),
            alert_ink: outside,
            good: status(good),
            change: CHANGE.readable(&grounds, end, edge_level),
            tile,
            service,
            database,
            volume,
            vm,
            address: quiet,
            secret,
        };
        (palette, ground)
    }

    /// Fits an additional provider colour to the surfaces it is drawn on.
    pub fn firm(&self, contrast: Contrast, colour: Rgb) -> Rgb {
        let grounds = [
            self.canvas,
            self.raised,
            self.grouped,
            self.hover,
            self.tile,
        ];
        let end = self.alert_ink.opposite();
        let minimum = contrast.levels().1;
        if contrast == Contrast::Usual {
            return colour.readable(&grounds, end, minimum);
        }
        let tracks = grounds.map(|ground| ground.towards(self.ink, contrast.track()));
        (0..=50)
            .map(|step| colour.towards(end, step as f32 / 50.))
            .find(|mark| {
                grounds
                    .iter()
                    .all(|ground| mark.contrast(*ground) >= minimum)
                    && tracks
                        .iter()
                        .all(|track| mark.contrast(track.towards(*mark, contrast.band(0.35))) >= 3.)
            })
            .unwrap_or(end)
    }
}

impl Contrast {
    fn levels(self) -> (f64, f64) {
        match self {
            Self::Usual => (4.5, 3.),
            Self::More => (7., 4.5),
        }
    }
}

impl Rgb {
    pub fn hex(self) -> String {
        format!("#{:06x}", self.0)
    }

    pub fn from_hex(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('#')?;
        (digits.len() == 6 && digits.bytes().all(|digit| digit.is_ascii_hexdigit()))
            .then(|| Self(u32::from_str_radix(digits, 16).expect("six hex digits")))
    }

    pub(super) fn appearance(self) -> Appearance {
        if self.luminance() < 0.18 {
            Appearance::Dark
        } else {
            Appearance::Light
        }
    }

    pub(crate) fn towards(self, other: Self, share: f32) -> Self {
        let mixed = [16, 8, 0].map(|shift| {
            let [from, to] = [self, other].map(|Self(value)| (value >> shift & 0xff) as f32);
            ((from + (to - from) * share).round() as u32) << shift
        });
        Self(mixed.iter().sum())
    }

    fn opposite(self) -> Self {
        Self(0x00ff_ffff ^ self.0)
    }

    fn linear(self) -> [f64; 3] {
        static LINEAR: OnceLock<[f64; 256]> = OnceLock::new();
        let linear = LINEAR.get_or_init(|| {
            std::array::from_fn(|value| {
                let value = value as f64 / 255.;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            })
        });
        [16, 8, 0].map(|shift| linear[(self.0 >> shift & 0xff) as usize])
    }

    fn luminance(self) -> f64 {
        let [r, g, b] = self.linear();
        r * 0.2126 + g * 0.7152 + b * 0.0722
    }

    pub(crate) fn is_change_orange(self) -> bool {
        self.distance(CHANGE) < APART
    }

    pub(crate) fn distance(self, other: Self) -> f64 {
        let lab = |colour: Self| {
            let [r, g, b] = colour.linear();
            let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
            let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
            let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
            [
                0.210_454_255_3 * l + 0.793_617_785_0 * m - 0.004_072_046_8 * s,
                1.977_998_495_1 * l - 2.428_592_205_0 * m + 0.450_593_709_9 * s,
                0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766_0 * s,
            ]
        };
        lab(self)
            .into_iter()
            .zip(lab(other))
            .map(|(a, b)| (a - b).powi(2))
            .sum::<f64>()
            .sqrt()
    }

    pub(crate) fn contrast(self, other: Self) -> f64 {
        ratio(self.luminance(), other.luminance())
    }

    /// Moves a colour towards one end until it can be read on every ground.
    fn readable(self, grounds: &[Self], end: Self, minimum: f64) -> Self {
        (0..=50)
            .map(|step| self.towards(end, step as f32 / 50.))
            .find(|colour| {
                let light = colour.luminance();
                grounds
                    .iter()
                    .all(|ground| ratio(light, ground.luminance()) >= minimum)
            })
            .unwrap_or(end)
    }
}

fn ratio(a: f64, b: f64) -> f64 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_contrast(label: &str, colour: Rgb, surface: Rgb, minimum: f64) {
        let channels = |colour: Rgb| {
            let [_, r, g, b] = colour.0.to_be_bytes();
            [r, g, b].map(|value| {
                let value = f64::from(value) / 255.;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            })
        };
        let luminance = |colour| {
            let [r, g, b] = channels(colour);
            r * 0.2126 + g * 0.7152 + b * 0.0722
        };
        let (a, b) = (luminance(colour), luminance(surface));
        let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
        assert!(
            ratio >= minimum,
            "{label}: {} on {} is {ratio:.2}, below {minimum}",
            colour.hex(),
            surface.hex()
        );
    }

    fn assert_palette(theme: &Theme, contrast: Contrast) {
        let p = Palette::derive(theme, contrast).palette;
        let (text_level, edge_level) = contrast.levels();
        for surface in [
            p.chrome, p.canvas, p.grouped, p.raised, p.hover, p.selected, p.tile,
        ] {
            for (name, colour) in [
                ("ink", p.ink),
                ("quiet", p.quiet),
                ("good", p.good),
                ("warning", p.warning),
                ("danger", p.danger),
                ("service", p.service),
                ("database", p.database),
                ("volume", p.volume),
                ("virtual machine", p.vm),
                ("address", p.address),
                ("secret", p.secret),
            ] {
                assert_contrast(name, colour, surface, text_level);
            }
            for (name, colour) in [
                ("focus", p.focus),
                ("control edge", p.control_edge),
                ("action", p.action),
                ("change", p.change),
            ] {
                assert_contrast(name, colour, surface, edge_level);
            }
        }
        for fill in [p.action, p.action_hover, p.action_pressed] {
            assert_contrast("action ink", p.action_ink, fill, text_level);
        }
        assert_contrast("warning on tint", p.warning, p.warning_tint, text_level);
        assert_contrast("danger on tint", p.danger, p.danger_tint, text_level);
        for fill in [p.warning, p.danger] {
            assert_contrast("alert ink", p.alert_ink, fill, text_level);
        }
    }

    #[test]
    fn every_pair_meets_its_contrast_threshold() {
        for contrast in [Contrast::Usual, Contrast::More] {
            for built_in in BuiltIn::ALL {
                assert_palette(&built_in.theme(), contrast);
            }
        }
        let mut seed = 1729_u32;
        let mut colour = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            Rgb(seed >> 8).hex()
        };
        for index in 0..2500 {
            let (background, text, accent) = (colour(), colour(), colour());
            let accent = if index % 4 == 0 { "" } else { &accent };
            let mut theme = BuiltIn::NeutralDark.theme();
            theme.background = Rgb::from_hex(&background).unwrap();
            theme.text = Rgb::from_hex(&text).unwrap();
            theme.accent = Rgb::from_hex(accent);
            for contrast in [Contrast::Usual, Contrast::More] {
                assert_palette(&theme, contrast);
            }
        }
    }

    #[test]
    fn defaults_are_neutral() {
        for appearance in [Appearance::Light, Appearance::Dark] {
            let p = Palette::of(appearance, Contrast::Usual);
            for neutral in [
                p.chrome, p.canvas, p.grouped, p.raised, p.hover, p.selected, p.ink, p.quiet,
                p.edge, p.tile, p.action,
            ] {
                let [_, r, g, b] = neutral.0.to_be_bytes();
                let channels = [r, g, b];
                assert!(
                    channels.iter().max().unwrap() - channels.iter().min().unwrap() <= 2,
                    "{neutral:?}"
                );
            }
            assert_eq!(p.action, p.ink);
            assert_eq!(p.focus, p.ink);
        }
    }

    #[test]
    fn surfaces_step_darker_in_light_and_lighter_in_dark() {
        for appearance in [Appearance::Light, Appearance::Dark] {
            let p = Palette::of(appearance, Contrast::Usual);
            let steps = [p.canvas, p.chrome, p.hover, p.selected].map(Rgb::luminance);
            assert!(match appearance {
                Appearance::Light =>
                    steps[1] > steps[0] && steps[0] > steps[2] && steps[2] > steps[3],
                Appearance::Dark => steps.is_sorted_by(|a, b| a < b),
            });
            assert!(match appearance {
                Appearance::Light => p.raised.luminance() > p.tile.luminance(),
                Appearance::Dark => p.raised.luminance() < p.tile.luminance(),
            });
        }
    }

    #[test]
    fn a_readable_theme_is_not_called_adjusted() {
        for theme in BuiltIn::ALL {
            let derived = Palette::derive(&theme.theme(), Contrast::Usual);
            assert!(!derived.adjusted, "{theme:?}");
        }
    }

    #[test]
    fn the_surround_matches_the_panel_and_sits_above_the_canvas() {
        for theme in BuiltIn::ALL {
            for contrast in [Contrast::Usual, Contrast::More] {
                let p = Palette::derive(&theme.theme(), contrast).palette;
                assert_eq!(p.chrome, p.grouped);
                assert!(p.chrome.luminance() > p.canvas.luminance(), "{theme:?}");
            }
        }
    }

    #[test]
    fn edges_are_clear_with_more_contrast() {
        for appearance in [Appearance::Light, Appearance::Dark] {
            let p = Palette::of(appearance, Contrast::More);
            for surface in [p.canvas, p.grouped, p.raised] {
                assert_contrast("edge", p.edge, surface, 4.5);
                let share = Contrast::More.line(0.4);
                for line in [p.quiet, p.ink, p.service, p.database, p.volume, p.vm] {
                    assert_contrast("pale line", surface.towards(line, share), surface, 3.);
                }
            }
        }
    }

    #[test]
    fn accent_cannot_take_over_status_or_waiting_changes() {
        for appearance in [Appearance::Light, Appearance::Dark] {
            let original = BuiltIn::neutral(appearance).theme();
            let mut accented = original.clone();
            accented.accent = Some(Rgb(0x00b8_00fb));
            for contrast in [Contrast::Usual, Contrast::More] {
                let first = Palette::derive(&original, contrast).palette;
                let other = Palette::derive(&accented, contrast).palette;
                assert_ne!(other.action, first.action);
                assert_ne!(other.focus, first.focus);
                assert_ne!(other.selected, first.selected);
                for (neutral, customised) in [
                    (first.good, other.good),
                    (first.warning, other.warning),
                    (first.danger, other.danger),
                    (first.change, other.change),
                ] {
                    let channels = |colour: Rgb| colour.0.to_be_bytes();
                    let [_, r1, g1, b1] = channels(neutral);
                    let [_, r2, g2, b2] = channels(customised);
                    assert_eq!([r1.cmp(&g1), g1.cmp(&b1)], [r2.cmp(&g2), g2.cmp(&b2)]);
                }
            }
        }
    }

    /// Where a colour is on the wheel, in degrees. Grey is nowhere.
    fn hue(Rgb(colour): Rgb) -> Option<f64> {
        let [_, r, g, b] = colour.to_be_bytes().map(f64::from);
        let most = r.max(g).max(b);
        let spread = most - r.min(g).min(b);
        if spread < 40. {
            return None;
        }
        let sixth = if most == r {
            (g - b) / spread
        } else if most == g {
            (b - r) / spread + 2.
        } else {
            (r - g) / spread + 4.
        };
        Some((sixth * 60.).rem_euclid(360.))
    }

    #[test]
    fn a_secret_has_a_hue_that_nothing_beside_it_has() {
        for theme in BuiltIn::ALL {
            for contrast in [Contrast::Usual, Contrast::More] {
                let p = Palette::derive(&theme.theme(), contrast).palette;
                let secret = hue(p.secret).expect("a colour and not a grey");
                for other in [
                    p.danger, p.warning, p.change, p.volume, p.service, p.database, p.vm,
                ] {
                    let apart = (secret - hue(other).unwrap()).abs();
                    let apart = apart.min(360. - apart);
                    let pair = format!("{} and {}", p.secret.hex(), other.hex());
                    assert!(apart >= 40., "{theme:?} {contrast:?}: {pair}, {apart}");
                }
            }
        }
    }

    #[test]
    fn the_waiting_change_orange_is_reserved() {
        let original = BuiltIn::NeutralDark.theme();
        let mut orange = original.clone();
        orange.accent = Some(CHANGE);
        let derived = Palette::derive(&orange, Contrast::Usual);
        assert_eq!(derived.orange, Some(ThemeError::OrangeAccent));
        assert_eq!(
            derived.palette,
            Palette::derive(&original, Contrast::Usual).palette
        );
        orange.text = CHANGE;
        let p = Palette::derive(&orange, Contrast::Usual).palette;
        assert_ne!(p.ink, CHANGE);
        assert_ne!(p.action, CHANGE);
        assert_ne!(p.focus, CHANGE);
    }

    #[test]
    fn built_in_actions_focus_selection_and_kinds_stay_apart_from_orange() {
        use crate::model::look::Kind;
        assert_eq!(
            Kind::Database.color(Palette::of(Appearance::Light, Contrast::Usual)),
            Rgb(0x007d_5341)
        );
        assert_eq!(
            Kind::Database.color(Palette::of(Appearance::Dark, Contrast::Usual)),
            Rgb(0x00cf_a58f)
        );
        assert_eq!(BuiltIn::Clay.theme().accent, Some(Rgb(0x008f_4a3e)));
        for theme in BuiltIn::ALL {
            for contrast in [Contrast::Usual, Contrast::More] {
                let derived = Palette::derive(&theme.theme(), contrast);
                assert_eq!(derived.orange, None, "{theme:?}");
                let p = derived.palette;
                let copy = Theme::from_text(&theme.theme().to_text().replacen(
                    theme.theme().name(),
                    "A copy",
                    1,
                ));
                let copy = Palette::derive(&copy.unwrap(), contrast);
                assert!((copy.orange, copy.palette) == (None, p), "{theme:?}");
                let colours = [p.action, p.focus, p.selected]
                    .into_iter()
                    .chain(Kind::ALL.map(|kind| kind.color(&p)));
                for colour in colours {
                    let distance = colour.distance(p.change);
                    assert!(
                        distance >= APART,
                        "{theme:?} {contrast:?}: {} vs {} ({distance:.3})",
                        colour.hex(),
                        p.change.hex()
                    );
                }
            }
        }
    }

    #[test]
    fn orange_is_refused_even_when_contrast_moves_a_different_colour_to_it() {
        for (accent, ink, expected) in [
            ("#e6501b", "#ededee", ThemeError::OrangeAccent),
            ("#f97316", "#ededee", ThemeError::OrangeAccent),
            ("#c2410c", "#ededee", ThemeError::OrangeAccent),
            ("#ff7a3d", "#ededee", ThemeError::OrangeAccent),
            ("#44bbbb", "#e6501b", ThemeError::OrangeText),
        ] {
            assert_eq!(
                Theme::from_fields("Example", "#131314", ink, accent),
                Err(expected)
            );
        }
        let mut seed = BuiltIn::NeutralDark.theme();
        let starts_clear = (0x90..=0xe0)
            .step_by(4)
            .flat_map(|r| (0x10..=0x70).step_by(4).map(move |g| Rgb(r << 16 | g << 8)))
            .filter(|rgb| !rgb.is_change_orange())
            .find(|rgb| {
                seed.accent = Some(*rgb);
                Palette::derive(&seed, Contrast::More).orange == Some(ThemeError::OrangeAccent)
            });
        seed.accent =
            Some(starts_clear.expect("contrast can move an accent into the reserved range"));
        let palette = Palette::derive(&seed, Contrast::More).palette;
        for colour in [palette.action, palette.focus, palette.selected] {
            assert!(colour.distance(palette.change) >= APART);
        }
    }

    #[test]
    fn hard_to_read_choices_move_and_keep_their_appearance() {
        for (background, appearance) in [
            ("#707070", Appearance::Dark),
            ("#808080", Appearance::Light),
        ] {
            let theme = Theme::from_fields("Grey", background, background, background).unwrap();
            assert_eq!(theme.appearance(), appearance);
            let derived = Palette::derive(&theme, Contrast::Usual);
            assert!(derived.adjusted);
            assert_ne!(derived.palette.chrome, theme.background);
            assert_ne!(derived.palette.ink, theme.text);
            assert_eq!(derived.palette.chrome.appearance(), appearance);
        }
    }
}

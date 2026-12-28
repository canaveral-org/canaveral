//! The colours of the interface, named by their job. Every role has a value in
//! both appearances. The interface is neutral and slightly warm; depth comes
//! from tone. A hue says what kind of thing something is or how it is doing, and
//! a word or an icon always says the same.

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
    /// A separation that space alone leaves unclear.
    pub edge: Rgb,
    /// The boundary of a field.
    pub control_edge: Rgb,
    /// Keyboard focus.
    pub focus: Rgb,
    pub warning: Rgb,
    pub danger: Rgb,
    /// The text on a warning or danger fill.
    pub alert_ink: Rgb,
    /// Something that does what it should, always beside a word.
    pub good: Rgb,
    /// The brand colour, for the one chart series or point that matters most.
    pub accent: Rgb,
    /// What lies on a card: the ground of an icon, and the empty part of a
    /// meter.
    pub tile: Rgb,
    /// The kinds of things people run. See [`super::look::Kind`].
    pub service: Rgb,
    pub database: Rgb,
    pub volume: Rgb,
    pub vm: Rgb,
    pub address: Rgb,
}

impl Palette {
    pub const fn of(appearance: Appearance, contrast: Contrast) -> &'static Palette {
        match (appearance, contrast) {
            (Appearance::Light, Contrast::Usual) => &LIGHT,
            (Appearance::Dark, Contrast::Usual) => &DARK,
            (Appearance::Light, Contrast::More) => &LIGHT_MORE,
            (Appearance::Dark, Contrast::More) => &DARK_MORE,
        }
    }

    /// A colour that is not in the palette, in the contrast of this one.
    pub fn firm(&self, contrast: Contrast, colour: Rgb) -> Rgb {
        match contrast {
            Contrast::Usual => colour,
            Contrast::More => colour.towards(self.ink, 0.45),
        }
    }
}

impl Rgb {
    pub(crate) fn towards(self, other: Rgb, share: f32) -> Rgb {
        let mixed = [16, 8, 0].map(|shift| {
            let [from, to] = [self, other].map(|Rgb(value)| (value >> shift & 0xff) as f32);
            ((from + (to - from) * share).round() as u32) << shift
        });
        Rgb(mixed.iter().sum())
    }
}

const LIGHT: Palette = Palette {
    canvas: Rgb(0xfaf9f7),
    grouped: Rgb(0xf2f0ed),
    raised: Rgb(0xfdfcfa),
    hover: Rgb(0xebe8e4),
    selected: Rgb(0xe3dfda),
    ink: Rgb(0x22201e),
    quiet: Rgb(0x625e58),
    action: Rgb(0x2a2725),
    action_ink: Rgb(0xfaf9f7),
    edge: Rgb(0xe2deda),
    control_edge: Rgb(0x85807a),
    focus: Rgb(0x22201e),
    warning: Rgb(0x6e5900),
    danger: Rgb(0xb42318),
    alert_ink: Rgb(0xfff8f6),
    accent: Rgb(0xea4b0b),
    good: Rgb(0x1c6d3c),
    tile: Rgb(0xe3dfda),
    service: Rgb(0x2b5fb0),
    database: Rgb(0xa1440e),
    volume: Rgb(0x7447b8),
    vm: Rgb(0x0b6b6b),
    address: Rgb(0x57534d),
};

const DARK: Palette = Palette {
    canvas: Rgb(0x151413),
    grouped: Rgb(0x1c1b1a),
    raised: Rgb(0x2a2826),
    hover: Rgb(0x2c2b29),
    selected: Rgb(0x34322f),
    ink: Rgb(0xebe9e5),
    quiet: Rgb(0xa8a49e),
    action: Rgb(0xe9e7e3),
    action_ink: Rgb(0x1a1918),
    edge: Rgb(0x302e2b),
    control_edge: Rgb(0x7f7a74),
    focus: Rgb(0xebe9e5),
    warning: Rgb(0xe4bc4a),
    danger: Rgb(0xf58471),
    alert_ink: Rgb(0x1a1918),
    accent: Rgb(0xea4b0b),
    good: Rgb(0x6fcf97),
    tile: Rgb(0x34322f),
    service: Rgb(0x7fb0f5),
    database: Rgb(0xf09a68),
    volume: Rgb(0xc29bf2),
    vm: Rgb(0x67cbc9),
    address: Rgb(0xd6d2cb),
};

const LIGHT_MORE: Palette = Palette {
    canvas: Rgb(0xfdfcfa),
    grouped: Rgb(0xf5f3f0),
    raised: Rgb(0xfefdfb),
    hover: Rgb(0xebe8e4),
    selected: Rgb(0xdcd7d1),
    ink: Rgb(0x14120f),
    quiet: Rgb(0x403c37),
    action: Rgb(0x14120f),
    action_ink: Rgb(0xfdfcfa),
    edge: Rgb(0x85807a),
    control_edge: Rgb(0x57534d),
    focus: Rgb(0x14120f),
    warning: Rgb(0x4f3f00),
    danger: Rgb(0x8a1510),
    alert_ink: Rgb(0xfff8f6),
    accent: Rgb(0xb03300),
    good: Rgb(0x0c4a24),
    tile: Rgb(0xe3dfda),
    service: Rgb(0x17407f),
    database: Rgb(0x6e2c05),
    volume: Rgb(0x4e2a87),
    vm: Rgb(0x064646),
    address: Rgb(0x3a3732),
};

const DARK_MORE: Palette = Palette {
    canvas: Rgb(0x0d0c0b),
    grouped: Rgb(0x151413),
    raised: Rgb(0x1f1e1c),
    hover: Rgb(0x2a2826),
    selected: Rgb(0x3a3734),
    ink: Rgb(0xfaf9f7),
    quiet: Rgb(0xd6d2cb),
    action: Rgb(0xfaf9f7),
    action_ink: Rgb(0x0d0c0b),
    edge: Rgb(0x7f7a74),
    control_edge: Rgb(0xb3aea7),
    focus: Rgb(0xfaf9f7),
    warning: Rgb(0xf5d46e),
    danger: Rgb(0xffab9c),
    alert_ink: Rgb(0x0d0c0b),
    accent: Rgb(0xff8a55),
    good: Rgb(0x97e6b6),
    tile: Rgb(0x34322f),
    service: Rgb(0xabcdff),
    database: Rgb(0xffbd96),
    volume: Rgb(0xdcc4ff),
    vm: Rgb(0x93e3e1),
    address: Rgb(0xe9e6e1),
};

#[cfg(test)]
mod tests {
    use super::*;

    const LOOKS: [(Appearance, Contrast); 4] = [
        (Appearance::Light, Contrast::Usual),
        (Appearance::Dark, Contrast::Usual),
        (Appearance::Light, Contrast::More),
        (Appearance::Dark, Contrast::More),
    ];

    fn channels(Rgb(value): Rgb) -> [f64; 3] {
        [16, 8, 0].map(|shift| f64::from(value >> shift & 0xff) / 255.)
    }

    fn luminance(colour: Rgb) -> f64 {
        let [r, g, b] = channels(colour).map(|value| {
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        });
        r * 0.2126 + g * 0.7152 + b * 0.0722
    }

    fn assert_contrast(
        look: (Appearance, Contrast),
        pair: (&str, Rgb),
        surface: Rgb,
        minimum: f64,
    ) {
        let (a, b) = (luminance(pair.1), luminance(surface));
        let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
        assert!(
            ratio >= minimum,
            "{look:?}: {} on {surface:06x?} is {ratio:.2}, not {minimum}",
            pair.0
        );
    }

    #[test]
    fn every_pair_meets_its_contrast_threshold() {
        for look in LOOKS {
            let p = Palette::of(look.0, look.1);
            // The levels AA and AAA of the WCAG.
            let (text_level, mark_level) = match look.1 {
                Contrast::Usual => (4.5, 3.),
                Contrast::More => (7., 4.5),
            };
            for surface in [p.canvas, p.grouped, p.raised, p.hover, p.selected, p.tile] {
                for text in [("ink", p.ink), ("quiet", p.quiet)] {
                    assert_contrast(look, text, surface, text_level);
                }
                assert_contrast(look, ("focus", p.focus), surface, mark_level);
            }
            for surface in [p.canvas, p.grouped, p.raised] {
                for text in [("warning", p.warning), ("danger", p.danger)] {
                    assert_contrast(look, text, surface, text_level);
                }
                for mark in [("control edge", p.control_edge), ("accent", p.accent)] {
                    assert_contrast(look, mark, surface, mark_level);
                }
            }
            // An icon or a mark on any surface it is drawn on. The word beside it
            // has a colour of its own.
            for surface in [p.canvas, p.grouped, p.raised, p.tile] {
                for mark in [
                    ("good", p.good),
                    ("warning", p.warning),
                    ("danger", p.danger),
                    ("quiet", p.quiet),
                    ("service", p.service),
                    ("database", p.database),
                    ("volume", p.volume),
                    ("vm", p.vm),
                    ("address", p.address),
                ] {
                    assert_contrast(look, mark, surface, text_level);
                }
            }
            assert_contrast(look, ("action ink", p.action_ink), p.action, text_level);
            for fill in [p.warning, p.danger] {
                assert_contrast(look, ("alert ink", p.alert_ink), fill, text_level);
            }
        }
    }

    #[test]
    fn neutrals_are_warm_and_never_pure_black_or_white() {
        for look in LOOKS {
            let p = Palette::of(look.0, look.1);
            for neutral in [
                p.canvas, p.grouped, p.raised, p.hover, p.selected, p.ink, p.quiet, p.edge, p.tile,
            ] {
                let [r, g, b] = channels(neutral);
                assert!(r >= g && g >= b && r > b, "{neutral:06x?} is not warm");
                assert!(![0., 1.].contains(&g), "{neutral:06x?} is an extreme");
            }
        }
    }

    #[test]
    fn surfaces_step_darker_in_light_and_lighter_in_dark() {
        for look in LOOKS {
            let p = Palette::of(look.0, look.1);
            let steps = [p.canvas, p.grouped, p.hover, p.selected].map(luminance);
            assert!(match look.0 {
                Appearance::Light => steps.is_sorted_by(|a, b| a > b),
                Appearance::Dark => steps.is_sorted_by(|a, b| a < b),
            });
            // What lies on a card stands out from it.
            let (card, tile) = (luminance(p.raised), luminance(p.tile));
            assert!(match look.0 {
                Appearance::Light => card > tile,
                Appearance::Dark => card < tile,
            });
        }
    }

    /// Usually an edge only helps. With more contrast it has to be seen.
    #[test]
    fn edges_are_clear_with_more_contrast() {
        for appearance in [Appearance::Light, Appearance::Dark] {
            let look = (appearance, Contrast::More);
            let p = Palette::of(look.0, look.1);
            for surface in [p.canvas, p.grouped, p.raised] {
                assert_contrast(look, ("edge", p.edge), surface, 3.);
                let share = look.1.line(0.4);
                for line in [p.quiet, p.ink, p.service, p.database, p.volume, p.vm] {
                    let pale = surface.towards(line, share);
                    assert_contrast(look, ("pale line", pale), surface, 3.);
                }
            }
        }
    }

    #[test]
    fn another_colour_gets_firmer_only_with_more_contrast() {
        let colour = Rgb(0x2b5fb0);
        for (appearance, contrast) in LOOKS {
            let palette = Palette::of(appearance, contrast);
            let firm = palette.firm(contrast, colour);
            assert_eq!(firm == colour, contrast == Contrast::Usual);
        }
        assert_eq!(Rgb(0x204060).towards(Rgb(0x406020), 0.5), Rgb(0x305040));
    }
}

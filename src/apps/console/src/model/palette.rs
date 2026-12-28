//! The colours of the interface, named by their job. Every role has a value in
//! both appearances. The interface is neutral and slightly warm; depth comes
//! from tone. A hue says what kind of thing something is or how it is doing, and
//! a word or an icon always says the same.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Appearance {
    Light,
    Dark,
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
    /// One thing among others, such as a service, on the canvas.
    pub card: Rgb,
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
    pub const fn of(appearance: Appearance) -> &'static Palette {
        match appearance {
            Appearance::Light => &LIGHT,
            Appearance::Dark => &DARK,
        }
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
    card: Rgb(0xf0eeea),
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
    card: Rgb(0x252321),
    tile: Rgb(0x34322f),
    service: Rgb(0x7fb0f5),
    database: Rgb(0xf09a68),
    volume: Rgb(0xc29bf2),
    vm: Rgb(0x67cbc9),
    address: Rgb(0xd6d2cb),
};

#[cfg(test)]
mod tests {
    use super::*;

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

    fn assert_contrast(appearance: Appearance, pair: (&str, Rgb), surface: Rgb, minimum: f64) {
        let (a, b) = (luminance(pair.1), luminance(surface));
        let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
        assert!(
            ratio >= minimum,
            "{appearance:?}: {} on {surface:06x?} is {ratio:.2}, not {minimum}",
            pair.0
        );
    }

    #[test]
    fn every_pair_meets_its_contrast_threshold() {
        for appearance in [Appearance::Light, Appearance::Dark] {
            let p = Palette::of(appearance);
            for surface in [
                p.canvas, p.grouped, p.raised, p.hover, p.selected, p.card, p.tile,
            ] {
                for text in [("ink", p.ink), ("quiet", p.quiet)] {
                    assert_contrast(appearance, text, surface, 4.5);
                }
                assert_contrast(appearance, ("focus", p.focus), surface, 3.);
            }
            for surface in [p.canvas, p.grouped, p.raised, p.card] {
                for text in [("warning", p.warning), ("danger", p.danger)] {
                    assert_contrast(appearance, text, surface, 4.5);
                }
                for mark in [("control edge", p.control_edge), ("accent", p.accent)] {
                    assert_contrast(appearance, mark, surface, 3.);
                }
            }
            // An icon or a mark on any surface it is drawn on. The word beside it
            // has a colour of its own.
            for surface in [p.canvas, p.grouped, p.card, p.tile] {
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
                    assert_contrast(appearance, mark, surface, 4.5);
                }
            }
            assert_contrast(appearance, ("action ink", p.action_ink), p.action, 4.5);
            for fill in [p.warning, p.danger] {
                assert_contrast(appearance, ("alert ink", p.alert_ink), fill, 4.5);
            }
        }
    }

    #[test]
    fn neutrals_are_warm_and_never_pure_black_or_white() {
        for appearance in [Appearance::Light, Appearance::Dark] {
            let p = Palette::of(appearance);
            for neutral in [
                p.canvas, p.grouped, p.raised, p.hover, p.selected, p.ink, p.quiet, p.edge, p.card,
                p.tile,
            ] {
                let [r, g, b] = channels(neutral);
                assert!(r >= g && g >= b && r > b, "{neutral:06x?} is not warm");
                assert!(![0., 1.].contains(&g), "{neutral:06x?} is an extreme");
            }
        }
    }

    #[test]
    fn surfaces_step_darker_in_light_and_lighter_in_dark() {
        for appearance in [Appearance::Light, Appearance::Dark] {
            let p = Palette::of(appearance);
            for steps in [
                [p.canvas, p.grouped, p.hover, p.selected],
                [p.canvas, p.grouped, p.card, p.tile],
            ] {
                let steps = steps.map(luminance);
                assert!(match appearance {
                    Appearance::Light => steps.is_sorted_by(|a, b| a > b),
                    Appearance::Dark => steps.is_sorted_by(|a, b| a < b),
                });
            }
        }
    }
}

//! The colours that tell apps apart, and the one of what is nearly full. A colour is
//! never the only thing that says something: there is a name, a mark with a
//! shape of its own or a number beside it.

use gpui_kit::{App, Hsla, component::ActiveTheme as _, rgb};

use super::{look::palette, system::contrast};
use crate::model::{map::COLOURS, palette::Rgb};

const LIGHT: [Rgb; COLOURS] = [
    Rgb(0x003b_6fd4),
    Rgb(0x001f_8a66),
    Rgb(0x00c2_641c),
    Rgb(0x008a_4fd0),
    Rgb(0x00c0_3f7a),
    Rgb(0x001b_8299),
    Rgb(0x0085_7a14),
];
const DARK: [Rgb; COLOURS] = [
    Rgb(0x007a_a7f7),
    Rgb(0x007d_d3b0),
    Rgb(0x00f0_a060),
    Rgb(0x00c4_9bf5),
    Rgb(0x00ee_8fb5),
    Rgb(0x005f_c4d6),
    Rgb(0x00c9_bd5a),
];
const FULL: [Rgb; 2] = [Rgb(0x00b0_7608), Rgb(0x00ff_dfa0)];

/// One of the colours for apps, counted round.
pub fn hue(index: usize, cx: &App) -> Hsla {
    let hues = if cx.theme().is_dark() { &DARK } else { &LIGHT };
    firm(hues[index % COLOURS], cx)
}

/// The colour of processors, wherever they are measured.
pub fn processor(cx: &App) -> Hsla {
    hue(0, cx)
}

/// The colour of memory, wherever it is measured.
pub fn memory(cx: &App) -> Hsla {
    hue(1, cx)
}

/// The colour of what is nearly full. A warning in words is darker, to be
/// read as text.
pub fn full(cx: &App) -> Hsla {
    firm(FULL[usize::from(cx.theme().is_dark())], cx)
}

/// The colour in the contrast in use.
fn firm(colour: Rgb, cx: &App) -> Hsla {
    let Rgb(value) = palette(cx).firm(contrast(cx), colour);
    rgb(value).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::palette::{Appearance, Contrast, Palette};

    fn luminance(Rgb(value): Rgb) -> f64 {
        let [r, g, b] = [16, 8, 0].map(|shift| {
            let channel = f64::from(value >> shift & 0xff) / 255.;
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        });
        r * 0.2126 + g * 0.7152 + b * 0.0722
    }

    #[test]
    fn every_hue_stands_out_from_the_surfaces_it_is_on() {
        for (appearance, contrast, hues, full) in [
            (Appearance::Light, Contrast::Usual, LIGHT, FULL[0]),
            (Appearance::Dark, Contrast::Usual, DARK, FULL[1]),
            (Appearance::Light, Contrast::More, LIGHT, FULL[0]),
            (Appearance::Dark, Contrast::More, DARK, FULL[1]),
        ] {
            let palette = Palette::of(appearance, contrast);
            let least = match contrast {
                Contrast::Usual => 3.,
                Contrast::More => 4.5,
            };
            for surface in [
                palette.canvas,
                palette.grouped,
                palette.raised,
                palette.hover,
            ] {
                for hue in hues.into_iter().chain([full]) {
                    let hue = palette.firm(contrast, hue);
                    let (a, b) = (luminance(hue), luminance(surface));
                    let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                    let look = (appearance, contrast);
                    assert!(ratio >= least, "{look:?}: {hue:06x?} is {ratio:.2}");
                }
            }
        }
    }

    #[test]
    fn chart_marks_keep_amber_distinct_from_warning() {
        let light = Palette::of(Appearance::Light, Contrast::Usual);
        assert_eq!(light.firm(Contrast::Usual, FULL[0]), FULL[0]);
        assert!(FULL[0].contrast(light.raised) < 4.5);
        assert!(FULL[0].contrast(light.raised) >= 3.);
        for (appearance, seed) in [(Appearance::Light, FULL[0]), (Appearance::Dark, FULL[1])] {
            for contrast in [Contrast::Usual, Contrast::More] {
                let palette = Palette::of(appearance, contrast);
                let amber = palette.firm(contrast, seed);
                assert!(
                    amber.distance(palette.warning) >= 0.065,
                    "{} and {}",
                    amber.hex(),
                    palette.warning.hex()
                );
                assert!(palette.quiet.contrast(palette.raised) >= 4.5);
            }
        }
    }

    /// Of what is in use and what is reserved, the first has to stand out from
    /// the rest of its ring or meter.
    #[test]
    fn what_is_in_use_stands_out_with_more_contrast() {
        let more = Contrast::More;
        for (appearance, hues, full) in [
            (Appearance::Light, LIGHT, FULL[0]),
            (Appearance::Dark, DARK, FULL[1]),
        ] {
            let palette = Palette::of(appearance, more);
            for surface in [palette.canvas, palette.grouped, palette.raised] {
                let track = surface.towards(palette.ink, more.track());
                for hue in hues.into_iter().chain([full]) {
                    let used = palette.firm(more, hue);
                    let reserved = track.towards(used, more.band(0.35));
                    let (a, b) = (luminance(used), luminance(reserved));
                    let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                    assert!(ratio >= 3., "{appearance:?}: {hue:06x?} is {ratio:.2}");
                }
            }
        }
    }
}

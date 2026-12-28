//! The colours that tell apps apart, and the one of what is well. A colour is
//! never the only thing that says something: there is a name, a mark with a
//! shape of its own or a number beside it.

use gpui_kit::{component::ActiveTheme as _, rgb, App, Hsla};

use crate::model::{map::COLOURS, palette::Rgb};

const LIGHT: [Rgb; COLOURS] = [
    Rgb(0x3b6fd4),
    Rgb(0x1f8a66),
    Rgb(0xc2641c),
    Rgb(0x8a4fd0),
    Rgb(0xc03f7a),
    Rgb(0x1b8299),
    Rgb(0x857a14),
];
const DARK: [Rgb; COLOURS] = [
    Rgb(0x7aa7f7),
    Rgb(0x7dd3b0),
    Rgb(0xf0a060),
    Rgb(0xc49bf5),
    Rgb(0xee8fb5),
    Rgb(0x5fc4d6),
    Rgb(0xc9bd5a),
];
const GOOD: [Rgb; 2] = [Rgb(0x2e8b57), Rgb(0x6fcf8e)];
const FULL: [Rgb; 2] = [Rgb(0xb07608), Rgb(0xe2a64c)];

/// One of the colours for apps, counted round.
pub fn hue(index: usize, cx: &App) -> Hsla {
    let hues = if cx.theme().is_dark() { &DARK } else { &LIGHT };
    let Rgb(value) = hues[index % COLOURS];
    rgb(value).into()
}

/// The colour of processors, wherever they are measured.
pub fn processor(cx: &App) -> Hsla {
    hue(0, cx)
}

/// The colour of memory, wherever it is measured.
pub fn memory(cx: &App) -> Hsla {
    hue(1, cx)
}

/// The colour of what is well.
pub fn good(cx: &App) -> Hsla {
    let Rgb(value) = GOOD[usize::from(cx.theme().is_dark())];
    rgb(value).into()
}

/// The colour of what is nearly full. A warning in words is darker, to be
/// read as text.
pub fn full(cx: &App) -> Hsla {
    let Rgb(value) = FULL[usize::from(cx.theme().is_dark())];
    rgb(value).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::palette::{Appearance, Palette};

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
        for (appearance, hues, others) in [
            (Appearance::Light, LIGHT, [GOOD[0], FULL[0]]),
            (Appearance::Dark, DARK, [GOOD[1], FULL[1]]),
        ] {
            let palette = Palette::of(appearance);
            for surface in [
                palette.canvas,
                palette.grouped,
                palette.raised,
                palette.hover,
            ] {
                for hue in hues.into_iter().chain(others) {
                    let (a, b) = (luminance(hue), luminance(surface));
                    let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                    assert!(ratio >= 3., "{appearance:?}: {hue:06x?} is {ratio:.2}");
                }
            }
        }
    }
}

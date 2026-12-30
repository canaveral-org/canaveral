//! What the Console draws the same way everywhere: the kinds of things people
//! run, and how something is doing. A kind has one colour and one icon. A
//! state always has a word beside its colour.

use super::palette::{Palette, Rgb};

/// A kind of thing in a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Service,
    Database,
    Volume,
    Vm,
    Address,
    Secret,
}

impl Kind {
    pub const ALL: [Kind; 6] = [
        Kind::Service,
        Kind::Database,
        Kind::Volume,
        Kind::Vm,
        Kind::Address,
        Kind::Secret,
    ];

    pub fn word(self) -> &'static str {
        match self {
            Kind::Service => "Service",
            Kind::Database => "Database",
            Kind::Volume => "Volume",
            Kind::Vm => "Virtual machine",
            Kind::Address => "Address",
            Kind::Secret => super::text::appearance::SECRET,
        }
    }

    pub fn color(self, palette: &Palette) -> Rgb {
        match self {
            Kind::Service => palette.service,
            Kind::Database => palette.database,
            Kind::Volume => palette.volume,
            Kind::Vm => palette.vm,
            Kind::Address => palette.address,
            Kind::Secret => palette.secret,
        }
    }
}

/// How something is doing, from the best to the worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tone {
    /// It does what it should.
    Active,
    /// At rest, or not known.
    Idle,
    /// On its way to another state.
    Busy,
    Warning,
    Danger,
}

impl Tone {
    pub const ALL: [Tone; 5] = [
        Tone::Active,
        Tone::Idle,
        Tone::Busy,
        Tone::Warning,
        Tone::Danger,
    ];

    /// The colour of its dot.
    pub fn mark(self, palette: &Palette) -> Rgb {
        match self {
            Tone::Idle | Tone::Busy => palette.quiet,
            Tone::Active => palette.good,
            Tone::Warning => palette.warning,
            Tone::Danger => palette.danger,
        }
    }

    /// The colour of its word, which stands out only when someone has to look.
    pub fn text(self, palette: &Palette) -> Rgb {
        match self {
            Tone::Idle | Tone::Busy | Tone::Active => palette.quiet,
            Tone::Warning => palette.warning,
            Tone::Danger => palette.danger,
        }
    }
}

/// A block of a [`Miniature`], on the grid of the canvas it is a drawing of.
#[derive(Clone, Debug, PartialEq)]
pub struct MiniatureBlock {
    pub name: String,
    pub kind: Kind,
    pub tone: Tone,
    pub x: f32,
    pub y: f32,
    /// To the left edge of a block right beside it.
    pub width: f32,
    pub height: f32,
}

/// A project in small: where its blocks stand and what joins them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Miniature {
    pub blocks: Vec<MiniatureBlock>,
    /// The start and the end of each line, by their place in `blocks`.
    pub lines: Vec<(usize, usize)>,
}

/// From this share of what there is, a meter or ring asks for attention.
pub const ALMOST_FULL: f32 = 0.8;

/// How full something is, as a share from 0 to 1. A share that is not a
/// number is not known, and is never drawn as an empty or a full one.
pub fn share(used: f64, of: f64) -> Option<f32> {
    let share = used / of;
    (share.is_finite() && share >= 0.).then(|| share.min(1.) as f32)
}

/// A share in whole percent, for beside a meter or inside a ring. Something
/// that is not quite full never reads as full, and something never as nothing.
pub fn percent(share: f32) -> String {
    let whole = (share * 100.).round();
    let whole = match share {
        share if share >= 1. => 100.,
        share if share <= 0. => 0.,
        _ => whole.clamp(1., 99.),
    };
    format!("{whole:.0}%")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_that_is_not_known_is_not_drawn_as_a_number() {
        assert_eq!(share(1., 4.), Some(0.25));
        assert_eq!(share(5., 4.), Some(1.), "more than there is stays full");
        for (used, of) in [(0., 0.), (1., 0.), (f64::NAN, 1.), (-1., 4.)] {
            assert_eq!(share(used, of), None, "{used} of {of}");
        }
    }

    #[test]
    fn a_percentage_never_rounds_to_full_or_empty() {
        for (share, expected) in [
            (0., "0%"),
            (0.001, "1%"),
            (0.314, "31%"),
            (0.999, "99%"),
            (1., "100%"),
        ] {
            assert_eq!(percent(share), expected);
        }
    }
}

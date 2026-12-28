//! Icons, colours and states, drawn the same way on every screen.

use std::borrow::Cow;

use gpui_kit::{
    assets::{icon_assets, IconName},
    component::{ActiveTheme as _, Icon as Svg},
    div, px, App, AssetSource as _, ElementId, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, PathBuilder, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _,
};

use crate::model::{
    look::{Kind, Tone},
    palette::{Appearance, Palette, Rgb},
};

/// The palette in use.
pub fn palette(cx: &App) -> &'static Palette {
    Palette::of(if cx.theme().is_dark() {
        Appearance::Dark
    } else {
        Appearance::Light
    })
}

pub(super) fn hsla(Rgb(value): Rgb) -> Hsla {
    gpui_kit::rgb(value).into()
}

// Only these are put in the application, of the more than a thousand there are.
icon_assets!(
    Pictures,
    [
        House, LayoutGrid, Server, Database, CircleUser, Box, HardDrive, Monitor, Globe, Lock,
        Braces, KeyRound
    ]
);

/// A picture for a place, a kind of thing or a way to do something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Symbol {
    Home,
    Projects,
    Cluster,
    Storage,
    Account,
    /// Something that this person may not look into.
    Locked,
    /// The text that a resource is written in.
    Json,
    /// A password or a key.
    Secret,
    Kind(Kind),
}

impl Symbol {
    /// The drawing, for something that paints it itself.
    pub fn svg(self) -> Cow<'static, [u8]> {
        let name = match self {
            Symbol::Home => IconName::House,
            Symbol::Projects => IconName::LayoutGrid,
            Symbol::Cluster => IconName::Server,
            Symbol::Storage | Symbol::Kind(Kind::Database) => IconName::Database,
            Symbol::Account => IconName::CircleUser,
            Symbol::Locked => IconName::Lock,
            Symbol::Json => IconName::Braces,
            Symbol::Secret => IconName::KeyRound,
            Symbol::Kind(Kind::Service) => IconName::Box,
            Symbol::Kind(Kind::Volume) => IconName::HardDrive,
            Symbol::Kind(Kind::Vm) => IconName::Monitor,
            Symbol::Kind(Kind::Address) => IconName::Globe,
        };
        let picture = Pictures.load(&name.path()).ok().flatten();
        picture.expect("every symbol is one of the pictures")
    }

    pub(super) fn icon(self) -> Svg {
        Svg::default().data(&self.svg())
    }
}

/// The colour of a kind, for its icon, meters and lines.
pub fn kind_color(kind: Kind, cx: &App) -> Hsla {
    hsla(kind.color(palette(cx)))
}

/// A symbol on a tile of its own. It is only a picture: the text beside it
/// names the thing.
pub fn symbol_tile(symbol: Symbol, cx: &App) -> impl IntoElement {
    let color = match symbol {
        Symbol::Kind(kind) => kind_color(kind, cx),
        _ => cx.theme().foreground,
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size_8()
        .rounded(px(8.))
        .bg(hsla(palette(cx).tile))
        .child(symbol.icon().size_4().text_color(color))
}

/// The mark of a state: full, half full while something is on its way, and an
/// open ring at rest. The shape says it too, for who cannot tell the colours.
pub(super) fn dot(tone: Tone, cx: &App) -> impl IntoElement {
    let color = hsla(tone.mark(palette(cx)));
    let mark = div().relative().flex_none().size_2().rounded_full();
    match tone {
        Tone::Active | Tone::Warning | Tone::Danger => mark.bg(color),
        Tone::Idle => mark.border_1().border_color(color),
        Tone::Busy => mark.border_1().border_color(color).child(
            gpui_kit::canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    let radius = bounds.size.height / 2.;
                    let top = bounds.top_center();
                    let mut half = PathBuilder::fill();
                    half.move_to(top);
                    half.arc_to(
                        gpui_kit::point(radius, radius),
                        px(0.),
                        false,
                        false,
                        bounds.bottom_center(),
                    );
                    half.close();
                    if let Ok(half) = half.build() {
                        window.paint_path(half, color);
                    }
                },
            )
            .absolute()
            .inset_0(),
        ),
    }
}

/// How something is doing: a mark in a colour, and always a word.
pub fn status(
    id: impl Into<ElementId>,
    tone: Tone,
    word: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    let word = word.into();
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(word.clone())
        .flex()
        .items_center()
        .gap_2()
        .min_w_0()
        .text_xs()
        .text_color(hsla(tone.text(palette(cx))))
        .child(dot(tone, cx))
        .child(div().min_w_0().truncate().child(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_symbol_has_a_picture() {
        use Symbol::{Account, Cluster, Home, Json, Locked, Projects, Secret, Storage};
        let others = [
            Home, Projects, Cluster, Storage, Account, Locked, Json, Secret,
        ];
        for symbol in others.into_iter().chain(Kind::ALL.map(Symbol::Kind)) {
            assert!(symbol.svg().starts_with(b"<svg"), "{symbol:?}");
        }
    }
}

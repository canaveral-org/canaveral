//! Stand-ins for the shared pieces of the Console, with their names, colours
//! and sizes. Each goes once `kit` has it.

use gpui_kit::{
    div, prelude::FluentBuilder as _, px, rgb, svg, AnyElement, App, Div, ElementId, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Role, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _,
};

use super::model::facts::Tone;
use crate::{
    kit,
    model::palette::{Appearance, Contrast, Rgb},
};

/// The colours of the appearance in use.
pub struct Colors {
    /// Behind everything.
    canvas: Hsla,
    /// The panel.
    pub grouped: Hsla,
    card: Hsla,
    pub tile: Hsla,
    pub ink: Hsla,
    pub quiet: Hsla,
    pub edge: Hsla,
    active: Hsla,
    warning: Hsla,
    danger: Hsla,
    service: Hsla,
    volume: Hsla,
    address: Hsla,
}

pub fn colors(cx: &App) -> Colors {
    let appearance = kit::theme::shown(cx);
    let palette = kit::palette(cx);
    let of = |Rgb(value)| Hsla::from(rgb(value));
    let card = match (appearance, kit::system::contrast(cx)) {
        (_, Contrast::More) => palette.raised,
        (Appearance::Light, _) => Rgb(0xf0eeea),
        (Appearance::Dark, _) => Rgb(0x252321),
    };
    Colors {
        canvas: of(palette.canvas),
        grouped: of(palette.grouped),
        card: of(card),
        tile: of(palette.selected),
        ink: of(palette.ink),
        quiet: of(palette.quiet),
        edge: of(palette.edge),
        active: of(palette.good),
        warning: of(palette.warning),
        danger: of(palette.danger),
        service: of(palette.service),
        volume: of(palette.volume),
        address: of(palette.address),
    }
}

/// The ground of a card. In the light, the usual one is hardly seen on the
/// panel, so there it is the lighter one.
pub fn ground(on_panel: bool, cx: &App) -> Hsla {
    let colors = colors(cx);
    match kit::theme::shown(cx) {
        Appearance::Light if on_panel => colors.canvas,
        _ => colors.card,
    }
}

/// What a thing is. A kind has one icon and one colour everywhere.
#[derive(Clone, Copy)]
pub enum Kind {
    Service,
    Volume,
    Address,
}

impl Kind {
    pub fn color(self, colors: &Colors) -> Hsla {
        match self {
            Kind::Service => colors.service,
            Kind::Volume => colors.volume,
            Kind::Address => colors.address,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Kind::Service => "icons/frame.svg",
            Kind::Volume => "icons/hard-drive.svg",
            Kind::Address => "icons/globe.svg",
        }
    }
}

/// Text that is also read out. Plain text is not.
pub fn said(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    let text = text.into();
    div()
        .id(id)
        .role(Role::Label)
        .aria_value(text.clone())
        .child(text)
}

/// The icon of a kind, in its colour on a tile.
pub fn kind_tile(kind: Kind, cx: &App) -> impl IntoElement {
    let colors = colors(cx);
    div()
        .flex_none()
        .size(kit::points(32.))
        .rounded(px(8.))
        .bg(colors.tile)
        .flex()
        .items_center()
        .justify_center()
        .child(
            svg()
                .path(kind.icon())
                .size(kit::points(16.))
                .text_color(kind.color(&colors)),
        )
}

fn tone_color(tone: Tone, colors: &Colors) -> Hsla {
    match tone {
        Tone::Active => colors.active,
        Tone::Busy | Tone::Idle => colors.quiet,
        Tone::Warning => colors.warning,
        Tone::Danger => colors.danger,
    }
}

/// The mark of a state: full, half for something under way, or a ring.
fn dot(tone: Tone, colors: &Colors) -> impl IntoElement {
    let color = tone_color(tone, colors);
    let dot = div().flex_none().size(kit::points(8.)).rounded_full();
    match tone {
        Tone::Active | Tone::Warning | Tone::Danger => dot.bg(color),
        Tone::Idle => dot.border_1().border_color(color),
        Tone::Busy => dot
            .border_1()
            .border_color(color)
            .overflow_hidden()
            .child(div().h_full().w(kit::points(3.)).bg(color)),
    }
}

/// A state: its mark and its word.
pub fn status(
    id: impl Into<ElementId>,
    tone: Tone,
    word: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    let colors = colors(cx);
    let color = match tone {
        Tone::Active | Tone::Busy | Tone::Idle => colors.quiet,
        Tone::Warning | Tone::Danger => tone_color(tone, &colors),
    };
    div()
        .flex()
        .items_start()
        .gap(kit::points(8.))
        .min_w_0()
        .child(
            // As high as one line, to stay beside the first of several.
            div()
                .flex()
                .flex_none()
                .items_center()
                .child(dot(tone, &colors))
                .child(div().w(px(0.)).overflow_hidden().child(" ")),
        )
        .child(said(id, word).min_w_0().text_color(color))
}

/// One small square for each copy, hollow when it does not run.
pub fn copies(tones: impl Iterator<Item = Tone>, kind: Kind, cx: &App) -> impl IntoElement {
    let colors = colors(cx);
    let color = kind.color(&colors);
    let squares = tones.map(|tone| {
        let square = div().flex_none().size(kit::points(8.)).rounded(px(2.));
        match tone {
            Tone::Active => square.bg(color),
            _ => square.border_1().border_color(tone_color(tone, &colors)),
        }
    });
    div()
        .flex()
        .flex_wrap()
        .justify_end()
        .gap(kit::points(4.))
        .children(squares.collect::<Vec<_>>())
}

/// A card among others. It grows with the room there is, from `narrowest`.
pub fn card(id: impl Into<ElementId>, narrowest: f32, ground: Hsla, cx: &App) -> Stateful<Div> {
    surface(id, ground, cx)
        .flex_grow(1.)
        .flex_shrink(1.)
        .flex_basis(kit::points(narrowest))
}

/// A card as wide as its place, and as high as what is on it.
pub fn surface(id: impl Into<ElementId>, ground: Hsla, cx: &App) -> Stateful<Div> {
    div()
        .id(id)
        .min_w_0()
        .flex()
        .flex_col()
        .gap(kit::points(8.))
        .p(kit::points(16.))
        .rounded(px(16.))
        .bg(ground)
        .when(kit::system::is_lined(cx), |card| {
            card.border_1().border_color(colors(cx).edge)
        })
}

/// Cards beside each other, as many as fit.
pub fn cards(id: &'static str, name: &'static str, cards: Vec<AnyElement>) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::List)
        .aria_label(name)
        .flex()
        .flex_wrap()
        .gap(kit::points(8.))
        .children(cards)
}

/// A titled part of the panel, with something small at the end of its title.
pub fn part(
    id: &'static str,
    title: &'static str,
    beside: Option<AnyElement>,
    content: impl IntoElement,
    cx: &App,
) -> AnyElement {
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(title)
        .flex()
        .flex_col()
        .gap(kit::points(8.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(kit::points(16.))
                .child(
                    said("title", title)
                        .flex_none()
                        .text_size(kit::points(12.))
                        .text_color(colors(cx).quiet),
                )
                .children(beside),
        )
        .child(content)
        .into_any_element()
}

/// Details that few people need, closed at first.
pub fn technical(
    open: bool,
    title: &'static str,
    toggle: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut App) + 'static,
    content: impl FnOnce() -> AnyElement,
    cx: &App,
) -> impl IntoElement {
    let colors = colors(cx);
    let chevron = if open {
        "icons/chevron-down.svg"
    } else {
        "icons/chevron-right.svg"
    };
    let surface = div()
        .flex()
        .items_center()
        .gap(kit::points(4.))
        .py(kit::points(4.))
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .rounded(px(8.))
        .text_size(kit::points(12.))
        .text_color(colors.quiet)
        .hover(|this| this.text_color(colors.ink))
        .child(
            svg()
                .path(chevron)
                .size(kit::points(14.))
                .text_color(colors.quiet),
        )
        .child(title);
    div()
        .flex()
        .flex_col()
        .gap(kit::points(8.))
        .child(kit::pressable("technical", title, surface, toggle).expanded(open))
        .when(open, |this| this.child(content()))
}

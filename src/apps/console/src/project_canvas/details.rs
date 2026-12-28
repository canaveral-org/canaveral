//! What is known of the thing selected, beside the canvas.

use gpui_kit::{
    div, px, AnyElement, App, Div, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
};

use super::{map::Thing, text as words};
use crate::{
    canvas::{BlockState, Tone},
    kit::{self, colors, Symbol},
    model::look,
};

/// The narrowest card for a fact.
const CARD: f32 = 140.;

/// Something that a line leads to, with what shows it.
pub struct Joined {
    pub thing: Thing,
    pub label: String,
    pub show: AnyElement,
}

/// An address as it is read, and as it is used elsewhere.
pub struct Address {
    pub shown: String,
    pub copied: String,
}

fn symbol(thing: Thing) -> Symbol {
    Symbol::Kind(match thing {
        Thing::Route(_) => look::Kind::Address,
        Thing::Service(_) => look::Kind::Service,
        Thing::Volume(_) => look::Kind::Volume,
    })
}

fn tone(tone: Tone) -> look::Tone {
    match tone {
        Tone::Idle => look::Tone::Idle,
        Tone::Active => look::Tone::Active,
        Tone::Busy => look::Tone::Busy,
        Tone::Warning => look::Tone::Warning,
        Tone::Danger => look::Tone::Danger,
    }
}

/// Text that is also read out. Plain text is not.
fn said(id: &'static str, text: impl Into<SharedString>) -> Stateful<Div> {
    let text = text.into();
    div()
        .id(id)
        .role(Role::Label)
        .aria_value(text.clone())
        .child(text)
}

fn quiet(id: &'static str, text: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    said(id, text).text_xs().text_color(colors(cx).quiet)
}

/// What it is and how it does.
pub fn about(about: String, state: Option<&BlockState>, cx: &App) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .children(state.map(|state| kit::status("state", tone(state.tone), state.text.clone(), cx)))
        .child(quiet("about", about, cx))
        .into_any_element()
}

/// An address on a card, to copy.
pub fn address(address: Address, cx: &App) -> AnyElement {
    let name = words::copy_address(&address.shown);
    let row = div()
        .flex()
        .items_center()
        .gap_3()
        .child(
            said("shown", address.shown.clone())
                .flex_1()
                .min_w_0()
                .truncate(),
        )
        .child(kit::copy_button("copy-address", address.copied, name));
    let row = vec![row.into_any_element()];
    kit::card("address", address.shown, None, row, cx).into_any_element()
}

/// Each fact on a card of its own.
pub fn facts(facts: Vec<(String, String)>, cx: &App) -> Option<AnyElement> {
    if facts.is_empty() {
        return None;
    }
    let cards = facts.into_iter().enumerate().map(|(index, (name, value))| {
        let both = format!("{name}: {value}");
        let fact = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(quiet("name", name, cx))
            .child(said("value", value));
        let card = kit::card("fact", both, None, vec![fact.into_any_element()], cx);
        div()
            .id(index)
            .role(Role::ListItem)
            .flex()
            .flex_grow(1.)
            .flex_basis(px(CARD))
            .child(card)
    });
    let cards = div()
        .id("facts")
        .role(Role::List)
        .aria_label(words::KNOWN)
        .flex()
        .flex_wrap()
        .gap_2()
        .children(cards);
    Some(cards.into_any_element())
}

/// What the lines lead to.
pub fn joined(joined: Vec<Joined>, cx: &App) -> Option<AnyElement> {
    if joined.is_empty() {
        return None;
    }
    let rows = joined.into_iter().enumerate().map(|(index, to)| {
        div()
            .id(index)
            .role(Role::ListItem)
            .flex()
            .items_center()
            .gap_3()
            .child(kit::symbol_tile(symbol(to.thing), cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(said("label", to.label).truncate())
                    .child(quiet("what", words::what(to.thing), cx)),
            )
            .child(to.show)
    });
    let rows = div()
        .id("joined-rows")
        .role(Role::List)
        .aria_label(words::JOINED)
        .flex()
        .flex_col()
        .gap_3()
        .children(rows);
    let part = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(quiet("joined", words::JOINED, cx))
        .child(kit::card(
            "joined-card",
            words::JOINED,
            None,
            vec![rows.into_any_element()],
            cx,
        ));
    Some(part.into_any_element())
}

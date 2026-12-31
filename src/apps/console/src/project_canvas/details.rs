//! What is known of the thing selected, beside the canvas.

use gpui_kit::{
    AnyElement, App, IntoElement, ParentElement as _, Role, StatefulInteractiveElement as _,
    Styled as _, div,
};

use super::{
    map::{Address, Thing},
    text as words,
};
use crate::{
    canvas::BlockState,
    kit::{self, Symbol},
    model::look,
};

/// Something that a line leads to, with what shows it.
pub(super) struct Joined {
    pub thing: Thing,
    pub label: String,
    pub show: AnyElement,
}

pub(super) fn symbol(thing: Thing) -> Symbol {
    let kind = match thing {
        Thing::Route(_) => look::Kind::Address,
        Thing::Service(_) => look::Kind::Service,
        Thing::Vm(_) => look::Kind::Vm,
        Thing::Volume(_) => look::Kind::Volume,
        Thing::Database(_) => look::Kind::Database,
        Thing::Secret(_) => return Symbol::Secret,
    };
    Symbol::Kind(kind)
}

/// What it is and how it does.
pub(super) fn about(about: String, state: Option<&BlockState>, cx: &App) -> AnyElement {
    kit::column("about", kit::Gap::Small)
        .children(state.map(|state| kit::status("state", state.tone, state.text.clone(), cx)))
        .child(kit::quiet_line("about-text", about, cx))
        .into_any_element()
}

/// An address on a card, to copy.
pub(super) fn address(address: &Address) -> AnyElement {
    let name = words::copy_address(&address.shown);
    let row = kit::line("address-value", kit::Gap::Related)
        .child(div().flex_1().min_w_0().child(kit::spoken(
            "shown",
            address.shown.clone(),
            div().truncate().child(address.shown.clone()),
        )))
        .child(kit::copy_button(
            "copy-address",
            address.copied.clone(),
            name,
        ));
    let row = vec![row.into_any_element()];
    kit::card("address", address.shown.clone(), None, row).into_any_element()
}

/// Each fact on a card of its own.
pub(super) fn facts(facts: Vec<(String, String)>, cx: &App) -> Option<AnyElement> {
    if facts.is_empty() {
        return None;
    }
    let cards = facts
        .into_iter()
        .map(|(name, value)| {
            let both = format!("{name}: {value}");
            let words = kit::column("fact-text", kit::Gap::Small)
                .child(kit::quiet_line("name", name, cx))
                .child(kit::spoken("value", value.clone(), div().child(value)));
            kit::card("fact", both, None, vec![words.into_any_element()]).into_any_element()
        })
        .collect();
    Some(
        kit::small_cards("facts", words::KNOWN, kit::measure::CANVAS_FACT_MIN, cards)
            .into_any_element(),
    )
}

/// What the lines lead to.
pub(super) fn joined(joined: Vec<Joined>, cx: &App) -> Option<AnyElement> {
    if joined.is_empty() {
        return None;
    }
    let rows = joined.into_iter().enumerate().map(|(index, to)| {
        kit::line(index, kit::Gap::Related)
            .role(Role::ListItem)
            .child(
                kit::column("joined-name", kit::Gap::Small)
                    .flex_1()
                    .child(kit::card_head(
                        symbol(to.thing),
                        to.label,
                        words::what(to.thing),
                        cx,
                    )),
            )
            .child(to.show)
    });
    let rows = kit::column("joined-rows", kit::Gap::Related)
        .role(Role::List)
        .aria_label(words::JOINED)
        .children(rows);
    let part = kit::column("joined", kit::Gap::Small)
        .child(kit::quiet_line("joined-title", words::JOINED, cx))
        .child(kit::card(
            "joined-card",
            words::JOINED,
            None,
            vec![rows.into_any_element()],
        ));
    Some(part.into_any_element())
}

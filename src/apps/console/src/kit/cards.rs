//! Cards, the panel beside the work, and what a place shows while it is empty.

use std::rc::Rc;

use gpui_kit::{
    component::{
        button::{Button, ButtonVariants as _},
        label::Label,
        ActiveTheme as _, Icon, IconName, StyledExt as _,
    },
    div, point,
    prelude::FluentBuilder as _,
    relative, AnyElement, App, Bounds, ClickEvent, DefiniteLength, Div, ElementId, Entity, Hsla,
    InteractiveElement as _, IntoElement, ParentElement, PathBuilder, Pixels, Rems, RenderOnce,
    Role, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};

use super::{
    look::{hsla, palette, symbol_tile, Symbol},
    measure,
    miniature::{miniature, Picture},
    OnSelect,
};
use crate::model::text;

/// Cards beside each other, as many as fit, read out as one list.
pub fn cards(id: &'static str, name: &'static str, cards: Vec<AnyElement>) -> impl IntoElement {
    grid(id, name, cards, measure::GRID_MIN, measure::GRID_MAX)
}

/// Cards with room for compound widgets as well as text.
pub fn wide_cards(
    id: &'static str,
    name: &'static str,
    cards: Vec<AnyElement>,
) -> impl IntoElement {
    grid(
        id,
        name,
        cards,
        measure::SAMPLE_CARD_MIN,
        measure::SAMPLE_CARD_MAX,
    )
}

/// The same in a narrow place, for cards that need no more than `narrowest`.
pub fn small_cards(
    id: &'static str,
    name: &'static str,
    narrowest: f32,
    cards: Vec<AnyElement>,
) -> impl IntoElement {
    grid(id, name, cards, super::points(narrowest), measure::GRID_MAX)
}

/// The same for cards with a picture, which gets the room that there is.
pub fn large_cards(
    id: &'static str,
    name: &'static str,
    cards: Vec<AnyElement>,
) -> impl IntoElement {
    grid(
        id,
        name,
        cards,
        measure::PREVIEW_CARD_MIN,
        measure::GRID_MAX,
    )
}

/// The same for cards of very different heights, such as one with a form: each
/// is as tall as what it holds.
pub fn uneven_cards(
    id: &'static str,
    name: &'static str,
    cards: Vec<AnyElement>,
) -> impl IntoElement {
    grid(id, name, cards, measure::GRID_MIN, measure::GRID_MAX).items_start()
}

fn grid(
    id: &'static str,
    name: &'static str,
    cards: Vec<AnyElement>,
    least: Rems,
    most: Rems,
) -> Stateful<Div> {
    let cards = cards.into_iter().enumerate().map(|(index, card)| {
        let place = place(least, most).mb(measure::LG).id(index);
        place.role(Role::ListItem).child(card).into_any_element()
    });
    rows(cards.collect(), least, most)
        .id(id)
        .role(Role::List)
        .aria_label(name)
}

/// Things in columns of the same width, as many as fit, for inside a card. A
/// column is between `least` and `most` wide.
pub fn columns(things: Vec<AnyElement>, least: f32, most: f32) -> impl IntoElement {
    let (least, most) = (super::points(least), super::points(most));
    let things = things.into_iter();
    let things = things.map(|thing| {
        let place = place(least, most).mb(measure::LG);
        place.child(thing).into_any_element()
    });
    rows(things.collect(), least, most)
}

fn place(least: Rems, most: Rems) -> Div {
    div()
        .flex()
        .flex_grow(1.)
        .flex_basis(least)
        .min_w_0()
        .max_w(most)
}

fn rows(places: Vec<AnyElement>, least: Rems, most: Rems) -> Div {
    // Without these the last row would be shared by fewer and wider cards. Rows of
    // only these have no height, so the space between rows belongs to the cards.
    let rest = (0..6).map(|_| place(least, most));
    div()
        .flex()
        .flex_wrap()
        .gap_x(measure::LG)
        .mb(-measure::OUTER_INSET)
        .children(places)
        .children(rest)
}

/// One thing on a surface of its own. With `on_open` the whole card is the
/// button that opens it, named by `name`.
pub fn card(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    on_open: Option<OnSelect>,
    children: Vec<AnyElement>,
) -> Card {
    Card {
        id: id.into(),
        name: name.into(),
        on_open,
        children,
        ground: None,
        preview: false,
    }
}

pub fn project_picture(
    picture: Picture,
    faded: bool,
    state: Option<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(measure::SM)
        .child(
            div()
                .when(faded, |picture| {
                    picture.opacity(super::system::faded(0.5, cx))
                })
                .child(miniature(picture, cx)),
        )
        .child(div().min_h(measure::ICON_LARGE).children(state))
}

#[derive(IntoElement)]
pub struct Card {
    id: ElementId,
    name: SharedString,
    on_open: Option<OnSelect>,
    children: Vec<AnyElement>,
    ground: Option<Hsla>,
    preview: bool,
}

impl Card {
    /// On a panel, which is itself above the work, a card has the ground of the
    /// work behind it to stand out.
    pub fn on_panel(self, cx: &App) -> Self {
        let ground = (!cx.theme().is_dark()).then(|| hsla(palette(cx).canvas));
        Self { ground, ..self }
    }

    pub fn project_preview(self, title: impl Into<SharedString>) -> Self {
        let mut children = vec![card_title(title).into_any_element()];
        children.extend(self.children);
        Self {
            preview: true,
            children,
            ..self
        }
    }
}

impl RenderOnce for Card {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        // The same surface as a machine on the map of the cluster.
        let surface = super::card::padded(cx)
            .flex()
            .flex_col()
            .gap(measure::LG)
            .w_full()
            .min_w_0()
            .when(self.preview, |card| {
                card.gap(measure::MD)
                    .px(measure::CARD_PADDING - measure::SM)
                    .pt(measure::CARD_PADDING - measure::XS)
                    .pb(measure::CARD_PADDING - measure::SM)
            })
            .when_some(self.ground, |card, ground| card.bg(ground))
            .children(self.children);
        let Some(on_open) = self.on_open else {
            return surface
                .id(self.id)
                .test_support()
                .role(Role::Group)
                .aria_label(self.name)
                .into_any_element();
        };
        let hover = cx.theme().input;
        let surface = surface.hover(|style| style.border_color(hover));
        super::pressable(self.id, self.name, surface, move |_, window, cx| {
            on_open(window, cx);
        })
        .into_any_element()
    }
}

/// Someone, by the first letters of their name. It is only a picture: the name
/// stands beside it.
pub fn person(name: &str, cx: &App) -> impl IntoElement {
    super::portrait::avatar(name, measure::BAR, cx)
}

/// The top of a card of someone, with their whole name. Without a name they have
/// not joined yet, so there are no letters to draw.
pub fn person_head(
    name: Option<&str>,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    let picture = person(name.unwrap_or_default(), cx);
    let title = div().child(title.into());
    head(picture, title, detail, cx)
}

/// The top of a card: what it is, by its symbol, its name and a quiet line.
pub fn card_head(
    symbol: Symbol,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    let title = div().truncate().child(title.into());
    head(symbol_tile(symbol, cx), title, detail, cx)
}

pub fn chart_head(
    symbol: Symbol,
    title: impl Into<SharedString>,
    state: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    div()
        .flex()
        .flex_wrap()
        .justify_between()
        .items_center()
        .gap(measure::SM)
        .child(
            div()
                .flex()
                .min_w_0()
                .items_center()
                .gap(measure::MD)
                .child(symbol_tile(symbol, cx))
                .child(card_title(title)),
        )
        .child(state)
}

fn head(
    picture: impl IntoElement,
    title: Div,
    detail: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(measure::MD)
        .min_w_0()
        .child(picture)
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .child(title.text_sm().font_semibold())
                .child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(detail.into()),
                ),
        )
}

/// A quiet line or two of text on a card.
pub fn card_text(id: &'static str, text: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    Label::new(text)
        .id(id)
        .text_sm()
        .text_color(cx.theme().muted_foreground)
}

/// A few words of less weight, which are never cut off.
pub fn quiet(text: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    div()
        .flex_none()
        .text_xs()
        .text_color(hsla(palette(cx).quiet))
        .child(text.into())
}

/// Quiet text that is read on its own, such as a filter result or an axis.
pub fn quiet_line(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    let text = text.into();
    spoken(id, text.clone(), quiet(text, cx))
}

/// A name of less weight, which is cut off where there is no room for it.
pub fn quiet_name(name: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    div()
        .min_w_0()
        .max_w(measure::NARROW_CONTENT)
        .truncate()
        .text_xs()
        .text_color(hsla(palette(cx).quiet))
        .child(name.into())
}

/// A few amounts beside each other, each under what it is of. They go on below
/// where there is no room.
pub fn facts(facts: Vec<(&'static str, String)>, cx: &App) -> impl IntoElement {
    let facts = facts.into_iter().map(|(name, value)| fact(name, value, cx));
    div()
        .flex()
        .flex_wrap()
        .gap_x(measure::XL)
        .gap_y(measure::SM)
        .children(facts)
}

fn fact(name: &'static str, value: String, cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .child(quiet(name, cx))
        .child(div().text_sm().child(value))
}

/// The same below each other, for the details of one card. A screen reader
/// reads each on its own.
pub fn details(
    id: &'static str,
    details: Vec<(&'static str, String)>,
    cx: &App,
) -> impl IntoElement {
    let details = details.into_iter().enumerate();
    let details = details.map(|(index, (name, value))| {
        let words = format!("{name}: {value}");
        spoken(index, words, fact(name, value, cx))
    });
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap(measure::SM)
        .children(details)
}

/// What something is allowed to do, one to a line with a tick before it.
pub fn ticks(things: Vec<&'static str>, cx: &App) -> impl IntoElement {
    let color = hsla(palette(cx).quiet);
    let things = things.into_iter().map(|thing| {
        div()
            .flex()
            .gap(measure::SM)
            .min_w_0()
            .child(
                Icon::new(IconName::Check)
                    .size(measure::LG)
                    .mt(measure::XXS)
                    .flex_none()
                    .text_color(color),
            )
            .child(div().min_w_0().child(thing))
    });
    div()
        .flex()
        .flex_col()
        .gap(measure::XS)
        .text_sm()
        .children(things)
}

/// A card as wide as the screen that says what the whole screen is about: its
/// symbol, its name with `about` below it, and what can be done with it.
pub fn overview(
    id: &'static str,
    symbol: Symbol,
    name: String,
    about: Vec<AnyElement>,
    facts: Vec<(&'static str, String)>,
    actions: Vec<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    let title = spoken("name", name.clone(), card_title(name.clone()));
    let facts = facts.into_iter().map(|(name, value)| {
        let words = format!("{name}: {value}");
        spoken(name, words, fact(name, value, cx))
    });
    let content = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(measure::BAR_BUTTON)
        .gap_y(measure::LG)
        .child(
            div()
                .flex()
                .flex_1()
                .items_center()
                .gap(measure::MD)
                .min_w(measure::CHART_WIDTH)
                .child(symbol_tile(symbol, cx))
                .child(div().min_w_0().child(title).children(about)),
        )
        .children(facts)
        .when(!actions.is_empty(), |content| {
            content.child(super::row("actions", actions))
        });
    card(id, name, None, vec![content.into_any_element()])
}

/// Words that a screen reader reads on their own. Inside a card that opens as a
/// whole they are part of its name instead.
pub fn spoken(
    id: impl Into<ElementId>,
    words: impl Into<SharedString>,
    shown: impl IntoElement,
) -> impl IntoElement {
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(words)
        .min_w_0()
        .child(shown)
}

/// The name of a card that starts with a picture instead of a symbol.
pub fn card_title(title: impl Into<SharedString>) -> impl IntoElement {
    div()
        .min_w_0()
        .truncate()
        .text_size(measure::BODY)
        .font_semibold()
        .child(title.into())
}

/// The most that a panel takes of the width beside the work it belongs to. It
/// grows with the text until then.
pub fn most_beside() -> DefiniteLength {
    relative(0.6)
}

/// Details of one thing, at the right of the work it belongs to. Its close
/// button and Escape both call `on_close`.
pub fn side_panel(
    id: &'static str,
    name: impl Into<SharedString>,
    on_close: impl Fn(&mut Window, &mut App) + 'static,
    children: Vec<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    let (name, on_close) = (name.into(), Rc::new(on_close));
    let content = div()
        .flex()
        .flex_col()
        .gap(measure::XL)
        .p(measure::LG)
        .child(panel_head(name.clone(), on_close.clone()))
        .children(children);
    let content = super::scrolling("panel-content", content);
    panel(id, name, on_close, cx).child(content)
}

/// The same, for content that fills the panel and scrolls by itself, such as a
/// form that keeps its buttons in sight. In a `low` window it does not, and all
/// of it scrolls together.
pub fn side_panel_of(
    id: &'static str,
    name: impl Into<SharedString>,
    on_close: impl Fn(&mut Window, &mut App) + 'static,
    content: impl IntoElement,
    low: bool,
    cx: &App,
) -> impl IntoElement {
    let (name, on_close) = (name.into(), Rc::new(on_close));
    let head = panel_head(name.clone(), on_close.clone());
    let head = div()
        .flex_none()
        .px(measure::LG)
        .pt(measure::LG)
        .child(head);
    let panel = panel(id, name, on_close, cx);
    if low {
        let whole = div().child(head).child(content);
        return panel.child(super::scrolling("panel-content", whole));
    }
    panel
        .child(head)
        .child(div().flex_1().min_h_0().child(content))
}

type Close = Rc<dyn Fn(&mut Window, &mut App)>;

/// The name of a panel and the button that closes it.
fn panel_head(name: SharedString, on_close: Close) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(measure::SM)
        .child(
            div()
                .id("panel-title")
                .role(Role::Heading)
                .aria_level(2)
                .aria_label(name.clone())
                .min_w_0()
                .truncate()
                .font_semibold()
                .child(name),
        )
        .child(
            Button::new("close-panel")
                .ghost()
                .icon(IconName::Close)
                .tooltip(text::CLOSE)
                .on_click(move |_, window, cx| on_close(window, cx)),
        )
}

fn panel(
    id: &'static str,
    name: SharedString,
    on_close: Close,
    cx: &App,
) -> impl IntoElement + ParentElement {
    div()
        .id(id)
        .test_support()
        .role(Role::Complementary)
        .aria_label(name)
        .on_key_down(move |event, window, cx| {
            if event.keystroke.key == "escape" {
                cx.stop_propagation();
                on_close(window, cx);
            }
        })
        .flex()
        .min_w_0()
        .flex_col()
        .w(measure::PANEL)
        .max_w_full()
        .h_full()
        .bg(hsla(palette(cx).grouped))
        .when(super::system::is_lined(cx), |panel| {
            panel.border_l_1().border_color(hsla(palette(cx).edge))
        })
}

/// What only someone who looks for it needs, such as identifiers. It is
/// closed until it is asked for, and stays as it was left while its screen is
/// there.
pub fn technical(
    id: &'static str,
    content: impl IntoElement,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    named_technical(id, text::TECHNICAL.into(), content, window, cx)
}

/// The same with a name of its own for a screen reader, such as on one card of
/// several.
pub fn named_technical(
    id: &'static str,
    name: String,
    content: impl IntoElement,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let open = window.use_keyed_state(id, cx, |_, _| false);
    technical_in(id, name, open, content, cx)
}

/// The same for a screen that keeps `open` itself, and observes it. That also
/// lasts while there is nothing to show, such as after a read that failed.
pub fn technical_in(
    id: &'static str,
    name: String,
    open: Entity<bool>,
    content: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    disclosure_in(id, name, text::TECHNICAL, open, content, cx)
}

pub fn disclosure(
    id: &'static str,
    label: &'static str,
    content: impl IntoElement,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let open = window.use_keyed_state(id, cx, |_, _| false);
    disclosure_in(id, label.to_owned(), label, open, content, cx)
}

fn disclosure_in(
    id: &'static str,
    name: String,
    label: &'static str,
    open: Entity<bool>,
    content: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    let is_open = *open.read(cx);
    let chevron = if is_open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    let hovered = cx.theme().foreground;
    // The words go on below each other where large text has little room.
    let surface = div()
        .flex()
        .items_center()
        .gap(measure::XS)
        .min_w_0()
        .px(measure::SM)
        .py(measure::XS)
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .rounded(measure::CARD_CORNER)
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .hover(move |this| this.text_color(hovered))
        .child(Icon::new(chevron).size(measure::LG).flex_none())
        .child(div().min_w_0().child(label));
    let toggle = move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
        open.update(cx, |open, cx| {
            *open = !*open;
            cx.notify();
        });
    };
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap(measure::MD)
        .child(
            div()
                .flex()
                .min_w_0()
                .child(super::pressable("toggle", name, surface, toggle).expanded(is_open)),
        )
        .when(is_open, |this| this.child(content))
}

/// What a place shows while there is nothing in it: a drawing of what will be
/// there, what it is for, and the next step.
pub fn empty(
    id: &'static str,
    symbol: Symbol,
    title: impl Into<SharedString>,
    text: impl Into<SharedString>,
    action: Option<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    let (title, text) = (title.into(), text.into());
    div()
        .id(id)
        .test_support()
        .role(Role::Group)
        .aria_label(format!("{title} {text}"))
        .flex()
        .flex_col()
        .items_center()
        .gap(measure::XL)
        .w_full()
        .py(measure::BAR_BUTTON)
        .child(outline(symbol, cx))
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(measure::XS)
                .max_w(measure::EDIT_CONTENT)
                .text_center()
                .child(div().font_semibold().child(title))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(text),
                ),
        )
        .children(action)
}

/// Three blocks that are not there yet, joined as they would be on a canvas,
/// with the symbol in the middle one.
pub(super) fn outline(symbol: Symbol, cx: &App) -> impl IntoElement {
    let color = hsla(palette(cx).control_edge);
    div()
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .w(measure::OUTLINE_WIDTH)
        .h(measure::OUTLINE_HEIGHT)
        .child(
            gpui_kit::canvas(
                |_, _, _| (),
                move |bounds, (), window, _| paint_outline(bounds, color, window),
            )
            .absolute()
            .inset_0(),
        )
        .child(symbol_tile(symbol, cx))
}

fn paint_outline(bounds: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let (middle, rem) = (bounds.center(), window.rem_size());
    let half = |width: f32, height: f32, x: f32, y: f32| {
        let by = |n: f32| super::points(n).to_pixels(rem);
        let center = middle + point(by(x), by(y));
        Bounds {
            origin: center - point(by(width), by(height)),
            size: gpui_kit::size(by(width * 2.), by(height * 2.)),
        }
    };
    let center = half(40., 32., 0., 0.);
    let sides = [half(26., 18., -86., 20.), half(26., 18., 86., -20.)];
    for block in [center, sides[0], sides[1]] {
        dashed(block, color, window);
    }
    for (from, to) in [
        (sides[0].right_center(), center.left_center()),
        (center.right_center(), sides[1].left_center()),
    ] {
        let mut line = PathBuilder::stroke(measure::STROKE);
        let half = (from.x + to.x) / 2.;
        line.move_to(from);
        line.cubic_bezier_to(to, point(half, from.y), point(half, to.y));
        if let Ok(line) = line.build() {
            window.paint_path(line, color);
        }
    }
}

fn dashed(bounds: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let radius = measure::BLOCK_CORNER;
    let round = point(radius, radius);
    let (left, right) = (bounds.left(), bounds.right());
    let (top, bottom) = (bounds.top(), bounds.bottom());
    let mut edge = PathBuilder::stroke(measure::STROKE)
        .dash_array(&[measure::DASH_SPACE, measure::DASH_SPACE]);
    edge.move_to(point(left + radius, top));
    for (straight, corner) in [
        (point(right - radius, top), point(right, top + radius)),
        (point(right, bottom - radius), point(right - radius, bottom)),
        (point(left + radius, bottom), point(left, bottom - radius)),
        (point(left, top + radius), point(left + radius, top)),
    ] {
        edge.line_to(straight);
        edge.arc_to(round, measure::ORIGIN, false, true, corner);
    }
    if let Ok(edge) = edge.build() {
        window.paint_path(edge, color);
    }
}

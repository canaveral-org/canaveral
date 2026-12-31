//! A sheet with every shared piece of `src/kit` that draws something, in each
//! of its states. All names and numbers are made up.

use std::rc::Rc;

use canaveral_console::{
    kit::{self, Symbol},
    model::look::{Kind, Tone, percent},
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Window, div,
};

pub(super) struct Pieces;

impl Pieces {
    pub(super) fn build(_: &mut Window, cx: &mut App) -> Entity<Self> {
        cx.new(|_| Self)
    }
}

/// A line that looks like a real one, and is the same each time.
fn load(level: f32) -> Vec<Option<f32>> {
    let wave = |at: f32| (at * 0.9).sin() * 0.07 + (at * 2.3).sin() * 0.05;
    // Nothing was measured for a moment.
    let value = |at| (at != 12).then(|| level + wave(at as f32));
    (0..30).map(value).collect()
}

fn row(children: Vec<AnyElement>) -> AnyElement {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_4()
        .children(children)
        .into_any_element()
}

fn states(cx: &App) -> AnyElement {
    let words = [
        "Healthy",
        "Stopped",
        "Starting",
        "Almost full",
        "Not running",
    ];
    let states = Tone::ALL.into_iter().zip(words);
    row(states
        .map(|(tone, word)| kit::status(word, tone, word, cx).into_any_element())
        .collect())
}

fn tile(kind: Kind, name: &'static str, tone: Tone, cx: &App) -> AnyElement {
    kit::tile::tile(name, kit::kind_color(kind, cx), None, 1, tone, cx).into_any_element()
}

fn kinds(cx: &App) -> AnyElement {
    let chips = Kind::ALL
        .into_iter()
        .map(|kind| tile(kind, kind.word(), Tone::Active, cx));
    row(chips.collect())
}

fn service(cx: &App) -> AnyElement {
    let color = kit::kind_color(Kind::Service, cx);
    let copies = [Tone::Active, Tone::Active, Tone::Busy];
    let state = "2 of 3 healthy";
    kit::card(
        "service",
        "web, 2 of 3 healthy",
        Some(Rc::new(|_, _| {})),
        vec![
            kit::card_head(Symbol::Kind(Kind::Service), "web", "example/web", cx)
                .into_any_element(),
            kit::sparkline("load", "Processor, now 45%", load(0.45), color, cx).into_any_element(),
            div()
                .flex()
                .justify_between()
                .items_center()
                .child(kit::status("state", Tone::Warning, state, cx))
                .child(kit::copies("copies", state, &copies, Kind::Service, cx))
                .into_any_element(),
        ],
    )
    .into_any_element()
}

fn stored(kind: Kind, name: &'static str, share: Option<f32>, cx: &App) -> AnyElement {
    let (tone, word) = match share {
        Some(share) if share >= 0.8 => (Tone::Warning, "Almost full"),
        Some(_) => (Tone::Active, "Healthy"),
        None => (Tone::Idle, "No reading"),
    };
    let value = share.map_or_else(|| "–".into(), percent);
    kit::card(
        name,
        format!("{name}, {word}"),
        Some(Rc::new(|_, _| {})),
        vec![
            kit::card_head(Symbol::Kind(kind), name, kind.word(), cx).into_any_element(),
            kit::meter(
                "full",
                "Storage",
                value,
                share,
                kit::kind_color(kind, cx),
                cx,
            )
            .into_any_element(),
            kit::status("state", tone, word, cx).into_any_element(),
        ],
    )
    .into_any_element()
}

fn machine(
    name: &'static str,
    processor: Option<f32>,
    memory: Option<f32>,
    cx: &App,
) -> AnyElement {
    let blue = kit::kind_color(Kind::Service, cx);
    let teal = kit::kind_color(Kind::Vm, cx);
    let points = processor.map_or_default(load);
    kit::card(
        name,
        name,
        Some(Rc::new(|_, _| {})),
        vec![
            kit::card_head(Symbol::Cluster, name, "16 GB", cx).into_any_element(),
            row(vec![
                kit::ring("processor", "Processor", processor, blue, cx).into_any_element(),
                kit::ring("memory", "Memory", memory, teal, cx).into_any_element(),
                div()
                    .flex_1()
                    .min_w_0()
                    .child(kit::sparkline(
                        "load",
                        "Processor, last hour",
                        points,
                        blue,
                        cx,
                    ))
                    .into_any_element(),
            ]),
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(tile(Kind::Service, "web", Tone::Active, cx))
                .child(tile(Kind::Database, "orders", Tone::Busy, cx))
                .child(tile(Kind::Volume, "files", Tone::Danger, cx))
                .into_any_element(),
        ],
    )
    .into_any_element()
}

fn nothing(cx: &App) -> AnyElement {
    kit::empty(
        "empty",
        Symbol::Projects,
        "No projects yet.",
        "A project holds the services, databases and addresses that belong together.",
        Some(
            kit::button_of(
                "create",
                "New project",
                kit::ButtonKind::Usual,
                kit::ButtonState::Ready,
                |_, _, _| {},
            )
            .into_any_element(),
        ),
        cx,
    )
    .into_any_element()
}

impl Render for Pieces {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cards = vec![
            service(cx),
            stored(Kind::Database, "orders", Some(0.38), cx),
            stored(Kind::Volume, "uploads", Some(0.82), cx),
            stored(Kind::Vm, "builder", None, cx),
            machine("Node One", Some(0.22), Some(0.61), cx),
            machine("Node Two", Some(0.86), Some(1.), cx),
            machine("Node Three", None, None, cx),
        ];
        let technical = kit::technical("technical", div(), window, cx).into_any_element();
        let panel = vec![
            states(cx),
            kinds(cx),
            kit::meter(
                "disk",
                "Disk",
                "3.8 of 10 GB",
                Some(0.38),
                kit::kind_color(Kind::Database, cx),
                cx,
            )
            .into_any_element(),
            kit::card(
                "on-panel",
                "Copy 1",
                None,
                vec![kit::status("copy", Tone::Active, "On Node One", cx).into_any_element()],
            )
            .on_panel(cx)
            .into_any_element(),
            technical,
        ];
        let panel = kit::side_panel("panel", "orders", |_, _| {}, panel, cx);
        div()
            .flex()
            .size_full()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_8()
                    .p_6()
                    .child(kit::grid("cards", "Pieces", cards, kit::GridSize::Standard))
                    .child(nothing(cx)),
            )
            .child(panel)
    }
}

//! The size of a service, as the form for a new one and the one that changes
//! it show it: how many copies, and small cards that draw how much each of
//! them gets against the largest machine.

use canaveral_sdk::types::ServiceSpec;
use gpui_kit::{
    AnyElement, App, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Toggled, Window, div, prelude::FluentBuilder as _, px, rgb, svg,
};

use crate::{
    kit::{self, Field},
    model::{
        errors::Wording,
        look::{Kind, Tone, share},
        palette::Rgb,
        service_create::{self as form, Machines, Size},
        text::new_service as words,
    },
};

/// What the sizes are held against when nothing is known of the machines, in
/// thousandths of a CPU and in bytes: twice the largest of them.
const USUAL_ROOM: (u64, u64) = (4_000, 8 << 30);

pub(super) fn hue(Rgb(value): Rgb) -> Hsla {
    rgb(value).into()
}

/// Text that supports what is above it, a line for each.
pub(super) fn quiet(id: &'static str, texts: Vec<String>, cx: &App) -> AnyElement {
    let texts = texts.into_iter().enumerate().map(|(index, text)| {
        let text = SharedString::from(text);
        div()
            .id(index)
            .role(Role::Label)
            .aria_label(text.clone())
            .child(text)
    });
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap_1()
        .text_xs()
        .text_color(kit::colors(cx).quiet)
        .children(texts)
        .into_any_element()
}

/// Fields side by side, or below each other where they do not fit.
pub(super) fn beside(fields: impl IntoIterator<Item = AnyElement>) -> AnyElement {
    let fields = fields
        .into_iter()
        .map(|field| div().flex_1().min_w_32().child(field));
    div()
        .flex()
        .flex_wrap()
        .items_end()
        .gap_3()
        .children(fields)
        .into_any_element()
}

/// A small card to choose among a few.
pub(super) struct Choice {
    pub id: SharedString,
    pub name: String,
    /// What it is, for who cannot see it.
    pub said: String,
    /// Whether it is the one in use, unless there is no other.
    pub chosen: Option<bool>,
    /// One that is off cannot be chosen. Its facts say why.
    pub on: bool,
    /// The least width it takes.
    pub width: f32,
    pub facts: Vec<AnyElement>,
}

/// Small cards side by side under a heading, of which one is in use.
pub(super) fn choices(
    id: &'static str,
    name: String,
    several: bool,
    cards: Vec<AnyElement>,
    cx: &App,
) -> AnyElement {
    let role = match several {
        true => Role::RadioGroup,
        false => Role::Group,
    };
    let name = SharedString::from(name);
    div()
        .id(id)
        .role(role)
        .aria_label(name.clone())
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_xs()
                .text_color(kit::colors(cx).quiet)
                .child(name),
        )
        .child(div().flex().flex_wrap().gap_2().children(cards))
        .into_any_element()
}

/// One of the small cards, which `choose` puts in use.
pub(super) fn choice<V: 'static>(
    one: Choice,
    choose: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    cx: &Context<V>,
) -> AnyElement {
    let edge = match one.chosen {
        Some(true) => kit::colors(cx).ink,
        _ => kit::card::edge(cx),
    };
    let card = div()
        .flex()
        .flex_col()
        .flex_1()
        .flex_basis(kit::points(one.width))
        .gap_2()
        .p_3()
        .rounded(px(8.))
        .border_2()
        .border_color(edge)
        .bg(hue(kit::palette(cx).canvas))
        .when(!one.on, |card| card.opacity(kit::system::faded(0.6, cx)))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(div().min_w_0().child(one.name))
                // The keyboard draws the same line around the card it is on.
                .when(one.chosen == Some(true), |name| {
                    name.child(
                        svg()
                            .path("icons/check.svg")
                            .flex_none()
                            .size(kit::points(14.))
                            .text_color(kit::colors(cx).ink),
                    )
                }),
        )
        .children(one.facts);
    match one.chosen {
        Some(chosen) if one.on => {
            let choose = cx.listener(move |this, _, window, cx| choose(this, window, cx));
            kit::pressable(one.id, one.said, card, choose)
                .chosen(chosen)
                .into_any_element()
        }
        chosen => card
            .id(one.id)
            .test_support()
            .aria_label(one.said)
            // It can be the one in use, from when it still fitted.
            .when_some(chosen, |card, chosen| {
                card.aria_toggled(match chosen {
                    true => Toggled::True,
                    false => Toggled::False,
                })
            })
            .role(match chosen {
                Some(_) => Role::RadioButton,
                None => Role::Group,
            })
            .into_any_element(),
    }
}

/// How much one container of each copy gets.
struct Container {
    name: String,
    /// What it has now, when it is there already.
    kept: Option<(u64, u64)>,
    size: Size,
    cpu: Field,
    memory: Field,
}

impl Container {
    fn new(name: &str, size: Size, window: &mut Window, cx: &mut App) -> Self {
        Self {
            name: name.into(),
            kept: None,
            size,
            cpu: Field::new("service-cpu", words::CPU_FIELD, false, window, cx),
            memory: Field::new("service-memory", words::MEMORY_FIELD, false, window, cx),
        }
    }

    /// The CPUs and memory, as they would be typed.
    fn amounts(&self, cx: &App) -> [String; 2] {
        match self.size.amounts() {
            Some(amounts) => amounts.map(Into::into),
            None => [&self.cpu, &self.memory].map(|field| field.value(cx)),
        }
    }

    /// The same in thousandths of a CPU and in bytes.
    fn exact(&self, cx: &App) -> Result<(u64, u64), Wording> {
        let amounts = self.amounts(cx);
        match self.kept {
            Some(kept) => form::resized(kept, &amounts),
            None => form::size(&amounts[0], &amounts[1]),
        }
    }
}

/// How many copies there are to be, and how much each of them gets.
pub struct Sizing {
    copies: u64,
    /// There can be only one copy, because it writes to a volume.
    alone: bool,
    containers: Vec<Container>,
}

impl Sizing {
    /// What a new service starts with.
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            copies: 1,
            alone: false,
            containers: vec![Container::new("", Size::default(), window, cx)],
        }
    }

    /// The size of a service that is there.
    pub fn of(spec: &ServiceSpec, window: &mut Window, cx: &mut App) -> Self {
        let config = &spec.workload.config;
        let containers = config.containers.iter().map(|one| {
            let each = (one.resources.cpu_millicores, one.resources.memory_bytes);
            let mut container = Container::new(&one.name, Size::of(each), window, cx);
            container.kept = Some(each);
            let [cpu, memory] = form::typed(each);
            container.cpu.set(&cpu, window, cx);
            container.memory.set(&memory, window, cx);
            container
        });
        Self {
            copies: config.replicas,
            containers: containers.collect(),
            alone: config.containers.iter().any(|one| !one.volumes.is_empty()),
        }
    }

    pub fn copies(&self) -> u64 {
        self.copies
    }

    /// The CPUs and the memory of a size of one's own, for each container.
    pub fn fields(&self) -> impl Iterator<Item = [&Field; 2]> {
        self.containers.iter().map(|one| [&one.cpu, &one.memory])
    }

    /// What each container gets, checked.
    pub fn exact(&self, cx: &App) -> Result<Vec<(u64, u64)>, Wording> {
        self.containers
            .iter()
            .enumerate()
            .map(|(index, one)| one.exact(cx).map_err(|error| error.after(index * 2)))
            .collect()
    }

    /// What each container has now, when it is there already.
    pub fn kept(&self) -> impl Iterator<Item = Option<(u64, u64)>> + '_ {
        self.containers.iter().map(|one| one.kept)
    }

    /// The CPUs and memory of each container, as they would be typed.
    pub fn amounts(&self, cx: &App) -> Vec<[String; 2]> {
        self.containers.iter().map(|one| one.amounts(cx)).collect()
    }

    fn step(&mut self, more: bool) {
        if let Some(copies) = self.stepped(more) {
            self.copies = copies;
        }
    }

    /// One copy more or less, where that is possible.
    fn stepped(&self, more: bool) -> Option<u64> {
        form::step(self.copies, more).filter(|_| !(more && self.alone))
    }

    /// Takes a step of the size. One's own starts at the step before it.
    fn resize(&mut self, index: usize, size: Size, window: &mut Window, cx: &mut App) {
        let Some(one) = self.containers.get_mut(index) else {
            return;
        };
        if let (Size::Own, Some([cpu, memory])) = (size, one.size.amounts()) {
            one.cpu.set(cpu, window, cx);
            one.memory.set(memory, window, cx);
        }
        one.size = size;
    }

    /// Whether a copy fits on one of `machines` when container `index` gets
    /// `each`. The others stay as they are, as far as they can be read. When
    /// they are too large without it, it is only held against the machines by
    /// itself, or no size could be chosen for any of them.
    fn fits(&self, machines: &Machines, index: usize, each: (u64, u64), cx: &App) -> bool {
        let others = self.containers.iter().enumerate();
        let others = others.filter(|(other, _)| *other != index);
        let others = form::sum(others.filter_map(|(_, one)| one.exact(cx).ok()));
        match machines.fit(others) {
            true => machines.fit(form::sum([others, each])),
            false => machines.fit(each),
        }
    }
}

/// How a view draws its sizing, and gets at it.
pub(super) struct Drawing<'a, V> {
    pub machines: &'a Machines,
    /// Whether it can be changed now.
    pub editing: bool,
    /// The sizing of the view, while it can be changed.
    pub of: fn(&mut V) -> Option<&mut Sizing>,
    /// The least width of a card.
    pub width: f32,
}

impl<V: 'static> Drawing<'_, V> {
    /// How many copies, drawn, and how much each of them gets.
    pub(super) fn parts(&self, sizing: &Sizing, cx: &Context<V>) -> Vec<AnyElement> {
        let several = sizing.containers.len() > 1;
        // Who may not know the machines hears nothing of them.
        let largest = self.machines.largest();
        let largest = largest.map(|room| words::largest(room, several));
        let sizes = sizing.containers.iter().enumerate();
        let sizes = sizes.map(|(index, one)| {
            // Said once, with the first bars.
            let largest = largest.clone().filter(|_| index == 0);
            let own = (one.size == Size::Own).then(|| {
                let fields = [&one.cpu, &one.memory];
                beside(fields.map(|field| field.render(cx).into_any_element()))
            });
            let name = words::each(several.then_some(one.name.as_str()));
            div()
                .id(("container", index))
                .when(several, |group| {
                    group
                        .role(Role::Group)
                        .aria_label(words::container(&one.name))
                })
                .flex()
                .flex_col()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(self.steps(sizing, index, name, cx))
                        .children(largest.map(|text| quiet("largest", vec![text], cx))),
                )
                .children(own)
                .into_any_element()
        });
        let alone = sizing
            .alone
            .then(|| quiet("alone", vec![words::ONE_COPY.into()], cx));
        [self.copies(sizing, cx)]
            .into_iter()
            .chain(alone)
            .chain(sizes)
            .collect()
    }

    fn copies(&self, sizing: &Sizing, cx: &Context<V>) -> AnyElement {
        let count = words::copies(sizing.copies);
        let step = |id, label, name: &str, more| {
            let enabled = self.editing && sizing.stepped(more).is_some();
            let of = self.of;
            let act = cx.listener(move |this: &mut V, _, _, cx| {
                if let Some(sizing) = of(this) {
                    sizing.step(more);
                    cx.notify();
                }
            });
            kit::action(id, label, Some(name.into()), enabled, act)
        };
        let tones = vec![Tone::Active; usize::try_from(sizing.copies).unwrap_or_default()];
        let drawn = kit::copies("copies-drawn", count.clone(), &tones, Kind::Service, cx);
        div()
            .id("copies")
            .role(Role::Group)
            .aria_label(format!("{}: {}", words::COPIES, sizing.copies))
            .flex()
            .items_center()
            .gap_3()
            .child(step("fewer", "−", words::FEWER, false))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(SharedString::from(count.clone())),
            )
            .child(step("more", "+", words::MORE, true))
            .child(div().flex_1().min_w_0().child(drawn))
            .child(kit::announcement("said", count))
            .into_any_element()
    }

    /// The steps of the size, each drawn as a part of the largest machine, or
    /// next to each other for who may not know the machines.
    fn steps(&self, sizing: &Sizing, index: usize, name: String, cx: &Context<V>) -> AnyElement {
        let whole = self.machines.largest().unwrap_or(USUAL_ROOM);
        let color = kit::kind_color(Kind::Service, cx);
        let cards = Size::ALL.map(|size| {
            let name = words::step(size);
            let fits = |each| sizing.fits(self.machines, index, each, cx);
            let fits = size.exact().is_none_or(fits);
            let mut facts = Vec::new();
            let mut said = vec![name.to_owned()];
            match (words::amounts(size), size.exact()) {
                (Some([cpu, memory]), Some(each)) => {
                    let share = |part: u64, whole: u64| share(part as f64, whole as f64);
                    said.extend([cpu.clone(), memory.clone()]);
                    let bars = [
                        ("processor", words::PROCESSOR, cpu, share(each.0, whole.0)),
                        ("memory", words::MEMORY, memory, share(each.1, whole.1)),
                    ];
                    facts.extend(bars.map(|(id, name, value, share)| {
                        kit::meter(id, name, value, share, color, cx).into_any_element()
                    }));
                }
                _ => facts.push(quiet("own", vec![words::OWN_SIZE.into()], cx)),
            }
            if !fits {
                said.push(words::TOO_LARGE.into());
                facts.push(quiet("too-large", vec![words::TOO_LARGE.into()], cx));
            }
            let one = Choice {
                id: format!("{size:?}").to_lowercase().into(),
                name: name.into(),
                said: said.join(", "),
                chosen: Some(size == sizing.containers[index].size),
                on: fits,
                width: self.width,
                facts,
            };
            let of = self.of;
            let choose = move |this: &mut V, window: &mut Window, cx: &mut Context<V>| {
                if let Some(sizing) = of(this) {
                    sizing.resize(index, size, window, cx);
                    cx.notify();
                }
            };
            choice(one, choose, cx)
        });
        choices("each", name, true, cards.into(), cx)
    }
}

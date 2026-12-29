//! How the panel of a service is drawn.

use std::rc::Rc;

use canaveral_sdk::types::{PermanentState, ServiceResource, VolumeResource};
use gpui_kit::{
    div, prelude::FluentBuilder as _, px, AnyElement, App, ClickEvent, Context, Div, ElementId,
    FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _,
    Render, Role, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};

use super::{
    model::{
        facts::{self, NameUse, Where},
        text as words,
    },
    ServicePanel,
};
use crate::{
    api::live,
    kit::{self, colors, hue, timeline::Line, Icon, Symbol},
    model::{
        errors, format,
        live::LiveState,
        look::{Kind, Tone},
        palette::{Appearance, Rgb},
        route::Route,
        services::{self, Copy, CopyState, Rest},
        text::{
            apps, new_service as form, permanent as shared, services as list_words,
            volume_use as volume_words, volumes as space_words, TECHNICAL, TRY_AGAIN,
        },
        usage::{self, Measure, Usage},
        volumes::grows,
    },
    screens,
};

/// The narrowest card for a number.
const CARD: f32 = 140.;
/// The narrowest chart. The panel has them below each other.
const CHART: f32 = 240.;
/// The narrowest card for a node, where a state and its copy fit on a line.
const NODE_CARD: f32 = 156.;
/// The narrowest column of the panel when it is a screen of its own.
const COLUMN: f32 = 300.;

type Act = fn(&mut ServicePanel, &mut Window, &mut Context<ServicePanel>);
pub(super) type Reload = fn(&mut ServicePanel, &mut Context<ServicePanel>);

impl ServicePanel {
    fn act(
        &self,
        id: &'static str,
        label: &'static str,
        enabled: bool,
        act: Act,
        cx: &Context<Self>,
    ) -> AnyElement {
        let act = cx.listener(move |this, _, window, cx| act(this, window, cx));
        kit::action(id, label, None, enabled, act).into_any_element()
    }

    /// The ground of a card. The panel is above the work, so there a card has
    /// the colour of the work behind it to stand out, as [`kit::card`] does.
    fn surface(&self, id: &'static str, cx: &App) -> Stateful<Div> {
        let lighter = self.beside.is_some() && kit::theme::shown(cx) == Appearance::Light;
        kit::card::surface(cx)
            .when(lighter, |card| card.bg(hsla(kit::palette(cx).canvas)))
            .id(id)
            .min_w_0()
            .flex()
            .flex_col()
    }

    fn card(
        &self,
        id: impl Into<ElementId>,
        name: impl Into<SharedString>,
        children: Vec<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        let card = kit::card(id, name, None, children);
        match self.beside {
            Some(_) => card.on_panel(cx).into_any_element(),
            None => card.into_any_element(),
        }
    }

    pub(super) fn listed(
        &self,
        id: &'static str,
        name: &'static str,
        rows: Vec<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        self.surface(id, cx)
            .role(Role::List)
            .aria_label(name)
            .gap(kit::points(12.))
            .p(kit::points(12.))
            .children(rows)
            .into_any_element()
    }

    /// How the service does, in the words of its card and its block, with a
    /// square for each copy.
    fn glance(
        &self,
        service: &ServiceResource,
        copies: &[Copy],
        large: bool,
        cx: &App,
    ) -> AnyElement {
        let (tone, state, squares) = list_words::standing_with(service, copies.to_vec());
        let late = self.service.read(cx).late(cx);
        let more = match services::rest(service) {
            _ if late => Some(words::READING_AGAIN.into()),
            _ if service.state == PermanentState::Deleting => {
                Some(format!("{} left", list_words::count(copies.len())))
            }
            Some(rest) => words::since(rest),
            None => None,
        };
        let name = list_words::status_of(service, copies);
        let size = if large { 20. } else { 14. };
        div()
            .id("glance")
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(name.clone()))
            .flex()
            .flex_col()
            .gap(kit::points(8.))
            .min_w_0()
            .child(
                div()
                    .when(large, |this| this.font_weight(FontWeight::SEMIBOLD))
                    .child(
                        kit::status("state", tone, state, cx)
                            .wraps()
                            .text_size(kit::points(size)),
                    ),
            )
            .children(more.map(|more| {
                said("more", more)
                    .text_size(kit::points(12.))
                    .text_color(colors(cx).quiet)
            }))
            .child(kit::announcement(
                "late-said",
                if late { words::READING_AGAIN } else { "" },
            ))
            .when(squares.len() > 1, |this| {
                this.child(kit::copies("squares", name, &squares, Kind::Service, cx))
            })
            .into_any_element()
    }

    /// What the copies use, over the last hour and against their limit. Where
    /// the use is not known, the limits alone.
    fn usage(&self, service: &ServiceResource, cx: &Context<Self>) -> AnyElement {
        let colors = colors(cx);
        let reading = self.usage.as_ref().map(|(_, usage, _)| usage.read(cx));
        let failed = match reading.map(|usage| usage.state()) {
            Some(LiveState::Failed(wording)) => Some(wording),
            _ => None,
        };
        let unknown = Usage::default();
        let used = self.used.as_ref().unwrap_or(&unknown);
        let quiet = |id: usize, text: String| {
            said(("why", id), text)
                .text_size(kit::points(12.))
                .text_color(colors.quiet)
        };
        let messages = used.messages();
        let messages = messages.iter().enumerate().map(|(index, (text, copies))| {
            quiet(index + 1, words::no_numbers(text, copies, used.copies()))
        });
        let answered = self.used.is_some() || failed.is_some();
        if answered && !used.is_known() {
            let unread = failed.map(|wording| {
                if !self.measures && *wording == errors::USE_NOT_MEASURED {
                    // Reading again does not help.
                    let text = format!("{} {}", wording.what, wording.then);
                    return quiet(0, text).into_any_element();
                }
                let reload: Reload = |this, cx| {
                    if let Some((_, usage, _)) = &this.usage {
                        usage.update(cx, |live, cx| live.reload(cx));
                    }
                };
                self.unread("use-unread", words::USE_UNREAD, reload, cx)
            });
            return div()
                .flex()
                .flex_col()
                .gap(kit::points(8.))
                .child(self.limits(service, cx))
                .children(messages)
                .children(unread)
                .into_any_element();
        }
        let old = failed.filter(|_| self.used.is_some());
        let needs = services::needs(&service.spec);
        let charts = [
            (Measure::Processor, needs.cpu_millicores, hue::processor(cx)),
            (Measure::Memory, needs.memory_bytes, hue::memory(cx)),
        ]
        .map(|(measure, limit, color)| self.chart(used, measure, limit, color, old.is_none(), cx));
        div()
            .id("usage")
            .role(Role::Group)
            .aria_label(words::USE)
            .flex()
            .flex_col()
            .gap(kit::points(8.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(kit::points(16.))
                    .children(charts),
            )
            .children(old.map(|wording| quiet(0, words::no_newer(&wording.what))))
            .children(messages)
            .into_any_element()
    }

    fn chart(
        &self,
        used: &Usage,
        measure: Measure,
        limit: u64,
        color: Hsla,
        answers: bool,
        cx: &App,
    ) -> AnyElement {
        let colors = colors(cx);
        let title = words::measure(measure, used.copies() > 1);
        let last = used.busiest(measure);
        let value = match last {
            Some(last) => words::used(measure, last.value, limit),
            None => words::limit(measure, limit),
        };
        let current = answers && last.is_some_and(|last| last.current);
        let close = current
            && limit > 0
            && last.is_some_and(|last| last.value as f64 >= limit as f64 * usage::CLOSE);
        let peak = used.peak(measure);
        // Something may use more than its limit for a moment.
        let top = peak.unwrap_or(0).max(limit).max(1) as f32;
        let lines = used.lines(measure).into_iter().map(|(replica, runs)| Line {
            parts: runs
                .into_iter()
                .map(|run| run.into_iter().map(|(x, y)| (x, y as f32 / top)).collect())
                .collect(),
            first: last.is_none_or(|last| last.replica == replica),
        });
        let name = words::chart(
            &title,
            &value,
            peak.map(|peak| words::used(measure, peak, limit)),
            last.map(|_| current),
        );
        let id = match measure {
            Measure::Processor => "processor",
            Measure::Memory => "memory",
        };
        let limit = (limit > 0).then_some(limit as f32 / top);
        let color = if close { hue::full(cx) } else { color };
        // What the dashed line is, or that the use is close to it.
        let mark = if close {
            kit::status("close", Tone::Warning, words::CLOSE_TO_LIMIT, cx).into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .gap(kit::points(4.))
                .when(limit.is_some(), |this| {
                    this.child(kit::timeline::limit_mark(cx))
                        .child(words::LIMIT)
                })
                .into_any_element()
        };
        let axis = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(kit::points(8.))
            .text_size(kit::points(12.))
            .text_color(colors.quiet)
            .child(words::HOUR_AGO)
            .child(mark)
            .child(words::NOW);
        div()
            .id(id)
            .flex_grow(1.)
            .flex_shrink(1.)
            .flex_basis(kit::points(CHART))
            .min_w_0()
            .flex()
            .flex_col()
            .gap(kit::points(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(kit::points(8.))
                    .child(
                        said("name", title)
                            .min_w_0()
                            .truncate()
                            .text_size(kit::points(12.))
                            .text_color(colors.quiet),
                    )
                    .child(
                        said("value", value)
                            .flex_none()
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(!current, |this| this.text_color(colors.quiet)),
                    ),
            )
            .child(kit::timeline::timeline(
                "chart",
                name,
                lines.collect(),
                limit,
                color,
                cx,
            ))
            .child(axis)
            .into_any_element()
    }

    /// What a copy may use at most.
    fn limits(&self, service: &ServiceResource, cx: &App) -> AnyElement {
        let needs = services::needs(&service.spec);
        let limit = |id: &'static str, name: &'static str, value: String| {
            let label = format!("{name}: {value}");
            let content = div()
                .flex()
                .flex_col()
                .gap(kit::points(4.))
                .child(
                    said("name", name)
                        .text_size(kit::points(12.))
                        .text_color(colors(cx).quiet),
                )
                .child(
                    said("value", value)
                        .text_size(kit::points(20.))
                        .font_weight(FontWeight::SEMIBOLD),
                );
            self.card(id, label, vec![content.into_any_element()], cx)
        };
        let limits = vec![
            limit(
                "processor",
                words::PROCESSOR,
                format::cpu(needs.cpu_millicores),
            ),
            limit(
                "memory",
                words::MEMORY,
                format::exact_bytes(needs.memory_bytes),
            ),
        ];
        let cards = kit::small_cards("limit-cards", words::LIMITS, CARD, limits);
        kit::wide_section("limits", words::LIMITS, cards, cx).into_any_element()
    }

    /// One copy on the card of its node.
    fn copy(&self, copy: &Copy, several: bool, cx: &App) -> AnyElement {
        let colors = colors(cx);
        let nodes = self.service.read(cx).nodes(cx);
        let note = match copy.state {
            // Its state already says that it starts.
            CopyState::Starting => String::new(),
            _ => list_words::copy_note(copy),
        };
        let main = list_words::copy_main(copy);
        let name = format!("{main}. {}", list_words::copy_detail(copy, nodes));
        let small = |id: &'static str, text: String| {
            said(id, text)
                .text_size(kit::points(12.))
                .text_color(colors.quiet)
        };
        div()
            .id(ElementId::Integer(copy.replica))
            .role(Role::ListItem)
            .aria_label(SharedString::from(name))
            .flex()
            .flex_col()
            .gap(kit::points(4.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(kit::points(8.))
                    .child(
                        kit::status(
                            "state",
                            list_words::copy_tone(&copy.state),
                            list_words::copy_state(&copy.state),
                            cx,
                        )
                        .wraps()
                        .text_size(kit::points(14.)),
                    )
                    .when(several, |this| {
                        let number = small("number", list_words::copy_name(copy));
                        this.child(number.flex_none())
                    }),
            )
            .when(!note.is_empty(), |this| this.child(small("note", note)))
            .children(words::restarts(copy.restarts).map(|text| small("restarts", text)))
            .into_any_element()
    }

    /// The copies, on a card for each node. Those that no node can take are
    /// counted by what stands in their way, with what lifts it.
    fn copies(&self, service: &ServiceResource, copies: &[Copy], cx: &App) -> AnyElement {
        let colors = colors(cx);
        if let (Some(rest), []) = (services::rest(service), copies) {
            let none = said(
                "no-copy",
                match rest {
                    Rest::Stopping => list_words::NO_COPY_REPORTED,
                    Rest::Stopped(_) => list_words::NO_COPY,
                },
            );
            let none = none.text_color(colors.quiet);
            return kit::wide_section("copies", words::COPIES, none, cx).into_any_element();
        }
        let nodes = self.service.read(cx).nodes(cx);
        let several = copies.len() > 1;
        let mut nowhere = None;
        let mut cards = Vec::new();
        for (at, here) in facts::by_node(copies) {
            let id = match at {
                Where::Node(id) => format!("on-{id}"),
                Where::Nowhere => "nowhere".into(),
                Where::Unsaid => "unsaid".into(),
            };
            let blocked = match at {
                Where::Nowhere => list_words::blocked(service, copies),
                _ => Vec::new(),
            };
            let shown = here
                .into_iter()
                .filter(|copy| !matches!(copy.state, CopyState::Blocked(_)))
                .map(|copy| self.copy(copy, several, cx));
            // Each reason is followed by what to do about it.
            let blocked = blocked.chunks(2).enumerate().map(|(index, texts)| {
                let [what, then] = [&texts[0], texts.get(1).unwrap_or(&texts[0])];
                div()
                    .id(ElementId::named_usize("blocked", index))
                    .flex()
                    .flex_col()
                    .gap(kit::points(4.))
                    .child(
                        kit::status("what", Tone::Warning, what.clone(), cx)
                            .wraps()
                            .text_size(kit::points(14.)),
                    )
                    .child(
                        said("then", then.clone())
                            .text_size(kit::points(12.))
                            .text_color(colors.quiet),
                    )
            });
            let place = words::place(at, nodes);
            let name = said("node", place.clone())
                .truncate()
                .font_weight(FontWeight::SEMIBOLD);
            let mut content = vec![name.into_any_element()];
            let shown: Vec<_> = shown.collect();
            if !shown.is_empty() {
                let list = div()
                    .id("copies")
                    .role(Role::List)
                    .aria_label(list_words::COPIES_LIST)
                    .flex()
                    .flex_col()
                    .gap_4()
                    .children(shown);
                content.push(list.into_any_element());
            }
            content.extend(blocked.map(IntoElement::into_any_element));
            if at == Where::Nowhere {
                // Not on a machine, so it does not look like one.
                nowhere = Some(
                    kit::card::outline(cx)
                        .id("nowhere")
                        .role(Role::Group)
                        .aria_label(SharedString::from(place))
                        .flex()
                        .flex_col()
                        .gap_4()
                        .p_4()
                        .children(content),
                );
            } else {
                cards.push(self.card(ElementId::Name(id.into()), place, content, cx));
            }
        }
        let cards = (!cards.is_empty())
            .then(|| kit::small_cards("copy-cards", words::COPY_PLACES, NODE_CARD, cards));
        let content = div()
            .flex()
            .flex_col()
            .gap_4()
            .children(cards)
            .children(nowhere);
        kit::wide_section("copies", words::COPIES, content, cx).into_any_element()
    }

    /// What the copies that stopped wrote last.
    fn last_error(&self, copies: &[Copy], cx: &App) -> Option<AnyElement> {
        let source = self.service.read(cx);
        let last_exit = source.last_exit()?;
        let errors = services::last_errors(copies, source.output(cx));
        // A copy that only starts for the first time wrote nothing before.
        let expected = copies.iter().any(|copy| {
            copy.stopped || matches!(copy.state, CopyState::Unhealthy | CopyState::Stopped)
        });
        let loaded = last_exit.read(cx).state().loaded().is_some();
        if errors.is_empty() && (loaded || !expected) {
            return None;
        }
        let reload = last_exit.clone();
        let colors = colors(cx);
        let content = kit::live(
            "last-error-data",
            last_exit.read(cx).state(),
            kit::LiveText {
                loading: list_words::LAST_ERROR_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |_| {
                let notes = errors.iter().enumerate().map(|(index, (error, copies))| {
                    let wrote = matches!(error, services::LastError::Wrote(_));
                    self.surface("error", cx)
                        .id(index)
                        .gap(kit::points(4.))
                        .p(kit::points(12.))
                        .text_size(kit::points(12.))
                        .child(said("of", list_words::error_of(copies)).text_color(colors.quiet))
                        .child(
                            said("words", list_words::last_error(error))
                                .when(wrote, |this| this.font_family(kit::theme::mono(cx))),
                        )
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(kit::points(8.))
                    .children(notes)
                    .into_any_element()
            },
            cx,
        );
        let title = list_words::LAST_ERROR_SECTION;
        Some(kit::wide_section("last-error", title, content, cx).into_any_element())
    }

    /// Something that could not be read, with Try again.
    pub(super) fn unread(
        &self,
        id: &'static str,
        text: &'static str,
        reload: Reload,
        cx: &Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_between()
            .gap(kit::points(8.))
            .child(
                said("text", text)
                    .min_w_0()
                    .text_size(kit::points(12.))
                    .text_color(colors(cx).quiet),
            )
            .child(kit::announcement("said", text))
            .child(kit::button(
                "again",
                TRY_AGAIN,
                cx.listener(move |this, _, _, cx| reload(this, cx)),
            ))
            .into_any_element()
    }

    /// Where the service is reached, each to copy, and why it is not reached
    /// otherwise.
    fn addresses(&self, service: &ServiceResource, cx: &Context<Self>) -> AnyElement {
        let colors = colors(cx);
        let has_port = facts::has_port(service);
        let routes = self.routes.read(cx).state();
        let services = self.services.read(cx).state();
        let name = facts::name_use(service, services.items());
        let addresses = facts::addresses(service, routes.items().unwrap_or(&[]), name);
        let unread = |state: &'static str, text, live: Reload| self.unread(state, text, live, cx);
        let mut notes = Vec::new();
        if matches!(routes, LiveState::Failed(_)) {
            let reload: Reload = |this, cx| this.routes.update(cx, |live, cx| live.reload(cx));
            notes.push(unread("routes-unread", words::ROUTES_UNREAD, reload));
        }
        if has_port && name == NameUse::Unknown && matches!(services, LiveState::Failed(_)) {
            let reload: Reload = |this, cx| this.services.update(cx, |live, cx| live.reload(cx));
            notes.push(unread("name-unread", words::NAME_UNREAD, reload));
        }
        let quiet = |id: &'static str, text: &'static str| {
            said(id, text)
                .text_size(kit::points(12.))
                .text_color(colors.quiet)
                .into_any_element()
        };
        if has_port {
            notes.extend(words::no_name(name).map(|text| quiet("no-name", text)));
        } else if addresses.is_empty() {
            notes.push(quiet("no-address", words::NO_ADDRESS));
        }
        if addresses.is_empty() && notes.is_empty() {
            notes.push(quiet("addresses-loading", words::ADDRESSES_LOADING));
        }
        if services::internet(&service.spec) {
            notes.push(quiet("internet", words::INTERNET));
        }
        let rows = (!addresses.is_empty()).then(|| {
            let rows = addresses.into_iter().enumerate().map(|(index, address)| {
                let shown = words::address(&address.shown);
                let reach = words::reach(&address.reach, address.open);
                row(shown)
                    .child(
                        said("reach", reach)
                            .text_size(kit::points(12.))
                            .text_color(colors.quiet),
                    )
                    .map(|text| {
                        ended(
                            ElementId::named_usize("address", index),
                            Kind::Address,
                            text,
                            kit::copy_button(
                                "copy",
                                words::copied(&address.shown),
                                words::copy_address(&address.shown),
                            ),
                            cx,
                        )
                    })
            });
            self.listed("address-rows", words::ADDRESSES, rows.collect(), cx)
        });
        let content = div()
            .flex()
            .flex_col()
            .gap(kit::points(8.))
            .children(rows)
            .children(notes);
        kit::wide_section("addresses", words::ADDRESSES, content, cx).into_any_element()
    }

    fn volumes(&self, service: &ServiceResource, cx: &Context<Self>) -> Option<AnyElement> {
        let state = self.volumes.as_ref();
        let state = state.map(|volumes| volumes.read(cx).state());
        let read = state.and_then(LiveState::items);
        let volumes = facts::volumes(service, read);
        let adding = self.add_volume(service, cx);
        if volumes.is_empty() && adding.is_empty() {
            return None;
        }
        let enabled = self.change_unavailable.is_none()
            && self.service.read(cx).signed_in(cx)
            && service.state != PermanentState::Deleting
            && self.managed_on_canvas(service).is_none();
        let colors = colors(cx);
        let rows = volumes.iter().enumerate().map(|(index, volume)| {
            let resource = read.and_then(|read| read.iter().find(|one| one.id == volume.id));
            let (size, state) = match volume.known.clone() {
                Some((size, tone, state)) => (size, Some((tone, state))),
                None => (None, None),
            };
            let folder = words::volume_folder(volume);
            let called = words::volume(volume);
            let shown = match &folder {
                Some(folder) => format!("{called}, {folder}"),
                None => called.clone(),
            };
            let folder = folder.map(|folder| {
                said("folder", folder)
                    .truncate()
                    .text_size(kit::points(12.))
                    .text_color(colors.quiet)
            });
            let state = state.map(|(tone, state)| kit::status("state", tone, state, cx).wraps());
            let text = row(called.clone()).children(folder).children(state);
            let size = said("size", size.map(format::exact_bytes).unwrap_or_default())
                .flex_none()
                .text_color(colors.quiet);
            let space = resource.and_then(|volume| screens::volume::space(volume, cx));
            let grow = resource.and_then(|one| self.grow(one, called.clone(), cx));
            let id = volume.id;
            let name = Some(volume_words::named(volume_words::TAKE, &called));
            let take = cx.listener(move |this, _, window, cx| {
                let taken = (id, shown.clone());
                this.service
                    .update(cx, |service, cx| service.take_volume(taken, window, cx));
            });
            let take = kit::action("take", volume_words::TAKE, name, enabled, take);
            let mut actions: Vec<_> = grow.into_iter().collect();
            actions.push(take.into_any_element());
            div()
                .id(ElementId::named_usize("volume", index))
                .role(Role::ListItem)
                .flex()
                .flex_col()
                .gap(kit::points(8.))
                .child(headed(Kind::Volume, text, size, cx))
                .children(space)
                .child(kit::row("actions", actions))
                .into_any_element()
        });
        let rows: Vec<_> = rows.collect();
        let rows = (!rows.is_empty()).then(|| self.listed("volume-rows", words::VOLUMES, rows, cx));
        let unread = matches!(state, Some(LiveState::Failed(_))).then(|| {
            let reload: Reload = |this, cx| {
                if let Some(volumes) = &this.volumes {
                    volumes.update(cx, |live, cx| live.reload(cx));
                }
            };
            self.unread("volumes-unread", words::VOLUMES_UNREAD, reload, cx)
        });
        let content = div()
            .flex()
            .flex_col()
            .gap(kit::points(8.))
            .children(rows)
            .children(unread)
            .children(adding);
        Some(kit::wide_section("volumes", words::VOLUMES, content, cx).into_any_element())
    }

    /// Whether members see it on their dashboard, for who chooses that, and
    /// whether one of them reported that it does not work.
    fn members(&self, cx: &App) -> (bool, Option<AnyElement>) {
        let tile = self.service.read(cx).tile().clone();
        let reported = tile.read(cx).is_reported(cx);
        let part = tile.read(cx).is_offered(cx).then(|| {
            let content = div().text_size(kit::points(14.)).child(tile);
            kit::wide_section("members", apps::MEMBERS_SECTION, content, cx).into_any_element()
        });
        (reported, part)
    }

    /// Makes a volume, called `name`, larger.
    fn grow(&self, volume: &VolumeResource, name: String, cx: &App) -> Option<AnyElement> {
        let volumes = self.volumes.clone().filter(|_| grows(volume))?;
        let label = space_words::grow_name(&name);
        let (organisation, project, _) = self.place;
        let volume = volume.clone();
        let id = volume.id;
        let newest: screens::volume::Newest = Rc::new(move |cx| {
            let volumes = volumes.read(cx).state().items()?;
            volumes.iter().find(|volume| volume.id == id).cloned()
        });
        let grow = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            let reload = Rc::new(move |cx: &mut App| {
                live::reload_volumes(organisation, project, cx);
            });
            let subject = screens::volume::Subject {
                volume: volume.clone(),
                name: name.clone(),
                newest: newest.clone(),
                reload,
            };
            screens::volume::grow(subject, window, cx);
        };
        let enabled = self.change_unavailable.is_none() && self.service.read(cx).signed_in(cx);
        let id = ElementId::Name(format!("grow-{id}").into());
        let button = kit::action(id, space_words::GROW, Some(label), enabled, grow);
        Some(button.into_any_element())
    }

    /// Whether a volume of the service fills up. Then it comes first.
    fn filling(&self, service: &ServiceResource, cx: &App) -> bool {
        let volumes = self.volumes.as_ref();
        let read = volumes.and_then(|volumes| volumes.read(cx).state().items());
        facts::filling(&facts::volumes(service, read))
    }

    fn actions(&self, service: &ServiceResource, cx: &Context<Self>) -> AnyElement {
        let management = self.managed_on_canvas(service);
        let enabled = service.state != PermanentState::Deleting
            && management.is_none()
            && self.change_unavailable.is_none();
        let toggle: Act = |this, window, cx| {
            this.changing = !this.changing;
            this.change_button = window.focused(cx);
            cx.notify();
        };
        let remove: Act = |this, window, cx| {
            this.service
                .update(cx, |service, cx| service.remove(window, cx))
        };
        let stop_or_start: Act = |this, window, cx| {
            this.service
                .update(cx, |service, cx| service.stop_or_start(window, cx))
        };
        let restart: Act = |this, window, cx| {
            this.service
                .update(cx, |service, cx| service.restart(window, cx))
        };
        let act = |id, label, act: Act| {
            let name = management
                .as_deref()
                .or(self.change_unavailable)
                .map(|why| format!("{label}. {why}"));
            kit::action(
                id,
                label,
                name,
                enabled,
                cx.listener(move |this, _, window, cx| act(this, window, cx)),
            )
            .into_any_element()
        };
        let change = act("change", words::CHANGE, toggle);
        let remove = act("remove", list_words::REMOVE, remove);
        // Stop and Start are one button, so that the focus stays on it when
        // its word changes.
        let stop_or_start = |label| act("stop-or-start", label, stop_or_start);
        let mut actions = match services::rest(service) {
            None => vec![
                change,
                act("restart", list_words::RESTART, restart),
                stop_or_start(list_words::STOP),
                remove,
            ],
            // Nothing runs that a restart could replace.
            Some(_) => vec![stop_or_start(list_words::START), change, remove],
        };
        if management.is_some() {
            if let Some(take_over) = self.take_over.clone() {
                actions.push(
                    kit::action(
                        "take-over",
                        crate::project_canvas::text::TAKE_OVER,
                        self.change_unavailable.map(|why| {
                            format!("{}. {why}", crate::project_canvas::text::TAKE_OVER)
                        }),
                        service.state == PermanentState::Desired
                            && self.change_unavailable.is_none(),
                        move |_, window, cx| take_over(window, cx),
                    )
                    .into_any_element(),
                );
            }
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(management.map(|why| kit::paragraphs("managed-reason", vec![why], cx)))
            .child(kit::row("actions", actions))
            .into_any_element()
    }

    /// Hides what can be changed. The dialog that opens now gives the focus
    /// back to what has it, so that has to be something that stays.
    fn chosen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.changing = false;
        if let Some(button) = self.change_button.take() {
            window.focus(&button, cx);
        }
    }

    /// What can be changed, with how it is now.
    fn changes(&self, service: &ServiceResource, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.changing
            || service.state == PermanentState::Deleting
            || self.managed_on_canvas(service).is_some()
        {
            return None;
        }
        let disabled = self.change_unavailable.is_some();
        let colors = colors(cx);
        let tile = hsla(kit::palette(cx).tile);
        let config = &service.spec.workload.config;
        let several = config.containers.len() > 1;
        let change = |what: String, now: String| {
            let mut name = format!("{what}. {now}");
            if let Some(why) = self.change_unavailable {
                name = format!("{}. {why}", name.trim_end_matches('.'));
            }
            let surface = div()
                .flex()
                .flex_col()
                .gap(kit::points(4.))
                .px(kit::points(12.))
                .py(kit::points(8.))
                .border_1()
                .border_color(gpui_kit::transparent_black())
                .rounded(px(8.))
                .when(disabled, |this| this.opacity(kit::system::faded(0.5, cx)))
                .when(!disabled, |this| this.hover(|this| this.bg(tile)))
                .child(what)
                .child(
                    div()
                        .text_size(kit::points(12.))
                        .text_color(colors.quiet)
                        .child(now),
                );
            (name, surface)
        };
        let needs = services::needs(&service.spec);
        let (name, surface) = change(
            form::SIZE.into(),
            words::size_now(config.replicas, (needs.cpu_millicores, needs.memory_bytes)),
        );
        let press = cx.listener(|this: &mut Self, _: &ClickEvent, window, cx| {
            if this.change_unavailable.is_some() {
                return;
            }
            this.chosen(window, cx);
            this.service
                .update(cx, |service, cx| service.change_size(window, cx));
            cx.notify();
        });
        let size = kit::pressable("change-size", name, surface, press).disabled(disabled);
        let containers = config.containers.iter().enumerate().map(|(index, one)| {
            let (name, surface) = change(
                words::container_change(&one.name, several),
                list_words::container_row(one),
            );
            let press = cx.listener(move |this: &mut Self, _: &ClickEvent, window, cx| {
                if this.change_unavailable.is_some() {
                    return;
                }
                this.chosen(window, cx);
                this.service.update(cx, |service, cx| {
                    service.change_container(index, window, cx);
                });
                cx.notify();
            });
            let id = ElementId::Name(format!("change-container-{index}").into());
            kit::pressable(id, name, surface, press).disabled(disabled)
        });
        let (name, surface) = change(
            form::INTERNET.into(),
            form::internet(services::internet(&service.spec)).into(),
        );
        let press = cx.listener(|this: &mut Self, _: &ClickEvent, window, cx| {
            if this.change_unavailable.is_some() {
                return;
            }
            this.chosen(window, cx);
            this.service
                .update(cx, |service, cx| service.change_internet(window, cx));
            cx.notify();
        });
        let internet = kit::pressable("change-internet", name, surface, press).disabled(disabled);
        let choices = self
            .surface("change-choices", cx)
            .p(kit::points(4.))
            .child(size)
            .children(containers.collect::<Vec<_>>())
            .child(internet);
        Some(kit::wide_section("changes", words::CHANGES, choices, cx).into_any_element())
    }

    /// What only a few people need. [`kit::technical_in`] keeps it closed.
    fn technical(&self, service: &ServiceResource, cx: &Context<Self>) -> AnyElement {
        let enabled = service.state != PermanentState::Deleting
            && self.managed_on_canvas(service).is_none()
            && self.change_unavailable.is_none();
        let edit: Act = |this, window, cx| {
            this.service
                .update(cx, |service, cx| service.edit_as_json(window, cx))
        };
        let manage: Act = |this, window, cx| {
            this.service
                .update(cx, |service, cx| service.manage(window, cx))
        };
        let actions = vec![
            self.act("edit-json", shared::EDIT_JSON, enabled, edit, cx),
            self.act("manage", shared::MANAGE, enabled, manage, cx),
        ];
        div()
            .flex()
            .flex_col()
            .gap(kit::points(16.))
            .text_size(kit::points(12.))
            .child(kit::fields(
                "service-fields",
                list_words::details(service),
                cx,
            ))
            .child(kit::row("technical-actions", actions))
            .into_any_element()
    }

    /// What the cluster says of the service that no other part does.
    fn conditions(
        &self,
        service: &ServiceResource,
        copies: &[Copy],
        cx: &App,
    ) -> Option<AnyElement> {
        let text = list_words::other_conditions(service, copies)?;
        let text = kit::paragraphs("text", vec![text], cx);
        let card = self
            .surface("conditions", cx)
            .p(kit::points(12.))
            .child(text);
        Some(card.into_any_element())
    }

    /// The panel's own head, beside a canvas. A screen has its title above.
    pub(super) fn head(
        &self,
        known: Option<(&ServiceResource, &[Copy])>,
        low: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let compact = low && kit::text_size::percent(cx) > 100;
        let title = known.map(|(service, _)| {
            let name = SharedString::from(service.spec.name.clone());
            div()
                .id("name")
                .test_support()
                .role(Role::Heading)
                .aria_level(2)
                .aria_label(name.clone())
                .min_w_0()
                .when(!compact, |name| name.truncate())
                .text_size(kit::points(20.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(name)
        });
        let glance = known.map(|(service, copies)| self.glance(service, copies, false, cx));
        let actions = div()
            .flex_none()
            .flex()
            // Without a name, while it is read, they stay on the right.
            .ml_auto()
            .child(kit::icon_button_sized(
                "own-screen",
                Icon::Maximize,
                words::OWN_SCREEN,
                true,
                &self.buttons[0],
                compact,
                cx.listener(|this, _, window, cx| {
                    let (organisation, project, id) = this.place;
                    let to = Route::Service(organisation, project, id);
                    (this.navigate.clone())(to, window, cx);
                }),
            ))
            .child(kit::icon_button_sized(
                "close",
                Icon::Close,
                words::CLOSE,
                true,
                &self.buttons[1],
                compact,
                cx.listener(|this, _, window, cx| this.close(window, cx)),
            ));
        let head = div().flex_none().flex().px(kit::points(16.));
        if compact {
            return head
                .flex_col()
                .gap(kit::points(4.))
                .py(kit::points(8.))
                .child(
                    div()
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap(kit::points(4.))
                        .children(title)
                        .child(actions),
                )
                .children(glance)
                .into_any_element();
        }
        let details = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(kit::points(4.))
            .children(title)
            .children(glance);
        head.items_start()
            .gap(kit::points(12.))
            .py(kit::points(16.))
            .child(kit::symbol_tile(Symbol::Kind(Kind::Service), cx))
            .child(details)
            .child(actions)
            .into_any_element()
    }

    fn beside(
        &self,
        content: Loaded,
        technical: Option<AnyElement>,
        low: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let mut name = SharedString::from(list_words::PANEL);
        let (head, body, foot) = match content {
            Loaded::Not(state) => (self.head(None, low, cx), vec![state], None),
            Loaded::Service(service, copies) => {
                name = service.spec.name.clone().into();
                let mut body = vec![];
                // Someone may have come for what a member reported.
                let (reported, members) = self.members(cx);
                let (first, later) = if reported {
                    (members, None)
                } else {
                    (None, members)
                };
                body.extend(first);
                body.extend(self.conditions(&service, &copies, cx));
                let (first, last) = match self.filling(&service, cx) {
                    true => (self.volumes(&service, cx), None),
                    false => (None, self.volumes(&service, cx)),
                };
                body.extend(first);
                body.push(self.usage(&service, cx));
                body.push(self.copies(&service, &copies, cx));
                body.extend(self.last_error(&copies, cx));
                body.push(self.addresses(&service, cx));
                body.extend(later);
                body.extend(last);
                body.extend(self.secrets(&service, cx));
                body.extend(technical);
                let foot = div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(kit::points(16.))
                    .p(kit::points(16.))
                    .border_t_1()
                    .border_color(hsla(kit::palette(cx).edge))
                    .children(self.changes(&service, cx))
                    .child(self.actions(&service, cx));
                (
                    self.head(Some((&service, &copies)), low, cx),
                    body,
                    Some(foot),
                )
            }
        };
        let switch = foot.as_ref().map(|_| self.switch_row(cx));
        self.beside_frame(name, cx)
            .map(|panel| {
                let body = div()
                    .px(kit::points(16.))
                    .pb(kit::points(24.))
                    .child(div().flex().flex_col().gap(kit::points(24.)).children(body));
                if low {
                    // There is no room for anything that stays in its place.
                    let whole = div()
                        .child(head)
                        .children(switch)
                        .child(body)
                        .children(foot);
                    return panel.child(kit::scrolling("panel-body", whole));
                }
                panel
                    .child(head)
                    .children(switch)
                    .child(kit::scrolling("panel-body", body))
                    .children(foot)
            })
            .into_any_element()
    }

    pub(super) fn beside_frame(
        &self,
        name: SharedString,
        cx: &Context<Self>,
    ) -> impl IntoElement + gpui_kit::ParentElement {
        div()
            .id("service-panel")
            .test_support()
            .role(Role::Complementary)
            .aria_label(name)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.close(window, cx);
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(hsla(kit::palette(cx).grouped))
            .text_color(colors(cx).ink)
            .text_size(kit::points(14.))
    }

    pub(super) fn switch_row(&self, cx: &Context<Self>) -> Div {
        div()
            .flex_none()
            .pb(kit::points(8.))
            .when(self.beside.is_some(), |row| row.px(kit::points(16.)))
            .child(self.log_switch(cx))
    }

    /// The panel as a screen: what runs beside where it is reached, or one
    /// below the other when there is no room.
    fn screen(
        &self,
        content: Loaded,
        technical: Option<AnyElement>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (service, copies) = match content {
            Loaded::Not(state) => return state,
            Loaded::Service(service, copies) => (service, copies),
        };
        let column = |share: f32, parts: Vec<AnyElement>| {
            div()
                .flex_grow(share)
                .flex_shrink(1.)
                .flex_basis(kit::points(COLUMN))
                .min_w_0()
                .flex()
                .flex_col()
                .gap(kit::points(32.))
                .children(parts)
        };
        let mut runs = vec![self.usage(&service, cx), self.copies(&service, &copies, cx)];
        runs.extend(self.last_error(&copies, cx));
        let (reported, mut members) = self.members(cx);
        let mut reached = vec![];
        if reported {
            reached.extend(members.take());
        }
        let mut volumes = self.volumes(&service, cx);
        // What asks for a look comes first.
        if self.filling(&service, cx) {
            reached.extend(volumes.take());
        }
        reached.push(self.addresses(&service, cx));
        reached.extend(members);
        reached.extend(volumes);
        reached.extend(self.secrets(&service, cx));
        div()
            .id("service-panel")
            .test_support()
            .flex()
            .flex_col()
            .gap(kit::points(32.))
            .max_w(kit::points(1100.))
            .text_size(kit::points(14.))
            .child(self.switch_row(cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(kit::points(16.))
                    .child(self.glance(&service, &copies, true, cx))
                    .child(self.actions(&service, cx)),
            )
            .children(self.changes(&service, cx))
            .children(self.conditions(&service, &copies, cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .gap(kit::points(32.))
                    .child(column(2., runs))
                    .child(column(1., reached)),
            )
            .children(technical)
            .into_any_element()
    }

    /// The service as read, or what to say while it is not.
    fn content(&self, cx: &Context<Self>) -> Loaded {
        let source = self.service.read(cx);
        if !source.signed_in(cx) {
            return Loaded::Not(screens::signed_out(source.session(), cx));
        }
        if let Some((service, copies)) = source.known(cx) {
            return Loaded::Service(Box::new(service), copies);
        }
        let live = source.service().clone();
        let reload = live.clone();
        let state = kit::live(
            "service-data",
            live.read(cx).state(),
            kit::LiveText {
                loading: list_words::SERVICE_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |_| div().into_any_element(),
            cx,
        );
        Loaded::Not(state.into_any_element())
    }
}

/// What there is to draw.
enum Loaded {
    Service(Box<ServiceResource>, Vec<Copy>),
    Not(AnyElement),
}

fn hsla(Rgb(color): Rgb) -> Hsla {
    gpui_kit::rgb(color).into()
}

/// Text that is also read out. Plain text is not.
pub(super) fn said(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    let text = text.into();
    div()
        .id(id)
        .role(Role::Label)
        .aria_value(text.clone())
        .child(text)
}

/// The text of a row: its main line, with what is said below it to come.
pub(super) fn row(main: String) -> Stateful<Div> {
    div()
        .id("text")
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(kit::points(4.))
        .child(said("main", main).truncate())
}

/// A row with its icon before the text and something small after it.
fn ended(
    id: ElementId,
    kind: Kind,
    text: impl IntoElement,
    end: impl IntoElement,
    cx: &App,
) -> AnyElement {
    headed(kind, text, end, cx)
        .id(id)
        .role(Role::ListItem)
        .into_any_element()
}

/// The same, for a row that has more below it.
fn headed(kind: Kind, text: impl IntoElement, end: impl IntoElement, cx: &App) -> Div {
    div()
        .flex()
        .items_center()
        .gap(kit::points(12.))
        .child(kit::symbol_tile(Symbol::Kind(kind), cx))
        .child(text)
        .child(end)
}

impl Render for ServicePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.showing_logs(cx) {
            return self.logs_frame(window, cx);
        }
        if let Some((_, usage, _)) = &self.usage {
            usage.update(cx, |live, cx| live.seen(cx));
            // Its observer does not run for a read that starts while this is
            // drawn, and what was read before may be hours old.
            if matches!(usage.read(cx).state(), LiveState::Loading) {
                self.used = None;
            }
        }
        let content = self.content(cx);
        let technical = match &content {
            Loaded::Service(service, _) => Some(self.technical(service, cx)),
            Loaded::Not(_) => None,
        };
        let technical = technical.map(|details| {
            let name = TECHNICAL.to_owned();
            kit::technical_in("technical", name, self.technical.clone(), details, cx)
                .into_any_element()
        });
        if self.beside.is_some() {
            self.beside(content, technical, kit::is_low(window, cx), cx)
        } else {
            self.screen(content, technical, cx)
        }
    }
}

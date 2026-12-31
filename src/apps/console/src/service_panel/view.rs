//! How the panel of a service is drawn.

use std::rc::Rc;

use canaveral_sdk::types::{PermanentState, ServiceResource, VolumeResource};
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, Hsla, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement, Render, Role, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    base::{A11yDisabledExt as _, ObservedElement},
    div,
    prelude::FluentBuilder as _,
};

use super::{
    ServicePanel, Tab,
    model::{
        facts::{self, NameUse},
        text as words,
    },
};
use crate::{
    api::{displayed, followers::Scope, live},
    kit::{self, Icon, Symbol, colors, detail_panel, hue, timeline::Line},
    model::{
        errors, format,
        live::LiveState,
        look::{Kind, Tone},
        route::Route,
        services::{self, Copy, CopyState, Rest},
        text::{
            TECHNICAL, TRY_AGAIN, new_service as form, permanent as shared, services as list_words,
            volume_use as volume_words, volumes as space_words,
        },
        usage::{self, Measure, Usage},
        volumes::grows,
    },
    screens,
};

type Act = fn(&mut ServicePanel, &mut Window, &mut Context<ServicePanel>);
pub(super) type Reload = fn(&mut ServicePanel, &mut Context<ServicePanel>);

impl ServicePanel {
    pub(super) fn edit_refusal(&self, service: &ServiceResource, cx: &App) -> Option<String> {
        self.managed_on_canvas(service)
            .or_else(|| self.change_unavailable.map(str::to_owned))
            .or_else(|| {
                (!self.may_change_now(cx)).then(|| errors::SERVICE_CHANGE_FOR_ADMINS.what.into())
            })
            .or_else(|| (service.state == PermanentState::Deleting).then(|| words::REMOVING.into()))
            .or_else(|| match self.service.read(cx).service().read(cx).state() {
                LiveState::Loaded(_) => None,
                LiveState::Failed(problem) => Some(problem.what.to_string()),
                _ => Some(words::CHANGE_LOADING.into()),
            })
    }

    pub(super) fn edit_action(
        &self,
        id: impl Into<ElementId>,
        label: &'static str,
        service: &ServiceResource,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &Context<Self>,
    ) -> AnyElement {
        let why = self.edit_refusal(service, cx);
        kit::action(
            id,
            label,
            why.as_ref().map(|why| words::disabled(label, why)),
            why.is_none(),
            cx.listener(move |this, _, window, cx| act(this, window, cx)),
        )
        .into_any_element()
    }

    /// A card above the panel surface.
    pub(super) fn surface(
        &self,
        id: impl Into<ElementId>,
        cx: &App,
    ) -> ObservedElement<Stateful<Div>> {
        detail_panel::inset_card(id, self.beside.is_some(), cx)
    }

    pub(super) fn listed(
        &self,
        id: &'static str,
        name: &'static str,
        rows: Vec<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        detail_panel::detail_card_list(id, name, rows, cx).into_any_element()
    }

    /// How the service does, in the words of its card and its block, with a
    /// square for each copy.
    pub(super) fn glance(
        &self,
        service: &ServiceResource,
        copies: &[Copy],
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
        kit::column("glance", kit::Gap::Small)
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(name.clone()))
            .child(kit::status("state", tone, state, cx).wraps())
            .children(more.map(|more| kit::quiet_line("more", more, cx)))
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
        let quiet = |id: usize, text: String| kit::quiet_line(("why", id), text, cx);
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
                        usage.update(cx, |live, cx| live.try_again(cx));
                    }
                };
                self.unread("use-unread", words::USE_UNREAD, reload, cx)
            });
            return kit::column("metrics-no-samples", kit::Gap::Small)
                .child(self.limits(service, cx))
                .children(messages)
                .children(unread)
                .into_any_element();
        }
        let old = failed.filter(|_| self.used.is_some());
        let needs = services::needs(&service.spec);
        let measures = [
            (Measure::Processor, needs.cpu_millicores, hue::processor(cx)),
            (Measure::Memory, needs.memory_bytes, hue::memory(cx)),
            (Measure::Received, 0, colors.ink),
            (Measure::Sent, 0, colors.quiet),
        ];
        let charts = measures.map(|metric| self.chart(used, None, metric, old.is_none(), cx));
        let copies = used.by_copy().map(|(replica, history)| {
            let measures = measures.into_iter();
            let charts = measures.map(|metric| {
                self.chart(used, Some((replica, history)), metric, old.is_none(), cx)
            });
            kit::column(("copy-metrics", replica as usize), kit::Gap::Related)
                .child(kit::card_title(list_words::error_of(&[replica])))
                .child(kit::chart_grid("copy-charts", charts))
        });
        kit::column("usage", kit::Gap::Sections)
            .role(Role::Group)
            .aria_label(words::USE)
            .child(kit::chart_grid("service-charts", charts))
            .children(old.map(|wording| quiet(0, words::no_newer(&wording.what))))
            .children(copies)
            .children(messages)
            .into_any_element()
    }

    fn chart(
        &self,
        used: &Usage,
        copy: Option<(u64, &usage::History)>,
        (measure, limit, color): (Measure, u64, Hsla),
        answers: bool,
        cx: &App,
    ) -> AnyElement {
        let title = words::measure(measure, copy.is_none() && used.copies() > 1);
        let last = match copy {
            Some((replica, history)) => history.last(measure).map(|(value, current)| usage::Last {
                replica,
                value,
                current,
            }),
            None => used.busiest(measure),
        };
        let value = match last {
            Some(last) => words::used(measure, last.value, limit),
            None if matches!(measure, Measure::Received | Measure::Sent) => {
                words::NOT_MEASURED.into()
            }
            None => words::limit(measure, limit),
        };
        let current = answers && last.is_some_and(|last| last.current);
        let close = current
            && limit > 0
            && last.is_some_and(|last| last.value as f64 >= limit as f64 * usage::CLOSE);
        let peak = match copy {
            Some((_, history)) => history.peak(measure),
            None => used.peak(measure),
        };
        // Something may use more than its limit for a moment.
        let top = peak.unwrap_or(0).max(limit).max(1) as f32;
        let lines = match copy {
            Some((replica, history)) => vec![(replica, history.runs(measure))],
            None => used.lines(measure),
        };
        let lines = lines.into_iter().map(|(replica, runs)| Line {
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
            Measure::Received => "received",
            Measure::Sent => "sent",
        };
        let limit = (limit > 0).then_some(limit as f32 / top);
        let color = if close { hue::full(cx) } else { color };
        let close = close.then(|| {
            kit::status("close", Tone::Warning, words::CLOSE_TO_LIMIT, cx).into_any_element()
        });
        let graph =
            kit::timeline::compact_timeline("chart", name, lines.collect(), limit, color, cx);
        kit::chart(
            id,
            title,
            value,
            graph,
            (
                kit::quiet_line("hour-ago", words::HOUR_AGO, cx),
                kit::quiet_line("axis-now", words::NOW, cx),
            ),
            close,
            cx,
        )
        .into_any_element()
    }

    /// What a copy may use at most.
    fn limits(&self, service: &ServiceResource, cx: &App) -> AnyElement {
        let needs = services::needs(&service.spec);
        let rows = vec![
            limit_row(
                "processor-limit",
                words::PROCESSOR,
                format::cpu(needs.cpu_millicores),
            ),
            limit_row(
                "memory-limit",
                words::MEMORY,
                format::exact_bytes(needs.memory_bytes),
            ),
        ];
        kit::setting_rows("limits", words::LIMITS, rows, cx)
            .in_panel()
            .into_any_element()
    }

    pub(super) fn copy_rows(
        &self,
        service: &ServiceResource,
        copies: &[Copy],
        cx: &App,
    ) -> AnyElement {
        let nodes = self.service.read(cx).nodes(cx);
        let rows = copies.iter().map(|copy| {
            let at = facts::place(copy);
            let name = list_words::copy_name(copy);
            let spoken = format!(
                "{}. {}",
                list_words::copy_main(copy),
                list_words::copy_detail(copy, nodes)
            );
            kit::line(copy.replica as usize, kit::Gap::Related)
                .role(Role::ListItem)
                .aria_label(spoken)
                .child(kit::card_title(name))
                .child(kit::quiet_line("machine", words::place(at, nodes), cx))
                .child(
                    kit::status(
                        "state",
                        list_words::copy_tone(&copy.state),
                        list_words::copy_state(&copy.state),
                        cx,
                    )
                    .wraps(),
                )
                .children(
                    words::restarts(copy.restarts)
                        .map(|text| kit::quiet_line("restarts", text, cx)),
                )
        });
        let empty = match (services::rest(service), copies.is_empty()) {
            (Some(Rest::Stopping), true) => Some(list_words::NO_COPY_REPORTED),
            (Some(Rest::Stopped(_)), true) => Some(list_words::NO_COPY),
            _ => None,
        };
        let problems = list_words::blocked(service, copies);
        kit::column("copy-rows", kit::Gap::Small)
            .role(Role::List)
            .aria_label(list_words::COPIES_LIST)
            .children(rows)
            .children(empty.map(|text| kit::quiet_line("no-copy", text, cx)))
            .children(
                (!problems.is_empty()).then(|| kit::paragraphs("copy-placement", problems, cx)),
            )
            .into_any_element()
    }

    /// What the copies that stopped wrote last.
    pub(super) fn last_error(&self, copies: &[Copy], cx: &App) -> Option<AnyElement> {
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
        let content = kit::live(
            "last-error-data",
            last_exit.read(cx).state(),
            kit::LiveText {
                loading: list_words::LAST_ERROR_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
            |_| {
                let notes = errors.iter().enumerate().map(|(index, (error, copies))| {
                    let wrote = matches!(error, services::LastError::Wrote(_));
                    let message = list_words::last_error(error);
                    detail_panel::detail_excerpt(
                        ("error", index).into(),
                        list_words::error_of(copies),
                        message,
                        wrote,
                        self.beside.is_some(),
                        (list_words::LAST_ERROR_SECTION, words::COPY_ERROR),
                        cx,
                    )
                });
                kit::column("last-errors", kit::Gap::Small)
                    .children(notes)
                    .into_any_element()
            },
            cx,
        );
        Some(
            kit::column("last-error", kit::Gap::Small)
                .child(kit::card_title(list_words::LAST_ERROR_SECTION))
                .child(content)
                .into_any_element(),
        )
    }

    /// Something that could not be read, with Try again.
    pub(super) fn unread(
        &self,
        id: &'static str,
        text: &'static str,
        reload: Reload,
        cx: &Context<Self>,
    ) -> AnyElement {
        kit::line(id, kit::Gap::Small)
            .justify_between()
            .child(kit::quiet_line("text", text, cx))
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
    fn address_rows(
        &self,
        service: &ServiceResource,
        copies: Option<&[Copy]>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let has_port = facts::has_port(service);
        let routes = self.routes.read(cx).state();
        let services = self.services.read(cx).state();
        let name = facts::name_use(service, services.items());
        let mut addresses = facts::addresses(service, routes.items().unwrap_or(&[]), name);
        let public = |address: &facts::Address| {
            matches!(
                address.reach,
                facts::Reach::Route(canaveral_sdk::types::PermanentRouteConfigAudience::Public)
            )
        };
        addresses.sort_by_key(|address| !public(address));
        let unread = |state: &'static str, text, live: Reload| self.unread(state, text, live, cx);
        let mut notes = Vec::new();
        if matches!(routes, LiveState::Failed(_)) {
            let reload: Reload = |this, cx| this.routes.update(cx, |live, cx| live.try_again(cx));
            notes.push(unread("routes-unread", words::ROUTES_UNREAD, reload));
        }
        if has_port && name == NameUse::Unknown && matches!(services, LiveState::Failed(_)) {
            let reload: Reload = |this, cx| this.services.update(cx, |live, cx| live.try_again(cx));
            notes.push(unread("name-unread", words::NAME_UNREAD, reload));
        }
        let quiet =
            |id: &'static str, text: &'static str| kit::quiet_line(id, text, cx).into_any_element();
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
        if let Some(copies) = copies {
            let machines = copies
                .iter()
                .filter_map(|copy| copy.node)
                .collect::<std::collections::BTreeSet<_>>();
            let summary = (!machines.is_empty()).then(|| {
                let noun = if machines.len() == 1 {
                    "machine"
                } else {
                    "machines"
                };
                format!(
                    "{} on {} {noun}",
                    list_words::count(copies.len()),
                    machines.len()
                )
            });
            let has_public = addresses.first().is_some_and(public);
            let rows = addresses.into_iter().enumerate().map(|(index, address)| {
                let closed = words::closed(address.open);
                detail_panel::detail_address(
                    ElementId::named_usize("address", index),
                    detail_panel::DetailAddress {
                        address: words::address(&address.shown),
                        copied: words::copied(&address.shown),
                        audience: words::audience(&address.reach),
                        closed,
                        quiet: closed.is_some() || !public(&address),
                    },
                    (index == 0 && has_public)
                        .then(|| summary.clone())
                        .flatten(),
                    cx,
                )
            });
            return kit::column("addresses", kit::Gap::None)
                .role(Role::List)
                .aria_label(words::ADDRESSES)
                .children(rows)
                .children(notes)
                .into_any_element();
        }
        let rows = (!addresses.is_empty()).then(|| {
            let rows = addresses.into_iter().enumerate().map(|(index, address)| {
                let shown = words::address(&address.shown);
                let reach = words::reach(&address.reach, address.open);
                row(shown)
                    .child(kit::quiet_line("reach", reach, cx))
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
        kit::column("setting-addresses", kit::Gap::Small)
            .children(rows)
            .children(notes)
            .into_any_element()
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
        let unavailable = self.edit_refusal(service, cx);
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
            let folder = folder
                .map(|folder| kit::spoken("folder", folder.clone(), kit::quiet_name(folder, cx)));
            let state = state.map(|(tone, state)| kit::status("state", tone, state, cx).wraps());
            let text = row(called.clone()).children(folder).children(state);
            let size = kit::quiet_line(
                "size",
                size.map(format::exact_bytes).unwrap_or_default(),
                cx,
            );
            let space = resource.and_then(|volume| screens::volume::space(volume, cx));
            let grow = resource.and_then(|one| self.grow(one, called.clone(), cx));
            let id = volume.id;
            let label = volume_words::named(volume_words::TAKE, &called);
            let name = Some(
                unavailable
                    .as_ref()
                    .map_or_else(|| label.clone(), |why| words::disabled(&label, why)),
            );
            let take = cx.listener(move |this, _, window, cx| {
                let taken = (id, shown.clone());
                this.service
                    .update(cx, |service, cx| service.take_volume(taken, window, cx));
            });
            let take = kit::action(
                "take",
                volume_words::TAKE,
                name,
                unavailable.is_none(),
                take,
            );
            let mut actions: Vec<_> = grow.into_iter().collect();
            actions.push(take.into_any_element());
            kit::column(("volume", index), kit::Gap::Small)
                .test_support()
                .role(Role::ListItem)
                .child(headed("volume-heading", Kind::Volume, text, size, cx))
                .children(space)
                .child(kit::row("actions", actions))
                .when_some(self.volume_focus.get(&id), |row, focus| {
                    row.track_focus(focus)
                })
                .a11y_disabled(false)
                .into_any_element()
        });
        let rows: Vec<_> = rows.collect();
        let rows = (!rows.is_empty()).then(|| self.listed("volume-rows", words::VOLUMES, rows, cx));
        let unread = matches!(state, Some(LiveState::Failed(_))).then(|| {
            let reload: Reload = |this, cx| {
                if let Some(volumes) = &this.volumes {
                    volumes.update(cx, |live, cx| live.try_again(cx));
                }
            };
            self.unread("volumes-unread", words::VOLUMES_UNREAD, reload, cx)
        });
        let content = kit::column("volume-settings", kit::Gap::Small)
            .children(rows)
            .children(unread)
            .children(adding);
        Some(content.into_any_element())
    }

    /// Whether members see it on their dashboard, for who chooses that, and
    /// whether one of them reported that it does not work.
    fn members(&self, cx: &App) -> (bool, Option<AnyElement>) {
        let tile = self.service.read(cx).tile().clone();
        let reported = tile.read(cx).is_reported(cx);
        let part = tile
            .read(cx)
            .is_offered(cx)
            .then(|| tile.into_any_element());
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
        let unavailable = self.change_unavailable.map(str::to_owned).or_else(|| {
            (!self.may_change_now(cx)).then(|| errors::SERVICE_CHANGE_FOR_ADMINS.what.into())
        });
        let id = ElementId::Name(format!("grow-{id}").into());
        let name = unavailable
            .as_ref()
            .map_or_else(|| label.clone(), |why| words::disabled(&label, why));
        let button = kit::action(
            id,
            space_words::GROW,
            Some(name),
            unavailable.is_none(),
            grow,
        );
        Some(button.into_any_element())
    }

    fn volume_warning(&self, service: &ServiceResource, cx: &Context<Self>) -> Option<AnyElement> {
        let read = self
            .volumes
            .as_ref()
            .and_then(|volumes| volumes.read(cx).state().items());
        let volumes = facts::volumes(service, read);
        let volume = facts::filling(&volumes)?;
        let id = volume.id;
        let action = kit::action(
            "view-volume",
            words::VIEW_VOLUME,
            Some(volume_words::named(
                words::VIEW_VOLUME,
                &words::volume(volume),
            )),
            true,
            cx.listener(move |this, _, window, cx| {
                this.activate(Tab::Settings, window, cx);
                this.change_setting(4, window, cx);
                if let Some(focus) = this.volume_focus.get(&id).cloned() {
                    window.defer(cx, move |window, cx| window.focus(&focus, cx));
                }
            }),
        );
        Some(
            kit::line("volume-alert", kit::Gap::Small)
                .justify_between()
                .child(
                    kit::status("volume-warning", Tone::Warning, words::VOLUME_WARNING, cx).wraps(),
                )
                .child(action)
                .into_any_element(),
        )
    }

    fn setting_change(
        &self,
        id: impl Into<ElementId>,
        name: &'static str,
        service: &ServiceResource,
        change: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &Context<Self>,
    ) -> AnyElement {
        let why = self.edit_refusal(service, cx);
        kit::button_of(
            id,
            words::CHANGE,
            kit::ButtonKind::Quiet,
            why.as_deref()
                .map_or(kit::ButtonState::Ready, kit::ButtonState::Off),
            cx.listener(move |this, _, window, cx| change(this, window, cx)),
        )
        .named(Some(name.into()))
        .quiet_text(cx)
        .into_any_element()
    }

    fn run_actions(&self, service: &ServiceResource, cx: &Context<Self>) -> AnyElement {
        let stop_or_start: Act = |this, window, cx| {
            this.service
                .update(cx, |service, cx| service.stop_or_start(window, cx))
        };
        let restart: Act = |this, window, cx| {
            this.service
                .update(cx, |service, cx| service.restart(window, cx))
        };
        let (label, restart_button) = if services::rest(service).is_some() {
            (list_words::START, None)
        } else {
            (
                list_words::STOP,
                Some(self.edit_action("restart", list_words::RESTART, service, restart, cx)),
            )
        };
        let start = self.edit_action("stop-or-start", label, service, stop_or_start, cx);
        kit::row(
            "run-actions",
            restart_button.into_iter().chain([start]).collect(),
        )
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
        let unavailable = self.edit_refusal(service, cx);
        let disabled = unavailable.is_some();
        let config = &service.spec.workload.config;
        let several = config.containers.len() > 1;
        let change = |what: String, now: String| {
            let mut name = format!("{what}. {now}");
            if let Some(why) = &unavailable {
                name = format!("{}. {why}", name.trim_end_matches('.'));
            }
            (name, detail_panel::detail_choice(what, now, disabled, cx))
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
            .child(size)
            .children(containers.collect::<Vec<_>>())
            .child(internet);
        Some(kit::wide_section("changes", words::CHANGES, choices, cx).into_any_element())
    }

    /// What only a few people need. [`kit::technical_in`] keeps it closed.
    fn technical(&self, service: &ServiceResource, cx: &Context<Self>) -> AnyElement {
        let edit: Act = |this, window, cx| {
            this.service
                .update(cx, |service, cx| service.edit_as_json(window, cx))
        };
        let manage: Act = |this, window, cx| {
            this.service
                .update(cx, |service, cx| service.manage(window, cx))
        };
        let actions = vec![
            self.edit_action("edit-json", shared::EDIT_JSON, service, edit, cx),
            self.edit_action("manage", shared::MANAGE, service, manage, cx),
        ];
        kit::column("technical-settings", kit::Gap::Group)
            .child(kit::fields(
                "service-fields",
                list_words::details(service),
                cx,
            ))
            .child(kit::row("technical-actions", actions))
            .into_any_element()
    }

    /// What the cluster says of the service that no other part does.
    pub(super) fn conditions(
        &self,
        service: &ServiceResource,
        copies: &[Copy],
        cx: &App,
    ) -> Option<AnyElement> {
        let text = list_words::other_conditions(service, copies)?;
        Some(kit::paragraphs("conditions", vec![text], cx).into_any_element())
    }

    /// The name, standing and controls share the panel's heading.
    pub(super) fn head(
        &self,
        known: Option<(&ServiceResource, &[Copy])>,
        low: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let compact = low;
        // The last confirmed name stays while the service is read again, and
        // the service's own screen always has a heading.
        let name = known
            .map(|(service, _)| service.spec.name.clone())
            .or_else(|| {
                self.service
                    .read(cx)
                    .service()
                    .read(cx)
                    .detail_name(cx)
                    .map(str::to_owned)
            })
            .or_else(|| self.beside.is_none().then(|| list_words::PANEL.to_owned()));
        let title = name.map(|name| (Kind::Service, SharedString::from(name)));
        let standing = known.map(|(service, copies)| {
            let (tone, state, _) = list_words::standing_with(service, copies.to_vec());
            if compact && self.tab == Tab::Logs {
                kit::announcement("service-standing", state).into_any_element()
            } else {
                kit::status("service-standing", tone, state, cx).into_any_element()
            }
        });
        let mut actions = Vec::new();
        if self.beside.is_some() {
            actions.push(
                kit::icon_button_sized(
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
                )
                .into_any_element(),
            );
        }
        actions.push(
            kit::icon_button_sized(
                "close",
                Icon::Close,
                words::CLOSE,
                true,
                &self.buttons[1],
                compact,
                cx.listener(|this, _, window, cx| this.close(window, cx)),
            )
            .into_any_element(),
        );
        detail_panel::detail_heading(
            if self.beside.is_some() {
                "name"
            } else {
                "screen-title"
            },
            title,
            standing,
            actions,
            compact,
            cx,
        )
        .into_any_element()
    }

    fn frame(
        &self,
        name: SharedString,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl ParentElement + IntoElement {
        detail_panel::detail_surface(
            self.beside.is_some() && !kit::is_narrow(window, cx),
            self.scrolls_with_page(kit::is_low(window, cx)),
            cx,
        )
        .id("service-panel")
        .test_support()
        .role(if self.beside.is_some() {
            Role::Complementary
        } else {
            Role::Group
        })
        .aria_label(name)
        .track_focus(&self.focus)
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            if event.keystroke.key == "escape" && this.beside.is_some() {
                cx.stop_propagation();
                this.close(window, cx);
            }
        }))
    }

    /// Whether the service's own screen scrolls as a whole. The logs and the
    /// settings keep their own scroll area, and so does every tab with room.
    fn scrolls_with_page(&self, low: bool) -> bool {
        low && self.beside.is_none() && !matches!(self.tab, Tab::Logs | Tab::Settings)
    }

    fn managed_deployment(&self, service: &ServiceResource) -> Option<AnyElement> {
        let why = self
            .managed_on_canvas(service)
            .or_else(|| list_words::managed(service).into_iter().next())?;
        let button = self.take_over.clone().map(|take_over| {
            let label = crate::project_canvas::text::TAKE_OVER;
            let refusal = (service.state == PermanentState::Deleting)
                .then_some(words::REMOVING)
                .or(self.change_unavailable);
            kit::action(
                "take-over",
                label,
                refusal.map(|why| words::disabled(label, why)),
                refusal.is_none(),
                move |_, window, cx| take_over(window, cx),
            )
        });
        Some(
            kit::column("managed-panel", kit::Gap::Small)
                .child(said("managed-deployment", why))
                .children(button)
                .into_any_element(),
        )
    }

    fn deployments(
        &self,
        service: &ServiceResource,
        copies: &[Copy],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_trouble = super::model::deployments::trouble(service, copies).is_some();
        let conditions = (!has_trouble)
            .then(|| self.conditions(service, copies, cx))
            .flatten();
        let (reported, members) = self.members(cx);
        let history = self.history(service, window, cx);
        let copies_section = kit::column("copies", kit::Gap::Small)
            .child(kit::card_title(words::COPIES))
            .child(self.copy_rows(service, copies, cx))
            .into_any_element();
        let lower = if copies
            .iter()
            .any(|copy| copy.stopped || copy.state != CopyState::Healthy)
        {
            [copies_section, history]
        } else {
            [history, copies_section]
        };
        let stopped = services::rest(service).and_then(words::since);
        kit::column("deployments-pane", kit::Gap::Small)
            .child(kit::announcement(
                "deployment-status",
                list_words::status_of(service, copies),
            ))
            .children(stopped.map(|text| kit::quiet_line("stopped-since", text, cx)))
            .children(self.volume_warning(service, cx))
            .children(conditions)
            .children(reported.then_some(members).flatten())
            .children(self.managed_deployment(service))
            .child(self.address_rows(service, Some(copies), cx))
            .child(self.active_version(service, copies, window, cx))
            .children(lower)
            .into_any_element()
    }

    fn change_setting(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.setting = index;
        let scroll = &self.settings_scroll;
        let low = kit::is_low(window, cx);
        let item = index + usize::from(low);
        scroll.scroll_to_top_of_item(item);
        let heading = self.settings[index].clone();
        window.defer(cx, move |window, cx| {
            window.focus(&heading, cx);
        });
        window.refresh();
        cx.notify();
    }

    fn settings(
        &self,
        service: &ServiceResource,
        copies: &[Copy],
        narrow: bool,
        low: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let config = &service.spec.workload.config;
        let images = config
            .containers
            .iter()
            .enumerate()
            .map(|(index, container)| {
                let label = if config.containers.len() > 1 {
                    container.name.as_str()
                } else {
                    ""
                };
                let image = words::deployment_names_for_image(&container.image);
                kit::SettingRow::new(("container-image", index), label, image)
            })
            .collect();
        let edit_image = self.setting_change(
            "edit-image",
            "Change image",
            service,
            |this, window, cx| {
                this.service
                    .update(cx, |service, cx| service.edit_as_json(window, cx));
            },
            cx,
        );
        let edit_size = self.setting_change(
            "change",
            "Change size",
            service,
            |this, window, cx| {
                this.changing = !this.changing;
                this.change_button = window.focused(cx);
                cx.notify();
            },
            cx,
        );
        let edit_health = |index| {
            self.setting_change(
                ("edit-health", index),
                words::EDIT_HEALTH,
                service,
                move |this, window, cx| {
                    this.service.update(cx, |service, cx| {
                        service.change_container(index, window, cx)
                    })
                },
                cx,
            )
        };
        let one_container = config.containers.len() == 1;
        let health = config
            .containers
            .iter()
            .enumerate()
            .map(|(index, container)| {
                let check = container.health_check.as_ref().and_then(Option::as_ref);
                let name = if config.containers.len() > 1 {
                    Some(container.name.clone())
                } else {
                    None
                };
                let check =
                    check.map_or_else(|| words::NO_HEALTH_CHECK.into(), words::health_check);
                kit::column(("container-health", index), kit::Gap::Small)
                    .children(name.map(|name| said("container", name)))
                    .child(said("health-check", check))
                    .children((!one_container).then(|| edit_health(index)))
            });

        let tech = kit::technical_in(
            "technical",
            TECHNICAL.to_owned(),
            self.technical.clone(),
            self.technical(service, cx),
            cx,
        );
        let remove = self.edit_action(
            "remove",
            list_words::REMOVE,
            service,
            |this, window, cx| {
                let thing = crate::project_canvas::map::Thing::Service(this.place.2);
                if !screens::change_dialog::open_canvas_removal(thing, window, cx) {
                    this.service
                        .update(cx, |service, cx| service.remove(window, cx));
                }
            },
            cx,
        );
        let sections: [AnyElement; super::SETTINGS] = [
            kit::column("image-settings", kit::Gap::Small)
                .child(kit::setting_rows("images", "Container images", images, cx).in_panel())
                .into_any_element(),
            self.address_rows(service, None, cx),
            kit::column("size-settings", kit::Gap::Small)
                .children(
                    self.managed_on_canvas(service)
                        .map(|why| kit::paragraphs("managed-reason", vec![why], cx)),
                )
                .children(self.changes(service, cx))
                .child(self.limits(service, cx))
                .into_any_element(),
            kit::column("health-settings", kit::Gap::Small)
                .children(health)
                .into_any_element(),
            kit::column("volume-section", kit::Gap::Small)
                .children(self.volumes(service, cx))
                .into_any_element(),
            div().children(self.members(cx).1).into_any_element(),
            tech.into_any_element(),
            kit::column("running-settings", kit::Gap::Small)
                .child(self.run_actions(service, cx))
                .child(self.glance(service, copies, cx))
                .into_any_element(),
            remove,
        ];
        let actions = [
            Some(edit_image),
            None,
            Some(edit_size),
            one_container.then(|| edit_health(0)),
            None,
            None,
            None,
            None,
            None,
        ];
        let weak = cx.weak_entity();
        let menu = kit::panel_navigation::index(
            words::SETTINGS_INDEX,
            words::SETTING_NAMES,
            self.setting,
            narrow || low,
            move |index, window, cx| {
                let _ = weak.update(cx, |this, cx| this.change_setting(index, window, cx));
            },
            cx,
        );
        let (inline, beside) = if low {
            (Some(menu), None)
        } else {
            (None, Some(menu))
        };
        let items = sections
            .into_iter()
            .zip(words::SETTING_NAMES)
            .zip(actions)
            .enumerate()
            .map(|(index, ((section, title), action))| {
                kit::panel_navigation::detail_setting(
                    index,
                    (index != 6).then_some(title),
                    &self.settings[index],
                    action,
                    section,
                )
                .into_any_element()
            });
        let panel = cx.weak_entity();
        let body =
            kit::panel_navigation::detail_settings_scroll(inline, items, &self.settings_scroll);
        let body = kit::indexed_scroll(body, &self.settings_scroll).on_scroll(move |window, cx| {
            let panel = panel.clone();
            window.defer(cx, move |_, cx| {
                let _ = panel.update(cx, |panel, cx| {
                    let scroll = &panel.settings_scroll;
                    let end = scroll.max_offset().y;
                    let current = if end > Default::default() && scroll.offset().y <= -end {
                        super::SETTINGS - 1
                    } else {
                        scroll.top_item().saturating_sub(usize::from(low))
                    };
                    if panel.setting != current {
                        panel.setting = current;
                        cx.notify();
                    }
                });
            });
        });
        kit::panel_navigation::detail_settings_layout(beside, body, narrow).into_any_element()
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
            move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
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

fn limit_row(id: &'static str, name: &'static str, value: String) -> kit::SettingRow {
    let spoken = format!("{name}: {value}");
    kit::SettingRow::new(id, name, value).spoken_label(spoken)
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
    kit::column("text", kit::Gap::None)
        .flex_1()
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
    headed(id, kind, text, end, cx)
        .test_support()
        .role(Role::ListItem)
        .into_any_element()
}

/// The same, for a row that has more below it.
fn headed(
    id: impl Into<ElementId>,
    kind: Kind,
    text: impl IntoElement,
    end: impl IntoElement,
    cx: &App,
) -> Stateful<Div> {
    kit::line(id, kit::Gap::Related)
        .child(kit::symbol_tile(Symbol::Kind(kind), cx))
        .child(text)
        .child(end)
}

impl Render for ServicePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (organisation, project, _) = self.place;
        displayed::surface(
            cx.entity_id(),
            Some(Scope::Project(organisation, project)),
            || self.render_panel(window, cx),
        )
    }
}

impl ServicePanel {
    fn render_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let narrow = kit::is_narrow(window, cx);
        let low = kit::is_low(window, cx);
        let outer_scroll = self.scrolls_with_page(low);
        if self.tab == Tab::Deployments {
            self.versions.update(cx, |versions, cx| versions.seen(cx));
        }
        if self.tab == Tab::Metrics {
            if let Some((_, usage, _)) = &self.usage {
                usage.update(cx, |live, cx| live.seen(cx));
                if usage.read(cx).state().is_loading() {
                    self.used = None;
                }
            }
        }
        if self.tab == Tab::Variables && self.databases.is_none() {
            let (org, project, _) = self.place;
            let db = live::databases(org, project, cx);
            let observing = cx.observe(&db, |_, _, cx| cx.notify());
            self.databases = Some((db, observing));
        }
        let content = self.content(cx);
        let Loaded::Service(service, copies) = content else {
            let Loaded::Not(state) = content else {
                unreachable!()
            };
            return self
                .frame(list_words::PANEL.into(), window, cx)
                .child(self.head(None, low, cx))
                .child(kit::scrolling(
                    "panel-body",
                    detail_panel::detail_content(state),
                ))
                .into_any_element();
        };
        if self.beside.is_none() && self.members.is_none() {
            let (org, project, _) = self.place;
            let members = live::project_members(org, project, cx);
            self._observing
                .push(cx.observe(&members, |_, _, cx| cx.notify()));
            self.members = Some(members);
        }
        if let Some(members) = &self.members {
            members.read(cx).displayed();
        }
        if self.tab == Tab::Logs && self.logs.is_none() {
            self.start_logs(window, cx);
        }
        if matches!(self.tab, Tab::Deployments | Tab::Settings) {
            let config = &service.spec.workload.config;
            self.volume_focus.retain(|id, _| {
                config
                    .containers
                    .iter()
                    .any(|container| container.volumes.iter().any(|volume| volume.id == *id))
            });
            for volume in config
                .containers
                .iter()
                .flat_map(|container| &container.volumes)
            {
                self.volume_focus
                    .entry(volume.id)
                    .or_insert_with(|| cx.focus_handle());
            }
        }
        let body = match self.tab {
            Tab::Deployments => self.deployments(&service, &copies, window, cx),
            Tab::Variables => self.variables(&service, cx),
            Tab::Metrics => self.usage(&service, cx),
            Tab::Logs => self.logs.as_ref().map_or_else(
                || said("no-log-reader", words::LOGS_UNAVAILABLE).into_any_element(),
                |(logs, _)| logs.clone().into_any_element(),
            ),
            Tab::Settings => self.settings(&service, &copies, narrow, low, cx),
        };
        let panel = cx.weak_entity();
        let tabs = kit::panel_navigation::tabs(
            words::TABS,
            words::TAB_NAMES,
            self.tab as usize,
            &self.tabs,
            if low {
                kit::TabSpace::Compact
            } else {
                kit::TabSpace::Standard
            },
            move |index, window, cx| {
                let _ = panel.update(cx, |this, cx| this.activate(Tab::ALL[index], window, cx));
            },
            cx,
        );
        let body =
            detail_panel::active_tab(words::TAB_NAMES[self.tab as usize]).child(match self.tab {
                Tab::Logs => detail_panel::detail_log(body, low).into_any_element(),
                Tab::Settings => body,
                Tab::Deployments if outer_scroll => {
                    detail_panel::detail_content(body).into_any_element()
                }
                Tab::Deployments => kit::scrolling(
                    ("panel-body", self.tab as usize),
                    detail_panel::detail_content(body),
                )
                .into_any_element(),
                _ if outer_scroll => detail_panel::detail_content(body).into_any_element(),
                _ => kit::scrolling(
                    ("panel-body", self.tab as usize),
                    detail_panel::detail_content(body),
                )
                .into_any_element(),
            });
        self.frame(service.spec.name.clone().into(), window, cx)
            .child(self.head(Some((&service, &copies)), low, cx))
            .child(tabs)
            .child(body)
            .into_any_element()
    }
}

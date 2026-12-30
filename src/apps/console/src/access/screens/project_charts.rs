//! The same hour of use for each service in one project.

use std::{cmp::Reverse, collections::BTreeMap};

use canaveral_sdk::types::{Id, ServiceResource};
use gpui_kit::{
    base::ElementExt as _, div, prelude::FluentBuilder as _, AnyElement, App, Context, ElementId,
    Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, Window,
};

use crate::{
    api::{live, Live, Session},
    kit::{self, hue, timeline::Line, Symbol},
    model::{
        live::LiveState,
        look::{Kind, Tone},
        services,
        text::{projects as words, services as service_words},
        usage::{Measure, Usage},
    },
    service_panel::model::text as chart_words,
};

use super::project_services::ProjectServices;

type Project = (Id, Id);

pub struct ProjectCharts {
    project: Project,
    session: Entity<Session>,
    services: Entity<Live<Vec<ServiceResource>>>,
    last_services: ProjectServices,
    reads: BTreeMap<Id, Read>,
    _observing: [Subscription; 2],
}

struct Read {
    usage: Entity<Live<Usage>>,
    last: Option<Usage>,
    _observing: Subscription,
}

impl ProjectCharts {
    pub fn new(project: Project, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let services = live::service_resources(project.0, project.1, cx);
        let mut last_services = ProjectServices::default();
        last_services.update(services.read(cx), session.read(cx), cx);
        Self {
            _observing: [
                cx.observe(&session, |this, _, cx| {
                    if this.last_services.list(this.session.read(cx)).is_none() {
                        this.reads.clear();
                    }
                    this.last_services
                        .update(this.services.read(cx), this.session.read(cx), cx);
                    cx.notify();
                }),
                cx.observe(&services, |this, entity, cx| {
                    this.last_services
                        .update(entity.read(cx), this.session.read(cx), cx);
                    cx.notify();
                }),
            ],
            project,
            session,
            services,
            last_services,
            reads: BTreeMap::new(),
        }
    }

    fn seen(&mut self, id: Id, cx: &mut Context<Self>) {
        if self.session.read(cx).confirmed_sign_in().is_none()
            || !self
                .last_services
                .list(self.session.read(cx))
                .is_some_and(|items| items.iter().any(|service| service.id == id))
        {
            return;
        }
        let read = self.reads.entry(id).or_insert_with(|| {
            let (organisation, project) = self.project;
            let usage = live::service_usage(organisation, project, id, cx);
            let last = usage.read(cx).state().loaded().cloned();
            let subscription = cx.observe(&usage, move |this, entity, cx| {
                let Some(read) = this.reads.get_mut(&id) else {
                    return;
                };
                let live = entity.read(cx);
                if live.refused() || !live.for_current_session(cx) {
                    read.last = None;
                } else if let Some(usage) = live.state().loaded() {
                    read.last = Some(usage.clone());
                }
                cx.notify();
            });
            cx.notify();
            Read {
                usage,
                last,
                _observing: subscription,
            }
        });
        read.usage.update(cx, |usage, cx| usage.seen(cx));
    }

    fn rows(&mut self, services: &[ServiceResource], cx: &mut Context<Self>) -> AnyElement {
        self.reads
            .retain(|id, _| services.iter().any(|service| service.id == *id));
        let usage = |read: &Read| read.last.as_ref().map(Usage::as_of);
        let end = self.reads.values().filter_map(usage).max().unwrap_or(0);
        let mut services: Vec<_> = services
            .iter()
            .map(|service| {
                let copies = services::copies(service);
                let tone = if services::rest(service).is_some() {
                    Tone::Idle
                } else {
                    copies
                        .iter()
                        .map(|copy| service_words::copy_tone(&copy.state))
                        .max()
                        .unwrap_or(Tone::Idle)
                };
                (service, tone, service_words::status_of(service, &copies))
            })
            .collect();
        services.sort_by_key(|(service, tone, _)| (Reverse(*tone), &service.spec.name, service.id));
        let owner = cx.weak_entity();
        let rows = services.into_iter().map(|(service, tone, state)| {
            let id = service.id;
            let owner = owner.clone();
            div()
                .relative()
                .child(self.row(service, tone, state, self.reads.get(&id), end, cx))
                .on_prepaint(move |bounds, window, cx| {
                    let visible = bounds.intersect(&window.content_mask().bounds);
                    if visible.size.width > gpui_kit::px(0.)
                        && visible.size.height > gpui_kit::px(0.)
                    {
                        window.defer(cx, move |_, cx| {
                            let _ = owner.update(cx, |view, cx| view.seen(id, cx));
                        });
                    }
                })
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .children(rows)
            .into_any_element()
    }

    fn row(
        &self,
        service: &ServiceResource,
        tone: Tone,
        state: String,
        read: Option<&Read>,
        end: u64,
        cx: &App,
    ) -> AnyElement {
        let old = read.and_then(|read| {
            let live = read.usage.read(cx);
            matches!(live.state(), LiveState::Failed(_))
                .then(|| {
                    read.last
                        .as_ref()
                        .filter(|_| !live.refused() && live.for_current_session(cx))
                })
                .flatten()
        });
        let content = |usage: &Usage| {
            let needs = services::needs(&service.spec);
            let measures = [
                (Measure::Processor, needs.cpu_millicores),
                (Measure::Memory, needs.memory_bytes),
                (Measure::Received, 0),
                (Measure::Sent, 0),
            ];
            div()
                .flex()
                .flex_wrap()
                .gap_4()
                .children(
                    measures
                        .into_iter()
                        .map(|(measure, limit)| chart(usage, measure, limit, end, cx)),
                )
                .into_any_element()
        };
        let details = read.map_or_else(
            || kit::quiet_line("unread-metrics", words::USE_LOADING, cx).into_any_element(),
            |read| {
                let reload = read.usage.clone();
                kit::live(
                    "project-usage",
                    read.usage.read(cx).state(),
                    kit::LiveText {
                        loading: words::USE_LOADING,
                        empty: vec![words::NO_MEASUREMENTS.into()],
                    },
                    move |_, _, cx| reload.update(cx, |usage, cx| usage.reload(cx)),
                    |usage| {
                        if usage.is_known() {
                            div().into_any_element()
                        } else {
                            kit::quiet_line("empty-metrics", words::NO_MEASUREMENTS, cx)
                                .into_any_element()
                        }
                    },
                    cx,
                )
                .into_any_element()
            },
        );
        let data = read
            .and_then(|read| read.usage.read(cx).state().loaded())
            .or(old)
            .filter(|usage| usage.is_known());
        let blank = Usage::default();
        // The layout of every measure is present before any data is read.
        let plots = div().relative().child(
            div()
                .when(data.is_none(), |grid| grid.invisible())
                .child(content(data.unwrap_or(&blank))),
        );
        let details = if let Some(old) = old.filter(|usage| usage.is_known()) {
            let last = crate::model::format::moment(old.as_of());
            plots
                .child(kit::quiet_line(
                    "last-measurements",
                    chart_words::no_newer(&last),
                    cx,
                ))
                .child(details)
        } else {
            plots.children(
                data.is_none()
                    .then(|| div().absolute().top_0().left_0().right_0().child(details)),
            )
        };
        let name = &service.spec.name;
        kit::card(
            ElementId::Name(format!("charts-{}", service.id).into()),
            format!("{name}, {state}"),
            None,
            vec![
                kit::chart_head(
                    Symbol::Kind(Kind::Service),
                    name.clone(),
                    kit::status("health", tone, state, cx).wraps(),
                    cx,
                )
                .into_any_element(),
                details.into_any_element(),
            ],
        )
        .into_any_element()
    }
}

fn chart(usage: &Usage, measure: Measure, limit: u64, end: u64, cx: &App) -> AnyElement {
    let title = chart_words::measure(measure, usage.copies() > 1);
    let last = usage.busiest(measure);
    let peak = usage.peak(measure);
    let value = last.map_or_else(
        || match measure {
            Measure::Received | Measure::Sent => chart_words::NOT_MEASURED.into(),
            _ => chart_words::limit(measure, limit),
        },
        |last| chart_words::used(measure, last.value, limit),
    );
    let name = chart_words::chart(
        &title,
        &value,
        peak.map(|peak| chart_words::used(measure, peak, limit)),
        last.map(|last| last.current),
    );
    let top = peak.unwrap_or(0).max(limit).max(1) as f32;
    let lines = usage
        .lines_at(measure, end)
        .into_iter()
        .map(|(replica, runs)| Line {
            parts: runs
                .into_iter()
                .map(|run| {
                    run.into_iter()
                        .map(|(at, value)| (at, value as f32 / top))
                        .collect()
                })
                .collect(),
            first: last.is_none_or(|last| last.replica == replica),
        });
    let (id, colour) = match measure {
        Measure::Processor => ("processor", hue::processor(cx)),
        Measure::Memory => ("memory", hue::memory(cx)),
        Measure::Received => ("received", kit::colors(cx).ink),
        Measure::Sent => ("sent", kit::colors(cx).quiet),
    };
    div()
        .id(id)
        .flex_1()
        .flex_basis(kit::points(160.))
        .min_w_0()
        .flex()
        .flex_col()
        .gap_2()
        .child(kit::quiet(title, cx))
        .child(div().min_w_0().truncate().child(value))
        .child(kit::timeline::timeline(
            "chart",
            name,
            lines.collect(),
            (limit > 0).then_some(limit as f32 / top),
            colour,
            cx,
        ))
        .child(
            div()
                .flex()
                .justify_between()
                .gap_2()
                .child(kit::quiet_line("hour-ago", chart_words::HOUR_AGO, cx))
                .child(kit::quiet_line("axis-now", chart_words::NOW, cx)),
        )
        .into_any_element()
}

impl Render for ProjectCharts {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            self.reads.clear();
            return super::signed_out(&self.session, cx);
        }
        let services = self.services.clone();
        let state = services.read(cx).state();
        let list = self
            .last_services
            .list(self.session.read(cx))
            .filter(|list| !list.is_empty() && !services.read(cx).refused())
            .map(<[ServiceResource]>::to_vec);
        let failed = matches!(state, LiveState::Failed(_));
        let reading = kit::live(
            "project-charts",
            state,
            kit::LiveText {
                loading: words::SERVICE_LOADING,
                empty: vec![words::SERVICE_EMPTY.into()],
            },
            {
                let services = services.clone();
                move |_, _, cx| services.update(cx, |live, cx| live.reload(cx))
            },
            |_| div().into_any_element(),
            cx,
        )
        .into_any_element();
        if let Some(list) = list {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .children(failed.then_some(reading))
                .child(self.rows(&list, cx))
                .into_any_element()
        } else {
            self.reads.clear();
            reading
        }
    }
}

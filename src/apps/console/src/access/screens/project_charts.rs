//! The same hour of use for each service in one project.

use std::collections::BTreeMap;

use canaveral_sdk::types::{Id, ServiceResource};
use gpui_kit::{
    div, AnyElement, App, Context, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window,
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

type Project = (Id, Id);

pub struct ProjectCharts {
    project: Project,
    session: Entity<Session>,
    services: Entity<Live<Vec<ServiceResource>>>,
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
        Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&services, |_, _, cx| cx.notify()),
            ],
            project,
            session,
            services,
            reads: BTreeMap::new(),
        }
    }

    fn follow(&mut self, services: &[ServiceResource], cx: &mut Context<Self>) {
        self.reads
            .retain(|id, _| services.iter().any(|service| service.id == *id));
        for service in services {
            let read = self.reads.entry(service.id).or_insert_with(|| {
                let (organisation, project) = self.project;
                let id = service.id;
                let usage = live::service_usage(organisation, project, id, cx);
                let observing = cx.observe(&usage, move |this, live, cx| {
                    if let Some(read) = this.reads.get_mut(&id) {
                        let live = live.read(cx);
                        if live.refused() || !live.for_current_session(cx) {
                            read.last = None;
                        } else if let Some(usage) = live.state().loaded() {
                            read.last = Some(usage.clone());
                        }
                    }
                    cx.notify();
                });
                Read {
                    usage,
                    last: None,
                    _observing: observing,
                }
            });
            read.usage.update(cx, |usage, cx| usage.seen(cx));
        }
    }

    fn rows(&mut self, services: &[ServiceResource], cx: &mut Context<Self>) -> AnyElement {
        self.follow(services, cx);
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
                        .min_by_key(|tone| severity(*tone))
                        .unwrap_or(Tone::Idle)
                };
                (service, tone, service_words::status_of(service, &copies))
            })
            .collect();
        services
            .sort_by_key(|(service, tone, _)| (severity(*tone), &service.spec.name, service.id));
        let rows = services.into_iter().map(|(service, tone, state)| {
            self.row(service, tone, state, &self.reads[&service.id], end, cx)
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
        read: &Read,
        end: u64,
        cx: &App,
    ) -> AnyElement {
        let live = read.usage.read(cx);
        let old = read
            .last
            .as_ref()
            .filter(|_| !live.refused() && live.for_current_session(cx));
        let content = |usage: &Usage| {
            if !usage.is_known() {
                return kit::quiet_line("empty-metrics", words::NO_MEASUREMENTS, cx)
                    .into_any_element();
            }
            let needs = services::needs(&service.spec);
            let measures = [
                (Measure::Processor, needs.cpu_millicores),
                (Measure::Memory, needs.memory_bytes),
            ]
            .into_iter()
            .chain(
                [Measure::Received, Measure::Sent]
                    .into_iter()
                    .filter(|&measure| usage.peak(measure).is_some())
                    .map(|measure| (measure, 0)),
            );
            div()
                .flex()
                .flex_wrap()
                .gap_4()
                .children(measures.map(|(measure, limit)| chart(usage, measure, limit, end, cx)))
                .into_any_element()
        };
        let reload = read.usage.clone();
        let failure = matches!(live.state(), LiveState::Failed(_));
        let details = kit::live(
            "project-usage",
            live.state(),
            kit::LiveText {
                loading: words::USE_LOADING,
                empty: vec![words::NO_MEASUREMENTS.into()],
            },
            move |_, _, cx| reload.update(cx, |usage, cx| usage.reload(cx)),
            content,
            cx,
        );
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
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(old.filter(|_| failure).map(|usage| {
                        div()
                            .child(kit::quiet(
                                chart_words::no_newer(&crate::model::format::moment(usage.as_of())),
                                cx,
                            ))
                            .child(content(usage))
                    }))
                    .into_any_element(),
            ],
        )
        .into_any_element()
    }
}

fn severity(tone: Tone) -> u8 {
    match tone {
        Tone::Danger => 0,
        Tone::Warning => 1,
        Tone::Busy => 2,
        Tone::Idle => 3,
        Tone::Active => 4,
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
        .child(
            div()
                .flex()
                .flex_wrap()
                .justify_between()
                .gap_2()
                .child(kit::quiet(title, cx))
                .child(value),
        )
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
        let state = services.read(cx).state().clone();
        let rows = state.loaded().map(|services| self.rows(services, cx));
        kit::live(
            "project-charts",
            &state,
            kit::LiveText {
                loading: words::SERVICE_LOADING,
                empty: vec![words::SERVICE_EMPTY.into()],
            },
            move |_, _, cx| services.update(cx, |live, cx| live.reload(cx)),
            |_| rows.expect("a row for each service"),
            cx,
        )
        .into_any_element()
    }
}

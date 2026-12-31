//! The same hour of use for each service in one project.

use std::{cmp::Reverse, collections::BTreeMap};

use canaveral_sdk::types::{Id, ServiceResource};
use gpui_kit::{
    AnyElement, App, Context, ElementId, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Window, base::ElementExt as _, div,
};

use crate::{
    api::{Live, Session, live},
    kit::{self, Description, Gap, hue, timeline::Line},
    model::{
        live::LiveState,
        look::Tone,
        services,
        text::projects as words,
        usage::{Measure, Usage},
    },
    service_panel::model::text as chart_words,
};

use super::project_services::ProjectServices;

type Project = (Id, Id);

pub(super) struct ProjectCharts {
    project: Project,
    session: Entity<Session>,
    services: Entity<Live<Vec<ServiceResource>>>,
    last_services: ProjectServices,
    reads: BTreeMap<Id, Read>,
    _observing: [Subscription; 2],
}

struct Read {
    generation: u64,
    usage: Entity<Live<Usage>>,
    last: Option<Usage>,
    _observing: Subscription,
}

impl ProjectCharts {
    pub(super) fn new(project: Project, cx: &mut Context<Self>) -> Self {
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

    fn seen(&mut self, id: Id, generation: u64, cx: &mut Context<Self>) {
        if self.session.read(cx).confirmed_sign_in().is_none()
            || !self
                .last_services
                .list(self.session.read(cx))
                .is_some_and(|items| {
                    items
                        .iter()
                        .any(|service| service.id == id && service.generation == generation)
                })
        {
            return;
        }
        let read = self.reads.entry(id).or_insert_with(|| {
            let (organisation, project) = self.project;
            let usage = live::service_usage(organisation, project, id, generation, cx);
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
                generation,
                usage,
                last,
                _observing: subscription,
            }
        });
        read.usage.update(cx, |usage, cx| usage.seen(cx));
    }

    fn rows(&mut self, services: &[ServiceResource], cx: &mut Context<Self>) -> AnyElement {
        self.reads.retain(|id, read| {
            services
                .iter()
                .any(|service| service.id == *id && service.generation == read.generation)
        });
        let usage = |read: &Read| read.last.as_ref().map(Usage::as_of);
        let end = self.reads.values().filter_map(usage).max().unwrap_or(0);
        let mut services: Vec<_> = services
            .iter()
            .map(|service| (service, Description::service(service)))
            .collect();
        services.sort_by_key(|(service, description)| {
            let tone = description
                .state
                .as_ref()
                .map_or(Tone::Idle, |(tone, _)| *tone);
            (Reverse(tone), &service.spec.name, service.id)
        });
        let owner = cx.weak_entity();
        let rows = services.into_iter().map(|(service, description)| {
            let (id, generation) = (service.id, service.generation);
            let owner = owner.clone();
            let usage = self.reads.get(&id).map(|read| read.usage.clone());
            div()
                .relative()
                .child(self.row(service, description, self.reads.get(&id), end, cx))
                .on_prepaint(move |bounds, window, cx| {
                    let visible = bounds.intersect(&window.content_mask().bounds);
                    if visible.size.width > gpui_kit::Pixels::default()
                        && visible.size.height > gpui_kit::Pixels::default()
                    {
                        if let Some(usage) = &usage {
                            usage.read(cx).displayed();
                        }
                        window.defer(cx, move |_, cx| {
                            let _ = owner.update(cx, |view, cx| view.seen(id, generation, cx));
                        });
                    }
                })
        });
        kit::column("chart-rows", Gap::Related)
            .children(rows)
            .into_any_element()
    }

    fn row(
        &self,
        service: &ServiceResource,
        description: Description,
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
            kit::chart_grid(
                "service-measures",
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
                    move |_, _, cx| reload.update(cx, |usage, cx| usage.try_again(cx)),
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
        let details = match (data, old) {
            (Some(usage), Some(old)) => {
                let last = crate::model::format::moment(old.as_of());
                kit::column("last-charts", Gap::Small)
                    .child(kit::quiet_line(
                        "last-measurements",
                        chart_words::no_newer(&last),
                        cx,
                    ))
                    .child(details)
                    .child(content(usage))
                    .into_any_element()
            }
            (Some(usage), None) => content(usage),
            (None, _) => kit::waiting_for_chart(4, details).into_any_element(),
        };
        kit::card(
            ElementId::Name(format!("charts-{}", service.id).into()),
            description.spoken(),
            None,
            vec![
                description.head("service-state", cx).into_any_element(),
                details,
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
    kit::chart(
        id,
        title,
        value,
        kit::timeline::timeline(
            "chart",
            name,
            lines.collect(),
            (limit > 0).then_some(limit as f32 / top),
            colour,
            cx,
        ),
        (
            kit::quiet_line("hour-ago", chart_words::HOUR_AGO, cx),
            kit::quiet_line("axis-now", chart_words::NOW, cx),
        ),
        None,
        cx,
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
                move |_, _, cx| services.update(cx, |live, cx| live.try_again(cx))
            },
            |_| div().into_any_element(),
            cx,
        )
        .into_any_element();
        if let Some(list) = list {
            kit::column("charts-content", Gap::Related)
                .children(failed.then_some(reading))
                .child(self.rows(&list, cx))
                .into_any_element()
        } else {
            self.reads.clear();
            reading
        }
    }
}

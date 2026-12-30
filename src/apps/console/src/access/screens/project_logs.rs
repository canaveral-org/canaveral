//! A chronological stream of the lines that the selected services wrote.

use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::Arc,
};

use canaveral_sdk::types::{Id, ServiceResource};
use gpui_kit::{
    div, px, AnyElement, App, AppContext as _, Context, ElementId, Entity, FocusHandle, FollowMode,
    IntoElement, ListAlignment, ListState, ParentElement as _, Render, Styled as _, Subscription,
    Window,
};

use crate::{
    api::{
        live,
        service_logs::{LogReader, ReadState},
        Live, Session,
    },
    kit::{
        self, log_view,
        search::{SearchField, SearchKey},
    },
    model::{format, live::LiveState, text::projects as words},
    service_panel::model::logs::{Entry, Filter, Key, Row},
};

const MAX_READERS: usize = 8;
type LineKey = (Id, Key);

type Project = (Id, Id);

pub struct ProjectLogs {
    project: Project,
    session: Entity<Session>,
    services: Entity<Live<Vec<ServiceResource>>>,
    chosen: BTreeSet<Id>,
    filter: Option<Id>,
    search: SearchField,
    list: ListState,
    focus: FocusHandle,
    keys: Vec<LineKey>,
    zone: jiff::tz::TimeZone,
    readers: BTreeMap<Id, Reader>,
    _observing: [Subscription; 2],
}

struct Reader {
    reader: Entity<LogReader>,
    _observing: Subscription,
}

impl ProjectLogs {
    pub fn new(project: Project, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let services = live::service_resources(project.0, project.1, cx);
        let search = SearchField::new(
            words::LOG_SEARCH,
            words::LOG_SEARCH,
            |this: &mut Self, cx| {
                this.list.set_follow_mode(FollowMode::Tail);
                cx.notify();
            },
            window,
            cx,
        );
        let list = ListState::new(0, ListAlignment::Top, px(280.));
        list.set_follow_mode(FollowMode::Tail);
        let owner = cx.weak_entity();
        list.set_scroll_handler(move |_, _, cx| {
            let _ = owner.update(cx, |_, cx| cx.notify());
        });
        Self {
            _observing: [
                cx.observe(&session, |this, _, cx| {
                    this.readers
                        .retain(|_, reader| reader.reader.read(cx).authorized(cx));
                    if this.session.read(cx).confirmed_sign_in().is_none() {
                        this.chosen.clear();
                        this.filter = None;
                    }
                    cx.notify();
                }),
                cx.observe(&services, |_, _, cx| cx.notify()),
            ],
            project,
            session,
            services,
            search,
            chosen: BTreeSet::new(),
            filter: None,
            list,
            focus: cx.focus_handle().tab_stop(true),
            keys: Vec::new(),
            zone: jiff::tz::TimeZone::system(),
            readers: BTreeMap::new(),
        }
    }

    fn follow(&mut self, services: &[ServiceResource], cx: &mut Context<Self>) {
        let ids: BTreeSet<_> = services.iter().map(|service| service.id).collect();
        self.chosen.retain(|id| ids.contains(id));
        let wanted = if ids.len() <= MAX_READERS {
            &ids
        } else {
            &self.chosen
        };
        self.readers.retain(|id, _| wanted.contains(id));
        if self.filter.is_some_and(|id| !wanted.contains(&id)) {
            self.filter = None;
            self.list.set_follow_mode(FollowMode::Tail);
        }
        if self.session.read(cx).confirmed_sign_in().is_none() {
            return;
        }
        for &id in wanted {
            let reader = self.readers.entry(id).or_insert_with(|| {
                let (organisation, project) = self.project;
                let reader = cx.new(|cx| LogReader::new((organisation, project, id), cx));
                let observing = cx.observe(&reader, |_, _, cx| cx.notify());
                Reader {
                    reader,
                    _observing: observing,
                }
            });
            reader.reader.update(cx, |reader, cx| reader.seen(cx));
        }
    }

    fn choices(
        &self,
        services: &[ServiceResource],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let choices = services
            .iter()
            .map(|service| {
                let id = service.id;
                let checked = self.chosen.contains(&id);
                let can_add = self.chosen.len() < MAX_READERS;
                let unavailable = (!checked && !can_add).then_some(words::SERVICE_CAP_REACHED);
                kit::choice_check(
                    ElementId::Name(format!("read-logs-{id}").into()),
                    service.spec.name.clone(),
                    checked,
                    unavailable,
                    cx.listener(move |this, _, _, cx| {
                        if !this.chosen.remove(&id) && this.chosen.len() < MAX_READERS {
                            this.chosen.insert(id);
                        }
                        this.list.set_follow_mode(FollowMode::Tail);
                        cx.notify();
                    }),
                    cx,
                )
            })
            .collect::<Vec<_>>();
        let content = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(kit::quiet_line("stream-limit", words::SERVICE_CAP, cx))
            .child(div().flex().flex_wrap().gap_3().children(choices));
        kit::disclosure(
            "choose-project-log-services",
            words::SERVICE_PICK,
            content,
            window,
            cx,
        )
        .into_any_element()
    }

    fn stream(
        &mut self,
        services: &[ServiceResource],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.follow(services, cx);
        let choices = (services.len() > MAX_READERS).then(|| self.choices(services, window, cx));
        let mut services: Vec<_> = services
            .iter()
            .filter(|service| self.readers.contains_key(&service.id))
            .collect();
        services.sort_by(|a, b| a.spec.name.cmp(&b.spec.name).then(a.id.cmp(&b.id)));
        if services.is_empty() {
            return div()
                .flex()
                .flex_col()
                .gap_4()
                .children(choices)
                .child(kit::quiet_line("no-streams", words::NO_SERVICES_CHOSEN, cx))
                .into_any_element();
        }
        let wanted = services
            .iter()
            .filter(|service| self.filter.is_none_or(|id| id == service.id));
        let names: Vec<_> = wanted
            .clone()
            .map(|service| service.spec.name.clone())
            .collect();
        let search = self.search.value(cx);
        let query = search.trim().to_lowercase();
        let mut matches = Filter::default();
        matches.search(&search);
        let mut log = Vec::new();
        let mut states = Vec::new();
        let mut loading = false;
        let mut answered = false;
        for service in wanted {
            let reader = self.readers[&service.id].reader.read(cx);
            if !reader.authorized(cx) {
                continue;
            }
            let name = &service.spec.name;
            let state = match reader.state {
                ReadState::Loading => {
                    loading = true;
                    None
                }
                ReadState::Current => {
                    answered = true;
                    None
                }
                ReadState::Behind(at) => Some(words::logs_delayed(at)),
                ReadState::Refused => Some(words::LOGS_REFUSED.into()),
                ReadState::Missing => Some(words::LOGS_MISSING.into()),
            };
            states.extend(state.map(|state| words::log_line(name, &state)));
            let name_matches = !query.is_empty() && name.to_lowercase().contains(&query);
            log.extend(reader.history.rows.iter().filter_map(|(&key, row)| {
                let Entry::Line(line) = &row.entry else {
                    return None;
                };
                (query.is_empty() || name_matches || line.text.to_lowercase().contains(&query))
                    .then(|| LogLine {
                        key,
                        service: service.id,
                        name: name.clone().into(),
                        row: row.clone(),
                    })
            }));
        }
        log.sort_unstable_by_key(|line| (line.key.0, line.service, line.key.1, line.key.2));
        self.sync_lines(&log);
        let zone = self.zone.clone();
        let log: Rc<[_]> = log.into();
        let compact = kit::is_low(window, cx);
        self.search.set_compact(compact);
        let search = self.search.render(
            |this, key, window, cx| {
                if key == SearchKey::Close && this.search.has_text(cx) {
                    this.search.clear(window, cx);
                } else {
                    cx.propagate();
                }
            },
            cx,
        );
        let filtered = log.clone();
        let copy = kit::action_sized(
            "copy-project-logs",
            if compact {
                crate::model::text::COPY_LOGS_COMPACT
            } else {
                words::COPY_LOGS
            },
            Some(words::COPY_LOGS.into()),
            !log.is_empty(),
            compact,
            move |_, _, cx| {
                let text = filtered
                    .iter()
                    .map(LogLine::text)
                    .collect::<Vec<_>>()
                    .join("\n");
                kit::copy(&text, cx);
                kit::announce(words::LOGS_COPIED, cx);
            },
        );
        let empty = log.is_empty().then(|| {
            if loading {
                return kit::quiet_line("reading-logs", words::LOGS_LOADING, cx).into_any_element();
            }
            if !answered && states.is_empty() {
                return div().into_any_element();
            }
            if answered && !query.is_empty() {
                return div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_3()
                    .child(kit::quiet_line(
                        "no-matching-lines",
                        words::no_logs_match(&self.search.value(cx)),
                        cx,
                    ))
                    .child(kit::button(
                        "clear-project-log-search",
                        words::CLEAR_FILTER,
                        cx.listener(|this, _, window, cx| {
                            this.search.clear(window, cx);
                            this.search.focus(window, cx);
                        }),
                    ))
                    .into_any_element();
            }
            div()
                .children(
                    answered.then(|| kit::quiet_line("empty-log-lines", words::LOGS_EMPTY, cx)),
                )
                .into_any_element()
        });
        log_view::frame(compact)
            .children(choices)
            .child(kit::quiet_line(
                "shown-services",
                words::reading_services(&names),
                cx,
            ))
            .child(log_view::toolbar(
                compact,
                search,
                [
                    copy.into_any_element(),
                    log_view::follow(&self.list, compact).into_any_element(),
                ],
                [self.service_filter(&services, compact, cx)],
            ))
            .children(
                states
                    .into_iter()
                    .enumerate()
                    .map(|(index, state)| kit::quiet_line(index, state, cx)),
            )
            .children(empty)
            .child(log_view::lines(
                ("project-log-lines", words::LOG_LIST),
                &self.list,
                &self.focus,
                move |index, _, cx| {
                    log.get(index).map_or_else(
                        || div().into_any_element(),
                        |line| line.element(compact, &matches, &zone, cx),
                    )
                },
                cx.listener(|this, event, _, cx| {
                    if log_view::scroll_key(&this.list, event) {
                        cx.stop_propagation();
                        cx.notify();
                    }
                }),
                window,
                cx,
            ))
            .into_any_element()
    }

    fn sync_lines(&mut self, log: &[LogLine]) {
        let keys: Vec<_> = log.iter().map(|line| (line.service, line.key)).collect();
        if keys == self.keys {
            return;
        }
        let common = keys
            .iter()
            .zip(&self.keys)
            .take_while(|(a, b)| a == b)
            .count();
        let following = self.list.is_following_tail();
        let anchor = self.list.logical_scroll_top();
        let position = self
            .keys
            .get(anchor.item_ix)
            .and_then(|key| keys.iter().position(|candidate| candidate == key));
        self.list
            .splice(common..self.keys.len(), keys.len() - common);
        if following {
            self.list.set_follow_mode(FollowMode::Tail);
        } else if let Some(item_ix) = position {
            self.list
                .scroll_to(gpui_kit::ListOffset { item_ix, ..anchor });
        }
        self.keys = keys;
    }

    fn service_filter(
        &self,
        services: &[&ServiceResource],
        compact: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let mut ids = vec![None];
        let mut options = vec![kit::Pick {
            label: words::ALL_CHOSEN_SERVICES.into(),
            refused: None,
        }];
        for service in services {
            ids.push(Some(service.id));
            options.push(kit::Pick {
                label: service.spec.name.clone(),
                refused: None,
            });
        }
        let selected = ids.iter().position(|id| *id == self.filter);
        let owner = cx.weak_entity();
        let choose = move |index: usize, _: &mut Window, cx: &mut App| {
            let _ = owner.update(cx, |this, cx| {
                this.filter = ids[index];
                this.list.set_follow_mode(FollowMode::Tail);
                cx.notify();
            });
        };
        if compact {
            kit::pick_compact(
                "filter-project-logs",
                words::FILTER_SERVICE,
                options,
                selected,
                choose,
            )
            .into_any_element()
        } else {
            kit::pick(
                "filter-project-logs",
                words::FILTER_SERVICE,
                options,
                selected,
                choose,
            )
            .into_any_element()
        }
    }
}

struct LogLine {
    key: Key,
    service: Id,
    name: gpui_kit::SharedString,
    row: Arc<Row>,
}

impl LogLine {
    fn text(&self) -> String {
        let Entry::Line(line) = &self.row.entry else {
            unreachable!("only lines are collected");
        };
        words::log_line(&self.name, &line.text)
    }

    fn element(
        &self,
        compact: bool,
        matches: &Filter,
        zone: &jiff::tz::TimeZone,
        cx: &App,
    ) -> AnyElement {
        let time = self.row.millis.map(|millis| format::moment(millis / 1000));
        let text = self.text();
        let label = time
            .as_ref()
            .map_or_else(|| text.clone(), |time| format!("{time}, {text}"));
        let Entry::Line(line) = &self.row.entry else {
            unreachable!("only lines are collected");
        };
        log_view::Line {
            id: ElementId::Name(
                format!(
                    "{}-{}-{}-{}",
                    self.service, self.key.0, self.key.1, self.key.2
                )
                .into(),
            ),
            label,
            time: log_view::clock(self.row.millis, zone),
            service: Some(self.name.clone()),
            source: Vec::new(),
            text: line.text.as_ref().into(),
            matches: matches.highlights(&line.text),
            error: line.error,
        }
        .render(compact, cx)
    }
}

impl Render for ProjectLogs {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            self.readers.clear();
            return super::signed_out(&self.session, cx);
        }
        let services = self.services.clone();
        let state = services.read(cx).state().clone();
        if state.loaded().is_none() {
            self.readers.clear();
        }
        if let LiveState::Loaded(list) = &state {
            return kit::bars::log_inset(self.stream(list, window, cx)).into_any_element();
        }
        kit::live(
            "project-logs",
            &state,
            kit::LiveText {
                loading: words::SERVICE_LOADING,
                empty: vec![words::SERVICE_EMPTY.into()],
            },
            move |_, _, cx| services.update(cx, |live, cx| live.reload(cx)),
            |_| unreachable!("loaded services are shown above"),
            cx,
        )
        .into_any_element()
    }
}

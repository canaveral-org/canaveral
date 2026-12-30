//! A chronological stream of what the selected services wrote.

#[path = "project_logs/index.rs"]
mod index;

use std::collections::{BTreeMap, BTreeSet};

use canaveral_sdk::types::{Id, ServiceReplicaLogsState, ServiceResource};
use gpui_kit::{
    div, prelude::FluentBuilder as _, AnyElement, App, AppContext as _, Context, ElementId, Entity,
    FocusHandle, FollowMode, IntoElement, ListState, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Window,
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
        Gap,
    },
    model::{live::LiveState, text::projects as words},
    service_panel::model::{
        log_words,
        logs::{Entry, Filter, Row},
    },
};

use index::{Index, LineKey};

use super::project_services::ProjectServices;

const MAX_READERS: usize = 8;
type Project = (Id, Id);

pub struct ProjectLogs {
    project: Project,
    session: Entity<Session>,
    services: Entity<Live<Vec<ServiceResource>>>,
    last_services: ProjectServices,
    chosen: Option<BTreeSet<Id>>,
    search: SearchField,
    service_search: SearchField,
    query: String,
    matches: Filter,
    list: ListState,
    focus: FocusHandle,
    index: Index,
    notes: log_view::Notices,
    zone: jiff::tz::TimeZone,
    readers: BTreeMap<Id, Reader>,
    _observing: [Subscription; 2],
}

struct Reader {
    reader: Entity<LogReader>,
    name: SharedString,
    revision: u64,
    _observing: Subscription,
}

impl ProjectLogs {
    pub fn new(project: Project, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let services = live::service_resources(project.0, project.1, cx);
        let mut last_services = ProjectServices::default();
        last_services.update(services.read(cx), session.read(cx), cx);
        let search = SearchField::new(
            words::LOG_SEARCH,
            words::LOG_SEARCH,
            |this: &mut Self, cx| {
                let query = this.search.value(cx).trim().to_lowercase();
                if query != this.query {
                    this.query = query;
                    this.matches.search(&this.query);
                    this.list.set_follow_mode(FollowMode::Tail);
                    this.rebuild(cx);
                }
                cx.notify();
            },
            window,
            cx,
        )
        .with_clear("clear-log-search", cx);
        let mut service_search = SearchField::new(
            words::SEARCH_SERVICES,
            words::SEARCH_SERVICES,
            |_, cx: &mut Context<Self>| cx.notify(),
            window,
            cx,
        )
        .with_clear("clear-log-service-search", cx);
        service_search.set_compact(true);
        let list = log_view::list_state();
        let owner = cx.weak_entity();
        list.set_scroll_handler(move |event, _, cx| {
            let _ = owner.update(cx, |this, cx| {
                if event.is_following_tail {
                    this.index.mark_seen();
                }
                cx.notify();
            });
        });
        Self {
            _observing: [
                cx.observe(&session, |this, _, cx| {
                    let before = this.readers.len();
                    this.readers
                        .retain(|_, reader| reader.reader.read(cx).authorized(cx));
                    if this.last_services.list(this.session.read(cx)).is_none() {
                        this.chosen = None;
                    }
                    this.last_services
                        .update(this.services.read(cx), this.session.read(cx), cx);
                    if this.readers.len() != before {
                        this.rebuild(cx);
                    }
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
            search,
            service_search,
            query: String::new(),
            matches: Filter::default(),
            chosen: None,
            list,
            focus: cx.focus_handle().tab_stop(true),
            index: Index::default(),
            notes: log_view::Notices::default(),
            zone: jiff::tz::TimeZone::system(),
            readers: BTreeMap::new(),
        }
    }

    fn selected(&self, services: &[ServiceResource]) -> BTreeSet<Id> {
        match &self.chosen {
            None if services.len() <= MAX_READERS => services.iter().map(|item| item.id).collect(),
            None => BTreeSet::new(),
            Some(chosen) => chosen.clone(),
        }
    }

    fn follow(&mut self, services: &[ServiceResource], cx: &mut Context<Self>) {
        let ids: BTreeSet<_> = services.iter().map(|service| service.id).collect();
        if self.chosen.is_none() && services.len() > MAX_READERS && !self.readers.is_empty() {
            self.chosen = Some(self.readers.keys().copied().collect());
        }
        if let Some(chosen) = &mut self.chosen {
            chosen.retain(|id| ids.contains(id));
        }
        let wanted = self.selected(services);
        let before = self.readers.len();
        self.readers.retain(|id, _| wanted.contains(id));
        let mut rebuild = before != self.readers.len();
        if self.session.read(cx).confirmed_sign_in().is_some() {
            for service in services
                .iter()
                .filter(|service| wanted.contains(&service.id))
            {
                let id = service.id;
                let entry = self.readers.entry(id).or_insert_with(|| {
                    let (organisation, project) = self.project;
                    let reader = cx.new(|cx| LogReader::new((organisation, project, id), cx));
                    let observing = cx.observe(&reader, move |this, entity, cx| {
                        this.page(id, &entity, cx);
                    });
                    Reader {
                        reader,
                        name: service.spec.name.clone().into(),
                        revision: 0,
                        _observing: observing,
                    }
                });
                if entry.name.as_ref() != service.spec.name {
                    entry.name = service.spec.name.clone().into();
                    rebuild |= !self.query.is_empty();
                }
                entry.reader.update(cx, |reader, cx| reader.seen(cx));
            }
        }
        if rebuild {
            self.rebuild(cx);
        }
    }

    fn page(&mut self, service: Id, entity: &Entity<LogReader>, cx: &mut Context<Self>) {
        let Some(read) = self.readers.get_mut(&service) else {
            return;
        };
        let reader = entity.read(cx);
        let previous = read.revision;
        read.revision = reader.revision;
        if reader.revision == previous {
            cx.notify();
            return;
        }
        if !readable(reader, cx) || reader.revision != previous + 1 {
            self.rebuild(cx);
        } else {
            let name_matches = read.name.to_lowercase().contains(&self.query);
            let query = &self.query;
            self.index.add_page(
                service,
                &reader.history,
                &reader.changes,
                |row| shows(row, name_matches, query),
                &self.list,
                self.notes.inline_len(),
            );
        }
        if reader.changes.provenance_changed {
            self.list.remeasure();
        }
        cx.notify();
    }

    fn rebuild(&mut self, cx: &App) {
        let mut keys = Vec::new();
        for (&service, read) in &self.readers {
            let reader = read.reader.read(cx);
            if !readable(reader, cx) {
                continue;
            }
            let name_matches = read.name.to_lowercase().contains(&self.query);
            keys.extend(reader.history.rows.iter().filter_map(|(&key, row)| {
                shows(row, name_matches, &self.query).then_some(LineKey::new(service, key))
            }));
        }
        self.index
            .replace(keys, &self.list, self.notes.inline_len());
    }

    fn choices(
        &self,
        services: &[ServiceResource],
        compact: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let selected = self.selected(services);
        let title = if !services.is_empty() && selected.len() == services.len() {
            words::ALL_SERVICES.into()
        } else {
            words::selected_services(selected.len())
        };
        let mut services: Vec<_> = services.iter().collect();
        services.sort_by(|a, b| a.spec.name.cmp(&b.spec.name).then(a.id.cmp(&b.id)));
        let names: Vec<_> = services
            .iter()
            .filter(|service| selected.contains(&service.id))
            .map(|service| service.spec.name.clone())
            .collect();
        let query = self.service_search.value(cx);
        let search = query.trim().to_lowercase();
        let choices: Vec<_> = services
            .iter()
            .filter(|service| service.spec.name.to_lowercase().contains(&search))
            .map(|service| {
                let id = service.id;
                let checked = selected.contains(&id);
                let unavailable = (!checked && selected.len() >= MAX_READERS)
                    .then_some(words::SERVICE_CAP_REACHED);
                kit::choice_check(
                    ElementId::Name(format!("read-logs-{id}").into()),
                    service.spec.name.clone(),
                    checked,
                    unavailable,
                    cx.listener(move |this, value, _, cx| {
                        let mut chosen = this
                            .last_services
                            .list(this.session.read(cx))
                            .map(|services| this.selected(services))
                            .unwrap_or_default();
                        if *value {
                            if chosen.len() < MAX_READERS {
                                chosen.insert(id);
                            }
                        } else {
                            chosen.remove(&id);
                        }
                        this.chosen = Some(chosen);
                        this.list.set_follow_mode(FollowMode::Tail);
                        cx.notify();
                    }),
                    cx,
                )
                .into_any_element()
            })
            .collect();
        let search = (services.len() > MAX_READERS).then(|| {
            let field = self.service_search.render(
                |this, key, window, cx| {
                    if key == SearchKey::Close && this.service_search.has_text(cx) {
                        this.service_search.clear(window, cx);
                    } else {
                        cx.propagate();
                    }
                },
                cx,
            );
            kit::column("log-service-search", Gap::Small)
                .child(field)
                .children(choices.is_empty().then(|| {
                    kit::quiet_line(
                        "no-log-services",
                        words::no_services_match(query.trim()),
                        cx,
                    )
                }))
                .into_any_element()
        });
        let name = if names.is_empty() {
            words::SERVICE_PICK.into()
        } else {
            words::reading_services(&names)
        };
        kit::menu::checklist(title, name, words::SERVICE_PICK, search, choices, compact)
            .into_any_element()
    }

    fn notices(&self, cx: &App) -> (Vec<String>, String) {
        let mut silent = Vec::new();
        let mut machines = BTreeSet::new();
        let mut unnamed = 0;
        let mut sources = Vec::new();
        let mut missing = Vec::new();
        let mut trimmed = Vec::new();
        for read in self.readers.values() {
            let reader = read.reader.read(cx);
            if !reader.authorized(cx) {
                continue;
            }
            let note = match reader.state {
                ReadState::Loading | ReadState::Current => None,
                ReadState::Behind(at) => Some(words::logs_delayed(at)),
                ReadState::Refused => Some(words::LOGS_REFUSED.into()),
                ReadState::Missing => Some(words::LOGS_MISSING.into()),
            };
            missing.extend(note.map(|note| words::log_line(&read.name, &note)));
            for (&number, copy) in &reader.history.copies {
                if let Some(state) = copy
                    .state
                    .as_ref()
                    .filter(|state| **state != ServiceReplicaLogsState::Available)
                {
                    let message =
                        words::log_line(&read.name, &log_words::state(number, state, None));
                    if *state == ServiceReplicaLogsState::HostUnreachable {
                        silent.push(message);
                        if let Some(machine) = copy.machine {
                            machines.insert(machine);
                        } else {
                            unnamed += 1;
                        }
                        sources.push(words::log_source(&read.name, number + 1));
                    } else {
                        missing.push(message);
                    }
                }
            }
            if reader.history.trimmed {
                trimmed.push(words::log_line(&read.name, log_words::TRIMMED));
            }
        }
        let count = silent.len() + missing.len() + trimmed.len();
        let summary = match count {
            0 => String::new(),
            1 => silent
                .first()
                .or_else(|| missing.first())
                .or_else(|| trimmed.first())
                .unwrap()
                .clone(),
            _ => words::log_notices(
                machines.len(),
                unnamed,
                &sources,
                missing.len(),
                trimmed.len(),
            ),
        };
        (
            silent.into_iter().chain(missing).chain(trimmed).collect(),
            summary,
        )
    }

    fn footer_text(&self, cx: &App) -> Option<String> {
        if self.readers.is_empty() {
            return Some(words::NO_SERVICES_CHOSEN.into());
        }
        if !self.index.keys.is_empty() {
            return None;
        }
        if self
            .readers
            .values()
            .any(|read| read.reader.read(cx).state == ReadState::Loading)
        {
            Some(words::LOGS_LOADING.into())
        } else if !self.query.is_empty() {
            Some(words::no_logs_match(self.search.value(cx).trim()))
        } else {
            self.notes
                .words()
                .is_empty()
                .then(|| words::LOGS_EMPTY.into())
        }
    }

    fn stream(
        &mut self,
        services: &[ServiceResource],
        warning: Option<AnyElement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.follow(services, cx);
        if self.list.is_following_tail() {
            self.index.mark_seen();
        }
        let compact = kit::is_low(window, cx);
        let (notes, summary) = self.notices(cx);
        self.notes.update(notes, compact, &self.list);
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
        let copy = kit::button_of(
            "copy-project-logs",
            if compact {
                crate::model::text::COPY_LOGS_COMPACT
            } else {
                words::COPY_LOGS
            },
            kit::ButtonKind::Usual,
            kit::ButtonState::available(
                !self.index.keys.is_empty(),
                "No log lines are available to copy.",
            ),
            cx.listener(|this, _, _, cx| {
                let entries = this
                    .index
                    .keys
                    .iter()
                    .filter_map(|&key| this.entry(key, cx))
                    .map(|(name, key, row)| words::log_line(name, &this.entry_text(key, row)));
                let text = this
                    .notes
                    .words()
                    .iter()
                    .cloned()
                    .chain(entries)
                    .collect::<Vec<_>>()
                    .join("\n");
                kit::copy(&text, cx);
                kit::announce(words::LOGS_COPIED, cx);
            }),
        )
        .named(words::COPY_LOGS.to_owned())
        .when(compact, |button| button.small());
        let owner = cx.weak_entity();
        let empty = self.footer_text(cx);
        let paused = (!self.list.is_following_tail() && self.index.new_lines() > 0).then(|| {
            kit::quiet_line(
                "new-project-log-lines",
                log_words::new_lines(self.index.new_lines()),
                cx,
            )
        });
        log_view::page_frame(compact)
            .children(warning)
            .child(log_view::toolbar(
                compact,
                search,
                [
                    copy.into_any_element(),
                    log_view::follow(&self.list, compact).into_any_element(),
                    self.choices(services, compact, cx),
                ],
                [],
            ))
            .children(
                (self.notes.inline_len() == 0 && !self.notes.words().is_empty())
                    .then(|| self.notes.above(cx)),
            )
            .child(kit::announcement("project-log-notices", summary))
            .children(paused)
            .children(empty.map(|text| kit::quiet_line("project-log-empty", text, cx)))
            .child(log_view::lines(
                ("project-log-lines", words::LOG_LIST),
                &self.list,
                &self.focus,
                move |index, _, cx| {
                    owner.upgrade().map_or_else(
                        || div().into_any_element(),
                        |view| view.read(cx).row(index, compact, cx),
                    )
                },
                cx.listener(|this, event, _, cx| {
                    if log_view::scroll_key(&this.list, event, false) {
                        if this.list.is_following_tail() {
                            this.index.mark_seen();
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }
                }),
                window,
                cx,
            ))
            .children(self.notes.latest_while_following(&self.list).map(|note| {
                kit::spoken(
                    "latest-project-log-notice",
                    note.to_owned(),
                    // The log has the whole notice. In a short window its
                    // newest one keeps to one line, for the lines above it.
                    div()
                        .map(|text| {
                            if compact {
                                text.truncate()
                            } else {
                                text.whitespace_normal()
                            }
                        })
                        .child(note.to_owned()),
                )
            }))
            .into_any_element()
    }

    fn entry<'a>(
        &'a self,
        key: LineKey,
        cx: &'a App,
    ) -> Option<(&'a SharedString, LineKey, &'a Row)> {
        let read = self.readers.get(&key.1)?;
        let reader = read.reader.read(cx);
        if !readable(reader, cx) {
            return None;
        }
        Some((&read.name, key, reader.history.rows.get(&key.source())?))
    }

    fn entry_text(&self, key: LineKey, row: &Row) -> String {
        match &row.entry {
            Entry::Line(line) => line.text.to_string(),
            Entry::Restart => log_words::restart(key.source().1, row.millis, &self.zone, false),
            Entry::Gap(gap) => log_words::gap(key.source().1, *gap),
        }
    }

    fn row(&self, index: usize, compact: bool, cx: &App) -> AnyElement {
        let Some(index) = index.checked_sub(self.notes.inline_len()) else {
            return self.notes.row(index, cx);
        };
        let Some((name, key, row)) = self
            .index
            .keys
            .get(index)
            .and_then(|&key| self.entry(key, cx))
        else {
            return div().into_any_element();
        };
        let (time, copy, sequence) = key.source();
        let id = ElementId::Name(format!("{}-{time}-{copy}-{sequence}", key.1).into());
        let Entry::Line(line) = &row.entry else {
            return log_view::notice(
                id,
                words::log_line(name, &self.entry_text(key, row)),
                None,
                true,
                cx,
            );
        };
        let time = log_view::clock(row.millis, &self.zone);
        let before = self.readers[&key.1]
            .reader
            .read(cx)
            .history
            .copies
            .get(&copy)
            .is_some_and(|copy| copy.from_before(row));
        let source = before
            .then(|| log_words::BEFORE.into())
            .into_iter()
            .collect();
        log_view::Line {
            id,
            label: format!("{time}, {}", words::log_line(name, &line.text)),
            time,
            service: Some(name.clone()),
            copy: None,
            error_hint: line.error.then_some(log_words::ERROR_OUTPUT),
            source,
            text: line.text.as_ref().into(),
            matches: self.matches.highlights(&line.text),
            error: line.error,
        }
        .render(compact, cx)
    }
}

fn readable(reader: &LogReader, cx: &App) -> bool {
    reader.authorized(cx) && !matches!(reader.state, ReadState::Refused | ReadState::Missing)
}

fn shows(row: &Row, name_matches: bool, query: &str) -> bool {
    match &row.entry {
        Entry::Line(line) => name_matches || line.text.to_lowercase().contains(query),
        Entry::Gap(_) | Entry::Restart => query.is_empty(),
    }
}

impl Render for ProjectLogs {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            self.readers.clear();
            self.notes.update(Vec::new(), false, &self.list);
            self.rebuild(cx);
            return super::signed_out(&self.session, cx);
        }
        let services = self.services.clone();
        let live = services.read(cx);
        let list = self
            .last_services
            .list(self.session.read(cx))
            .filter(|list| !list.is_empty() && live.for_current_session(cx) && !live.refused());
        let reading = kit::live(
            "project-logs",
            live.state(),
            kit::LiveText {
                loading: words::SERVICE_LOADING,
                empty: vec![words::SERVICE_EMPTY.into()],
            },
            move |_, _, cx| services.update(cx, |live, cx| live.try_again(cx)),
            |_| div().into_any_element(),
            cx,
        )
        .into_any_element();
        if let Some(list) = list.map(<[ServiceResource]>::to_vec) {
            let warning =
                matches!(self.services.read(cx).state(), LiveState::Failed(_)).then_some(reading);
            return kit::bars::log_inset(self.stream(&list, warning, window, cx))
                .into_any_element();
        }
        self.readers.clear();
        self.notes.update(Vec::new(), false, &self.list);
        if !self.index.keys.is_empty() {
            self.rebuild(cx);
        }
        reading
    }
}
